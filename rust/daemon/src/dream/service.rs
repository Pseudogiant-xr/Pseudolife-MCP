//! `memory_dream` on `/mcp` (`mcp_server.py:2171-2240`): `status`, `pull`,
//! `commit` and `runs` over the live resident bank (`service_dream.py`
//! `dream_status`, `dream_pull`, `dream_commit`, `dream_runs`).
//!
//! The acknowledgement engine (`cursors.rs`) owns the PostgreSQL halves:
//! initialization and the locked acknowledgement. This module joins them
//! to the daemon's resident bank, so entries stored after startup are
//! pullable, and keeps the tracking state Python keeps on the CMS (the
//! secret and the display cursor). Every call runs under the writer lock
//! (Python's service lock), detached from its request.
//!
//! Initialization is lazy: the first `memory_dream` call runs it, where
//! Python runs it while hydrating at startup. On a bank whose rows are all
//! classified the two are indistinguishable; rows with a NULL state are
//! classified at the first call here (declared).
//!
//! `run` is the consolidation pass (`run.rs`), `deep` the deep dream
//! (`deep.rs`); `rollback` answers the `not_implemented` refusal.

use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio_postgres::Client;

use super::cursors::{self, Failure, Policy};
use super::token;
use crate::config::{Config, DreamConfig};
use crate::episodes::{Episode, EpisodeLog};
use crate::mcp::dispatch::{ToolCall, ToolError, ToolFuture};
use crate::service::Ready;

const TOOL: &str = "memory_dream";
const ACTIONS: [&str; 7] = [
    "status", "pull", "commit", "run", "deep", "runs", "rollback",
];
/// `_INFER_CURSOR_KEY` / `_DIGEST_CURSOR_KEY` (`service_dream.py:356-357`).
const INFER_CURSOR_KEY: &str = "outcome_inference_cursor";
const DIGEST_CURSOR_KEY: &str = "session_digest_cursor";
/// `_pending_inference_candidates`' default `limit`.
const INFER_CANDIDATE_LIMIT: usize = 8;
/// `_REVIEW_QUEUE_JUDGE_FIELDS` (`service_dream.py:3713-3715`).
const JUDGE_FIELDS: [&str; 6] = [
    "judges_enabled",
    "judge_mode",
    "link_judge_mode",
    "junk_judge_mode",
    "curation_judge_mode",
    "candidate_judge_mode",
];

/// The dream state Python keeps on the CMS and the service: the
/// acknowledgement secret, the display cursor, a latched initialization
/// failure and whether it may be retried.
#[derive(Debug, Default)]
pub struct Tracking {
    initialized: bool,
    secret: Option<String>,
    cursor: f64,
    error: Option<String>,
    retryable: bool,
}

impl Tracking {
    /// `_dream_display_cursor`: a JSON-safe display cursor.
    fn display_cursor(&self) -> f64 {
        if self.cursor.is_finite() {
            self.cursor
        } else {
            0.0
        }
    }

    /// `_dream_display_cursor()`, for the dream pass.
    pub(crate) fn display_cursor_value(&self) -> f64 {
        self.display_cursor()
    }

    pub(crate) fn error_code(&self) -> Option<(String, String)> {
        self.error
            .as_ref()
            .map(|e| (e.split(':').next().unwrap_or(e).to_string(), e.clone()))
    }
}

fn internal(e: impl std::fmt::Display) -> ToolError {
    ToolError::Internal(anyhow::anyhow!(e.to_string()))
}

fn policy(cfg: &DreamConfig) -> Policy {
    Policy {
        eligible_sources: cfg.eligible_sources.clone().unwrap_or_default(),
        exclude_sources: cfg.exclude_sources.clone(),
    }
}

/// `_initialize_dream_tracking` (`service.py:3610-3736`), PostgreSQL mode.
async fn initialize(ready: &Ready, cfg: &DreamConfig, tracking: &mut Tracking) {
    let client = ready.storage.client();
    match cursors::initialize(client, &policy(cfg)).await {
        Ok(value) => {
            tracking.secret = value["secret"].as_str().map(String::from);
            tracking.cursor = value["dream_cursor"].as_f64().unwrap_or(0.0);
            if let Some(updated) = value["updated_states"].as_object()
                && !updated.is_empty()
            {
                let mut bank = ready.bank.write().expect("bank lock");
                for entry in &mut bank.entries {
                    if let Some(state) = updated.get(&entry.id.to_string()).and_then(Value::as_str)
                    {
                        entry.dream_state = Some(state.to_string());
                    }
                }
            }
            let cursor = tracking.cursor;
            ready.cortex.write(|c| c.dream_cursor = cursor);
            tracking.error = None;
            tracking.retryable = false;
        }
        Err(error) => {
            let text = error.text();
            tracking.retryable = matches!(error, Failure::Operational(_));
            tracking.error = Some(
                if text.starts_with("invalid_legacy_dream_cursor:")
                    || text.starts_with("invalid_dream_ack_state:")
                {
                    text.to_string()
                } else {
                    format!("dream_ack_initialization_failed: {text}")
                },
            );
            eprintln!("dream acknowledgement initialization failed: {text}");
        }
    }
    tracking.initialized = true;
}

/// The startup initialization (run lazily), then `_retry_dream_tracking`
/// where the action calls it (`status`, `pull`).
async fn ensure(ready: &Ready, cfg: &DreamConfig, tracking: &mut Tracking, retry: bool) {
    if !tracking.initialized {
        initialize(ready, cfg, tracking).await;
    }
    if retry && tracking.error.is_some() && tracking.retryable {
        initialize(ready, cfg, tracking).await;
    }
}

