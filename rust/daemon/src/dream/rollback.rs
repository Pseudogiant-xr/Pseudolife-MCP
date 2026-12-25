//! `memory_dream(action="rollback")`: `service_dream.dream_rollback`
//! (2570-2925). The latest committed dream pass is reverted by replaying
//! its v27 pre-image journal (`dream_run_slots`) in reverse through the
//! normal write paths (supersede-back: nothing is deleted but the run's
//! chronicle events). Refused when a newer run is `failed` or `running`, or
//! when `run_id` names anything but the latest committed run. Source traces
//! are kept and the dream cursor is not rewound.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio_postgres::Client;

use crate::episodes::{self, Caller};
use crate::fact_resolve::{ResolveArgs, cortex_resolve};
use crate::fact_set::{CortexWriteArgs, LabelArg, PersistenceError, cortex_write, save_cortex};
use crate::graph_review_tools::actions::{in_txn, reads};
use crate::mcp::dispatch::ToolError;
use crate::service::{Ready, Service};
use crate::set_members::{SetAddArgs, SetRemoveArgs, set_add, set_remove};
use crate::stores::cortex::CortexRecord;
use crate::stores::cortex_write::norm_value;
use crate::stores::sources::Source;

/// `_DIRECT_TIERS` (`cortex.py:210`).
const DIRECT_TIERS: [&str; 2] = ["user", "action"];

/// `_TIER_RANK` (`cortex.py:254`).
fn tier_rank(t: &str) -> Option<i32> {
    match t {
        "user" => Some(3),
        "action" => Some(2),
        "agent" => Some(1),
        "assistant" => Some(0),
        _ => None,
    }
}

fn internal(e: impl Into<anyhow::Error>) -> ToolError {
    ToolError::Internal(e.into())
}

#[path = "rollback_pg_errors.rs"]
mod pg_errors;

/// One `dream_runs` row as the rollback reads it.
struct Run {
    id: i64,
    started_at: f64,
    finished_at: Option<f64>,
    status: String,
}

/// One `dream_run_slots` journal row.
#[derive(Clone)]
struct Slot {
    seq: i64,
    entity: String,
    attribute: String,
    kind: String,
    prev_kind: Option<String>,
    prev_value: Option<String>,
    prev_status: Option<String>,
    prev_confidence: Option<f64>,
    prev_support: Option<String>,
    new_value: Option<String>,
    action: String,
    at: f64,
    chronicle_event_id: Option<i64>,
}

impl Slot {
    fn prev(&self) -> &str {
        self.prev_value.as_deref().unwrap_or("")
    }

    fn written(&self) -> &str {
        self.new_value.as_deref().unwrap_or("")
    }

    /// `row["prev_support"] or "agent"`.
    fn prev_support_or_agent(&self) -> String {
        self.prev_support
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "agent".into())
    }

    /// `float(row["prev_confidence"] or 0.55)`.
    fn prev_confidence_or(&self) -> f64 {
        self.prev_confidence.filter(|c| *c != 0.0).unwrap_or(0.55)
    }
}

const RUN_SQL: &str = "SELECT id, started_at, finished_at, status FROM dream_runs";

fn run_of(r: &tokio_postgres::Row) -> Run {
    Run {
        id: r.get(0),
        started_at: r.get(1),
        finished_at: r.get(2),
        status: r.get(3),
    }
}

/// The windows (start, finish; a run still going has no finish) of every
/// dream run a rollback can still replay: any still running, and every
/// committed one newer than the newest failed run, since a failed run
/// refuses a rollback of every run before it (`newer_unjournaled_runs`)
/// and the journal prune drops those runs before it; and the run of every
/// rollback under way ([`Admitted`]), which replays even if a newer run
/// fails meanwhile. A record one of them displaced is what its rollback
/// restores from, so compaction keeps it (`CortexStore::compact`): without
/// it the restored value's sources, and whether a forget left it with none,
/// would be lost (#2377).
pub(crate) async fn replayable_windows(ready: &Ready) -> Result<Vec<(f64, f64)>, String> {
    let rows = crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query(
            "SELECT started_at, finished_at FROM dream_runs WHERE status = 'running' \
             OR (status = 'committed' AND id > COALESCE( \
               (SELECT max(id) FROM dream_runs WHERE status = 'failed'), 0))",
            &[],
        )
        .await
    })
    .await
    .map_err(|e| e.to_string())?;
    let mut windows: Vec<(f64, f64)> = rows
        .iter()
        .map(|r| {
            let finished: Option<f64> = r.get(1);
            (r.get(0), finished.unwrap_or(f64::INFINITY))
        })
        .collect();
    windows.extend(Admitted::windows());
    Ok(windows)
}

