//! Session-scoped coordination. Mailbox credentials never enter diagnostics.
pub mod adapter;
pub mod claims;
#[cfg(feature = "codex-delivery")]
pub mod delivery;
pub mod doorbell;
pub mod host;
pub mod identity;
pub mod liveness;
pub mod notice;
pub mod policy;
pub mod state;
pub mod t3_claims;
pub mod t3_exec;
pub mod turns;

use crate::{lifecycle::Runtime, upstream::OperationContext};
use adapter::{Adapter, Config};
pub use pseudolife_shared::claim_name;
use pseudolife_shared::unicode14;
use rmcp::{ErrorData, model::CallToolResult};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

#[derive(Clone)]
pub struct Timing {
    pub startup: Duration,
    pub probe: Duration,
    pub retry_attempt: Duration,
    pub retry_delays: [Duration; 6],
    pub registry_retry: Duration,
    pub identity_check_retry: Duration,
    pub validation: Duration,
    pub local_step: Duration,
    pub startup_local_total: Duration,
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            startup: Duration::from_secs(3),
            probe: Duration::from_secs(2),
            retry_attempt: Duration::from_secs(30),
            retry_delays: policy::RETRY_DELAYS.map(Duration::from_secs),
            registry_retry: Duration::from_secs(5),
            // A board call re-checks its identity once after this pause before
            // it is refused (Python `_BOARD_CHECK_RETRY_DELAYS`). On 2026-10-19
            // the conductor's board update and receive were refused as "identity
            // unavailable" when that one read-only check had failed; the same
            // call seconds later worked.
            identity_check_retry: Duration::from_millis(500),
            // An existing Codex thread's authority check (Python #637
            // `validation_seconds`): the context request allows 5 s, so the
            // 3 s startup budget would cancel a slow answer instead of
            // classifying it. Two checks bound recovery to 12 s.
            validation: Duration::from_secs(6),
            // Each awaited local file step of registration and of a board
            // update (a state save, the digest, the hooks' markers) may take
            // this long; only daemon requests spend `startup`. On the Windows
            // dev VM on 2026-10-19 one `sync_all` took up to 3.1 s beside
            // other tests. On 2026-12-12 on a Linux dev box, with 600 ms per
            // fsync injected, a fresh Codex thread's entry took 3.6 s and was
            // reported as "Board registration stopped (timeout)" although the
            // daemon had accepted it. The bound covers the awaited job and
            // whatever is queued ahead of it on that file's queue. Steps are
            // awaited in the order they were queued, so ahead of one there
            // is only what an abandoned attempt or an unawaited write (the
            // `.seen` mark, a `.ring`) left there, and a step behind a job
            // that already outlasted its bound is not waited for at all
            // (`state::stuck`). The largest awaited job does 2 atomic writes
            // (the T3 marker and `.agent`: 4 fsyncs on Unix, 2 on Windows),
            // so with nothing queued ahead 10 s tolerates 2.5 s per fsync on
            // Unix and 5 s on Windows; each job queued ahead takes its share.
            local_step: Duration::from_secs(10),
            // A session's start allows its awaited local steps this long in
            // all, each step's bound cut at what is left; past it the start
            // returns and registration goes on in the background. Claude
            // Code gives an MCP server 30 s to start (MCP_TIMEOUT, default
            // 30000 ms, code.claude.com/docs/en/env-vars.md), and so does
            // Codex (DEFAULT_STARTUP_TIMEOUT, codex-rs/codex-mcp/src/
            // rmcp_client.rs:127 at rust-v0.177.3). The start first asks
            // whether the daemon serves the board (`probe`, 2 s), then
            // registers within the 3 s network budget (`startup`), so it
            // returns within about 2 + 3 + 20 = 25 s, 5 s under both limits;
            // 20 s still holds six of the 3.1 s `sync_all`s measured on the
            // Windows dev VM on 2026-10-19. Only the session's start has it:
            // the background retry, a Codex thread's entry and later updates
            // get `local_step` alone, so a uniformly slow disk still
            // registers.
            startup_local_total: Duration::from_secs(20),
        }
    }
}
#[derive(Clone)]
pub struct Options {
    pub shared: bool,
    pub codex: bool,
    pub channel: bool,
    pub setting: String,
    pub state: Option<PathBuf>,
    pub state_root: PathBuf,
    pub digest_root: PathBuf,
    pub label: String,
    pub project: String,
    pub task: String,
    pub wake: bool,
    pub delivery_url: Option<String>,
    pub delivery_token: Option<String>,
    pub doorbell_setting: Option<String>,
    pub command_environment: HashMap<String, String>,
    pub session_state_root: bool,
    pub host_session: Option<String>,
    /// What this shim offers at attach as its host route (spec 2026-12-09
    /// board wake, §4.2). `from_lookup` leaves it `None`: detection reads
    /// variable names with `var_os` (see [`Options::detect_host`]).
    pub host: host::Detected,
    /// The per-user home, for the T3 route bindings.
    pub home: PathBuf,
    /// Whether the plugin's wake hook runs in this environment (the test
    /// `hooks.json` applies); a shim whose hook does not run never stands
    /// down from its listeners (spec 2026-12-09 board wake, §4.1).
    pub wake_hook: bool,
    /// This shim's executor declaration (§4.3), found with the host.
    pub executor: Option<t3_exec::Executor>,
    pub timing: Timing,
}
impl Options {
    pub fn from_lookup(
        runtime: &Runtime,
        channel: bool,
        mut env: impl FnMut(&str) -> Option<String>,
    ) -> Self {
        let writer = runtime.session.writer.as_deref();
        let shared = policy::shared_host(writer, env("PSEUDOLIFE_MCP_SHARED_HOST").as_deref());
        let codex = !shared
            && !channel
            && writer.is_some_and(|writer| writer.trim().eq_ignore_ascii_case("codex"));
        let expanded = |path: String| {
            crate::credentials::absolute_expanded(std::path::Path::new(&path))
                .unwrap_or_else(|_| PathBuf::from(path))
        };
        let home = crate::credentials::python_home_with(|key| env(key).map(Into::into));
        let configured_root = env("PSEUDOLIFE_AGENT_STATE_DIR").filter(|value| !value.is_empty());
        let session_state_root = configured_root.is_some();
        let state_root = configured_root.map(expanded).unwrap_or_else(|| {
            env("CODEX_HOME")
                .filter(|value| !value.is_empty())
                .map(expanded)
                .unwrap_or_else(|| home.join(".codex"))
                .join("pseudolife/agents")
        });
        let digest_root = env("PSEUDOLIFE_DIGEST_DIR")
            .filter(|value| !value.is_empty())
            .map(expanded)
            .unwrap_or_else(|| home.join(".pseudolife-mcp/digests"));
        let state = env("PSEUDOLIFE_AGENT_STATE")
            .filter(|value| !value.is_empty())
            .map(expanded);
        Self {
            shared,
            codex,
            channel,
            setting: env("PSEUDOLIFE_AGENT_COORDINATION")
                .unwrap_or_default()
                .trim()
                .to_lowercase(),
            state,
            state_root,
            digest_root,
            label: env("PSEUDOLIFE_AGENT_LABEL")
                .unwrap_or_else(|| if codex { "codex" } else { "agent" }.into()),
            project: env("PSEUDOLIFE_AGENT_PROJECT").unwrap_or_default(),
            task: env("PSEUDOLIFE_AGENT_TASK").unwrap_or_default(),
            wake: env("PSEUDOLIFE_AGENT_WAKE").is_some_and(|value| policy::yes(&value)),
            delivery_url: env("PSEUDOLIFE_CODEX_SERVER_URL"),
            delivery_token: env("PSEUDOLIFE_CODEX_SERVER_TOKEN"),
            doorbell_setting: env("PSEUDOLIFE_CODEX_DOORBELL"),
            command_environment: ["PSEUDOLIFE_CODEX_BIN", "PATH", "PATHEXT", "LOCALAPPDATA"]
                .into_iter()
                .filter_map(|key| env(key).map(|value| (key.to_owned(), value)))
                .collect(),
            session_state_root,
            host_session: env("CLAUDE_CODE_SESSION_ID")
                .and_then(|value| policy::canonical_uuid(&value)),
            host: host::Detected::None,
            home,
            wake_hook: turns::wake_hook_enabled(&mut env),
            executor: None,
            timing: Timing::default(),
        }
    }
    /// Detect this shim's host route from the process environment, as
    /// `std::env::var_os` reads it, so a name with an empty or non-Unicode
    /// value still counts as present.
    pub fn detect_host(mut self, lookup: impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        let file = host::environment_file(lookup("T3CODE_HOME"), &self.home);
        self.host = host::detect(&lookup, self.codex, self.shared, || {
            host::read_environment_id(&file)
        });
        self.executor = t3_exec::Executor::detect(
            || t3_exec::resolve_cli(|key| lookup(key).and_then(|v| v.into_string().ok())),
            || host::read_environment_id(&file),
        );
        self
    }
}
enum Mode {
    Off,
    Pending,
    Adapter(Arc<Adapter>),
    Registry,
    Stopped,
}
struct Status {
    mode: Mode,
    checkin: bool,
    note: Option<&'static str>,
    validated: bool,
}
struct ThreadEntry {
    adapter: Option<Arc<Adapter>>,
    // Reuse the same attachment after cancellation or a lost reply. Only
    // this shim's entry has this ID, so a different shim still has to wait.
    attachment: String,
    recovery: Arc<adapter::AttachmentRecovery>,
    #[cfg(feature = "codex-delivery")]
    delivery: Option<Arc<delivery::Delivery>>,
    retry: Option<ThreadRetry>,
    late_note: bool,
    delivery_failed: Arc<AtomicBool>,
    failure_hint: String,
}
struct ThreadRetry {
    generation: crate::credentials::Generation,
    failed_at: tokio::time::Instant,
    busy_without_wait: bool,
}

