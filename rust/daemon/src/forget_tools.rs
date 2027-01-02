//! `memory_forget` (spec FG1-FG16): `mcp_server.memory_forget` over the four
//! stores. Scope `memory` is `service.delete` → `CMS.delete_entries` with the
//! `_forget_entries_locked` cascade (`storage/postgres.py`
//! `forget_entry_ids`, `retire_lessons_for_entries`); `fact` is
//! `service.cortex_forget` (a hard delete); `world` and `lesson` are
//! `service.world_forget` / `service.lesson_forget` (a retire with an
//! audit row each).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};

use crate::episodes::{self, WriteState};
use crate::graph_review_tools::slots::{SlotChange, Staged, Store};
use crate::mcp::dispatch::{ToolCall, ToolError, ToolFuture};
use crate::service::{Ready, Service};
use crate::store::py_strip;
use crate::stores::cortex::{SlotKey, norm_key, slot_key};
use crate::stores::lessons::SOURCE_FORGOTTEN;

const FILTERS: [&str; 5] = ["text", "substring", "source", "episode", "tag"];
const NOTHING_DELETED: &str =
    "Nothing deleted: no entry matched every filter (filters AND-combine).";
const NOTHING_REMOVED: &str = "Nothing removed: no slot matches this entity/attribute.";
/// `_DIGEST_CURSOR_KEY` (`service_dream.py`).
const DIGEST_CURSOR_KEY: &str = "session_digest_cursor";

fn internal(e: impl std::fmt::Display) -> ToolError {
    ToolError::Internal(anyhow::anyhow!(e.to_string()))
}

/// The tools this module serves on `/mcp` (`mcp::dispatch::registry`).
pub fn mcp_tools() -> Vec<(&'static str, crate::mcp::dispatch::ToolFn)> {
    vec![("memory_forget", mcp_memory_forget)]
}

fn opt_str<'a>(a: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str)
}

#[allow(clippy::result_large_err)]
fn validate_delete_filters(a: &Map<String, Value>) -> Result<(), ToolError> {
    for field in FILTERS {
        if a.get(field).is_some_and(|v| !v.is_null() && !v.is_string()) {
            return Err(ToolError::Invalid(format!(
                "Delete filter '{field}' must be a string; supply a string or omit the filter."
            )));
        }
    }
    Ok(())
}

/// `memory_forget` on the MCP surface (`mcp_server.py:2098-2156`): the
/// selector checks, then the scope's service body, detached from the
/// request under the service lock.
fn mcp_memory_forget<'a>(app: &'a crate::http::App, call: ToolCall<'a>) -> ToolFuture<'a> {
    Box::pin(async move {
        let a = call.args;
        let scope = opt_str(a, "scope").unwrap_or("").to_string();
        if scope == "memory" {
            // `any((text, substring, source, episode, tag))`: empty strings
            // are no filter here, but still filters below.
            if !FILTERS
                .iter()
                .any(|k| opt_str(a, k).is_some_and(|v| !v.is_empty()))
            {
                return Ok(json!({"error": "filter_required", "filters": FILTERS}));
            }
        } else if opt_str(a, "entity").is_none_or(str::is_empty) {
            return Ok(json!({"error": "entity_required", "scope": scope}));
        }
        let ready = app.service.ensure_init().await.map_err(internal)?;
        let svc = app.service.clone();
        let args = a.clone();
        let r2 = ready.clone();
        ready
            .writes
            .spawn(async move { forget(&svc, &r2, &scope, &args).await })
            .await
            .map_err(internal)?
    })
}

/// The write lock for a forget, which chooses what goes from memory. The
/// save it waited behind may have been cut off after its COMMIT landed and
/// before memory showed it, so memory is then read from the bank first
/// (#2778). When that fails nothing is chosen and nothing changes.
async fn write_lock<'a>(
    svc: &Service,
    ready: &'a Ready,
) -> Result<tokio::sync::MutexGuard<'a, WriteState>, ToolError> {
    let mut ws = ready.write.lock().await;
    svc.reread_locked(ready, &mut ws).await.map_err(|e| {
        eprintln!("forget refused, nothing changed: {e}");
        ToolError::refused(
            "earlier_save_unconfirmed",
            Some(
                "Nothing was forgotten, because the database has not confirmed an earlier save \
                 and could not be read to see what it holds. Make the same call again: the \
                 daemon first reads what was saved.",
            ),
        )
    })?;
    Ok(ws)
}

async fn forget(
    svc: &Arc<Service>,
    ready: &Arc<Ready>,
    scope: &str,
    a: &Map<String, Value>,
) -> Result<Value, ToolError> {
    let mut out = match scope {
        "memory" => delete(svc, ready, a).await?,
        _ => {
            let entity = opt_str(a, "entity").unwrap_or("");
            let attribute = opt_str(a, "attribute");
            match scope {
                "fact" => cortex_forget(svc, ready, entity, attribute).await?,
                "world" => world_forget(svc, ready, entity, attribute).await?,
                _ => lesson_forget(svc, ready, entity, attribute).await?,
            }
        }
    };
    let (count_key, note) = if scope == "memory" {
        let note = if opt_str(a, "episode").is_some() {
            "Nothing deleted. The episode filter requires the full episode ID, and an entry \
             must match every filter."
        } else {
            NOTHING_DELETED
        };
        ("deleted_count", note)
    } else {
        ("removed", NOTHING_REMOVED)
    };
    if let Some(m) = out.as_object_mut()
        && m.get(count_key).and_then(Value::as_i64) == Some(0)
        && !m.contains_key("error")
        && !m.contains_key("note")
    {
        m.insert("note".into(), json!(note));
    }
    Ok(out)
}

// ── scope memory ─────────────────────────────────────────────────────────

/// One resident entry, as the cascade reads it.
struct Doomed {
    id: i64,
    text: String,
    source: String,
    episode_id: Option<String>,
    superseded: bool,
}