/// One pending resident, as the pull reports it.
struct Pending {
    id: i64,
    ts: f64,
    payload: Value,
}

/// Whether a resident waits for a dream: pending, from a source the
/// dream takes (`_pending_dream_entries`' filter).
pub(super) fn dream_pending(e: &crate::bank::Entry, cfg: &DreamConfig) -> bool {
    e.dream_state.as_deref() == Some("pending")
        && !crate::bank::superseded_digest(&e.source, e.superseded_at.is_some())
        && match cfg.eligible_sources.as_ref().filter(|s| !s.is_empty()) {
            Some(allowed) => allowed.contains(&e.source),
            None => !cfg.exclude_sources.contains(&e.source),
        }
}

/// When the oldest note that waits for a dream was saved.
pub(crate) fn oldest_unread(ready: &Ready, cfg: &DreamConfig) -> Option<f64> {
    let bank = ready.bank.read().expect("bank lock");
    let unread = bank.entries.iter().filter(|e| dream_pending(e, cfg));
    unread.map(|e| e.ts).reduce(f64::min)
}

/// `_pending_dream_entries` (`service_dream.py:1045-1078`): eligible
/// pending residents ordered by `(timestamp, db_id)`.
fn pending_entries(ready: &Ready, cfg: &DreamConfig, limit: Option<usize>) -> Vec<Pending> {
    let bank = ready.bank.read().expect("bank lock");
    let mut rows: Vec<Pending> = bank
        .entries
        .iter()
        .filter(|e| dream_pending(e, cfg))
        .map(|e| Pending {
            id: e.id,
            ts: e.ts,
            payload: json!({
                "text": e.text, "timestamp": e.ts, "episode_id": e.episode_id,
                "db_id": e.id, "dream_id": null, "source": e.source,
                "authority": e.authority, "distortion_tolerance": e.distortion_tolerance,
            }),
        })
        .collect();
    drop(bank);
    rows.sort_by(|a, b| {
        let ts = if a.ts == b.ts {
            std::cmp::Ordering::Equal
        } else {
            a.ts.total_cmp(&b.ts)
        };
        ts.then(a.id.cmp(&b.id))
    });
    if crate::mutants::active("mcp-dream-pull-newest-first") {
        rows.reverse();
    }
    if let Some(limit) = limit {
        rows.truncate(limit);
    }
    rows
}

/// `dream_pull` (`service_dream.py:1121-1188`).
pub async fn pull(ready: &Ready, cfg: &DreamConfig, limit: i64) -> Result<Value, ToolError> {
    let mut tracking = ready.dream.lock().await;
    ensure(ready, cfg, &mut tracking, true).await;
    let cursor = tracking.display_cursor();
    if let Some((code, detail)) = tracking.error_code() {
        return Ok(
            json!({"error": code, "detail": detail, "cursor": cursor, "count": 0,
                         "entries": []}),
        );
    }
    let cap = usize::try_from(limit.max(0))
        .unwrap_or(usize::MAX)
        .min(token::MAX_ENTRY_IDS);
    let rows = pending_entries(ready, cfg, Some(cap));
    let Some(secret) = tracking.secret.clone().filter(|s| !s.is_empty()) else {
        return Ok(json!({"error": "dream_ack_initialization_failed",
                         "detail": "dream acknowledgement secret is unavailable",
                         "cursor": cursor, "count": 0, "entries": []}));
    };
    let mut out = Map::new();
    out.insert("cursor".into(), json!(cursor));
    out.insert("count".into(), json!(rows.len()));
    out.insert(
        "entries".into(),
        Value::Array(rows.iter().map(|r| r.payload.clone()).collect()),
    );
    if !rows.is_empty() {
        let newest = rows
            .iter()
            .map(|r| r.ts)
            .reduce(|current, next| if next > current { next } else { current })
            .unwrap_or(cursor);
        let generation = token::generation(&secret).map_err(ToolError::Invalid)?;
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let signed =
            token::issue(&secret, &generation, &ids, newest).map_err(ToolError::Invalid)?;
        out.insert("commit_token".into(), json!(signed));
    }
    Ok(Value::Object(out))
}

