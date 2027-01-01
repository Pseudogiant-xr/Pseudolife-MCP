//! `memory_dream(action="run")`: the consolidation pass (`mcp_server.py:2229`
//! -> `service_dream.py` `dream_run_auto` 2922-2951, `dream_run` 1491-1508,
//! `_dream_run_locked` 1510-2394, the constraint carrier 2396-2475 and the
//! quarantine route 2477-2568).
//!
//! One pass: pull the pending window, embed the batch text for the vocab
//! hint, make ONE batched `extract` call (unlocked), repair flattened slot
//! keys, attribute each claim to its cited note, then write claim by claim
//! through the cortex service functions (`fact_set::cortex_write`,
//! `set_members::set_add` / `set_remove`, `fact_resolve::cortex_resolve`),
//! each of which takes the writer lock itself, as Python's do. Journal,
//! trace and chronicle statements take the writer lock around their own
//! transaction. Then the separate events pass, the commit, the run stamp,
//! and the post-commit graph work (`relations.rs`).
//!
//! The post-consolidation stages run in Python's order: on an empty pull
//! outcome inference, session digests and lesson synthesis
//! (`stages.rs`, `lessons.rs`); after a commit outcome inference and lesson
//! synthesis (whose tallies join the run row). Both exits then refresh the
//! graph insight (`graph_insight.rs`) where Python does: before the
//! quarantine retype, and before the source backfill.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::extractor::{
    Built, Claim, Compat, Event, ExtractFailure, Extracted, Extractor, Fault, PrimaryProbe,
    StallSettings,
};
use super::flight::{Flight, Trigger};
use super::gates;
use super::members_hint::{HintSlot, holds_member, members_ranked};
use crate::config::{Config, DreamConfig};
use crate::episodes::Caller;
use crate::fact_set::{CortexWriteArgs, LabelArg};
use crate::mcp::dispatch::ToolError;
use crate::service::{Ready, Service};
use crate::storage::py_strip;
use crate::stores::cortex::{CortexRecord, CortexStore, dot_f32, norm_key, unit_f32};
use crate::stores::cortex_write::{direct_backed, is_compression_echo, norm_value};

/// `max_batch_failures` (`service_dream.py:1561`).
const MAX_BATCH_FAILURES: u32 = 3;
/// `_dream_hints`' `vocab_limit`.
const VOCAB_LIMIT: usize = 120;
/// Actions that stored nothing: no journal row, not a carrier.
/// `source_forgotten`: the claim's note left the bank while the pass ran
/// (a forget, or the capacity limit), so the writer wrote nothing (#2377).
const NOTHING_STORED: [&str; 5] = [
    "member_invalid",
    "member_capped",
    "member_not_found",
    "member_remove_refused",
    "source_forgotten",
];

pub(super) fn internal(e: impl std::fmt::Display) -> ToolError {
    ToolError::Internal(anyhow::anyhow!(e.to_string()))
}

/// Refuse a write whose parameters hold a reply's lone surrogate, as
/// psycopg (or the embedder, for the text it embeds) refuses it in Python:
/// the failure takes the write's own error path.
#[allow(clippy::result_large_err)]
pub(super) fn encodable(fields: &[&str]) -> Result<(), ToolError> {
    match super::extractor::unencodable(fields) {
        Some(_) if crate::mutants::active("mcp-dream-run-encode-unchecked") => Ok(()),
        Some(e) => Err(internal(e)),
        None => Ok(()),
    }
}

fn now() -> f64 {
    crate::episodes::now()
}

// ---------------------------------------------------------------------------
// Process-local state
// ---------------------------------------------------------------------------

/// What Python keeps on the service instance between passes.
#[derive(Default)]
pub struct RunState {
    /// `_dream_run_guard`: one pass at a time, non-blocking, with the
    /// running pass's progress and how the last one ended.
    pub flight: super::flight::Flights,
    /// `_dream_batch_failures`, keyed by the batch's entry ids.
    batch_failures: Mutex<HashMap<Vec<i64>, u32>>,
    /// Shared by all batches and both automatic triggers. Updated while
    /// the flight is held, before another pass can reach the provider.
    retry: Mutex<Option<Retry>>,
    /// Which services can read a memory, as far as this daemon has seen.
    readers: Mutex<Readers>,
    /// `_alias_name_memo`: entity display name -> normalized embedding.
    pub(super) alias_memo: Mutex<HashMap<String, Arc<[f32]>>>,
    /// `DreamStallTracker`.
    pub stall: Mutex<StallTracker>,
    /// `DreamStallTracker.notify_lock`: one notifier at a time (the sweep
    /// and a manual dream can both get there).
    pub notify_lock: tokio::sync::Mutex<()>,
    /// `_last_dream_extractor`: `{which, base_url, at}`.
    pub last_dream_extractor: Mutex<Option<Value>>,
    /// Which review judges failed their last sweeps (#1517).
    pub judge_failures: super::judge_health::JudgeFailures,
    /// `_lesson_signal_cursor`: where the next capped lesson batch starts.
    pub(super) lesson_cursor: Mutex<Option<(f64, i64)>>,
    /// `_lesson_selected_cursor`: the last signal the latest selection took.
    pub(super) lesson_selected: Mutex<Option<(f64, i64)>>,
}

/// One hour bounds the wait after a provider recovers over a long
/// outage. A longer cap would save calls but delay catching up (#2698).
const MAX_RETRY_SECONDS: f64 = 3600.0;

struct Retry {
    revision: Arc<()>,
    delay: f64,
    until: Instant,
}

impl Retry {
    fn remaining(&self, at: Instant) -> Option<f64> {
        (at < self.until).then(|| (self.until - at).as_secs_f64())
    }
}

/// What each service (address and model) did with single memories since the
/// daemon started or the dream settings last changed.
#[derive(Default)]
struct Readers {
    revision: Arc<()>,
    seen: HashMap<(String, String), Seen>,
}

#[derive(Default)]
struct Seen {
    /// Memories it read. Two are enough: one of them is always another
    /// memory than the one asked about.
    read: BTreeSet<i64>,
    /// Set once an answer could not be read and nothing was read before: the
    /// memories it failed on alone since then. One reading ends it.
    failed: Option<BTreeSet<i64>>,
}

impl RunState {
    fn seen<T>(&self, cfg: &DreamConfig, service: &Compat, with: impl FnOnce(&mut Seen) -> T) -> T {
        let mut readers = self.readers.lock().expect("extractor readers");
        if !Arc::ptr_eq(&readers.revision, &cfg.revision) {
            *readers = Readers {
                revision: cfg.revision.clone(),
                seen: HashMap::new(),
            };
        }
        let service = (service.base_url.clone(), service.model.clone());
        with(readers.seen.entry(service).or_default())
    }

    /// The service read these memories, an honest "no facts" included.
    fn read(&self, cfg: &DreamConfig, extractor: &Extractor, ids: &[i64]) {
        if let Some(service) = extractor.as_compat() {
            self.seen(cfg, service, |seen| {
                for id in ids {
                    if seen.read.len() < 2 {
                        seen.read.insert(*id);
                    }
                }
                seen.failed = None;
            });
        }
    }

    /// Whom a failure on these memories counts against. An unreadable answer
    /// is the memories' fault only when the same service read another one, or
    /// one of several. Before that it may be a model that never answers in
    /// the asked form.
    fn blame(
        &self,
        cfg: &DreamConfig,
        extractor: &Extractor,
        failure: &ExtractFailure,
        ids: &[i64],
    ) -> Fault {
        let fault = failure.fault();
        let Some(service) = extractor.as_compat() else {
            return fault;
        };
        self.seen(cfg, service, |seen| {
            let works = |id: &i64| ids.len() > 1 || !ids.contains(id);
            let fault = match fault {
                Fault::Unreadable if seen.read.iter().any(works) => Fault::Input,
                Fault::Unreadable => {
                    seen.failed.get_or_insert_default();
                    Fault::Ambiguous
                }
                fault => fault,
            };
            if let ([id], Some(failed)) = (ids, &mut seen.failed)
                && fault != Fault::Service
            {
                failed.insert(*id);
            }
            fault
        })
    }

    /// The memory to ask about alone before the whole batch goes out again,
    /// as an index into `ids`: the newest that did not fail alone yet. Only
    /// for a service that gave an unreadable answer and read nothing, so that
    /// a model that never answers in the asked form costs one call an
    /// attempt, however many memories wait.
    fn ask_alone(&self, cfg: &DreamConfig, extractor: &Extractor, ids: &[i64]) -> Option<usize> {
        let service = extractor.as_compat()?;
        self.seen(cfg, service, |seen| {
            let failed = seen.failed.as_mut().filter(|_| ids.len() > 1)?;
            failed.retain(|id| ids.contains(id));
            if failed.len() == ids.len() {
                failed.clear();
            }
            ids.iter().rposition(|id| !failed.contains(id))
        })
    }

    fn paused_for(&self, cfg: &DreamConfig, trigger: Trigger, at: Instant) -> Option<f64> {
        let mut retry = self.retry.lock().expect("extractor retry");
        let last = retry.as_ref()?;
        if matches!(trigger, Trigger::Rest | Trigger::Mcp)
            || !Arc::ptr_eq(&last.revision, &cfg.revision)
        {
            *retry = None;
            return None;
        }
        last.remaining(at)
    }

    // The incident survives a settings change, but its old retry time
    // does not. Translate the active monotonic pause only for display.
    pub(crate) fn add_retry(&self, cfg: &DreamConfig, stall: &mut Map<String, Value>) {
        let retry = self.retry.lock().expect("extractor retry");
        if let Some(last) = retry.as_ref()
            && Arc::ptr_eq(&last.revision, &cfg.revision)
            && let Some(left) = last.remaining(Instant::now())
        {
            stall.insert("retry_at".into(), json!(now() + left));
        }
    }

    fn pause(&self, cfg: &DreamConfig, at: Instant) -> f64 {
        let mut retry = self.retry.lock().expect("extractor retry");
        // SessionEnd can still run with a malformed sweep interval.
        let interval = if cfg.sweep_interval_seconds.is_nan() {
            DreamConfig::default().sweep_interval_seconds
        } else {
            cfg.sweep_interval_seconds
        };
        let delay = retry
            .as_ref()
            .filter(|r| Arc::ptr_eq(&r.revision, &cfg.revision))
            .map_or(interval, |r| r.delay * 2.0)
            .clamp(1.0, MAX_RETRY_SECONDS);
        let until = at + Duration::from_secs_f64(delay);
        *retry = Some(Retry {
            revision: cfg.revision.clone(),
            delay,
            until,
        });
        delay
    }

    fn clear_pause(&self) {
        *self.retry.lock().expect("extractor retry") = None;
    }

    /// As if `seconds` had gone by.
    #[cfg(test)]
    fn wait(&self, seconds: u64) {
        if let Some(retry) = self.retry.lock().unwrap().as_mut() {
            retry.until -= Duration::from_secs(seconds);
        }
    }

    /// `_rehydrate_if_bank_changed_hands` resets `_dream_batch_failures`
    /// (service.py:1435) and keeps the rest of the dream's process state.
    pub fn forget_batch_failures(&self) {
        self.batch_failures
            .lock()
            .expect("batch failures lock")
            .clear();
    }
}

/// A dream pass counted in the stall tracker from `begin` until it is
/// dropped, however `run_auto` returns or is dropped mid-flight (the sweep
/// drops its pass at shutdown).
struct InFlight<'a>(&'a Mutex<StallTracker>);

impl<'a> InFlight<'a> {
    fn begin(stall: &'a Mutex<StallTracker>) -> Self {
        stall.lock().expect("stall tracker").pass_started();
        InFlight(stall)
    }

    /// Records the pass and ends its count under one tracker lock. The
    /// record goes through the guard, so a pass cannot be recorded after
    /// its guard was dropped or never taken.
    fn record(self, record: impl FnOnce(&mut StallTracker)) {
        let stall = self.0;
        // The count ends below, under the same lock as the record.
        std::mem::forget(self);
        let mut tracker = stall.lock().expect("stall tracker");
        record(&mut tracker);
        tracker.pass_ended();
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Ok(mut tracker) = self.0.lock() {
            tracker.pass_ended();
        }
    }
}

/// `DreamStallTracker` (`service_dream.py:47-220`): `record`, `snapshot`,
/// the overdue rule the sweep arms (`check_overdue`) and the board notices
/// it owes (`take_notice`, `mark_noticed`).
#[derive(Debug, Default)]
pub struct StallTracker {
    failures: u32,
    first_failure_at: Option<f64>,
    reason: Option<String>,
    last_error: Option<String>,
    last_success_at: Option<f64>,
    due_since: Option<f64>,
    /// The interval `due_since` is counted under, once a save changed the
    /// schedule; `None` before the first one.
    due_interval: Option<f64>,
    /// Set by the sweep's tick; `dream_status` applies the overdue rule
    /// only once a sweep is running.
    sweep_interval: Option<f64>,
    stall: Option<Map<String, Value>>,
    last_stall: Option<Map<String, Value>>,
    /// When the open incident's last notice was delivered.
    notice_at: Option<f64>,
    /// A closed, announced incident whose recovery notice is still owed.
    clear_owed: Option<Map<String, Value>>,
    /// Across incidents: the last begin/repeat/escalate, and whether it
    /// named a hard stall.
    last_notice_at: Option<f64>,
    announced_hard: Option<bool>,
    /// Which CLI is signed out and as which OS user (a shim's
    /// `login_required` answer, via the primary probe).
    provider: Option<String>,
    shim_user: Option<String>,
    /// The shim's host when it runs on another machine than the daemon.
    shim_host: Option<String>,
    /// What the failure was (`stall_text::cause`), the endpoint it
    /// concerns as the daemon dialled it, the upstream error's scrubbed
    /// first line and the model an endpoint said it does not serve: set by
    /// each failure, so an old cause never outlives the failure it named.
    cause: Option<String>,
    endpoint: Option<String>,
    detail: Option<String>,
    model: Option<String>,
    /// The settings behind this failure, for advice on how to fix it.
    settings: StallSettings,
    /// Whether `cause` came from a probe of the primary's `/health` (or
    /// `/models`) rather than from the extract call, so a later healthy
    /// probe of the same endpoint disproves it.
    cause_from_probe: bool,
    /// When the latest counted failure was recorded: a healthy probe that
    /// began before it says nothing about that failure.
    last_failure_at: Option<f64>,
    /// The extract call's transport failure struck after it connected
    /// (`extractor_error.connected`): the endpoint was there, so a healthy
    /// probe does not disprove it.
    connected: bool,
    /// Dream passes begun and not yet recorded: a probe never closes a
    /// stall while one runs, since its record is the better witness and
    /// may be a failure the probe could not see.
    in_flight: u32,
    /// The overdue rule opened the stall: no pass recorded why dreams
    /// stopped, and any cause it carries is an earlier failure's, so only
    /// a dream closes it.
    overdue_opened: bool,
}

/// `DreamStallTracker.OVERDUE_SWEEPS`.
const OVERDUE_SWEEPS: f64 = 3.0;

/// The extract call's causes a healthy probe of the same endpoint
/// disproves: the endpoint was not there to answer, so only when the
/// failure struck before a connection (`connected` false; a refused
/// connection and an unresolved host always do). An answer the endpoint
/// gave (a model it does not serve, an error, a reply that is not one, a
/// refused key), or a timeout or reset after connecting, says nothing a
/// healthy `/health` read can contradict.
const TRANSPORT_CAUSES: [&str; 4] = [
    super::stall_text::cause::CONNECTION_REFUSED,
    super::stall_text::cause::TIMEOUT,
    super::stall_text::cause::UNRESOLVED,
    super::stall_text::cause::UNREACHABLE,
];

