//! `GET /health` (spec section H, `daemon.py:231-409`).

use crate::config::{BuildStamp, DreamConfig};
use crate::service::Service;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;

/// `SCHEMA_META_VERSION` (`storage/schema.py:20`).
pub const SCHEMA: i64 = crate::storage::schema::SCHEMA_META_VERSION;
const NEAR_LIMIT_FRACTION: f64 = 0.90;
const HOOK_SCRIPTS: [&str; 9] = [
    "lifecycle.ps1",
    "session-start.sh",
    "user-prompt-submit.sh",
    "coordination-start.sh",
    "coordination-prompt.sh",
    "session-end.sh",
    "stop-wake.sh",
    "subagent-board-guard.sh",
    "subagent-board.sh",
];

/// Python `round(x, 4)` (correctly rounded, half-even on the exact binary value).
pub fn round4(x: f64) -> f64 {
    format!("{x:.4}").parse().unwrap_or(x)
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .map(|s| s.trim().to_string())
}

fn int(text: Option<&str>) -> Option<i64> {
    text?.trim().parse().ok()
}

fn keyed_ints(text: Option<&str>) -> Vec<(String, i64)> {
    let mut out: Vec<(String, i64)> = Vec::new();
    for line in text.unwrap_or("").lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        if let Some(v) = int(Some(value)) {
            out.retain(|(k, _)| k != key);
            out.push((key.to_string(), v));
        }
    }
    out
}

fn lookup(kv: &[(String, i64)], key: &str) -> Option<i64> {
    kv.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
}

/// `utils/memory_headroom.read_memory_headroom`.
pub fn memory_headroom(cgroup_root: &Path, proc_self: &Path) -> Value {
    let mut rss = Map::new();
    if let Some(status) = read_trimmed(&proc_self.join("status")) {
        for line in status.lines() {
            let (key, rest) = line.split_once(':').unwrap_or((line, ""));
            let name = match key {
                "VmRSS" => "rss_bytes",
                "VmHWM" => "rss_peak_bytes",
                _ => continue,
            };
            if let Some(kb) = int(rest.split_whitespace().next()) {
                rss.insert(name.into(), json!(kb * 1024));
            }
        }
    }
    let mut dir = None;
    if let Some(cg) = read_trimmed(&proc_self.join("cgroup")) {
        for line in cg.lines() {
            if let Some(p) = line.strip_prefix("0::") {
                let nested = cgroup_root.join(p.trim().trim_start_matches('/'));
                if nested.join("memory.current").exists() {
                    dir = Some(nested);
                    break;
                }
            }
        }
    }
    if dir.is_none() && cgroup_root.join("memory.current").exists() {
        dir = Some(cgroup_root.to_path_buf());
    }
    let current = dir
        .as_ref()
        .and_then(|d| int(read_trimmed(&d.join("memory.current")).as_deref()));
    if let (Some(d), Some(current)) = (dir, current) {
        let limit = int(read_trimmed(&d.join("memory.max")).as_deref());
        let events = keyed_ints(read_trimmed(&d.join("memory.events")).as_deref());
        let stat = keyed_ints(read_trimmed(&d.join("memory.stat")).as_deref());
        let working_set = (current - lookup(&stat, "inactive_file").unwrap_or(0)).max(0);
        let fraction = limit
            .filter(|l| *l != 0)
            .map(|l| working_set as f64 / l as f64);
        let mut ev = Map::new();
        for k in ["max", "oom", "oom_kill"] {
            if let Some(v) = lookup(&events, k) {
                ev.insert(k.into(), json!(v));
            }
        }
        let mut out = Map::new();
        out.insert("source".into(), json!("cgroup"));
        out.insert("current_bytes".into(), json!(current));
        out.insert("working_set_bytes".into(), json!(working_set));
        out.insert("limit_bytes".into(), json!(limit));
        out.insert("used_fraction".into(), json!(fraction.map(round4)));
        out.insert(
            "near_limit".into(),
            json!(fraction.map(|f| f >= NEAR_LIMIT_FRACTION)),
        );
        out.insert("events".into(), Value::Object(ev));
        for key in ["anon", "file"] {
            if let Some(v) = lookup(&stat, key) {
                out.insert(format!("{key}_bytes"), json!(v));
            }
        }
        out.extend(rss);
        return Value::Object(out);
    }
    if !rss.is_empty() {
        let mut out = Map::new();
        out.insert("source".into(), json!("process"));
        out.insert("near_limit".into(), Value::Null);
        out.extend(rss);
        return Value::Object(out);
    }
    json!({"source": "unavailable"})
}