/// The windows of the rollbacks under way, each pinned from its admission
/// (under the write lock, where compaction reads it) until the rollback
/// returns. Process-wide: a daemon holds one bank, and in a test process
/// with several banks a pin can only spare more history, never less.
static ADMITTED: std::sync::Mutex<Vec<(u64, f64, f64)>> = std::sync::Mutex::new(Vec::new());
static ADMITTED_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// One rollback's pin on its run's window; dropping it unpins.
struct Admitted(u64);

impl Admitted {
    fn pin(run: &Run) -> Admitted {
        let seq = ADMITTED_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let hi = run.finished_at.unwrap_or(f64::INFINITY);
        ADMITTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((seq, run.started_at, hi));
        Admitted(seq)
    }

    fn windows() -> Vec<(f64, f64)> {
        ADMITTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|&(_, lo, hi)| (lo, hi))
            .collect()
    }
}

impl Drop for Admitted {
    fn drop(&mut self) {
        ADMITTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|&(seq, _, _)| seq != self.0);
    }
}

async fn latest_committed(c: &Client) -> Result<Option<Run>, ToolError> {
    Ok(c.query_opt(
        &format!("{RUN_SQL} WHERE status = 'committed' ORDER BY id DESC LIMIT 1"),
        &[],
    )
    .await
    .map_err(internal)?
    .as_ref()
    .map(run_of))
}

async fn newer_than(c: &Client, id: i64) -> Result<Vec<Run>, ToolError> {
    Ok(
        c.query(&format!("{RUN_SQL} WHERE id > $1 ORDER BY id"), &[&id])
            .await
            .map_err(internal)?
            .iter()
            .map(run_of)
            .collect(),
    )
}

async fn journal(c: &Client, id: i64) -> Result<Vec<Slot>, ToolError> {
    Ok(c.query(
        "SELECT seq, entity, attribute, kind, prev_kind, prev_value, prev_status, \
         prev_confidence::text::double precision, prev_support, new_value, action, at, \
         chronicle_event_id FROM dream_run_slots WHERE run_id = $1 ORDER BY seq",
        &[&id],
    )
    .await
    .map_err(internal)?
    .iter()
    .map(|r| Slot {
        seq: i64::from(r.get::<_, i32>(0)),
        entity: r.get(1),
        attribute: r.get(2),
        kind: r.get(3),
        prev_kind: r.get(4),
        prev_value: r.get(5),
        prev_status: r.get(6),
        prev_confidence: r.get(7),
        prev_support: r.get(8),
        new_value: r.get(9),
        action: r.get(10),
        at: r.get(11),
        chronicle_event_id: r.get(12),
    })
    .collect())
}

fn set_of(v: &[String]) -> BTreeSet<String> {
    v.iter().cloned().collect()
}

/// The first record of `recs` with the greatest `superseded_at or 0`
/// (Python's `max`, which keeps the first of equal maxima).
fn newest<'a>(recs: impl Iterator<Item = &'a CortexRecord>) -> Option<&'a CortexRecord> {
    let mut best: Option<&CortexRecord> = None;
    for r in recs {
        let at = r.superseded_at.unwrap_or(0.0);
        if best.is_none_or(|b| at > b.superseded_at.unwrap_or(0.0)) {
            best = Some(r);
        }
    }
    best
}

/// The outcome of a reversal whose displaced value is not restored because
/// every note it came from was forgotten (#2387).
const SOURCE_FORGOTTEN: &str = "partial:source_forgotten";

/// What `restore_contender` did with the contender the reverted write had
/// settled.
enum Contender {
    None,
    Restored(String),
    /// Every note it came from was forgotten: left as it was (#2387).
    Declined(String),
}

/// The run-window context the tier recovery reads.
struct Window {
    started_at: f64,
    finished_at: Option<f64>,
    rollback_started: f64,
}

/// `(support, dream marks)` recovered for the displaced record.
type Tiers = (BTreeSet<String>, BTreeSet<String>);

/// The replay's state: the service, the target run's window, the caller.
struct Replay<'a> {
    svc: &'a Service,
    ready: &'a Arc<Ready>,
    caller: &'a Caller,
    writer: &'a str,
    window: Window,
}