/// `dream_commit` (`service_dream.py:1190-1302`), PostgreSQL mode.
pub async fn commit(
    ready: &Ready,
    cfg: &DreamConfig,
    persist_errors: &std::sync::atomic::AtomicU64,
    commit_token: &str,
) -> Result<Value, ToolError> {
    let mut tracking = ready.dream.lock().await;
    ensure(ready, cfg, &mut tracking, false).await;
    if let Some((code, detail)) = tracking.error_code() {
        return Ok(json!({"error": code, "detail": detail}));
    }
    let secret = tracking.secret.clone().unwrap_or_default();
    let verified = token::generation(&secret)
        .and_then(|generation| token::verify(commit_token, &secret, &generation));
    let payload = match verified {
        Ok(p) => p,
        Err(_) => {
            return Ok(json!({"error": "invalid_dream_commit_token",
                             "detail": "invalid_dream_commit_token"}));
        }
    };
    let client = ready.storage.client();
    match cursors::acknowledge(client, &payload.entry_ids, payload.display_timestamp).await {
        Ok(value) => {
            let ids = |key: &str| -> Vec<i64> {
                value[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_i64)
                    .collect()
            };
            let acknowledged = ids("acknowledged_ids");
            let missing = ids("missing_ids");
            // The resident copy of a vanished row is retired too.
            if !crate::mutants::active("mcp-dream-commit-resident-stale") {
                let settled: std::collections::HashSet<i64> =
                    acknowledged.iter().chain(&missing).copied().collect();
                let mut bank = ready.bank.write().expect("bank lock");
                for entry in &mut bank.entries {
                    if settled.contains(&entry.id) {
                        entry.dream_state = Some("acknowledged".into());
                    }
                }
            }
            let cursor = value["dream_cursor"].as_f64().unwrap_or(tracking.cursor);
            tracking.cursor = cursor;
            ready.cortex.write(|c| c.dream_cursor = cursor);
            if !missing.is_empty() {
                eprintln!(
                    "dream commit: {} pulled entr{} no longer exist(s); acknowledging the remaining {}",
                    missing.len(),
                    if missing.len() == 1 { "y" } else { "ies" },
                    acknowledged.len()
                );
            }
            let mut out = Map::new();
            out.insert("dream_cursor".into(), json!(cursor));
            out.insert("acknowledged".into(), json!(acknowledged.len()));
            out.insert(
                "newly_acknowledged".into(),
                value["newly_acknowledged"].clone(),
            );
            if !missing.is_empty() {
                out.insert("missing".into(), json!(missing.len()));
            }
            Ok(Value::Object(out))
        }
        Err(e) => {
            let code = match &e {
                Failure::Operational(_) => {
                    persist_errors.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    eprintln!("Dream acknowledgement was not confirmed: {}", e.text());
                    "dream_ack_persist_failed"
                }
                Failure::Refusal(text) => match text.split(':').next().unwrap_or(text) {
                    code @ ("dream_ack_invalid_states" | "dream_ack_missing_entries") => code,
                    _ => "dream_ack_rejected",
                },
            };
            Ok(json!({"error": code, "detail": e.text()}))
        }
    }
}

/// `_DREAM_RUN_COLS` (`storage/postgres.py:3198-3200`).
const RUN_COLS: [&str; 12] = [
    "id",
    "started_at",
    "finished_at",
    "cursor_before",
    "cursor_after",
    "pulled",
    "claims",
    "tallies",
    "status",
    "extractor",
    "writer_id",
    "rolled_back_at",
];

/// `dream_runs` (`service_dream.py:1033-1043`): newest first, None-valued
/// fields dropped per row.
pub async fn runs(ready: &Ready, limit: i64) -> Result<Value, ToolError> {
    let client = ready.storage.client();
    let rows = crate::txn::with_client(client, |c| async move {
        c.query(
            "SELECT id, started_at, finished_at, cursor_before, cursor_after, pulled, \
             claims, tallies, status, extractor, writer_id, rolled_back_at \
             FROM dream_runs ORDER BY id DESC LIMIT $1",
            &[&limit],
        )
        .await
    })
    .await
    .map_err(internal)?;
    let mut out = Vec::new();
    for r in rows {
        let values = [
            json!(r.get::<_, i64>(0)),
            json!(r.get::<_, f64>(1)),
            json!(r.get::<_, Option<f64>>(2)),
            json!(r.get::<_, f64>(3)),
            json!(r.get::<_, Option<f64>>(4)),
            json!(r.get::<_, i32>(5)),
            json!(r.get::<_, i32>(6)),
            r.get::<_, Value>(7),
            json!(r.get::<_, String>(8)),
            json!(r.get::<_, Option<String>>(9)),
            json!(r.get::<_, Option<String>>(10)),
            json!(r.get::<_, Option<f64>>(11)),
        ];
        let mut row = Map::new();
        for (col, v) in RUN_COLS.iter().zip(values) {
            if !v.is_null() {
                row.insert((*col).into(), v);
            }
        }
        out.push(Value::Object(row));
    }
    Ok(json!({"count": out.len(), "runs": out}))
}

// ---------------------------------------------------------------------------
// status
// ---------------------------------------------------------------------------

pub(super) async fn get_meta(client: &Client, key: &str) -> Result<Option<Value>, ToolError> {
    let key = key.to_string();
    crate::txn::with_client(client, |c| async move {
        c.query_opt("SELECT value FROM meta WHERE key = $1", &[&key])
            .await
            .map(|r| r.map(|r| r.get::<_, Value>(0)))
    })
    .await
    .map_err(internal)
}

/// Python `float(x)` where a failure raises out of the status call.
pub(super) fn meta_float(v: Option<&Value>, default: f64) -> Result<f64, String> {
    match v {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(f64::from(u8::from(*b))),
        Some(Value::Number(n)) => n
            .to_string()
            .parse()
            .map_err(|_| "could not convert to float".to_string()),
        Some(Value::String(s)) => super::extractor::py_float_str(s)
            .ok_or_else(|| format!("could not convert string to float: {s:?}")),
        Some(other) => Err(format!(
            "float() argument must be a string or a real number, not {other}"
        )),
    }
}

/// `dict(raw.get("retry", {}))`: its length.
fn retry_len(raw: &Map<String, Value>) -> Result<usize, String> {
    match raw.get("retry") {
        None => Ok(0),
        Some(Value::Object(m)) => Ok(m.len()),
        Some(Value::Array(pairs))
            if pairs
                .iter()
                .all(|p| p.as_array().is_some_and(|a| a.len() == 2)) =>
        {
            let keys: std::collections::HashSet<String> =
                pairs.iter().map(|p| p[0].to_string()).collect();
            Ok(keys.len())
        }
        Some(other) => Err(format!("cannot convert {other} to dict")),
    }
}