/// `service.delete` (`service.py:3325-3396`) over `CMS.delete_entries`
/// (`cms.py:2618-2707`).
pub(crate) async fn delete(
    svc: &Service,
    ready: &Arc<Ready>,
    a: &Map<String, Value>,
) -> Result<Value, ToolError> {
    let cfg = &svc.config.memory;
    validate_delete_filters(a)?;
    let threshold = cfg.delete_confirm_threshold;
    let confirm = a
        .get("confirm_bulk")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_removed =
        (!confirm && threshold > 0 && !crate::mutants::active("mcp-forget-no-bulk-guard"))
            .then_some(threshold);
    let tag_norm = opt_str(a, "tag").map(|t| py_strip(t).to_lowercase());

    let mut ws = write_lock(svc, ready).await?;
    // Match first, mutate second, bands in configured order.
    let matches: Vec<Doomed> = {
        let bank = ready.bank.read().expect("bank lock");
        let band_pos = |name: &str| cfg.bands.iter().position(|b| b == name).unwrap_or(0);
        let mut hits = Vec::new();
        for (i, e) in bank.entries.iter().enumerate() {
            let equal = |key: &str, actual: Option<&str>| {
                a.get(key)
                    .filter(|v| !v.is_null())
                    .is_none_or(|v| v.as_str().is_some_and(|s| actual == Some(s)))
            };
            if !equal("text", Some(&e.text)) {
                continue;
            }
            if let Some(v) = a.get("substring").filter(|v| !v.is_null()) {
                let Some(s) = v.as_str() else {
                    let kind = match v {
                        Value::Bool(_) => "bool",
                        Value::Number(n) if n.to_string().contains(['.', 'e', 'E']) => "float",
                        Value::Number(_) => "int",
                        Value::Array(_) => "list",
                        _ => "dict",
                    };
                    return Err(internal(format!(
                        "'in <string>' requires string as left operand, not {kind}"
                    )));
                };
                if !e.text.contains(s) {
                    continue;
                }
            }
            if equal("source", Some(&e.source))
                && equal("episode", e.episode_id.as_deref())
                && tag_norm
                    .as_deref()
                    .is_none_or(|t| e.tags.iter().any(|x| x.as_str() == Some(t)))
            {
                hits.push(i);
            }
        }
        hits.sort_by_key(|&i| (band_pos(&bank.entries[i].band), i));
        hits.iter()
            .map(|&i| {
                let e = &bank.entries[i];
                Doomed {
                    id: e.id,
                    text: e.text.clone(),
                    source: e.source.clone(),
                    episode_id: e.episode_id.clone(),
                    superseded: e.superseded_at.is_some(),
                }
            })
            .collect()
    };
    if let Some(limit) = max_removed
        && matches.len() as i64 > limit
    {
        let texts: Vec<&str> = matches.iter().take(20).map(|d| d.text.as_str()).collect();
        return Ok(json!({
            "deleted_count": 0,
            "error": "bulk_confirm_required",
            "would_delete": matches.len(),
            "threshold": limit,
            "sample_texts": texts,
            "hint": "pass confirm_bulk=true to remove them",
        }));
    }
    let (retained, changed, facts_retired, kept_unattributed, forgotten) = if matches.is_empty() {
        Default::default()
    } else {
        forget_entries(svc, ready, &ws, &matches).await?
    };
    let removed: Vec<&Doomed> = matches
        .iter()
        .filter(|d| !retained.contains(&d.id))
        .collect();
    // The entries and digests this forget removed or retired, so a writer
    // that read a token before it can tell them from a capacity drop.
    ws.forgotten_entries.extend(forgotten);
    {
        let gone: HashSet<i64> = removed.iter().map(|d| d.id).collect();
        let mut bank = ready.bank.write().expect("bank lock");
        for i in (0..bank.entries.len()).rev() {
            if gone.contains(&bank.entries[i].id) {
                bank.remove(i);
            } else if changed.previews.contains(&bank.entries[i].id) {
                bank.entries[i].superseded_by_text = Some(String::new());
            }
        }
    }
    // `_refresh_source_retired_lessons_locked` after the resident delete: a
    // failure never fails the committed forget; the refresh stays pending
    // and runs before the next lesson read or save.
    if changed.lessons_retired && !crate::mutants::active("mcp-forget-lessons-stale") {
        LESSON_REFRESH_PENDING.store(true, Ordering::SeqCst);
        if let Err(e) = ensure_lessons_refreshed(ready).await {
            eprintln!("forget committed; lesson refresh pending ({e})");
        }
    }
    let texts: Vec<&str> = removed.iter().take(20).map(|d| d.text.as_str()).collect();
    let mut out = json!({"deleted_count": removed.len(), "deleted_texts": texts});
    if changed.events_deleted > 0 {
        out["events_deleted_count"] = json!(changed.events_deleted);
    }
    if !changed.previews.is_empty() {
        out["previews_cleared_count"] = json!(changed.previews.len());
    }
    // The facts the forget left without a source and retired (#2377), named
    // so the caller sees what left its lists and slots; absent when none.
    if !facts_retired.is_empty() {
        out["facts_retired_count"] = json!(facts_retired.len());
        out["facts_retired"] = json!(facts_retired.iter().take(20).collect::<Vec<_>>());
    }
    // Facts whose sources are not fully known (recorded before records
    // named their sources, or merged with something of unknown source) are
    // never retired by a forget (#2377): the ones it touched are named
    // instead, with the calls that remove them by hand; absent when none.
    if !kept_unattributed.is_empty() {
        out["facts_kept_unattributed_count"] = json!(kept_unattributed.len());
        out["facts_kept_unattributed"] =
            json!(kept_unattributed.iter().take(20).collect::<Vec<_>>());
        out["facts_kept_unattributed_hint"] = json!(KEPT_UNATTRIBUTED_HINT);
    }
    Ok(out)
}

/// The hint beside `facts_kept_unattributed`: the calls that remove such a
/// fact by hand.
pub(crate) const KEPT_UNATTRIBUTED_HINT: &str = "Pseudolife does not know every note \
    that supplied these facts, so forgetting a note never retires them, and some may not \
    come from the forgotten note at all. To remove one: \
    memory_set_remove(entity, attribute, member) for a list member, or \
    memory_fact_set(entity, attribute, value) to replace a single value (history kept), \
    or memory_forget(scope=\"fact\", entity, attribute) to delete that slot with its \
    history.";

/// `_load_digest_cursor` (`service_dream.py:3197-3210`) and the cascade's
/// `regenerate` union: the cursor the forget writes back.
fn digest_cursor(raw: Option<Value>, regenerate: &BTreeSet<String>) -> Result<Value, String> {
    let mut cur = Map::new();
    let mut existing: Vec<Value> = Vec::new();
    match raw {
        Some(Value::Object(raw)) => {
            let ts = match raw.get("ts") {
                None => 0.0,
                Some(Value::Number(n)) => {
                    n.to_string().parse::<f64>().map_err(|e| e.to_string())?
                }
                Some(Value::Bool(b)) => f64::from(u8::from(*b)),
                Some(Value::String(s)) => py_strip(s)
                    .parse::<f64>()
                    .map_err(|_| format!("could not convert string to float: {s:?}"))?,
                Some(other) => {
                    return Err(format!("float() argument must be a number, not {other}"));
                }
            };
            cur.insert("ts".into(), json!(ts));
            let retry = match raw.get("retry") {
                None => Value::Object(Map::new()),
                Some(Value::Object(m)) => Value::Object(m.clone()),
                Some(other) => return Err(format!("cannot convert retry to dict: {other}")),
            };
            cur.insert("retry".into(), retry);
            for key in ["regenerate", "context_deferred"] {
                if let Some(v) = raw.get(key) {
                    let items = match v {
                        Value::Array(a) => a.clone(),
                        Value::Object(m) => m.keys().map(|k| json!(k)).collect(),
                        Value::String(s) => s.chars().map(|c| json!(c.to_string())).collect(),
                        other => return Err(format!("{other} is not iterable")),
                    };
                    if key == "regenerate" {
                        existing = items.clone();
                    }
                    cur.insert(key.into(), Value::Array(items));
                }
            }
        }
        _ => {
            cur.insert("ts".into(), json!(0.0));
            cur.insert("retry".into(), Value::Object(Map::new()));
        }
    }
    // sorted(set(cur.get("regenerate", [])) | (roots & surviving_roots))
    let mut all: BTreeSet<String> = regenerate.clone();
    for v in existing {
        match v {
            Value::String(s) => {
                all.insert(s);
            }
            other => return Err(format!("'<' not supported for {other}")),
        }
    }
    cur.insert(
        "regenerate".into(),
        Value::Array(all.into_iter().map(Value::String).collect()),
    );
    Ok(Value::Object(cur))
}

/// What the forget transaction changed.
#[derive(Default)]
struct Forgotten {
    events_deleted: u64,
    previews: HashSet<i64>,
    /// Whether any lesson retired (`_lesson_source_refresh`).
    lessons_retired: bool,
}

/// What forget knows about records of unknown source (#2377): one written
/// before records named their sources, or one merged with such a record
/// (`stores::sources`). The slots whose every live trace is a forgotten
/// entry, named by the smallest, as the slot cascade before #2377 found
/// them to retire.
#[derive(Default)]
pub(crate) struct OldContext {
    pub traced_only: HashMap<(String, String), i64>,
}

/// The old-record rule, the maintainer's choice for #2377: a record of
/// unknown source is never retired by a forget, whatever traces or tokens
/// say. A current one the forgotten entries touched (its slot traced only
/// by them, the record the slot cascade would have retired, or a token
/// naming one of them) is named in the answer instead, so the caller can
/// remove it by hand; `entry:<id>` tokens on such a record never make its
/// source set known, and only `stores::sources` reads them.
pub(crate) fn old_record_touched(
    rec: &crate::stores::cortex::CortexRecord,
    forgotten: &BTreeSet<i64>,
    ctx: &OldContext,
) -> bool {
    rec.status == "current"
        && (ctx
            .traced_only
            .contains_key(&(rec.key.0.clone(), rec.key.1.clone()))
            || crate::stores::sources::names_any(&rec.provenance, forgotten))
}

/// One record a forget retires, by the identity both halves share: a
/// scalar or contender is unique per slot and status, a member by its
/// normalised value: `cortex_sync` writes `value_norm` as `norm_value` does
/// today, and a row an older build wrote keeps the form it hydrated with,
/// so both are matched.
#[derive(Clone, Debug)]
pub(crate) struct RecordId {
    pub index: usize,
    pub entity_norm: String,
    pub attribute_norm: String,
    pub kind: String,
    pub status: String,
    pub value_norm: Option<Vec<String>>,
}