/// Who closed a stall: a dream that extracted, or a healthy probe.
pub(crate) const RECOVERED_BY_DREAM: &str = "dream";
pub(crate) const RECOVERED_BY_PROBE: &str = "probe";
/// Changed settings ended the stall.
pub(crate) const RECOVERED_BY_SETTINGS: &str = "settings";

pub(crate) use super::stall_text::{stall_line, stall_notice_text};
#[cfg(test)]
pub(crate) use super::stall_text::{stall_line_with, stall_notice_text_with};

/// `_local_minute(ts)`: `datetime.fromtimestamp(ts).astimezone().isoformat(
/// sep=" ", timespec="minutes")` (microseconds rounded half to even, then
/// truncated to the minute, with the local offset).
pub(crate) fn local_minute(ts: f64) -> String {
    use chrono::{Offset, TimeZone};
    let (secs, micros) = py_timestamp_parts(ts);
    match chrono::Local.timestamp_opt(secs, micros * 1000) {
        chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) => {
            minute_at_offset(ts, t.offset().fix().local_minus_utc())
        }
        chrono::LocalResult::None => String::new(),
    }
}

/// `datetime.fromtimestamp`'s split: whole seconds and microseconds rounded
/// half to even, carrying into the seconds.
fn py_timestamp_parts(ts: f64) -> (i64, u32) {
    let mut secs = ts.floor();
    let mut micros = ((ts - secs) * 1e6).round_ties_even();
    if micros >= 1e6 {
        secs += 1.0;
        micros -= 1e6;
    }
    (secs as i64, micros as u32)
}