/// `plugin_hooks.daemon_hooks_digest` with an explicit plugin directory or
/// the plugin sources beside this native build's checkout.
pub fn hooks_digest(plugin_dir: Option<&Path>) -> Option<String> {
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin");
    let dir = plugin_dir.unwrap_or(&checkout);
    if !dir.join("hooks").join(HOOK_SCRIPTS[0]).is_file() {
        return None;
    }
    let mut digest = Sha256::new();
    for name in HOOK_SCRIPTS {
        let body = std::fs::read(dir.join("hooks").join(name)).ok()?;
        let mut normalized = Vec::with_capacity(body.len());
        let mut i = 0;
        while i < body.len() {
            if body[i] == b'\r' && body.get(i + 1) == Some(&b'\n') {
                i += 1;
                continue;
            }
            normalized.push(body[i]);
            i += 1;
        }
        digest.update(name.as_bytes());
        digest.update(b"\0");
        digest.update(&normalized);
        digest.update(b"\0");
    }
    Some(hex::encode(digest.finalize()))
}

/// `daemon._last_backup`.
pub fn last_backup(data_dir: &Path) -> Option<Value> {
    let raw = std::fs::read(data_dir.join("last-backup.json")).ok()?;
    let raw = raw.strip_prefix(b"\xef\xbb\xbf".as_slice()).unwrap_or(&raw);
    let record: Value = serde_json::from_slice(raw).ok()?;
    let at_value = record.as_object()?.get("created_at")?;
    // `str(record["created_at"])`: only a string can parse as the timestamp.
    let at = at_value.as_str()?;
    let created = strptime_backup(at)?;
    let age_s = (chrono::Utc::now().naive_utc() - created).num_microseconds()? as f64 / 1e6;
    let rotation = match record.get("rotation") {
        None => "unknown".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => py_str(other),
    };
    Some(json!({"at": at, "age_hours": round1(age_s / 3600.0), "rotation": rotation}))
}

/// `datetime.strptime(at, "%Y-%m-%dT%H:%M:%SZ")`: CPython's `_strptime`
/// field patterns (one-digit fields, a space-padded day) and its
/// case-insensitive literals; then a real-date check.
fn strptime_backup(at: &str) -> Option<chrono::NaiveDateTime> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\A(\d\d\d\d)-(1[0-2]|0[1-9]|[1-9])-(3[01]|[12]\d|0[1-9]|[1-9]| [1-9])T(2[0-3]|[0-1]\d|\d):([0-5]\d|\d):(6[0-1]|[0-5]\d|\d)Z\z",
        )
        .expect("valid pattern")
    });
    let c = re.captures(at)?;
    let n = |i: usize| c[i].trim().parse::<u32>().ok();
    let date = chrono::NaiveDate::from_ymd_opt(n(1)? as i32, n(2)?, n(3)?)?;
    date.and_hms_opt(n(4)?, n(5)?, n(6)?)
}

fn round1(x: f64) -> f64 {
    format!("{x:.1}").parse().unwrap_or(x)
}

/// `str(value)` for the JSON scalars a record can hold.
fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

fn build_json(b: &BuildStamp) -> Value {
    json!({"git_sha": b.git_sha, "dirty": b.dirty, "built_at": b.built_at, "source": b.source})
}

/// `CAPACITY_WARNING_FRACTION` (memory/cms.py:162).
const CAPACITY_WARNING_FRACTION: f64 = 0.8;
/// `_MEMORY_WARNING_INTERVAL_S` (daemon.py:34).
const MEMORY_WARNING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);

/// `cms.capacity_warning()`'s truth (cms.py:2805-2840): the last band holds
/// at least `CAPACITY_WARNING_FRACTION` of its `max_entries`. Only the last
/// band: an earlier one that fills demotes its evictee and loses nothing.
pub fn capacity_flag(last_band_size: usize, capacity: usize) -> bool {
    capacity > 0 && last_band_size as f64 / capacity as f64 >= CAPACITY_WARNING_FRACTION
}

/// `_extractor_status` (daemon.py:99-141): a configured extractor that live
/// dreams stopped reaching reads `"stalled"`; the fallback serving for the
/// primary is a warning, not a stall, so it stays `"configured"`.
pub fn extractor_status(
    enabled: bool,
    configured: bool,
    stall: Option<&Map<String, Value>>,
) -> &'static str {
    if !enabled {
        return "disabled";
    }
    if !configured {
        return "none";
    }
    match stall {
        Some(s) if s.get("reason").and_then(Value::as_str) != Some("served_by_fallback") => {
            "stalled"
        }
        _ => "configured",
    }
}

/// The `stall` sub-object (daemon.py:295-296): this probe is
/// unauthenticated, so the reason, the times, the cause code and the
/// stall line without its identifiers (no URL, OS user, host, error text or
/// upstream line), which doctor prints; never the error text itself.
pub fn stall_fields(stall: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for key in [
        "since",
        "reason",
        "consecutive_failures",
        "last_success_at",
        "cause",
    ] {
        out.insert(key.into(), stall.get(key).cloned().unwrap_or(Value::Null));
    }
    let line = crate::dream::stall_text::public_stall_line(Some(stall));
    out.insert(
        "line".into(),
        if line.is_empty() {
            Value::Null
        } else {
            json!(line)
        },
    );
    Value::Object(out)
}