/// The forget's fact plan, computed once from the resident cortex and
/// applied to both halves.
#[derive(Default)]
pub(crate) struct Plan {
    /// Each retiring record, with the forgotten entry its reason names.
    pub retire: Vec<(RecordId, i64)>,
    /// Every record that names a forgotten entry, of any status (kept,
    /// retiring, or history a rollback could restore): the token is
    /// removed, so no record names an entry that no longer exists.
    pub strip: Vec<usize>,
    /// The records of `strip` the forget leaves with no live source at all
    /// (`stores::sources::left_unsourced`), retiring or not: each gains
    /// `sources_forgotten` once its tokens are removed.
    pub mark: Vec<usize>,
    /// The forgotten entries' `entry:<id>` tokens.
    pub tokens: Vec<String>,
    /// `entry:<id>` of each entry a record in `strip` names outside the
    /// forgotten ones that is still live: what PostgreSQL's half of `mark`
    /// counts as a remaining source, so both halves mark the same records.
    pub live_tokens: Vec<String>,
    /// `{entity, attribute, value}` of each retiring record, for the answer.
    pub named: Vec<Value>,
    /// The same for each current record of unknown source the forget
    /// touched and kept ([`old_record_touched`]).
    pub kept_unattributed: Vec<Value>,
    journal: JournalScrub,
}

/// The journal names the note behind the operation, not the sources of
/// the previous value. Keep either side only where a record in this slot
/// still backs that value. This never transfers sources between records.
#[derive(Default)]
struct JournalScrub {
    previous: Vec<i64>,
    written: Vec<i64>,
}

async fn journal_rows(
    client: &tokio_postgres::Client,
    forgotten: &BTreeSet<i64>,
    touched: &mut BTreeSet<SlotKey>,
) -> Result<Vec<(SlotKey, tokio_postgres::Row)>, tokio_postgres::Error> {
    let ids: Vec<_> = forgotten.iter().copied().collect();
    let (traces, rows) = crate::txn::with_client(client, |c| async move {
        let traces = c
            .query(
                "SELECT entity_norm, attribute_norm FROM memory_traces WHERE entry_id=ANY($1)",
                &[&ids],
            )
            .await?;
        let rows = c
            .query(
                "SELECT id, entity, attribute, prev_value, new_value, src_entry_id, \
                        entity_norm, attribute_norm \
                 FROM dream_run_slots WHERE kind <> 'event'",
                &[],
            )
            .await?;
        Ok::<_, tokio_postgres::Error>((traces, rows))
    })
    .await?;
    let traced: HashSet<SlotKey> = traces.iter().map(|r| (r.get(0), r.get(1))).collect();
    touched.extend(traced.iter().cloned());
    let rows: Vec<_> = rows
        .into_iter()
        .map(|row| {
            // A trace has no original spelling. An older bank may only
            // have it under the name stored with this row. Follow both
            // links but compare support under the name undo uses today.
            let key = slot_key(row.get(1), row.get(2));
            if traced.contains(&(row.get(6), row.get(7)))
                || row
                    .get::<_, Option<i64>>(5)
                    .is_some_and(|id| forgotten.contains(&id))
            {
                touched.insert(key.clone());
            }
            (key, row)
        })
        .collect();
    Ok(rows)
}

fn journal_scrub(
    rows: Vec<(SlotKey, tokio_postgres::Row)>,
    touched: &BTreeSet<SlotKey>,
    store: &crate::stores::cortex::CortexStore,
    forgotten: &BTreeSet<i64>,
    live: &HashSet<i64>,
) -> JournalScrub {
    use crate::stores::cortex_write::norm_value;
    use crate::stores::sources::{Verdict, verdict};

    let mut kept = HashMap::new();
    for r in &store.records {
        if touched.contains(&r.key)
            && verdict(&r.provenance, forgotten, |id| live.contains(&id)) == Verdict::Keep
        {
            kept.entry(&r.key)
                .or_insert_with(HashSet::new)
                .insert(norm_value(&r.value));
        }
    }
    let mut scrub = JournalScrub::default();
    for (key, row) in rows {
        if !touched.contains(&key) {
            continue;
        }
        let backed = kept.get(&key);
        for (column, remove) in [(3, &mut scrub.previous), (4, &mut scrub.written)] {
            if let Some(value) = row.get::<_, Option<&str>>(column)
                && !backed.is_some_and(|values| values.contains(&norm_value(value)))
            {
                remove.push(row.get(0));
            }
        }
    }
    scrub
}

fn record_id(s: &crate::stores::cortex::CortexStore, i: usize) -> RecordId {
    let r = &s.records[i];
    let kind = if r.kind.is_empty() {
        "scalar"
    } else {
        r.kind.as_str()
    };
    RecordId {
        index: i,
        entity_norm: r.key.0.clone(),
        attribute_norm: r.key.1.clone(),
        kind: kind.to_string(),
        status: r.status.clone(),
        value_norm: (kind == "member").then(|| {
            let mut forms = vec![crate::stores::cortex_write::norm_value(&r.value)];
            if let Some(stored) = r.value_norm.as_ref().filter(|v| !v.is_empty())
                && !forms.contains(stored)
            {
                forms.push(stored.clone());
            }
            forms
        }),
    }
}

/// The plan for forgetting `forgotten` (the deleted entries and the
/// digests this forget retires): each current or contested record with a
/// known source set follows the token rule (`stores::sources::verdict`);
/// each of unknown source is kept, and named when the forget touched it.
/// Every record naming a forgotten entry loses that token, history
/// included, since a rollback or a contender's re-park can make a
/// superseded or removed record current again; a record left with no live
/// source is marked so. `live(id)` answers whether an entry outside
/// `forgotten` still exists unsuperseded.
pub(crate) fn plan_retirement(
    s: &crate::stores::cortex::CortexStore,
    forgotten: &BTreeSet<i64>,
    live: impl Fn(i64) -> bool,
    ctx: &OldContext,
) -> Plan {
    use crate::stores::sources::{
        Verdict, entry_token, forgotten_tokens, left_unsourced, named_entries, names_any, verdict,
    };
    let mut plan = Plan {
        tokens: forgotten_tokens(forgotten),
        ..Plan::default()
    };
    let mut live_named = BTreeSet::new();
    for (i, r) in s.records.iter().enumerate() {
        if names_any(&r.provenance, forgotten) {
            plan.strip.push(i);
            if left_unsourced(&r.provenance, forgotten, &live) {
                plan.mark.push(i);
            }
            live_named.extend(
                named_entries(&r.provenance)
                    .into_iter()
                    .filter(|e| !forgotten.contains(e) && live(*e)),
            );
        }
        if !matches!(r.status.as_str(), "current" | "contested") {
            continue;
        }
        let mut old = false;
        let retire = match verdict(&r.provenance, forgotten, &live) {
            Verdict::Retire(source) => Some(source),
            Verdict::Keep => None,
            Verdict::Old => {
                old = true;
                None
            }
        };
        let name = || json!({"entity": r.entity, "attribute": r.attribute, "value": r.value});
        if old && old_record_touched(r, forgotten, ctx) {
            plan.kept_unattributed.push(name());
        }
        if let Some(source) = retire {
            plan.retire.push((record_id(s, i), source));
            plan.named.push(name());
        }
    }
    plan.live_tokens = live_named.into_iter().map(entry_token).collect();
    plan
}