/// `isoformat(sep=" ", timespec="minutes")` of `ts` at a fixed UTC offset.
pub(crate) fn minute_at_offset(ts: f64, offset_seconds: i32) -> String {
    use chrono::TimeZone;
    let (secs, micros) = py_timestamp_parts(ts);
    let Some(zone) = chrono::FixedOffset::east_opt(offset_seconds) else {
        return String::new();
    };
    match zone.timestamp_opt(secs, micros * 1000) {
        chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) => {
            t.format("%Y-%m-%d %H:%M%:z").to_string()
        }
        chrono::LocalResult::None => String::new(),
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

fn text_or(v: Option<&Value>, default: &str) -> String {
    match v {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => default.to_string(),
    }
}

impl StallTracker {
    fn open(&mut self, since: f64) {
        if self.stall.is_none() {
            // A new incident: a recovery nobody received is stale now.
            self.clear_owed = None;
        }
        let mut m = Map::new();
        m.insert("since".into(), json!(since));
        m.insert("reason".into(), json!(self.reason));
        m.insert("consecutive_failures".into(), json!(self.failures));
        m.insert("last_error".into(), json!(self.last_error));
        m.insert("last_success_at".into(), json!(self.last_success_at));
        // Only when known, so a record without them keeps its five keys.
        if let Some(provider) = self.provider.as_deref().filter(|p| !p.is_empty()) {
            m.insert("provider".into(), json!(provider));
            m.insert("shim_user".into(), json!(self.shim_user));
            m.insert("shim_host".into(), json!(self.shim_host));
        }
        if self.settings.keyed_model {
            m.insert("keyed_model".into(), json!(true));
        }
        if self.settings.fallback_only {
            m.insert(super::stall_text::ENDPOINT_ROLE.into(), json!("fallback"));
        }
        for (key, value) in [
            ("cause", &self.cause),
            ("endpoint", &self.endpoint),
            (super::stall_text::UPSTREAM_SAID, &self.detail),
            ("model", &self.model),
        ] {
            if let Some(v) = value.as_deref().filter(|v| !v.is_empty()) {
                m.insert(key.into(), json!(v));
            }
        }
        self.stall = Some(m);
    }

    /// `record(result, served_by_fallback=..., primary_probe=...)`.
    /// `endpoint` is the URL the pass's extractor dialled, which a failure
    /// of the extract call names.
    #[cfg(test)]
    pub fn record(
        &mut self,
        result: &Map<String, Value>,
        served_by_fallback: bool,
        primary_probe: Option<&PrimaryProbe>,
        endpoint: Option<&str>,
    ) {
        self.record_at(result, served_by_fallback, primary_probe, endpoint, now());
    }

    #[cfg(test)]
    fn record_at(
        &mut self,
        result: &Map<String, Value>,
        served_by_fallback: bool,
        primary_probe: Option<&PrimaryProbe>,
        endpoint: Option<&str>,
        now: f64,
    ) {
        self.record_role_at(
            result,
            served_by_fallback,
            primary_probe,
            endpoint,
            StallSettings::default(),
            now,
        );
    }

    fn record_role_at(
        &mut self,
        result: &Map<String, Value>,
        served_by_fallback: bool,
        primary_probe: Option<&PrimaryProbe>,
        endpoint: Option<&str>,
        settings: StallSettings,
        now: f64,
    ) {
        if truthy(result.get("skipped")) || truthy(result.get("error")) {
            return;
        }
        let pulled = result.get("pulled").and_then(Value::as_i64).unwrap_or(0);
        let err = result.get("extractor_error").and_then(Value::as_object);
        let field = |k: &str| err.and_then(|e| e.get(k));
        let mut failed = true;
        let (mut reason, mut error) = if truthy(result.get("extractor_failed")) {
            if result.get("hold_phase").and_then(Value::as_str) == Some("write") {
                return;
            }
            (
                text_or(field("reason"), "extractor_error"),
                text_or(field("error"), "extraction failed"),
            )
        } else if pulled > 0
            && result
                .get("quarantined")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                >= pulled
        {
            (
                text_or(field("reason"), "extractor_error"),
                text_or(field("error"), "every pulled memory failed extraction"),
            )
        } else if served_by_fallback {
            failed = false;
            (
                "served_by_fallback".to_string(),
                match primary_probe {
                    Some(p) => format!("primary {}", p.error),
                    None => "primary health probe failed".to_string(),
                },
            )
        } else if pulled > 0 {
            self.succeed(now);
            return;
        } else {
            return;
        };
        if let (true, Some(p)) = (failed, primary_probe) {
            if served_by_fallback {
                // The fallback failed too: the primary's cause stays named.
                reason = p.reason.clone();
                error = format!("primary {}; fallback {error}", p.error);
            } else if !p.fallback_resolves {
                error = format!("primary {error}; fallback does not resolve");
            }
        }
        self.settings = settings;
        self.failures += 1;
        self.last_failure_at = Some(now);
        if self.first_failure_at.is_none() {
            self.first_failure_at = Some(now);
        }
        self.reason = Some(reason);
        self.last_error = Some(error);
        // A pass recorded this stall's cause, so the overdue rule no longer
        // owns it.
        self.overdue_opened = false;
        // The cause comes from where the failure was classified: the
        // primary's probe whenever the fallback served (its own failure
        // included), else the extract call's error.
        let owned = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
        match primary_probe.filter(|_| served_by_fallback) {
            Some(p) => {
                self.cause = Some(p.cause.to_string()).filter(|c| !c.is_empty());
                self.endpoint = p.url.clone();
                self.detail = p.detail.clone();
                self.model = None;
                self.cause_from_probe = true;
                self.connected = false;
            }
            None if served_by_fallback => {
                // No probe named the primary's cause.
                self.cause = Some(super::stall_text::cause::UNKNOWN.into());
                self.endpoint = None;
                self.detail = None;
                self.model = None;
                self.cause_from_probe = false;
                self.connected = false;
            }
            None => {
                self.cause = owned(field("cause"));
                self.endpoint = endpoint.and_then(super::stall_text::safe_url);
                self.detail = owned(field("detail"));
                self.model = owned(field("model"));
                self.cause_from_probe = false;
                self.connected = truthy(field("connected"));
            }
        }
        let signed_out = primary_probe.filter(|p| {
            p.provider.as_deref().is_some_and(|s| !s.is_empty()) && p.reason == "login_expired"
        });
        self.provider = signed_out.and_then(|p| p.provider.clone());
        self.shim_user = signed_out.and_then(|p| p.shim_user.clone());
        self.shim_host = signed_out.and_then(|p| p.shim_host.clone());
        if let Some(p) = signed_out {
            // A shim named the signed-out CLI: that is the cause, whichever
            // call first met the refusal.
            self.cause = Some(super::stall_text::cause::SIGNED_OUT.into());
            self.endpoint = p.url.clone().or(self.endpoint.take());
            self.cause_from_probe = true;
            self.connected = false;
        }
        // One failed call may be noise. A missing setting is not.
        if self.stall.is_some() || self.failures >= 2 || self.lacks_a_setting() {
            let since = self
                .stall
                .as_ref()
                .and_then(|s| s.get("since"))
                .and_then(Value::as_f64)
                .or(self.first_failure_at)
                .unwrap_or(now);
            self.open(since);
        }
    }

    fn lacks_a_setting(&self) -> bool {
        use super::stall_text::cause::{MISSING_MODEL, MISSING_URL};
        matches!(self.cause.as_deref(), Some(MISSING_URL | MISSING_MODEL))
    }

    /// Settings without any extractor end every stall, because no dream will
    /// (#2503). Complete ones end a stall over a missing setting, and others
    /// name what they lack.
    pub(crate) fn settings_changed(&mut self, cfg: &DreamConfig) {
        if self.stall.is_none() {
            return;
        }
        let endpoints = super::extractor::resolve_endpoints(cfg);
        let missing = endpoints.missing();
        if endpoints.unset() || (missing.is_none() && self.lacks_a_setting()) {
            self.close(now(), RECOVERED_BY_SETTINGS);
        } else if self.lacks_a_setting()
            && (missing != self.cause.as_deref()
                || self.settings.fallback_only != (endpoints.mode == "fallback"))
        {
            record_missing(self, cfg);
        }
    }

    fn succeed(&mut self, now: f64) {
        self.last_success_at = Some(now);
        self.close(now, RECOVERED_BY_DREAM);
    }

    /// Ends the incident (if any) and forgets the failure that opened it:
    /// a dream that extracted, or a healthy probe that disproved the cause.
    /// A recovery notice is owed only for an incident that was announced.
    fn close(&mut self, now: f64, by: &str) {
        self.failures = 0;
        self.first_failure_at = None;
        self.reason = None;
        self.last_error = None;
        self.provider = None;
        self.shim_user = None;
        self.shim_host = None;
        self.settings = StallSettings::default();
        self.cause = None;
        self.endpoint = None;
        self.detail = None;
        self.model = None;
        self.cause_from_probe = false;
        self.last_failure_at = None;
        self.connected = false;
        self.overdue_opened = false;
        self.due_since = None;
        if let Some(mut stall) = self.stall.take() {
            stall.insert("recovered_at".into(), json!(now));
            stall.insert("recovered_by".into(), json!(by));
            if self.notice_at.is_some() {
                self.clear_owed = Some(stall.clone());
            }
            self.last_stall = Some(stall);
            self.notice_at = None;
        }
    }

    /// Whether a healthy probe of `probed` (the primary's URL) could close
    /// the open stall: always one where the fallback serves; a hard one only
    /// when nothing is due (a due pass is the better witness, and it runs
    /// next), the stall names that endpoint, and its cause is one a healthy
    /// `/health` answer disproves (anything a probe classified, or the
    /// extract call not reaching the endpoint).
    pub fn probe_could_close(&self, pass_due: bool, probed: &str) -> bool {
        let Some(stall) = &self.stall else {
            return false;
        };
        if self.in_flight > 0 || self.overdue_opened {
            return false;
        }
        if !Self::hard(stall) {
            return true;
        }
        // A record about the fallback alone (`extractor_mode` `fallback`)
        // says nothing the primary's answer could disprove.
        if pass_due || self.settings.fallback_only {
            return false;
        }
        let same_endpoint =
            self.endpoint.is_some() && self.endpoint == super::stall_text::safe_url(probed);
        let disproved = self.cause_from_probe
            || (!self.connected
                && self
                    .cause
                    .as_deref()
                    .is_some_and(|c| TRANSPORT_CAUSES.contains(&c)));
        same_endpoint && disproved
    }

    /// The primary at `probed` answered its health check (HTTP 200) on a
    /// probe that began at `probe_started`. Closes the stall when
    /// [`Self::probe_could_close`] allows it and no failure was recorded
    /// after the probe began; answers whether it closed. A failed probe is
    /// never passed here: it neither opens nor clears anything.
    pub fn primary_answers(&mut self, probe_started: f64, pass_due: bool, probed: &str) -> bool {
        self.primary_answers_at(probe_started, pass_due, probed, now())
    }

    fn primary_answers_at(
        &mut self,
        probe_started: f64,
        pass_due: bool,
        probed: &str,
        now: f64,
    ) -> bool {
        if self
            .last_failure_at
            .is_some_and(|failed| failed >= probe_started)
        {
            return false;
        }
        if !self.probe_could_close(pass_due, probed) {
            return false;
        }
        self.close(now, RECOVERED_BY_PROBE);
        true
    }

    /// A dream pass began; [`Self::pass_ended`] follows its record.
    pub fn pass_started(&mut self) {
        self.in_flight += 1;
    }

    pub fn pass_ended(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }

    /// Dreaming was switched on or off, or its interval changed: the
    /// overdue rule counts the wait from here, for readers of `interval`
    /// only. A status or a tick that began before the save still has the old
    /// one and must not hold it against the new wait. An open stall stays,
    /// since a failure recorded it, or a wait under the old schedule.
    pub fn wait_anew(&mut self, interval: f64) {
        self.due_since = None;
        self.due_interval = Some(interval);
    }

    /// The sweep's interval, which arms the overdue rule in `dream_status`.
    pub fn set_sweep_interval(&mut self, seconds: f64) {
        self.sweep_interval = Some(seconds);
    }

    /// `tracker.sweep_interval` when truthy.
    pub fn sweep_interval(&self) -> Option<f64> {
        self.sweep_interval.filter(|s| *s != 0.0)
    }

    /// `check_overdue`: a due backlog no dream has served for
    /// `OVERDUE_SWEEPS` sweep intervals opens a stall.
    pub fn check_overdue(&mut self, backlog: i64, min_batch: i64, would_fire: bool, interval: f64) {
        self.check_overdue_at(backlog, min_batch, would_fire, interval, now());
    }

    /// [`Self::check_overdue`] as if it were `ago` seconds earlier.
    #[cfg(test)]
    pub(crate) fn check_overdue_since(
        &mut self,
        backlog: i64,
        min_batch: i64,
        would_fire: bool,
        interval: f64,
        ago: f64,
    ) {
        self.check_overdue_at(backlog, min_batch, would_fire, interval, now() - ago);
    }

    fn check_overdue_at(
        &mut self,
        backlog: i64,
        min_batch: i64,
        would_fire: bool,
        interval: f64,
        now: f64,
    ) {
        if self.due_interval.is_some_and(|counted| counted != interval) {
            return;
        }
        if !(would_fire && backlog >= min_batch) {
            self.due_since = None;
            return;
        }
        let due = *self.due_since.get_or_insert(now);
        if self.stall.is_none() && now - due > OVERDUE_SWEEPS * interval {
            if self.reason.is_none() {
                self.reason = Some("extractor_unreachable".into());
                // No pass recorded a failure: the cause is not known.
                self.cause = Some(super::stall_text::cause::OVERDUE.into());
            }
            if self.last_error.is_none() {
                self.last_error = Some("no dream succeeded while the backlog was due".into());
            }
            self.overdue_opened = true;
            self.open(due);
        }
    }

    fn hard(record: &Map<String, Value>) -> bool {
        record.get("reason").and_then(Value::as_str) != Some("served_by_fallback")
    }

    /// `take_notice(repeat_seconds)`: the notice due now, if any. Nothing
    /// is marked until `mark_noticed`, so an undelivered one stays owed.
    pub fn take_notice(
        &mut self,
        repeat_seconds: f64,
    ) -> Option<(&'static str, Map<String, Value>)> {
        self.take_notice_at(repeat_seconds, now())
    }

    fn take_notice_at(
        &mut self,
        repeat_seconds: f64,
        now: f64,
    ) -> Option<(&'static str, Map<String, Value>)> {
        if let Some(stall) = &self.stall {
            let hard = Self::hard(stall);
            let window_open = self
                .last_notice_at
                .is_none_or(|t| now - t >= repeat_seconds);
            let escalating = hard && self.announced_hard == Some(false);
            if self.notice_at.is_some() {
                if escalating {
                    return Some(("escalate", stall.clone()));
                }
                return window_open.then(|| ("repeat", stall.clone()));
            }
            if window_open || escalating {
                return Some(("begin", stall.clone()));
            }
            return None;
        }
        self.clear_owed.clone().map(|c| ("clear", c))
    }

    /// `mark_noticed(kind)` for the notice `sent`, delivered just now. An
    /// incident a probe or a dream closed while its first notice was on
    /// the way was announced after all, so its recovery notice is owed.
    pub fn mark_noticed(&mut self, kind: &str, sent: &Map<String, Value>) {
        self.mark_noticed_sent_at(kind, sent, now());
    }

    fn mark_noticed_sent_at(&mut self, kind: &str, sent: &Map<String, Value>, now: f64) {
        let since = |m: &Map<String, Value>| m.get("since").and_then(Value::as_f64);
        let closed_meanwhile = kind != "clear"
            && self.stall.is_none()
            && self.clear_owed.is_none()
            && self
                .last_stall
                .as_ref()
                .is_some_and(|last| since(last).is_some() && since(last) == since(sent));
        if closed_meanwhile {
            self.announced_hard = Some(Self::hard(sent));
            self.last_notice_at = Some(now);
            self.clear_owed = self.last_stall.clone();
            return;
        }
        self.mark_noticed_at(kind, now);
    }

    fn mark_noticed_at(&mut self, kind: &str, now: f64) {
        if kind == "clear" {
            self.clear_owed = None;
        } else if let Some(stall) = &self.stall {
            self.announced_hard = Some(Self::hard(stall));
            self.notice_at = Some(now);
            self.last_notice_at = Some(now);
        }
    }

    /// `snapshot()`: `(stall, last_stall)`.
    pub fn snapshot(&self) -> (Value, Value) {
        let v = |m: &Option<Map<String, Value>>| m.clone().map_or(Value::Null, Value::Object);
        (v(&self.stall), v(&self.last_stall))
    }

    /// `dream_status`' `(stall, last_stall)`: the answer of the probe its
    /// extractor fields made (`primary_healthy`, begun at `probe_started`)
    /// is applied first, and only when healthy (`true`; a failed or absent
    /// probe changes nothing), so `primary_healthy` and the stall are one
    /// view; then the overdue rule once a sweep set its interval; then the
    /// snapshot. A pass is due for the answer when `would_fire` says so or
    /// `newly_due` says one may have become due since the status read it;
    /// `newly_due` reads the bank, so it runs only for a healthy answer and
    /// before the tracker is locked.
    pub fn status_view(
        stall: &Mutex<Self>,
        primary_healthy: Option<&Value>,
        primary_url: Option<&str>,
        probe_started: f64,
        newly_due: impl FnOnce() -> bool,
        overdue: (i64, i64, bool, f64),
    ) -> (Value, Value) {
        Self::status_view_at(
            stall,
            primary_healthy,
            primary_url,
            probe_started,
            newly_due,
            overdue,
            now(),
        )
    }

    fn status_view_at(
        stall: &Mutex<Self>,
        primary_healthy: Option<&Value>,
        primary_url: Option<&str>,
        probe_started: f64,
        newly_due: impl FnOnce() -> bool,
        (backlog, min_batch, would_fire, interval): (i64, i64, bool, f64),
        now: f64,
    ) -> (Value, Value) {
        let healthy = match (primary_healthy, primary_url) {
            (Some(Value::Bool(true)), Some(url)) => Some((url, would_fire || newly_due())),
            _ => None,
        };
        let mut tracker = stall.lock().expect("stall tracker");
        if let Some((url, pass_due)) = healthy {
            tracker.primary_answers_at(probe_started, pass_due, url, now);
        }
        // Armed by the sweep's first tick; the interval is this status's own,
        // since a save may have changed it after that tick.
        if tracker.sweep_interval().is_some() && interval != 0.0 {
            tracker.check_overdue_at(backlog, min_batch, would_fire, interval, now);
        }
        tracker.snapshot()
    }
}

// ---------------------------------------------------------------------------
// Stages
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Hints
// ---------------------------------------------------------------------------

fn key_text(r: &CortexRecord) -> String {
    format!("{}.{}", r.key().0, r.key().1)
}

/// `CortexStore.vocab(limit)`: current slot keys, sorted.
pub(super) fn vocab_alpha(s: &CortexStore, limit: usize) -> Vec<String> {
    let keys: BTreeSet<String> = s.retrievable_records().map(key_text).collect();
    keys.into_iter().take(limit).collect()
}

/// Indices of `with` ordered by descending cosine of their slot embedding
/// against `q` (a stable sort, as Python's `sorted(..., key=-sim)`).
fn ranked(with: &[&CortexRecord], q: &[f32]) -> Vec<usize> {
    let qn = unit_f32(q);
    let sims: Vec<f32> = with
        .iter()
        .map(|r| dot_f32(&unit_f32(r.slot_embedding.as_deref().unwrap_or(&[])), &qn))
        .collect();
    let mut order: Vec<usize> = (0..with.len()).collect();
    order.sort_by(|&a, &b| {
        sims[b]
            .partial_cmp(&sims[a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    order
}

/// `CortexStore.vocab_ranked` (`cortex.py:1544-1573`).
pub(super) fn vocab_ranked(s: &CortexStore, q: &[f32], limit: usize) -> Vec<String> {
    let cur: Vec<&CortexRecord> = s.retrievable_records().collect();
    let with: Vec<&CortexRecord> = cur
        .iter()
        .copied()
        .filter(|r| r.slot_embedding.is_some())
        .collect();
    if with.is_empty() {
        return vocab_alpha(s, limit);
    }
    let mut keys = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for i in ranked(&with, q) {
        let k = key_text(with[i]);
        if seen.insert(k.clone()) {
            keys.push(k);
        }
    }
    let tail: BTreeSet<String> = cur
        .iter()
        .filter(|r| r.slot_embedding.is_none())
        .map(|r| key_text(r))
        .collect();
    keys.extend(tail.into_iter().filter(|k| !seen.contains(k)));
    keys.truncate(limit);
    keys
}

type Fact = (String, String, String);

/// `CortexStore.facts_ranked` (`cortex.py:1575-1608`).
pub(super) fn facts_ranked(s: &CortexStore, q: &[f32], limit: usize) -> Vec<Fact> {
    if limit == 0 {
        return Vec::new();
    }
    let triple = |r: &CortexRecord| -> Fact {
        let v = if r.value.chars().count() <= 120 {
            r.value.clone()
        } else {
            format!("{}\u{2026}", r.value.chars().take(119).collect::<String>())
        };
        (r.entity.clone(), r.attribute.clone(), v)
    };
    let cur: Vec<&CortexRecord> = s.retrievable_records().collect();
    let with: Vec<&CortexRecord> = cur
        .iter()
        .copied()
        .filter(|r| r.slot_embedding.is_some())
        .collect();
    let by_key = |v: &mut Vec<&CortexRecord>| v.sort_by_key(|r| key_text(r));
    if with.is_empty() {
        let mut all = cur.clone();
        by_key(&mut all);
        return all.into_iter().take(limit).map(triple).collect();
    }
    let mut out: Vec<Fact> = ranked(&with, q)
        .into_iter()
        .map(|i| triple(with[i]))
        .collect();
    let mut tail: Vec<&CortexRecord> = cur
        .iter()
        .copied()
        .filter(|r| r.slot_embedding.is_none())
        .collect();
    by_key(&mut tail);
    out.extend(tail.into_iter().map(triple));
    out.truncate(limit);
    out
}

/// `_dream_hints` (`service_dream.py:1328-1347`): the relevance-ranked
/// vocab, the known-facts window and the members hint (#2352 step 3) from
/// one document-side embedding of the batch text; the alphabetical vocab
/// and neither window if the embedding fails. The members hint is rebuilt
/// here for every batch from the snapshot and never kept.
async fn hints(
    ready: &Arc<Ready>,
    texts: &[String],
    facts_limit: usize,
    members_limit: usize,
) -> (Vec<String>, Vec<Fact>, Vec<HintSlot>) {
    let joined: String = texts.join(" ").chars().take(4000).collect();
    // The batch text's embedding needs no lock; the rankings read the
    // cortex under it.
    let embedded = crate::fact_set::embed(ready, joined).await;
    let _ws = ready.write.lock().await;
    match embedded {
        Ok(emb) => {
            let snap = ready.cortex.snapshot();
            let vocab = vocab_ranked(&snap, &emb, VOCAB_LIMIT);
            let facts = if facts_limit > 0 {
                facts_ranked(&snap, &emb, facts_limit)
            } else {
                Vec::new()
            };
            let members = if members_limit > 0 {
                members_ranked(&snap, &emb, members_limit)
            } else {
                Vec::new()
            };
            (vocab, facts, members)
        }
        Err(e) => {
            eprintln!(
                "dream hint build failed ({e:?}); using alphabetical vocab, no facts or members window"
            );
            (
                vocab_alpha(&ready.cortex.snapshot(), VOCAB_LIMIT),
                Vec::new(),
                Vec::new(),
            )
        }
    }
}

/// `CortexStore.resolve_slot` (`cortex.py:1739-1762`).
fn resolve_slot(s: &CortexStore, q: &[f32], threshold: f64) -> Option<(String, String)> {
    if threshold <= 0.0 {
        return None;
    }
    let cands: Vec<&CortexRecord> = s
        .retrievable_records()
        .filter(|r| r.slot_embedding.is_some())
        .collect();
    if cands.is_empty() {
        return None;
    }
    let qn = unit_f32(q);
    let mut best = 0;
    let mut best_sim = f32::NEG_INFINITY;
    for (i, r) in cands.iter().enumerate() {
        let sim = dot_f32(&unit_f32(r.slot_embedding.as_deref().unwrap_or(&[])), &qn);
        if sim > best_sim {
            best = i;
            best_sim = sim;
        }
    }
    (f64::from(best_sim) >= threshold)
        .then(|| (cands[best].entity.clone(), cands[best].attribute.clone()))
}

/// `_resolve_dream_slot` (`service_dream.py:1304-1326`): a no-op at the
/// default threshold (0.0).
async fn resolve_dream_slot(
    ready: &Arc<Ready>,
    threshold: f64,
    entity: &str,
    attribute: &str,
) -> (String, String) {
    let original = (entity.to_string(), attribute.to_string());
    if threshold <= 0.0 {
        return original;
    }
    let text = py_strip(&format!("{entity} {attribute}")).to_string();
    // The slot text's embedding needs no lock, so it is computed first when
    // the slot looks unknown; the lookup is repeated under the lock, which
    // is what decides.
    let early = if ready.cortex.snapshot().lookup(entity, attribute).is_none() {
        Some(embed_slot_text(ready, &text, false).await)
    } else {
        None
    };
    let _ws = ready.write.lock().await;
    if ready.cortex.snapshot().lookup(entity, attribute).is_some() {
        return original;
    }
    // A slot that disappeared since the first look is embedded here.
    let embedded = match early {
        Some(e) => e,
        None => embed_slot_text(ready, &text, true).await,
    };
    match embedded {
        Ok(emb) => resolve_slot(&ready.cortex.snapshot(), &emb, threshold).unwrap_or(original),
        Err(e) => {
            eprintln!("dream slot resolve failed ({e}); using literal slot");
            original
        }
    }
}

/// The resolver's slot embedding, or why the embedder refused the text (the
/// caller logs it only if it would have used the embedding). `held`: the
/// caller holds the write lock (`fact_set::embed_held`).
async fn embed_slot_text(ready: &Arc<Ready>, text: &str, held: bool) -> Result<Arc<[f32]>, String> {
    // The embedder's tokenizer refuses a lone surrogate (a TypeError in
    // Python), which this resolver swallows.
    if let Some(e) = super::extractor::unencodable(&[text]) {
        return Err(e);
    }
    let text = text.to_string();
    let embedded = if held {
        crate::fact_set::embed_held(ready, text).await
    } else {
        crate::fact_set::embed(ready, text).await
    };
    embedded.map_err(|e| format!("{e:?}"))
}

// ---------------------------------------------------------------------------
// Storage statements
// ---------------------------------------------------------------------------

/// `start_dream_run` (`storage/postgres.py:3208-3218`).
async fn start_run(
    ready: &Ready,
    cursor_before: f64,
    pulled: i32,
    extractor: &str,
) -> Result<i64, ToolError> {
    let _ws = ready.write.lock().await;
    let started = now();
    crate::txn::run(ready.storage.client(), |c| async move {
        c.query_one(
            "INSERT INTO dream_runs (started_at, cursor_before, pulled, status, extractor, \
             writer_id) VALUES ($1, $2, $3, 'running', $4, NULL) RETURNING id",
            &[&started, &cursor_before, &pulled, &extractor],
        )
        .await
        .map(|r| r.get::<_, i64>(0))
    })
    .await
    .map_err(internal)
}

/// `finish_dream_run` (`storage/postgres.py:3220-3228`).
async fn finish_run_row(
    ready: &Ready,
    id: i64,
    status: &str,
    cursor_after: Option<f64>,
    claims: i32,
    tallies: Value,
) -> Result<(), ToolError> {
    let _ws = ready.write.lock().await;
    let finished = now();
    let tallies = &tallies;
    crate::txn::run(ready.storage.client(), |c| async move {
        c.execute(
            "UPDATE dream_runs SET status=$1, finished_at=$2, cursor_after=$3, claims=$4, \
             tallies=$5 WHERE id=$6",
            &[&status, &finished, &cursor_after, &claims, tallies, &id],
        )
        .await
    })
    .await
    .map(drop)
    .map_err(internal)
}

/// `update_dream_run_tallies` (`storage/postgres.py:3230-3239`).
async fn update_run_tallies(ready: &Ready, id: i64, extra: Value) -> Result<(), ToolError> {
    let _ws = ready.write.lock().await;
    let extra = &extra;
    crate::txn::run(ready.storage.client(), |c| async move {
        c.execute(
            "UPDATE dream_runs SET tallies = COALESCE(tallies, '{}'::jsonb) || $1 WHERE id=$2",
            &[extra, &id],
        )
        .await
    })
    .await
    .map(drop)
    .map_err(internal)
}

/// One `dream_run_slots` row (`add_dream_run_slot`, 3241-3262).
struct SlotRow {
    seq: i32,
    entity: String,
    attribute: String,
    kind: &'static str,
    op: Option<String>,
    prev_kind: Option<&'static str>,
    prev: Option<(String, String, f64, Option<String>)>,
    new_value: String,
    action: String,
    src_entry_id: Option<i64>,
    chronicle_event_id: Option<i64>,
    /// Event rows journal `attribute_norm` "event", not `norm_key`.
    attribute_norm: Option<String>,
    /// The write's own stamp, so that a write right after it is later than
    /// the row (`dream::undo_slot`); None: now.
    at: Option<f64>,
}

/// A claim's journaled pre-image: `(prev_kind, prev)` of `SlotRow`.
type PreImage = (
    Option<&'static str>,
    Option<(String, String, f64, Option<String>)>,
);

/// The rollback pre-image of a claim's slot (fields, not the record): the
/// slot's kind, and the value, status, confidence and strongest tier of the
/// record the claim's write replaces or confirms (`op` is `add`, `remove`
/// or none for a scalar claim).
fn pre_image(
    store: &CortexStore,
    ent: &str,
    attr: &str,
    op: Option<&str>,
    value: &str,
) -> PreImage {
    let cur = store.lookup(ent, attr);
    let members = store.members(ent, attr);
    let prev_kind = if cur.is_some() {
        Some("scalar")
    } else if !members.is_empty() {
        Some("set")
    } else {
        None
    };
    let prev_rec = if op.is_none() {
        cur
    } else {
        let want = norm_value(value);
        members
            .iter()
            .copied()
            .find(|m| norm_value(&m.value) == want)
            .or(if op == Some("add") { cur } else { None })
    };
    let prev = prev_rec.map(|r| {
        let mut best: Option<&String> = None;
        for s in &r.support {
            if best.is_none_or(|b| gates::tier_rank(s) > gates::tier_rank(b)) {
                best = Some(s);
            }
        }
        (
            r.value.clone(),
            r.status.clone(),
            r.confidence,
            best.cloned(),
        )
    });
    (prev_kind, prev)
}

async fn add_run_slot(ready: &Ready, run_id: i64, row: SlotRow) -> Result<(), ToolError> {
    encodable(&[
        &row.entity,
        &row.attribute,
        &row.new_value,
        row.prev.as_ref().map_or("", |p| p.0.as_str()),
    ])?;
    let _ws = ready.write.lock().await;
    if let Some(id) = row.chronicle_event_id {
        // A forget can land between event insertion and journaling.
        let gone = crate::txn::with_client(ready.storage.client(), |db| async move {
            db.query_opt("SELECT 1 FROM chronicle_events WHERE id=$1", &[&id])
                .await
        })
        .await
        .map_err(internal)?
        .is_none();
        if gone {
            return Ok(());
        }
    }
    let entity_norm = norm_key(&row.entity);
    let attribute_norm = row
        .attribute_norm
        .clone()
        .unwrap_or_else(|| norm_key(&row.attribute));
    let (pv, ps, pc, pp) = match &row.prev {
        Some((v, s, c, p)) => (Some(v.clone()), Some(s.clone()), Some(*c as f32), p.clone()),
        None => (None, None, None, None),
    };
    let at = row.at.unwrap_or_else(now);
    let row = &row;
    let (entity_norm, attribute_norm) = (&entity_norm, &attribute_norm);
    let (pv, ps, pp) = (&pv, &ps, &pp);
    crate::txn::run(ready.storage.client(), |c| async move {
        c.execute(
            "INSERT INTO dream_run_slots (run_id, seq, entity, attribute, entity_norm, \
             attribute_norm, kind, op, prev_kind, prev_value, prev_status, prev_confidence, \
             prev_support, new_value, action, src_entry_id, at, chronicle_event_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, \
             $17, $18)",
            &[
                &run_id,
                &row.seq,
                &row.entity,
                &row.attribute,
                entity_norm,
                attribute_norm,
                &row.kind,
                &row.op,
                &row.prev_kind,
                pv,
                ps,
                &pc,
                pp,
                &row.new_value,
                &row.action,
                &row.src_entry_id,
                &at,
                &row.chronicle_event_id,
            ],
        )
        .await
    })
    .await
    .map(drop)
    .map_err(internal)
}

/// Return the event id and whether it was inserted. A dream can finish
/// extracting after a correction or deletion. Recheck the source under
/// the write lock and skip stale results before looking for duplicates.
async fn add_chronicle_event(
    ready: &Ready,
    occurred_at: Option<&str>,
    phrase: Option<&str>,
    actor: &str,
    description: &str,
    episode: Option<&str>,
    src_entry_id: Option<i64>,
) -> Result<Option<(i64, bool)>, ToolError> {
    encodable(&[
        actor,
        description,
        phrase.unwrap_or(""),
        occurred_at.unwrap_or(""),
    ])?;
    let ws = ready.write.lock().await;
    if let Some(id) = src_entry_id {
        let states = crate::fact_set::entry_states(ready, &ws, vec![id]).await?;
        if !matches!(
            crate::fact_set::state_of(&states, &ws, id),
            crate::stores::sources::EntryState::Live
        ) {
            return Ok(None);
        }
    }
    let actor_norm = norm_key(actor);
    let description_norm = norm_value(description);
    let recorded = now();
    let (actor_norm, description_norm) = (&actor_norm, &description_norm);
    crate::txn::run(ready.storage.client(), |c| async move {
        if let Some(r) = c
            .query_opt(
                "SELECT id FROM chronicle_events WHERE actor_norm = $1 AND description_norm = $2 \
                 AND occurred_at IS NOT DISTINCT FROM $3::text::timestamptz \
                 AND invalidated_at IS NULL ORDER BY id LIMIT 1",
                &[actor_norm, description_norm, &occurred_at],
            )
            .await?
        {
            return Ok((r.get::<_, i64>(0), false));
        }
        let r = c
            .query_one(
                "INSERT INTO chronicle_events (occurred_at, occurred_phrase, recorded_at, actor, \
                 actor_norm, description, description_norm, episode, src_entry_id, hlc_phys, \
                 hlc_logical, writer_id) VALUES ($1::text::timestamptz, $2, $3, $4, $5, $6, $7, \
                 $8, $9, NULL, NULL, NULL) RETURNING id",
                &[
                    &occurred_at,
                    &phrase,
                    &recorded,
                    &actor,
                    actor_norm,
                    &description,
                    description_norm,
                    &episode,
                    &src_entry_id,
                ],
            )
            .await?;
        Ok::<_, tokio_postgres::Error>((r.get::<_, i64>(0), true))
    })
    .await
    .map(Some)
    .map_err(internal)
}

/// `has_trace` (`storage/postgres.py:3150-3160`).
async fn has_trace(ready: &Ready, en: &str, an: &str, entry: i64) -> Result<bool, ToolError> {
    encodable(&[en, an])?;
    let _ws = ready.write.lock().await;
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_opt(
            "SELECT 1 FROM memory_traces WHERE entity_norm=$1 AND attribute_norm=$2 \
             AND entry_id=$3",
            &[&en, &an, &entry],
        )
        .await
        .map(|r| r.is_some())
    })
    .await
    .map_err(internal)
}

/// `add_trace` (3162-3196), then `bump_reinforcements(entry, 1)` and the
/// resident `bump_entry_reinforcements` when the trace is new.
async fn add_trace(ready: &Ready, en: &str, an: &str, entry: i64) -> Result<bool, ToolError> {
    encodable(&[en, an])?;
    let _ws = ready.write.lock().await;
    let db = ready.storage.client();
    let t = now();
    let inserted = crate::txn::run(db, |c| async move {
        let source = c
            .query_opt(
                "SELECT superseded_at FROM entries WHERE id = $1 FOR UPDATE",
                &[&entry],
            )
            .await?;
        // A forget (or the capacity limit) removed the entry after the
        // claim's write: no trace names it, and the pass goes on (#2378).
        let Some(source) = source else {
            return Ok(false);
        };
        let row = c
            .query_opt(
                "INSERT INTO memory_traces (entity_norm, attribute_norm, entry_id, created_at) \
                 VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (entity_norm, attribute_norm, entry_id) DO NOTHING \
                 RETURNING entry_id",
                &[&en, &an, &entry, &t],
            )
            .await?;
        if let Some(at) = source.get::<_, Option<f64>>(0) {
            c.execute(
                "INSERT INTO memory_trace_invalidations (entity_norm, attribute_norm, \
                 source_entry_id, invalidated_at, cause) \
                 VALUES ($1, $2, $3, $4, 'source_superseded') \
                 ON CONFLICT (entity_norm, attribute_norm, source_entry_id) DO NOTHING",
                &[&en, &an, &entry, &at],
            )
            .await?;
        }
        Ok::<_, tokio_postgres::Error>(row.is_some())
    })
    .await
    .map_err(internal)?;
    if inserted {
        crate::txn::run(db, |c| async move {
            c.execute(
                "UPDATE entries SET reinforcements = reinforcements + $1 WHERE id = $2",
                &[&1i32, &entry],
            )
            .await
        })
        .await
        .map_err(internal)?;
        let mut bank = ready.bank.write().expect("bank lock");
        if let Some(e) = bank.entries.iter_mut().find(|e| e.id == entry) {
            e.reinforcements += 1;
        }
    }
    Ok(inserted)
}

/// `_dream_reflush_stale` (`service_dream.py:3011-3033`): the pulled ids
/// whose rows are gone. Re-inserting them (`cms.reflush_entries`) is not
/// ported: the hold is the same, only the healing is not (declared).
async fn reflush_stale(ready: &Ready, ids: &[i64]) -> usize {
    if ids.is_empty() {
        return 0;
    }
    let _ws = ready.write.lock().await;
    let found = crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query("SELECT id FROM entries WHERE id = ANY($1)", &[&ids])
            .await
            .map(|rows| {
                rows.iter()
                    .map(|r| r.get::<_, i64>(0))
                    .collect::<std::collections::HashSet<i64>>()
            })
    })
    .await;
    match found {
        Ok(found) => {
            let missing = ids.iter().filter(|i| !found.contains(i)).count();
            if missing > 0 {
                eprintln!(
                    "dream: {missing} pulled entry id(s) are gone; re-flushing them is not ported"
                );
            }
            0
        }
        Err(e) => {
            eprintln!("dream stale-id heal failed ({e})");
            0
        }
    }
}

// ---------------------------------------------------------------------------
// The pass
// ---------------------------------------------------------------------------

/// One pulled entry, as `dream_pull` reports it.
pub(super) struct PEntry {
    pub text: String,
    pub db_id: Option<i64>,
    pub source: Option<String>,
    pub episode_id: Option<String>,
    pub authority: Option<String>,
    pub distortion: Option<String>,
}

fn opt_str(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

fn parse_entries(pulled: &Value) -> Vec<PEntry> {
    pulled["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| PEntry {
            text: opt_str(e, "text").unwrap_or_default(),
            db_id: e.get("db_id").and_then(Value::as_i64),
            source: opt_str(e, "source"),
            episode_id: opt_str(e, "episode_id"),
            authority: opt_str(e, "authority"),
            distortion: opt_str(e, "distortion_tolerance"),
        })
        .collect()
}

/// One claim (or event) with its attribution: the source entry's id and
/// its index in the batch.
struct Pair {
    item: Extracted,
    src_id: Option<i64>,
    src: Option<usize>,
}

/// The pass's counters, outside the action tally as in Python.
#[derive(Default)]
struct Counts {
    tally: Map<String, Value>,
    traces: i64,
    quarantined: usize,
    literal_flagged: i64,
    literal_dropped: i64,
    /// Members added beside a current member whose words contain or are
    /// contained in theirs (`contained_members`, #2365): a possible
    /// duplicate, counted outside the tally so `claims()` is unchanged.
    added_with_contained: i64,
    /// Uncited adds the literal gate let through because they named a
    /// current member exactly, and that confirmed it (#2352 A3): how often
    /// the exemption fires, counted outside the tally like the gate's own.
    literal_exempt_confirmed: i64,
    span_flagged: i64,
    span_parked: i64,
    qt_parked: i64,
    qt_held: i64,
    qt_promoted: i64,
    events_inserted: i64,
    events_duplicate: i64,
    events_pass_failed: bool,
    /// The claims and events that could not be stored: note id and field.
    not_stored: Vec<Value>,
    carried: BTreeSet<usize>,
    run_seq: i32,
}

impl Counts {
    fn new() -> Self {
        let mut c = Counts::default();
        for k in ["inserted", "confirmed", "contested", "superseded"] {
            c.tally.insert(k.into(), json!(0));
        }
        c
    }

    fn bump(&mut self, action: &str) {
        let n = self.tally.get(action).and_then(Value::as_i64).unwrap_or(0) + 1;
        self.tally.insert(action.into(), json!(n));
    }

    fn claims(&self) -> i64 {
        self.tally.values().filter_map(Value::as_i64).sum()
    }
}

/// A failed extraction as the result's `extractor_error` carries it:
/// `classify_extractor_error`'s reason and error, plus the stall record's
/// cause, the upstream error's scrubbed line and an unserved model.
struct Failure {
    why: String,
    error: String,
    cause: &'static str,
    detail: Option<String>,
    model: Option<String>,
    connected: bool,
}

impl Failure {
    fn json(&self) -> Value {
        let mut m = Map::new();
        m.insert("reason".into(), json!(self.why));
        m.insert("error".into(), json!(self.error));
        m.insert("cause".into(), json!(self.cause));
        if let Some(d) = &self.detail {
            m.insert("detail".into(), json!(d));
        }
        if let Some(model) = &self.model {
            m.insert("model".into(), json!(model));
        }
        // Only when true, so every other failure keeps its keys.
        if self.connected {
            m.insert("connected".into(), json!(true));
        }
        Value::Object(m)
    }
}

/// `classify_extractor_error` for a failure, with its stall cause.
fn classify(e: &ExtractFailure) -> Failure {
    let (why, error) = super::extractor::classify_failure(e);
    let (cause, detail, model) = super::extractor::failure_cause(e);
    Failure {
        why: why.to_string(),
        error,
        cause,
        detail,
        model,
        connected: super::extractor::failure_connected(e),
    }
}

struct Pass<'a> {
    svc: &'a Arc<Service>,
    ready: &'a Arc<Ready>,
    cfg: &'a DreamConfig,
    caller: &'a Caller,
    writer: &'a str,
    entries: Vec<PEntry>,
    batch_text: String,
    batch_has_date: bool,
    run_id: Option<i64>,
    c: Counts,
    constraint_idx: Vec<usize>,
}