enum ThreadAccess {
    Adapter(Arc<Adapter>),
    Recovered(reqwest::header::HeaderMap),
}

fn extend_board_headers(dst: &mut reqwest::header::HeaderMap, source: reqwest::header::HeaderMap) {
    for (name, value) in source {
        if let Some(name) = name
            && name.as_str().starts_with("x-pl-")
        {
            dst.insert(name, value);
        }
    }
}

impl ThreadEntry {
    fn remember_refusal(&mut self, retry: ThreadRetry, failure: &adapter::Failure) {
        self.retry = Some(retry);
        self.failure_hint =
            policy::registry_failure_hint(failure.code, failure.status, false, failure.binding);
    }
}

async fn before_cutoff<T>(
    cutoff: Option<tokio::time::Instant>,
    work: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    match cutoff {
        Some(cutoff) => tokio::time::timeout_at(cutoff, work)
            .await
            .map_err(|_| policy::ATTACHMENT_PENDING.into()),
        None => Ok(work.await),
    }
}
pub struct Board {
    runtime: Arc<Runtime>,
    options: Options,
    /// The main session's attachment id, minted once per process so every
    /// attach attempt and the `<key>.t3` marker carry one id (spec
    /// 2026-12-09 board wake, §4.5).
    attachment: String,
    status: Mutex<Status>,
    threads: Mutex<HashMap<String, Arc<Mutex<ThreadEntry>>>>,
    closing: AtomicBool,
    cancel: CancellationToken,
    tasks: TaskTracker,
    doorbell: Mutex<Option<Arc<doorbell::Doorbell>>>,
    #[cfg(feature = "codex-delivery")]
    bridge_enabled: AtomicBool,
    #[cfg(feature = "codex-delivery")]
    bridge_setup_reported: AtomicBool,
    registry_failure_reported: AtomicBool,
    capacity_reported: AtomicBool,
}
pub enum Preparation {
    Forward(PreparedCall),
    Result(CallToolResult),
}
pub struct PreparedCall {
    pub arguments: Map<String, Value>,
    pub operation: OperationContext,
    adapter: Option<Arc<Adapter>>,
    thread: Option<String>,
    name: String,
    original: Map<String, Value>,
    registry_hint: Option<String>,
}

fn coordination_error(message: Option<&str>, hint: Option<String>) -> ErrorData {
    let mut data = json!({"classification":"coordination_unavailable","phase":"initialize","operation_outcome":"not_dispatched"});
    if let Some(hint) = hint {
        data["hint"] = json!(hint);
    }
    ErrorData::internal_error(
        message
            .unwrap_or("Coordination identity is unavailable; reattach coordination and retry.")
            .to_owned(),
        Some(data),
    )
}
fn credential_error(provider: &crate::credentials::CredentialProvider) -> ErrorData {
    const UNAVAILABLE: &str =
        "The memory credential is unavailable; restore the configured credential and retry.";
    // A token file that belongs to another address says which, and its fix.
    let message = provider
        .address_refusal()
        .map_or(UNAVAILABLE.into(), |refusal| {
            format!("The memory credential is unavailable: {refusal}")
        });
    ErrorData::internal_error(
        message,
        Some(
            json!({"classification":"credential_unavailable","phase":"call","operation_outcome":"not_dispatched"}),
        ),
    )
}
async fn probe_before_registry<P, F, T>(closing: &AtomicBool, probe: P, build: F) -> Option<T>
where
    P: std::future::Future<Output = Option<bool>>,
    F: FnOnce(Option<bool>) -> T,
{
    let answer = probe.await;
    if closing.load(Ordering::Acquire) {
        return None;
    }
    Some(build(answer))
}

