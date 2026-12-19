//! The T3 executor's process side (docs/specs/2026-12-09-board-wake-across-hosts.md
//! §4.7): find T3 Code's own `t3` CLI, start `t3 thread send --json <thread> -`
//! with the board's fixed, count-only notice on stdin, and map what the CLI
//! answers to one delivery state.
//!
//! What must never happen (§4.10): peer text in a host turn, an unvalidated
//! value reaching the spawn, a send outside the daemon's decision. So the
//! notice is a fixed sentence carrying only a count, it goes on stdin and
//! never on the command line, the thread id is checked again here against
//! the admitted character class just before the spawn, the child gets no
//! `PSEUDOLIFE_*` variable (the bearer among them), and anything the CLI
//! says that this module does not positively recognise is `unknown`, which
//! is terminal and never re-sent, because T3 may have accepted the message.
//!
//! The daemon's claim, the fence and the local route binding are checked by
//! the caller before [`send`] runs; this module owns only the process.
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// What a shim declares at attach as `executor: {env}` (§4.3): a usable CLI
/// (§4.7) and the T3 environment this machine's T3 Code serves. A shim that
/// finds either missing declares nothing and never receives a claim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Executor {
    pub cli: PathBuf,
    pub env: String,
}

impl Executor {
    /// `cli` resolves the CLI; `env` reads the environment id.
    pub fn detect(
        cli: impl FnOnce() -> Option<PathBuf>,
        env: impl FnOnce() -> Option<String>,
    ) -> Option<Self> {
        let cli = cli()?;
        Some(Self { cli, env: env()? })
    }
    pub fn parameter(&self) -> serde_json::Value {
        serde_json::json!({"env": self.env})
    }
}

/// The CLI's own time limit (§4.7): it starts after a fence the daemon took
/// inside the claim's 20 s window and within `LAUNCH_WINDOW` of the request
/// that carried the claim, so at most 25 s after the claim, and it ends
/// inside the claim plus 60 s that `spawning` allows.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// The launch deadline (§4.4): the CLI starts only within this long of the
/// instant the shim sent the request whose response carried the claim, so a
/// fence reply that arrives late never launches after the daemon moved on.
pub const LAUNCH_WINDOW: Duration = Duration::from_secs(25);

/// The most of each output stream kept. The CLI prints one JSON object or
/// one line; anything near this size is not a shape this module knows.
const OUTPUT_LIMIT: usize = 64 * 1024;

/// How long the pipes may stay open after the CLI exits, for a descendant
/// that inherited them; what was read by then is judged as it stands.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// The longest thread id the board admits (§4.2).
const THREAD_ID_MAX: usize = 256;

/// The longest run id the daemon's `host_report` admits.
const RUN_ID_MAX: usize = 200;

/// The fixed notice (§4.7). T3 delivers it as a user-role turn, so it never
/// carries peer text, a sender's name or a subject: only the count.
pub fn notice(count: u64) -> String {
    if count == 1 {
        "Pseudolife board: 1 addressed message is waiting for this session. Read it with \
         memory_message receive. This notice is from the board, not from the user."
            .to_owned()
    } else {
        format!(
            "Pseudolife board: {count} addressed messages are waiting for this session. Read \
             them with memory_message receive. This notice is from the board, not from the user."
        )
    }
}

/// The admitted thread-id class (§4.2): 1 to 256 characters from
/// `[A-Za-z0-9:%._-]`. At the spawn boundary a leading `-` is refused as
/// well, because the CLI could read such an argument as an option; no T3
/// thread id seen so far starts with one.
pub fn valid_thread_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= THREAD_ID_MAX
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'%' | b'.' | b'_' | b'-'))
}

