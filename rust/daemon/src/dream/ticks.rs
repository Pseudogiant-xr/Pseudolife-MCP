//! The sweep's dream work after its reapers (`memory/dream.py`
//! `run_sweep_once` 2398-2547): the analyzer filing tick, the deep tick,
//! the merge judge, `dream_status`, the stall tick and the automatic dream;
//! and the session-end dream (`service_dream.py` `_fire_and_forget_dream`
//! 3120-3131), which a SessionEnd hook fires without waiting for it.
//!
//! Each step is the Python step's port; a step that Python wraps in its own
//! `try` never fails the tick here either (it logs and answers its `error`
//! shape), and one Python lets propagate (the analyzer tick, `dream_status`)
//! ends the tick, as an exception ends Python's.
//!
//! Each step is a run of its own: it takes one snapshot of the running
//! settings at its start and finishes with it. A Console save therefore
//! never lands inside a step and counts from the next one, not from the next
//! tick, which can be many minutes of judging away.
//!
//! Of the review-queue judges between the merge judge and `dream_status`,
//! the link, junk, curation and candidate judges run (`queue_judges.rs`,
//! `curation_judge.rs`, `candidates.rs`).

use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Map, Value, json};

use super::run::StallTracker;
use crate::bank::Entry;
use crate::config::{Config, DreamConfig};
use crate::episodes::Caller;
use crate::mcp::dispatch::ToolError;
use crate::service::{Ready, Service};

/// The deep-dream result keys the tick keeps (`deep_dream_tick`'s slim).
const DEEP_TICK_KEYS: [&str; 12] = [
    "applied",
    "error",
    "rescored",
    "superseded",
    "merged",
    "merge_proposed",
    "junk_proposed",
    "junk_deleted",
    "scoped",
    "analyzer_filed",
    "orphans_deleted",
    "snapshot",
];

fn log_value(prefix: &str, v: &Value) {
    eprintln!("{prefix}: {}", crate::pyjson::dumps(v));
}