/// `_load_infer_cursor` / `_load_digest_cursor`: `(ts, retry count, raw)`.
async fn load_cursor(
    client: &Client,
    key: &str,
) -> Result<(f64, usize, Map<String, Value>), ToolError> {
    match get_meta(client, key).await? {
        Some(Value::Object(raw)) => {
            let ts = meta_float(raw.get("ts"), 0.0).map_err(internal)?;
            let retry = retry_len(&raw).map_err(internal)?;
            Ok((ts, retry, raw))
        }
        _ => Ok((0.0, 0, Map::new())),
    }
}

/// `_episode_entry_counts` (`service.py:6782-6792`).
pub(super) fn episode_entry_counts(ready: &Ready) -> std::collections::HashMap<String, usize> {
    let mut counts = std::collections::HashMap::new();
    let bank = ready.bank.read().expect("bank lock");
    for e in &bank.entries {
        if let Some(ep) = e.episode_id.as_deref().filter(|ep| !ep.is_empty())
            && e.source != "digest"
        {
            *counts.entry(ep.to_string()).or_insert(0) += 1;
        }
    }
    counts
}

/// The subtree of a root: its id and every episode descending from it.
pub(super) fn subtree(log: &crate::episodes::EpisodeLog, root: &str) -> Vec<String> {
    let mut ids = vec![root.to_string()];
    for (i, e) in log.episodes.iter().enumerate() {
        if e.id != root && log.descends_from(i, root) {
            ids.push(e.id.clone());
        }
    }
    ids
}

/// Closed session roots, sorted by `key` (a stable sort, as Python's).
pub(super) fn closed_roots(
    log: &crate::episodes::EpisodeLog,
    keep: impl Fn(&crate::episodes::Episode) -> bool,
) -> Vec<&crate::episodes::Episode> {
    log.episodes
        .iter()
        .filter(|e| {
            e.parent_id.is_none()
                && e.session_key.as_deref().is_some_and(|k| !k.is_empty())
                && e.ended_at.is_some()
                && keep(e)
        })
        .collect()
}

pub(super) fn by_float(a: f64, b: f64) -> std::cmp::Ordering {
    a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal)
}

/// The pass and its status select the same sessions under the writer lock.
/// Only the pass needs to build their extractor context.
pub(super) async fn inference_sessions<'a>(
    ready: &Ready,
    log: &'a EpisodeLog,
    cursor_ts: f64,
) -> Result<Vec<(&'a Episode, Vec<String>)>, ToolError> {
    let mut roots = closed_roots(log, |e| e.ended_at.is_some_and(|t| t > cursor_ts));
    roots.sort_by(|a, b| by_float(a.ended_at.unwrap_or(0.0), b.ended_at.unwrap_or(0.0)));
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    // Sessions that report their own outcomes can stay past the cursor
    // indefinitely. Read the signals once for all of them (#2549, #2553).
    let signalled: std::collections::HashSet<String> =
        crate::txn::with_client(ready.storage.client(), |c| async move {
            c.query(
                "SELECT DISTINCT episode_id FROM outcome_signals WHERE episode_id IS NOT NULL",
                &[],
            )
            .await
        })
        .await
        .map_err(internal)?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let counts = episode_entry_counts(ready);
    // Walk down from each disjoint root instead of scanning the log per
    // root. Only membership matters here: context uses log order for titles.
    let mut children: std::collections::HashMap<&str, Vec<String>> = Default::default();
    for ep in &log.episodes {
        if let Some(parent) = ep.parent_id.as_deref() {
            children.entry(parent).or_default().push(ep.id.clone());
        }
    }
    let mut out = Vec::new();
    for root in roots {
        let mut ids = vec![root.id.clone()];
        let mut i = 0;
        while i < ids.len() {
            if let Some(descendants) = children.remove(ids[i].as_str()) {
                ids.extend(descendants);
            }
            i += 1;
        }
        if ids.iter().any(|id| signalled.contains(id))
            || !ids.iter().any(|id| counts.contains_key(id))
        {
            continue;
        }
        out.push((root, ids));
        if out.len() >= INFER_CANDIDATE_LIMIT {
            break;
        }
    }
    Ok(out)
}

/// `len(_pending_digest_candidates())` (`service_dream.py:3217-3262`).
fn digest_pending(
    ready: &Ready,
    log: &crate::episodes::EpisodeLog,
    cfg: &DreamConfig,
    cursor_ts: f64,
    raw: &Map<String, Value>,
) -> usize {
    let cap = usize::try_from(cfg.digest_max_per_cycle.max(0)).unwrap_or(usize::MAX);
    let counts = episode_entry_counts(ready);
    let digested: std::collections::HashSet<String> = {
        let bank = ready.bank.read().expect("bank lock");
        bank.entries
            .iter()
            .filter(|e| e.source == "digest" && e.superseded_at.is_none())
            .filter_map(|e| e.episode_id.clone().filter(|ep| !ep.is_empty()))
            .collect()
    };
    let list = |key: &str| -> Vec<String> {
        raw.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().map(super::extractor::py_str).collect())
            .unwrap_or_default()
    };
    let regenerate: std::collections::HashSet<String> = list("regenerate").into_iter().collect();
    let mut deferred = std::collections::HashMap::new();
    for (i, rid) in list("context_deferred").into_iter().enumerate() {
        deferred.insert(rid, i as i64);
    }
    let mut roots = closed_roots(log, |e| {
        e.ended_at.is_some_and(|t| t > cursor_ts) || regenerate.contains(&e.id)
    });
    roots.sort_by(|a, b| {
        let da = deferred.get(&a.id).copied().unwrap_or(-1);
        let db = deferred.get(&b.id).copied().unwrap_or(-1);
        da.cmp(&db)
            .then_with(|| by_float(a.ended_at.unwrap_or(0.0), b.ended_at.unwrap_or(0.0)))
    });
    let mut out = 0;
    for root in roots {
        if digested.contains(&root.id) {
            continue;
        }
        let n: usize = subtree(log, &root.id)
            .iter()
            .map(|i| counts.get(i).copied().unwrap_or(0))
            .sum();
        if n == 0 {
            continue;
        }
        out += 1;
        if out >= cap {
            break;
        }
    }
    out
}