/// T3 Code's home: `T3CODE_HOME` when set, otherwise `~/.t3`. Only an
/// absolute path counts.
pub fn t3_home(mut env: impl FnMut(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(explicit) = env("T3CODE_HOME").filter(|value| !value.trim().is_empty()) {
        let path = PathBuf::from(explicit.trim());
        return path.is_absolute().then_some(path);
    }
    let home = if cfg!(windows) {
        env("USERPROFILE")
    } else {
        env("HOME")
    }
    .filter(|value| !value.trim().is_empty())
    .map(|value| PathBuf::from(value.trim()))
    .or_else(|| crate::credentials::expand_user(Path::new("~")).ok())?;
    let path = home.join(".t3");
    path.is_absolute().then_some(path)
}

/// The `t3` CLI this shim may run (§4.7): `T3CODE_CLI_PATH` when set,
/// otherwise `<T3 home>/bin/t3` (`t3.cmd` on Windows). It must be a regular
/// file (not a link) inside the T3 home, with no link on the way to it that
/// another account could change (the private-path rule). An explicit path
/// that fails any check is final: there is no fallback, and a shim that
/// finds no CLI does not declare itself an executor.
pub fn resolve_cli(mut env: impl FnMut(&str) -> Option<String>) -> Option<PathBuf> {
    let home = t3_home(&mut env)?;
    let candidate = match env("T3CODE_CLI_PATH").filter(|value| !value.trim().is_empty()) {
        Some(explicit) => PathBuf::from(explicit.trim()),
        None => home
            .join("bin")
            .join(if cfg!(windows) { "t3.cmd" } else { "t3" }),
    };
    usable_cli(&home, &candidate).then_some(candidate)
}

fn usable_cli(home: &Path, candidate: &Path) -> bool {
    use std::path::Component;
    if !candidate.is_absolute()
        || candidate
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || !inside(home, candidate)
    {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(candidate) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // A reparse point in the leaf's place is a link the spawn would follow.
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
        let launchable = candidate
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["cmd", "bat", "exe", "com"].contains(&ext.to_ascii_lowercase().as_str())
            });
        if !launchable {
            return false;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    crate::private_path::check_ancestors(candidate).is_ok()
}

/// Whether `path` lies strictly inside `home`, component by component (ASCII
/// case folded on Windows, where the file system ignores case).
fn inside(home: &Path, path: &Path) -> bool {
    let fold = |part: std::path::Component<'_>| {
        let text = part.as_os_str().to_string_lossy().into_owned();
        if cfg!(windows) {
            text.to_ascii_lowercase()
        } else {
            text
        }
    };
    let home = home.components().map(fold).collect::<Vec<_>>();
    let path = path.components().map(fold).collect::<Vec<_>>();
    path.len() > home.len() && path[..home.len()] == home[..]
}

/// Why a send did not start. None of these reached T3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotStarted {
    /// The CLI found no running T3 server (§4.7): retried with backoff, never
    /// a fault.
    NoServer,
    /// The executor's own fault (§4.3): a failed spawn, the wrapper's
    /// "moved" refusal, an id this module refuses. The text names it.
    Fault(&'static str),
    /// The launch deadline passed before the spawn (§4.4): not a fault.
    Late,
}

/// What became of one send (§4.5's states after `spawning`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Exit 0 with the CLI's JSON naming the thread sent to.
    Sent {
        run_id: Option<String>,
    },
    /// T3 may have accepted it: never re-sent. The text says why.
    Unknown(&'static str),
    NotStarted(NotStarted),
    /// T3 refused the thread (gone or archived) or the CLI refused the id
    /// before any send. The text names which.
    Rejected(&'static str),
}

impl Outcome {
    /// The `host_report` state (§4.4).
    pub fn state(&self) -> &'static str {
        match self {
            Self::Sent { .. } => "sent",
            Self::Unknown(_) => "unknown",
            Self::NotStarted(_) => "not_started",
            Self::Rejected(_) => "rejected",
        }
    }

    /// The `host_report` error detail: why, for every state but `sent`.
    pub fn error(&self) -> Option<&'static str> {
        match self {
            Self::Sent { .. } => None,
            Self::Unknown(why) | Self::Rejected(why) => Some(why),
            Self::NotStarted(NotStarted::NoServer) => Some("no_server"),
            Self::NotStarted(NotStarted::Late) => Some("late"),
            Self::NotStarted(NotStarted::Fault(why)) => Some(why),
        }
    }
}