impl Replay<'_> {
    fn records(&self, row: &Slot) -> Vec<CortexRecord> {
        let snap = self.ready.cortex.snapshot();
        snap.records_for(&row.entity, &row.attribute)
            .into_iter()
            .map(|i| snap.records[i].clone())
            .collect()
    }

    /// `_prev_stance(row)`.
    async fn prev_stance(&self, row: &Slot) -> Option<String> {
        let want = norm_value(row.prev());
        let _ws = self.ready.write.lock().await;
        let recs = self.records(row);
        newest(recs.iter().filter(|r| {
            r.status == "superseded"
                && r.stance.as_deref().is_some_and(|s| !s.is_empty())
                && norm_value(&r.value) == want
        }))
        .and_then(|r| r.stance.clone())
    }

    /// `_prev_label(row, attr)`.
    async fn prev_label(&self, row: &Slot, authority: bool) -> Option<String> {
        let want = norm_value(row.prev());
        let _ws = self.ready.write.lock().await;
        let recs = self.records(row);
        newest(
            recs.iter()
                .filter(|r| r.status == "superseded" && norm_value(&r.value) == want),
        )
        .and_then(|r| {
            if authority {
                r.authority.clone()
            } else {
                r.distortion_tolerance.clone()
            }
        })
    }

    /// The slot's records holding the journal row's previous value, of its
    /// previous kind or contested.
    fn same_value<'r>(&self, row: &Slot, all: &'r [CortexRecord]) -> Vec<&'r CortexRecord> {
        let want = norm_value(row.prev());
        let kind = if row.prev_kind.as_deref() == Some("set") {
            "member"
        } else {
            "scalar"
        };
        all.iter()
            .filter(|r| (r.kind == kind || r.status == "contested") && norm_value(&r.value) == want)
            .collect()
    }

    /// The record this run displaced from the row's previous value: the
    /// newest superseded or removed one in the run's window; None when
    /// audit history was compacted.
    fn displaced<'r>(&self, row: &Slot, recs: &[&'r CortexRecord]) -> Option<&'r CortexRecord> {
        let lo = self.window.started_at;
        let hi = self
            .window
            .finished_at
            .unwrap_or(self.window.rollback_started);
        let row_at = if row.at != 0.0 { row.at } else { hi };
        let displaced = |r: &CortexRecord| {
            let at = r.superseded_at.unwrap_or(0.0);
            if !(lo <= at && at <= hi.min(row_at)) {
                return false;
            }
            r.status != "superseded"
                || r.kind != "scalar"
                || row.kind != "scalar"
                || norm_value(r.superseded_by_value.as_deref().unwrap_or(""))
                    == norm_value(row.written())
        };
        newest(
            recs.iter()
                .copied()
                .filter(|r| matches!(r.status.as_str(), "superseded" | "removed") && displaced(r)),
        )
    }

    /// The source the restored value is written with (#2377): the
    /// displaced record's source tokens, carried as they were; with its
    /// history compacted, an unknown source. Never the hand mark: a
    /// rollback is not a hand write.
    fn prev_sources(&self, row: &Slot) -> Source {
        let all = self.records(row);
        let recs = self.same_value(row, &all);
        Source::Carry(
            self.displaced(row, &recs)
                .map(|r| crate::stores::sources::source_tokens(&r.provenance))
                .unwrap_or_default(),
        )
    }

    /// `_prev_tiers(row)`, the caller holding the lock: the support and
    /// dream marks of the record this run displaced, with any direct
    /// backing that arrived since; None when audit history was compacted.
    fn prev_tiers(&self, row: &Slot) -> Option<Tiers> {
        let all = self.records(row);
        let recs = self.same_value(row, &all);
        let prev = self.displaced(row, &recs)?;
        let mut support = set_of(&prev.support);
        let mut marks: BTreeSet<String> = prev
            .provenance
            .iter()
            .filter(|p| p.starts_with("dream:"))
            .cloned()
            .collect();
        for rec in recs
            .iter()
            .filter(|r| matches!(r.status.as_str(), "current" | "contested"))
        {
            let carried: BTreeSet<String> = if rec.status == "contested" {
                rec.support
                    .iter()
                    .filter(|t| *t != "assistant")
                    .cloned()
                    .collect()
            } else {
                set_of(&rec.support)
            };
            let mut direct: BTreeSet<String> = support
                .iter()
                .filter(|t| !marks.contains(&format!("dream:{t}")))
                .cloned()
                .collect();
            direct.extend(
                carried
                    .iter()
                    .filter(|t| !rec.provenance.contains(&format!("dream:{t}")))
                    .cloned(),
            );
            support.extend(carried.iter().cloned());
            marks.extend(
                rec.provenance
                    .iter()
                    .filter(|p| p.starts_with("dream:"))
                    .cloned(),
            );
            for t in &direct {
                marks.remove(&format!("dream:{t}"));
            }
        }
        Some((support, marks))
    }

    /// `_direct_backing(row, rec, own)`, the caller holding the lock: every
    /// direct tier now backing the restored value.
    fn direct_backing(&self, row: &Slot, rec: usize, own: &HashSet<String>) -> BTreeSet<String> {
        let want = norm_value(row.prev());
        let snap = self.ready.cortex.snapshot();
        let mut keep = BTreeSet::new();
        for i in snap.records_for(&row.entity, &row.attribute) {
            let r = &snap.records[i];
            if norm_value(&r.value) != want {
                continue;
            }
            let direct: BTreeSet<String> = r
                .support
                .iter()
                .filter(|t| {
                    DIRECT_TIERS.contains(&t.as_str())
                        && !r.provenance.contains(&format!("dream:{t}"))
                })
                .cloned()
                .collect();
            if i == rec {
                keep.extend(direct.into_iter().filter(|t| !own.contains(t)));
            } else if matches!(r.status.as_str(), "current" | "contested")
                || (matches!(r.status.as_str(), "superseded" | "removed")
                    && r.superseded_at.unwrap_or(0.0) >= self.window.rollback_started)
            {
                keep.extend(direct);
            }
        }
        keep
    }

    /// `_restore_tiers(rec, tiers, keep)`, the caller holding the lock.
    fn restore_tiers(&self, rec: usize, tiers: Option<&Tiers>, keep: &BTreeSet<String>) {
        self.ready.cortex.write(|s| {
            let r = &mut s.records[rec];
            match tiers {
                Some((support, marks)) => {
                    let mut sup: BTreeSet<String> = support.clone();
                    sup.extend(keep.iter().cloned());
                    let dropped: BTreeSet<String> =
                        keep.iter().map(|t| format!("dream:{t}")).collect();
                    let mut prov: BTreeSet<String> = r
                        .provenance
                        .iter()
                        .filter(|p| !p.starts_with("dream:"))
                        .cloned()
                        .collect();
                    prov.extend(marks.iter().filter(|m| !dropped.contains(*m)).cloned());
                    r.support = sup.into_iter().collect();
                    r.provenance = prov.into_iter().collect();
                }
                None if !keep.is_empty() => {
                    // Compacted history: the journal-tier write stands, and
                    // the direct backing found now survives on top of it.
                    let mut sup = set_of(&r.support);
                    sup.extend(keep.iter().cloned());
                    r.support = sup.into_iter().collect();
                    r.provenance
                        .retain(|p| !keep.iter().any(|t| *p == format!("dream:{t}")));
                }
                None => return,
            }
            let key = r.key().clone();
            s.dirty_slots.insert(key);
        });
    }

    /// `lookup(entity, attribute)` by index: the slot's current scalar.
    fn current_index(&self, row: &Slot) -> Option<usize> {
        let snap = self.ready.cortex.snapshot();
        let key = crate::stores::cortex::slot_key(&row.entity, &row.attribute);
        snap.current
            .get(&key)
            .copied()
            .filter(|&i| snap.records[i].status == "current")
    }

    /// The index of `current_index` when it holds `value`.
    fn current_holding(&self, row: &Slot, value: &str) -> Option<usize> {
        let snap = self.ready.cortex.snapshot();
        self.current_index(row)
            .filter(|&i| norm_value(&snap.records[i].value) == norm_value(value))
    }

    /// The first current member holding `value`, by index.
    fn member_holding(&self, row: &Slot, value: &str) -> Option<usize> {
        let snap = self.ready.cortex.snapshot();
        let want = norm_value(value);
        let key = crate::stores::cortex::slot_key(&row.entity, &row.attribute);
        snap.members
            .get(&key)
            .into_iter()
            .flatten()
            .copied()
            .find(|&i| {
                snap.records[i].status == "current" && norm_value(&snap.records[i].value) == want
            })
    }

    /// `_rewrite_prev(row)`: rewrite the previous value through the normal
    /// write path (resolving a contest it raises), then its tiers.
    /// `also`: the sources of a member the value lives on as (the conversion
    /// unwind), joined to the displaced record's, so a source that backed it
    /// since (a hand confirm) is restored with it.
    async fn rewrite_prev(&self, row: &Slot, also: &[String]) -> Result<String, ToolError> {
        let (tiers, carried) = {
            let _ws = self.ready.write.lock().await;
            let carried = match self.prev_sources(row) {
                Source::Carry(mut tokens) => {
                    for t in also {
                        if !tokens.contains(t) {
                            tokens.push(t.clone());
                        }
                    }
                    Source::Carry(tokens)
                }
                other => other,
            };
            (self.prev_tiers(row), carried)
        };
        #[cfg(test)]
        gap::pause("rollback-read").await;
        let stance = self.prev_stance(row).await;
        let authority = self.prev_label(row, true).await;
        let distortion = self.prev_label(row, false).await;
        let mut a = CortexWriteArgs::new(&row.entity, &row.attribute, row.prev());
        a.confidence = row.prev_confidence_or();
        a.support = Some(row.prev_support_or_agent());
        a.stance = stance;
        a.authority = LabelArg::Requested(authority);
        a.distortion_tolerance = LabelArg::Requested(distortion);
        a.source = carried;
        let res = cortex_write(
            self.svc,
            self.ready,
            self.caller,
            self.writer.to_string(),
            a,
        )
        .await?;
        if res.get("action").and_then(Value::as_str) == Some("source_forgotten") {
            // Every note the displaced value came from was forgotten (#2387):
            // it is not restored, and the run's own value goes as an
            // insert's reversal takes it, so the slot ends as the forget
            // would have left it.
            let _ws = self.ready.write.lock().await;
            if self.current_holding(row, row.written()).is_some() {
                let now = episodes::now();
                self.ready
                    .cortex
                    .write(|s| s.retire_current(&row.entity, &row.attribute, now));
            }
            return Ok(SOURCE_FORGOTTEN.into());
        }
        let mut own: HashSet<String> = [row.prev_support_or_agent()].into();
        if res.get("action").and_then(Value::as_str) == Some("contested") {
            // Rollback is explicit authority: a low-confidence previous
            // value still wins the slot back (the resolve path).
            cortex_resolve(
                self.svc,
                self.ready,
                ResolveArgs::new(&row.entity, &row.attribute, true),
            )
            .await?;
            own.insert("user".into());
        }
        let _ws = self.ready.write.lock().await;
        match self.current_holding(row, row.prev()) {
            Some(cur) => {
                let keep = self.direct_backing(row, cur, &own);
                self.restore_tiers(cur, tiers.as_ref(), &keep);
                Ok("reverted".into())
            }
            None => Ok("partial:value_not_restored".into()),
        }
    }

    /// `_restore_contender(row)`: re-park a contender the reverted write
    /// settled, in the run's window or this rollback's. One whose notes
    /// were all forgotten is not re-parked (#2387).
    async fn restore_contender(&self, row: &Slot) -> Result<Contender, ToolError> {
        if crate::mutants::active("mcp-dream-rollback-contender-lost") {
            return Ok(Contender::None);
        }
        let ws = self.ready.write.lock().await;
        let ids: Vec<i64> = {
            let want = norm_value(row.written());
            let snap = self.ready.cortex.snapshot();
            let named: BTreeSet<i64> = snap
                .records_for(&row.entity, &row.attribute)
                .into_iter()
                .filter(|&i| norm_value(&snap.records[i].value) == want)
                .flat_map(|i| crate::stores::sources::named_entries(&snap.records[i].provenance))
                .collect();
            named.into_iter().collect()
        };
        let states = crate::fact_set::entry_states(self.ready, &ws, ids).await?;
        let live = |e: i64| states.get(&e) == Some(&crate::stores::sources::EntryState::Live);
        let eligible = |prov: &[String]| !crate::stores::sources::forgotten_only(prov, live);
        let mut declined = None;
        let now = episodes::now();
        let (since, until, rb) = (
            self.window.started_at,
            self.window.finished_at,
            self.window.rollback_started,
        );
        let i = self.ready.cortex.write(|s| {
            for (since, until) in [(since, until), (rb, None)] {
                match s.restore_settled_contender(
                    &row.entity,
                    &row.attribute,
                    row.written(),
                    since,
                    until,
                    now,
                    &eligible,
                ) {
                    Ok(Some(i)) => return Some(i),
                    Ok(None) => {}
                    Err(value) => {
                        declined = Some(value);
                        return None;
                    }
                }
            }
            None
        });
        Ok(match (i, declined) {
            (Some(i), _) => {
                Contender::Restored(self.ready.cortex.snapshot().records[i].value.clone())
            }
            (None, Some(value)) => Contender::Declined(value),
            (None, None) => Contender::None,
        })
    }

    /// `_restore_confirmed_tiers(row)`.
    async fn restore_confirmed_tiers(&self, row: &Slot) -> String {
        let Some(prior) = row.prev_support.as_deref().and_then(tier_rank) else {
            return "skipped:confirmed".into();
        };
        let _ws = self.ready.write.lock().await;
        let rec = if row.action == "confirmed" {
            self.current_holding(row, row.prev())
        } else {
            self.member_holding(row, row.prev())
        };
        let Some(rec) = rec else {
            return "skipped:superseded_by_later".into();
        };
        let retained_set =
            row.action == "member_confirmed" && row.prev_kind.as_deref() == Some("scalar");
        let raised: BTreeSet<String> = {
            let snap = self.ready.cortex.snapshot();
            let r = &snap.records[rec];
            r.support
                .iter()
                .filter(|t| {
                    tier_rank(t).unwrap_or(0) > prior
                        && r.provenance.contains(&format!("dream:{t}"))
                })
                .cloned()
                .collect()
        };
        if raised.is_empty() || crate::mutants::active("mcp-dream-rollback-tiers-kept") {
            return if retained_set {
                "partial:set_retained".into()
            } else {
                "skipped:confirmed".into()
            };
        }
        self.ready.cortex.write(|s| {
            let r = &mut s.records[rec];
            r.support.retain(|t| !raised.contains(t));
            r.provenance
                .retain(|p| !raised.iter().any(|t| *p == format!("dream:{t}")));
            let key = r.key().clone();
            s.dirty_slots.insert(key);
        });
        if retained_set {
            "partial:set_retained".into()
        } else {
            "reverted".into()
        }
    }

    /// `retire_current` under the lock: `reverted` or `skipped:already_gone`.
    async fn retire(&self, row: &Slot) -> String {
        let _ws = self.ready.write.lock().await;
        let now = episodes::now();
        match self
            .ready
            .cortex
            .write(|s| s.retire_current(&row.entity, &row.attribute, now))
        {
            Some(_) => "reverted".into(),
            None => "skipped:already_gone".into(),
        }
    }

    /// One journal row's reversal: `(outcome, contender)`.
    async fn reverse(&self, row: &Slot) -> Result<(String, Contender), ToolError> {
        let mut restored = Contender::None;
        let outcome = if row.action == "contested" {
            // The snapshot is released before the resolve, whose store write
            // would otherwise copy the whole store to keep it.
            let parked = self
                .ready
                .cortex
                .snapshot()
                .contenders_for(&row.entity, &row.attribute)
                .iter()
                .any(|c| norm_value(&c.value) == norm_value(row.written()));
            if parked {
                cortex_resolve(
                    self.svc,
                    self.ready,
                    ResolveArgs::new(&row.entity, &row.attribute, false),
                )
                .await?;
                "reverted".into()
            } else {
                "skipped:superseded_by_later".into()
            }
        } else if row.kind == "event" {
            // Chronicle rows are additive-only: the reversal of an insert
            // deletes the exact row the journal names.
            let mut deleted = false;
            if let Some(id) = row
                .chronicle_event_id
                .filter(|_| !crate::mutants::active("mcp-dream-rollback-event-kept"))
            {
                let _ws = self.ready.write.lock().await;
                deleted = crate::txn::run(self.ready.storage.client(), |c| async move {
                    c.execute("DELETE FROM chronicle_events WHERE id = $1", &[&id])
                        .await
                        .map(|count| count > 0)
                })
                .await
                .map_err(internal)?;
            }
            if deleted {
                "reverted".into()
            } else {
                "skipped:already_gone".into()
            }
        } else if matches!(row.action.as_str(), "confirmed" | "member_confirmed") {
            self.restore_confirmed_tiers(row).await
        } else if row.kind == "scalar" {
            match row.action.as_str() {
                "inserted" if row.prev_status.is_none() => {
                    let o = self.retire(row).await;
                    restored = self.restore_contender(row).await?;
                    o
                }
                "superseded" => {
                    let o = self.rewrite_prev(row, &[]).await?;
                    restored = self.restore_contender(row).await?;
                    o
                }
                // The reversal of a two-man promotion restores the previous
                // current; one onto an empty slot reverses like an insert.
                "quarantine_promoted" if row.prev_status.is_none() => self.retire(row).await,
                "quarantine_promoted" => self.rewrite_prev(row, &[]).await?,
                _ => "skipped:no_reversal".into(),
            }
        } else if row.action == "member_added" {
            set_remove(
                self.svc,
                self.ready,
                SetRemoveArgs::new(&row.entity, &row.attribute, row.written()),
            )
            .await?;
            let mut o = "reverted".to_string();
            if row.prev_kind.as_deref() == Some("scalar")
                && row.prev_value.as_deref().is_some_and(|v| !v.is_empty())
            {
                let (survivors, survivor_sources): (Vec<String>, Vec<String>) = {
                    let _ws = self.ready.write.lock().await;
                    let snap = self.ready.cortex.snapshot();
                    let members = snap.members(&row.entity, &row.attribute);
                    (
                        members.iter().map(|m| norm_value(&m.value)).collect(),
                        members
                            .iter()
                            .flat_map(|m| crate::stores::sources::source_tokens(&m.provenance))
                            .collect(),
                    )
                };
                if survivors == [norm_value(row.prev())] {
                    // The sole survivor is the converted scalar: unwind the
                    // one-way scalar-to-set conversion. The scalar comes back
                    // with the member's sources too, so one that backed it
                    // since the conversion (a hand confirm) keeps it (#2377).
                    set_remove(
                        self.svc,
                        self.ready,
                        SetRemoveArgs::new(&row.entity, &row.attribute, row.prev()),
                    )
                    .await?;
                    o = self.rewrite_prev(row, &survivor_sources).await?;
                } else {
                    o = "partial:set_retained".into();
                }
            }
            restored = self.restore_contender(row).await?;
            o
        } else if row.action == "member_removed" {
            let (tiers, carried) = {
                let _ws = self.ready.write.lock().await;
                (self.prev_tiers(row), self.prev_sources(row))
            };
            #[cfg(test)]
            gap::pause("rollback-read").await;
            let mut a = SetAddArgs::new(&row.entity, &row.attribute, row.prev());
            a.confidence = row.prev_confidence_or();
            a.origin = Some(row.prev_support_or_agent());
            a.source = carried;
            let res = set_add(
                self.svc,
                self.ready,
                self.caller,
                self.writer.to_string(),
                a,
            )
            .await?;
            if res.get("action").and_then(Value::as_str) == Some("source_forgotten") {
                // Every note the removed member came from was forgotten
                // (#2387): it stays removed.
                return Ok((SOURCE_FORGOTTEN.into(), restored));
            }
            {
                let _ws = self.ready.write.lock().await;
                if let Some(rec) = self.member_holding(row, row.prev()) {
                    let own: HashSet<String> = [row.prev_support_or_agent()].into();
                    let keep = self.direct_backing(row, rec, &own);
                    self.restore_tiers(rec, tiers.as_ref(), &keep);
                }
            }
            // An assistant-origin member re-added into a set that has since
            // gained a stronger member parks as a contender instead.
            if res.get("action").and_then(Value::as_str) == Some("contested") {
                "partial:member_not_restored".into()
            } else {
                "reverted".into()
            }
        } else {
            "skipped:no_reversal".into()
        };
        Ok((outcome, restored))
    }
}