/// `deep_dream_tick` (`service_dream.py:3824-3845`): when the need signal
/// recommends it, run the deep dream's apply without snippets (rescore,
/// junk, scopes, proposals, snapshot first; never the judgment step).
/// Never fails the sweep: a failure answers `fired: false` with its text.
pub async fn deep_dream_tick(svc: &Service, config: &Config, ready: &Ready) -> Value {
    let cfg = &config.deep_dream;
    if !cfg.auto_tick || crate::mutants::active("mcp-sweep-no-deep-tick") {
        return json!({"fired": false, "reason": "disabled"});
    }
    let need = {
        let _ws = ready.write.lock().await;
        super::service::deep_dream_need(ready, config, crate::episodes::now()).await
    };
    let need = match need {
        Ok(n) => n,
        Err(e) => return json!({"fired": false, "reason": format!("error: {}", error_text(&e))}),
    };
    if need.get("recommended").and_then(Value::as_bool) != Some(true) {
        return json!({"fired": false, "reason": "below_threshold", "need": need});
    }
    let result = match super::deep::deep_dream(svc, config, ready, true, false).await {
        Ok(r) => r,
        Err(e) => return json!({"fired": false, "reason": format!("error: {}", error_text(&e))}),
    };
    let mut out = Map::new();
    out.insert("fired".into(), json!(true));
    out.insert(
        "reason".into(),
        need.get("reason").cloned().unwrap_or(Value::Null),
    );
    for k in DEEP_TICK_KEYS {
        if let Some(v) = result.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    Value::Object(out)
}

/// `str(exc)` for a step's failure: `code: detail`, or the text.
fn error_text(e: &ToolError) -> String {
    match e {
        ToolError::Refused { code, detail, .. } => match detail {
            Some(d) => format!("{code}: {d}"),
            None => code.clone(),
        },
        ToolError::Invalid(t) | ToolError::FileNotFound(t) => t.clone(),
        ToolError::Internal(e) => e.to_string(),
    }
}

/// The deep tick's answer is worth a log line only when it fired
/// (`if deep and deep.get("fired")`).
fn fired(v: &Value) -> bool {
    v.get("fired").and_then(Value::as_bool) == Some(true)
}

/// The settings the tick's next step runs with, or none when dreaming was
/// switched off since the tick began: no further step starts. One snapshot
/// answers both, so a save between them cannot start a step that it forbids.
fn next_step(svc: &Service) -> Option<Arc<Config>> {
    let config = svc.runtime_config();
    config.dream.enabled.then_some(config)
}

/// `run_sweep_once` after the reapers and the `dream.enabled` gate.
pub async fn sweep(
    svc: &Service,
    ready: &Arc<Ready>,
    stop: &tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    let done = steps(svc, ready, stop).await;
    // The pause of a judge that failed begins here, as the wait for the next
    // sweep does: a model that hangs cannot use it up in the sweep itself.
    let failures = &ready.dream_run.judge_failures;
    failures.sweep_ended(Instant::now());
    done
}

async fn steps(
    svc: &Service,
    ready: &Arc<Ready>,
    stop: &tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    // Asked again here: pruning, or the bank's start, came before this.
    let Some(config) = next_step(svc) else {
        return Ok(());
    };
    // The analyzer's bounded filing pass, before the judges so what it
    // files is eligible for this tick's review. Python lets it raise.
    let analyzer = super::deep::analyzer_duplicate_tick(&config.deep_dream, ready)
        .await
        .map_err(|e| error_text(&e))?;
    if analyzer.get("filed").and_then(Value::as_i64).unwrap_or(0) != 0
        || analyzer.get("error").is_some()
    {
        log_value("analyzer duplicate tick", &analyzer);
    }
    let Some(config) = next_step(svc) else {
        return Ok(());
    };
    let deep = deep_dream_tick(svc, &config, ready).await;
    if fired(&deep) {
        log_value("deep-dream tick fired", &deep);
    }
    // The merge judge checks its gates first and initializes inside its
    // own `try` (`service_dream.py:4576-4596`).
    let failures = &ready.dream_run.judge_failures;
    // Each judge runs with the settings of the moment it is asked, and its
    // failure counts under the same ones: one snapshot for both. What failed
    // too often under them is left out for a while (#2610).
    let Some(asked) = next_step(svc) else {
        return Ok(());
    };
    let paused = failures.paused("merge", &asked, Instant::now());
    if !paused.judge() {
        let judged = super::judge::deep_dream_judge(svc, &asked, paused, stop).await;
        failures.record("merge", &judged, &asked, paused);
        if super::judge::worth_logging(&judged) {
            log_value("deep-dream judge", &Value::Object(judged));
        }
    }
    // The review-queue judges, each a bounded, mode-gated batch that never
    // fails the tick.
    let Some(asked) = next_step(svc) else {
        return Ok(());
    };
    let paused = failures.paused("link", &asked, Instant::now());
    if !paused.judge() {
        let links = super::queue_judges::deep_dream_judge_links(svc, &asked, paused, stop).await;
        failures.record("link", &links, &asked, paused);
        if super::queue_judges::worth_logging(&links) {
            log_value("deep-dream judge_links", &Value::Object(links));
        }
    }
    let Some(asked) = next_step(svc) else {
        return Ok(());
    };
    let paused = failures.paused("junk", &asked, Instant::now());
    if !paused.judge() {
        let junk = super::queue_judges::deep_dream_judge_junk(svc, &asked, stop).await;
        failures.record("junk", &junk, &asked, paused);
        if super::queue_judges::worth_logging(&junk) {
            log_value("deep-dream judge_junk", &Value::Object(junk));
        }
    }
    let Some(asked) = next_step(svc) else {
        return Ok(());
    };
    let paused = failures.paused("curation", &asked, Instant::now());
    if !paused.judge() {
        let curation = super::curation_judge::deep_dream_judge_curation(svc, &asked, stop).await;
        failures.record("curation", &curation, &asked, paused);
        if super::queue_judges::worth_logging(&curation) {
            log_value("deep-dream judge_curation", &Value::Object(curation));
        }
    }
    let Some(asked) = next_step(svc) else {
        return Ok(());
    };
    let paused = failures.paused("candidate", &asked, Instant::now());
    if !paused.judge() {
        let candidates = super::candidates::deep_dream_judge_candidates(svc, &asked, stop).await;
        failures.record("candidate", &candidates, &asked, paused);
        if super::queue_judges::worth_logging(&candidates) {
            log_value("deep-dream judge_candidates", &Value::Object(candidates));
        }
    }
    // Whether a dream is due, and the dream: one snapshot for both, so the
    // settings that let it start are the ones it runs with.
    let (config, status) = loop {
        if *stop.borrow() {
            return Ok(());
        }
        let Some(config) = next_step(svc) else {
            return Ok(());
        };
        // Taken before the status reads whether a pass is due, so a store in
        // between still counts as one for the stall probe.
        let due_mark = DueMark::take(ready, &config.dream);
        // A dream that outlived a save can record its failure after it.
        svc.settle_stall();
        let status = super::service::status(ready, &config)
            .await
            .map_err(|e| error_text(&e))?;
        stall_tick(svc, &config.dream, ready, &status, due_mark).await;
        // Both wait seconds for health checks. After a save in between, the
        // question is asked again under the new settings.
        if Arc::ptr_eq(&config, &svc.runtime_config()) {
            break (config, status);
        }
    };
    // Nobody set an extractor up: every tick would only find that again.
    if super::extractor::resolve_endpoints(&config.dream).unset() {
        return Ok(());
    }
    if status.get("would_fire").and_then(Value::as_bool) != Some(true)
        || crate::mutants::active("mcp-sweep-no-auto-dream")
    {
        return Ok(());
    }
    let Some(me) = svc.handle() else {
        eprintln!(
            "dream sweep: the service handle is not installed; the automatic dream is skipped"
        );
        return Ok(());
    };
    // The tick holds the dream itself and drops it when shutdown begins: a
    // model call can take its whole timeout (240 s by default), and
    // `Background::shutdown` waits for this tick. (Not an admitted write
    // task: those are drained before the stop signal is sent.) A dropped
    // pass writes nothing more, as Python's sweep thread dies with the
    // process; a transaction it had open is rolled back before the writer
    // client's next use (`txn`).
    let job = super::run::run_auto(
        &me,
        config,
        ready.clone(),
        background_caller(),
        background_writer(),
        None,
        super::flight::Trigger::Sweep,
    );
    let mut rx = stop.clone();
    let stopped = async move {
        // A dropped sender (no background owner) never stops the tick.
        if rx.wait_for(|v| *v).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        done = job => match done {
            Ok(result) => log_value("dream sweep fired", &result),
            Err(e) => return Err(error_text(&e)),
        },
        () = stopped => {
            eprintln!("dream sweep: shutting down; the automatic dream in flight is abandoned");
        }
    }
    Ok(())
}

/// A background dream's caller: no request, so no session.
fn background_caller() -> Caller {
    Caller {
        header_session: None,
        transport_session: None,
    }
}

/// A background dream's writer: the process default (`PSEUDOLIFE_WRITER_ID`,
/// else `unknown`), as Python resolves it outside a request.
fn background_writer() -> String {
    crate::mcp::identity::env_writer().unwrap_or_else(|| "unknown".to_string())
}

/// `dream_stall_tick(status)` (`service_dream.py:2958-2971`): arm and apply
/// the overdue rule with the sweep's interval, then post a notice that is
/// due. Without a fallback, `dream_status` does not probe the primary, so
/// the tick does: once, while a stall a healthy answer would close is open
/// and no pass is due.
pub async fn stall_tick(
    svc: &Service,
    cfg: &DreamConfig,
    ready: &Ready,
    status: &Value,
    due_mark: DueMark,
) {
    let would_fire = status.get("would_fire").and_then(Value::as_bool) == Some(true);
    if let Some(url) = primary_to_probe(status) {
        probe_for_stall(
            &ready.dream_run.stall,
            url,
            || super::extractor::primary_answers(cfg, url, PRIMARY_ONLY_PROBE_SECONDS),
            || due_mark.passed(ready, cfg),
        )
        .await;
    }
    {
        let mut tracker = ready.dream_run.stall.lock().expect("stall tracker");
        tracker.set_sweep_interval(cfg.sweep_interval_seconds);
        tracker.check_overdue(
            status.get("backlog").and_then(Value::as_i64).unwrap_or(0),
            cfg.min_batch,
            // Settings without a model are no failure of unknown cause.
            would_fire && super::extractor::resolve_endpoints(cfg).missing().is_none(),
            cfg.sweep_interval_seconds,
        );
    }
    stall_notify(svc, cfg, ready).await;
}

/// The primary the sweep's tick probes for the stall, from its `dream_status`:
/// only when the status made no probe (no fallback beside the primary),
/// nothing is due, and a primary URL is set.
pub(super) fn primary_to_probe(status: &Value) -> Option<&str> {
    let would_fire = status.get("would_fire").and_then(Value::as_bool) == Some(true);
    let unprobed = status.get("primary_healthy").is_none_or(Value::is_null);
    let primary = status
        .get("primary_url")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty());
    primary.filter(|_| unprobed && !would_fire)
}