/// Which of the `dirty` slots have `facts` rows that
/// name any of `tokens` (`entry:<id>` of the forgotten entries): what
/// PostgreSQL may hold of them that the resident cortex has already moved
/// past (a slot forgotten by hand whose save failed holds no resident
/// record at all). Looked up by slot, on the slot index.
async fn stored_slots_naming(
    client: &tokio_postgres::Client,
    dirty: &[crate::stores::cortex::SlotKey],
    tokens: &[String],
) -> Result<Vec<crate::stores::cortex::SlotKey>, tokio_postgres::Error> {
    if tokens.is_empty() || dirty.is_empty() {
        return Ok(Vec::new());
    }
    let entities: Vec<&str> = dirty.iter().map(|k| k.0.as_str()).collect();
    let attributes: Vec<&str> = dirty.iter().map(|k| k.1.as_str()).collect();
    crate::txn::with_client(client, |c| async move {
        c.query(
            "SELECT DISTINCT f.entity_norm, f.attribute_norm \
             FROM unnest($1::text[], $2::text[]) AS d(entity_norm, attribute_norm) \
             JOIN facts f ON f.entity_norm = d.entity_norm \
             AND f.attribute_norm = d.attribute_norm \
             WHERE f.provenance ?| $3::text[]",
            &[&entities, &attributes, &tokens],
        )
        .await
    })
    .await
    .map(|rows| rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// Which of `ids` are entries that exist and are not superseded.
async fn live_entries(
    client: &tokio_postgres::Client,
    ids: &[i64],
) -> Result<HashSet<i64>, tokio_postgres::Error> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    crate::txn::with_client(client, |c| async move {
        Ok(c.query(
            "SELECT id FROM entries WHERE id = ANY($1) AND superseded_at IS NULL",
            &[&ids],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
    })
    .await
}

/// The old-record context: every slot whose live traces are all forgotten
/// (named by its smallest forgotten trace, as the SQL half always named
/// it).
async fn old_context(
    client: &tokio_postgres::Client,
    forgotten: &[i64],
) -> Result<OldContext, tokio_postgres::Error> {
    crate::txn::with_client(client, |c| async move {
        let mut ctx = OldContext::default();
        for row in c
            .query(
                "SELECT t.entity_norm, t.attribute_norm, MIN(t.entry_id) \
                 FROM memory_traces t WHERE t.entry_id = ANY($1) \
                 AND NOT EXISTS ( \
                  SELECT 1 FROM memory_traces s \
                  JOIN entries e ON e.id = s.entry_id \
                  WHERE s.entity_norm = t.entity_norm \
                  AND s.attribute_norm = t.attribute_norm \
                  AND NOT (s.entry_id = ANY($1)) \
                  AND e.superseded_at IS NULL) \
                 GROUP BY t.entity_norm, t.attribute_norm",
                &[&forgotten],
            )
            .await?
        {
            ctx.traced_only.insert((row.get(0), row.get(1)), row.get(2));
        }
        Ok(ctx)
    })
    .await
}

enum Fail {
    Db(tokio_postgres::Error),
    /// A `RuntimeError` (an incomplete write); rolled back.
    Runtime(&'static str),
}

impl From<tokio_postgres::Error> for Fail {
    fn from(e: tokio_postgres::Error) -> Self {
        Fail::Db(e)
    }
}

/// `_forget_entries_locked` (`service.py:3264-3323`): the synchronous
/// cascade before the resident delete. Returns the matched digests kept as
/// retired history, whether lessons retired, and the facts it retired and
/// the facts of unknown source it kept (#2377).
async fn forget_entries(
    svc: &Service,
    ready: &Arc<Ready>,
    ws: &WriteState,
    matches: &[Doomed],
) -> Result<(HashSet<i64>, Forgotten, Vec<Value>, Vec<Value>, Vec<i64>), ToolError> {
    let root_of = |episode_id: Option<&str>| -> Option<String> {
        let mut ep = episode_id.and_then(|id| ws.log.get(id))?;
        let mut seen = HashSet::new();
        while let Some(parent) = ep.parent_id.as_deref() {
            if !seen.insert(ep.id.clone()) {
                break;
            }
            match ws.log.get(parent) {
                Some(p) => ep = p,
                None => return None,
            }
        }
        Some(ep.id.clone())
    };
    let roots: BTreeSet<String> = matches
        .iter()
        .filter_map(|d| root_of(d.episode_id.as_deref()))
        .collect();
    // A source/bulk forget retires matching digests as history too.
    let has_source = matches.iter().any(|d| d.source != "digest");
    let retained: HashSet<i64> = matches
        .iter()
        .filter(|d| {
            has_source
                && d.source == "digest"
                && (d.superseded || d.episode_id.as_ref().is_some_and(|e| roots.contains(e)))
                && !crate::mutants::active("mcp-forget-delete-digests")
        })
        .map(|d| d.id)
        .collect();
    let ids: Vec<i64> = matches
        .iter()
        .filter(|d| !retained.contains(&d.id))
        .map(|d| d.id)
        .collect();
    if ids.is_empty() {
        return Ok(Default::default());
    }
    let client = ready.storage.client();
    let matched: HashSet<i64> = matches.iter().map(|d| d.id).collect();
    let (surviving_roots, digests): (BTreeSet<String>, Vec<i64>) = {
        let bank = ready.bank.read().expect("bank lock");
        let surviving = bank
            .entries
            .iter()
            .filter(|e| !matched.contains(&e.id) && e.source != "digest")
            .filter_map(|e| root_of(e.episode_id.as_deref()))
            .collect();
        let digests = bank
            .entries
            .iter()
            .filter(|e| {
                e.source == "digest"
                    && e.episode_id.as_ref().is_some_and(|ep| roots.contains(ep))
                    && e.superseded_at.is_none()
                    && (!matched.contains(&e.id) || retained.contains(&e.id))
            })
            .map(|e| e.id)
            .collect();
        (surviving, digests)
    };
    let raw_cursor: Option<Value> = crate::txn::with_client(client, |c| async move {
        c.query_opt(
            "SELECT value FROM meta WHERE key = $1",
            &[&DIGEST_CURSOR_KEY],
        )
        .await
    })
    .await
    .map_err(internal)?
    .map(|r| r.get(0));
    let regenerate: BTreeSet<String> = roots.intersection(&surviving_roots).cloned().collect();
    let cursor = digest_cursor(raw_cursor, &regenerate).map_err(ToolError::Invalid)?;
    let now = episodes::now();
    // The facts plan (#2377), once, from the resident cortex: the next save
    // persists it, and it holds records whose own save failed. The write
    // lock is held from here to the publication below, so nothing moves.
    // The digests this forget retires are forgotten with the entries: they
    // no longer support anything afterwards.
    let forgotten: BTreeSet<i64> = ids.iter().chain(digests.iter()).copied().collect();
    let forgotten_ids: Vec<i64> = forgotten.iter().copied().collect();
    let ctx = old_context(client, &forgotten_ids)
        .await
        .map_err(internal)?;
    // Save only pending changes that belong to these notes.
    let (dirty, mut touched): (Vec<_>, BTreeSet<SlotKey>) = {
        let snap = ready.cortex.snapshot();
        let touched = snap
            .records
            .iter()
            .filter(|r| crate::stores::sources::names_any(&r.provenance, &forgotten))
            .map(|r| r.key.clone())
            .collect();
        (snap.dirty_slots.iter().cloned().collect(), touched)
    };
    if !dirty.is_empty() {
        let tokens = crate::stores::sources::forgotten_tokens(&forgotten);
        touched.extend(
            stored_slots_naming(client, &dirty, &tokens)
                .await
                .map_err(internal)?,
        );
    }
    let rows = journal_rows(client, &forgotten, &mut touched)
        .await
        .map_err(internal)?;
    if let Err(e) = crate::fact_set::save_slots(ready, Some(&touched)).await {
        svc.persist_errors.fetch_add(1, Ordering::Relaxed);
        eprintln!("Cortex save failed (NOT durably persisted): {e:#}");
        return Err(ToolError::refused(
            "pending_save_failed",
            Some(
                "Pseudolife deleted nothing because it could not confirm that related changes were saved. Try forgetting the note again.",
            ),
        ));
    }
    // Liveness from PostgreSQL, as the slot cascade read it: every other
    // entry a record naming a forgotten one names, of any status (history
    // too is marked when left with no source), still there and not
    // superseded.
    let snap = ready.cortex.snapshot();
    let named: Vec<i64> = snap
        .records
        .iter()
        .filter(|r| crate::stores::sources::names_any(&r.provenance, &forgotten))
        .flat_map(|r| crate::stores::sources::named_entries(&r.provenance))
        .filter(|e| !forgotten.contains(e))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let live = live_entries(client, &named).await.map_err(internal)?;
    let mut plan = plan_retirement(&snap, &forgotten, |e| live.contains(&e), &ctx);
    plan.journal = journal_scrub(rows, &touched, &snap, &forgotten, &live);
    // The plan owns what it needs; a snapshot kept past here would make the
    // resident write below clone the whole cortex.
    drop(snap);
    let changed = forget_entry_ids(client, &ids, &digests, &cursor, &plan, now)
        .await
        .map_err(|e| match e {
            Fail::Db(e) => internal(e),
            Fail::Runtime(m) => internal(m),
        })?;

    // Publication of what committed: the resident cortex, the digests, and
    // the lessons the cascade retired.
    if !crate::mutants::active("mcp-forget-cortex-stale") {
        ready.cortex.write(|c| {
            let retire: Vec<(usize, i64)> =
                plan.retire.iter().map(|(r, s)| (r.index, *s)).collect();
            c.retire_records(&retire, now);
            c.strip_tokens(&plan.strip, &plan.tokens);
            c.mark_sources_forgotten(&plan.mark);
        });
    }
    {
        let by_text = format!("forgotten source entry {}", ids[0]);
        let wanted: HashSet<i64> = digests.iter().copied().collect();
        let mut bank = ready.bank.write().expect("bank lock");
        for e in bank.entries.iter_mut().filter(|e| wanted.contains(&e.id)) {
            e.superseded_at = Some(now);
            e.superseded_by_text = Some(by_text.clone());
        }
    }
    Ok((
        retained,
        changed,
        plan.named,
        plan.kept_unattributed,
        forgotten_ids,
    ))
}

/// The PostgreSQL half of `Plan::strip` and `Plan::mark` (#2377): `$1` the
/// forgotten entries' tokens, `$2` the plan's live entry tokens, `$3`
/// `hand`, `$4` `unattributed`, `$5` `sources_forgotten`.
pub(crate) const STRIP_SQL: &str = "UPDATE facts SET provenance = (provenance - $1::text[]) || \
     CASE WHEN NOT provenance ? $3 AND NOT provenance ? $4 \
     AND NOT provenance ? $5 AND NOT EXISTS ( \
      SELECT 1 FROM jsonb_array_elements_text(provenance) AS t(token) \
      WHERE t.token = ANY($2::text[])) \
     THEN jsonb_build_array($5::text) ELSE '[]'::jsonb END \
     WHERE provenance ?| $1::text[]";

/// `PostgresStorage.forget_entry_ids` (`storage/postgres.py:1225-1314`) with
/// `retire_lessons_for_entries` (`:1332-1389`), one transaction.
async fn forget_entry_ids(
    client: &tokio_postgres::Client,
    ids: &[i64],
    digest_ids: &[i64],
    cursor: &Value,
    plan: &Plan,
    now: f64,
) -> Result<Forgotten, Fail> {
    let ids: Vec<i64> = ids
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let digest_ids: Vec<i64> = digest_ids
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    crate::txn::run(client, |c| {
        let (ids, digest_ids) = (&ids, &digest_ids);
        async move {
            let lock: Vec<i64> = ids
                .iter()
                .chain(digest_ids.iter())
                .copied()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let locked = c
                .query(
                    "SELECT id, source, superseded_at FROM entries WHERE id = ANY($1) \
                     ORDER BY id FOR UPDATE",
                    &[&lock],
                )
                .await?;
            let retiring_digests: BTreeSet<i64> = locked
                .iter()
                .filter(|r| {
                    digest_ids.contains(&r.get::<_, i64>(0))
                        && r.get::<_, String>(1) == "digest"
                        && r.get::<_, Option<f64>>(2).is_none()
                })
                .map(|r| r.get(0))
                .collect();
            let lessons_retired = if crate::mutants::active("mcp-forget-no-lesson-cascade") {
                false
            } else {
                retire_lessons_for_entries(c, ids, now).await?
            };
            let edge_ids: Vec<i64> = c
                .query(
                    "SELECT DISTINCT ev.edge_id FROM edge_evidence ev \
                     JOIN edges g ON g.id = ev.edge_id \
                     WHERE ev.entry_id = ANY($1) AND g.superseded_at IS NULL \
                     AND g.origin = 'agent' AND g.has_unrecorded_support IS NOT TRUE \
                     AND NOT EXISTS ( \
                      SELECT 1 FROM edge_evidence s \
                      JOIN entries e ON e.id = s.entry_id \
                      WHERE s.edge_id = ev.edge_id \
                      AND NOT (s.entry_id = ANY($1)) \
                      AND e.superseded_at IS NULL)",
                    &[ids],
                )
                .await?
                .iter()
                .map(|r| r.get(0))
                .collect();
            // Keep sequence numbers for interrupted undos. The status
            // distinguishes an erased predecessor from an empty slot.
            let scrub = &plan.journal;
            if !scrub.previous.is_empty() || !scrub.written.is_empty() {
                c.execute(
                    "UPDATE dream_run_slots SET \
                     prev_value = CASE WHEN id=ANY($1) THEN NULL ELSE prev_value END, \
                     new_value = CASE WHEN id=ANY($2) THEN NULL ELSE new_value END \
                     WHERE id=ANY($1) OR id=ANY($2)",
                    &[&scrub.previous, &scrub.written],
                )
                .await?;
            }
            // The facts plan, by record identity (#2377): the resident
            // half applies the same plan after commit. Every slot was saved
            // under this lock before the plan, so each retiring record is
            // exactly one row; anything else is a record the plan did not
            // name, and the forget rolls back.
            const WHERE_RECORD: &str = "entity_norm = $1 AND attribute_norm = $2 \
                AND COALESCE(NULLIF(kind, ''), 'scalar') = $3 AND status = $4 \
                AND ($5::text[] IS NULL OR value_norm = ANY($5))";
            if !crate::mutants::active("mcp-forget-facts-kept") {
                for (r, source) in &plan.retire {
                    let n = c
                        .execute(
                            &format!(
                                "UPDATE facts SET status = 'retired', superseded_at = $6, \
                                 superseded_by_value = $7 WHERE {WHERE_RECORD}"
                            ),
                            &[
                                &r.entity_norm,
                                &r.attribute_norm,
                                &r.kind,
                                &r.status,
                                &r.value_norm,
                                &now,
                                &format!("forgotten source entry {source}"),
                            ],
                        )
                        .await?;
                    if n != 1 {
                        return Err(Fail::Runtime(
                            "forget fact retirement did not match exactly its record",
                        ));
                    }
                }
            }
            // Every row naming a forgotten entry loses its token, whatever
            // its status: the PostgreSQL half of `Plan::strip`. A row left
            // with no live source (no hand mark, no `unattributed`, no other
            // entry among the plan's live ones) gains `sources_forgotten`:
            // the half of `Plan::mark`, by the same rule
            // (`sources::left_unsourced`). Liveness is read only for the
            // entries resident records name, so a row only PostgreSQL still
            // holds (in a slot whose pending save rewrites it from the
            // resident records) is judged by the same live tokens.
            // `facts.provenance` has no index, so this reads the whole table
            // once per forget, under the write lock. Measured 13 December
            // 2026 on a Linux dev box's test PostgreSQL: 12-16 ms over
            // 100,001 rows (568 MB), matching 10 or none (round-2 review).
            if !plan.tokens.is_empty() {
                use crate::stores::sources::{HAND, SOURCES_FORGOTTEN, UNATTRIBUTED};
                c.execute(
                    STRIP_SQL,
                    &[
                        &plan.tokens,
                        &plan.live_tokens,
                        &HAND,
                        &UNATTRIBUTED,
                        &SOURCES_FORGOTTEN,
                    ],
                )
                .await?;
            }
            if !edge_ids.is_empty() && !crate::mutants::active("mcp-forget-edges-kept") {
                c.execute(
                    "UPDATE edges SET superseded_at = $1 WHERE id = ANY($2)",
                    &[&now, &edge_ids],
                )
                .await?;
            }
            if !digest_ids.is_empty() {
                let retired: BTreeSet<i64> = c
                    .query(
                        "UPDATE entries SET superseded_at = $1, superseded_by_text = $2 \
                         WHERE id = ANY($3) AND source = 'digest' \
                         AND superseded_at IS NULL RETURNING id",
                        &[
                            &now,
                            &format!("forgotten source entry {}", ids[0]),
                            digest_ids,
                        ],
                    )
                    .await?
                    .iter()
                    .map(|r| r.get(0))
                    .collect();
                if retired != retiring_digests {
                    return Err(Fail::Runtime("forget digest retirement was incomplete"));
                }
            }
            c.execute(
                "INSERT INTO meta (key, value) VALUES ($1, $2) \
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
                &[&DIGEST_CURSOR_KEY, cursor],
            )
            .await?;
            // Keep the journal's event id so an undo can report an absent
            // event without retaining its actor or description.
            c.execute(
                "UPDATE dream_run_slots SET entity = '', entity_norm = '', new_value = '' \
                 WHERE kind = 'event' AND src_entry_id = ANY($1)",
                &[&lock],
            )
            .await?;
            let events_deleted = c
                .execute(
                    "DELETE FROM chronicle_events WHERE src_entry_id = ANY($1)",
                    &[&lock],
                )
                .await?;
            let deleted = c
                .query(
                    "DELETE FROM entries WHERE id = ANY($1) RETURNING text",
                    &[ids],
                )
                .await?;
            if deleted.len() != ids.len() {
                return Err(Fail::Runtime("forget entry delete was incomplete"));
            }
            // A replacement is linked by exact text. Other copies still
            // resolve, and superseded_at still retires the predecessor.
            let texts: Vec<&str> = deleted.iter().map(|r| r.get(0)).collect();
            let previews = c
                .query(
                    "UPDATE entries e SET superseded_by_text = '' \
                     WHERE e.superseded_at IS NOT NULL AND e.superseded_by_text = ANY($1) \
                     AND NOT EXISTS (SELECT 1 FROM entries s WHERE s.text = e.superseded_by_text) \
                     RETURNING e.id",
                    &[&texts],
                )
                .await?
                .iter()
                .map(|r| r.get(0))
                .collect();
            Ok(Forgotten {
                lessons_retired,
                events_deleted,
                previews,
            })
        }
    })
    .await
}

/// `retire_lessons_for_entries`: lessons whose last trusted lineage source
/// this forget removes retire, each with a `source_cascade` audit row.
/// Returns whether any retired.
async fn retire_lessons_for_entries(
    c: &tokio_postgres::Client,
    ids: &[i64],
    now: f64,
) -> Result<bool, tokio_postgres::Error> {
    let forgotten: BTreeSet<i64> = ids.iter().copied().collect();
    let tokens: Vec<String> = forgotten.iter().map(|i| format!("entry:{i}")).collect();
    if tokens.is_empty() {
        return Ok(false);
    }
    let rows = c
        .query(
            "SELECT id, entity, attribute, entity_norm, attribute_norm, value, about, \
             polarity, outcome, confidence::text, origin, provenance, support, asserted_at, \
             last_confirmed, supersedes_value FROM lessons WHERE status = 'current' \
             AND provenance ?| $1 ORDER BY id FOR UPDATE",
            &[&tokens],
        )
        .await?;
    let mut retiring: Vec<i64> = Vec::new();
    for row in &rows {
        let (entity_norm, attribute_norm): (String, String) = (row.get(3), row.get(4));
        let value: String = row.get(5);
        let asserted_at: f64 = row.get(13);
        let mut sources: BTreeSet<i64> = BTreeSet::new();
        for audit in c
            .query(
                "SELECT record FROM store_decisions WHERE store = 'lesson' \
                 AND entity_norm = $1 AND attribute_norm = $2 \
                 AND action = 'lineage' AND decided_by = 'lesson_synthesis' \
                 AND reason = 'verified_dependencies'",
                &[&entity_norm, &attribute_norm],
            )
            .await?
        {
            let Some(Value::Object(a)) = audit.get::<_, Option<Value>>(0) else {
                continue;
            };
            let same_lesson = a.get("lesson").and_then(Value::as_str) == Some(value.as_str());
            // Python's `==`: a JSON number, or a boolean as 1.0 / 0.0.
            let same_time = match a.get("asserted_at") {
                Some(Value::Bool(b)) => Some(f64::from(u8::from(*b))),
                Some(v) => crate::mcp::binding::float_arg(v),
                None => None,
            } == Some(asserted_at);
            if let (true, true, Some(Value::Array(list))) =
                (same_lesson, same_time, a.get("source_entry_ids"))
            {
                // `type(i) is int`: JSON integers only, never booleans or floats.
                sources.extend(list.iter().filter_map(|i| {
                    let n = i.as_number()?;
                    let t = n.to_string();
                    (!t.contains(['.', 'e', 'E'])).then(|| i.as_i64()).flatten()
                }));
            }
        }
        if sources.is_disjoint(&forgotten) {
            continue;
        }
        let remaining: Vec<i64> = sources.difference(&forgotten).copied().collect();
        if !remaining.is_empty()
            && c.query_opt(
                "SELECT 1 FROM entries WHERE id = ANY($1) LIMIT 1",
                &[&remaining],
            )
            .await?
            .is_some()
        {
            continue; // another source still supports the lesson
        }
        let id: i64 = row.get(0);
        retiring.push(id);
        let confidence: f64 = row.get::<_, String>(9).parse().unwrap_or(0.0);
        let snapshot = json!({
            "about": row.get::<_, Option<String>>(6),
            "polarity": row.get::<_, String>(7),
            "outcome": row.get::<_, String>(8),
            "confidence": confidence,
            "origin": row.get::<_, Option<String>>(10),
            "provenance": row.get::<_, Option<Value>>(11),
            "support": row.get::<_, Option<Value>>(12),
            "asserted_at": asserted_at,
            "last_confirmed": row.get::<_, f64>(14),
            "supersedes_value": row.get::<_, Option<String>>(15),
            "task": row.get::<_, String>(1),
            "aspect": row.get::<_, String>(2),
            "lesson": value,
            "status": "retired",
            "superseded_at": now,
            "superseded_by_value": SOURCE_FORGOTTEN,
        });
        record_store_decision(
            c,
            "lesson",
            (&entity_norm, &attribute_norm),
            "retire",
            Some("source_cascade"),
            Some(SOURCE_FORGOTTEN),
            &snapshot,
            now,
        )
        .await?;
    }
    if !retiring.is_empty() {
        c.execute(
            "UPDATE lessons SET status = 'retired', superseded_at = $1, \
             superseded_by_value = $2 WHERE id = ANY($3)",
            &[&now, &SOURCE_FORGOTTEN, &retiring],
        )
        .await?;
    }
    Ok(!retiring.is_empty())
}

/// `record_store_decision` (`storage/postgres.py:3527-3543`): the FK-free
/// audit row, on the transaction the caller holds.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_store_decision(
    c: &tokio_postgres::Client,
    store: &str,
    key: (&str, &str),
    action: &str,
    decided_by: Option<&str>,
    reason: Option<&str>,
    record: &Value,
    now: f64,
) -> Result<(), tokio_postgres::Error> {
    c.execute(
        "INSERT INTO store_decisions (store, entity_norm, attribute_norm, action, \
         decided_by, reason, record, decided_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        &[
            &store,
            &key.0,
            &key.1,
            &action,
            &decided_by,
            &reason,
            record,
            &now,
        ],
    )
    .await
    .map(|_| ())
}

/// `storage._lesson_source_refresh`: a forget retired lessons that the
/// resident store has not mirrored yet.
static LESSON_REFRESH_PENDING: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn set_lesson_refresh_pending_for_test() {
    LESSON_REFRESH_PENDING.store(true, Ordering::SeqCst);
}

/// The refresh barrier before a lesson read or save: mirror pending
/// retirements, keeping the flag on failure.
pub(crate) async fn ensure_lessons_refreshed(ready: &Ready) -> Result<(), String> {
    if !LESSON_REFRESH_PENDING.load(Ordering::SeqCst) {
        return Ok(());
    }
    refresh_source_retired_lessons(ready)
        .await
        .map_err(|e| format!("{e:?}"))?;
    LESSON_REFRESH_PENDING.store(false, Ordering::SeqCst);
    Ok(())
}

/// `_refresh_source_retired_lessons_locked`: mirror the cascade's committed
/// lesson retirements (`superseded_by_value = 'source_forgotten'`).
async fn refresh_source_retired_lessons(ready: &Ready) -> Result<(), ToolError> {
    let rows = crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query(
            "SELECT entity_norm, attribute_norm, value, asserted_at, superseded_at \
             FROM lessons WHERE status = 'retired' AND superseded_by_value = $1 ORDER BY id",
            &[&SOURCE_FORGOTTEN],
        )
        .await
    })
    .await
    .map_err(internal)?;
    let retired: Vec<(String, String, String, f64, Option<f64>)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect();
    ready.lessons.write(|s| s.mirror_source_retired(&retired));
    Ok(())
}