/// Map the CLI's exit and output to a state (§4.7, test 16). `code` is
/// `None` when the process ended without an exit code.
///
/// - Exit 0: stdout is one JSON object whose `threadId` is the id sent and
///   whose `delivery` is `started` or `queued`: `sent`. Anything else is
///   `unknown`, because the CLI said it succeeded.
/// - Exit 127: the wrapper's own refusal (T3 has moved): `not_started`, a
///   local fault.
/// - Exit 1 with empty stdout and exactly one stderr line (one trailing LF
///   or CRLF stripped, no other line break left), matched whole: not found,
///   archived or a refused id is `rejected`; no running server is
///   `not_started`; every other line is `unknown`.
/// - Every other exit is `unknown`.
pub fn map_outcome(code: Option<i32>, stdout: &[u8], stderr: &[u8], sent_id: &str) -> Outcome {
    match code {
        Some(0) => sent(stdout, sent_id),
        Some(127) => Outcome::NotStarted(NotStarted::Fault("cli_moved")),
        Some(1) => refusal(stdout, stderr, sent_id),
        Some(_) => Outcome::Unknown("unmapped_exit"),
        None => Outcome::Unknown("no_exit_code"),
    }
}

fn sent(stdout: &[u8], sent_id: &str) -> Outcome {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(stdout) else {
        return Outcome::Unknown("unreadable_success");
    };
    let Some(object) = value.as_object() else {
        return Outcome::Unknown("unreadable_success");
    };
    if object.get("threadId").and_then(|id| id.as_str()) != Some(sent_id) {
        return Outcome::Unknown("other_thread");
    }
    if !matches!(
        object
            .get("delivery")
            .and_then(|delivery| delivery.as_str()),
        Some("started" | "queued")
    ) {
        return Outcome::Unknown("unknown_delivery");
    }
    let run_id = object
        .get("runId")
        .and_then(|run| run.as_str())
        // The class the daemon's `host_report` admits: an id outside it would
        // get the whole report refused, so it is dropped instead.
        .filter(|run| {
            !run.is_empty()
                && run.len() <= RUN_ID_MAX
                && run.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':' | b'%')
                })
        })
        .map(str::to_owned);
    Outcome::Sent { run_id }
}

fn refusal(stdout: &[u8], stderr: &[u8], sent_id: &str) -> Outcome {
    if !stdout.is_empty() {
        return Outcome::Unknown("unmapped_refusal");
    }
    let Ok(text) = std::str::from_utf8(stderr) else {
        return Outcome::Unknown("unmapped_refusal");
    };
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    if line.contains(['\r', '\n']) {
        return Outcome::Unknown("unmapped_refusal");
    }
    if line == format!("Thread {sent_id} was not found.") {
        return Outcome::Rejected("thread_not_found");
    }
    if line == format!("Thread {sent_id} is archived and cannot receive messages.") {
        return Outcome::Rejected("thread_archived");
    }
    if line == format!("'{sent_id}' is not a thread id.") {
        return Outcome::Rejected("thread_id_refused");
    }
    // `<base dir>` is matched only on the fixed text around it.
    if let Some(rest) = line.strip_prefix("No running T3 Code server uses ")
        && let Some(base) = rest.strip_suffix(". Start T3 Code, then retry.")
        && !base.is_empty()
    {
        return Outcome::NotStarted(NotStarted::NoServer);
    }
    // "Could not reach the T3 Code server at …" can follow a request T3
    // accepted, so it is unknown like every line this module does not know.
    Outcome::Unknown("unmapped_refusal")
}