/// What tells whether a pass may have become due after a moment: the
/// moment, and how many residents waited for a dream then. Taken before
/// `dream_status` reads whether a pass is due.
#[derive(Debug, Clone, Copy)]
pub struct DueMark {
    at: f64,
    pending: usize,
}

impl DueMark {
    pub fn take(ready: &Ready, cfg: &DreamConfig) -> Self {
        let at = crate::episodes::now();
        Self::of(&ready.bank.read().expect("bank lock").entries, cfg, at)
    }

    pub(super) fn of(entries: &[Entry], cfg: &DreamConfig, at: f64) -> Self {
        DueMark {
            at,
            pending: waiting(entries, cfg),
        }
    }

    pub fn passed(&self, ready: &Ready, cfg: &DreamConfig) -> bool {
        self.passed_over(&ready.bank.read().expect("bank lock").entries, cfg)
    }

    /// Whether a pass may have become due since the mark: a memory stored
    /// at or after it (a store's time is its arrival), or a change in how
    /// many wait for a dream (a reinstated memory keeps its old time).
    pub(super) fn passed_over(&self, entries: &[Entry], cfg: &DreamConfig) -> bool {
        entries.iter().any(|e| e.ts >= self.at) || waiting(entries, cfg) != self.pending
    }
}

/// How many residents wait for a dream (`service::dream_pending`).
fn waiting(entries: &[Entry], cfg: &DreamConfig) -> usize {
    entries
        .iter()
        .filter(|e| super::service::dream_pending(e, cfg))
        .count()
}