/// Python `round(x, n)`.
fn py_round(x: f64, n: usize) -> f64 {
    format!("{x:.n$}").parse().unwrap_or(x)
}

/// `deep_dream_need` (`service_dream.py:3677-3710`).
pub(crate) async fn deep_dream_need(
    ready: &Ready,
    config: &Config,
    now: f64,
) -> Result<Value, ToolError> {
    let cfg = &config.deep_dream;
    let client = ready.storage.client();
    let mark = get_meta(client, "deep_last_apply").await?;
    let max_id: i64 = crate::txn::with_client(client, |c| async move {
        c.query_one("SELECT coalesce(max(id), 0)::bigint FROM entities", &[])
            .await
            .map(|r| r.get(0))
    })
    .await
    .map_err(internal)?;
    let Some(mark) = mark else {
        if max_id == 0 {
            return Ok(json!({"recommended": false, "reason": "empty graph",
                             "last_apply_at": null}));
        }
        return Ok(json!({"recommended": true,
                         "reason": format!("never deep-dreamed ({max_id} entities)"),
                         "last_apply_at": null, "new_entities": max_id}));
    };
    let mark_id = match mark.get("max_entity_id") {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .ok_or_else(|| internal("invalid deep_last_apply max_entity_id"))?,
        Some(Value::String(s)) => super::extractor::py_int_str(s)
            .and_then(|v| i64::try_from(v).ok())
            .ok_or_else(|| internal("invalid deep_last_apply max_entity_id"))?,
        Some(Value::Bool(b)) => i64::from(*b),
        _ => return Err(internal("KeyError: 'max_entity_id'")),
    };
    let new: i64 = crate::txn::with_client(client, |c| async move {
        c.query_one("SELECT count(*) FROM entities WHERE id > $1", &[&mark_id])
            .await
            .map(|r| r.get(0))
    })
    .await
    .map_err(internal)?;
    let ts = meta_float(
        Some(mark.get("ts").ok_or_else(|| internal("KeyError: 'ts'"))?),
        0.0,
    )
    .map_err(internal)?;
    let days = (now - ts) / 86400.0;
    let mut out = Map::new();
    out.insert("recommended".into(), json!(false));
    out.insert("reason".into(), json!("below thresholds"));
    out.insert("last_apply_at".into(), mark["ts"].clone());
    out.insert("new_entities".into(), json!(new));
    out.insert("days_since".into(), json!(py_round(days, 2)));
    if cfg.auto_min_new_entities != 0 && new >= cfg.auto_min_new_entities {
        out.insert("recommended".into(), json!(true));
        out.insert(
            "reason".into(),
            json!(format!("{new} new entities since the last deep apply")),
        );
    } else if cfg.auto_interval_days != 0.0 && days >= cfg.auto_interval_days {
        out.insert("recommended".into(), json!(true));
        out.insert(
            "reason".into(),
            json!(format!("{days:.1} days since the last deep apply")),
        );
    }
    Ok(Value::Object(out))
}

/// `review_queue_health(include_agreement=...)` (`service_dream.py:3717-3787`):
/// the status call asks for the judge agreement block, the session-start
/// briefing does not.
pub(crate) async fn review_queue_health(
    ready: &Ready,
    config: &Config,
    now: f64,
    include_agreement: bool,
) -> Value {
    let quiet = json!({"needed": false, "reasons": []});
    match review_queue_inner(ready, config, now, include_agreement).await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("review-queue health failed: {e}");
            json!({"error": e, "attention": quiet})
        }
    }
}