/// Run one send: `<cli> thread send --json <thread_id> -` with [`notice`]
/// on stdin, inside the doorbell's containment (a Windows job object, a
/// POSIX session), with no `PSEUDOLIFE_*` variable in its environment, and
/// killed with its tree after `timeout`. It starts only while `deadline` has
/// not passed. `cancel` (the shim shutting down) kills a running send, whose
/// fate is then `unknown`.
///
/// The caller owns the task this runs in, so a cancelled MCP request does
/// not cancel it (§4.4).
pub async fn send(
    cli: &Path,
    thread_id: &str,
    count: u64,
    deadline: tokio::time::Instant,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Outcome {
    if !valid_thread_id(thread_id) {
        return Outcome::NotStarted(NotStarted::Fault("thread_id"));
    }
    if count == 0 {
        return Outcome::NotStarted(NotStarted::Fault("count"));
    }
    // Shutting down before the spawn is not a fault (§4.3): the daemon
    // retries the ring, and a closing originator is never suspended for it.
    if cancel.is_cancelled() {
        return Outcome::NotStarted(NotStarted::Late);
    }
    if tokio::time::Instant::now() > deadline {
        return Outcome::NotStarted(NotStarted::Late);
    }
    // On Windows a `.cmd` runs through `cmd.exe`, which starts even when the
    // file is gone and then fails with a line this module does not know
    // (`unknown`). Look again just before the spawn, so a CLI removed since
    // it was resolved is the executor's own fault, not an unconfirmed send.
    if !std::fs::symlink_metadata(cli).is_ok_and(|meta| meta.file_type().is_file()) {
        return Outcome::NotStarted(NotStarted::Fault("no_cli"));
    }
    match process::run(cli, Some(notice(count)), timeout, cancel, thread_id).await {
        Ok((code, stdout, stderr)) => map_outcome(code, &stdout, &stderr, thread_id),
        Err(outcome) => outcome,
    }
}

type Output = (Option<i32>, Vec<u8>, Vec<u8>);

// Request no messages. Ignore unrelated metadata and reject ambiguous replies.

#[derive(serde::Deserialize)]
struct Show {
    thread: Thread,
    messages: [(); 0],
    error: (),
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    thread_id: String,
    status: String,
    active_run_id: String,
    latest_run_id: String,
    pending_request_count: u64,
    #[serde(default)]
    blocked_on_thread_wait: bool,
    archived: bool,
    settled: bool,
    snoozed: bool,
}

fn running(stdout: &[u8], id: &str) -> bool {
    if stdout.len() >= OUTPUT_LIMIT {
        return false;
    }
    let Ok(Show {
        thread,
        messages: [],
        error: (),
    }) = serde_json::from_slice(stdout)
    else {
        return false;
    };
    thread.thread_id == id
        && thread.status == "running"
        && !thread.active_run_id.trim().is_empty()
        && thread.active_run_id == thread.latest_run_id
        && thread.pending_request_count == 0
        && !thread.blocked_on_thread_wait
        && !thread.archived
        && !thread.settled
        && !thread.snoozed
}

pub(super) async fn busy(cli: &Path, thread_id: &str, cancel: &CancellationToken) -> bool {
    if cancel.is_cancelled()
        || !valid_thread_id(thread_id)
        || !std::fs::symlink_metadata(cli).is_ok_and(|meta| meta.file_type().is_file())
    {
        return false;
    }
    match process::run(cli, None, Duration::from_secs(2), cancel, thread_id).await {
        Ok((Some(0), stdout, stderr)) if stderr.is_empty() => running(&stdout, thread_id),
        _ => false,
    }
}

/// The send's command line and environment: fixed words and the checked
/// thread id, every `PSEUDOLIFE_*` variable removed (the bearer among
/// them), all three streams piped.
fn configure(command: &mut tokio::process::Command, thread_id: &str, send: bool) {
    if send {
        command.args(["thread", "send", "--json", thread_id, "-"]);
    } else {
        command.args(["thread", "show", "--messages", "0", "--json", thread_id]);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(false);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_uppercase()
            .starts_with("PSEUDOLIFE_")
        {
            command.env_remove(key);
        }
    }
}

/// Read at most [`OUTPUT_LIMIT`] bytes, then keep draining so the child
/// never blocks on a full pipe.
async fn read_bounded(stream: Option<impl AsyncRead + Unpin>) -> Vec<u8> {
    let mut kept = Vec::new();
    let Some(mut stream) = stream else {
        return kept;
    };
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let room = OUTPUT_LIMIT.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..read.min(room)]);
            }
        }
    }
    kept
}

/// Write the notice and close stdin. A CLI that exits without reading it
/// closes the pipe; that is its answer to judge, not a failure here.
async fn feed(stdin: Option<tokio::process::ChildStdin>, text: Option<String>) {
    if let (Some(mut stdin), Some(text)) = (stdin, text) {
        let _ = stdin.write_all(text.as_bytes()).await;
        let _ = stdin.write_all(b"\n").await;
        let _ = stdin.shutdown().await;
    }
}

#[cfg(windows)]
mod process {
    use super::*;
    use crate::board::doorbell::windows_process::QueueProcess;

