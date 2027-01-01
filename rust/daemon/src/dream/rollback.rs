//! `memory_dream(action="rollback")`: the undo of the latest committed dream
//! pass, from its v27 pre-image journal (`dream_run_slots`), newest row
//! first (`service_dream.dream_rollback`, 2570-2925). Nothing is deleted but
//! the run's chronicle events. Refused when a newer run is `failed` or
//! `running`, or when `run_id` names anything but the latest committed run.
//! Source traces are kept and the dream cursor is not rewound.
//!
//! The undo works one slot at a time (#2721). For each it holds the write
//! lock once: it replays the slot's rows on a copy (`dream::undo_slot`, which
//! leaves alone what came after the dream), saves the slot and the run's
//! progress in one transaction, and only then publishes the copy. So a slot
//! is undone whole or not at all, in memory and in the bank, and other
//! writes wait for one slot, never for the whole undo. The rows done are
//! kept in the run's `tallies` under [`UNDONE`]: an undo that failed part
//! way leaves the run `committed`, and the next one does the rest. It holds
//! the dream's single flight throughout (`dream::flight`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio_postgres::Client;

use super::undo_slot::{Contender, REMOVED_BY_HAND, Slot, SlotUndo, Stamp, Window};
use crate::episodes::{self, Caller};
use crate::fact_set::{PersistenceError, save_cortex};
use crate::graph_review_tools::actions::{in_txn, reads};
use crate::mcp::dispatch::ToolError;
use crate::service::{Ready, Service};
use crate::stores::cortex::SlotKey;
use crate::stores::cortex_write::norm_value;

fn internal(e: impl Into<anyhow::Error>) -> ToolError {
    ToolError::Internal(e.into())
}

/// The key of `dream_runs.tallies` that lists the journal rows (`seq`) an
/// unfinished undo has done; it goes when the run is marked undone.
const UNDONE: &str = "undone";