// ── scopes fact, world, lesson ───────────────────────────────────────────

/// `service.cortex_forget` (`service.py:6161-6183`): a hard delete, in the
/// bank first and in memory once that is committed, so a call whose save was
/// refused changed nothing and can be repeated (#2486); then the slot-read
/// counters (a failure there is counted, never the call's).
pub(crate) async fn cortex_forget(
    svc: &Arc<Service>,
    ready: &Arc<Ready>,
    entity: &str,
    attribute: Option<&str>,
) -> Result<Value, ToolError> {
    let _journal = ready.dream_run.claim_journal.lock().await;
    let _ws = write_lock(svc, ready).await?;
    let (ne, na) = (norm_key(entity), attribute.map(norm_key));
    let slots: BTreeSet<crate::stores::cortex::SlotKey> = {
        let resident = ready.cortex.snapshot();
        let covered = |k: &&crate::stores::cortex::SlotKey| {
            k.0 == ne && na.as_ref().is_none_or(|a| k.1 == *a)
        };
        let held = resident.records().iter().map(|r| r.key());
        let mut slots: BTreeSet<_> = held.filter(covered).cloned().collect();
        if !slots.is_empty() {
            // With them go the slots compaction has purged from memory while
            // the bank still holds them. Alone, those wait for the next save.
            slots.extend(resident.dirty_slots.iter().filter(covered).cloned());
        }
        slots
    };
    let mut removed = 0;
    let mut copies = Default::default();
    if !slots.is_empty() {
        copies = crate::stores::cortex_sync::delete_slots(ready.storage.client(), &slots)
            .await
            .map_err(|e| crate::fact_set::not_saved(svc, e))?;
        removed = ready.cortex.write(|c| {
            let removed = c.forget(entity, attribute);
            crate::stores::cortex_sync::forget::forget_log(&mut c.supersession_log, &slots);
            for key in &slots {
                c.dirty_slots.remove(key);
            }
            removed
        });
        if !crate::mutants::active("mcp-forget-slot-reads-kept") {
            // `delete_slot_reads`: its own transaction.
            let (ne, na) = (&ne, &na);
            let res = crate::txn::run(ready.storage.client(), |c| async move {
                match na {
                    None => {
                        c.execute("DELETE FROM slot_reads WHERE entity_norm = $1", &[ne])
                            .await
                    }
                    Some(a) => {
                        c.execute(
                            "DELETE FROM slot_reads WHERE entity_norm = $1 AND attribute_norm = $2",
                            &[ne, a],
                        )
                        .await
                    }
                }
            })
            .await;
            if let Err(e) = res {
                crate::read::stats::record_slot_read_error();
                eprintln!("slot-read cleanup failed: {e}");
            }
        }
    }
    let mut out = json!({"removed": removed, "entity": entity, "attribute": attribute});
    copies.report(&mut out);
    Ok(out)
}