/// `_dream_stall`: the open stall record, read without the service lock.
fn open_stall(svc: &Service, cfg: &DreamConfig) -> Option<Map<String, Value>> {
    let state = svc.dream_run();
    let mut record = state.stall.lock().ok()?.snapshot().0.as_object()?.clone();
    state.add_retry(cfg, &mut record);
    Some(record)
}

/// `_dream_tracking_error`'s code (the text before the first colon; the
/// detail can carry a DSN). Read without waiting: while a dream action holds
/// the tracking state, the last code read from the same ready service stands
/// in, and nothing when that read came from a ready service since replaced.
fn dream_tracking_error(svc: &Service, ready: Option<&crate::service::Ready>) -> Option<String> {
    let mut last = svc.health_tracking_code.lock().expect("tracking code lock");
    let Some(ready) = ready else {
        *last = None;
        return None;
    };
    let source = Arc::as_ptr(&ready.dream) as usize;
    if let Ok(tracking) = ready.dream.try_lock() {
        *last = Some((source, tracking.error_code().map(|(code, _)| code)));
    }
    match &*last {
        Some((from, code)) if *from == source => code.clone(),
        _ => None,
    }
}

/// `capacity_warning` from the ready service's resident bank.
fn capacity_warning(svc: &Service, ready: Option<&crate::service::Ready>) -> bool {
    let (Some(ready), Some(last)) = (ready, svc.config.memory.band_specs.last()) else {
        // As `dream_tracking_error`: no ready service, nothing to stand in.
        *svc.health_capacity.lock().expect("health capacity lock") = None;
        return false;
    };
    bank_capacity_warning(&ready.bank, last, &svc.health_capacity)
}

/// `/health` never waits on the bank: while a writer holds or is queued for
/// its lock (a store, a shadow refresh's patch waiting for a long search),
/// the last value read from this same bank is served, so the flag neither
/// stalls the probe nor flickers; with none yet, no warning. The cache holds
/// a `Weak`, so a replaced bank's allocation cannot be reused at the same
/// address and mistaken for the new bank.
fn bank_capacity_warning(
    bank: &std::sync::Arc<std::sync::RwLock<crate::bank::Bank>>,
    last: &crate::config::StartupBandSpec,
    cache: &std::sync::Mutex<Option<CapacityCache>>,
) -> bool {
    let Ok(guard) = bank.try_read() else {
        return match &*cache.lock().expect("health capacity lock") {
            Some((from, warned)) if std::sync::Weak::ptr_eq(from, &Arc::downgrade(bank)) => *warned,
            _ => false,
        };
    };
    let size = guard.entries.iter().filter(|e| e.band == last.name).count();
    let warned = capacity_flag(size, last.max_entries);
    *cache.lock().expect("health capacity lock") = Some((Arc::downgrade(bank), warned));
    warned
}

/// The last capacity flag `/health` read, and the bank it was read from.
pub(crate) type CapacityCache = (std::sync::Weak<std::sync::RwLock<crate::bank::Bank>>, bool);

/// `_warn_near_memory_limit`: at most once per `MEMORY_WARNING_INTERVAL`.
fn warn_near_memory_limit(memory: &Value) {
    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().expect("memory warning lock");
    if last.is_some_and(|at| at.elapsed() < MEMORY_WARNING_INTERVAL) {
        return;
    }
    *last = Some(std::time::Instant::now());
    let events = &memory["events"];
    let shown = |k: &str| {
        events
            .get(k)
            .map_or_else(|| "n/a".to_string(), |v| v.to_string())
    };
    eprintln!(
        "daemon memory is near its limit: working set {:.0}% of {} MiB (memory.events max={} \
         oom_kill={}). An OOM kill restarts the daemon; raise PSEUDOLIFE_DAEMON_MEM_LIMIT or \
         find the growth.",
        100.0 * memory["used_fraction"].as_f64().unwrap_or(0.0),
        memory["limit_bytes"].as_i64().unwrap_or(0) / (1 << 20),
        shown("max"),
        shown("oom_kill"),
    );
}

fn extractor(dream: &DreamConfig, stall: Option<&Map<String, Value>>) -> &'static str {
    let env = |k: &str| std::env::var(k).ok();
    let configured = dream.enabled && dream.extractor_configured(&env);
    extractor_status(dream.enabled, configured, stall)
}

/// `readiness.pending`: the unfinished startup stages, in `STAGES` order.
/// `init`: the stores are published and the clock reseeded (`startup`, its
/// flag read live). `principals`: the stored-principal view has completed a
/// read; loaded once stays loaded, as a later stale view is a per-request
/// refusal, not an unfinished startup.
pub fn pending(
    startup: Option<&crate::startup::StartupState>,
    principals_loaded: bool,
) -> Vec<&'static str> {
    let initialized = startup.is_some_and(|s| !s.clock_state().hlc_reseed_pending);
    let mut out = Vec::new();
    if !initialized {
        out.push("init");
    }
    if !principals_loaded {
        out.push("principals");
    }
    out
}