impl Board {
    pub async fn attach(runtime: Arc<Runtime>, channel: bool) -> Arc<Self> {
        let options = Options::from_lookup(&runtime, channel, |key| std::env::var(key).ok())
            .detect_host(|key| std::env::var_os(key));
        Self::attach_options(runtime, options).await
    }
    pub async fn attach_options(runtime: Arc<Runtime>, options: Options) -> Arc<Self> {
        let board = Arc::new(Self {
            runtime,
            options,
            attachment: uuid::Uuid::new_v4().simple().to_string(),
            status: Mutex::new(Status {
                mode: Mode::Off,
                checkin: false,
                note: None,
                validated: false,
            }),
            threads: Mutex::new(HashMap::new()),
            closing: AtomicBool::new(false),
            cancel: CancellationToken::new(),
            tasks: TaskTracker::new(),
            doorbell: Mutex::new(None),
            #[cfg(feature = "codex-delivery")]
            bridge_enabled: AtomicBool::new(false),
            #[cfg(feature = "codex-delivery")]
            bridge_setup_reported: AtomicBool::new(false),
            registry_failure_reported: AtomicBool::new(false),
            capacity_reported: AtomicBool::new(false),
        });
        if board.options.shared {
            if policy::yes(&board.options.setting) {
                crate::stderrln!(
                    "pseudolife-mcp: this process serves every conversation in the host without a supported per-conversation binding, so it registers no coordination address; board writes are refused here."
                );
            }
            return board;
        }
        let explicit = policy::yes(&board.options.setting);
        let token = board
            .runtime
            .provider
            .snapshot()
            .ok()
            .is_some_and(|snapshot| snapshot.token().is_some());
        let answer = if explicit {
            Some(true)
        } else if !board.options.setting.is_empty() || !token {
            Some(false)
        } else if board.runtime.daemon_unreachable() {
            None
        } else {
            board.probe().await
        };
        if board.options.codex && board.options.state.is_some() && answer != Some(false) {
            crate::stderrln!(
                "pseudolife-mcp: Codex automatic coordination is disabled by the fixed PSEUDOLIFE_AGENT_STATE setting because threads must not share credentials; remove it and use PSEUDOLIFE_AGENT_STATE_DIR instead."
            );
            return board;
        }
        match answer {
            Some(false) => {
                board.report_doorbell_off(false);
            }
            Some(true) if board.options.codex => {
                board.configure_registry().await;
                let checkin = if explicit {
                    board.probe().await == Some(true)
                } else {
                    true
                };
                let mut status = board.status.lock().await;
                status.mode = Mode::Registry;
                status.checkin = checkin;
            }
            Some(true) => {
                let entered = Adapter::enter_within(
                    board.config(None, None),
                    board.options.timing.startup,
                    board.options.timing.local_step,
                    Some(board.options.timing.startup_local_total),
                )
                .await;
                match entered {
                    Ok(adapter) => {
                        let mut status = board.status.lock().await;
                        status.mode = Mode::Adapter(adapter);
                        status.checkin = true;
                    }
                    // The daemon did not answer in time: retried in the
                    // background, as a start that outlasted its budget was.
                    Err(failure) if failure.network_timeout() => {
                        board.begin_retry(false).await;
                    }
                    // The start's total for local steps ran out on a step
                    // that stops registration: retried in the background,
                    // which has no total, naming the slow file.
                    Err(failure) if failure.total_spent() => {
                        let slow = failure
                            .overrun
                            .as_ref()
                            .and_then(|overrun| Some((overrun.late?, overrun.file.as_ref()?)))
                            .map(|(late, (action, file))| late.clause(action, file))
                            .unwrap_or_default();
                        let note = format!(
                            "pseudolife-mcp: coordination registration did not complete at startup: {slow}; memory proxy remains active and registration is retried in the background. Fix: check that disk."
                        );
                        board.begin_retry_with(false, Some(note)).await;
                    }
                    Err(failure) if !failure.retried_in_background() => {
                        board.report_unavailable(&failure);
                    }
                    Err(failure) if !failure.transient() => {
                        // Another start of this session holds a fresh
                        // reservation of the same state file.
                        let state = board.config(None, None).state;
                        let shown = state
                            .as_deref()
                            .map(|path| format!(" ({})", path.display()))
                            .unwrap_or_default();
                        let note = format!(
                            "pseudolife-mcp: another start of this session is registering with the same private state{shown} ({}); memory proxy remains active and registration is retried in the background until that start saves it or its reservation goes stale (60 s).",
                            failure.code
                        );
                        board.begin_retry_with(false, Some(note)).await;
                    }
                    Err(_) => {
                        board.begin_retry(false).await;
                    }
                }
            }
            None => {
                board.begin_retry(true).await;
            }
        }
        board
    }
    fn report_unavailable(&self, failure: &adapter::Failure) {
        // The file a refused binding came from, else the session's own state
        // file (this session-level adapter is configured with no legacy path).
        let state = failure
            .state_file
            .clone()
            .or_else(|| self.config(None, None).state);
        let line = unavailable_line(failure, state.as_deref());
        crate::stderrln!("{line}");
    }
}
/// The one stderr line printed when board registration stopped for good:
/// the step that failed, its code, the cause and the one fix. A saved
/// address refused at startup names that file; a refused private state names
/// why it was refused (`state::diagnose`).
fn unavailable_line(failure: &adapter::Failure, state: Option<&std::path::Path>) -> String {
    let where_state = state
        .map(|path| format!(" ({})", path.display()))
        .unwrap_or_default();
    let code = failure.code;
    if failure.attachment_busy() {
        let hint = policy::registry_failure_hint(code, failure.status, false, None);
        return format!(
            "pseudolife-mcp: coordination unavailable; memory proxy remains active. {hint}"
        );
    }
    if code == "bank_identity_mismatch" {
        // A principal change on the same bank re-registers at startup, so
        // what still lands here is a saved address for another bank (or a
        // legacy record the bank would not prove), which a retry cannot change.
        return format!(
            "pseudolife-mcp: coordination unavailable; memory proxy remains active. The saved board address{where_state} is bound to a different bank than this daemon serves, or the bank did not prove it, so it was kept and not used. Point this client back at that bank, or move the file aside and restart the session to register a new address on this one."
        );
    }
    // A bound ran out: name the step, what it waited for and the one fix.
    if let Some(overrun) = &failure.overrun {
        let after = adapter::seconds(overrun.after);
        let step = failure.step.unwrap_or(adapter::Step::Attach).describe();
        let detail = match (&overrun.file, overrun.late) {
            (Some((action, file)), Some(late)) => format!(
                "Board registration stopped at {step} ({code}): {}; check that disk, then restart the session.",
                late.clause(action, file)
            ),
            _ => format!(
                "Board registration stopped: the daemon did not answer the {} request within the {after} registration budget; check it is reachable (pseudolife-mcp status), then restart the session.",
                overrun.request.unwrap_or("board")
            ),
        };
        return format!(
            "pseudolife-mcp: coordination unavailable; memory proxy remains active. {detail}"
        );
    }
    let stopped = match failure.step {
        Some(step) => format!("Board registration stopped at {} ({code})", step.describe()),
        None => format!("Board registration stopped ({code})"),
    };
    let refused = matches!(failure.status, Some(401 | 403));
    let cause = match code {
        "unauthorized" | "authentication_required" | "invalid_credential" => {
            "the daemon refused this client's bearer token. Fix: check the configured token (PSEUDOLIFE_MCP_TOKEN or its token file) and restart the session.".to_owned()
        }
        "principal_not_allowed" => "the daemon does not let this login use the board. Fix: allow this token's principal in the daemon's coordination settings, then restart the session.".to_owned(),
        "credential_unavailable" | "credential_changed" => "the bearer token became unavailable or changed meanwhile. Fix: finish the credential setup, then restart the session.".to_owned(),
        // A refused bank check (HTTP 403 on /context) arrives as
        // context_unavailable too; it is an access refusal, handled below.
        "invalid_response" | "context_unavailable" if !refused => "the daemon's answer was not a board answer. Fix: check that the daemon URL points at a Pseudolife daemon that serves coordination.".to_owned(),
        "state_unavailable" | "invalid_state" | "reservation_changed" => {
            let what = match code {
                "state_unavailable" => "the private state could not be created, read or written",
                "invalid_state" => "the private state was refused",
                _ => "the private state kept changing under another process",
            };
            // The fix follows what a fresh look at the file and its folder
            // finds; without a permission or redirect cause, say what else
            // the code means rather than guess at permissions.
            match state.and_then(state::diagnose) {
                Some(reason) => format!("{what}, because {reason}. Fix: make that folder private to this user (or move the file aside), then restart the session."),
                None if code == "state_unavailable" => format!("{what}. Fix: check that this user can write that folder and its disk has space, then restart the session."),
                None => format!("{what}. Fix: move the file aside (it may hold a record this client cannot read), then restart the session."),
            }
        }
        _ if refused => "the daemon refused the request (HTTP 401/403). Fix: check the configured token and the daemon's access settings, then restart the session.".to_owned(),
        _ => "Check the daemon's coordination setting, authentication and private adapter state, then restart the session.".to_owned(),
    };
    format!(
        "pseudolife-mcp: coordination unavailable; memory proxy remains active. {stopped}{where_state}: {cause}"
    )
}
impl Board {
    async fn configure_registry(&self) {
        #[cfg(feature = "codex-delivery")]
        if self.options.wake {
            let bank = self.runtime.provider.snapshot().ok();
            let enabled = self.options.delivery_url.is_some()
                && self.options.delivery_token.as_ref().is_some_and(|token| {
                    bank.as_ref()
                        .and_then(|snapshot| snapshot.token())
                        .is_some_and(|bank| token != bank)
                });
            self.bridge_enabled.store(enabled, Ordering::Release);
            if !enabled {
                crate::stderrln!(
                    "pseudolife-mcp: Codex live delivery requires an authenticated bridge with a separate host credential; using pull coordination."
                );
            }
        }
        #[cfg(not(feature = "codex-delivery"))]
        if self.options.wake {
            crate::stderrln!(
                "pseudolife-mcp: Codex live delivery unavailable; using pull coordination."
            );
        }
        let setting = self
            .options
            .doorbell_setting
            .as_deref()
            .unwrap_or("")
            .trim();
        let explicit = policy::yes(setting);
        if setting.is_empty() || explicit {
            let command =
                doorbell::resolve_command(|key| self.options.command_environment.get(key).cloned());
            if let Some(command) = command {
                *self.doorbell.lock().await = Some(doorbell::Doorbell::new(
                    command,
                    self.options.digest_root.clone(),
                ));
            } else if explicit {
                let reason = if self
                    .options
                    .command_environment
                    .get("PSEUDOLIFE_CODEX_BIN")
                    .is_some_and(|value| !value.trim().is_empty())
                {
                    "PSEUDOLIFE_CODEX_BIN is not an absolute path to an existing file"
                } else {
                    "no codex CLI found on PATH"
                };
                crate::stderrln!(
                    "pseudolife-mcp: Codex board doorbell off ({reason}); using pull coordination."
                );
            }
        }
    }
    fn report_doorbell_off(&self, late: bool) {
        if self.options.codex
            && self
                .options
                .doorbell_setting
                .as_deref()
                .is_some_and(policy::yes)
        {
            if late {
                crate::stderrln!(
                    "pseudolife-mcp: PSEUDOLIFE_CODEX_DOORBELL needs agent coordination, which the daemon does not serve this bearer; doorbell off."
                );
            } else {
                let needs = if self.options.setting.is_empty() {
                    "agent coordination, which is off here (no bearer token, or the daemon does not serve the board to it)"
                } else {
                    "PSEUDOLIFE_AGENT_COORDINATION=1"
                };
                crate::stderrln!(
                    "pseudolife-mcp: PSEUDOLIFE_CODEX_DOORBELL needs {needs}; doorbell off."
                );
            }
        }
    }
    fn config(&self, thread: Option<&str>, parent: Option<String>) -> Config {
        let session = thread.unwrap_or(&self.runtime.session.uid);
        let state = if self.options.codex {
            Some(identity::bound_state_path(
                &self.options.state_root,
                &self.runtime.url,
                session,
            ))
        } else {
            self.options.state.clone().or_else(|| {
                self.options
                    .session_state_root
                    .then_some(self.options.host_session.as_deref())
                    .flatten()
                    .map(|session| {
                        identity::bound_state_path(
                            &self.options.state_root,
                            &self.runtime.url,
                            session,
                        )
                    })
            })
        };
        Config {
            url: self.runtime.url.clone(),
            provider: self.runtime.provider.clone(),
            state,
            digest: (if self.options.codex {
                Some(session)
            } else {
                self.options.host_session.as_deref()
            })
            .map(|session| {
                self.options
                    .digest_root
                    .join(format!("{}.txt", identity::hex_hash(session)))
            }),
            label: self.options.label.clone(),
            project: self.options.project.clone(),
            task: self.options.task.clone(),
            episode: session.to_owned(),
            codex: self.options.codex,
            wake: self.options.channel && self.options.wake,
            ring: !self.options.codex && self.options.host_session.is_some(),
            parent,
            initial_snapshot: None,
            legacy_state: None,
            host: self.options.host.clone(),
            bindings: Some(host::bindings_root(&self.options.home)),
            attachment: thread.is_none().then(|| self.attachment.clone()),
            stand_down: self.options.wake_hook,
            executor: self.options.executor.clone(),
        }
    }
    pub async fn probe(&self) -> Option<bool> {
        tokio::time::timeout(self.options.timing.probe, self.probe_unbounded())
            .await
            .ok()
            .flatten()
    }
    async fn probe_unbounded(&self) -> Option<bool> {
        let snapshot = self.runtime.provider.snapshot().ok()?;
        let token = snapshot.token()?;
        let client = crate::http_client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .ok()?;
        let response = tokio::time::timeout(
            self.options.timing.probe,
            client
                .get(format!("{}/api/hook/coordination-start", self.runtime.url))
                .bearer_auth(token)
                .send(),
        )
        .await
        .ok()?
        .ok()?;
        if self.runtime.provider.require_current(&snapshot).is_err() {
            return None;
        }
        let status = response.status().as_u16();
        if status >= 500 || matches!(status, 408 | 429) {
            return None;
        }
        if status >= 300 {
            return Some(false);
        }
        let body = tokio::time::timeout(self.options.timing.probe, response.bytes())
            .await
            .ok()?
            .ok()?;
        Some(body.iter().any(|byte| !byte.is_ascii_whitespace()))
    }
    async fn begin_retry(self: &Arc<Self>, probe: bool) {
        self.begin_retry_with(probe, None).await;
    }
    /// [`begin_retry`](Self::begin_retry) announcing `note` instead of the
    /// usual line for a registration that did not complete.
    async fn begin_retry_with(self: &Arc<Self>, probe: bool, note: Option<String>) {
        self.status.lock().await.mode = Mode::Pending;
        if probe {
            if self.options.codex {
                crate::stderrln!(
                    "pseudolife-mcp: the daemon did not answer the board check at startup; memory proxy remains active and the check is retried in the background."
                );
            } else {
                crate::stderrln!(
                    "pseudolife-mcp: the daemon did not answer the board check at startup; memory proxy remains active and the check and registration are retried in the background."
                );
            }
        } else {
            self.status.lock().await.checkin = true;
            match note {
                Some(note) => crate::stderrln!("{note}"),
                None => crate::stderrln!(
                    "pseudolife-mcp: coordination registration did not complete at startup (daemon unreachable or slow); memory proxy remains active and registration is retried in the background."
                ),
            }
        }
        let board = self.clone();
        self.tasks.spawn(async move {
            let mut ask_board = probe;
            for attempt in 0usize.. {
                tokio::select! { _ = board.cancel.cancelled() => return, _ = tokio::time::sleep(board.options.timing.retry_delays[attempt.min(5)]) => {} }
                if board.closing.load(Ordering::Acquire) { return; }
                if ask_board {
                    let probed = tokio::select! {
                        _ = board.cancel.cancelled() => return,
                        value = probe_before_registry(&board.closing, board.probe(), |answer| {
                            let registry = (answer == Some(true) && board.options.codex)
                                .then(|| board.configure_registry());
                            (answer, registry)
                        }) => value,
                    };
                    let Some((answer, registry)) = probed else { return; };
                    match answer {
                        None => continue,
                        Some(false) => { board.status.lock().await.mode = Mode::Off;board.report_doorbell_off(true); return; }
                        Some(true) if board.options.codex => {
                            if let Some(registry) = registry {
                                registry.await;
                            }
                            let mut status = board.status.lock().await;
                            status.mode = Mode::Registry;
                            status.note = Some(policy::REGISTERED);
                            crate::stderrln!("pseudolife-mcp: the daemon serves the board after a startup delay; Codex threads register on their next call.");
                            return;
                        }
                        Some(true) => {ask_board = false;}
                    }
                }
                let result = tokio::select! { _ = board.cancel.cancelled() => return, value = Adapter::enter_within(board.config(None,None),board.options.timing.retry_attempt,board.options.timing.local_step,None) => value };
                match result {
                    Ok(adapter) => {
                        if board.closing.load(Ordering::Acquire) { adapter.close().await; return; }
                        let mut status = board.status.lock().await; status.mode = Mode::Adapter(adapter); status.note = Some(policy::REGISTERED);crate::stderrln!("pseudolife-mcp: coordination registered after a startup delay; board tools are available."); return;
                    }
                    // A network deadline that ran out is tried again, as an
                    // attempt that outlasted its budget was.
                    Err(failure) if !failure.network_timeout() && !failure.retried_in_background() => { let mut status = board.status.lock().await; status.mode = Mode::Stopped; status.note = Some(policy::STOPPED);board.report_unavailable(&failure); return; }
                    Err(_) => {}
                }
            }
        });
    }
    pub async fn board_checkin(&self) -> bool {
        self.status.lock().await.checkin
    }
    pub fn instructions_note(&self) -> &str {
        if self.options.shared {
            policy::SHARED_NOTE
        } else {
            ""
        }
    }
    pub async fn operation_context(&self) -> Result<OperationContext, ErrorData> {
        let snapshot = self
            .runtime
            .provider
            .snapshot()
            .map_err(|_| credential_error(&self.runtime.provider))?;
        let mut headers = self
            .runtime
            .session
            .headers(&snapshot, None)
            .map_err(|_| credential_error(&self.runtime.provider))?;
        let adapter = {
            let status = self.status.lock().await;
            if let Mode::Adapter(adapter) = &status.mode {
                Some(adapter.clone())
            } else {
                None
            }
        };
        if let Some(adapter) = adapter
            && let Ok(identity) = adapter.validated_headers(&snapshot).await
        {
            for (name, value) in identity {
                if let Some(name) = name
                    && name.as_str().starts_with("x-pl-")
                {
                    headers.insert(name, value);
                }
            }
        }
        self.runtime
            .provider
            .require_current(&snapshot)
            .map_err(|_| credential_error(&self.runtime.provider))?;
        Ok(OperationContext { snapshot, headers })
    }
    async fn thread_adapter(
        &self,
        thread: &str,
        parent: Option<String>,
        snapshot: &crate::credentials::CredentialSnapshot,
        board_call: bool,
        cutoff: Option<tokio::time::Instant>,
    ) -> Result<ThreadAccess, String> {
        let entry = {
            let mut threads = self.threads.lock().await;
            if self.closing.load(Ordering::Acquire) {
                return Err("Coordination: session is closing.".into());
            }
            if !threads.contains_key(thread) && threads.len() >= 128 {
                if !self.capacity_reported.swap(true, Ordering::AcqRel) {
                    crate::stderrln!(
                        "pseudolife-mcp: coordination registry capacity reached; memory proxy remains active."
                    );
                }
                return Err(
                    "Coordination: registry capacity reached; ordinary memory remains available."
                        .into(),
                );
            }
            threads
                .entry(thread.to_owned())
                .or_insert_with(|| {
                    Arc::new(Mutex::new(ThreadEntry {
                        adapter: None,
                        attachment: uuid::Uuid::new_v4().simple().to_string(),
                        recovery: Arc::default(),
                        #[cfg(feature = "codex-delivery")]
                        delivery: None,
                        retry: None,
                        late_note: false,
                        delivery_failed: Arc::new(AtomicBool::new(false)),
                        failure_hint: String::new(),
                    }))
                })
                .clone()
        };
        let mut entry = if board_call {
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return Err("Coordination: session is closing.".into()),
                entry = before_cutoff(cutoff, entry.lock()) => entry?,
            }
        } else {
            // An ordinary tool can use its session headers while a board
            // call is waiting for this thread's attachment.
            entry.try_lock().map_err(|_| {
                "Coordination: another call is preparing this thread's board identity.".to_owned()
            })?
        };
        if self.closing.load(Ordering::Acquire) {
            return Err("Coordination: session is closing.".into());
        }
        if let Some(adapter) = entry.adapter.clone() {
            // Python #637 `_verified_existing`: an existing thread's check
            // is retried once, at once, when it failed transiently and the
            // credential it ran under is still current. The same adapter
            // and saved mailbox serve the call; nothing is replayed.
            for attempt in 0..2 {
                if self.closing.load(Ordering::Acquire) {
                    return Err("Coordination: session is closing.".into());
                }
                let validation = tokio::select! {_ = self.cancel.cancelled() => return Err("Coordination: session is closing.".into()), value = tokio::time::timeout(self.options.timing.validation, adapter.validated_headers(snapshot)) => value};
                let (code, status, binding) = match validation {
                    Ok(Ok(_)) => {
                        // A completed check is fenced by closing too.
                        if self.closing.load(Ordering::Acquire) {
                            return Err("Coordination: session is closing.".into());
                        }
                        entry.failure_hint.clear();
                        return Ok(ThreadAccess::Adapter(adapter));
                    }
                    Ok(Err(failure)) => (failure.code, failure.status, failure.binding),
                    Err(_) => ("timeout", None, None),
                };
                let transient = matches!(
                    code,
                    "timeout" | "transport_unavailable" | "context_unreadable"
                ) || (code == "context_unavailable"
                    && matches!(status, Some(429 | 500 | 502 | 503 | 504)));
                // A credential rotated meanwhile is not retried under the old
                // one: validated_headers refuses a stale snapshot before its
                // request (credential_unavailable), as Python's explicit
                // generation check does.
                if transient && attempt == 0 && !self.closing.load(Ordering::Acquire) {
                    continue;
                }
                entry.failure_hint = policy::registry_failure_hint(code, status, true, binding);
                return Err(entry.failure_hint.clone());
            }
            unreachable!("the second attempt always returns");
        }
        if !board_call && entry.recovery.in_flight().await {
            return Err(policy::ATTACHMENT_PENDING.into());
        }
        // A caller left an attach in flight. Let that request finish before
        // sending another with the same ID. Close can settle it in turn if
        // this caller also leaves while it waits.
        let settled = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Err("Coordination: session is closing.".into()),
            result = before_cutoff(cutoff, entry.recovery.settle()) => result?,
        };
        if let Some(settled) = settled {
            entry.retry = None;
            if let Err(failure) = settled.outcome
                && failure.attachment_busy()
            {
                entry.remember_refusal(
                    ThreadRetry {
                        generation: settled.credential_generation,
                        failed_at: settled.finished_at,
                        busy_without_wait: settled.busy_without_wait,
                    },
                    &failure,
                );
            }
        }
        let refusal = entry
            .retry
            .as_ref()
            .filter(|retry| &retry.generation == snapshot.generation());
        let reentering_after_busy =
            board_call && refusal.is_some_and(|retry| retry.busy_without_wait);
        if refusal
            .is_some_and(|retry| retry.failed_at.elapsed() < self.options.timing.registry_retry)
            && !reentering_after_busy
        {
            return Err(entry.failure_hint.clone());
        }
        if !board_call {
            let probe = tokio::time::Instant::now() + self.options.timing.probe;
            let probe = Some(cutoff.map_or(probe, |cutoff| probe.min(cutoff)));
            let recovered = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return Err("Coordination: session is closing.".into()),
                result = before_cutoff(probe, entry.recovery.recovered_headers(snapshot)) => result?,
            };
            match recovered {
                Ok(Some(headers)) => return Ok(ThreadAccess::Recovered(headers)),
                Ok(None) => {}
                Err(failure) if failure.code == "stale_attachment" => {
                    return Err("Coordination: the saved grant is no longer current. The next board call can attach again.".into());
                }
                Err(failure) => {
                    return Err(policy::registry_failure_hint(
                        failure.code,
                        failure.status,
                        true,
                        failure.binding,
                    ));
                }
            }
        }
        // Settlement can clear the busy refusal before the adapter exists.
        // Keep the roster reserve while recovery still owns the attach.
        let recovering = reentering_after_busy
            || (board_call
                && cutoff.is_some()
                && entry
                    .recovery
                    .has_uninstalled_attach(snapshot.generation())
                    .await);
        let reentry_cutoff = cutoff.filter(|_| recovering);
        #[cfg(feature = "codex-delivery")]
        let delivery_cutoff = reentry_cutoff.map(|cutoff| {
            let now = tokio::time::Instant::now();
            // Reserve part of the re-entry window for the pull attachment.
            now + cutoff.saturating_duration_since(now) / 2
        });
        // Defer verification until we know whether a pull grant needs
        // replacing. Installing a current pull grant uses no bridge.
        #[cfg(feature = "codex-delivery")]
        let resume_pull = board_call && entry.recovery.has_pull_grant(snapshot.generation()).await;
        #[cfg(feature = "codex-delivery")]
        let can_connect = if let Some(delivery) = &entry.delivery {
            match before_cutoff(delivery_cutoff.or(cutoff), delivery.close()).await {
                Ok(()) => {
                    entry.delivery = None;
                    true
                }
                Err(_) if delivery_cutoff.is_some() => false,
                Err(hint) => return Err(hint),
            }
        } else {
            true
        };
        let setup = async {
            let mut config = self.config(Some(thread), parent);
            config.initial_snapshot = Some(snapshot.clone());
            config.attachment = Some(entry.attachment.clone());
            config.legacy_state = snapshot.token().map(|token| {
                identity::legacy_state_path(
                    &self.options.state_root,
                    &self.runtime.url,
                    token,
                    thread,
                )
            });
            let recovery = entry.recovery.clone();
            #[cfg(feature = "codex-delivery")]
            let mut delivery_ready = false;
            #[cfg(feature = "codex-delivery")]
            let deferred = if can_connect && self.bridge_enabled.load(Ordering::Acquire) {
                let verify: futures::future::BoxFuture<'_, bool> = Box::pin(async {
                    let verified = before_cutoff(
                        delivery_cutoff,
                        Box::pin(async {
                            let delivery = tokio::time::timeout(
                                self.options.timing.startup,
                                delivery::Delivery::connect(
                                    self.options.delivery_url.as_deref().unwrap_or(""),
                                    self.options.delivery_token.as_deref().unwrap_or(""),
                                    thread,
                                ),
                            )
                            .await
                            .ok()?
                            .ok()?;
                            entry.delivery = Some(delivery.clone());
                            tokio::time::timeout(self.options.timing.startup, delivery.verify())
                                .await
                                .ok()?
                                .ok()
                        }),
                    )
                    .await
                    .is_ok_and(|verified| verified.is_some());
                    if !verified {
                        // A closing connection stays owned by the entry until
                        // cleanup finishes. Only a verified bridge can pump.
                        if let Some(delivery) = &entry.delivery
                            && before_cutoff(delivery_cutoff, delivery.close())
                                .await
                                .is_ok()
                        {
                            entry.delivery = None;
                        }
                        if !self.bridge_setup_reported.swap(true, Ordering::AcqRel) {
                            crate::stderrln!(
                                "pseudolife-mcp: Codex live delivery unavailable; using pull coordination."
                            );
                        }
                    }
                    delivery_ready = verified;
                    verified
                });
                if resume_pull {
                    Some(verify)
                } else {
                    config.wake = verify.await;
                    None
                }
            } else {
                None
            };
            #[cfg(not(feature = "codex-delivery"))]
            let (delivery_ready, deferred) = (false, None);
            let doorbell = self.doorbell.lock().await.clone();
            config.ring = doorbell.is_some();
            // Keep the attachment state machine out of the proxy's stdio
            // request future, which is also built on Windows' main stack.
            let result = Box::pin(Adapter::enter_codex_thread(
                config,
                self.options.timing.startup,
                self.options.timing.local_step,
                recovery,
                board_call,
                cutoff,
                deferred,
            ))
            .await;
            (result, doorbell, delivery_ready)
        };
        #[cfg_attr(not(feature = "codex-delivery"), allow(unused_variables))]
        let (result, doorbell, delivery_ready) = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return Err("Coordination: session is closing.".into()),
            setup = before_cutoff(reentry_cutoff, Box::pin(setup)) => setup?,
        };
        let adapter = match result {
            Ok(adapter) => adapter,
            Err(failure) if failure.code == "attachment_pending" => {
                entry.retry = None;
                return Err(policy::ATTACHMENT_PENDING.into());
            }
            Err(failure) => {
                return Err(self
                    .thread_failed(&mut entry, snapshot, failure, board_call, cutoff)
                    .await);
            }
        };
        {
            // Publish before any await so shutdown owns either the adapter
            // or the still-pending retry, even if this call is cancelled.
            entry.adapter = Some(adapter.clone());
            entry.recovery.installed().await;
            if self.closing.load(Ordering::Acquire) {
                return Err("Coordination: session is closing.".into());
            }
            entry.retry = None;
            entry.failure_hint.clear();
            self.registry_failure_reported
                .store(false, Ordering::Release);
            entry.late_note = self.status.lock().await.note == Some(policy::REGISTERED);
            #[cfg(feature = "codex-delivery")]
            if let Some(delivery) = entry.delivery.as_ref().filter(|_| delivery_ready) {
                let (owned, delivery, cancel) =
                    (adapter.clone(), delivery.clone(), self.cancel.clone());
                let failed = entry.delivery_failed.clone();
                let thread = thread.to_owned();
                let retained = adapter.clone();
                self.tasks.spawn(async move {
                    let stopped=tokio::select! {_=cancel.cancelled()=>false,stopped=owned.pump(delivery.clone())=>stopped};
                    if stopped && !cancel.is_cancelled() {failed.store(true,Ordering::Release);if let Some(doorbell)=doorbell {doorbell.watch(&thread,retained,true).await;}}
                    delivery.close().await;
                });
            } else if let Some(doorbell) = doorbell {
                doorbell.watch(thread, adapter.clone(), false).await;
            }
            #[cfg(not(feature = "codex-delivery"))]
            if let Some(doorbell) = doorbell {
                doorbell.watch(thread, adapter.clone(), false).await;
            }
            Ok(ThreadAccess::Adapter(adapter))
        }
    }
    /// A thread whose registration failed: retried after
    /// `registry_retry`, its hint kept for the calls meanwhile, and the
    /// stop line printed once.
    async fn thread_failed(
        &self,
        entry: &mut ThreadEntry,
        snapshot: &crate::credentials::CredentialSnapshot,
        failure: adapter::Failure,
        board_call: bool,
        #[cfg_attr(not(feature = "codex-delivery"), allow(unused_variables))] cutoff: Option<
            tokio::time::Instant,
        >,
    ) -> String {
        // Publish the final failure before cancellable cleanup. A binding
        // refusal during validation must supersede the previous busy reply.
        entry.recovery.take_busy();
        entry.remember_refusal(
            ThreadRetry {
                generation: snapshot.generation().clone(),
                failed_at: tokio::time::Instant::now(),
                busy_without_wait: failure.attachment_busy() && !board_call,
            },
            &failure,
        );
        #[cfg(feature = "codex-delivery")]
        if let Some(delivery) = &entry.delivery
            && before_cutoff(cutoff, delivery.close()).await.is_ok()
        {
            entry.delivery = None;
        }
        if !self.registry_failure_reported.swap(true, Ordering::AcqRel) {
            // Name the saved file only for a refusal about one: the
            // bound or legacy record the adapter loaded (Python's
            // registry line, `error.state_file`).
            let line = unavailable_line(&failure, failure.state_file.as_deref());
            crate::stderrln!("{line}");
        }
        entry.failure_hint.clone()
    }
    pub async fn prepare_call(
        &self,
        name: &str,
        arguments: Option<Map<String, Value>>,
        meta: &Value,
    ) -> Result<Preparation, ErrorData> {
        self.prepare_call_before(name, arguments, meta, None).await
    }
    pub(crate) async fn prepare_call_before(
        &self,
        name: &str,
        arguments: Option<Map<String, Value>>,
        meta: &Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Preparation, ErrorData> {
        if self.closing.load(Ordering::Acquire) {
            return Err(coordination_error(None, None));
        }
        let arguments = arguments.unwrap_or_default();
        let required = policy::requires_identity(name, &Value::Object(arguments.clone()));
        let board_call = matches!(name, "memory_agents" | "memory_message");
        // Leave time to forward a reduced roster after a busy or pending
        // attachment, including a wait behind another call on this thread.
        let cutoff = deadline.map(|deadline| {
            deadline
                - (deadline.saturating_duration_since(tokio::time::Instant::now()) / 2)
                    .min(Duration::from_secs(1))
        });
        if self.options.shared && required {
            return Err(coordination_error(Some(policy::SHARED_REFUSAL), None));
        }
        let original = arguments.clone();
        let arguments = match claims::prepare_arguments(name, arguments).await {
            Ok(arguments) => arguments,
            Err(code) => {
                return Ok(Preparation::Result(CallToolResult::error(vec![
                    rmcp::model::ContentBlock::text(code),
                ])));
            }
        };
        let snapshot = self
            .runtime
            .provider
            .snapshot()
            .map_err(|_| credential_error(&self.runtime.provider))?;
        let thread = self
            .options
            .codex
            .then(|| policy::thread_id(meta))
            .flatten();
        let mut headers = self
            .runtime
            .session
            .headers(&snapshot, thread.as_deref())
            .map_err(|_| credential_error(&self.runtime.provider))?;
        let (adapter, registry, pending) = {
            let status = self.status.lock().await;
            (
                if let Mode::Adapter(adapter) = &status.mode {
                    Some(adapter.clone())
                } else {
                    None
                },
                matches!(status.mode, Mode::Registry),
                matches!(status.mode, Mode::Pending),
            )
        };
        if pending && required {
            return Err(coordination_error(Some(policy::PENDING), None));
        }
        let mut registry_hint = None;
        let mut adapter = if registry {
            if let Some(thread) = &thread {
                match self
                    .thread_adapter(
                        thread,
                        policy::parent_thread(meta, thread),
                        &snapshot,
                        board_call,
                        cutoff,
                    )
                    .await
                {
                    Ok(ThreadAccess::Adapter(adapter)) => Some(adapter),
                    Ok(ThreadAccess::Recovered(identity)) => {
                        extend_board_headers(&mut headers, identity);
                        None
                    }
                    Err(hint) if required => return Err(coordination_error(None, Some(hint))),
                    Err(hint) => {
                        registry_hint = Some(hint);
                        None
                    }
                }
            } else if required {
                return Err(coordination_error(None, None));
            } else {
                None
            }
        } else {
            adapter
        };
        if let Some(bound) = adapter.clone() {
            // A Codex thread's adapter was checked (or attached) just now by
            // thread_adapter, so its identity headers are read without a
            // second request, as Python reads `instance_headers`.
            let mut checked = if registry {
                bound.instance_headers(&snapshot).await
            } else {
                bound.validated_headers(&snapshot).await
            };
            // A board call checks once more before a transient failure (no
            // answer, an unreadable answer, 5xx, 429) refuses it; ordinary
            // memory calls never wait.
            // A credential rotated meanwhile is not retried: the check
            // refuses a stale snapshot before its request.
            if required && !registry && checked.as_ref().is_err_and(adapter::Failure::transient) {
                tokio::time::sleep(self.options.timing.identity_check_retry).await;
                checked = bound.validated_headers(&snapshot).await;
            }
            match checked {
                Ok(identity) => {
                    extend_board_headers(&mut headers, identity);
                    bound.note_turn().await;
                    self.status.lock().await.validated = true;
                }
                Err(failure) if required && !registry && failure.transient() => {
                    return Err(coordination_error(
                        Some(&policy::identity_check_failed(failure.code, failure.status)),
                        None,
                    ));
                }
                Err(_) if required => {
                    return Err(coordination_error(None, bound.deliver_hint().await));
                }
                Err(failure) => {
                    if registry {
                        registry_hint = Some(policy::registry_failure_hint(
                            failure.code,
                            failure.status,
                            true,
                            failure.binding,
                        ));
                    }
                    adapter = None;
                }
            }
        }
        self.runtime
            .provider
            .require_current(&snapshot)
            .map_err(|_| credential_error(&self.runtime.provider))?;
        if let (Some(thread), Some(doorbell)) = (&thread, self.doorbell.lock().await.clone()) {
            doorbell
                .note_call(thread, name, &Value::Object(original.clone()), false)
                .await;
        }
        // Only a shim that runs claims asks for them on its tool calls; it
        // strips them from the result in `carry_claims` (§4.4).
        if adapter.as_ref().is_some_and(|bound| bound.executes()) {
            headers.insert(
                "x-pl-host-probe",
                reqwest::header::HeaderValue::from_static("show"),
            );
            headers.insert(
                t3_claims::HEADER,
                reqwest::header::HeaderValue::from_static(t3_claims::STRIP),
            );
        }
        Ok(Preparation::Forward(PreparedCall {
            arguments,
            operation: OperationContext { snapshot, headers },
            adapter,
            thread,
            name: name.to_owned(),
            original,
            registry_hint,
        }))
    }
    pub async fn finish_call(
        &self,
        call: &PreparedCall,
        result: &mut CallToolResult,
    ) -> Option<String> {
        let mut hints = vec![];
        if let Some(hint) = &call.registry_hint {
            hints.push(hint.clone());
        }
        {
            let mut status = self.status.lock().await;
            if (status.note == Some(policy::STOPPED) || (status.validated && !self.options.codex))
                && let Some(note) = status.note.take()
            {
                hints.push(note.to_owned());
            }
        }
        let failed = if let Some(thread) = &call.thread {
            let entry = self.threads.lock().await.get(thread).cloned();
            // These notifications can wait for the next call that can read
            // the entry. Finishing an ordinary tool must not wait for it.
            if let Some(entry) = &entry
                && let Ok(mut entry) = entry.try_lock()
            {
                if call.adapter.is_some() && std::mem::take(&mut entry.late_note) {
                    hints.push(policy::REGISTERED.to_owned());
                }
                entry.delivery_failed.load(Ordering::Acquire)
            } else {
                false
            }
        } else {
            false
        };
        if failed {
            hints.push("Coordination: live Codex delivery stopped; use memory_message receive for pull delivery.".into());
        } else if let Some(adapter) = &call.adapter
            && let Some(hint) = adapter.deliver_hint().await
        {
            hints.push(hint);
        }
        // Doorbell receive coverage is recorded only after a successful upstream call.
        if result.is_error != Some(true)
            && let (Some(thread), Some(doorbell)) =
                (&call.thread, self.doorbell.lock().await.clone())
        {
            doorbell
                .note_call(
                    thread,
                    &call.name,
                    &Value::Object(call.original.clone()),
                    true,
                )
                .await;
        }
        if hints.is_empty() {
            None
        } else {
            let hint = hints.join("\n");
            policy::append_hint(result, &hint);
            Some(hint)
        }
    }
    /// Take the T3 claims out of every copy of a tool result before anything
    /// else reads it, and hand them to the call's adapter, whose tasks own
    /// the sends (§4.4). Returns the progress of the send's own ring's claim
    /// when this call is a single-recipient send that carried one.
    pub fn carry_claims(
        &self,
        call: &PreparedCall,
        result: &mut rmcp::model::CallToolResult,
        raw: &mut Option<Value>,
        sent_at: tokio::time::Instant,
    ) -> Option<tokio::sync::watch::Receiver<adapter::Progress>> {
        let claims = t3_claims::strip(result, raw);
        let adapter = call.adapter.as_ref()?;
        if claims.is_empty() {
            return None;
        }
        let carried = adapter.carry(claims, sent_at);
        let sending = call.name == "memory_message"
            && call
                .original
                .get("action")
                .and_then(Value::as_str)
                .is_none_or(|action| action == "send");
        let own = sending.then(|| t3_claims::sent_message(result)).flatten()?;
        carried
            .into_iter()
            .find(|c| c.message_id == own)
            .map(|c| c.progress)
    }

    pub async fn close(&self) {
        if self.closing.swap(true, Ordering::AcqRel) {
            return;
        }
        self.cancel.cancel();
        self.tasks.close();
        self.tasks.wait().await;
        // A retry cancelled mid-save leaves its state write running; let it finish.
        if let Some(path) = self.config(None, None).state {
            self.drain_queue(&path).await;
        }
        if let Some(doorbell) = self.doorbell.lock().await.take() {
            doorbell.close().await;
        }
        let adapter = {
            let mut status = self.status.lock().await;
            let mode = std::mem::replace(&mut status.mode, Mode::Off);
            if let Mode::Adapter(adapter) = mode {
                Some(adapter)
            } else {
                None
            }
        };
        if let Some(adapter) = adapter {
            adapter.close().await;
        }
        // Likewise the digest-path writes a cancelled registration left
        // queued (the digest, `.agent`, the marker). After the adapter's
        // close, whose removal queues behind them anyway, so that on a disk
        // that hangs the one line per queue says what that removal left
        // (`adapter::close_line`).
        self.drain_digest(None).await;
        let entries = self.threads.lock().await.drain().collect::<Vec<_>>();
        for (thread, entry) in entries.into_iter().rev() {
            let mut entry = entry.lock().await;
            #[cfg(feature = "codex-delivery")]
            if let Some(delivery) = entry.delivery.take() {
                delivery.close().await;
            }
            if let Some(adapter) = entry.adapter.take() {
                adapter.close().await;
            } else {
                entry.recovery.close().await;
            }
            // Likewise for a thread's registration cancelled mid-save.
            if let Some(path) = self.config(Some(&thread), None).state {
                self.drain_queue(&path).await;
            }
            self.drain_digest(Some(&thread)).await;
        }
    }
    /// Wait for the digest-path writes a registration cancelled during its
    /// board update left queued, so none lands after close.
    async fn drain_digest(&self, thread: Option<&str>) {
        if let Some(path) = self.config(thread, None).digest {
            self.drain_queue(&path).await;
        }
    }
    /// Wait for the jobs queued on `path`, at most one local step's bound
    /// (none at all behind a job that already outlasted it), so close never
    /// hangs on a disk; a job still running then is reported once and
    /// finishes on its own.
    async fn drain_queue(&self, path: &std::path::Path) {
        let bound = adapter::Bound::step(Some(self.options.timing.local_step));
        if let Err(late) = adapter::wait_local(&bound, path, state::drain(path)).await {
            adapter::report_close_once(path, late, adapter::Closing::Writes);
        }
    }
}