/// The primary-only probe for the stall: only when its answer could close
/// it, with no lock held across `probe`, and only a healthy answer applied
/// (a failed one neither opens nor clears a stall), with `due` read after
/// the answer. Answers whether it closed the stall.
pub(super) async fn probe_for_stall<F: std::future::Future<Output = bool>>(
    stall: &Mutex<StallTracker>,
    url: &str,
    probe: impl FnOnce() -> F,
    due: impl FnOnce() -> bool,
) -> bool {
    if !stall
        .lock()
        .expect("stall tracker")
        .probe_could_close(false, url)
    {
        return false;
    }
    let started = crate::episodes::now();
    if !probe().await {
        return false;
    }
    let due = due();
    stall
        .lock()
        .expect("stall tracker")
        .primary_answers(started, due, url)
}

/// The primary-only probe's timeout: the auto-mode routing probe's 3 s.
const PRIMARY_ONLY_PROBE_SECONDS: f64 = 3.0;

/// `dream_stall_notify` (`service_dream.py:2973-3011`): post the board
/// notice a stall owes, one notifier at a time; a notice nobody received
/// stays owed. Never fails its caller.
pub async fn stall_notify(svc: &Service, cfg: &DreamConfig, ready: &Ready) -> Option<i64> {
    if !cfg.stall_notice {
        return None;
    }
    let _one = ready.dream_run.notify_lock.try_lock().ok()?;
    let repeat = cfg.stall_repeat_hours * 3600.0;
    let (kind, mut record) = ready
        .dream_run
        .stall
        .lock()
        .expect("stall tracker")
        .take_notice(repeat)?;
    if kind != "clear" {
        ready.dream_run.add_retry(cfg, &mut record);
    }
    let text = super::run::stall_notice_text(kind, &record);
    let sent = match svc.board() {
        Some(board) => board.daemon_notice(&text).await,
        None => None,
    };
    if sent.is_some_and(|n| n > 0) {
        ready
            .dream_run
            .stall
            .lock()
            .expect("stall tracker")
            .mark_noticed(kind, &record);
    }
    sent
}

