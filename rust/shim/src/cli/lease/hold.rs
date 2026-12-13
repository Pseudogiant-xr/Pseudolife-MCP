use super::{
    args::Args,
    board::{self, Board, Failure},
    json::Value,
    lock::{self, Lock},
    repr,
    run::{Deadline, RunError, Stops, wait_lock},
    say, view,
};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{sync::watch, time::Instant};

#[cfg(unix)]
fn proc_stat_is_zombie(stat: std::io::Result<Vec<u8>>) -> bool {
    stat.ok().and_then(|stat| {
        // The comm field can contain non-UTF-8 bytes and right parentheses.
        // Python replaces undecodable bytes; the state after the last ')' is ASCII.
        String::from_utf8_lossy(&stat)
            .rsplit_once(')')
            .map(|(_, tail)| tail.trim_start().starts_with('Z'))
    }) == Some(true)
}

/// Probe another process without signalling or acquiring ownership of it.
#[cfg_attr(windows, allow(unsafe_code))]
pub(crate) fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, WAIT_TIMEOUT},
            System::Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                WaitForSingleObject,
            },
        };
        // Only query and synchronize rights: opening/closing this handle never
        // terminates the process (unlike a Windows signal-zero emulation).
        unsafe {
            let handle = OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            if handle.is_null() {
                return GetLastError() == ERROR_ACCESS_DENIED;
            }
            let alive = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
            CloseHandle(handle);
            alive
        }
    }
    #[cfg(unix)]
    {
        let Some(pid_value) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        match rustix::process::test_kill_process(pid_value) {
            Err(rustix::io::Errno::SRCH) => return false,
            Err(rustix::io::Errno::PERM) => return true,
            _ => (),
        }
        // A Linux zombie has exited even while its parent has not reaped it.
        !proc_stat_is_zombie(std::fs::read(format!("/proc/{pid}/stat")))
    }
}
fn park_field<'a>(agent: &'a Value, field: &str) -> &'a Value {
    let flat = &agent[format!("park_{field}")];
    if flat.is_null() {
        &agent["park"][field]
    } else {
        flat
    }
}
/// Whether this Claude Code process's host record names `id` on both lines,
/// the test for the id its own board row carries. The plugin's hooks keep
/// `claude-<CLAUDE_PID>.host` in the digest directory: line 1 the hash of
/// the id they take the process's shim to have registered under (its row's
/// episode, fixed for the shim's life), line 2 the hash of the session they
/// last wrote the record for. `/clear` and `/resume` move the id a tool
/// shell inherits away from the shim's, and another live process may hold a
/// row under the id moved to; a move the hooks proved carries line 1
/// forward, so after a move away the lines differ. No record (no plugin,
/// another host) proves nothing. Equal lines are not proof when line 1 came
/// from a session start or switch whose record the hooks wrote without
/// proof, through every later carry of it: such a write puts the new
/// session's id on both lines although the shim may have registered under
/// another (the #2390 residual, see `launcher`).
fn own_claude_session(id: &str, lookup: &impl Fn(&str) -> Option<String>) -> bool {
    let Some(pid) = lookup("CLAUDE_PID")
        .filter(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
    else {
        return false;
    };
    let root = lookup("PSEUDOLIFE_DIGEST_DIR")
        .filter(|dir| !dir.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            crate::credentials::python_home_with(|key| lookup(key).map(Into::into))
                .join(".pseudolife-mcp")
                .join("digests")
        });
    let Ok(root) = crate::credentials::expand_user(&root) else {
        return false;
    };
    let record = root.join(format!("claude-{pid}.host"));
    if !std::fs::symlink_metadata(&record).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let Ok(file) = std::fs::File::open(&record) else {
        return false;
    };
    let mut raw = Vec::new();
    if std::io::Read::read_to_end(&mut std::io::Read::take(file, 256), &mut raw).is_err() {
        return false;
    }
    let key = crate::board::identity::hex_hash(id.as_bytes());
    let mut lines = raw.split(|b| *b == b'\n');
    lines.next() == Some(key.as_bytes()) && lines.next() == Some(key.as_bytes())
}
/// The board episode of the session that started this hold, from an identity
/// the launcher already has: `PSEUDOLIFE_LEASE_LAUNCHER` (set by a launcher
/// that crosses SSH or WSL), else the one host session id this process
/// inherited (`CLAUDE_CODE_SESSION_ID`, only when this process's host
/// record names it on both lines, or `CODEX_THREAD_ID`). Both hosts
/// present (a Claude id beside either Codex marker, `CODEX_THREAD_ID` or
/// `CODEX_SESSION_ID`) means a session of one host started inside the other,
/// so which one launched the run is unknown and nobody is identified;
/// `CODEX_SESSION_ID` alone names no board episode, so it identifies nobody.
fn launcher(lookup: impl Fn(&str) -> Option<String>) -> Option<String> {
    let given = |key: &str| {
        lookup(key)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    if let Some(explicit) = given("PSEUDOLIFE_LEASE_LAUNCHER") {
        return Some(explicit);
    }
    let codex = given("CODEX_THREAD_ID");
    let codex_marker = codex.is_some() || given("CODEX_SESSION_ID").is_some();
    match (given("CLAUDE_CODE_SESSION_ID"), codex) {
        // Known residual (#2390, the conductor's ruling): after a session
        // start or switch whose host record the hooks wrote without proof,
        // the record names the inherited id on both lines although this
        // process's row may carry another, so a live row carrying that id is
        // skipped: a row carries the id its shim started under, so its
        // process may have moved on to another session. The Stop gate and
        // `wait-mail` key on the same record and share the gap; the
        // identity-layer fix covering all three is #2399.
        (Some(claude), None) if !codex_marker && own_claude_session(&claude, &lookup) => {
            Some(claude)
        }
        (None, Some(thread)) => Some(thread),
        _ => None,
    }
}
fn concerned(agent: &Value, name: &str, project: &str, launcher: Option<&str>, now: f64) -> bool {
    if agent["lifecycle"] == "revoked"
        || (!project.is_empty()
            && agent["project"].as_str().unwrap_or("").to_lowercase() != project.to_lowercase())
    {
        return false;
    }
    if !park_field(agent, "reason").is_null()
        && !park_field(agent, "expires")
            .as_f64()
            .is_some_and(|expiry| expiry <= now)
    {
        let clear = park_field(agent, "clear_by");
        if clear.as_str() == Some(name)
            || clear
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(name)))
        {
            return true;
        }
    }
    // The session that started the run shows the resource in its status
    // because of this very run, so the status match does not mail it; a park
    // naming the lease (above) is a wake it asked for and still counts.
    if launcher.is_some_and(|id| agent["episode"].as_str() == Some(id)) {
        return false;
    }
    if !live(agent) {
        return false;
    }
    let status = agent["status"].as_str().unwrap_or("");
    for (start, _) in status
        .char_indices()
        .filter(|(_, c)| *c == 's' || *c == 'g')
    {
        if status[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let tail = &status[start..];
        if tail.starts_with("gpu=") {
            return true;
        }
        for token in ["suite=running", "suite=queued"] {
            if let Some(rest) = tail.strip_prefix(token)
                && !rest
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                return true;
            }
        }
    }
    false
}
fn live(agent: &Value) -> bool {
    agent["lifecycle"].is_null()
        || matches!(agent["lifecycle"].as_str(), Some("attached" | "registered"))
}
/// Whether the page shows a live row, other than this holder, carrying the
/// launcher's episode: a launcher with no such row has nothing to skip.
fn visible(peers: &[Value], own: &str, launcher: &str) -> bool {
    peers.iter().any(|agent| {
        agent["agent_id"] != own && live(agent) && agent["episode"].as_str() == Some(launcher)
    })
}
/// The launcher, once the daemon's count of live rows carrying its episode
/// (idle rows included, which the page leaves out) is exactly one. More
/// than one (a session resumed in two processes without saved board state,
/// another host's shim started under it) could hide a peer that did not
/// start the run, and no count (an older daemon) proves nothing. The page
/// and the count come from one snapshot, so a row that detaches between
/// them cannot make them disagree.
fn identified(candidate: Option<&str>, rows: Option<i64>) -> Option<&str> {
    candidate.filter(|_| rows == Some(1))
}
/// The peers one notice goes to: never this holder, at most 20.
fn recipients<'a>(
    peers: &'a [Value],
    own: &str,
    name: &str,
    project: &str,
    launcher: Option<&str>,
    now: f64,
) -> impl Iterator<Item = &'a Value> {
    peers
        .iter()
        .filter(move |agent| {
            agent["agent_id"] != own && concerned(agent, name, project, launcher, now)
        })
        .take(20)
}
struct Notice {
    name: String,
    launcher: Option<String>,
    project: String,
    worktree: String,
    pid: u32,
    expect: Option<u64>,
    held_since: f64,
}
impl Notice {
    fn text(&self, event: &str) -> String {
        let tail = if event == "acquired" {
            self.expect.map_or_else(
                || ", no expected end given".into(),
                |expect| {
                    format!(
                        ", expected end {} (in {})",
                        view::clock(self.held_since + expect as f64),
                        view::span(expect as f64)
                    )
                },
            )
        } else {
            format!(", held {}", view::span(view::now() - self.held_since))
        };
        format!(
            "LEASE {} {event}: pid {}, worktree {}{tail}. The OS lock is the truth; `pseudolife-mcp lease check {}` shows it. Automatic notice, no reply needed.",
            self.name, self.pid, self.worktree, self.name
        )
    }
    async fn announce(
        &self,
        board: &Board,
        event: &str,
        deadline: Instant,
        stopped: &watch::Receiver<Option<Instant>>,
    ) {
        let Some(own) = board.agent_id().await else {
            return;
        };
        if Instant::now() >= deadline {
            return;
        }
        let asked = self.launcher.as_deref();
        let listing = tokio::time::timeout_at(deadline, board.peers_and_rows(asked));
        // A hold that stops while its acquire notice is still listing peers
        // goes straight to its release (which has its own notice), as the
        // send loop below does, so a slow board cannot spend the release's
        // time on the acquire notice.
        let mut stopping = stopped.clone();
        let listed = if event == "acquired" {
            tokio::select! {
                listed = listing => listed,
                _ = async {
                    if stopping.wait_for(Option::is_some).await.is_err() {
                        std::future::pending::<()>().await;
                    }
                } => return,
            }
        } else {
            listing.await
        };
        let (peers, rows) = match listed {
            Ok(Ok(reply)) => reply,
            result => {
                let why = match result {
                    Ok(Err(failure)) => failure.text,
                    _ => "response timed out".into(),
                };
                say(&format!(
                    "lease: could not list the peers to tell about {} ({})",
                    repr(&self.name),
                    view::clean_text(&why, 240)
                ));
                return;
            }
        };
        let candidate = self
            .launcher
            .as_deref()
            .filter(|id| visible(&peers, &own, id));
        let launcher = identified(candidate, rows);
        let now = view::now();
        let text = self.text(event);
        let safe: String = self
            .name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .take(40)
            .collect();
        let mut failed = Vec::new();
        for agent in recipients(&peers, &own, &self.name, &self.project, launcher, now) {
            if Instant::now() >= deadline || (event == "acquired" && stopped.borrow().is_some()) {
                break;
            }
            let to = agent["agent_id"].as_str().expect("admitted peer address");
            let prefix: String = to.chars().take(8).collect();
            let request_id: String = format!(
                "lease-{event}-{safe}-{}-{}-{prefix}",
                self.pid, self.held_since as u64
            )
            .chars()
            .take(120)
            .collect();
            let sent = tokio::time::timeout_at(deadline, board.send(to, &text, &request_id)).await;
            let why = match sent {
                Ok(Ok(())) => continue,
                Ok(Err(failure)) => failure.text,
                Err(_) => "response timed out".into(),
            };
            failed.push(format!(
                "{} ({})",
                view::clean_text(&prefix, 120),
                view::clean_text(&why, 80)
            ));
        }
        if !failed.is_empty() {
            say(&format!(
                "lease: could not tell {} peer(s) about {}: {}",
                failed.len(),
                repr(&self.name),
                failed.join("; ")
            ));
        }
    }
}
struct Mirror {
    stop: watch::Sender<Option<Instant>>,
    task: tokio::task::JoinHandle<()>,
}
impl Mirror {
    fn start(connection: Result<Arc<Board>, Failure>, args: Arc<Args>, directory: &Path) -> Self {
        let label = lock::instance_id(directory).map_or_else(
            || "lease-hold".into(),
            |stamp| format!("lease-hold@{stamp}"),
        );
        let worktree = if args.worktree.is_empty() {
            std::env::current_dir().unwrap_or_default()
        } else {
            args.worktree.clone().into()
        };
        let notice = Notice {
            name: args.name.clone().unwrap_or_default(),
            launcher: launcher(|key| {
                args.environment
                    .lookup(key)
                    .and_then(|value| value.into_string().ok())
            }),
            project: view::printable(
                &std::env::var("PSEUDOLIFE_AGENT_PROJECT").unwrap_or_default(),
            ),
            worktree: match worktree.components().next_back() {
                Some(std::path::Component::Normal(name)) => name.to_string_lossy().into_owned(),
                Some(std::path::Component::ParentDir) => "..".into(),
                _ => args.worktree.clone(),
            },
            pid: args.while_pid.expect("parsed process id"),
            expect: args.expect,
            held_since: view::now(),
        };
        let (stop, mut stopped) = watch::channel(None);
        let task = tokio::spawn(async move {
            let board = match connection {
                Ok(board) => board,
                Err(failure) => {
                    say(&format!(
                        "lease: board skipped: {}; {} is held by the local lock alone",
                        failure.text,
                        repr(&notice.name)
                    ));
                    return;
                }
            };
            let interval = Duration::from_secs_f64(args.ttl as f64 / 3.0);
            let mut failing_since = None;
            let mut warned = false;
            let mut announced = false;
            let mut first = true;
            let mut usable = true;
            loop {
                if stopped.borrow().is_some() {
                    break;
                }
                let call = async {
                    for retry in 0..2 {
                        let task: String = format!("{}: pid {}", notice.name, notice.pid)
                            .chars()
                            .take(120)
                            .collect();
                        let status: String = format!(
                            "lease:{} pid {} {}",
                            notice.name, notice.pid, notice.worktree
                        )
                        .chars()
                        .map(|c| if c.is_control() { '?' } else { c })
                        .take(240)
                        .collect();
                        let reply = async {
                            board
                                .register_as(&task, &notice.project, &label, &status)
                                .await?;
                            board.lease(&args).await
                        }
                        .await;
                        if retry == 0
                            && reply.as_ref().is_err_and(|failure| {
                                matches!(
                                    failure.code.as_deref(),
                                    Some("instance_not_found" | "invalid_credential")
                                )
                            })
                            && board.agent_id().await.is_some()
                        {
                            board.forget().await;
                            continue;
                        }
                        return reply;
                    }
                    unreachable!("two registration attempts")
                };
                let result = tokio::select! { _=stopped.changed()=>break, result=call=>result };
                let mut delay = interval;
                match result {
                    Ok(reply) => {
                        failing_since = None;
                        if reply["state"] != "held" && !warned {
                            warned = true;
                            if first {
                                let now = view::now();
                                let who = if reply["holder"].is_object() {
                                    view::holder(&reply["holder"], now)
                                        + &view::expected(
                                            &reply["holder"]["expected_end"],
                                            now,
                                            false,
                                        )
                                } else {
                                    "nobody the board names".into()
                                };
                                say(&format!(
                                    "lease: the board shows {} held by {who}; this process holds the OS lock, which is the truth, and carries on; the board lease follows when that hold frees or expires",
                                    repr(&notice.name)
                                ));
                            } else {
                                say(&format!(
                                    "lease: warning: the board no longer shows this process holding {}; the local lock, which is what excludes, is still held",
                                    repr(&notice.name)
                                ));
                            }
                        }
                    }
                    Err(failure) if failure.transient => {
                        let since = *failing_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= Duration::from_secs(120) {
                            say(&format!(
                                "lease: board skipped: the board kept failing for {} ({}); {} is held by the local lock alone",
                                view::span(since.elapsed().as_secs_f64()),
                                failure.text,
                                repr(&notice.name)
                            ));
                            usable = false;
                            break;
                        }
                        if !first {
                            delay = delay.min(Duration::from_secs(5));
                        }
                    }
                    Err(failure) => {
                        say(&format!(
                            "lease: board skipped: {}; {} is held by the local lock alone",
                            failure.text,
                            repr(&notice.name)
                        ));
                        usable = false;
                        break;
                    }
                }
                if first && stopped.borrow().is_none() {
                    notice
                        .announce(
                            &board,
                            "acquired",
                            Instant::now() + Duration::from_secs(30),
                            &stopped,
                        )
                        .await;
                    announced = true;
                }
                first = false;
                tokio::select! { _=stopped.changed()=>break, _=tokio::time::sleep(delay)=>() }
            }
            // The caller has released the local lock before waking this task.
            if !usable {
                return;
            }
            let deadline = stopped
                .borrow()
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(20));
            if Instant::now() < deadline {
                let _ = tokio::time::timeout_at(deadline, board.release(&notice.name)).await;
            }
            if announced {
                notice
                    .announce(&board, "released", deadline, &stopped)
                    .await;
            }
        });
        Self { stop, task }
    }
    async fn stop(mut self) {
        let _ = self
            .stop
            .send(Some(Instant::now() + Duration::from_secs(20)));
        if tokio::time::timeout(Duration::from_secs(21), &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
            let _ = self.task.await;
        }
    }
}
pub async fn hold(args: Args) -> i32 {
    let pid = args.while_pid.expect("parsed process id");
    let name = args.name.clone().unwrap_or_default();
    if !pid_alive(pid) {
        say(&format!(
            "lease: pid {pid} is already gone; nothing to hold {} for",
            repr(&name)
        ));
        return 0;
    }
    if args.timeout.is_some_and(|seconds| !seconds.is_finite()) {
        say("lease: timeout is out of range");
        return 1;
    }
    let deadline = args.timeout.map(|seconds| Deadline {
        start: Instant::now(),
        seconds,
    });
    let mut stops = match Stops::new() {
        Ok(stops) => stops,
        Err(_) => {
            say("lease: cannot install stop handlers");
            return 71;
        }
    };
    let directory = lock::directory();
    let mut lock = Lock::new(directory.join(lock::file_name(&name)));
    let args = Arc::new(args);
    let mut mirror = None;
    let work = async {
        wait_lock(&mut lock, &name, deadline, false).await?;
        let connection = board::connect_hold(args.no_board, &args.environment);
        mirror = Some(Mirror::start(connection, args.clone(), &directory));
        while pid_alive(pid) {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(0)
    };
    let result = tokio::select! { result=work=>result, signal=stops.wait()=>{
        let what=match signal { 2=>"interrupted", 15=>"stopped by SIGTERM", _=>"stopped by SIGHUP" };
        say(&format!("lease: {what}; releasing {} (pid {pid} is left running)", repr(&name)));
        Ok(128+signal)
    } };
    // Never signal PID. Local exclusion ends before bounded board cleanup.
    lock.release();
    if let Some(mirror) = mirror {
        mirror.stop().await;
    }
    match result {
        Ok(code) => code,
        Err(RunError::TimedOut) => {
            say(&format!(
                "lease: gave up waiting for {} after {} (--timeout); nothing is held",
                repr(&name),
                view::span(args.timeout.unwrap_or(0.0))
            ));
            75
        }
        Err(RunError::Lock(message)) => {
            say(&message);
            71
        }
        Err(RunError::RefusedInput(message)) => {
            say(&format!("lease: {message}"));
            1
        }
        Err(RunError::CannotRun(_, _)) => unreachable!("hold never starts a child"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// #2390 review: a hold stopped while its acquire notice still waits on
    /// a slow board's peer list goes on to its release at once, so the
    /// release notice keeps its time; a release notice still waits for its
    /// own list. Off Windows, as `board::stub` says.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_stopping_hold_does_not_wait_on_its_acquire_listing() {
        use super::super::board::stub;
        use super::super::json::json;
        let notice = Notice {
            name: "full-suite".into(),
            launcher: Some("session-a".into()),
            project: "p".into(),
            worktree: "w".into(),
            pid: 1,
            expect: None,
            held_since: 0.0,
        };
        let empty = |_: &str| {
            (
                200,
                json!({"agents": [], "truncated": false, "episode_rows": 0}),
            )
        };
        // The answer is held far past the stop, so only cancelling ends the
        // listing in time.
        let (board, bodies) = stub::board(empty, Duration::from_secs(30), true).await;
        let (stop, stopped) = watch::channel(None);
        let announce = notice.announce(
            &board,
            "acquired",
            Instant::now() + Duration::from_secs(60),
            &stopped,
        );
        tokio::pin!(announce);
        let in_flight = async {
            while bodies.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            _ = &mut announce => panic!("the acquire notice ended before the stop"),
            seen = tokio::time::timeout(Duration::from_secs(10), in_flight) => {
                seen.expect("the stub never received the acquire listing");
            }
        }
        stop.send(Some(Instant::now() + Duration::from_secs(20)))
            .unwrap();
        // Well inside the board client's five-second request timeout, so a
        // listing that was not cancelled cannot end in time by timing out.
        tokio::time::timeout(Duration::from_secs(2), announce)
            .await
            .expect("the acquire listing outlived the stop");

        // Near-miss: the release notice, sent after the stop, waits for its
        // list as before.
        let slow = Duration::from_millis(300);
        let (board, bodies) = stub::board(empty, slow, true).await;
        let started = Instant::now();
        notice
            .announce(
                &board,
                "released",
                Instant::now() + Duration::from_secs(20),
                &stopped,
            )
            .await;
        assert!(started.elapsed() >= slow, "{:?}", started.elapsed());
        assert_eq!(bodies.lock().unwrap().len(), 1);
    }
    /// #2390 final review: the notice itself skips the launcher's row only
    /// when the daemon counts one row carrying its episode; two rows, no
    /// count, or an older daemon refusing the parameter mail both, and the
    /// peer is mailed every time. Off Windows, as `board::stub` says.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn the_notice_skips_the_launcher_only_on_a_count_of_one() {
        use super::super::board::stub;
        use super::super::json::{self, json};
        fn page(rows: Value) -> (u16, Value) {
            (
                200,
                json!({"agents": [
                    {"agent_id":"launcher-row","episode":"session-a","project":"p","status":"suite=running"},
                    {"agent_id":"peer-row","episode":"session-b","project":"p","status":"suite=running"}
                ], "truncated": false, "episode_rows": rows}),
            )
        }
        fn sent(body: &str) -> Option<(u16, Value)> {
            body.contains("\"to\"").then(|| (200, json!({"ok": true})))
        }
        type Answer = fn(&str) -> (u16, Value);
        let cases: [(&str, Option<&str>, Answer, &[&str]); 5] = [
            (
                "one row",
                Some("session-a"),
                |b| sent(b).unwrap_or_else(|| page(json!(1))),
                &["peer-row"],
            ),
            (
                "two rows",
                Some("session-a"),
                |b| sent(b).unwrap_or_else(|| page(json!(2))),
                &["launcher-row", "peer-row"],
            ),
            (
                "no count",
                Some("session-a"),
                |b| sent(b).unwrap_or_else(|| page(Value::Null)),
                &["launcher-row", "peer-row"],
            ),
            (
                "older daemon",
                Some("session-a"),
                |b| {
                    sent(b).unwrap_or_else(|| {
                        if b.contains("episode") {
                            (400, json!({"error": "unexpected_parameter"}))
                        } else {
                            page(Value::Null)
                        }
                    })
                },
                &["launcher-row", "peer-row"],
            ),
            (
                "no launcher",
                None,
                |b| sent(b).unwrap_or_else(|| page(json!(1))),
                &["launcher-row", "peer-row"],
            ),
        ];
        let (_stop, stopped) = watch::channel(None);
        for (case, launcher, answer, expected) in cases {
            let notice = Notice {
                name: "full-suite".into(),
                launcher: launcher.map(str::to_owned),
                project: "p".into(),
                worktree: "w".into(),
                pid: 1,
                expect: None,
                held_since: 0.0,
            };
            let (board, bodies) = stub::board(answer, Duration::ZERO, true).await;
            notice
                .announce(
                    &board,
                    "acquired",
                    Instant::now() + Duration::from_secs(20),
                    &stopped,
                )
                .await;
            let told: Vec<String> = bodies
                .lock()
                .unwrap()
                .iter()
                .filter_map(|body| json::from_slice(body.as_bytes()).ok())
                .filter_map(|body: Value| body["to"].as_str().map(str::to_owned))
                .collect();
            assert_eq!(told, expected, "{case}");
        }
    }
    #[test]
    fn peer_selection_keeps_live_status_and_unexpired_clearers_only() {
        use super::super::json::json;
        for status in [
            "suite=running",
            "suite=queued",
            "gpu=idle",
            "x suite=running.",
        ] {
            assert!(concerned(
                &json!({"project":"PROJECT","status":status}),
                "resource",
                "project",
                None,
                100.0
            ));
        }
        for status in [
            "xsuite=running",
            "suite=running_extra",
            "suite=done",
            "agpu=busy",
        ] {
            assert!(!concerned(
                &json!({"status":status}),
                "resource",
                "",
                None,
                100.0
            ));
        }
        let mut parked = json!({"project":"project","lifecycle":"detached","park":{"reason":"needs_resource","clear_by":["resource"],"expires":101}});
        assert!(concerned(&parked, "resource", "project", None, 100.0));
        parked["park"]["expires"] = json!(100);
        assert!(!concerned(&parked, "resource", "project", None, 100.0));
        parked["lifecycle"] = json!("revoked");
        parked["park"]["expires"] = json!(101);
        assert!(!concerned(&parked, "resource", "project", None, 100.0));
    }
    #[test]
    fn the_launching_session_is_not_told_about_its_own_run() {
        use super::super::json::json;
        // #2390: (a) the session that started the run and (b) another
        // session both show suite=running; only (b) is told.
        let peers = [
            json!({"agent_id":"launcher-row","episode":"session-a","project":"p","status":"suite=running"}),
            json!({"agent_id":"peer-row","episode":"session-b","project":"p","status":"suite=running"}),
            json!({"agent_id":"holder-row","episode":"","project":"p","status":"suite=running"}),
        ];
        let told = |launcher: Option<&str>| -> Vec<String> {
            recipients(&peers, "holder-row", "full-suite", "p", launcher, 100.0)
                .map(|agent| agent["agent_id"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(told(Some("session-a")), ["peer-row"]);
        // Near-miss: no launcher known, so both are told, as before.
        assert_eq!(told(None), ["launcher-row", "peer-row"]);
        // An identity that matches no row silences nobody.
        assert_eq!(told(Some("session-x")), ["launcher-row", "peer-row"]);
        // The launcher takes none of the 20 places.
        let mut crowd = vec![peers[0].clone()];
        for n in 0..25 {
            crowd.push(json!({"agent_id":format!("peer-{n}"),"episode":format!("e-{n}"),"status":"gpu=held"}));
        }
        let told: Vec<_> = recipients(&crowd, "holder-row", "gpu", "", Some("session-a"), 100.0)
            .map(|agent| agent["agent_id"].as_str().unwrap())
            .collect();
        assert_eq!(told.len(), 20);
        assert_eq!(told[0], "peer-0");
    }
    #[test]
    fn a_launcher_is_skipped_only_when_the_daemon_counts_one_row() {
        use super::super::json::json;
        let launcher =
            json!({"agent_id":"launcher-row","episode":"session-a","status":"suite=running"});
        let gone = json!({"agent_id":"gone-row","episode":"session-a","lifecycle":"detached"});
        let peer = json!({"agent_id":"peer-row","episode":"session-b","status":"gpu=held"});
        // A launcher is a candidate only when the page shows a live row with
        // the episode: a detached one or this holder's own row does not count.
        assert!(visible(
            std::slice::from_ref(&launcher),
            "holder-row",
            "session-a"
        ));
        assert!(!visible(&[gone, peer], "holder-row", "session-a"));
        assert!(!visible(&[launcher], "launcher-row", "session-a"));
        // #2390 review: a second live row with the episode, idle and so off
        // the page, could be a peer that did not start the run. Only a
        // daemon count of exactly one identifies the launcher; two, none,
        // or no answer (an older daemon) leaves it unknown.
        assert_eq!(identified(Some("session-a"), Some(1)), Some("session-a"));
        for rows in [Some(2), Some(0), None] {
            assert_eq!(identified(Some("session-a"), rows), None);
        }
        assert_eq!(identified(None, Some(1)), None);
    }
    #[test]
    fn a_launcher_parked_on_its_own_lease_is_still_told() {
        use super::super::json::json;
        let mut launcher = json!({"agent_id":"launcher-row","episode":"session-a","project":"p","status":"suite=running","park":{"reason":"waiting_peer","clear_by":"full-suite","expires":101}});
        assert!(concerned(
            &launcher,
            "full-suite",
            "p",
            Some("session-a"),
            100.0
        ));
        // Once that park has expired only the status rule is left, which
        // does not mail the launcher.
        launcher["park"]["expires"] = json!(100);
        assert!(!concerned(
            &launcher,
            "full-suite",
            "p",
            Some("session-a"),
            100.0
        ));
        assert!(concerned(&launcher, "full-suite", "p", None, 100.0));
    }

    /// Pins the documented #2390 residual: after a session start or switch
    /// the hooks could not prove, they write the new session's id ("s") on
    /// both lines while this process's row may carry another ("r": a startup
    /// id no hook saw, or the id before a switch whose handoff failed), and
    /// the tool shell inherits "s". So "s" is taken as the launcher although
    /// the row carries "r". A fix at the identity layer (#2399) changes this
    /// answer on purpose; `tests/test_wsl_suite_launcher.py` drives the real
    /// hook to the same record.
    #[test]
    fn an_unproven_start_or_switch_is_the_documented_residual() {
        let digests = std::env::temp_dir().join(format!(
            "w2390-residual-{}-{}",
            std::process::id(),
            view::now().to_bits()
        ));
        std::fs::create_dir_all(&digests).unwrap();
        let hash = |id: &str| crate::board::identity::hex_hash(id.as_bytes());
        std::fs::write(
            digests.join("claude-4242.host"),
            format!("{}\n{}\n", hash("s"), hash("s")),
        )
        .unwrap();
        let dir = digests.to_string_lossy().into_owned();
        let found = launcher(move |key| match key {
            "CLAUDE_CODE_SESSION_ID" => Some("s".into()),
            "CLAUDE_PID" => Some("4242".into()),
            "PSEUDOLIFE_DIGEST_DIR" => Some(dir.clone()),
            _ => None,
        });
        assert_eq!(found.as_deref(), Some("s"));
        std::fs::remove_dir_all(&digests).unwrap();
    }

    #[test]
    fn the_launcher_comes_from_one_unambiguous_identity() {
        // This process's host record, as the plugin's hooks write it:
        // CLAUDE_PID 4242's record names "c" on both lines.
        let digests = std::env::temp_dir().join(format!(
            "w2390-digests-{}-{}",
            std::process::id(),
            view::now().to_bits()
        ));
        std::fs::create_dir_all(&digests).unwrap();
        let hash = |id: &str| crate::board::identity::hex_hash(id.as_bytes());
        let record = |shim: &str, session: &str| {
            std::fs::write(
                digests.join("claude-4242.host"),
                format!("{}\n{}\n", hash(shim), hash(session)),
            )
            .unwrap();
        };
        record("c", "c");
        let dir = digests.to_string_lossy().into_owned();
        let from = |pairs: &[(&str, &str)]| {
            let mut pairs: Vec<(String, String)> = pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect();
            pairs.push(("PSEUDOLIFE_DIGEST_DIR".into(), dir.clone()));
            if !pairs.iter().any(|(key, _)| key == "CLAUDE_PID") {
                pairs.push(("CLAUDE_PID".into(), "4242".into()));
            }
            launcher(move |key| {
                pairs
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value.clone())
            })
        };
        assert_eq!(from(&[]), None);
        assert_eq!(
            from(&[("CLAUDE_CODE_SESSION_ID", " c ")]).as_deref(),
            Some("c")
        );
        // #2390 final review: a Claude id counts only when this process's
        // host record names it on both lines. No record, another process's
        // pid, or no pid proves nothing.
        assert_eq!(
            from(&[("CLAUDE_CODE_SESSION_ID", "c"), ("CLAUDE_PID", "4243")]),
            None
        );
        assert_eq!(
            from(&[("CLAUDE_CODE_SESSION_ID", "c"), ("CLAUDE_PID", "")]),
            None
        );
        assert_eq!(
            from(&[("CLAUDE_CODE_SESSION_ID", "c"), ("CLAUDE_PID", "42x")]),
            None
        );
        // After /clear or /resume the inherited id moved away from the id the
        // shim registered under: another process may hold that row.
        record("s", "c");
        assert_eq!(from(&[("CLAUDE_CODE_SESSION_ID", "c")]), None);
        // A record still written for the session before the move.
        record("c", "s");
        assert_eq!(from(&[("CLAUDE_CODE_SESSION_ID", "c")]), None);
        // A directory where the record should be.
        std::fs::remove_file(digests.join("claude-4242.host")).unwrap();
        std::fs::create_dir(digests.join("claude-4242.host")).unwrap();
        assert_eq!(from(&[("CLAUDE_CODE_SESSION_ID", "c")]), None);
        std::fs::remove_dir(digests.join("claude-4242.host")).unwrap();
        record("c", "c");
        assert_eq!(from(&[("CODEX_THREAD_ID", "x")]).as_deref(), Some("x"));
        // A session of one host started inside the other: unknown.
        assert_eq!(
            from(&[("CLAUDE_CODE_SESSION_ID", "c"), ("CODEX_THREAD_ID", "x")]),
            None
        );
        // Either Codex marker counts as the other host; the session id
        // alone names no board episode.
        assert_eq!(
            from(&[("CLAUDE_CODE_SESSION_ID", "c"), ("CODEX_SESSION_ID", "s")]),
            None
        );
        assert_eq!(from(&[("CODEX_SESSION_ID", "s")]), None);
        assert_eq!(
            from(&[("CODEX_SESSION_ID", "s"), ("CODEX_THREAD_ID", "x")]).as_deref(),
            Some("x")
        );
        assert_eq!(
            from(&[
                ("PSEUDOLIFE_LEASE_LAUNCHER", "e"),
                ("CLAUDE_CODE_SESSION_ID", "c"),
                ("CODEX_THREAD_ID", "x")
            ])
            .as_deref(),
            Some("e")
        );
        assert_eq!(
            from(&[
                ("PSEUDOLIFE_LEASE_LAUNCHER", " "),
                ("CLAUDE_CODE_SESSION_ID", "\t")
            ]),
            None
        );
        std::fs::remove_dir_all(&digests).unwrap();
    }
    #[test]
    fn probe_current_process_is_read_only() {
        assert!(pid_alive(std::process::id()));
        assert!(pid_alive(std::process::id()));
    }
    #[test]
    #[cfg(unix)]
    fn proc_state_survives_non_utf8_comm_and_embedded_right_parentheses() {
        for comm in [b"owner".as_slice(), b"owner)\xffproc", b"Z)R)\xff"] {
            for state in [b'S', b'R', b'Z'] {
                let mut stat = b"123 (".to_vec();
                stat.extend_from_slice(comm);
                stat.extend_from_slice(b") ");
                stat.push(state);
                stat.extend_from_slice(b" 1 123 123 0\n");
                assert_eq!(proc_stat_is_zombie(Ok(stat)), state == b'Z');
            }
        }
    }
    #[test]
    #[cfg(unix)]
    fn unreadable_proc_stat_does_not_make_a_process_dead() {
        assert!(!proc_stat_is_zombie(std::fs::read(Path::new(""))));
    }
}