/// One `dream_runs` row as the rollback reads it.
struct Run {
    id: i64,
    started_at: f64,
    finished_at: Option<f64>,
    status: String,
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
/// and the journal prune drops those runs before it; every committed run
/// whose undo is unfinished, which that prune spares; and the run of every
/// rollback under way ([`Admitted`]), which replays even if a newer run
/// fails meanwhile. A record one of them displaced is what its rollback
/// restores from, so compaction keeps it (`CortexStore::compact`): without
/// it the restored value's sources, and whether a forget left it with none,
/// would be lost (#2377).
pub(crate) async fn replayable_windows(ready: &Ready) -> Result<Vec<(f64, f64)>, String> {
    let rows = crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query(
            "SELECT started_at, finished_at FROM dream_runs WHERE status = 'running' \
             OR (status = 'committed' AND (tallies ? $1 OR id > COALESCE( \
               (SELECT max(id) FROM dream_runs WHERE status = 'failed'), 0)))",
            &[&UNDONE],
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

/// The answer when nothing is left to undo of the run a caller names: it is
/// undone, or not on record though a later run is (the retention prune took
/// it). Neither names another run, because undoing that one instead would
/// take away a dream nobody asked about.
async fn nothing_left(c: &Client, id: i64) -> Result<Option<Value>, ToolError> {
    let sql = "SELECT (SELECT status FROM dream_runs WHERE id = $1), \
               EXISTS (SELECT 1 FROM dream_runs WHERE id > $1)";
    let row = c.query_one(sql, &[&id]).await.map_err(internal)?;
    let (status, later): (Option<String>, bool) = (row.get(0), row.get(1));
    let (error, detail) = match status.as_deref() {
        Some("rolled_back") => (
            "already_undone",
            format!("Run {id} is undone already; nothing is left to do."),
        ),
        None if later => (
            "run_not_on_record",
            format!(
                "Run {id} is not on record, so there is nothing to undo it from. The retention \
                 prune takes old runs, but never one whose undo has begun and is unfinished: if \
                 you were finishing an undo of run {id}, it is done. Do not undo another run \
                 for it."
            ),
        ),
        _ => return Ok(None),
    };
    Ok(Some(
        json!({"error": error, "run_id": id, "detail": detail}),
    ))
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

/// The run's journal rows an earlier, unfinished undo has not done yet, and
/// how many it did.
async fn journal(c: &Client, id: i64) -> Result<(Vec<Slot>, i64), ToolError> {
    let rows: Vec<(Slot, bool)> = c
        .query(
            &format!(
                "SELECT {ROW_SQL}, COALESCE(r.tallies -> $2::text @> to_jsonb(s.seq), false) \
                 FROM dream_run_slots s JOIN dream_runs r ON r.id = s.run_id \
                 WHERE s.run_id = $1 ORDER BY s.seq"
            ),
            &[&id, &UNDONE],
        )
        .await
        .map_err(internal)?
        .iter()
        .map(|r| (slot_of(r), r.get(13)))
        .collect();
    let done = rows.iter().filter(|(_, done)| *done).count() as i64;
    let left = rows.into_iter().filter(|(_, done)| !done);
    Ok((left.map(|(slot, _)| slot).collect(), done))
}

const ROW_SQL: &str = "s.seq, s.entity, s.attribute, s.kind, s.prev_kind, s.prev_value, \
     s.prev_status, s.prev_confidence::text::double precision, s.prev_support, \
     s.new_value, s.action, s.at, s.chronicle_event_id";

fn slot_of(r: &tokio_postgres::Row) -> Slot {
    Slot {
        seq: r.get(0),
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
    }
}

/// Opens the run's progress before anything is undone: from here to the
/// end of its undo, however many it takes, the retention prune leaves the
/// run and its journal alone (`maintenance::prune_runs`). False when the run
/// is not there to undo any more.
async fn open_progress(c: &Client, id: i64) -> Result<bool, ToolError> {
    let opened = c
        .execute(
            "UPDATE dream_runs SET tallies = jsonb_set(tallies, ARRAY[$2::text], \
             COALESCE(tallies -> $2::text, '[]'::jsonb)) WHERE id = $1 AND status = 'committed'",
            &[&id, &UNDONE],
        )
        .await
        .map_err(internal)?;
    Ok(opened == 1)
}

/// Records that the undo of run `id` has done `rows`, in the transaction
/// that does them.
async fn mark_done(c: &Client, id: i64, rows: &[&Slot]) -> anyhow::Result<()> {
    let seqs = json!(rows.iter().map(|r| r.seq).collect::<Vec<_>>());
    let marked = c
        .execute(
            "UPDATE dream_runs SET tallies = jsonb_set(tallies, ARRAY[$2::text], \
             COALESCE(tallies -> $2::text, '[]'::jsonb) || $3::jsonb) \
             WHERE id = $1 AND status = 'committed'",
            &[&id, &UNDONE, &seqs],
        )
        .await?;
    anyhow::ensure!(marked == 1, "dream run {id} is no longer committed");
    Ok(())
}

/// A COMMIT went unanswered, so the bank may hold what was not published.
/// The next call reads it again first (`Service::init`); nothing more is
/// decided on this copy. Asked under the write lock.
fn in_doubt() -> bool {
    crate::txn::commit_outcome_unknown()
}

/// What became of one journal row.
type Outcome = (String, Contender);

/// The undo under way: the service, the run, the caller.
struct Undo<'a> {
    svc: &'a Service,
    ready: &'a Arc<Ready>,
    caller: &'a Caller,
    writer: &'a str,
    run: i64,
    window: Window,
}

impl Undo<'_> {
    /// Undoes `rows`, newest first, all of one slot: whole, or on an error
    /// not at all. None when the resident copy cannot be trusted
    /// ([`in_doubt`]).
    async fn slot(&self, key: &SlotKey, rows: &[&Slot]) -> Result<Option<Vec<Outcome>>, ToolError> {
        #[cfg(test)]
        gap::pause("rollback-read").await;
        let (ready, db) = (self.ready, self.ready.storage.client());
        let mut ws = ready.write.lock().await;
        if in_doubt() {
            return Ok(None);
        }
        let mut copy = ready.cortex.snapshot().slot_copy(key);
        // A fact forget removes all of this slot's journal rows. A
        // replacement written since then belongs to a different history.
        let run = self.run;
        let seq = rows[0].seq;
        let present = crate::txn::with_client(db, |c| async move {
            c.query_opt(
                "SELECT 1 FROM dream_run_slots WHERE run_id=$1 AND seq=$2",
                &[&run, &seq],
            )
            .await
        })
        .await
        .map_err(internal)?;
        if present.is_none() {
            return Ok(Some(
                rows.iter()
                    .map(|_| ("skipped:deleted_later".into(), Contender::None))
                    .collect(),
            ));
        }
        let named: BTreeSet<i64> = copy
            .store
            .records
            .iter()
            .flat_map(|r| crate::stores::sources::named_entries(&r.provenance))
            .collect();
        let states = crate::fact_set::entry_states(ready, &ws, named.into_iter().collect()).await?;
        // The displaced record brings its embedding; a value whose history
        // is gone, or was saved without one, is embedded again.
        let mut vectors = HashMap::new();
        for row in rows {
            let Some(prev) = row.prev_value.as_deref().filter(|v| !v.is_empty()) else {
                continue;
            };
            let want = norm_value(prev);
            let mut held = copy.store.records.iter();
            if vectors.contains_key(&want)
                || held.any(|r| r.embedding.is_some() && norm_value(&r.value) == want)
            {
                continue;
            }
            let text = format!("{} {} {prev}", row.entity, row.attribute);
            let row = crate::fact_set::embed_held(ready, text.trim().to_string()).await?;
            vectors.insert(want, row);
        }
        let entity = &rows[0].entity;
        let kind = crate::fact_set::entity_kind(&mut ws, db, entity).await?;
        let stamp = Stamp {
            hlc: ready.tick_hlc(),
            now: episodes::now(),
            writer_id: self.writer.to_string(),
            session_id: ws
                .resolve_session(self.caller)
                .map_err(ToolError::Invalid)?,
            freshness_class: crate::freshness::resolve_class(kind.as_deref(), &key.1).to_string(),
        };
        let state = |e| crate::fact_set::state_of(&states, &ws, e);
        let outcomes: Vec<Outcome> = {
            let store = std::mem::take(&mut copy.store);
            let (state, vectors) = (&state, &vectors);
            let mut undo = SlotUndo::new(store, &self.window, state, vectors, stamp);
            let outcomes = rows.iter().map(|row| undo.reverse(row)).collect();
            copy.store = undo.store;
            outcomes
        };
        if copy.store.dirty_slots.is_empty() {
            return Ok(Some(outcomes));
        }
        crate::fact_set::ensure_subject_entity(db, entity)
            .await
            .map_err(internal)?;
        let fail = |e| crate::fact_set::not_saved(self.svc, e);
        let slots = BTreeSet::from([key.clone()]);
        let linked = crate::stores::cortex_sync::linked_rows(db, &copy.store, &slots)
            .await
            .map_err(fail)?;
        let log = ready.cortex.snapshot().log_with(&copy.store);
        let ids = crate::txn::run(db, |c| {
            let (slots, linked, log) = (&slots, &linked, &log);
            async move {
                let ids = crate::stores::cortex_sync::replace_slot_rows(c, slots, linked).await?;
                crate::stores::cortex_sync::save_log(c, log).await?;
                mark_done(c, self.run, rows).await?;
                Ok::<_, anyhow::Error>(ids)
            }
        })
        .await
        .map_err(fail)?;
        drop(linked);
        for (i, id) in ids {
            copy.store.records[i].id = id;
        }
        ready.cortex.write(|s| s.publish_slot(key, copy));
        Ok(Some(outcomes))
    }

    /// Deletes the exact chronicle row a journal row names: chronicle rows
    /// are additive-only, so that is the reversal of an insert.
    async fn event(&self, row: &Slot) -> Result<Option<Vec<Outcome>>, ToolError> {
        let outcome = |o: &str| Some(vec![(o.to_string(), Contender::None)]);
        let Some(id) = row
            .chronicle_event_id
            .filter(|_| !crate::mutants::active("mcp-dream-rollback-event-kept"))
        else {
            return Ok(outcome("skipped:already_gone"));
        };
        let _ws = self.ready.write.lock().await;
        if in_doubt() {
            return Ok(None);
        }
        let deleted = crate::txn::run(self.ready.storage.client(), |c| async move {
            let deleted = c
                .execute("DELETE FROM chronicle_events WHERE id = $1", &[&id])
                .await?;
            if deleted > 0 {
                mark_done(c, self.run, &[row]).await?;
            }
            Ok::<_, anyhow::Error>(deleted > 0)
        })
        .await
        .map_err(internal)?;
        Ok(outcome(if deleted {
            "reverted"
        } else {
            "skipped:already_gone"
        }))
    }
}

/// The class of a database error; one without a code never reached the server.
fn database_class(code: Option<&str>) -> &'static str {
    code.map_or("OperationalError", pseudolife_shared::sqlstate::class_name)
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
                database_class(db.code().map(|code| code.code()))
            } else {
                "RuntimeError"
            }
        }
    }
}