/// `service.world_forget` (`service.py:4876-4897`, `decided_by="agent"`).
async fn world_forget(
    svc: &Arc<Service>,
    ready: &Arc<Ready>,
    entity: &str,
    attribute: Option<&str>,
) -> Result<Value, ToolError> {
    let audited = !crate::mutants::active("mcp-forget-no-world-audit");
    let n = retire_slots(svc, ready, Store::World, entity, attribute, audited).await?;
    Ok(json!({"removed": n, "retired": n, "entity": entity, "attribute": attribute}))
}

/// `service.lesson_forget` (`service.py:5449-5474`, `decided_by="agent"`).
async fn lesson_forget(
    svc: &Arc<Service>,
    ready: &Arc<Ready>,
    task: &str,
    aspect: Option<&str>,
) -> Result<Value, ToolError> {
    let audited = !crate::mutants::active("mcp-forget-no-lesson-audit");
    let n = retire_slots(svc, ready, Store::Lesson, task, aspect, audited).await?;
    Ok(json!({"removed": n, "retired": n, "task": task, "aspect": aspect}))
}

/// The current records of the entity, or of its one slot, retire: their rows
/// with one audit row each, then memory. Returns how many.
async fn retire_slots(
    svc: &Service,
    ready: &Ready,
    store: Store,
    entity: &str,
    attribute: Option<&str>,
    audited: bool,
) -> Result<usize, ToolError> {
    let _ws = write_lock(svc, ready).await?;
    ready.still_connected().map_err(internal)?;
    let now = episodes::now();
    // Nothing current here is the answer even while the lessons cannot be
    // caught up with the bank, which only ever retires more of them.
    let mut look = Staged::of(ready, store);
    if look.retire(entity, attribute, now).is_empty() {
        return Ok(0);
    }
    let mut change = SlotChange::begin(ready, store).await?;
    let retired = change.copy.retire(entity, attribute, now);
    if retired.is_empty() {
        return Ok(0);
    }
    let decisions: Vec<_> = retired
        .iter()
        .filter(|_| audited)
        .map(|&i| change.copy.audit(i))
        .collect();
    change
        .commit(svc, ready, ("retire", None, now), &decisions, &[])
        .await?;
    Ok(retired.len())
}