/// `_fire_and_forget_dream`: one automatic dream in the background, so the
/// caller (the SessionEnd hook) never waits on the extractor; a failure is
/// logged, never returned.
pub fn fire_and_forget(svc: &Arc<Service>) {
    let svc = svc.clone();
    tokio::spawn(async move {
        let ready = match svc.ensure_init().await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("session-end dream failed: {e}");
                return;
            }
        };
        let r2 = ready.clone();
        let me = svc.clone();
        let done = ready
            .writes
            .spawn(async move {
                super::run::run_auto(
                    &me,
                    me.runtime_config(),
                    r2,
                    background_caller(),
                    background_writer(),
                    None,
                    super::flight::Trigger::SessionEnd,
                )
                .await
            })
            .await;
        match done {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => eprintln!("session-end dream failed: {}", error_text(&e)),
            Err(e) => eprintln!("session-end dream failed: {e}"),
        }
    });
}

#[cfg(test)]
mod tests {
    /// A run takes the running settings once, where it starts, and passes
    /// them on: a second look in the middle of a run could see a save. So
    /// every place under `dream/` that takes them is named here, with what
    /// starts there. (`BootConfig` keeps the live groups out of any other
    /// reader's reach; this is about looking twice.)
    #[test]
    fn a_run_takes_the_running_settings_once_where_it_starts() {
        const STARTS: [(&str, usize); 2] = [
            ("deep.rs", 1), // `memory_dream(action="deep")`
            // The MCP dream; status, pull and commit.
            ("service.rs", 2),
        ];
        // The tick: `next_step`, which every step of it starts with, and the
        // comparison after the wait for whether a dream is due; and the dream
        // a closed session starts. A step that asked the switch and its
        // settings apart would be one more.
        const TICKS: usize = 3;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/dream");
        let mut found: Vec<(String, usize)> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter_map(|path| {
                let name = path.file_name()?.to_str()?.to_string();
                // A Windows checkout ends its lines with CRLF.
                let source = std::fs::read_to_string(&path).ok()?.replace("\r\n", "\n");
                // The code, not its tests.
                let code = source.split("#[cfg(test)]\nmod ").next()?;
                let calls = code.matches(".runtime_config()").count();
                (calls > 0 && !name.ends_with("_tests.rs")).then_some((name, calls))
            })
            .collect();
        found.sort();
        let mut named: Vec<(String, usize)> = STARTS.map(|(n, c)| (n.to_string(), c)).into();
        named.push(("ticks.rs".into(), TICKS));
        assert_eq!(found, named);
    }
}