#[cfg(test)]
#[path = "board/enter_budget_tests.rs"]
mod enter_budget_tests;

#[cfg(test)]
mod registry_probe_tests {
    use super::*;

    #[tokio::test]
    async fn probe_answered_as_close_begins_builds_no_registry() {
        let closing = AtomicBool::new(false);
        let mut built = Vec::new();
        let result = probe_before_registry(
            &closing,
            async {
                closing.store(true, Ordering::Release);
                Some(true)
            },
            |answer| {
                assert_eq!(answer, Some(true));
                built.push(1);
            },
        )
        .await;
        assert_eq!(built, Vec::<i32>::new());
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn open_probe_answer_constructs_the_registry() {
        let closing = AtomicBool::new(false);
        let mut built = Vec::new();
        let result = probe_before_registry(&closing, async { Some(true) }, |answer| {
            assert_eq!(answer, Some(true));
            built.push(1);
        })
        .await;
        assert!(result.is_some());
        assert_eq!(built, vec![1]);
    }
}

#[cfg(test)]
mod home_tests {
    use super::*;

    #[test]
    fn digest_and_state_roots_follow_the_profile_variable_python_reads() {
        // Python's Path.home() and the plugin hooks honour USERPROFILE on
        // Windows; dirs::home_dir() alone ignores it, and the native shim
        // wrote its digest where the hooks never look (2026-11-06).
        let runtime = crate::lifecycle::Runtime {
            url: "http://fixture".into(),
            provider: crate::credentials::CredentialProvider::new(None, None).unwrap(),
            session: crate::lifecycle::SessionIdentity::new(None, None),
            health: None,
            cache: None,
            instructions_note: String::new(),
        };
        let home = std::env::temp_dir().join("pseudolife-home-fixture");
        let profile = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let options = Options::from_lookup(&runtime, false, |key| {
            (key == profile).then(|| home.display().to_string())
        });
        assert_eq!(options.digest_root, home.join(".pseudolife-mcp/digests"));
        assert_eq!(
            options.state_root,
            home.join(".codex").join("pseudolife/agents")
        );
    }
}

#[cfg(test)]
mod unavailable_line_tests {
    use super::{
        adapter::{Failure, Step},
        unavailable_line,
    };