/// The Python exception class a reversal failure names in its outcome
/// (`partial:error:<class>`).
fn error_class(e: &ToolError) -> &'static str {
    match e {
        ToolError::Invalid(_) | ToolError::Refused { .. } => "ValueError",
        ToolError::FileNotFound(_) => "FileNotFoundError",
        ToolError::Internal(cause) => {
            // The save wrapper takes precedence over its underlying DB error.
            if cause.downcast_ref::<PersistenceError>().is_some() {
                "PersistenceError"
            } else if let Some(db) = cause.downcast_ref::<tokio_postgres::Error>() {
                pg_errors::class(db.code().map(|code| code.code()))
            } else {
                "RuntimeError"
            }
        }
    }
}

/// `dream_rollback(run_id=run_id)`. `run_id` is None when omitted or null,
/// and `Some(None)` for an integer no run id can equal (beyond i64), which
/// is stale as in Python.
pub(crate) async fn rollback(
    svc: &Service,
    ready: &Arc<Ready>,
    caller: &Caller,
    writer: &str,
    run_id: Option<Option<i64>>,
) -> Result<Value, ToolError> {
    let client = ready.storage.client();
    // Pinned under the lock compaction holds, so no compaction between
    // here and the replay purges the history it restores from.
    let (target, _admitted) = {
        let _ws = ready.write.lock().await;
        let target = reads(client, |c| async move { latest_committed(c).await }).await?;
        let admitted = target.as_ref().map(Admitted::pin);
        (target, admitted)
    };
    let Some(target) = target else {
        return Ok(json!({"error": "no_committed_run"}));
    };
    if run_id.is_some_and(|r| r != Some(target.id)) {
        return Ok(json!({"error": "stale_run_id", "latest": target.id}));
    }
    let newer = {
        let _ws = ready.write.lock().await;
        let id = target.id;
        reads(client, |c| async move { newer_than(c, id).await }).await?
    };
    let blocking: Vec<Value> = newer
        .iter()
        .filter(|r| matches!(r.status.as_str(), "failed" | "running"))
        .map(|r| json!({"id": r.id, "status": r.status}))
        .collect();
    if !blocking.is_empty() {
        return Ok(json!({"error": "newer_unjournaled_runs", "runs": blocking}));
    }
    #[cfg(test)]
    gap::pause("rollback-admitted").await;
    let rows = {
        let _ws = ready.write.lock().await;
        let id = target.id;
        reads(client, |c| async move { journal(c, id).await }).await?
    };
    let replay = Replay {
        svc,
        ready,
        caller,
        writer,
        window: Window {
            started_at: target.started_at,
            finished_at: target.finished_at,
            rollback_started: episodes::now(),
        },
    };
    let mut counts: Vec<(String, i64)> = vec![
        ("reverted".into(), 0),
        ("skipped".into(), 0),
        ("partial".into(), 0),
    ];
    let mut details = Vec::new();
    for row in rows.iter().rev() {
        let (outcome, restored) = match replay.reverse(row).await {
            Ok(x) => x,
            Err(e) => {
                eprintln!(
                    "rollback: reversal failed at seq {} ({})",
                    row.seq,
                    super::judge::err_text(&e)
                );
                (
                    format!("partial:error:{}", error_class(&e)),
                    Contender::None,
                )
            }
        };
        let bucket = outcome.split(':').next().unwrap_or("").to_string();
        match counts.iter_mut().find(|(b, _)| *b == bucket) {
            Some((_, n)) => *n += 1,
            None => counts.push((bucket, 1)),
        }
        let mut detail = Map::new();
        detail.insert("seq".into(), json!(row.seq));
        detail.insert("entity".into(), json!(row.entity));
        detail.insert("attribute".into(), json!(row.attribute));
        detail.insert("action".into(), json!(row.action));
        detail.insert("outcome".into(), json!(outcome));
        match restored {
            Contender::Restored(r) => {
                detail.insert("contender_restored".into(), json!(r));
            }
            Contender::Declined(r) => {
                detail.insert("contender_not_restored".into(), json!(r));
                detail.insert(
                    "contender_not_restored_reason".into(),
                    json!("source_forgotten"),
                );
            }
            Contender::None => {}
        }
        details.push(Value::Object(detail));
    }
    {
        let _ws = ready.write.lock().await;
        save_cortex(svc, ready).await?;
        if crate::mutants::active("mcp-dream-rollback-audit-kept") {
            return Ok(json!({"run_id": target.id}));
        }
        let (id, at) = (target.id, episodes::now());
        in_txn(client, |c| async move {
            c.execute(
                "UPDATE dream_runs SET status='rolled_back', rolled_back_at=$1 WHERE id=$2",
                &[&at, &id],
            )
            .await
            .map_err(internal)?;
            Ok(())
        })
        .await?;
    }
    let mut out = Map::new();
    out.insert("run_id".into(), json!(target.id));
    for (b, n) in counts {
        out.insert(b, json!(n));
    }
    out.insert("details".into(), Value::Array(details));
    Ok(Value::Object(out))
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn typed_save_error_survives_context_without_parsing_its_message() {
        let saved =
            anyhow::Error::new(PersistenceError("fixture".into())).context("another diagnostic");
        assert_eq!(error_class(&ToolError::Internal(saved)), "PersistenceError");
        let misleading = internal(anyhow::anyhow!("cortex save failed: fixture"));
        assert_eq!(error_class(&misleading), "RuntimeError");
    }

    #[test]
    fn database_class_uses_sqlstate_and_transport_errors_stay_operational() {
        assert_eq!(pg_errors::class(Some("22012")), "DivisionByZero");
        assert_eq!(pg_errors::class(Some("P0001")), "RaiseException");
        assert_eq!(pg_errors::class(Some("XX000")), "InternalError_");
        assert_eq!(pg_errors::class(Some("22ZZZ")), "DataError");
        assert_eq!(pg_errors::class(Some("P9999")), "ProgrammingError");
        assert_eq!(pg_errors::class(Some("ZZZZZ")), "DatabaseError");
        assert_eq!(pg_errors::class(None), "OperationalError");
    }

    /// The daemon's copy against the library, before it goes: every code of five
    /// digits or capitals, every shorter one up to three, and other text.
    #[test]
    fn old_copy_and_library_agree_on_every_code() {
        use pseudolife_shared::sqlstate::class_name as new;
        let symbols: Vec<u8> = (b'0'..=b'9').chain(b'A'..=b'Z').collect();
        let same = |code: &str| assert_eq!(pg_errors::class(Some(code)), new(code), "{code:?}");
        let count = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let (symbols, count, same) = (&symbols, &count, &same);
            for part in symbols.chunks(9) {
                scope.spawn(move || {
                    for first in part {
                        for rest in 0..36usize.pow(4) {
                            let digit = |place| symbols[rest / 36usize.pow(place) % 36];
                            let code = [*first, digit(3), digit(2), digit(1), digit(0)];
                            same(std::str::from_utf8(&code).unwrap());
                        }
                        count.fetch_add(36usize.pow(4), std::sync::atomic::Ordering::Relaxed);
                    }
                });
            }
        });
        assert_eq!(count.into_inner(), 36usize.pow(5));
        for a in b' '..=b'~' {
            for b in b' '..=b'~' {
                let text = [a, b, b'Z', b'Z', b'Z'];
                let text = std::str::from_utf8(&text).unwrap();
                if text.bytes().any(|c| c.is_ascii_lowercase()) {
                    continue;
                }
                for end in [1, 2, 3, 5] {
                    same(&text[..end]);
                }
            }
        }
        for text in ["", "é", "0é000", "08é", "57P01 ", "57P011"] {
            same(text);
        }
        // The one difference: small letters, which PostgreSQL does not send
        // and psycopg reads as capitals.
        assert_eq!(pg_errors::class(Some("57p01")), "OperationalError");
        assert_eq!(new("57p01"), "AdminShutdown");
    }
}

