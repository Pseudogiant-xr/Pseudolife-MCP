//! `memory_store` (spec W1): `mcp_server.memory_store` → `service.store` →
//! `ContinuumMemorySystem._store`.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use serde_json::{Map, Value, json};

use crate::bank::{Bank, Entry};
use crate::config::MemoryConfig;
use crate::contradiction::{self, Candidate};
use crate::episodes::{self, Caller, WriteState};
use crate::labels::{self, Resolved};
use crate::mcp::dispatch::ToolError;
use crate::service::{Ready, Service};
use crate::slots::{self, Slot};
use crate::txn;

#[cfg(test)]
pub(crate) mod gate_tests;
mod promotion;
#[cfg(test)]
mod promotion_tests;
#[cfg(test)]
pub(crate) mod save_tests;

/// Admitted writes outlive their callers, but must finish before exit.
#[derive(Clone, Default)]
pub struct WriteTasks {
    tasks: tokio_util::task::TaskTracker,
    /// Set at shutdown, once open requests are no longer waited for: a
    /// write submitted after it is refused rather than started, since the
    /// exit could cut it part way. Held while a write is admitted, so none
    /// slips in after the drain began.
    closed: std::sync::Arc<std::sync::RwLock<bool>>,
}

impl WriteTasks {
    /// Run `task` as an admitted write. Once admission has closed, the task
    /// never runs and the caller's handle answers cancelled.
    pub fn spawn<F>(&self, task: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let closed = self.closed.read().expect("write admission lock");
        if *closed {
            eprintln!("write refused: the daemon is shutting down");
            let refused = tokio::spawn(std::future::pending::<F::Output>());
            refused.abort();
            return refused;
        }
        self.tasks.spawn(task)
    }

    /// Run CPU work that mutates resident state through the write admission
    /// gate. Its lifetime includes the blocking closure, even if its caller
    /// drops the join handle while shutting down.
    pub fn spawn_blocking<F, T>(&self, task: F) -> tokio::task::JoinHandle<T>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let closed = self.closed.read().expect("write admission lock");
        if *closed {
            let refused = tokio::spawn(std::future::pending::<T>());
            refused.abort();
            return refused;
        }
        self.tasks.spawn_blocking(task)
    }

    /// The writes admitted and not yet done. One of them may wait for the
    /// write lock.
    #[cfg(test)]
    pub(crate) fn running(&self) -> usize {
        self.tasks.len()
    }

    pub async fn drain(&self) {
        self.tasks.close();
        self.tasks.wait().await;
    }

    /// Refuse every write submitted from now on (shutdown).
    pub fn close_admission(&self) {
        *self.closed.write().expect("write admission lock") = true;
        self.tasks.close();
    }

    /// Until every admitted write has finished (after [`Self::drain`] or
    /// [`Self::close_admission`]).
    pub async fn wait(&self) {
        self.tasks.wait().await;
    }
}

fn internal(e: impl std::fmt::Display) -> ToolError {
    ToolError::Internal(anyhow::anyhow!(e.to_string()))
}

/// `_STORE_NOTES` (`mcp_server.py:671-680`).
fn store_note(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "empty" => "Not stored: the text was empty.",
        "filtered_meta" => {
            "Not stored: reads as a statement about the memory system itself. Rephrase as the fact."
        }
        "below_surprise_threshold" => {
            "Not stored: a near-duplicate of a memory already held; no need to retry."
        }
        "rejected" => "Not stored: the admission gate refused it; nothing was written.",
        _ => return None,
    })
}
const EXACT_DUPLICATE_NOTE: &str =
    "Not stored: it repeats a memory already held word for word; no need to retry.";

/// `SURPRISE_HISTORY` cap (`cms.py:304`).
const MAX_HISTORY: usize = 100;

/// Python `str.strip()`.
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// `round(x, 4)`: correctly rounded on the exact binary value.
pub fn round4(x: f64) -> f64 {
    format!("{x:.4}").parse().unwrap_or(x)
}