async fn review_queue_inner(
    ready: &Ready,
    config: &Config,
    now: f64,
    include_agreement: bool,
) -> Result<Value, String> {
    let cfg = &config.deep_dream;
    let client = ready.storage.client();
    let rows = crate::txn::with_client(client, |c| async move {
        c.query(
            "SELECT kind, count(*), min(created_at), \
                    min(created_at) FILTER (WHERE judge_verdict IS NULL) \
             FROM entity_proposals WHERE status = 'pending' GROUP BY kind \
             UNION ALL \
             SELECT 'link', count(*), min(created_at), \
                    min(created_at) FILTER (WHERE judge_verdict IS NULL) \
             FROM edge_proposals WHERE status = 'pending'",
            &[],
        )
        .await
    })
    .await
    .map_err(|e| format!("{}: {e}", "OperationalError"))?;
    let age = |ts: Option<f64>| ts.map(|t| py_round((now - t).max(0.0) / 86400.0, 2));
    let queues = ["merge", "link", "junk"].map(|name| {
        let row = rows.iter().find(|r| r.get::<_, String>(0) == name);
        ReviewQueue {
            name,
            pending: row.map_or(0, |r| r.get(1)),
            oldest_days: age(row.and_then(|r| r.get(2))),
            unjudged_days: age(row.and_then(|r| r.get(3))),
        }
    });
    let (mut over, mut seen): (Vec<&str>, Vec<&str>) = Default::default();
    let mut reasons: Vec<String> = Vec::new();
    for q in &queues {
        let why = q.reasons(cfg);
        if !why.is_empty() {
            over.push(q.name);
            if q.seen(cfg) {
                seen.push(q.name);
            }
        }
        reasons.extend(why);
    }
    let failing = ready.dream_run.judge_failures.failing(config);
    reasons.extend(super::judge_health::reasons(&failing));
    let [merge, link, junk] = &queues;
    let agreement = if include_agreement {
        Some(
            super::judge_agreement::judge_agreement(
                client,
                now,
                cfg.judge_accept_min_confidence,
                cfg.judge_reject_min_confidence_2,
                cfg.link_two_vote_min_confidence,
            )
            .await,
        )
    } else {
        None
    };
    let mut out = Map::new();
    out.insert(
        "pending".into(),
        json!({"merge": merge.pending, "junk": junk.pending, "link": link.pending}),
    );
    out.insert("oldest_merge_age_days".into(), json!(merge.oldest_days));
    out.insert(
        "oldest_unjudged_merge_age_days".into(),
        json!(merge.unjudged_days),
    );
    out.insert("oldest_link_age_days".into(), json!(link.oldest_days));
    out.insert("oldest_junk_age_days".into(), json!(junk.oldest_days));
    out.insert("judges".into(), Value::Object(review_queue_judges(cfg)));
    out.insert("judge_failures".into(), super::judge_health::view(&failing));
    if let Some(agreement) = agreement {
        out.insert("judge_agreement".into(), agreement);
    }
    out.insert(
        "attention".into(),
        json!({"needed": !reasons.is_empty(), "reasons": reasons, "queues": over,
               "seen": seen}),
    );
    Ok(Value::Object(out))
}

/// One review queue as the status sees it.
struct ReviewQueue {
    name: &'static str,
    pending: i64,
    oldest_days: Option<f64>,
    /// The age of the oldest proposal with no first verdict.
    unjudged_days: Option<f64>,
}

impl ReviewQueue {
    /// Whether this queue's judge applies verdicts by itself, and its
    /// configured mode as a reason names it.
    fn judge(&self, cfg: &crate::config::DeepDreamConfig) -> (bool, String) {
        let (applies, key) = match self.name {
            "merge" => (
                matches!(cfg.judge_mode.as_str(), "auto-reject" | "auto"),
                "judge_mode",
            ),
            "link" => (cfg.link_judge_mode == "auto", "link_judge_mode"),
            _ => (cfg.junk_judge_mode == "auto", "junk_judge_mode"),
        };
        if cfg.judges_enabled {
            (applies, crate::pyjson::py_str(&cfg.as_dict[key]))
        } else {
            (false, "disabled (judges_enabled false)".into())
        }
    }

    /// `days`, when the age rule holds for it.
    fn late(&self, days: Option<f64>, cfg: &crate::config::DeepDreamConfig) -> Option<f64> {
        let limit = cfg.review_queue_alert_age_days;
        days.filter(|d| {
            limit != 0.0 && *d >= limit && self.pending >= cfg.review_queue_alert_min_pending
        })
    }

    /// Whether the judge did its part here: it applies verdicts by itself
    /// and has been through every proposal, or through the ones that are
    /// late. That is less than a vote: a row its reply left out is stamped
    /// as judged too.
    fn seen(&self, cfg: &crate::config::DeepDreamConfig) -> bool {
        self.judge(cfg).0
            && (self.unjudged_days.is_none()
                || (self.late(self.unjudged_days, cfg).is_none()
                    && self.late(self.oldest_days, cfg).is_some()))
    }

    /// Why this queue needs a person: too many proposals, or enough of them
    /// with one waiting too long, whether or not a judge has seen it. That
    /// does not settle every proposal: one the judge is unsure of waits for a
    /// further opinion or a person, as really as an unjudged one (#1517). The
    /// reason says no more than that, since these rows do not show which of
    /// the two it waits for.
    fn reasons(&self, cfg: &crate::config::DeepDreamConfig) -> Vec<String> {
        let (name, n) = (self.name, self.pending);
        let mut out = Vec::new();
        if cfg.review_queue_alert_pending != 0 && n >= cfg.review_queue_alert_pending {
            out.push(format!(
                "{n} {name} proposals pending (alert at {})",
                cfg.review_queue_alert_pending
            ));
        }
        let (applies, judge) = self.judge(cfg);
        if applies && let Some(days) = self.late(self.unjudged_days, cfg) {
            out.push(format!(
                "oldest unjudged {name} proposal {days:.0} days old ({n} pending) while the \
                 {name} judge is {judge}"
            ));
        } else if let Some(days) = self.late(self.oldest_days, cfg) {
            out.push(if applies {
                format!(
                    "oldest pending {name} proposal {days:.0} days old ({n} pending): the {name} \
                     judge has seen it, and it still waits"
                )
            } else {
                format!(
                    "oldest pending {name} proposal {days:.0} days old ({n} pending) while the \
                     {name} judge is {judge}"
                )
            });
        }
        out
    }
}

/// The operational modes are strings; status retains Python's configured
/// values (including YAML False) rather than reporting the effective mode.
fn review_queue_judges(cfg: &crate::config::DeepDreamConfig) -> Map<String, Value> {
    JUDGE_FIELDS
        .into_iter()
        .map(|key| (key.into(), cfg.as_dict[key].clone()))
        .collect()
}