/// Test seams between a read and the write that acts on it (#2377): a
/// test installs one by name, waits for `reached`, runs a forget while the
/// paused writer holds no lock, then lets it go on. `rollback-read` sits
/// between a rollback's read of a displaced record's sources and its write;
/// `trace-write` between a dream claim's write and its trace. Each fires
/// once, at its own site only, then is gone; nothing else installs one.
#[cfg(test)]
pub(crate) mod gap {
    use std::sync::{Arc, Mutex};

    use tokio::sync::Notify;

    type Hook = (&'static str, Arc<Notify>, Arc<Notify>);

    static HOOK: Mutex<Option<Hook>> = Mutex::new(None);

    /// Arms the seam at `site`: `(reached, go)`.
    pub(crate) fn install(site: &'static str) -> (Arc<Notify>, Arc<Notify>) {
        let (reached, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        *HOOK.lock().expect("gap hook") = Some((site, reached.clone(), go.clone()));
        (reached, go)
    }

    pub(crate) async fn pause(site: &'static str) {
        let hook = {
            let mut slot = HOOK.lock().expect("gap hook");
            match slot.as_ref() {
                Some((at, _, _)) if *at == site => slot.take(),
                _ => None,
            }
        };
        if let Some((_, reached, go)) = hook {
            reached.notify_one();
            go.notified().await;
        }
    }
}