impl Pass<'_> {
    fn hold_extraction(&self, failure: &ExtractFailure, fault: Fault) -> Map<String, Value> {
        let mut out = self.held("extract", Some(classify(failure)));
        if fault == Fault::Input {
            self.ready.dream_run.clear_pause();
        } else {
            let retry = now() + self.ready.dream_run.pause(self.cfg, Instant::now());
            out.insert("retry_at".into(), json!(retry));
        }
        out
    }

    /// `_held(reason, exc, phase=...)`.
    fn held(&self, phase: &str, error: Option<Failure>) -> Map<String, Value> {
        let c = &self.c;
        let mut m = Map::new();
        m.insert("pulled".into(), json!(self.entries.len()));
        for k in [
            "claims",
            "inserted",
            "confirmed",
            "contested",
            "superseded",
            "relations",
        ] {
            m.insert(k.into(), json!(0));
        }
        m.insert(
            "cursor".into(),
            json!(self.ready.cortex.snapshot().dream_cursor),
        );
        m.insert("extractor_failed".into(), json!(true));
        m.insert("hold_phase".into(), json!(phase));
        if phase == "extract"
            && let Some(failure) = error
        {
            m.insert("extractor_error".into(), failure.json());
        }
        m.insert("literal_flagged".into(), json!(c.literal_flagged));
        m.insert("literal_dropped".into(), json!(c.literal_dropped));
        rust_only_counts(&mut m, c);
        m.insert("span_flagged".into(), json!(c.span_flagged));
        m.insert("span_parked".into(), json!(c.span_parked));
        m.insert("quarantine_parked".into(), json!(c.qt_parked));
        m.insert("quarantine_held".into(), json!(c.qt_held));
        m.insert("quarantine_promoted".into(), json!(c.qt_promoted));
        m.insert("events_inserted".into(), json!(c.events_inserted));
        m.insert("events_duplicate".into(), json!(c.events_duplicate));
        m.insert("events_pass_failed".into(), json!(false));
        m.insert("constraint_verbatim".into(), json!(c.carried.len()));
        m.insert("constraint_misses".into(), json!([]));
        m.insert("lessons".into(), json!({"signals": 0, "lessons": 0}));
        m
    }

    /// `_finish_run(status, cursor_after)`: bookkeeping never breaks a pass.
    async fn finish_run(&self, status: &str, cursor_after: Option<f64>) {
        let Some(id) = self.run_id else { return };
        let c = &self.c;
        let mut tallies = c.tally.clone();
        for (k, v) in [
            ("literal_flagged", json!(c.literal_flagged)),
            ("literal_dropped", json!(c.literal_dropped)),
            ("span_flagged", json!(c.span_flagged)),
            ("span_parked", json!(c.span_parked)),
            ("events_inserted", json!(c.events_inserted)),
            ("events_duplicate", json!(c.events_duplicate)),
            ("events_pass_failed", json!(c.events_pass_failed)),
            ("quarantine_parked", json!(c.qt_parked)),
            ("quarantine_held", json!(c.qt_held)),
            ("quarantine_promoted", json!(c.qt_promoted)),
            ("constraint_verbatim", json!(c.carried.len())),
            (
                "constraint_missed",
                json!(self.constraint_idx.len() - c.carried.len()),
            ),
            ("quarantined", json!(c.quarantined)),
        ] {
            tallies.insert(k.into(), v);
        }
        let claims = i32::try_from(c.claims()).unwrap_or(i32::MAX);
        if let Err(e) = finish_run_row(
            self.ready,
            id,
            status,
            cursor_after,
            claims,
            Value::Object(tallies),
        )
        .await
        {
            eprintln!("dream: run-row finish failed ({e:?})");
        }
    }

    fn src_text(&self, src_id: i64) -> &str {
        self.entries
            .iter()
            .find(|e| e.db_id == Some(src_id))
            .map_or("", |e| e.text.as_str())
    }

    fn gate_corpus(&self, src_id: i64) -> &str {
        if self.cfg.literal_gate_scope == "batch" {
            &self.batch_text
        } else {
            self.src_text(src_id)
        }
    }

    fn note_index(&self, source: Option<usize>) -> Option<usize> {
        source.filter(|&i| i < self.entries.len())
    }

    /// Counts what the bank cannot store, none of it written yet, and goes on.
    #[allow(clippy::result_large_err)]
    fn kept(&mut self, done: Result<(), ToolError>, note: Option<i64>) -> Result<(), ToolError> {
        match done {
            Err(ToolError::Refused { code, param, .. }) if code == crate::storable::CODE => {
                eprintln!("dream claim not stored: note {note:?}, field {param:?}");
                (self.c.not_stored).push(json!({"entry_id": note, "field": param}));
                Ok(())
            }
            other => other,
        }
    }

    /// `_write_event` (`service_dream.py:1830-1888`).
    async fn write_event(&mut self, ev: &Event, src_id: Option<i64>) -> Result<(), ToolError> {
        let desc = py_strip(&ev.description).to_string();
        if desc.is_empty() {
            return Ok(());
        }
        if self.cfg.literal_gate != "off"
            && let Some(sid) = src_id
        {
            let bad = gates::literal_violations(&desc, self.gate_corpus(sid));
            if !bad.is_empty() {
                self.c.literal_flagged += 1;
                if self.cfg.literal_gate == "enforce" {
                    self.c.literal_dropped += 1;
                    return Ok(());
                }
            }
        }
        let actor = if ev.actor.is_empty() {
            "user".to_string()
        } else {
            ev.actor.clone()
        };
        let phrase = ev.date_phrase.as_deref().unwrap_or("");
        crate::storable::text(&[("event", &desc), ("actor", &actor), ("date_phrase", phrase)])?;
        let fits = crate::storable::fits(self.ready.storage.client(), &actor, "", None).await;
        fits.map_err(|mut e| {
            if let ToolError::Refused { param, .. } = &mut e {
                *param = Some(json!("actor"));
            }
            e
        })?;
        let episode = self
            .note_index(ev.source)
            .and_then(|i| self.entries[i].episode_id.clone());
        // PostgreSQL reads no digits but ASCII ones in a date.
        let occurred = ev
            .date
            .clone()
            .filter(|d| self.batch_has_date && d.is_ascii());
        let Some((ev_id, inserted)) = add_chronicle_event(
            self.ready,
            occurred.as_deref(),
            ev.date_phrase.as_deref(),
            &actor,
            &desc,
            episode.as_deref(),
            src_id,
        )
        .await?
        else {
            return Ok(());
        };
        if !inserted {
            self.c.events_duplicate += 1;
            return Ok(());
        }
        self.c.events_inserted += 1;
        #[cfg(test)]
        super::rollback::gap::pause("event-journal").await;
        if let Some(run_id) = self.run_id {
            let row = SlotRow {
                seq: self.c.run_seq,
                entity: actor.clone(),
                attribute: "event".into(),
                kind: "event",
                op: None,
                prev_kind: None,
                prev: None,
                new_value: desc,
                action: "event_inserted".into(),
                src_entry_id: src_id,
                chronicle_event_id: Some(ev_id),
                attribute_norm: Some("event".into()),
                at: None,
            };
            add_run_slot(self.ready, run_id, row).await?;
            self.c.run_seq += 1;
        }
        Ok(())
    }

    /// `_source_class`: the source's distortion class, except that
    /// `constraint` rides only on the claim carrying the text verbatim.
    fn source_class(&self, value: &str, src: Option<usize>) -> LabelArg {
        let Some(e) = src.map(|i| &self.entries[i]) else {
            return LabelArg::Inherit;
        };
        match e.distortion.as_deref() {
            None | Some("") => LabelArg::Inherit,
            Some("constraint") if !gates::contains_verbatim(value, &e.text) => LabelArg::Inherit,
            Some(label) => LabelArg::Requested(Some(label.to_string())),
        }
    }

    /// `_mark_carried`.
    fn mark_carried(&mut self, claim: &Claim, src: Option<usize>) {
        let Some(i) = src else { return };
        if matches!(claim.op.as_deref(), Some("add" | "remove")) {
            return;
        }
        if self.constraint_idx.contains(&i)
            && gates::contains_verbatim(&claim.value, &self.entries[i].text)
        {
            self.c.carried.insert(i);
        }
    }

    fn trust(&self, src: Option<usize>) -> Option<gates::TrustEntry<'_>> {
        src.map(|i| {
            let e = &self.entries[i];
            gates::TrustEntry {
                source: e.source.as_deref(),
                episode_id: e.episode_id.as_deref(),
                authority: e.authority.as_deref(),
            }
        })
    }

    /// `_quarantine_route` (`service_dream.py:2477-2568`).
    fn quarantine_route(
        &self,
        ent: &str,
        attr: &str,
        value: &str,
        tier_entry: Option<usize>,
        claim_tier: &str,
    ) -> (Option<&'static str>, String, bool) {
        let trust = self.trust(tier_entry);
        let low = gates::quarantine_low_trust(trust.as_ref(), &self.cfg.trusted_sources);
        let witness = gates::quarantine_witness(trust.as_ref());
        let snap = self.ready.cortex.snapshot();
        let cur = snap.lookup(ent, attr);
        let cur_value = cur.map(|r| r.value.clone());
        let cur_origin = cur.map(|r| r.origin());
        let cur_direct = snap.protect_provenance && direct_backed(cur);
        let want = norm_value(value);
        let found = snap
            .contenders_for(ent, attr)
            .into_iter()
            .find(|r| norm_value(&r.value) == want);
        let marked =
            found.is_some_and(|r| r.provenance.iter().any(|p| p == "quarantine:low_trust"));
        let witnesses: Vec<String> = found.map(|r| r.provenance.clone()).unwrap_or_default();
        let matched = found.is_some();
        drop(snap);
        if let Some(cv) = &cur_value
            && (norm_value(cv) == want || is_compression_echo(value, cv))
        {
            return (None, witness, false);
        }
        if marked {
            let independent = !low || !witnesses.contains(&witness);
            let tier_ok = cur_origin
                .is_none_or(|o| gates::tier_rank(claim_tier) >= gates::tier_rank(o))
                && !cur_direct;
            let route = if independent && tier_ok {
                "promote"
            } else {
                "hold"
            };
            return (Some(route), witness, low);
        }
        if matched {
            return (low.then_some("hold_ordinary"), witness, low);
        }
        if low {
            return (Some("park"), witness, low);
        }
        (None, witness, low)
    }

    /// The claim-derived arguments every scalar write shares
    /// (`claim_kwargs`, `service_dream.py:2097-2117`).
    fn claim_args(
        &self,
        ent: &str,
        attr: &str,
        claim: &Claim,
        src: Option<usize>,
        origin: &str,
    ) -> CortexWriteArgs {
        let mut a = CortexWriteArgs::new(ent, attr, &claim.value);
        a.confidence = claim.confidence;
        a.support = Some(origin.to_string());
        a.stance = claim.stance.clone();
        a.authority = match src
            .and_then(|i| self.entries[i].authority.clone())
            .filter(|s| !s.is_empty())
        {
            Some(label) => LabelArg::Requested(Some(label)),
            None => LabelArg::Inherit,
        };
        a.distortion_tolerance = self.source_class(&claim.value, src);
        a.dream = true;
        a
    }

    async fn write(&self, a: CortexWriteArgs) -> Result<Value, ToolError> {
        // `cortex_write` embeds the claim and slot texts first, so a lone
        // surrogate there fails before anything is written. A stance is
        // never embedded: Python writes the resident record, mints the
        // subject entity and fails at the save (declared); this fails first.
        encodable(&[
            &a.entity,
            &a.attribute,
            &a.value,
            a.stance.as_deref().unwrap_or(""),
        ])?;
        crate::fact_set::cortex_write(
            self.svc,
            self.ready,
            self.caller,
            self.writer.to_string(),
            a,
        )
        .await
    }

    /// The constraint carrier's eligibility (`_carrier_slot_eligible`).
    async fn carrier_slot_eligible(&self, entity: &str, attribute: &str) -> bool {
        let (ent, attr) = resolve_dream_slot(
            self.ready,
            self.svc.config.memory.cortex.dream_slot_match_threshold,
            entity,
            attribute,
        )
        .await;
        let snap = self.ready.cortex.snapshot();
        match snap.lookup(&ent, &attr) {
            None => snap.members(&ent, &attr).is_empty(),
            Some(cur) => cur.distortion_tolerance.as_deref() == Some("constraint"),
        }
    }

    /// `_apply_constraint_carrier` (`service_dream.py:2411-2462`).
    async fn apply_constraint_carrier(&self, pairs: &mut [Pair]) {
        for i in 0..self.entries.len() {
            if self.entries[i].distortion.as_deref() != Some("constraint") {
                continue;
            }
            let text = self.entries[i].text.clone();
            let scalars: Vec<usize> = pairs
                .iter()
                .enumerate()
                .filter(|(_, p)| p.src == Some(i))
                .filter_map(|(k, p)| match &p.item {
                    Extracted::Claim(c) if !matches!(c.op.as_deref(), Some("add" | "remove")) => {
                        Some(k)
                    }
                    _ => None,
                })
                .collect();
            let claim = |k: usize| match &pairs[k].item {
                Extracted::Claim(c) => c.clone(),
                Extracted::Event(_) => unreachable!("scalars are claims"),
            };
            if scalars
                .iter()
                .any(|&k| gates::contains_verbatim(&claim(k).value, &text))
            {
                continue;
            }
            let rule = gates::content_tokens(&text);
            let mut best: Option<usize> = None;
            let mut best_overlap = 0;
            for &k in &scalars {
                let c = claim(k);
                let overlap = rule
                    .intersection(&gates::content_tokens(&format!(
                        "{} {}",
                        c.attribute, c.value
                    )))
                    .count();
                if overlap <= best_overlap {
                    continue;
                }
                if !self.carrier_slot_eligible(&c.entity, &c.attribute).await {
                    continue;
                }
                best = Some(k);
                best_overlap = overlap;
            }
            match best {
                None => eprintln!(
                    "dream: constraint entry {} has no eligible carrier claim; left for the guard",
                    self.entries[i]
                        .db_id
                        .map_or(i.to_string(), |id| id.to_string())
                ),
                Some(k) => {
                    if let Extracted::Claim(c) = &mut pairs[k].item {
                        c.value = text;
                    }
                }
            }
        }
    }

    /// One claim of the write loop (`service_dream.py:1892-2270`).
    async fn claim(
        &mut self,
        claim: &Claim,
        src_id: Option<i64>,
        src: Option<usize>,
        known: &std::collections::HashSet<String>,
        new_entities: &mut Vec<(String, String)>,
    ) -> Result<(), ToolError> {
        let cfg = self.cfg;
        // The write tier: the backing note's source tier, when the cited
        // note states the value and names the slot.
        let mut tier_entry = src;
        if let Some(i) = src {
            let e = &self.entries[i];
            let tier = gates::origin_from_source(e.source.as_deref());
            let checked = !crate::mutants::active("mcp-dream-run-citation-unchecked");
            if tier.is_some_and(|t| t != "agent")
                && checked
                && (claim.value_coerced
                    || !gates::citation_backs(
                        &claim.value,
                        &e.text,
                        &claim.entity,
                        &claim.attribute,
                        claim.op.as_deref() != Some("remove"),
                    ))
            {
                tier_entry = None;
            }
        }
        let mut origin = tier_entry
            .and_then(|i| gates::origin_from_source(self.entries[i].source.as_deref()))
            .unwrap_or("agent")
            .to_string();
        let mut policy = cfg.assistant_claims.as_str();
        if !matches!(policy, "contender" | "supersede" | "drop") {
            eprintln!("dream: unknown memory.dream.assistant_claims {policy:?}; using 'contender'");
            policy = "contender";
        }
        if claim.speaker.as_deref() == Some("assistant") {
            if policy == "drop" {
                return Ok(());
            }
            if policy == "contender" {
                origin = "assistant".into();
            }
        }
        let (ent, attr) = resolve_dream_slot(
            self.ready,
            self.svc.config.memory.cortex.dream_slot_match_threshold,
            &claim.entity,
            &claim.attribute,
        )
        .await;
        let op = claim.op.clone().filter(|o| o == "add" || o == "remove");
        // The trace lookup and a removal's trace send names no writer checked.
        crate::storable::slot(self.ready.storage.client(), &ent, &attr, &[]).await?;
        let ent_norm = norm_key(&ent);
        if !known.contains(&ent_norm) && !new_entities.iter().any(|(k, _)| *k == ent_norm) {
            new_entities.push((ent_norm.clone(), ent.clone()));
        }
        // Set when the literal gate let an uncited add through because it
        // names a current member: the add then only confirms that member,
        // checked again under the write lock (`SetAddArgs::confirm_only`).
        let mut confirm_only = false;
        // The literal gate: uncited claims abstain.
        if cfg.literal_gate != "off"
            && let Some(sid) = src_id
            && !crate::mutants::active("mcp-dream-run-literal-gate-off")
        {
            let bad = gates::literal_violations(&claim.value, self.gate_corpus(sid));
            // An add naming a current member of this slot exactly confirms
            // it and writes no literal the slot does not hold (#2352 A3),
            // only while the members hint is on: with the window at 0 the
            // dream drops the claim, as before the hint existed.
            // A remove stays gated: with "Pixel 8" and "Pixel 9" current, a
            // remove the notes do not cite could retire the wrong one.
            // The snapshot read here is unlocked, so the add carries
            // confirm_only and the store decides again under the lock.
            let exempt = || {
                op.as_deref() == Some("add")
                    && holds_member(&self.ready.cortex.snapshot(), &ent, &attr, &claim.value)
            };
            if !bad.is_empty() {
                // Under "log" every claim is written, as on master, so the
                // exemption (and its confirm-only add) applies only where
                // the gate drops.
                if cfg.literal_gate == "enforce" && cfg.known_members_window > 0 && exempt() {
                    confirm_only = true;
                } else {
                    self.c.literal_flagged += 1;
                    if cfg.literal_gate == "enforce" {
                        self.c.literal_dropped += 1;
                        return Ok(());
                    }
                }
            }
        }
        let mut span_reason = None;
        if cfg.span_gate != "off" {
            let corpus = src.map_or("", |i| self.entries[i].text.as_str());
            span_reason = gates::span_unbacked(claim.quote.as_deref(), corpus);
            if span_reason.is_some() {
                self.c.span_flagged += 1;
            }
        }
        let attr_norm = norm_key(&attr);
        if op.is_none()
            && self.svc.config.memory.traces_enabled
            && let Some(sid) = src_id
            && has_trace(self.ready, &ent_norm, &attr_norm, sid).await?
        {
            self.mark_carried(claim, src);
            return Ok(());
        }
        // The pre-image is read by the writer under the write lock, just
        // before it changes the store: read here, before the writer's
        // embedding and lock wait, a forget or write of the slot in between
        // journaled a state the rollback then reversed wrongly. Each writer
        // call overwrites it, so the journal holds the state the call whose
        // action it records found.
        let captured: Arc<Mutex<PreImage>> = Arc::default();
        let before_write = self.run_id.is_some().then(|| {
            let cell = captured.clone();
            let (ent, attr, op, value) =
                (ent.clone(), attr.clone(), op.clone(), claim.value.clone());
            Arc::new(move |s: &CortexStore| {
                *cell.lock().expect("pre-image") = pre_image(s, &ent, &attr, op.as_deref(), &value);
            }) as crate::fact_set::BeforeWrite
        });
        // The claim's note, stamped on every record it creates, confirms,
        // parks or promotes, so forgetting the note retires only what it
        // supplied (#2377). A claim tied to no entry, or any claim with
        // `memory.traces.enabled` off, is of unknown source: it leaves a
        // record it backs unknown, so no forget retires that record. With
        // traces off the claim's note is still checked under the write
        // lock, so a claim from a note forgotten mid-pass writes nothing.
        let source = match src_id {
            // A confirm-only add's note does not state the member (the
            // literal gate found it uncited): it is checked under the lock
            // but names no source, since naming it would keep the member
            // through a forget of the note that did supply it.
            Some(id) if confirm_only => crate::stores::sources::Source::Uncited(id),
            Some(id) if self.svc.config.memory.traces_enabled => {
                crate::stores::sources::Source::Entry(id)
            }
            Some(id) => crate::stores::sources::Source::Untraced(id),
            None => crate::stores::sources::Source::Unknown,
        };
        let res: Value = match op.as_deref() {
            Some("add") => {
                // `set_add` embeds "{entity} {attribute} {member}" first.
                encodable(&[&ent, &attr, &claim.value])?;
                let mut a = crate::set_members::SetAddArgs::new(&ent, &attr, &claim.value);
                a.confidence = claim.confidence;
                a.origin = Some(origin.clone());
                a.dream = true;
                a.confirm_only = confirm_only;
                a.before_write = before_write.clone();
                a.source = source.clone();
                crate::set_members::set_add(
                    self.svc,
                    self.ready,
                    self.caller,
                    self.writer.to_string(),
                    a,
                )
                .await?
            }
            Some(_) => {
                let mut a = crate::set_members::SetRemoveArgs::new(&ent, &attr, &claim.value);
                a.origin = Some(origin.clone());
                a.dream = true;
                a.before_write = before_write.clone();
                a.source = source.clone();
                crate::set_members::set_remove(self.svc, self.ready, a).await?
            }
            None => {
                let (route, witness, low) = if cfg.quarantine_low_trust {
                    self.quarantine_route(&ent, &attr, &claim.value, tier_entry, &origin)
                } else {
                    (None, String::new(), false)
                };
                let args = || {
                    let mut a = self.claim_args(&ent, &attr, claim, src, &origin);
                    a.before_write = before_write.clone();
                    a.source = source.clone();
                    a
                };
                let marked = |low: bool, witness: &str| {
                    if low {
                        vec!["quarantine:low_trust".to_string(), witness.to_string()]
                    } else {
                        vec![witness.to_string()]
                    }
                };
                let written = match route {
                    Some("promote") => {
                        let mut r = crate::fact_resolve::ResolveArgs::new(&ent, &attr, true);
                        r.support = origin.clone();
                        r.dream = true;
                        r.expect_value = Some(claim.value.clone());
                        r.before_write = before_write.clone();
                        r.source = source.clone();
                        let rr =
                            crate::fact_resolve::cortex_resolve(self.svc, self.ready, r).await?;
                        if rr.get("resolved").and_then(Value::as_bool) == Some(true) {
                            self.c.qt_promoted += 1;
                            Ok(json!({"action": "quarantine_promoted",
                                      "last_confirmed": rr["record"]["last_confirmed"]}))
                        } else {
                            let mut a = args();
                            a.provenance = marked(low, &witness);
                            a.force_contend = true;
                            let out = self.write(a).await;
                            if let Ok(v) = &out
                                && v["action"] == "contested"
                            {
                                self.c.qt_parked += 1;
                            }
                            out
                        }
                    }
                    Some(r @ ("park" | "hold" | "hold_ordinary")) => {
                        let mut a = args();
                        a.provenance = if r == "hold_ordinary" {
                            vec![witness.clone()]
                        } else {
                            vec!["quarantine:low_trust".to_string(), witness.clone()]
                        };
                        a.force_contend = true;
                        let out = self.write(a).await;
                        if let Ok(v) = &out
                            && v["action"] == "contested"
                        {
                            if r == "park" {
                                self.c.qt_parked += 1;
                            } else {
                                self.c.qt_held += 1;
                            }
                        }
                        out
                    }
                    _ if cfg.span_gate == "contend" && span_reason.is_some() => {
                        let mut a = args();
                        a.provenance = vec!["span:unbacked".into()];
                        a.force_contend = true;
                        let out = self.write(a).await;
                        if let Ok(v) = &out
                            && v["action"] == "contested"
                        {
                            self.c.span_parked += 1;
                        }
                        out
                    }
                    _ => self.write(args()).await,
                };
                match written {
                    Ok(v) => v,
                    Err(ToolError::Invalid(m)) if m.contains("holds a set") => {
                        self.c.bump("dropped_set_slot");
                        return Ok(());
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let (prev_kind, prev) = std::mem::take(&mut *captured.lock().expect("pre-image"));
        let action = res["action"].as_str().unwrap_or("").to_string();
        if action == crate::stores::cortex_members::CONFIRM_MISSED {
            // The member the exemption matched was retired before the add
            // took the lock: nothing was written, and the claim counts as
            // the gate would have counted it.
            self.c.literal_flagged += 1;
            self.c.literal_dropped += 1;
            return Ok(());
        }
        // Only a confirm counts: the store can answer an exempt add with
        // another action (`member_invalid`) before it reaches the confirm.
        if confirm_only && action == "member_confirmed" {
            self.c.literal_exempt_confirmed += 1;
        }
        self.c.bump(&action);
        if action == "member_added"
            && res
                .get("contained_members")
                .and_then(Value::as_array)
                .is_some_and(|m| !m.is_empty())
        {
            self.c.added_with_contained += 1;
        }
        if !NOTHING_STORED.contains(&action.as_str()) {
            self.mark_carried(claim, src);
        }
        if let Some(run_id) = self.run_id
            && !NOTHING_STORED.contains(&action.as_str())
            && !crate::mutants::active("mcp-dream-run-no-journal")
        {
            let row = SlotRow {
                seq: self.c.run_seq,
                entity: ent.clone(),
                attribute: attr.clone(),
                kind: if op.is_some() { "member" } else { "scalar" },
                op: op.clone(),
                prev_kind,
                prev,
                new_value: claim.value.clone(),
                action: action.clone(),
                src_entry_id: src_id,
                chronicle_event_id: None,
                attribute_norm: None,
                at: matches!(
                    action.as_str(),
                    "inserted" | "superseded" | "quarantine_promoted"
                )
                .then(|| res["last_confirmed"].as_f64())
                .flatten(),
            };
            add_run_slot(self.ready, run_id, row).await?;
            self.c.run_seq += 1;
        }
        let skip = if crate::mutants::active("mcp-dream-run-trace-contested") {
            matches!(
                action.as_str(),
                "member_invalid" | "member_capped" | "source_forgotten"
            )
        } else {
            matches!(
                action.as_str(),
                "member_invalid" | "member_capped" | "contested" | "source_forgotten"
            )
        };
        // An exempt confirm's note did not state the member, so it is no
        // evidence for the slot: a trace would let forgetting that note
        // retire the whole collection.
        if skip || confirm_only {
            return Ok(());
        }
        #[cfg(test)]
        super::rollback::gap::pause("trace-write").await;
        if self.svc.config.memory.traces_enabled
            && let Some(sid) = src_id
            && add_trace(self.ready, &ent_norm, &attr_norm, sid).await?
        {
            self.c.traces += 1;
        }
        Ok(())
    }
}

fn extractor_label(x: &Extractor) -> String {
    match x {
        Extractor::NoOp => "NoOpExtractor".into(),
        Extractor::Compat(c) if c.model.is_empty() => "OpenAICompatExtractor".into(),
        Extractor::Compat(c) => c.recorded_model(),
    }
}

/// How `run_auto`'s pre-flight (`pre_flight`) ended. A one-shot return
/// value, matched once, so the large variant is not boxed.
#[allow(clippy::large_enum_variant)]
enum Start<'a> {
    /// Another dream holds the flight: the reply naming it. Nothing was
    /// built, probed or recorded.
    Refused(Map<String, Value>),
    /// The extractor could not be built (`extractor_mode` `fallback` with
    /// no fallback endpoint): decided from the settings before the flight
    /// is taken, or, should the build still fail, with the flight withdrawn.
    NoExtractor(String),
    /// The flight is held, and the extractor built and recorded in
    /// `last_dream_extractor`, with the URL it dials.
    Flying(Flight<'a>, Built, Option<String>),
}

/// `run_auto`'s pre-flight: answer settings no extractor can be built from
/// (`unbuildable`, no network work) before the flight, as before; take the
/// single flight; then build the extractor (which in `auto` mode with a
/// fallback probes the primary's `/health`) and record it. A caller the
/// flight refuses returns at once, so it never waits on a probe and never
/// overwrites the running dream's extractor record.
async fn pre_flight<'a, F>(
    state: &'a RunState,
    cfg: &DreamConfig,
    trigger: Trigger,
    unbuildable: Option<String>,
    build: impl FnOnce() -> F,
) -> Start<'a>
where
    F: std::future::Future<Output = Result<Built, String>>,
{
    if let Some(e) = unbuildable {
        return Start::NoExtractor(e);
    }
    // The flight first: the status shows this pass as running (phase
    // `pull`) while its extractor is built, which in `auto` mode with a
    // fallback can take a few seconds of probing.
    let flight = match state.flight.begin(trigger, now()) {
        Ok(flight) => flight,
        Err(busy) => return Start::Refused(super::flight::skipped_reply(&busy)),
    };
    if let Some(left) = state.paused_for(cfg, trigger, Instant::now()) {
        flight.withdraw();
        return Start::Refused(Map::from_iter([
            ("skipped".into(), json!("extractor_backoff")),
            ("retry_at".into(), json!(now() + left)),
            ("pulled".into(), json!(0)),
            ("claims".into(), json!(0)),
        ]));
    }
    let built = match build().await {
        Ok(built) => built,
        Err(e) => {
            flight.withdraw();
            return Start::NoExtractor(e);
        }
    };
    let base_url = built.0.as_compat().map(|c| c.base_url.clone());
    *state.last_dream_extractor.lock().expect("extractor record") =
        Some(json!({"which": built.1, "base_url": base_url, "at": now()}));
    Start::Flying(flight, built, base_url)
}

/// `dream_run_auto` (`service_dream.py:2922-2951`). `config` is the snapshot
/// the caller takes as the dream starts: the whole dream runs on it, so a
/// save counts from the next one.
pub async fn run_auto(
    svc: &Arc<Service>,
    config: Arc<Config>,
    ready: Arc<Ready>,
    caller: Caller,
    writer: String,
    limit: Option<i64>,
    trigger: Trigger,
) -> Result<Value, ToolError> {
    let cfg = &config.dream;
    // Counted until the pass is recorded, so no probe closes the stall
    // under a pass whose record may be a failure.
    let in_flight = InFlight::begin(&ready.dream_run.stall);
    let build = || super::extractor::build_extractor_with_fallback(cfg);
    let (flight, (extractor, which, probe), base_url) = match pre_flight(
        &ready.dream_run,
        cfg,
        trigger,
        super::extractor::unbuildable(cfg),
        build,
    )
    .await
    {
        Start::Flying(flight, built, base_url) => (flight, built, base_url),
        Start::NoExtractor(e) => {
            in_flight.record(|tracker| record_missing_now(tracker, svc, cfg));
            super::ticks::stall_notify(svc, cfg, &ready).await;
            return Ok(json!({"error": e, "pulled": 0, "claims": 0}));
        }
        Start::Refused(reply) => {
            // Not a pass: the tracker records nothing for a skip
            // (`record_role_at`), so only the count ends, as before.
            drop(in_flight);
            super::ticks::stall_notify(svc, cfg, &ready).await;
            return Ok(Value::Object(reply));
        }
    };
    // The flight is finished inside, so it is free again before the record.
    let mut result = dream_run(
        svc, &config, &ready, &caller, &writer, &extractor, limit, flight,
    )
    .await?;
    result.insert("extractor".into(), json!(which));
    if extractor.as_compat().is_none() {
        in_flight.record(|tracker| record_missing_now(tracker, svc, cfg));
        super::ticks::stall_notify(svc, cfg, &ready).await;
        return Ok(Value::Object(result));
    }
    // No auto-mode probe ran (primary mode, or no fallback): a sign-in
    // failure asks the shim's /health once for who to sign in.
    let probe = match probe {
        None if which == "primary" => super::extractor::signed_out_probe(cfg, &result).await,
        other => other,
    };
    let settings = super::extractor::stall_settings(cfg, &super::extractor::process_env);
    in_flight.record(|tracker| {
        record_auto_pass(
            tracker,
            settings,
            &result,
            which,
            probe.as_ref(),
            base_url.as_deref(),
        )
    });
    super::ticks::stall_notify(svc, cfg, &ready).await;
    Ok(Value::Object(result))
}

/// Records one `run_auto` pass in the tracker: with `extractor_mode`
/// `fallback` only the fallback is dialled, so the record is about it
/// alone and names its settings.
pub(super) fn record_auto_pass(
    tracker: &mut StallTracker,
    settings: StallSettings,
    result: &Map<String, Value>,
    which: &str,
    probe: Option<&PrimaryProbe>,
    base_url: Option<&str>,
) {
    tracker.record_role_at(
        result,
        !settings.fallback_only && which == "fallback",
        probe,
        base_url,
        settings,
        now(),
    );
}

/// [`record_missing`], unless the settings changed while the dream ran. The
/// save publishes them before it takes the tracker's lock, so one of the two
/// sees the other.
fn record_missing_now(tracker: &mut StallTracker, svc: &Service, cfg: &DreamConfig) {
    if svc.dreams_by(cfg) {
        record_missing(tracker, cfg);
    }
}

/// Records settings that leave dreams no model. Every later dream would meet
/// the same, so the first one opens the stall. Where nobody set an extractor
/// up nothing failed, and nothing is recorded.
fn record_missing(tracker: &mut StallTracker, cfg: &DreamConfig) {
    let endpoints = super::extractor::resolve_endpoints(cfg);
    let Some(cause) = endpoints.missing().filter(|_| !endpoints.unset()) else {
        return;
    };
    let failed = Map::from_iter([
        ("extractor_failed".into(), json!(true)),
        (
            "extractor_error".into(),
            json!({"cause": cause, "error": "a setting is missing"}),
        ),
    ]);
    let settings = super::extractor::stall_settings(cfg, &super::extractor::process_env);
    record_auto_pass(tracker, settings, &failed, "primary", None, None);
}

/// `dream_run` (`service_dream.py:1491-1508`): the pass under the single
/// flight `pre_flight` took, which it consumes, so no pass runs without it or
/// takes it twice. The guard's drop clears the record however the pass ends
/// (`dream::flight`).
#[allow(clippy::too_many_arguments)]
async fn dream_run(
    svc: &Arc<Service>,
    config: &Config,
    ready: &Arc<Ready>,
    caller: &Caller,
    writer: &str,
    extractor: &Extractor,
    limit: Option<i64>,
    flight: Flight<'_>,
) -> Result<Map<String, Value>, ToolError> {
    let result = run_locked(
        svc, config, ready, caller, writer, extractor, limit, &flight,
    )
    .await;
    flight.finish(&result);
    result
}

/// `_dream_run_locked` (`service_dream.py:1510-2394`).
#[allow(clippy::too_many_arguments)]
async fn run_locked(
    svc: &Arc<Service>,
    config: &Config,
    ready: &Arc<Ready>,
    caller: &Caller,
    writer: &str,
    extractor: &Extractor,
    limit: Option<i64>,
    flight: &Flight<'_>,
) -> Result<Map<String, Value>, ToolError> {
    let cfg = &config.dream;
    // Without a model to read them no memory is taken. The empty pull still
    // runs the follow-up work that needs none.
    let cap = match extractor {
        Extractor::Compat(_) => limit.unwrap_or(cfg.max_batch),
        Extractor::NoOp => 0,
    };
    let pulled = {
        let _ws = ready.write.lock().await;
        super::service::pull(ready, cfg, cap).await?
    };
    if let Some(error) = pulled.get("error") {
        let mut m = Map::new();
        m.insert("pulled".into(), json!(0));
        m.insert("claims".into(), json!(0));
        m.insert("error".into(), error.clone());
        m.insert(
            "detail".into(),
            pulled.get("detail").cloned().unwrap_or(json!("")),
        );
        return Ok(m);
    }
    let entries = parse_entries(&pulled);
    flight.advance(|p| {
        p.pulled = Some(entries.len() as u64);
        p.phase = if entries.is_empty() {
            "follow_up"
        } else {
            "extract"
        };
    });
    if entries.is_empty() {
        // No new memories, but pending signals and closed sessions may
        // still wait: the stages run regardless, in Python's order.
        let outcome_inference = super::stages::infer_outcomes_stage(svc, ready, extractor).await?;
        let digests = super::stages::generate_digests_stage(svc, cfg, ready, extractor).await?;
        let lessons = super::lessons::synthesize_lessons(
            svc,
            &config.memory,
            ready,
            caller,
            writer,
            extractor,
        )
        .await?;
        let graph_insight = crate::graph_insight::safe_refresh(svc, ready).await;
        let retyped = super::relations::retype_quarantined_links(
            svc,
            ready,
            extractor,
            cfg.retype_quarantined_max,
        )
        .await?;
        let mut m = Map::new();
        for k in [
            "pulled",
            "claims",
            "inserted",
            "confirmed",
            "contested",
            "superseded",
            "relations",
            "literal_flagged",
            "literal_dropped",
            "quarantine_parked",
            "quarantine_held",
            "quarantine_promoted",
            "events_inserted",
            "events_duplicate",
        ] {
            m.insert(k.into(), json!(0));
        }
        m.insert("events_pass_failed".into(), json!(false));
        m.insert("constraint_verbatim".into(), json!(0));
        m.insert("constraint_misses".into(), json!([]));
        m.insert("cursor".into(), pulled["cursor"].clone());
        m.insert("lessons".into(), lessons);
        m.insert("outcome_inference".into(), outcome_inference);
        m.insert("digests".into(), digests);
        m.insert("graph_insight".into(), graph_insight);
        m.insert("retyped".into(), retyped);
        if let (Extractor::NoOp, Some(line)) = (extractor, super::extractor::missing_line(cfg)) {
            let error = format!("no dream can run, and no memory was taken: {line}");
            m.insert("error".into(), json!(error));
            // Elsewhere this follows each commit, and here none will come.
            let sources = super::relations::graph_backfill_sources(svc, ready).await?;
            m.insert("sources_attributed".into(), json!(sources));
        }
        return Ok(m);
    }
    let kf_n = usize::try_from(cfg.known_facts_window.max(0)).unwrap_or(0);
    let km_n = usize::try_from(cfg.known_members_window.max(0)).unwrap_or(0);
    let texts: Vec<String> = entries.iter().map(|e| e.text.clone()).collect();
    let batch_text = texts.join("\n");
    let batch_has_date = gates::date_like_re().is_match(&batch_text);
    let batch_key: Vec<i64> = entries.iter().map(|e| e.db_id.unwrap_or(-1)).collect();
    let mut pass = Pass {
        svc,
        ready,
        cfg,
        caller,
        writer,
        entries,
        batch_text,
        batch_has_date,
        run_id: None,
        c: Counts::new(),
        constraint_idx: Vec::new(),
    };
    let kf = |k: &Vec<Fact>| (!k.is_empty()).then(|| k.clone());
    if let Some(i) = ready.dream_run.ask_alone(cfg, extractor, &batch_key) {
        let (ids, one) = (&batch_key[i..=i], &texts[i..=i]);
        let (v, facts, slots) = hints(ready, one, kf_n, km_n).await;
        let answer = extractor
            .extract(one, &v, kf(&facts).as_deref(), &slots)
            .await;
        match answer {
            // Its facts come with the whole batch's.
            Ok(_) => ready.dream_run.read(cfg, extractor, ids),
            Err(e) => {
                let fault = ready.dream_run.blame(cfg, extractor, &e, ids);
                return Ok(pass.hold_extraction(&e, fault));
            }
        }
    }
    let (vocab, known_facts, members) = hints(ready, &texts, kf_n, km_n).await;
    let mut isolation_error: Option<Failure> = None;
    let mut quarantined_ids = Vec::new();
    let mut pairs: Vec<Pair> = Vec::new();
    match extractor
        .extract(&texts, &vocab, kf(&known_facts).as_deref(), &members)
        .await
    {
        Ok(mut extracted) => {
            for item in &mut extracted {
                if let Extracted::Claim(c) = item
                    && let Some((e, a)) = gates::unflatten_slot_key(&c.entity, &c.attribute, &vocab)
                {
                    c.entity = e;
                    c.attribute = a;
                }
            }
            let n = pass.entries.len();
            for item in extracted {
                let source = match &item {
                    Extracted::Claim(c) => c.source,
                    Extracted::Event(e) => e.source,
                };
                let src = match source.filter(|&i| i < n) {
                    Some(i) => Some(i),
                    None if n == 1 => Some(0),
                    None => None,
                };
                let src_id = src.and_then(|i| pass.entries[i].db_id);
                pairs.push(Pair { item, src_id, src });
            }
            flight.advance(|p| p.extracted = n as u64);
            ready.dream_run.read(cfg, extractor, &batch_key);
            ready
                .dream_run
                .batch_failures
                .lock()
                .expect("batch failures")
                .remove(&batch_key);
        }
        Err(failure) => {
            let fault = ready.dream_run.blame(cfg, extractor, &failure, &batch_key);
            let single = pass.entries.len() == 1;
            let fails = {
                let mut map = ready
                    .dream_run
                    .batch_failures
                    .lock()
                    .expect("batch failures");
                if fault == Fault::Service || (single && fault != Fault::Input) {
                    // Never spend a service failure as a strike against a note.
                    map.remove(&batch_key);
                    0
                } else {
                    let n = map.entry(batch_key.clone()).or_default();
                    *n = n.saturating_add(1);
                    *n
                }
            };
            if fails < MAX_BATCH_FAILURES {
                return Ok(pass.hold_extraction(&failure, fault));
            }
            if single {
                // This was already the third isolated failure on this input.
                quarantined_ids.push(pass.entries[0].db_id);
                isolation_error = Some(classify(&failure));
                flight.advance(|p| p.extracted = 1);
            } else {
                flight.advance(|p| p.phase = "extract_each");
                let mut succeeded = false;
                let mut hold = (failure, fault);
                for (i, entry) in pass.entries.iter().enumerate() {
                    let one = std::slice::from_ref(&entry.text);
                    let (v, facts, slots) = hints(ready, one, kf_n, km_n).await;
                    let answer = extractor
                        .extract(one, &v, kf(&facts).as_deref(), &slots)
                        .await;
                    flight.advance(|p| p.extracted += 1);
                    match answer {
                        Ok(claims) => {
                            succeeded = true;
                            ready.dream_run.read(cfg, extractor, &batch_key[i..=i]);
                            pairs.extend(claims.into_iter().map(|item| Pair {
                                item,
                                src_id: entry.db_id,
                                src: Some(i),
                            }));
                        }
                        Err(e) => {
                            // Any number of notes can trigger an unexplained
                            // 400 or 500 before the first readable one.
                            match e.fault() {
                                Fault::Service => {
                                    return Ok(pass.hold_extraction(&e, Fault::Service));
                                }
                                // If no note works, keep the service pause even
                                // if the original batch was simply too long.
                                Fault::Ambiguous | Fault::Unreadable => {
                                    hold = (e, Fault::Ambiguous);
                                }
                                Fault::Input => {}
                            }
                            quarantined_ids.push(entry.db_id);
                        }
                    }
                }
                if !succeeded {
                    return Ok(pass.hold_extraction(&hold.0, hold.1));
                }
            }
            pass.c.quarantined = quarantined_ids.len();
            ready
                .dream_run
                .batch_failures
                .lock()
                .expect("batch failures")
                .remove(&batch_key);
        }
    }
    ready.dream_run.clear_pause();

    pass.constraint_idx = (0..pass.entries.len())
        .filter(|&i| pass.entries[i].distortion.as_deref() == Some("constraint"))
        .collect();
    if !pass.constraint_idx.is_empty() {
        pass.apply_constraint_carrier(&mut pairs).await;
    }
    let known: std::collections::HashSet<String> = ready
        .cortex
        .snapshot()
        .retrievable_records()
        .map(|r| r.key().0.clone())
        .collect();
    let mut new_entities: Vec<(String, String)> = Vec::new();
    let chronicle_on = cfg.chronicle;
    let actionable = pairs
        .iter()
        .any(|p| !matches!(p.item, Extracted::Event(_)) || chronicle_on);
    if !pairs.is_empty() && actionable {
        let cursor_before = ready.cortex.snapshot().dream_cursor;
        let pulled_n = i32::try_from(pass.entries.len()).unwrap_or(i32::MAX);
        pass.run_id =
            Some(start_run(ready, cursor_before, pulled_n, &extractor_label(extractor)).await?);
    }

    let points = super::flight::finish_points(pairs.iter().map(|p| p.src), pass.entries.len());
    let claim_pairs = pairs
        .iter()
        .filter(|p| matches!(p.item, Extracted::Claim(_)))
        .count() as u64;
    flight.advance(|p| {
        p.phase = "write";
        p.claims = claim_pairs;
        p.done = super::flight::done_after(&points, 0);
    });
    let body: Result<Vec<Value>, ToolError> = async {
        for (k, p) in pairs.iter().enumerate() {
            match &p.item {
                Extracted::Event(ev) => {
                    if chronicle_on {
                        let done = pass.write_event(ev, p.src_id).await;
                        pass.kept(done, p.src_id)?;
                    }
                }
                Extracted::Claim(c) => {
                    let done = pass
                        .claim(c, p.src_id, p.src, &known, &mut new_entities)
                        .await;
                    pass.kept(done, p.src_id)?;
                }
            }
            let is_claim = matches!(p.item, Extracted::Claim(_));
            flight.advance(|pr| {
                pr.done = super::flight::done_after(&points, k + 1);
                if is_claim {
                    pr.claims_done += 1;
                }
            });
        }
        if chronicle_on && let Some(compat) = extractor.as_compat() {
            flight.advance(|pr| pr.phase = "events");
            let items = match compat.extract_events(&texts).await {
                Ok(items) => items,
                Err(e) => {
                    eprintln!("dream: events pass failed ({e:?}); events skipped this cycle");
                    pass.c.events_pass_failed = true;
                    Vec::new()
                }
            };
            let n = pass.entries.len();
            for ev in items {
                let ev_src = match ev.source.filter(|&i| i < n) {
                    Some(i) => pass.entries[i].db_id,
                    None if n == 1 => pass.entries[0].db_id,
                    None => None,
                };
                let done = pass.write_event(&ev, ev_src).await;
                pass.kept(done, ev_src)?;
            }
        }
        let misses: Vec<Value> = pass
            .constraint_idx
            .iter()
            .filter(|i| !pass.c.carried.contains(i))
            .map(|&i| {
                let e = &pass.entries[i];
                json!({"entry_id": e.db_id, "text": e.text})
            })
            .collect();
        Ok(misses)
    }
    .await;
    let constraint_misses = match body {
        Ok(m) => m,
        Err(e) => {
            eprintln!("dream claim write failed ({e:?}); cursor NOT advanced");
            pass.finish_run("failed", None).await;
            let ids: Vec<i64> = pass.entries.iter().filter_map(|e| e.db_id).collect();
            reflush_stale(ready, &ids).await;
            return Ok(pass.held("write", None));
        }
    };

    let token = pulled["commit_token"].as_str().unwrap_or("").to_string();
    flight.advance(|p| p.phase = "commit");
    if crate::mutants::active("mcp-dream-run-stamp-before-commit") {
        let before = ready.cortex.snapshot().dream_cursor;
        pass.finish_run("committed", Some(before)).await;
    }
    // SessionEnd discards the reply and even a committed acknowledgement
    // can lose its answer. Name candidates before sending it, without
    // claiming that the cursor passed them.
    if !quarantined_ids.is_empty() {
        eprintln!(
            "dream: quarantine candidate memory IDs {} awaiting acknowledgement",
            json!(quarantined_ids)
        );
    }
    let ack = {
        let _ws = ready.write.lock().await;
        super::service::commit(ready, cfg, &svc.persist_errors, &token).await?
    };
    if let Some(error) = ack.get("error") {
        pass.finish_run("failed", None).await;
        let c = &pass.c;
        let display = {
            let _ws = ready.write.lock().await;
            ready.dream.lock().await.display_cursor_value()
        };
        let mut m = Map::new();
        m.insert("pulled".into(), json!(pass.entries.len()));
        m.insert("claims".into(), json!(c.claims()));
        for (k, v) in &c.tally {
            m.insert(k.clone(), v.clone());
        }
        m.insert("cursor".into(), json!(display));
        m.insert("acknowledgement_failed".into(), json!(true));
        m.insert("error".into(), error.clone());
        m.insert(
            "detail".into(),
            ack.get("detail").cloned().unwrap_or(json!("")),
        );
        m.insert("relations".into(), json!(0));
        m.insert("traces".into(), json!(c.traces));
        counters_tail(&mut m, c, false);
        return Ok(m);
    }
    let newest = ack.get("dream_cursor").cloned().unwrap_or(Value::Null);
    flight.advance(|p| p.phase = "follow_up");
    if !crate::mutants::active("mcp-dream-run-stamp-before-commit") {
        pass.finish_run("committed", newest.as_f64()).await;
    }
    let batch_sources: Vec<String> = pass
        .entries
        .iter()
        .filter_map(|e| e.source.clone().filter(|s| !s.is_empty()))
        .collect();
    let relations_n = super::relations::extract_relations(
        svc,
        cfg,
        ready,
        extractor,
        &texts,
        &batch_sources,
        &pass.entries,
    )
    .await;
    let alias_candidates =
        super::relations::propose_alias_candidates(cfg, ready, &new_entities, &known).await;
    let outcome_inference = super::stages::infer_outcomes_stage(svc, ready, extractor).await?;
    let lessons =
        super::lessons::synthesize_lessons(svc, &config.memory, ready, caller, writer, extractor)
            .await?;
    let tally = |k: &str| lessons.get(k).and_then(Value::as_i64).unwrap_or(0);
    if let Some(id) = pass.run_id
        && let Err(e) = update_run_tallies(
            ready,
            id,
            json!({"lesson_signals": tally("signals"), "lessons_written": tally("lessons"),
                   "lessons_deduped": tally("deduped")}),
        )
        .await
    {
        eprintln!("dream: lesson-tally update failed ({e:?})");
    }
    let graph_insight = crate::graph_insight::safe_refresh(svc, ready).await;
    let sources_attributed = super::relations::graph_backfill_sources(svc, ready).await?;
    let retyped = super::relations::retype_quarantined_links(
        svc,
        ready,
        extractor,
        cfg.retype_quarantined_max,
    )
    .await?;
    let c = &pass.c;
    let mut m = Map::new();
    m.insert("pulled".into(), json!(pass.entries.len()));
    m.insert("claims".into(), json!(c.claims()));
    m.insert("cursor".into(), newest);
    m.insert("relations".into(), json!(relations_n));
    for (k, v) in &c.tally {
        m.insert(k.clone(), v.clone());
    }
    m.insert("alias_candidates".into(), json!(alias_candidates));
    m.insert(
        "digests".into(),
        json!({"scanned": 0, "written": 0, "skipped": "claims-branch"}),
    );
    m.insert("lessons".into(), lessons);
    m.insert("outcome_inference".into(), outcome_inference);
    m.insert("graph_insight".into(), graph_insight);
    counters_tail(&mut m, c, true);
    m.insert("constraint_verbatim".into(), json!(c.carried.len()));
    m.insert("constraint_misses".into(), Value::Array(constraint_misses));
    m.insert("traces".into(), json!(c.traces));
    m.insert("sources_attributed".into(), json!(sources_attributed));
    m.insert("quarantined".into(), json!(c.quarantined));
    if !quarantined_ids.is_empty() {
        m.insert("quarantined_ids".into(), json!(quarantined_ids));
    }
    m.insert("retyped".into(), retyped);
    if let Some(failure) = isolation_error {
        m.insert("extractor_error".into(), failure.json());
    }
    Ok(m)
}

/// `literal_exempt_confirmed` and `member_added_with_contained`, each only
/// when not 0, as an action count appears only when that action happened.
fn rust_only_counts(m: &mut Map<String, Value>, c: &Counts) {
    for (key, n) in [
        ("literal_exempt_confirmed", c.literal_exempt_confirmed),
        ("member_added_with_contained", c.added_with_contained),
    ] {
        if n > 0 {
            m.insert(key.into(), json!(n));
        }
    }
    if !c.not_stored.is_empty() {
        m.insert("claims_not_stored".into(), json!(c.not_stored.len()));
        m.insert("not_stored".into(), json!(c.not_stored));
    }
}

/// The gate and event counters, in the result's order (insert keeps a key
/// the tally already placed where it is, as a Python dict literal does).
fn counters_tail(m: &mut Map<String, Value>, c: &Counts, _committed: bool) {
    m.insert("literal_flagged".into(), json!(c.literal_flagged));
    m.insert("literal_dropped".into(), json!(c.literal_dropped));
    rust_only_counts(m, c);
    m.insert("span_flagged".into(), json!(c.span_flagged));
    m.insert("span_parked".into(), json!(c.span_parked));
    m.insert("quarantine_parked".into(), json!(c.qt_parked));
    m.insert("quarantine_held".into(), json!(c.qt_held));
    m.insert("quarantine_promoted".into(), json!(c.qt_promoted));
    m.insert("events_inserted".into(), json!(c.events_inserted));
    m.insert("events_duplicate".into(), json!(c.events_duplicate));
    m.insert("events_pass_failed".into(), json!(c.events_pass_failed));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dream's extraction hints and slot resolution never see a
    /// session's handoff; a "session"-named ordinary fact stays in them.
    #[test]
    fn dream_inputs_skip_handoff_slots() {
        use crate::stores::cortex::tests::{axis, rec, store};
        let mut h = rec(
            "session:0123456789abcdef0123456789abcdef",
            "handoff",
            "doing X",
        );
        h.slot_embedding = Some(axis(1, 1.0).into());
        let mut near = rec("session hook", "port", "8080");
        near.slot_embedding = Some(axis(1, 0.9).into());
        let s = store(vec![h, near]);
        assert_eq!(vocab_alpha(&s, 10), ["session-hook.port"]);
        let q = axis(1, 1.0);
        assert_eq!(vocab_ranked(&s, &q, 10), ["session-hook.port"]);
        let facts = facts_ranked(&s, &q, 10);
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].0, "session hook");
        assert_eq!(
            resolve_slot(&s, &q, 0.5),
            Some(("session hook".to_string(), "port".to_string()))
        );
    }

    #[test]
    fn stall_opens_on_the_second_failure_and_closes_on_success() {
        let mut t = StallTracker::default();
        let held = json!({"pulled": 2, "extractor_failed": true, "hold_phase": "extract",
                          "extractor_error": {"reason": "extractor_error", "error": "HTTP 500"}});
        t.record(held.as_object().unwrap(), false, None, None);
        assert_eq!(t.snapshot(), (Value::Null, Value::Null));
        t.record(held.as_object().unwrap(), false, None, None);
        let (stall, _) = t.snapshot();
        let keys: Vec<&String> = stall.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "since",
                "reason",
                "consecutive_failures",
                "last_error",
                "last_success_at"
            ]
        );
        assert_eq!(stall["consecutive_failures"], json!(2));
        assert_eq!(stall["last_error"], json!("HTTP 500"));
        let write = json!({"pulled": 2, "extractor_failed": true, "hold_phase": "write"});
        t.record(write.as_object().unwrap(), false, None, None);
        assert_eq!(t.snapshot().0["consecutive_failures"], json!(2));
        let ok = json!({"pulled": 2, "quarantined": 1});
        t.record(ok.as_object().unwrap(), false, None, None);
        let (stall, last) = t.snapshot();
        assert!(stall.is_null());
        assert!(last["recovered_at"].is_number());
        let skipped = json!({"skipped": "dream_in_progress", "pulled": 0});
        t.record(skipped.as_object().unwrap(), false, None, None);
        let all_quarantined = json!({"pulled": 1, "quarantined": 1});
        t.record(all_quarantined.as_object().unwrap(), false, None, None);
        assert_eq!(t.failures, 1);
        assert_eq!(
            t.last_error.as_deref(),
            Some("every pulled memory failed extraction")
        );
    }
    fn probe(cause: &str, provider: Option<&str>) -> PrimaryProbe {
        PrimaryProbe {
            reason: if provider.is_some() {
                "login_expired"
            } else {
                "extractor_error"
            }
            .into(),
            cause: cause.into(),
            error: "/health HTTP 503 (cli_error)".into(),
            detail: Some("claude -p rc=1: boom".into()),
            url: Some("http://host.docker.internal:8082/v1".into()),
            fallback_resolves: true,
            provider: provider.map(String::from),
            shim_user: provider.map(|_| "root".to_string()),
            shim_host: None,
        }
    }

    /// The record names the cause where the failure was classified, the
    /// endpoint as the daemon dialled it (no userinfo or query), and drops
    /// all of it once a dream succeeds or another failure names another.
    #[test]
    fn the_stall_record_carries_the_cause_it_was_given() {
        let mut t = StallTracker::default();
        let served = json!({"pulled": 1});
        let p = probe("cli_error", None);
        t.record(served.as_object().unwrap(), true, Some(&p), None);
        t.record(served.as_object().unwrap(), true, Some(&p), None);
        let stall = t.snapshot().0;
        assert_eq!(stall["cause"], json!("cli_error"));
        assert_eq!(
            stall["endpoint"],
            json!("http://host.docker.internal:8082/v1")
        );
        assert_eq!(stall["upstream_said"], json!("claude -p rc=1: boom"));
        // A hard failure of the extract call replaces all three.
        let held = json!({"pulled": 1, "extractor_failed": true, "hold_phase": "extract",
            "extractor_error": {"reason": "extractor_error", "error": "HTTP 404",
                "cause": "model_not_served", "model": "qwen-27b"}});
        t.record(
            held.as_object().unwrap(),
            false,
            None,
            Some("http://user:pw@10.0.0.5:8082/v1?key=sk-x"),
        );
        let stall = t.snapshot().0;
        assert_eq!(stall["cause"], json!("model_not_served"));
        assert_eq!(stall["model"], json!("qwen-27b"));
        assert_eq!(stall["endpoint"], json!("http://10.0.0.5:8082/v1"));
        assert!(stall.get("upstream_said").is_none(), "{stall}");
        // A shim that named the signed-out CLI makes that the cause.
        let refused = json!({"pulled": 1, "extractor_failed": true, "hold_phase": "extract",
            "extractor_error": {"reason": "login_expired", "error": "HTTP 500",
                "cause": "auth_refused"}});
        let signed_out = probe("signed_out", Some("claude"));
        t.record(
            refused.as_object().unwrap(),
            false,
            Some(&signed_out),
            Some("http://x/v1"),
        );
        let stall = t.snapshot().0;
        assert_eq!(stall["cause"], json!("signed_out"));
        assert_eq!(stall["provider"], json!("claude"));
        assert_eq!(
            stall["endpoint"],
            json!("http://host.docker.internal:8082/v1")
        );
        let ok = json!({"pulled": 1});
        t.record(ok.as_object().unwrap(), false, None, Some("http://x/v1"));
        let last = t.snapshot().1;
        assert_eq!(
            last["cause"],
            json!("signed_out"),
            "the closed record keeps its cause"
        );
        assert!(t.cause.is_none() && t.endpoint.is_none() && t.detail.is_none());
    }

    /// A shorter interval saved while a backlog is due (3600 s, then 30 s
    /// two minutes later) must not turn the time already waited into a
    /// stall: `wait_anew` starts the count again. Without it the rule opens
    /// one at once, before a single sweep of the new length.
    #[test]
    fn a_new_interval_does_not_turn_the_old_wait_into_a_stall() {
        for anew in [false, true] {
            let mut t = StallTracker::default();
            t.set_sweep_interval(3600.0);
            t.check_overdue_at(10, 1, true, 3600.0, 0.0);
            if anew {
                t.wait_anew(30.0);
            }
            t.check_overdue_at(10, 1, true, 30.0, 120.0);
            assert_eq!(t.snapshot().0.is_object(), !anew);
            // The rule still holds under the new interval.
            t.check_overdue_at(10, 1, true, 30.0, 220.0);
            assert!(t.snapshot().0.is_object());
        }
    }

    /// A status that began before the interval was raised from 30 s to 3600 s
    /// ends after a new one started the new wait: it neither opens a stall by
    /// the old interval nor clears the new wait.
    #[test]
    fn a_status_from_before_a_new_interval_does_not_touch_the_new_wait() {
        let mut t = StallTracker::default();
        t.wait_anew(3600.0);
        t.check_overdue_at(10, 1, true, 3600.0, 0.0);
        t.check_overdue_at(10, 1, true, 30.0, 200.0);
        assert!(t.snapshot().0.is_null(), "judged by the old interval");
        t.check_overdue_at(0, 1, false, 30.0, 300.0);
        t.check_overdue_at(10, 1, true, 3600.0, 3.0 * 3600.0 + 1.0);
        assert!(t.snapshot().0.is_object(), "the new wait began at 0");
    }

    /// The status asks with its own interval, not with the one the last tick
    /// left: raised from 30 s to 3600 s, 200 s without a dream is no stall.
    #[test]
    fn the_status_uses_its_own_interval_for_the_overdue_rule() {
        let mut t = StallTracker::default();
        t.set_sweep_interval(30.0);
        t.check_overdue_at(10, 1, true, 30.0, 0.0);
        let t = Mutex::new(t);
        let open = |interval: f64, now: f64| {
            let due = (10, 1, true, interval);
            let view = StallTracker::status_view_at(&t, None, None, 0.0, || false, due, now);
            view.0.is_object()
        };
        assert!(!open(3600.0, 200.0));
        assert!(open(30.0, 200.0));
        // Before the first tick no sweep is known to run: no rule.
        let mut fresh = StallTracker::default();
        fresh.check_overdue_at(10, 1, true, 30.0, 0.0);
        let fresh = Mutex::new(fresh);
        let due = (10, 1, true, 30.0);
        let view = StallTracker::status_view_at(&fresh, None, None, 0.0, || false, due, 200.0);
        assert!(view.0.is_null());
    }

    /// The overdue rule names no cause it did not see: `overdue` only when
    /// no failure recorded one.
    #[test]
    fn the_overdue_rule_says_it_does_not_know_the_cause() {
        let mut t = StallTracker::default();
        t.check_overdue_at(10, 1, true, 60.0, 0.0);
        t.check_overdue_at(10, 1, true, 60.0, 200.0);
        let stall = t.snapshot().0;
        assert_eq!(stall["cause"], json!("overdue"));
        assert!(
            crate::dream::stall_text::stall_line(stall.as_object(), None)
                .contains("(overdue): no dream has succeeded"),
            "{stall}"
        );
        let mut t = StallTracker::default();
        let held = json!({"pulled": 1, "extractor_failed": true, "hold_phase": "extract",
            "extractor_error": {"reason": "extractor_unreachable", "error": "timed out",
                "cause": "timeout"}});
        t.record_at(held.as_object().unwrap(), false, None, None, 0.0);
        t.check_overdue_at(10, 1, true, 60.0, 0.0);
        t.check_overdue_at(10, 1, true, 60.0, 200.0);
        assert_eq!(t.snapshot().0["cause"], json!("timeout"));
    }
}

#[cfg(test)]
#[path = "stall_tests.rs"]
mod stall_tests;

#[cfg(test)]
#[path = "stall_probe_tests.rs"]
mod stall_probe_tests;

#[cfg(test)]
#[path = "preimage_tests.rs"]
pub(super) mod preimage_tests;

#[cfg(test)]
#[path = "members_hint_tests.rs"]
mod members_hint_tests;

#[cfg(test)]
#[path = "preflight_tests.rs"]
mod preflight_tests;