    pub(super) async fn run(
        cli: &Path,
        text: Option<String>,
        timeout: Duration,
        cancel: &CancellationToken,
        thread_id: &str,
    ) -> Result<Output, Outcome> {
        let mut command = tokio::process::Command::new(cli);
        configure(&mut command, thread_id, text.is_some());
        let mut process = match QueueProcess::spawn(&mut command).await {
            Ok(process) => process,
            Err(failure) if failure.unstarted => {
                return Err(Outcome::NotStarted(NotStarted::Fault("spawn_failed")));
            }
            Err(_) => return Err(Outcome::Unknown("spawn_uncertain")),
        };
        let child = process.child_mut();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let out = tokio::spawn(read_bounded(stdout));
        let err = tokio::spawn(read_bounded(stderr));
        let finished = tokio::select! {
            _ = cancel.cancelled() => None,
            result = tokio::time::timeout(timeout, async {
                let ((), status) = tokio::join!(feed(stdin, text), process.wait());
                status
            }) => Some(result),
        };
        let status = match finished {
            Some(Ok(Ok(status))) => status,
            Some(Ok(Err(_))) => {
                process.kill().await;
                return Err(Outcome::Unknown("wait_failed"));
            }
            Some(Err(_)) => {
                process.kill().await;
                return Err(Outcome::Unknown("timeout"));
            }
            None => {
                process.kill().await;
                return Err(Outcome::Unknown("shutting_down"));
            }
        };
        let (stdout, stderr) = drained(out, err).await;
        Ok((status.code(), stdout, stderr))
    }
}

#[cfg(unix)]
mod process {
    use super::*;
    use process_wrap::tokio::*;

    pub(super) async fn run(
        cli: &Path,
        text: Option<String>,
        timeout: Duration,
        cancel: &CancellationToken,
        thread_id: &str,
    ) -> Result<Output, Outcome> {
        let mut command =
            CommandWrap::with_new(cli, |command| configure(command, thread_id, text.is_some()));
        command.wrap(ProcessSession);
        command.wrap(crate::board::doorbell::posix_process::ExecveOnly);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) if crate::board::doorbell::definitely_unstarted(&error) => {
                return Err(Outcome::NotStarted(NotStarted::Fault("spawn_failed")));
            }
            Err(_) => return Err(Outcome::Unknown("spawn_uncertain")),
        };
        let stdin = child.stdin().take();
        let stdout = child.stdout().take();
        let stderr = child.stderr().take();
        let out = tokio::spawn(read_bounded(stdout));
        let err = tokio::spawn(read_bounded(stderr));
        let finished = tokio::select! {
            _ = cancel.cancelled() => None,
            result = tokio::time::timeout(timeout, async {
                // Only the leader, as the doorbell waits: a descendant the
                // CLI leaves running is the session's to end, by the kill.
                let ((), status) = tokio::join!(feed(stdin, text), child.inner_mut().wait());
                status
            }) => Some(result),
        };
        let status = match finished {
            Some(Ok(Ok(status))) => status,
            other => {
                #[cfg(target_os = "linux")]
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    crate::board::doorbell::posix_process::kill_cancelled_group(child.as_mut()),
                )
                .await;
                #[cfg(not(target_os = "linux"))]
                let _ =
                    tokio::time::timeout(Duration::from_secs(5), Box::into_pin(child.kill())).await;
                return Err(Outcome::Unknown(match other {
                    Some(Ok(Err(_))) => "wait_failed",
                    Some(Err(_)) => "timeout",
                    _ => "shutting_down",
                }));
            }
        };
        let (stdout, stderr) = drained(out, err).await;
        Ok((status.code(), stdout, stderr))
    }
}

/// The two readers' results, waiting at most [`DRAIN_GRACE`] for each after
/// the CLI exited. A reader still blocked (a descendant holds the pipe)
/// gives nothing, which [`map_outcome`] then judges as `unknown`.
async fn drained(
    out: tokio::task::JoinHandle<Vec<u8>>,
    err: tokio::task::JoinHandle<Vec<u8>>,
) -> (Vec<u8>, Vec<u8>) {
    let grace = tokio::time::sleep(DRAIN_GRACE);
    tokio::pin!(grace);
    let mut out = out;
    let mut err = err;
    let stdout = tokio::select! {
        result = &mut out => result.unwrap_or_default(),
        _ = &mut grace => { out.abort(); Vec::new() }
    };
    let stderr = tokio::select! {
        result = &mut err => result.unwrap_or_default(),
        _ = &mut grace => { err.abort(); Vec::new() }
    };
    (stdout, stderr)
}

#[cfg(test)]
#[path = "t3_exec_tests.rs"]
mod tests;