/// `dream_status` (`service_dream.py:3035-3118`).
pub async fn status(ready: &Ready, config: &Config) -> Result<Value, ToolError> {
    let cfg = &config.dream;
    let ws = ready.write.lock().await;
    let mut tracking = ready.dream.lock().await;
    ensure(ready, cfg, &mut tracking, true).await;
    // Taken before whether a pass is due is read: a store or reinstatement
    // after it makes the probe's answer one applied as if a pass were due.
    let due_mark = super::ticks::DueMark::take(ready, cfg);
    let backlog = if tracking.error.is_some() {
        0
    } else {
        pending_entries(ready, cfg, None).len()
    };
    let latest = {
        let bank = ready.bank.read().expect("bank lock");
        bank.entries
            .iter()
            .map(|e| e.ts)
            // `max()`: an item replaces the best only when greater.
            .fold(None, |best: Option<f64>, ts| match best {
                Some(b) if ts > b => Some(ts),
                Some(b) => Some(b),
                None => Some(ts),
            })
            .unwrap_or(0.0)
    };
    let cursor = tracking.display_cursor();
    let endpoints = super::extractor::resolve_endpoints(cfg);
    let has_extractor = endpoints.has_primary() || endpoints.has_fallback();
    let client = ready.storage.client();
    let m = &config.memory;
    let (infer, retry) = if m.lessons_enabled
        && m.lessons_infer_outcomes
        && m.lessons_infer_outcomes_max_signals > 0
        && has_extractor
    {
        let (ts, retry, _) = load_cursor(client, INFER_CURSOR_KEY).await?;
        (inference_sessions(ready, &ws.log, ts).await?.len(), retry)
    } else {
        (0, 0)
    };
    let (digest, digest_retry) = if cfg.digest_enabled && has_extractor {
        let (ts, retry, raw) = load_cursor(client, DIGEST_CURSOR_KEY).await?;
        (digest_pending(ready, &ws.log, cfg, ts, &raw), retry)
    } else {
        (0, 0)
    };
    let error = tracking.error_code();
    drop(tracking);
    let last_dream_extractor = ready
        .dream_run
        .last_dream_extractor
        .lock()
        .expect("extractor record")
        .clone();
    let now = crate::episodes::now();
    let idle = if latest != 0.0 { now - latest } else { 0.0 };
    let would_fire = error.is_none()
        && cfg.enabled
        && ((backlog as i64) >= cfg.min_batch
            || (backlog >= 1 && idle >= cfg.idle_seconds)
            || infer >= 1
            || (digest >= 1 && backlog == 0));
    let deep = deep_dream_need(ready, config, now).await?;
    let review = review_queue_health(ready, config, now, true).await;
    drop(ws);
    let mut out = Map::new();
    out.insert("backlog".into(), json!(backlog));
    out.insert("idle_seconds".into(), json!(idle));
    out.insert("dream_cursor".into(), json!(cursor));
    out.insert("would_fire".into(), json!(would_fire));
    // The dream in flight (null when none runs) and how the last one ended
    // (null before the first since start): one short lock, no await.
    let (running, last_run) = ready.dream_run.flight.view();
    out.insert("running".into(), running);
    out.insert("last_run".into(), last_run);
    out.insert(
        "infer_outcomes".into(),
        json!({"pending": infer, "retry_pending": retry}),
    );
    out.insert(
        "digests".into(),
        json!({"pending": digest, "retry_pending": digest_retry}),
    );
    out.insert("deep_dream".into(), deep);
    out.insert("review_queue".into(), review);
    // The extractor fields probe the primary beside a fallback, so they are
    // read first, with no lock held; a healthy probe is then applied to the
    // tracker before its snapshot, so `primary_healthy` and the stall are
    // one view. The start is taken before the reads: a failure recorded
    // after it makes the answer too old to close anything.
    let probe_started = crate::episodes::now();
    let extractor =
        super::extractor::status_extractor_fields(cfg, last_dream_extractor.as_ref()).await;
    // A store or reinstatement since the mark may have made a pass due
    // after `would_fire` was read; a healthy answer is then applied as if
    // one were. The stall tracker is process-local; the overdue rule
    // applies once a sweep runs (its tick sets the interval).
    let (mut stall, last_stall) = super::run::StallTracker::status_view(
        &ready.dream_run.stall,
        extractor.get("primary_healthy"),
        endpoints.primary_url.as_deref(),
        probe_started,
        || due_mark.passed(ready, cfg),
        (
            backlog as i64,
            cfg.min_batch,
            // Settings without a model are no failure of unknown cause.
            would_fire && endpoints.missing().is_none(),
            cfg.sweep_interval_seconds,
        ),
    );
    if let Some(record) = stall.as_object_mut() {
        ready.dream_run.add_retry(cfg, record);
    }
    let mut notice = super::run::stall_line(stall.as_object(), None);
    if notice.is_empty()
        && cfg.enabled
        && let Some(missing) = super::extractor::missing_line(cfg)
    {
        notice = super::stall_text::waiting_line(&missing);
    }
    out.insert("stall".into(), stall);
    out.insert("last_stall".into(), last_stall);
    out.insert(
        "stall_line".into(),
        if notice.is_empty() {
            Value::Null
        } else {
            json!(notice)
        },
    );
    out.extend(extractor);
    if let Some((code, detail)) = error {
        out.insert("error".into(), json!(code));
        out.insert("detail".into(), json!(detail));
    }
    Ok(Value::Object(out))
}

// ---------------------------------------------------------------------------
// MCP
// ---------------------------------------------------------------------------