/// `_build_health_payload`, in Python's key order. `signin_link` is
/// `console_signin.link`: whether this daemon offers the Console's link
/// sign-in (a configured token and the session view).
pub async fn payload(
    svc: &Service,
    principals: &crate::auth::PrincipalStore,
    signin_link: bool,
) -> Value {
    let mut p = Map::new();
    p.insert("status".into(), json!("ok"));
    p.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
    p.insert("schema".into(), json!(SCHEMA));
    p.insert("storage".into(), json!("postgres"));
    if svc.config.read_only {
        p.insert("read_only".into(), json!(true));
    }
    p.insert("auth".into(), json!(svc.auth_configured));
    p.insert("bank".into(), Value::Null);
    p.insert(
        "persist_errors".into(),
        json!(
            svc.persist_errors
                .load(std::sync::atomic::Ordering::Relaxed)
        ),
    );
    // Which Console sign-ins this daemon offers (spec 2026-11-02): the
    // Console reads this, never a 401 or 404, to decide whether to offer
    // them. The passkey sign-in also needs the board on and passkeys set up
    // (a maintainer origin configured); the Console offers it there only.
    let coordination = &svc.config.coordination;
    let passkey = signin_link
        && coordination.enabled
        && crate::read::maintainer::config_problem(
            &coordination.maintainer_rp_id,
            &coordination.maintainer_origin,
        ) == Ok(None);
    p.insert(
        "console_signin".into(),
        json!({"link": signin_link, "passkey": passkey}),
    );
    if let Some(b) = &svc.env.build {
        p.insert("build".into(), build_json(b));
    }
    let c = &svc.config;
    p.insert(
        "coordination".into(),
        json!({"enabled": c.coordination.enabled, "wake": c.coordination.wake.to_json()}),
    );
    let releases = svc.release_check.snapshot();
    p.insert(
        "updates".into(),
        json!({
            "check_releases": releases.enabled,
            "latest_release": releases.latest_release,
            "checked_at": releases.checked_at,
            "unattended_clients": c.updates.unattended_clients,
            "unattended_daemon": c.updates.unattended_daemon,
        }),
    );
    // `extractor` and `stall` never touch `status`: a bank whose dreams
    // stopped is still serving, and a 503 would have the healthcheck
    // restart it.
    let config = svc.runtime_config();
    let stall =
        open_stall(svc, &config.dream).filter(|_| !crate::mutants::active("health-no-stall"));
    let extractor = extractor(&config.dream, stall.as_ref());
    p.insert("extractor".into(), json!(extractor));
    if let Some(s) = stall
        .as_ref()
        .filter(|_| matches!(extractor, "stalled" | "configured"))
    {
        p.insert("stall".into(), stall_fields(s));
    }
    if let Some(d) = hooks_digest(svc.env.plugin_dir.as_deref()) {
        p.insert("hooks_digest".into(), json!(d));
    }
    let snap = svc.snapshot();
    if let Some(r) = &snap.init_refusal {
        p.insert("status".into(), json!("degraded"));
        p.insert("init_refusal".into(), json!(r));
    }
    if let Some(r) = &snap.not_ready {
        p.insert("status".into(), json!("degraded"));
        p.insert("not_ready".into(), json!(r));
    }
    // `migration_partial` and `lesson_reconciliation_required` have no
    // producer here yet (divergences.md, "/health"). The two below, like
    // them, never touch `status`.
    let ready = snap.ready.as_deref();
    if let Some(code) = dream_tracking_error(svc, ready) {
        p.insert("dream_tracking_error".into(), json!(code));
    }
    if capacity_warning(svc, ready) && !crate::mutants::active("health-no-capacity-warning") {
        p.insert("capacity_warning".into(), json!(true));
    }
    // Rust only (D2): a pre-v57 `weights.pt` this daemon cannot import sits
    // beside a bank with no counters row; the text names the step. Never
    // `degraded`: the daemon serves, only the counters wait for the import.
    if let Some(step) = svc
        .counters_import
        .lock()
        .expect("counters import lock")
        .clone()
    {
        p.insert("counters_import_required".into(), json!(step));
    }
    // The daemon serves the bank as the version before did.
    // Known once the bank is open, also when the model cannot be loaded.
    if let Some(notice) = snap.storage.as_ref().and_then(|s| s.old_names) {
        p.insert("old_names_warning".into(), json!(notice));
    }
    let memory = memory_headroom(Path::new("/sys/fs/cgroup"), Path::new("/proc/self"));
    if memory["near_limit"] == json!(true) {
        warn_near_memory_limit(&memory);
    }
    p.insert("memory".into(), memory);
    if let Some(e) = &snap.embedder {
        p.insert("embedder".into(), e.clone());
    }
    let mut identity_pending = false;
    if let Some(storage) = snap
        .storage
        .as_ref()
        .filter(|_| !crate::mutants::active("health-omits-db"))
    {
        match storage.ping().await {
            Ok(()) => {
                p.insert("db".into(), json!("ok"));
                let bank = storage
                    .cached_bank_id()
                    .await
                    .filter(|id| !id.is_empty())
                    .map(|id| hex::encode(Sha256::digest(id.as_bytes()))[..16].to_string());
                if bank.is_none() && !storage.read_only() {
                    // False also tells invite this daemon supports bootstrap.
                    p.insert(
                        "bank_identity_failed".into(),
                        json!(snap.bank_identity_error.is_some()),
                    );
                    if let Some(code) = &snap.bank_identity_error {
                        p.insert("bank_identity_error".into(), json!(code));
                    } else {
                        identity_pending = true;
                    }
                }
                p.insert("bank".into(), json!(bank));
            }
            Err(e) => {
                p.insert("status".into(), json!("degraded"));
                p.insert("db".into(), json!(format!("error: {e}")));
            }
        }
    }
    if let Some(b) = last_backup(&svc.data_dir) {
        p.insert("last_backup".into(), b);
    }
    // `readiness`: never changes `status`; last, once `status` is final.
    let mut pending = pending(snap.startup.as_deref(), principals.loaded());
    if identity_pending {
        pending.push("bank_identity");
    }
    let ready = p["status"] == "ok" && pending.is_empty();
    p.insert("ready".into(), json!(ready));
    p.insert("pending".into(), json!(pending));
    Value::Object(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn capacity_warning_never_waits_on_the_bank_lock() {
        use std::sync::{Arc, RwLock};
        let bank = Arc::new(RwLock::new(crate::bank::Bank {
            dim: 1,
            entries: vec![crate::bank::Entry {
                band: "flat".into(),
                ..Default::default()
            }],
            matrix: vec![0.0],
        }));
        let last = crate::config::StartupBandSpec {
            name: "flat".into(),
            max_entries: 1,
            retention_policy: "balanced".into(),
            update_interval: Value::from(1),
        };
        let cache = Arc::new(std::sync::Mutex::new(None));
        assert!(bank_capacity_warning(&bank, &last, &cache));
        // A writer holds the lock (a store, or a shadow refresh's patch).
        let guard = bank.write().unwrap();
        let read_held = |bank: &Arc<RwLock<crate::bank::Bank>>| {
            let (send, receive) = std::sync::mpsc::channel();
            let (held, spec, cache) = (bank.clone(), last.clone(), cache.clone());
            std::thread::spawn(move || {
                send.send(bank_capacity_warning(&held, &spec, &cache))
                    .unwrap()
            });
            receive.recv_timeout(std::time::Duration::from_secs(5))
        };
        // The last value read from this bank: neither a wait nor a flicker.
        assert_eq!(read_held(&bank), Ok(true), "/health waited or flickered");
        // Another bank (a newer ready service) has no value yet.
        let other = Arc::new(RwLock::new(crate::bank::Bank {
            dim: 1,
            entries: Vec::new(),
            matrix: Vec::new(),
        }));
        let other_guard = other.write().unwrap();
        assert_eq!(read_held(&other), Ok(false));
        drop((guard, other_guard));
    }

    #[tokio::test]
    async fn payload_reports_the_release_version_never_the_placeholder() {
        // The shims compare this with their own version: at the crate
        // default 0.0.0 they told users to install release 0.0.0.
        // tests/test_plugin_packaging.py pins the crate to pyproject.toml.
        let env = crate::config::DaemonEnv::from_env(&|_| None).unwrap();
        let service = Service::new(
            Config::default(),
            env,
            std::path::PathBuf::from("__release_version_test_without_storage__"),
            String::new(),
            false,
        );
        let p = payload(&service, &crate::auth::PrincipalStore::new(), false).await;
        assert_eq!(p["version"], json!(env!("CARGO_PKG_VERSION")));
        assert_ne!(p["version"], json!("0.0.0"));
    }

    #[tokio::test]
    async fn payload_reports_the_generated_schema_version() {
        let env = crate::config::DaemonEnv::from_env(&|_| None).unwrap();
        let service = Service::new(
            Config::default(),
            env,
            std::path::PathBuf::from("__schema_version_test_without_storage__"),
            String::new(),
            false,
        );
        let principals = crate::auth::PrincipalStore::new();
        let p = payload(&service, &principals, true).await;
        assert_eq!(
            p["schema"],
            json!(crate::storage::schema::SCHEMA_META_VERSION)
        );
        // Never initialized, and no principal read: not ready, status untouched.
        assert_eq!(
            (
                p["status"].clone(),
                p["ready"].clone(),
                p["pending"].clone()
            ),
            (json!("ok"), json!(false), json!(["init", "principals"]))
        );
        let keys: Vec<&String> = p.as_object().unwrap().keys().collect();
        assert_eq!(keys[keys.len() - 2..], ["ready", "pending"]);
        // `console_signin` follows `persist_errors`, as Python's does.
        let at = |k: &str| keys.iter().position(|x| *x == k).unwrap();
        assert_eq!(at("console_signin"), at("persist_errors") + 1);
        assert_eq!(p["console_signin"], json!({"link": true, "passkey": false}));
    }

    /// The settings and the build a monitor reads, none at its default.
    /// A retired setting and an unknown section do not stop the daemon.
    #[tokio::test]
    async fn payload_reports_the_settings_and_the_build() {
        let data = dir("settings");
        let shown = |yaml: &str, set: &[(&'static str, &'static str)], auth: bool| {
            let set = set.to_vec();
            let look = move |k: &str| set.iter().find(|v| v.0 == k).map(|v| v.1.to_string());
            Service::new(
                crate::config::load_str(yaml).unwrap(),
                crate::config::DaemonEnv::from_env(&look).unwrap(),
                data.clone(),
                String::new(),
                auth,
            )
        };
        let principals = crate::auth::PrincipalStore::new();
        let service = shown(
            "memory:\n  dream:\n    enabled: false\n\
             coordination:\n  enabled: false\n  wake:\n    per_recipient_per_hour: 7\n    \
             urgent_per_sender_per_hour: 2\n    nightly_total: 50\n    \
             fan_out_stagger_seconds: 5\n    active_seconds: 9\n    \
             authority_per_sender_per_hour: 3\n    nudge_interval_seconds: 99\n\
             unknown_section:\n  anything: 1\n\
             updates:\n  check_releases: false\n  unattended_clients: true\n  \
             unattended_daemon: true\n",
            &[],
            false,
        );
        let p = payload(&service, &principals, false).await;
        let wake = json!({"per_recipient_per_hour": 7, "urgent_per_sender_per_hour": 2,
            "nightly_total": 50, "fan_out_stagger_seconds": 5, "active_seconds": 9,
            "authority_per_sender_per_hour": 3});
        assert_eq!(p["coordination"], json!({"enabled": false, "wake": wake}));
        assert_eq!(
            (&p["auth"], &p["extractor"]),
            (&json!(false), &json!("disabled"))
        );
        assert_eq!(
            p["updates"],
            json!({"check_releases": false, "latest_release": null, "checked_at": 0.0,
                "unattended_clients": true, "unattended_daemon": true})
        );
        assert!(p.get("build").is_none() && p.get("last_backup").is_none());
        // What each holds has tests of its own.
        assert_eq!(p["hooks_digest"], json!(hooks_digest(None).unwrap()));
        assert!(p["memory"]["source"].is_string());

        let backup = r#"{"created_at": "2026-10-09T00:00:00Z", "rotation": "held"}"#;
        std::fs::write(data.join("last-backup.json"), backup).unwrap();
        let service = shown(
            "memory:\n  dream:\n    enabled: true\n    extractor_source: config\n    \
             extractor_base_url: http://127.0.0.1:9/v1\n    extractor_model: m\n",
            &[
                ("PSEUDOLIFE_BUILD_GIT_SHA", "abc123"),
                ("PSEUDOLIFE_BUILD_DIRTY", "maybe"),
                ("PSEUDOLIFE_BUILD_SOURCE", ""),
            ],
            true,
        );
        let p = payload(&service, &principals, false).await;
        assert_eq!(
            (&p["auth"], &p["extractor"]),
            (&json!(true), &json!("configured"))
        );
        assert_eq!(
            p["build"],
            json!({"git_sha": "abc123", "dirty": null, "built_at": "unknown",
                "source": "unknown"})
        );
        assert_eq!(p["last_backup"]["rotation"], "held");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn capacity_flag_is_the_last_band_at_eighty_percent() {
        assert!(!capacity_flag(3, 5));
        assert!(capacity_flag(4, 5), "4 of 5 is exactly 80%");
        assert!(capacity_flag(5, 5));
        assert!(capacity_flag(6, 5));
        assert!(!capacity_flag(41, 52));
        assert!(capacity_flag(42, 52));
        assert!(!capacity_flag(0, 0), "a band with no capacity never warns");
    }

    fn stall_after(results: &[(Value, bool)]) -> Map<String, Value> {
        let mut tracker = crate::dream::run::StallTracker::default();
        for (result, fallback) in results {
            tracker.record(result.as_object().unwrap(), *fallback, None, None);
        }
        tracker
            .snapshot()
            .0
            .as_object()
            .cloned()
            .expect("an open stall")
    }

    #[test]
    fn a_hard_stall_reads_stalled_and_a_fallback_one_configured() {
        let failed = json!({"pulled": 1, "extractor_failed": true,
            "extractor_error": {"reason": "http_503", "error": "upstream failure"}});
        let hard = stall_after(&[(failed.clone(), false), (failed, false)]);
        assert_eq!(extractor_status(true, true, Some(&hard)), "stalled");
        let served = json!({"pulled": 1});
        let soft = stall_after(&[(served.clone(), true), (served, true)]);
        assert_eq!(soft["reason"], json!("served_by_fallback"));
        assert_eq!(extractor_status(true, true, Some(&soft)), "configured");
        assert_eq!(extractor_status(true, true, None), "configured");
        assert_eq!(extractor_status(true, false, Some(&hard)), "none");
        assert_eq!(extractor_status(false, true, Some(&hard)), "disabled");
    }

    #[test]
    fn the_stall_object_is_the_reason_times_cause_and_public_line() {
        let failed = json!({"pulled": 1, "extractor_failed": true,
            "extractor_error": {"reason": "http_503", "error": "secret upstream detail",
                "cause": "http_error", "detail": "boom at /srv/secret"}});
        let record = stall_after(&[(failed.clone(), false), (failed, false)]);
        let fields = stall_fields(&record);
        let keys: Vec<&String> = fields.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "since",
                "reason",
                "consecutive_failures",
                "last_success_at",
                "cause",
                "line"
            ]
        );
        assert_eq!(fields["cause"], json!("http_error"));
        let line = fields["line"].as_str().unwrap();
        assert!(
            line.contains("answers with an error; its log has the cause"),
            "{line}"
        );
        for leak in ["secret", "boom", "/srv"] {
            assert!(!line.contains(leak), "{leak} leaked: {line}");
        }
        assert_eq!(fields["reason"], json!("http_503"));
        assert_eq!(fields["consecutive_failures"], json!(2));
        assert_eq!(fields["last_success_at"], Value::Null);
        assert!(fields["since"].is_number());
        // A record missing a key still answers it, as `stall.get(key)`.
        let mut partial = Map::new();
        partial.insert("reason".into(), json!("x"));
        assert_eq!(
            stall_fields(&partial),
            json!({"since": null, "reason": "x", "consecutive_failures": null,
                "last_success_at": null, "cause": null, "line": null})
        );
    }

    #[tokio::test]
    async fn payload_reports_an_open_stall_after_the_extractor_in_python_order() {
        let mut config = Config::default();
        config.dream.enabled = true;
        config.dream.extractor_source = "config".into();
        config.dream.extractor_base_url = Some("http://127.0.0.1:9/v1".into());
        config.dream.extractor_model = Some("stub-model".into());
        let env = crate::config::DaemonEnv::from_env(&|_| None).unwrap();
        let service = Service::new(
            config,
            env,
            std::path::PathBuf::from("__stall_test_without_storage__"),
            String::new(),
            false,
        );
        let failed = json!({"pulled": 1, "extractor_failed": true,
            "extractor_error": {"reason": "http_503", "error": "upstream failure"}});
        {
            let mut stall = service.dream_run().stall.lock().unwrap();
            stall.record(
                failed.as_object().unwrap(),
                false,
                None,
                Some("http://10.0.0.5:8082/v1"),
            );
            stall.record(
                failed.as_object().unwrap(),
                false,
                None,
                Some("http://10.0.0.5:8082/v1"),
            );
        }
        let p = payload(&service, &crate::auth::PrincipalStore::new(), false).await;
        assert_eq!(p["extractor"], json!("stalled"));
        assert_eq!(p["stall"]["reason"], json!("http_503"));
        // The unauthenticated line names the cause, never the endpoint.
        let line = p["stall"]["line"].as_str().unwrap();
        assert!(
            line.starts_with("Pseudolife-MCP: dreams stalled since "),
            "{line}"
        );
        assert!(!line.contains("10.0.0.5"), "{line}");
        let keys: Vec<&String> = p.as_object().unwrap().keys().collect();
        let at = |k: &str| keys.iter().position(|x| *x == k).unwrap();
        assert_eq!(at("stall"), at("extractor") + 1);
        // Never `degraded`: a stalled dream is no reason for a 503.
        assert_eq!(p["status"], json!("ok"));
    }

    #[test]
    fn a_principal_store_is_loaded_after_its_first_read_even_when_stale() {
        let store = crate::auth::PrincipalStore::new();
        assert!(!store.loaded());
        let long_ago = std::time::Instant::now()
            .checked_sub(crate::auth::STALE_AFTER + std::time::Duration::from_secs(1))
            .expect("monotonic clock far enough from its origin");
        store.refresh(Vec::new(), None, &[], long_ago);
        assert!(store.loaded() && !store.available());
    }

    #[test]
    fn pending_names_each_unfinished_stage_in_order() {
        let done = crate::startup::StartupState::for_test(false);
        let reseeding = crate::startup::StartupState::for_test(true);
        assert!(pending(Some(&done), true).is_empty());
        assert_eq!(pending(None, true), ["init"], "initialization pending");
        assert_eq!(
            pending(Some(&reseeding), true),
            ["init"],
            "clock reseed pending"
        );
        assert_eq!(pending(Some(&done), false), ["principals"]);
        assert_eq!(pending(None, false), ["init", "principals"]);
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("pl-health-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn headroom_unavailable_process_and_cgroup_shapes() {
        let root = dir("hr");
        let (cg, proc_self) = (root.join("cg"), root.join("proc"));
        std::fs::create_dir_all(&cg).unwrap();
        std::fs::create_dir_all(&proc_self).unwrap();
        assert_eq!(
            memory_headroom(&cg, &proc_self),
            json!({"source": "unavailable"})
        );
        std::fs::write(
            proc_self.join("status"),
            "Name:\tx\nVmHWM:\t  2048 kB\nVmRSS:\t  1024 kB\n",
        )
        .unwrap();
        assert_eq!(
            memory_headroom(&cg, &proc_self),
            json!({"source": "process", "near_limit": null, "rss_peak_bytes": 2097152, "rss_bytes": 1048576})
        );
        std::fs::write(cg.join("memory.current"), "950\n").unwrap();
        std::fs::write(cg.join("memory.max"), "1000\n").unwrap();
        std::fs::write(cg.join("memory.events"), "low 0\nmax 7\noom_kill 1\n").unwrap();
        std::fs::write(
            cg.join("memory.stat"),
            "anon 600\nfile 300\ninactive_file 30\n",
        )
        .unwrap();
        let v = memory_headroom(&cg, &proc_self);
        assert_eq!(v["source"], "cgroup");
        assert_eq!(v["working_set_bytes"], 920);
        assert_eq!(v["used_fraction"], json!(0.92));
        assert_eq!(v["near_limit"], true);
        assert_eq!(v["events"], json!({"max": 7, "oom_kill": 1}));
        assert_eq!(
            (v["anon_bytes"].clone(), v["file_bytes"].clone()),
            (json!(600), json!(300))
        );
        std::fs::write(cg.join("memory.max"), "max\n").unwrap();
        let v = memory_headroom(&cg, &proc_self);
        assert_eq!(
            (v["limit_bytes"].clone(), v["near_limit"].clone()),
            (Value::Null, Value::Null)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn compatibility_checkout_hooks_digest_has_a_default() {
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin");
        let expected = hooks_digest(Some(&checkout)).expect("checkout carries the hook scripts");
        assert_eq!(hooks_digest(None).as_deref(), Some(expected.as_str()));
        let empty = dir("empty-plugin");
        assert_eq!(hooks_digest(Some(&empty)), None);
        std::fs::remove_dir_all(empty).unwrap();
    }

    #[test]
    fn hooks_digest_normalizes_crlf_and_needs_every_script() {
        let root = dir("hooks");
        let hooks = root.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        assert_eq!(hooks_digest(Some(&root)), None);
        for name in HOOK_SCRIPTS {
            std::fs::write(hooks.join(name), format!("echo {name}\r\n")).unwrap();
        }
        let crlf = hooks_digest(Some(&root)).unwrap();
        for name in HOOK_SCRIPTS {
            std::fs::write(hooks.join(name), format!("echo {name}\n")).unwrap();
        }
        assert_eq!(hooks_digest(Some(&root)).unwrap(), crlf);
        std::fs::remove_file(hooks.join("subagent-board.sh")).unwrap();
        assert_eq!(hooks_digest(Some(&root)), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn last_backup_parses_only_the_python_format() {
        let root = dir("bk");
        assert_eq!(last_backup(&root), None);
        std::fs::write(
            root.join("last-backup.json"),
            b"\xef\xbb\xbf{\"created_at\": \"2026-10-09T00:00:00Z\"}",
        )
        .unwrap();
        let v = last_backup(&root).unwrap();
        assert_eq!(
            (v["at"].clone(), v["rotation"].clone()),
            (json!("2026-10-09T00:00:00Z"), json!("unknown"))
        );
        std::fs::write(
            root.join("last-backup.json"),
            "{\"created_at\": \"2026-10-09 00:00:00\"}",
        )
        .unwrap();
        assert_eq!(last_backup(&root), None);
        // CPython strptime, probed 2026-10-09.
        let write = |at: &str| {
            std::fs::write(
                root.join("last-backup.json"),
                format!("{{\"created_at\": \"{at}\"}}"),
            )
            .unwrap()
        };
        for ok in [
            "2026-10-09t00:00:00z",
            "2026-1-9T0:0:0Z",
            "2026-10- 9T00:00:00Z",
        ] {
            write(ok);
            assert!(last_backup(&root).is_some(), "{ok}");
        }
        for bad in [
            "2026-10-09T24:00:00Z",
            "2026-10-09T23:59:60Z",
            "02026-10-09T00:00:00Z",
            "2026-10-09T00:00:00Z ",
        ] {
            write(bad);
            assert!(last_backup(&root).is_none(), "{bad}");
        }
        std::fs::write(
            root.join("last-backup.json"),
            "{\"created_at\": \"2026-10-09T00:00:00Z\", \"rotation\": true}",
        )
        .unwrap();
        assert_eq!(last_backup(&root).unwrap()["rotation"], "True");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn round4_matches_python_round() {
        assert_eq!(round4(0.92), 0.92);
        assert_eq!(round4(0.123_45), 0.1235); // 0.12345 is above the tie in binary
        assert_eq!(round4(2.0 / 3.0), 0.6667);
    }
}

/// `/health` of a daemon that refuses its bank.
#[cfg(test)]
#[path = "health_refusal_tests.rs"]
mod refusal_tests;