/// Why a row was left alone, for the answer: the outcome names the rule,
/// this says it.
fn why(outcome: &str) -> Option<&'static str> {
    Some(match outcome {
        "skipped:superseded_by_later" => {
            "Something else was written here after the dream; it stays."
        }
        "skipped:also_written_elsewhere" => {
            "The user or an agent wrote this same value as well, or may have; it stays."
        }
        "skipped:deleted_later" => "This slot was deleted after the dream; it stays deleted.",
        REMOVED_BY_HAND => {
            "A list item was removed by hand after this change, so undo left the slot empty. Use memory_history with this entity and attribute to see older values."
        }
        "skipped:already_gone" => "What the dream wrote is not here any more.",
        _ => return None,
    })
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
    // Held to the end: no dream and no other undo works beside this one.
    let _flight = match ready.dream_run.flight.begin_undo() {
        Ok(flight) => flight,
        Err(busy) => return Ok(super::flight::undo_refused(&busy)),
    };
    let client = ready.storage.client();
    // Pinned under the lock compaction holds, so no compaction between
    // here and the replay purges the history it restores from.
    let (target, _admitted) = {
        let _ws = ready.write.lock().await;
        let target = reads(client, |c| async move { latest_committed(c).await }).await?;
        let admitted = target.as_ref().map(Admitted::pin);
        (target, admitted)
    };
    let latest = target.as_ref().map(|t| t.id);
    if let Some(Some(named)) = run_id.filter(|r| *r != latest)
        && let Some(answer) = reads(client, |c| async move { nothing_left(c, named).await }).await?
    {
        return Ok(answer);
    }
    let Some(target) = target else {
        return Ok(json!({"error": "no_committed_run"}));
    };
    let id = target.id;
    if run_id.is_some_and(|r| r != Some(id)) {
        return Ok(json!({"error": "stale_run_id", "latest": id}));
    }
    let newer = reads(client, |c| async move { newer_than(c, id).await }).await?;
    let blocking: Vec<Value> = newer
        .iter()
        .filter(|r| matches!(r.status.as_str(), "failed" | "running"))
        .map(|r| json!({"id": r.id, "status": r.status}))
        .collect();
    if !blocking.is_empty() {
        return Ok(json!({"error": "newer_unjournaled_runs", "runs": blocking}));
    }
    if !in_txn(client, |c| async move { open_progress(c, id).await }).await? {
        // The retention prune took it a moment ago.
        return Ok(json!({"error": "no_committed_run"}));
    }
    #[cfg(test)]
    gap::pause("rollback-admitted").await;
    let (rows, before) = reads(client, |c| async move { journal(c, id).await }).await?;
    let undo = Undo {
        svc,
        ready,
        caller,
        writer,
        run: id,
        window: Window {
            started_at: target.started_at,
            finished_at: target.finished_at,
        },
    };
    // Newest first, and with a slot's newest row all of that slot's.
    let mut outcomes: BTreeMap<i32, Outcome> = BTreeMap::new();
    let mut failed = 0;
    for row in rows.iter().rev() {
        if outcomes.contains_key(&row.seq) {
            continue;
        }
        let key = row.key();
        let unit: Vec<&Slot> = if row.kind == "event" {
            vec![row]
        } else {
            rows.iter()
                .rev()
                .filter(|r| r.kind != "event" && r.key() == key)
                .collect()
        };
        let done = if row.kind == "event" {
            #[cfg(test)]
            gap::pause("event-undo").await;
            undo.event(row).await
        } else {
            undo.slot(&key, &unit).await
        };
        let done = match done {
            Ok(done) => done.ok_or("partial:not_reached".to_string()),
            Err(e) => {
                eprintln!(
                    "rollback: reversal failed at seq {} ({})",
                    row.seq,
                    super::judge::err_text(&e)
                );
                Err(format!("partial:error:{}", error_class(&e)))
            }
        };
        match done {
            Ok(done) => outcomes.extend(unit.iter().map(|r| r.seq).zip(done)),
            Err(outcome) => {
                failed += unit.len();
                let same = unit
                    .iter()
                    .map(|r| (r.seq, (outcome.clone(), Contender::None)));
                outcomes.extend(same);
            }
        }
    }
    // The lock was released between reversals. A forget may have cleared
    // an actor since the snapshot, even after this undo deleted its event.
    // Use only names still in the journal for both partial and final replies.
    let _ws = ready.write.lock().await;
    let mut actors = HashMap::<i32, String>::new();
    if rows.iter().any(|r| r.kind == "event") && !in_doubt() {
        let current = crate::txn::with_client(client, |c| async move {
            c.query(
                "SELECT seq, entity FROM dream_run_slots WHERE run_id = $1 AND kind = 'event'",
                &[&id],
            )
            .await
        })
        .await;
        match current {
            Ok(names) => {
                for name in names {
                    actors.insert(name.get(0), name.get(1));
                }
            }
            Err(_) => eprintln!("rollback: could not refresh event names, omitting them"),
        }
    }
    let mut counts: Vec<(String, i64)> = vec![
        ("reverted".into(), 0),
        ("skipped".into(), 0),
        ("partial".into(), 0),
    ];
    let mut details = Vec::new();
    for row in rows.iter().rev() {
        let Some((outcome, contender)) = outcomes.remove(&row.seq) else {
            continue;
        };
        let bucket = outcome.split(':').next().unwrap_or("").to_string();
        match counts.iter_mut().find(|(b, _)| *b == bucket) {
            Some((_, n)) => *n += 1,
            None => counts.push((bucket, 1)),
        }
        let mut detail = Map::new();
        detail.insert("seq".into(), json!(row.seq));
        let entity = if row.kind == "event" {
            actors.get(&row.seq).map_or("", String::as_str)
        } else {
            &row.entity
        };
        detail.insert("entity".into(), json!(entity));
        detail.insert("attribute".into(), json!(row.attribute));
        detail.insert("action".into(), json!(row.action));
        if let Some(why) = why(&outcome) {
            detail.insert("why".into(), json!(why));
        }
        let outcome = if outcome == REMOVED_BY_HAND {
            "skipped:already_gone"
        } else {
            &outcome
        };
        detail.insert("outcome".into(), json!(outcome));
        match contender {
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
    let mut out = Map::new();
    out.insert("run_id".into(), json!(id));
    for (b, n) in counts {
        out.insert(b, json!(n));
    }
    if before > 0 {
        out.insert("done_by_an_earlier_undo".into(), json!(before));
    }
    out.insert("details".into(), Value::Array(details));
    if failed > 0 {
        let what =
            format!("{failed} of the run's changes are not confirmed undone (partial in details)");
        return Ok(unfinished(out, id, &what));
    }
    let marked = if in_doubt() {
        Err(internal(anyhow::anyhow!("a COMMIT went unanswered")))
    } else {
        finish(svc, ready, id).await
    };
    match marked {
        Ok(None) => return Ok(json!({"run_id": id})),
        Ok(Some(true)) => {}
        Ok(Some(false)) => {
            out.insert("finished".into(), json!(false));
            out.insert(
                "next".into(),
                json!(format!(
                    "Run {id} is no longer committed, so it was not marked rolled_back: see \
                     memory_dream(action=\"runs\")."
                )),
            );
        }
        Err(e) => {
            eprintln!(
                "rollback: marking run {id} failed ({})",
                super::judge::err_text(&e)
            );
            let what = "Every change is undone, but marking the run rolled_back is not confirmed";
            return Ok(unfinished(out, id, what));
        }
    }
    Ok(Value::Object(out))
}

/// Saves what is left of the cortex and marks the run undone, under the
/// caller's write lock. False when the run is not committed any more; None
/// from the mutant that leaves the audit alone.
async fn finish(svc: &Service, ready: &Ready, id: i64) -> Result<Option<bool>, ToolError> {
    save_cortex(svc, ready).await?;
    if crate::mutants::active("mcp-dream-rollback-audit-kept") {
        return Ok(None);
    }
    let at = episodes::now();
    in_txn(ready.storage.client(), |c| async move {
        c.execute(
            "UPDATE dream_runs SET status = 'rolled_back', rolled_back_at = $1, \
             tallies = tallies - $3::text WHERE id = $2 AND status = 'committed'",
            &[&at, &id, &UNDONE],
        )
        .await
        .map_err(internal)
    })
    .await
    .map(|marked| Some(marked == 1))
}

/// The answer of an undo that is not finished: what is open and how to
/// finish it. It names the run, because without one a repeat would undo the
/// dream before it if this one was marked after all.
fn unfinished(mut out: Map<String, Value>, id: i64, what: &str) -> Value {
    out.insert("finished".into(), json!(false));
    out.insert(
        "next".into(),
        json!(format!(
            "{what}. Once the database accepts writes, run memory_dream(action=\"rollback\", \
             run_id={id}): it does the rest and nothing twice, and answers already_undone (or, \
             much later, run_not_on_record) if this undo did finish. Always pass run_id. On \
             stale_run_id a newer dream has finished meanwhile: this run can only be undone \
             after that one. On newer_unjournaled_runs a newer dream failed: this undo cannot be \
             finished while that failed run is on record, and no command clears it. Tell the \
             user, and change nothing by hand."
        )),
    );
    Value::Object(out)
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
        assert_eq!(database_class(Some("22012")), "DivisionByZero");
        assert_eq!(database_class(Some("P0001")), "RaiseException");
        assert_eq!(database_class(Some("XX000")), "InternalError_");
        assert_eq!(database_class(Some("22ZZZ")), "DataError");
        assert_eq!(database_class(Some("P9999")), "ProgrammingError");
        assert_eq!(database_class(Some("ZZZZZ")), "DatabaseError");
        assert_eq!(database_class(None), "OperationalError");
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