/// `normalize_tags` (`memory/episodes.py:41-61`).
pub fn normalize_tags(tags: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Some(Value::Array(items)) = tags else {
        return out;
    };
    for raw in items {
        let Value::String(raw) = raw else { continue };
        let norm = if crate::mutants::active("store-tags-raw") {
            raw.clone()
        } else {
            py_strip(raw).to_lowercase()
        };
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

fn arg_str<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// `SELF_SIMILARITY_EPSILON` (`memory/miras/band.py`): an exact duplicate's
/// self-similarity misses 1.0 by float32 rounding, so `1 - cos` lands a
/// little either side of 0 and the store reason (`filtered_meta` at exactly
/// 0, else `below_surprise_threshold`) followed the summation order.
/// Measured 2026-11-07 over 3,000 random unit 1024-d vectors: |1 - x.x| at
/// most 1.8e-6 summed left to right in float32 (this [`dot`]) and 3.6e-7
/// under torch (the Python daemon), nonzero for 92% and 71% of them. 1e-5
/// is about five times the larger.
const SELF_SIMILARITY_EPSILON: f64 = 1e-5;

/// `MIRASBand.compute_surprise` from a band's best similarity: below the
/// epsilon an exact duplicate (exactly 0), else `1 - cos` capped at 1.
fn surprise_from(max_sim: f32) -> f64 {
    let surprise = 1.0 - f64::from(max_sim);
    if crate::mutants::active("store-surprise-unsnapped") {
        return surprise.clamp(0.0, 1.0);
    }
    if surprise < SELF_SIMILARITY_EPSILON {
        0.0
    } else {
        surprise.min(1.0)
    }
}

/// `RetentionPolicy.source_weighted_score` under `balanced`
/// (`protocols.py:84-103`, `retention.py:37-47`).
fn retention_score(e: &Entry, now: f64, boost: f64) -> f64 {
    retention_score_as(e, e.superseded_at.is_some(), now, boost)
}

/// [`retention_score`] with the entry's retirement given: a correction
/// chooses its eviction victim with its targets already retired.
fn retention_score_as(e: &Entry, superseded: bool, now: f64, boost: f64) -> f64 {
    let age = (now - e.ts).max(1.0);
    let balanced = e.access_count.load(Ordering::Relaxed) as f64 / age + e.surprise_value * 0.1;
    let weight = match e.source.as_str() {
        "user_msg" | "user" => 1.5,
        "system" => 10.0,
        "tool_call" => 0.5,
        "llm_thinking" => 0.2,
        _ => 1.0,
    };
    let mut score = (balanced + 1.0) * weight + boost * (e.reinforcements as f64).ln_1p();
    if superseded {
        score *= 0.05;
    }
    score
}

/// The CMS half of the scan: per-band surprise, the coreference-aware slots
/// and whether any band holds a possible conflict (W1.5-W1.7).
struct Scan {
    per_band: Vec<f64>,
    slots: Vec<Slot>,
    contradiction: bool,
}

fn scan(bank: &Bank, bands: &[String], text: &str, q: &[f32], anchor: Option<&str>) -> Scan {
    let mut best: Vec<Option<f32>> = vec![None; bands.len()];
    let mut sims = Vec::with_capacity(bank.entries.len());
    for (i, e) in bank.entries.iter().enumerate() {
        let s = dot(bank.row(i), q);
        sims.push(s);
        if let Some(b) = bands.iter().position(|n| *n == e.band) {
            best[b] = Some(best[b].map_or(s, |m| m.max(s)));
        }
    }
    let per_band = best
        .iter()
        .map(|m| match m {
            None => 1.0,
            Some(m) => surprise_from(*m),
        })
        .collect();
    let slots = slots::extract_slots(text, anchor);
    let contradiction = bands.iter().any(|band| {
        let candidates = bank
            .entries
            .iter()
            .zip(&sims)
            .filter(|(e, _)| e.band == *band)
            .map(|(e, &sim)| Candidate {
                text: &e.text,
                slots: &e.slots,
                superseded: e.superseded_at.is_some(),
                sim,
                cues: &e.cues,
            });
        contradiction::any_contradiction(text, &slots, candidates)
    });
    Scan {
        per_band,
        slots,
        contradiction,
    }
}

/// `delete_evicted_entry` (`storage/postgres.py:1380-1422`), on a transaction
/// the caller holds. `superseded` is the victim's retirement as staged there.
pub(crate) async fn delete_evicted_rows(
    c: &tokio_postgres::Client,
    id: i64,
    source: &str,
    superseded: bool,
) -> Result<(), tokio_postgres::Error> {
    let record = json!({
        "count": 1,
        "last_at": episodes::now(),
        "last_entry_id": id,
        "last_source": source,
        "last_superseded": superseded,
    });
    let gone = c
        .execute("DELETE FROM entries WHERE id = $1", &[&id])
        .await?;
    if gone == 0 {
        // Already gone from the table: not a drop of this save.
        return Ok(());
    }
    c.execute(
        "INSERT INTO meta (key, value) VALUES ('capacity_true_drops', $1) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value \
         || jsonb_build_object('count', CASE \
         WHEN jsonb_typeof(meta.value->'count') IS DISTINCT FROM 'number' THEN 0 \
         WHEN (meta.value->>'count')::numeric >= 0 \
         AND (meta.value->>'count')::numeric < 9223372036854775807 \
         THEN floor((meta.value->>'count')::numeric)::bigint \
         ELSE 0 END + 1)",
        &[&record],
    )
    .await
    .map(|_| ())
}

pub(crate) struct NewEntry<'a> {
    pub text: &'a str,
    pub row: Vec<f32>,
    pub source: &'a str,
    pub tags: Vec<String>,
    pub session_key: Option<&'a str>,
    pub attribution: Option<&'a str>,
    pub authority: Option<String>,
    pub distortion: Option<String>,
}

/// What `ContinuumMemorySystem._store` decides before its write-through.
pub(crate) enum Admit {
    /// The meta filter refused it (`(False, 0.0)`, no surprise recorded).
    Filtered,
    /// The surprise gate refused it; the per-band surprises still count.
    BelowGate {
        overall: f64,
        per_band: Vec<f64>,
    },
    Admitted(Box<Admission>),
}

/// An admitted entry, fully stamped, not yet written or resident.
pub(crate) struct Admission {
    pub entry: Entry,
    /// The band-normalized row the resident matrix holds.
    pub unit: Vec<f32>,
    /// The encoder's row, as the insert writes it.
    pub row: Vec<f32>,
    pub overall: f64,
    pub per_band: Vec<f64>,
    /// The first band's capacity victim, a resident index.
    pub victim: Option<usize>,
    /// The coreference anchor this entry sets (`_last_entity_seen`).
    pub anchor: Option<String>,
}

/// `ContinuumMemorySystem._store` up to its write-through (W1.4-W1.8):
/// the meta filter, the per-band surprise, the contradiction scan, the gate
/// (unless `bypass`, `bypass_surprise_gate`), the capacity victim and the
/// stamped entry. Nothing is written and nothing resident changes. The
/// victim is chosen as if every row in `retiring` were already retired.
pub(crate) async fn admit(
    ready: &Ready,
    cfg: &MemoryConfig,
    ws: &WriteState,
    new: NewEntry<'_>,
    bypass: bool,
    retiring: &[i64],
) -> Result<Admit, ToolError> {
    if cfg.meta_filter_enabled && crate::meta_filter::is_meta_statement(new.text, new.source) {
        return Ok(Admit::Filtered);
    }
    // The band normalizes both the stored rows and the query again
    // (band.py:104-106, 207-214), on top of the encoder's own normalization.
    let mut unit = new.row.clone();
    crate::bank::normalize_query(&mut unit);
    let bank = ready.bank.clone();
    let bands = cfg.bands.clone();
    let text = new.text.to_string();
    let row = unit.clone();
    let anchor = ws.last_entity_seen.clone();
    let found = tokio::task::spawn_blocking(move || {
        let bank = bank.read().expect("bank lock");
        scan(&bank, &bands, &text, &row, anchor.as_deref())
    })
    .await
    .map_err(internal)?;
    let overall = found.per_band.iter().copied().fold(f64::INFINITY, f64::min);
    if !bypass && !found.contradiction && overall < cfg.surprise_threshold {
        return Ok(Admit::BelowGate {
            overall,
            per_band: found.per_band,
        });
    }

    // Capacity first (band.py:130-132): the victim is chosen before the new
    // entry exists.
    let band0 = cfg.bands[0].clone();
    let victim = first_band_victim(ready, cfg, retiring);

    let mut entry = Entry {
        band: band0.clone(),
        stored_band: band0,
        text: new.text.into(),
        surprise: overall as f32,
        surprise_value: overall,
        embedding: new.row.clone(),
        ts: episodes::now(),
        access_count: AtomicI64::new(0),
        source: new.source.to_string(),
        seq: episodes::next_seq(),
        tags: new.tags.into_iter().map(Value::String).collect(),
        slots: found.slots.iter().map(Slot::to_json).collect(),
        authority: new.authority,
        distortion_tolerance: new.distortion,
        // `MemoryEntry.dream_state` defaults to "pending", as the insert writes.
        dream_state: (!crate::mutants::active("mcp-dream-store-not-pending"))
            .then(|| "pending".into()),
        ..Default::default()
    };
    if let Some(i) = ws.log.stamp_target(new.session_key) {
        entry.episode_id = Some(ws.log.episodes[i].id.clone());
        entry.episode_title = Some(ws.log.episodes[i].title.clone());
    }
    if let Some(a) = new.attribution {
        entry.episode_id = Some(a.to_string());
        if let Some(ep) = ws.log.get(a) {
            entry.episode_title = Some(ep.title.clone());
        }
    }
    let anchor = found
        .slots
        .iter()
        .find(|s| s.attribute == "name" || s.attribute == "type")
        .map(|s| s.entity.clone());
    Ok(Admit::Admitted(Box::new(Admission {
        entry,
        unit,
        row: new.row,
        overall,
        per_band: found.per_band,
        victim,
        anchor,
    })))
}

/// `MIRASBand.store`'s capacity check on the first band (`band.py:130-132`,
/// `_evict_one`): at capacity, the resident index of the entry with the
/// lowest source-weighted retention score, as if every row in `retiring`
/// were already retired.
pub(crate) fn first_band_victim(
    ready: &Ready,
    cfg: &MemoryConfig,
    retiring: &[i64],
) -> Option<usize> {
    let band0 = &cfg.bands[0];
    let cap = cfg
        .band_specs
        .first()
        .map(|b| b.max_entries as i64)
        .unwrap_or(i64::MAX);
    let bank = ready.bank.read().expect("bank lock");
    let held: Vec<usize> = (0..bank.entries.len())
        .filter(|&i| bank.entries[i].band == *band0)
        .collect();
    let score = |i: usize, t: f64| {
        let e = &bank.entries[i];
        let superseded = e.superseded_at.is_some() || retiring.contains(&e.id);
        retention_score_as(e, superseded, t, cfg.retention_boost)
    };
    (held.len() as i64 >= cap && !held.is_empty()).then(|| {
        let t = episodes::now();
        let mut worst = held[0];
        let mut worst_score = score(worst, t);
        for &i in &held[1..] {
            let s = score(i, t);
            if s < worst_score {
                worst = i;
                worst_score = s;
            }
        }
        worst
    })
}

/// Write `entry` and drop the first band's `victim` in one transaction, then
/// change the resident bank: the new row's id. A failure changes neither; when
/// a COMMIT's outcome is unknown the bank is re-read before a new call
/// ([`txn::commit_outcome_unknown`]). The caller holds the write lock, so the
/// victim cannot change meanwhile. A reader of the resident bank finds the
/// victim or the new entry, never both or neither.
pub(crate) async fn save_entry(
    ready: &Ready,
    mut entry: Entry,
    row: &Vec<f32>,
    unit: &[f32],
    victim: Option<usize>,
) -> Result<i64, ToolError> {
    let victim = victim.map(|i| {
        let bank = ready.bank.read().expect("bank lock");
        let e = &bank.entries[i];
        (e.id, e.source.clone(), e.superseded_at.is_some())
    });
    entry.id = {
        let (e, victim) = (&entry, &victim);
        txn::run(ready.storage.client(), |c| async move {
            if let Some((id, source, superseded)) = victim {
                delete_evicted_rows(c, *id, source, *superseded).await?;
            }
            insert_entry_row(c, e, row).await
        })
        .await
        .map_err(|e| {
            internal(format!(
                "note save failed: {}",
                crate::storage::error_text(&e)
            ))
        })?
    };
    // No await from here on: what committed is published whole.
    let id = entry.id;
    let mut bank = ready.bank.write().expect("bank lock");
    if let Some((old, source, _)) = victim {
        drop_victim(&mut bank, old, &source);
    }
    bank.push(entry, unit);
    Ok(id)
}

/// `_on_band_evict` once the victim's delete has committed: a true drop.
pub(crate) fn drop_victim(bank: &mut Bank, id: i64, source: &str) {
    if let Some(i) = bank.entries.iter().position(|e| e.id == id) {
        bank.remove(i);
    }
    crate::read::stats::record_true_drop();
    eprintln!("capacity eviction true drop: entry_id={id} source={source:?}");
}

/// Append one store's per-band surprises to `_surprise_history`.
pub(crate) fn record_surprise(ws: &mut WriteState, cfg: &MemoryConfig, per_band: &[f64]) {
    for (band, s) in cfg.bands.iter().zip(per_band) {
        let h = ws.surprise_history.entry(band.clone()).or_default();
        h.push(*s);
        if h.len() > MAX_HISTORY {
            h.drain(..h.len() - MAX_HISTORY);
        }
    }
}

/// The write-through insert (`storage.insert_entry(entry_to_row(entry))`),
/// on a transaction the caller holds: the new row's id.
pub(crate) async fn insert_entry_row(
    c: &tokio_postgres::Client,
    e: &Entry,
    row: &Vec<f32>,
) -> Result<i64, tokio_postgres::Error> {
    let tags = Value::from(e.tags.clone());
    let slot_rows = Value::from(e.slots.clone());
    let r = c
        .query_one(
            "INSERT INTO entries (band, text, embedding, surprise, ts, access_count, \
             source, superseded_at, superseded_by_text, last_logical_turn, episode_id, \
             episode_title, tags, slots, authority, distortion_tolerance, dream_state) \
             VALUES ($1, $2, $3::real[]::vector, $4, $5, 0, $6, NULL, NULL, NULL, $7, \
             $8, $9, $10, $11, $12, 'pending') RETURNING id",
            &[
                &e.band,
                &e.text.as_str(),
                row,
                &e.surprise,
                &e.ts,
                &e.source,
                &e.episode_id,
                &e.episode_title,
                &tags,
                &slot_rows,
                &e.authority,
                &e.distortion_tolerance,
            ],
        )
        .await?;
    Ok(r.get(0))
}

/// `ContinuumMemorySystem._store` (W1.4-W1.10): `(stored, surprise)`, the
/// stored entry's id when it was stored.
async fn cms_store(
    ready: &Ready,
    cfg: &MemoryConfig,
    ws: &mut WriteState,
    new: NewEntry<'_>,
) -> Result<(Option<i64>, f64), ToolError> {
    let adm = match admit(ready, cfg, ws, new, false, &[]).await? {
        Admit::Filtered => return Ok((None, 0.0)),
        Admit::BelowGate { overall, per_band } => {
            record_surprise(ws, cfg, &per_band);
            return Ok((None, overall));
        }
        Admit::Admitted(adm) => adm,
    };
    let id = save_entry(ready, adm.entry, &adm.row, &adm.unit, adm.victim).await?;
    record_surprise(ws, cfg, &adm.per_band);
    if let Some(a) = adm.anchor {
        ws.last_entity_seen = Some(a);
    }
    ws.interaction_count += 1;
    Ok((Some(id), adm.overall))
}

fn resolved_label(r: Resolved) -> Option<String> {
    match r {
        Resolved::Inherit => None,
        Resolved::Set(v) => v,
    }
}

/// The tools this module serves on `/mcp` (`mcp::dispatch::registry`).
pub fn mcp_tools() -> Vec<(&'static str, crate::mcp::dispatch::ToolFn)> {
    vec![("memory_store", mcp_memory_store)]
}

/// `memory_store` on the MCP surface (spec W0.4): bound arguments and the
/// request's caller identity into the body below. A service `ValueError`
/// is `invalid_argument` prose; anything else, initialization included,
/// is `internal_error` (`mcp_server._error_payload`).
fn mcp_memory_store<'a>(
    app: &'a crate::http::App,
    call: crate::mcp::dispatch::ToolCall<'a>,
) -> crate::mcp::dispatch::ToolFuture<'a> {
    Box::pin(async move {
        let ready = app.service.ensure_init().await.map_err(internal)?;
        let caller = Caller {
            header_session: call
                .ident
                .header_session
                .clone()
                .filter(|_| !crate::mutants::active("mcp-store-no-session")),
            transport_session: call.ident.transport_session.clone(),
        };
        memory_store(
            &app.service,
            &ready,
            &app.service.runtime_config().memory,
            &caller,
            &call.ident.writer,
            call.args,
        )
        .await
    })
}