    fn failure(code: &'static str, status: Option<u16>, step: Option<Step>) -> Failure {
        Failure {
            code,
            status,
            binding: None,
            state_file: None,
            step,
            overrun: None,
        }
    }

    #[test]
    fn a_stopped_registration_names_its_step_code_cause_and_fix() {
        let state = std::env::temp_dir()
            .join("pseudolife-line-test")
            .join("key.json");
        let line = unavailable_line(
            &failure("state_unavailable", None, Some(Step::PrivateState)),
            Some(&state),
        );
        assert!(
            line.starts_with("pseudolife-mcp: coordination unavailable; memory proxy remains active. Board registration stopped at the private state (state_unavailable) ("),
            "{line}"
        );
        assert!(line.contains(&state.display().to_string()), "{line}");
        assert!(
            line.contains("could not be created, read or written"),
            "{line}"
        );
        // Nothing wrong with its permissions now (the folder does not
        // exist): the fix is about writability and space, not privacy.
        assert!(
            line.contains("Fix: check that this user can write that folder and its disk has space"),
            "{line}"
        );
        assert!(
            !line.contains("Check the daemon's coordination setting"),
            "{line}"
        );

        // A folder others can use is named as the cause, with the privacy fix.
        let open =
            std::env::temp_dir().join(format!("pseudolife-line-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&open).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(open.join("key.json"), b"{}").unwrap();
            std::fs::set_permissions(
                open.join("key.json"),
                std::fs::Permissions::from_mode(0o644),
            )
            .unwrap();
        }
        #[cfg(windows)]
        crate::credentials::windows_security::set_dacl_sddl(
            &open,
            "D:(A;;FA;;;OW)(A;OICI;FA;;;WD)",
        )
        .unwrap();
        let line = unavailable_line(
            &failure("invalid_state", None, Some(Step::PrivateState)),
            Some(&open.join("key.json")),
        );
        let _ = std::fs::remove_dir_all(&open);
        assert!(
            line.contains("the private state was refused, because ")
                && line.contains("Fix: make that folder private to this user"),
            "{line}"
        );

        // A bank check the daemon refused (403 on /context) is an access
        // refusal, not a wrong server.
        let line = unavailable_line(
            &failure("context_unavailable", Some(403), Some(Step::BankCheck)),
            None,
        );
        assert!(line.contains("stopped at the bank check (context_unavailable): the daemon refused the request (HTTP 401/403)"), "{line}");
        assert!(!line.contains("not a board answer"), "{line}");

        let line = unavailable_line(
            &failure("unauthorized", Some(401), Some(Step::BankCheck)),
            None,
        );
        assert!(line.contains("stopped at the bank check (unauthorized): the daemon refused this client's bearer token. Fix: check the configured token"), "{line}");

        let line = unavailable_line(
            &failure("request_refused", Some(403), Some(Step::Registration)),
            None,
        );
        assert!(line.contains("stopped at registration (request_refused): the daemon refused the request (HTTP 401/403)"), "{line}");

        let line = unavailable_line(
            &failure("invalid_state", None, Some(Step::StateSave)),
            Some(&state),
        );
        assert!(
            line.contains("stopped at saving the private state (invalid_state)")
                && line.contains("the private state was refused"),
            "{line}"
        );

        // A code with no specific cause keeps the checklist, after the step.
        let line = unavailable_line(
            &failure("instance_not_found", Some(404), Some(Step::Attach)),
            None,
        );
        assert!(
            line.contains(
                "stopped at attach (instance_not_found): Check the daemon's coordination setting"
            ),
            "{line}"
        );
    }

    #[test]
    fn only_a_fresh_reservation_held_elsewhere_joins_the_background_retry() {
        assert!(failure("registration_in_progress", None, None).retried_in_background());
        assert!(failure("transport_unavailable", None, None).retried_in_background());
        assert!(!failure("registration_in_progress", None, None).transient());
        for code in [
            "reservation_changed",
            "state_unavailable",
            "invalid_state",
            "unauthorized",
        ] {
            assert!(!failure(code, None, None).retried_in_background(), "{code}");
        }
    }
}