/// The tools this module serves on `/mcp` (`mcp::dispatch::registry`).
pub fn mcp_tools() -> Vec<(&'static str, crate::mcp::dispatch::ToolFn)> {
    vec![(TOOL, mcp_memory_dream)]
}

fn positive(args: &Map<String, Value>, key: &str, default: i64) -> i64 {
    // `limit or default`: the binding refuses anything under 1.
    args.get(key)
        .and_then(Value::as_i64)
        .filter(|v| *v != 0)
        .unwrap_or(default)
}

fn mcp_memory_dream<'a>(app: &'a crate::http::App, call: ToolCall<'a>) -> ToolFuture<'a> {
    let action = call
        .args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if action == "run" {
        let service = app.service.clone();
        let limit = call.args.get("limit").and_then(Value::as_i64);
        let caller = crate::episodes::Caller {
            header_session: call.ident.header_session.clone(),
            transport_session: call.ident.transport_session.clone(),
        };
        let writer = call.ident.writer.clone();
        return Box::pin(async move {
            let ready = service.ensure_init().await.map_err(internal)?;
            let r2 = ready.clone();
            let svc = service.clone();
            ready
                .writes
                .spawn(async move {
                    super::run::run_auto(
                        &svc,
                        svc.runtime_config(),
                        r2,
                        caller,
                        writer,
                        limit,
                        super::flight::Trigger::Mcp,
                    )
                    .await
                })
                .await
                .map_err(internal)?
        });
    }
    if action == "deep" {
        // `apply: bool = False`, `snippets: bool = True`.
        let apply = call
            .args
            .get("apply")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let snippets = call
            .args
            .get("snippets")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let service = app.service.clone();
        // Detached (a disconnect must not cancel a half-applied write); the
        // deep dream takes the writer lock itself, in Python's windows.
        return Box::pin(async move {
            let ready = app.service.ensure_init().await.map_err(internal)?;
            let r2 = ready.clone();
            ready
                .writes
                .spawn(async move { super::deep::deep(&service, &r2, apply, snippets).await })
                .await
                .map_err(internal)?
        });
    }
    if action == "rollback" {
        let run_id = call
            .args
            .get("run_id")
            .filter(|v| !v.is_null())
            .map(Value::as_i64);
        let caller = crate::episodes::Caller {
            header_session: call.ident.header_session.clone(),
            transport_session: call.ident.transport_session.clone(),
        };
        let writer = call.ident.writer.clone();
        let service = app.service.clone();
        // Detached: a disconnect must not cancel a half-unwound journal.
        return Box::pin(async move {
            let ready = service.ensure_init().await.map_err(internal)?;
            let r2 = ready.clone();
            ready
                .writes
                .spawn(async move {
                    super::rollback::rollback(&service, &r2, &caller, &writer, run_id).await
                })
                .await
                .map_err(internal)?
        });
    }
    if !matches!(action.as_str(), "status" | "pull" | "commit" | "runs") {
        return Box::pin(async move { Ok(json!({"error": "unknown_action", "actions": ACTIONS})) });
    }
    if action == "commit" && call.args.get("commit_token").is_none_or(Value::is_null) {
        let legacy = call.args.get("cursor").is_some_and(|c| !c.is_null());
        return Box::pin(async move {
            Ok(if legacy {
                json!({"error": "legacy_cursor_unsupported",
                       "detail": "Timestamp commits are unsafe. Pull again and pass the returned commit_token."})
            } else {
                json!({"error": "commit_token_required"})
            })
        });
    }
    let service = app.service.clone();
    let args = call.args.clone();
    Box::pin(async move {
        let ready = service.ensure_init().await.map_err(internal)?;
        let r2 = ready.clone();
        let svc = service.clone();
        ready
            .writes
            .spawn(async move { run_action(&svc, r2, &action, &args).await })
            .await
            .map_err(internal)?
    })
}

async fn run_action(
    service: &Arc<crate::service::Service>,
    ready: Arc<Ready>,
    action: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolError> {
    let config = &service.runtime_config();
    match action {
        "status" => status(&ready, config).await,
        "runs" => {
            let _ws = ready.write.lock().await;
            runs(&ready, positive(args, "limit", 10)).await
        }
        "pull" => {
            let _ws = ready.write.lock().await;
            pull(&ready, &config.dream, positive(args, "limit", 40)).await
        }
        _ => {
            let _ws = ready.write.lock().await;
            let token = args
                .get("commit_token")
                .and_then(Value::as_str)
                .unwrap_or_default();
            commit(&ready, &config.dream, &service.persist_errors, token).await
        }
    }
}

#[cfg(test)]
mod yaml_mode_tests {
    #[test]
    fn review_queue_keeps_false_judge_modes() {
        let mut config = crate::config::DeepDreamConfig {
            judge_mode: "off".into(),
            link_judge_mode: "off".into(),
            ..Default::default()
        };
        for key in ["judge_mode", "link_judge_mode"] {
            config
                .as_dict
                .insert(key.into(), serde_json::Value::Bool(false));
        }
        let judges = super::review_queue_judges(&config);
        assert_eq!(judges["judge_mode"], serde_json::Value::Bool(false));
        assert_eq!(judges["link_judge_mode"], serde_json::Value::Bool(false));
        let queue = super::ReviewQueue {
            name: "merge",
            pending: 0,
            oldest_days: None,
            unjudged_days: None,
        };
        assert_eq!(queue.judge(&config), (false, "False".into()));
    }
}

#[cfg(test)]
#[path = "review_queue_tests.rs"]
mod review_queue_tests;