/// The `memory_store` tool body (W1): the dict `_store_noted` returns.
///
/// Runs to completion in its own task: Python's body runs on a worker
/// thread that a disconnecting client cannot stop (`_async_offload`), so a
/// store whose caller hung up still lands.
pub async fn memory_store(
    svc: &Arc<Service>,
    ready: &Arc<Ready>,
    cfg: &MemoryConfig,
    caller: &Caller,
    writer: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolError> {
    let writes = ready.writes.clone();
    let (ready, cfg, caller, args) = (ready.clone(), cfg.clone(), caller.clone(), args.clone());
    let (svc, writer) = (svc.clone(), writer.to_string());
    let task = async move { store_body(&svc, &ready, &cfg, &caller, &writer, &args).await };
    if crate::mutants::active("store-cancellable") {
        return task.await;
    }
    writes.spawn(task).await.map_err(internal)?
}

async fn store_body(
    svc: &Service,
    ready: &Arc<Ready>,
    cfg: &MemoryConfig,
    caller: &Caller,
    writer: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolError> {
    let raw_text = arg_str(args, "text").unwrap_or("");
    let source = arg_str(args, "source").unwrap_or("agent");
    let episode = arg_str(args, "episode");
    let authority =
        labels::resolve_authority(Some(arg_str(args, "authority").unwrap_or("auto")), raw_text)
            .map_err(ToolError::Invalid)?;
    let distortion = labels::resolve_distortion(
        Some(arg_str(args, "distortion_tolerance").unwrap_or("auto")),
        raw_text,
    )
    .map_err(ToolError::Invalid)?;
    let (auth, dt) = (resolved_label(authority), resolved_label(distortion));

    let text = py_strip(raw_text);
    let mut out = Map::new();
    if text.is_empty() {
        out.insert("stored".into(), json!(false));
        out.insert("surprise".into(), json!(0.0));
        out.insert("reason".into(), json!("empty"));
        out.insert("cortex_promoted".into(), json!(0));
        out.insert("note".into(), json!(store_note("empty")));
        return Ok(Value::Object(out));
    }
    let tags = normalize_tags(args.get("tags"));
    // Before the embedding, and before a handle reopens its session.
    crate::storable::note(ready.storage.client(), "text", text, source, &tags).await?;
    // The entry's embedding depends on its text alone, so it is computed
    // before the write lock: searches and other writes no longer wait out
    // the model's forward pass behind it.
    let embedder = ready.embedder.clone();
    let owned = text.to_string();
    let admitted = crate::fact_set::admit_write_embed().await;
    let row = tokio::task::spawn_blocking(move || embedder.embed(&owned))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    drop(admitted);
    // So are the auto-promoted slots' claims (opt-in); a store that is then
    // filtered as meta text promotes nothing, and its slots' passes are spent.
    let promote = cfg.cortex.enabled && cfg.cortex_auto_promote;
    let slots = if promote {
        promotion::prepare(ready, text).await
    } else {
        Vec::new()
    };
    let mut ws = ready.write.lock().await;
    if !slots.is_empty() {
        // Before the note is saved: a refusal of its facts' save afterwards
        // would answer an error, and the same call again store it twice.
        crate::fact_set::refuse_in_doubt()?;
    }
    let client = ready.storage.client();
    let mut session = ws.resolve_session(caller).map_err(ToolError::Invalid)?;
    let resolved = ws.resolve_handle(client, episode).await;
    let warning = (episode.is_some_and(|e| !e.is_empty()) && resolved.is_none())
        .then(|| ws.handle_warning(episode, caller));
    match &resolved {
        Some((_, key)) => {
            if caller.header_session.as_deref().is_none_or(str::is_empty) {
                session = key.clone();
            }
        }
        None if crate::mutants::active("store-skip-session-episode") => {}
        None => ws
            .ensure_session_episode(client, session.as_deref())
            .await
            .map_err(ToolError::Invalid)?,
    }
    let new = NewEntry {
        text,
        row,
        source,
        tags,
        session_key: session.as_deref(),
        attribution: resolved.as_ref().map(|r| r.0.as_str()),
        authority: auth.clone(),
        distortion: dt.clone(),
    };
    let (entry_id, surprise) = cms_store(ready, cfg, &mut ws, new).await?;
    let stored = entry_id.is_some();
    let reason = (!stored).then_some(if surprise == 0.0 {
        "filtered_meta"
    } else if surprise < cfg.surprise_threshold {
        "below_surprise_threshold"
    } else {
        "rejected"
    });
    let promoted = if promote && reason != Some("filtered_meta") {
        let promoted = promotion::promote(
            svc,
            ready,
            cfg,
            promotion::Input {
                entry: entry_id,
                source,
                origin: arg_str(args, "origin"),
                writer,
                // An episode handle redirects the entry, not the fact's writer context.
                session: ws.resolve_session(caller).map_err(ToolError::Invalid)?,
                authority: auth.clone(),
                distortion: dt.clone(),
            },
            slots,
        )
        .await;
        if promoted > 0 {
            crate::fact_set::save_cortex(svc, ready)
                .await
                .map_err(|e| internal(format!("{e:?}")))?;
        }
        promoted
    } else {
        0
    };
    out.insert("stored".into(), json!(stored));
    out.insert(
        "surprise".into(),
        json!(if crate::mutants::active("store-surprise-raw") {
            surprise + 0.01
        } else {
            round4(surprise)
        }),
    );
    out.insert("reason".into(), json!(reason));
    out.insert("cortex_promoted".into(), json!(promoted));
    if let Some(a) = auth {
        out.insert("authority".into(), json!(a));
    }
    if let Some(d) = dt {
        out.insert("distortion_tolerance".into(), json!(d));
    }
    let root = match &resolved {
        Some((id, _)) => ws.log.index(id),
        None => ws.log.session_root(session.as_deref()),
    };
    if let Some(i) = root
        && episodes::is_generic_title(&ws.log.episodes[i].title)
        && !crate::mutants::active("store-no-hint")
    {
        let handle_arg = if resolved.is_some() {
            let id = &ws.log.episodes[i].id;
            format!(", episode='{}'", id.chars().take(12).collect::<String>())
        } else {
            String::new()
        };
        out.insert(
            "episode_hint".into(),
            json!(format!(
                "session episode is untitled \u{2014} call memory_session_title('<project> - <topic>'{handle_arg})"
            )),
        );
    }
    if let Some(warning) = warning {
        out.insert("episode_warning".into(), json!(warning));
    }
    if let Some(r) = reason {
        // `_store_noted`: an exact duplicate reads as filtered_meta.
        if r == "filtered_meta"
            && cfg.surprise_threshold > 0.0
            && !(cfg.meta_filter_enabled && crate::meta_filter::is_meta_statement(text, source))
        {
            out.insert("note".into(), json!(EXACT_DUPLICATE_NOTE));
        } else if let Some(n) = store_note(r) {
            out.insert("note".into(), json!(n));
        }
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod admission_tests {
    use super::WriteTasks;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn blocking_counter_update_drains_before_the_final_snapshot() {
        let writes = WriteTasks::default();
        let count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let changed = count.clone();
        let (started, entered) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let task = writes.spawn_blocking(move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
            changed.store(1, Ordering::SeqCst);
        });
        entered.await.unwrap();
        drop(task); // A disconnected caller must not detach the mutation.
        writes.close_admission();
        let final_snapshot = async {
            writes.drain().await;
            count.load(Ordering::SeqCst)
        };
        tokio::pin!(final_snapshot);
        let pending = futures::poll!(&mut final_snapshot).is_pending();
        // Release even on failure, so the test runtime cannot hang on the
        // owned blocking task. No elapsed-time assertion decides the result.
        release.send(()).unwrap();
        assert!(pending, "save must wait for the admitted counter update");
        assert_eq!(final_snapshot.await, 1);
    }

    #[tokio::test]
    async fn blocking_counter_update_after_shutdown_is_refused() {
        let writes = WriteTasks::default();
        writes.close_admission();
        let count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let changed = count.clone();
        let task = writes.spawn_blocking(move || changed.fetch_add(1, Ordering::SeqCst));
        assert!(task.await.is_err_and(|e| e.is_cancelled()));
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_write_after_admission_closes_is_refused_and_never_runs() {
        let writes = WriteTasks::default();
        writes.close_admission();
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let refused = writes
            .spawn(async move {
                flag.store(true, Ordering::SeqCst);
            })
            .await;
        assert!(refused.is_err_and(|e| e.is_cancelled()));
        tokio::task::yield_now().await;
        assert!(!ran.load(Ordering::SeqCst), "a refused write must not run");
        writes.drain().await;
    }

    #[tokio::test]
    async fn a_write_admitted_before_the_close_still_drains() {
        let writes = WriteTasks::default();
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let admitted = writes.spawn(async move {
            let _ = wait.await;
            7
        });
        writes.close_admission();
        go.send(()).unwrap();
        writes.drain().await;
        assert_eq!(admitted.await.unwrap(), 7);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shutdown_waits_for_a_store_after_its_caller_disconnects() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        let writes = WriteTasks::default();
        let persisted = Arc::new(AtomicBool::new(false));
        let recorded = persisted.clone();
        let (release, finish) = tokio::sync::oneshot::channel::<()>();
        let caller = writes.spawn(async move {
            finish.await.unwrap();
            recorded.store(true, Ordering::SeqCst);
        });
        drop(caller);
        let mut shutdown = Box::pin(writes.drain());
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut shutdown)
                .await
                .is_err()
        );
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), shutdown)
            .await
            .unwrap();
        assert!(persisted.load(Ordering::SeqCst));
    }

    /// The harness-only route (spec W0.2) never ships: it is not in
    /// Python's route table, and every line that reaches it is gated.
    #[test]
    fn harness_route_is_feature_gated() {
        assert!(!crate::routes::RouteTable::get().has("/api/_harness/tool/memory_store"));
        let http = include_str!("http.rs");
        let main = include_str!("main.rs");
        for (src, needle) in [(http, "harness_route::call"), (main, "mod harness_route;")] {
            let lines: Vec<&str> = src.lines().collect();
            let hits: Vec<usize> = (0..lines.len())
                .filter(|&i| lines[i].contains(needle))
                .collect();
            assert_eq!(hits.len(), 1, "{needle}");
            let gated = (hits[0].saturating_sub(2)..hits[0])
                .any(|i| lines[i].trim() == "#[cfg(feature = \"harness\")]");
            assert!(
                gated,
                "{needle} must sit under #[cfg(feature = \"harness\")]"
            );
        }
    }

    #[test]
    fn tags_normalize_like_python() {
        let v = json!([
            " Decision ",
            "decision",
            "",
            "  ",
            3,
            "BLOCKER",
            "blocker\u{1c}"
        ]);
        assert_eq!(normalize_tags(Some(&v)), ["decision", "blocker"]);
        assert!(normalize_tags(None).is_empty());
        assert!(normalize_tags(Some(&Value::Null)).is_empty());
    }

    #[test]
    fn round4_is_python_round() {
        // Values from CPython 3.11: the decision follows the exact binary
        // value (0.00015 and 2.67455 sit just below their halves).
        for (x, want) in [
            (0.12345, 0.1235),
            (1.00005, 1.0001),
            (0.00015, 0.0001),
            (2.67455, 2.6745),
            (1.0, 1.0),
        ] {
            assert_eq!(round4(x), want, "round({x}, 4)");
        }
    }

    #[test]
    fn retention_matches_python_formula() {
        let e = Entry {
            ts: 100.0,
            surprise: 0.5,
            surprise_value: 0.5,
            source: "user".into(),
            reinforcements: 3,
            access_count: AtomicI64::new(4),
            ..Default::default()
        };
        // ((4/50 + 0.05) + 1) * 1.5 + 1.0 * log1p(3)
        let want = (4.0 / 50.0 + 0.05 + 1.0) * 1.5 + 3f64.ln_1p();
        assert!((retention_score(&e, 150.0, 1.0) - want).abs() < 1e-12);
    }

    /// An exact duplicate's surprise is exactly 0 whatever its float32
    /// self-similarity rounds to, so its reason is `filtered_meta` at any
    /// positive threshold; a genuine near-duplicate keeps its surprise.
    #[test]
    fn exact_duplicate_surprise_is_exactly_zero() {
        // Only a self-similarity below 1.0 broke the old clamp: above it,
        // 1 - x was already clamped to 0.
        let mut below_one = 0;
        for seed in 1..=40u32 {
            let mut v: Vec<f32> = (0..1024u32)
                .map(|i| (i.wrapping_mul(2_654_435_761u32.wrapping_mul(seed)) as f32).sin())
                .collect();
            crate::bank::normalize_query(&mut v);
            let sim = dot(&v, &v);
            below_one += usize::from(sim < 1.0);
            assert_eq!(
                surprise_from(sim),
                0.0,
                "seed {seed}: self-similarity {sim}"
            );
        }
        assert!(
            below_one > 0,
            "no vector falls below 1.0: the test would not bite"
        );
        assert!((surprise_from(0.9999) - 1e-4).abs() < 1e-7);
        assert_eq!(surprise_from(-0.5), 1.0);
    }
}