/// `_save_lessons` (`service.py:3774-3785`): the per-slot sync; a failure is
/// counted and raised.
pub(crate) async fn save_lessons(svc: &Service, ready: &Ready) -> Result<(), ToolError> {
    ensure_lessons_refreshed(ready).await.map_err(internal)?;
    let snap = ready.lessons.snapshot();
    let synced = crate::stores::lessons::sync_slot_rows(ready.storage.client(), &snap).await;
    drop(snap);
    let slots = synced.map_err(|e| {
        svc.persist_errors
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        eprintln!("Lesson store save failed (NOT durably persisted): {e:#}");
        internal(format!("lesson store save failed: {e:#}"))
    })?;
    ready.lessons.write(|s| {
        for key in &slots {
            s.dirty_slots.remove(key);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_rejects_non_string_filters_before_matching() {
        for field in FILTERS {
            for value in [json!(5), json!(true), json!([]), json!({})] {
                for mixed in [false, true] {
                    let mut args = json!({"confirm_bulk": true}).as_object().unwrap().clone();
                    if mixed {
                        args.insert("substring".into(), json!("keep"));
                    }
                    args.insert(field.into(), value.clone());
                    let err = validate_delete_filters(&args).unwrap_err();
                    assert!(
                        matches!(err, ToolError::Invalid(message) if message == format!(
                            "Delete filter '{field}' must be a string; supply a string or omit the filter."
                        ))
                    );
                }
            }
        }
    }

    #[test]
    fn delete_accepts_string_and_null_filters() {
        for field in FILTERS {
            for value in [json!(" SCRATCH "), json!(""), Value::Null] {
                let mut args = Map::new();
                args.insert(field.into(), value);
                validate_delete_filters(&args).unwrap();
            }
        }
    }

    /// A store of records `(kind, status, value, provenance)` at one slot.
    fn store(records: &[(&str, &str, &str, &[&str])]) -> crate::stores::cortex::CortexStore {
        let mut s = crate::stores::cortex::CortexStore {
            records: records
                .iter()
                .map(|(kind, status, value, prov)| {
                    let mut r = crate::stores::cortex::tests::rec("user", "games", value);
                    r.kind = kind.to_string();
                    r.status = status.to_string();
                    r.provenance = prov.iter().map(|t| t.to_string()).collect();
                    r.refresh_derived();
                    r
                })
                .collect(),
            ..Default::default()
        };
        s.reindex();
        s.dirty_slots.clear();
        s
    }

    fn ids(v: &[i64]) -> BTreeSet<i64> {
        v.iter().copied().collect()
    }

    fn retired(p: &Plan) -> Vec<(usize, i64)> {
        p.retire.iter().map(|(r, s)| (r.index, *s)).collect()
    }

    fn stripped(p: &Plan) -> Vec<usize> {
        p.strip.clone()
    }

    /// The slot cascade's context: the test slot traced only by entry 1.
    fn traced_only() -> OldContext {
        OldContext {
            traced_only: [(("user".into(), "games".into()), 1)].into(),
        }
    }

    #[test]
    fn the_plan_retires_only_records_the_forgotten_entries_alone_supplied() {
        let s = store(&[
            ("member", "current", "Wingspan", &["entry:1"]),
            ("member", "current", "Catan", &["hand"]),
            ("member", "current", "Azul", &["entry:2"]),
            ("member", "current", "Root", &["entry:1", "entry:2"]),
            ("member", "current", "Splendor", &["entry:1", "hand"]),
        ]);
        // These are all known records: a slot traced only by the forgotten
        // entry changes nothing, and none is named as kept.
        for ctx in [OldContext::default(), traced_only()] {
            let plan = plan_retirement(&s, &ids(&[1]), |_| true, &ctx);
            assert_eq!(retired(&plan), [(0, 1)]);
            // Every record that named the forgotten entry loses its
            // token, the retiring one included.
            assert_eq!(stripped(&plan), [0, 3, 4]);
            assert_eq!(plan.tokens, ["entry:1"]);
            // Only the retiring record is left with no live source.
            assert_eq!(plan.mark, [0]);
            assert_eq!(plan.live_tokens, ["entry:2"]);
            assert_eq!(plan.named.len(), 1);
            assert_eq!(plan.named[0]["value"], "Wingspan");
            assert!(plan.kept_unattributed.is_empty());
        }
        // M4's other half: the second source no longer live retires Root.
        let plan = plan_retirement(&s, &ids(&[1]), |e| e != 2, &Default::default());
        assert_eq!(retired(&plan), [(0, 1), (3, 1)]);
    }

    #[test]
    fn history_naming_a_forgotten_entry_loses_its_token_and_is_never_retired() {
        // A rollback or a contender's re-park can make these current again,
        // so none may keep naming an entry that no longer exists.
        let s = store(&[
            ("scalar", "superseded", "Root", &["entry:1"]),
            ("member", "removed", "Azul", &["entry:1", "entry:2"]),
            ("scalar", "retired", "Catan", &["entry:1"]),
            ("scalar", "superseded", "Splendor", &["entry:2"]),
        ]);
        let plan = plan_retirement(&s, &ids(&[1]), |_| true, &Default::default());
        assert_eq!(stripped(&plan), [0, 1, 2]);
        assert!(retired(&plan).is_empty() && plan.kept_unattributed.is_empty());
        // History left with no live source is marked; Azul still names a
        // live entry.
        assert_eq!(plan.mark, [0, 2]);
        assert_eq!(plan.live_tokens, ["entry:2"]);
        let plan = plan_retirement(&s, &ids(&[1]), |_| false, &Default::default());
        assert_eq!(plan.mark, [0, 1, 2]);
        assert!(plan.live_tokens.is_empty());
    }

    #[test]
    fn a_record_of_unknown_source_or_backed_by_hand_is_never_marked() {
        let s = store(&[
            ("scalar", "superseded", "Root", &["entry:1", "unattributed"]),
            ("member", "current", "Azul", &["entry:1", "hand"]),
            ("member", "removed", "Catan", &["entry:1", "hand"]),
        ]);
        let plan = plan_retirement(&s, &ids(&[1]), |_| false, &Default::default());
        assert_eq!(stripped(&plan), [0, 1, 2]);
        assert!(plan.mark.is_empty());
    }

    #[test]
    fn the_resident_write_strips_then_marks_and_dirties_the_slot() {
        let mut s = store(&[
            ("scalar", "superseded", "Root", &["user", "entry:1"]),
            ("scalar", "current", "Azul", &["entry:1", "entry:2"]),
        ]);
        let plan = plan_retirement(&s, &ids(&[1]), |_| true, &Default::default());
        s.strip_tokens(&plan.strip, &plan.tokens);
        s.mark_sources_forgotten(&plan.mark);
        assert_eq!(s.records[0].provenance, ["user", "sources_forgotten"]);
        assert_eq!(s.records[1].provenance, ["entry:2"]);
        assert!(!s.dirty_slots.is_empty());
        // Marking again adds nothing.
        s.mark_sources_forgotten(&plan.mark);
        assert_eq!(s.records[0].provenance, ["user", "sources_forgotten"]);
    }

    #[test]
    fn a_digest_forgotten_with_its_entry_counts_as_forgotten() {
        // The record names the deleted entry 1 and the digest 9 this
        // forget retires; the digest is still live in the bank until the
        // forget commits, so only its place in `forgotten` retires it.
        let s = store(&[("member", "current", "Wingspan", &["entry:1", "entry:9"])]);
        let plan = plan_retirement(&s, &ids(&[1, 9]), |_| true, &Default::default());
        assert_eq!(retired(&plan), [(0, 1)]);
        let plan = plan_retirement(&s, &ids(&[1]), |_| true, &Default::default());
        assert!(retired(&plan).is_empty());
    }

    #[test]
    fn contested_records_retire_only_with_a_known_source() {
        let s = store(&[
            ("scalar", "current", "Azul", &["hand"]),
            ("scalar", "contested", "Catan", &["entry:1"]),
        ]);
        let plan = plan_retirement(&s, &ids(&[1]), |_| true, &Default::default());
        assert_eq!(retired(&plan), [(1, 1)]);
        assert_eq!(plan.retire[0].0.status, "contested");
        // An unknown contender stays parked and is not named; the unknown
        // current record of the slot the forgotten entry alone traced is
        // kept and named.
        let s = store(&[
            ("scalar", "current", "Azul", &[]),
            ("scalar", "contested", "Catan", &["user"]),
        ]);
        let plan = plan_retirement(&s, &ids(&[1]), |_| true, &traced_only());
        assert!(retired(&plan).is_empty());
        assert_eq!(
            plan.kept_unattributed,
            [json!({"entity": "user", "attribute": "games", "value": "Azul"})]
        );
    }

    #[test]
    fn unknown_records_are_never_retired_and_are_named_when_touched() {
        // Written before the fix (markerless), and one later confirmed by
        // the dream from entry 1 (unknown, carrying its token).
        let s = store(&[
            ("member", "current", "Catan", &["unattributed", "entry:1"]),
            ("member", "current", "Azul", &[]),
        ]);
        // A token names the record touched; a slot trace names every
        // unknown current record of the slot. Neither retires anything, and
        // the token goes.
        let plan = plan_retirement(&s, &ids(&[1]), |_| true, &Default::default());
        assert!(retired(&plan).is_empty());
        assert_eq!(stripped(&plan), [0]);
        assert_eq!(plan.kept_unattributed.len(), 1);
        assert_eq!(plan.kept_unattributed[0]["value"], "Catan");
        let plan = plan_retirement(&s, &ids(&[1]), |_| true, &traced_only());
        assert!(retired(&plan).is_empty());
        let named: Vec<&Value> = plan.kept_unattributed.iter().map(|v| &v["value"]).collect();
        assert_eq!(named, ["Catan", "Azul"]);
        // A forget that touched neither names nothing.
        let plan = plan_retirement(&s, &ids(&[7]), |_| true, &Default::default());
        assert!(plan.kept_unattributed.is_empty() && plan.strip.is_empty());
        // A hand mark keeps an unknown record as known-kept: not named.
        let s = store(&[(
            "member",
            "current",
            "Catan",
            &["unattributed", "hand", "entry:1"],
        )]);
        let plan = plan_retirement(&s, &ids(&[1]), |_| true, &traced_only());
        assert!(retired(&plan).is_empty() && plan.kept_unattributed.is_empty());
    }

    #[test]
    fn record_identity_names_members_by_value() {
        let mut s = store(&[
            ("member", "current", "Wingspan", &["entry:1"]),
            ("scalar", "contested", "Azul", &["entry:1"]),
        ]);
        let plan = plan_retirement(&s, &ids(&[1]), |_| true, &Default::default());
        let (m, c) = (&plan.retire[0].0, &plan.retire[1].0);
        assert_eq!(
            (m.kind.as_str(), m.status.as_str(), m.value_norm.clone()),
            ("member", "current", Some(vec!["wingspan".to_string()]))
        );
        assert_eq!((c.kind.as_str(), c.value_norm.is_none()), ("scalar", true));
        // A member hydrated from a row an older build wrote: both forms.
        s.records[0].value_norm = Some("wingspan (older form)".into());
        let plan = plan_retirement(&s, &ids(&[1]), |_| true, &Default::default());
        assert_eq!(
            plan.retire[0].0.value_norm,
            Some(vec![
                "wingspan".to_string(),
                "wingspan (older form)".to_string()
            ])
        );
    }

    #[test]
    fn digest_cursor_matches_load_and_union() {
        let regen: BTreeSet<String> = ["b".to_string()].into();
        let fresh = digest_cursor(None, &regen).unwrap();
        assert_eq!(fresh, json!({"ts": 0.0, "retry": {}, "regenerate": ["b"]}));
        let raw = json!({"ts": 5, "retry": {"x": 2}, "regenerate": ["c", "a"], "other": 1});
        let cur = digest_cursor(Some(raw), &regen).unwrap();
        assert_eq!(
            cur,
            json!({"ts": 5.0, "retry": {"x": 2}, "regenerate": ["a", "b", "c"]})
        );
        let raw = json!({"context_deferred": ["z"]});
        let cur = digest_cursor(Some(raw), &BTreeSet::new()).unwrap();
        assert_eq!(cur["context_deferred"], json!(["z"]));
        assert_eq!(cur["regenerate"], json!([]));
    }
}
