//! External effects are concentrated here so transaction tests need no host Docker.
use super::{Result, UpdateError};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    future::Future,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

pub(crate) type Environment = BTreeMap<String, String>;
/// Takes each chunk of a child's stderr as it arrives.
pub(crate) type StderrSink<'s> = dyn FnMut(&[u8]) + Send + 's;

/// Canonical paths passed to PowerShell and Compose use ordinary Windows
/// drive/UNC spelling; PowerShell's authorization check rejects verbatim paths.
pub(crate) fn command_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut parts = path.components();
        let Some(Component::Prefix(prefix)) = parts.next() else {
            return path;
        };
        let mut plain = match prefix.kind() {
            Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:\\", char::from(drive))),
            Prefix::VerbatimUNC(server, share) => PathBuf::from(r"\\").join(server).join(share),
            _ => return path,
        };
        for part in parts {
            if part != Component::RootDir {
                plain.push(part.as_os_str());
            }
        }
        plain
    }
    #[cfg(not(windows))]
    {
        path
    }
}

pub(crate) fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .unwrap_or_default()
}
pub(crate) fn data_dir() -> PathBuf {
    std::env::var_os("PSEUDOLIFE_MCP_DATA_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".pseudolife-mcp"))
}
pub(crate) fn block_on<T: Send>(future: impl Future<Output = T> + Send) -> T {
    // CLI entry is synchronous; a separate thread also permits use by the shim's
    // current-thread runtime without nesting runtimes or blocking its reactor.
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("update runtime")
                    .block_on(future)
            })
            .join()
            .expect("update worker")
    })
}
/// The exit code and stdout; after a failure that left no answer on stdout,
/// its stderr.
pub(crate) fn run_cli(
    argv: &[String],
    env: Option<&Environment>,
    timeout: u64,
    stream: bool,
) -> (i32, String) {
    run_cli_output(argv, env, timeout, stream, false, None, None)
}

/// [`run_cli`] with `input` on the command's stdin.
pub(crate) fn run_cli_input(argv: &[String], input: &str, timeout: u64) -> (i32, String) {
    run_cli_output(argv, None, timeout, false, false, None, Some(input))
}

/// `run_cli`'s capture, which also hands each chunk of the child's stderr
/// to `sink` as it arrives, so a long job's own words are shown live. The
/// sink runs on its own thread: one that blocks (a terminal or pipe that
/// stopped draining) never delays the child's timeout or an interrupt's
/// forwarding, and the call returns once the sink has seen every chunk.
pub(crate) fn run_cli_tee_stderr(
    argv: &[String],
    env: Option<&Environment>,
    timeout: u64,
    sink: &mut StderrSink<'_>,
) -> (i32, String) {
    let (send, receive) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            for chunk in receive {
                sink(&chunk);
            }
        });
        let result = run_cli_output(
            argv,
            env,
            timeout,
            false,
            false,
            Some(&mut |chunk: &[u8]| {
                let _ = send.send(chunk.to_vec());
            }),
            None,
        );
        drop(send);
        let _ = writer.join();
        result
    })
}

/// The exit code and the last 2 KiB of the command's stderr, where Docker
/// Compose prints its progress; its stdout is dropped.
pub(crate) fn run_cli_stderr_tail(
    argv: &[String],
    env: Option<&Environment>,
    timeout: u64,
) -> (i32, String) {
    run_cli_output(argv, env, timeout, false, true, None, None)
}

/// Preserve interactive stdout while keeping only a bounded stderr diagnostic.
pub(super) fn run_cli_stderr(argv: &[String], timeout: u64, stream_stdout: bool) -> (i32, String) {
    run_cli_output(argv, None, timeout, stream_stdout, true, None, None)
}

/// Whether a failed command's stdout holds no answer. `docker inspect` prints
/// `[]`, and with `-f` an empty line, both for an object that does not exist
/// and when the engine does not answer; only stderr tells the two apart.
fn no_answer(stdout: &[u8]) -> bool {
    matches!(stdout.trim_ascii(), b"" | b"[]")
}

/// What [`run_cli`] says of a program that is not there.
pub(crate) const MISSING: &str = "missing executable";
pub(crate) use crate::pg::resolution::says_no_container;

thread_local! {
    /// Whether a command of this run ended other than by its own exit (a
    /// time limit, an interrupt, a signal), so that a part of it may still
    /// be at work; also after any failure of [`run_attended`].
    static CUT_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
pub(crate) fn cut_off() -> bool {
    CUT_OFF.get()
}
pub(crate) fn set_cut_off(cut: bool) {
    CUT_OFF.set(cut);
}

/// Runs `command` on this process's own terminal and says whether it
/// succeeded. Any failure counts as cut off: after a failed restart the
/// passkey setup does not say whether its `docker restart` is still at work.
pub(crate) fn run_attended(command: &mut std::process::Command) -> bool {
    let succeeded = command.status().is_ok_and(|status| status.success());
    if !succeeded {
        set_cut_off(true);
    }
    succeeded
}

fn run_cli_output(
    argv: &[String],
    env: Option<&Environment>,
    timeout: u64,
    stream: bool,
    stderr_tail: bool,
    sink: Option<&mut StderrSink<'_>>,
    input: Option<&str>,
) -> (i32, String) {
    let mut exited = false;
    let result = run_cli_watched(
        argv,
        env,
        timeout,
        stream,
        stderr_tail,
        sink,
        input,
        &mut exited,
    );
    if !exited {
        set_cut_off(true);
    }
    result
}

/// `exited`: the command ended by its own exit, or never started.
#[allow(clippy::too_many_arguments)]
fn run_cli_watched(
    argv: &[String],
    env: Option<&Environment>,
    timeout: u64,
    stream: bool,
    stderr_tail: bool,
    mut sink: Option<&mut StderrSink<'_>>,
    input: Option<&str>,
    exited: &mut bool,
) -> (i32, String) {
    #[cfg(unix)]
    let _signals = match super::signals::Guard::new() {
        Ok(guard) => guard,
        Err(_) => return (1, "cannot install command cancellation handlers".into()),
    };
    #[cfg(unix)]
    if super::signals::checkpoint() != 0 {
        return (
            128 + super::signals::received(),
            "command interrupted".into(),
        );
    }
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    block_on(async {
        let Some(program) = argv.first() else {
            return (1, String::new());
        };
        #[cfg(windows)]
        let powershell_environment = if crate::windows_powershell::executable()
            .is_ok_and(|expected| program.eq_ignore_ascii_case(&expected))
        {
            match crate::windows_powershell::environment() {
                Ok(environment) => environment,
                Err(message) => return (1, message),
            }
        } else {
            std::collections::BTreeMap::new()
        };
        use process_wrap::tokio::{CommandWrap, KillOnDrop};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        #[cfg(windows)]
        let job = match super::windows_job::Job::new() {
            Ok(job) => job,
            Err(_) => return (1, "cannot contain the requested command".into()),
        };
        let mut command = CommandWrap::with_new(program, |command| {
            command.args(&argv[1..]).stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
            #[cfg(windows)]
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_SUSPENDED);
            if let Some(env) = env {
                command.env_clear().envs(env);
            }
            #[cfg(windows)]
            command.envs(&powershell_environment);
            if stderr_tail {
                command
                    .stdout(if stream {
                        Stdio::inherit()
                    } else {
                        Stdio::null()
                    })
                    .stderr(Stdio::piped());
            } else if stream {
                command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
            } else {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
            }
        });
        command.wrap(KillOnDrop);
        #[cfg(unix)]
        command.wrap(process_wrap::tokio::ProcessGroup::leader());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                *exited = true;
                return (
                    1,
                    if e.kind() == std::io::ErrorKind::NotFound {
                        MISSING
                    } else {
                        "cannot start the requested command"
                    }
                    .into(),
                );
            }
        };
        #[cfg(windows)]
        if child
            .try_inner_child()
            .ok_or_else(|| std::io::Error::other("no native child"))
            .and_then(|child| job.assign(child))
            .is_err()
        {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return (1, "cannot contain the requested command".into());
        }
        let stdin = child.stdin().take();
        let mut stdout = child.stdout().take();
        let mut stderr = child.stderr().take();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        #[cfg(unix)]
        let group = child.id();
        let wait = async {
            let (_, status, _, _) = tokio::try_join!(
                async {
                    // A command that ended without reading it says why itself.
                    if let Some((mut pipe, input)) = stdin.zip(input) {
                        let _ = pipe.write_all(input.as_bytes()).await;
                    }
                    Ok::<_, std::io::Error>(())
                },
                child.wait(),
                async {
                    if let Some(pipe) = &mut stdout {
                        pipe.read_to_end(&mut out).await?;
                    }
                    Ok::<_, std::io::Error>(())
                },
                async {
                    if let Some(pipe) = &mut stderr {
                        if stderr_tail {
                            const LIMIT: usize = 2048;
                            let mut chunk = [0; 1024];
                            loop {
                                let count = pipe.read(&mut chunk).await?;
                                if count == 0 {
                                    break;
                                }
                                let excess = (err.len() + count).saturating_sub(LIMIT);
                                err.drain(..excess);
                                err.extend_from_slice(&chunk[..count]);
                            }
                        } else if let Some(sink) = sink.as_deref_mut() {
                            let mut chunk = [0; 4096];
                            loop {
                                let count = pipe.read(&mut chunk).await?;
                                if count == 0 {
                                    break;
                                }
                                sink(&chunk[..count]);
                                err.extend_from_slice(&chunk[..count]);
                            }
                        } else {
                            pipe.read_to_end(&mut err).await?;
                        }
                    }
                    Ok::<_, std::io::Error>(())
                }
            )?;
            Ok::<_, std::io::Error>(status)
        };
        #[cfg(unix)]
        let result = tokio::select! {
            biased;
            signal = super::signals::wait(group) => {
                // The terminal only signals our foreground group. Forward to
                // the isolated child group, give it a bounded cleanup window,
                // then kill any remaining descendants before releasing the lock.
                super::signals::terminate(&mut *child, signal).await;
                return (128 + signal, "command interrupted".into());
            }
            result = super::signals::timeout(Duration::from_secs(timeout), wait) => result,
        };
        #[cfg(not(unix))]
        let result = tokio::time::timeout(Duration::from_secs(timeout), wait).await;
        match result {
            Ok(Ok(status)) => {
                #[cfg(windows)]
                if job.complete().is_err() {
                    return (1, "cannot release completed command helpers".into());
                }
                *exited = status.code().is_some();
                let code = status.code().unwrap_or(1);
                let reason_only = code != 0 && no_answer(&out) && !err.trim_ascii().is_empty();
                let bytes = if stderr_tail || reason_only {
                    &err
                } else {
                    &out
                };
                (code, String::from_utf8_lossy(bytes).replace("\r\n", "\n"))
            }
            // stderr may contain resolved credentials; never concatenate it into
            // Compose JSON or a public error. Stream only deliberate long jobs.
            result => {
                // Kill the owned group/job even if its leader exited while a
                // descendant kept a pipe open. Dropping Tokio Child alone only
                // kills that leader on Unix.
                #[cfg(windows)]
                drop(job);
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
                (
                    1,
                    if result.is_err() {
                        "command timed out"
                    } else {
                        "command failed"
                    }
                    .into(),
                )
            }
        }
    })
}
fn daemon_get(
    url: &str,
    target: &str,
    authorization: Option<&[u8]>,
    timeout: u64,
    follow: bool,
) -> Option<super::super::hook_http::Reply> {
    // Capture ownership on the caller thread, before block_on moves the future.
    // Only its enclosing cleanup scope may defer default signal termination.
    #[cfg(unix)]
    let owns_scope = super::signals::owns_scope();
    block_on(async {
        let request = super::super::hook_http::get(
            url,
            target,
            authorization,
            Duration::from_secs(timeout),
            follow,
        );
        #[cfg(unix)]
        if owns_scope {
            // The HTTP timeout bounds inactivity, so a streaming response may
            // never finish. Drop it promptly when the owned scope is cancelled.
            return tokio::select! {
                biased;
                _ = super::signals::wait(None) => None,
                reply = request => reply,
            };
        }
        request.await
    })
}
pub(crate) fn fetch_health_json(url: &str, timeout: u64) -> Option<Value> {
    health_json(url, timeout, true)
}
pub(super) fn health_json(url: &str, timeout: u64, follow: bool) -> Option<Value> {
    let reply = daemon_get(url, "", None, timeout, follow)?;
    if !(200..300).contains(&reply.status) {
        return None;
    }
    let result: Value = serde_json::from_slice(&reply.body).ok()?;
    result.is_object().then_some(result)
}
pub(crate) fn authenticated_read(pair: &crate::bank_store::TokenFor) -> bool {
    let authorization = format!("Bearer {}", pair.token());
    let Some(reply) = daemon_get(
        pair.url().trim_end_matches('/'),
        "/api/facts?limit=1",
        Some(authorization.as_bytes()),
        10,
        false,
    ) else {
        return false;
    };
    (200..300).contains(&reply.status)
        && serde_json::from_slice::<Value>(&reply.body)
            .ok()
            .is_some_and(|v| is_facts(&v))
}
/// Whether a read of the facts answered with facts.
pub(crate) fn is_facts(answer: &Value) -> bool {
    answer["entries"].is_array() && !super::truthy(&answer["error"])
}
pub(crate) fn download(url: &str) -> Result<Option<Vec<u8>>> {
    block_on(async {
        let client = crate::http_client::builder()
            .user_agent("pseudolife-mcp")
            .https_only(crate::runtime::https_only_for(url))
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|_| UpdateError::new("cannot initialize release download"))?;
        let response = client.get(url).send().await
            .map_err(|_| UpdateError::usage("cannot download the release asset; check the published version and retry; nothing was deployed"))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response = response.error_for_status()
            .map_err(|_| UpdateError::usage("cannot download the release asset; check the published version and retry; nothing was deployed"))?;
        if response
            .content_length()
            .is_some_and(|n| n > 16 * 1024 * 1024)
        {
            return Err(UpdateError::usage(
                "the Compose release archive exceeds its size limit; nothing was deployed",
            ));
        }
        use futures::StreamExt;
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| UpdateError::new("release download was interrupted"))?;
            if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
                return Err(UpdateError::new("release asset exceeds its size limit"));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Some(bytes))
    })
}
pub(crate) fn env_file_sets_credentials(files: &[PathBuf]) -> bool {
    files
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .any(|s| {
            s.lines().any(|line| {
                let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
                line.split_once('=').is_some_and(|(key, _)| {
                    matches!(key.trim(), "PSEUDOLIFE_MCP_TOKEN" | "PSEUDOLIFE_MCP_TOKENS")
                })
            })
        })
}
pub(crate) fn compose_environment(files: &[PathBuf], extra: &Environment) -> Environment {
    let mut env: Environment = std::env::vars().collect();
    if env_file_sets_credentials(files) {
        env.retain(|k, _| {
            !matches!(
                k.to_ascii_uppercase().as_str(),
                "PSEUDOLIFE_MCP_TOKEN" | "PSEUDOLIFE_MCP_TOKENS"
            )
        });
    }
    super::provider_env::leave_to_file(files, &mut env);
    env.extend(extra.clone());
    env
}
pub(crate) fn compose_args(files: &[PathBuf], env_files: &[PathBuf]) -> Vec<String> {
    let mut args = Vec::new();
    for (flag, paths) in [("--env-file", env_files), ("-f", files)] {
        for p in paths.iter().filter(|p| p.is_file()) {
            args.extend([flag.into(), p.to_string_lossy().into_owned()]);
        }
    }
    args
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tree {
    pub sha: String,
    pub dirty: String,
    pub lines: Vec<String>,
}
pub(crate) fn tree_state(repo: &Path) -> Tree {
    let prefix = vec![
        "git".into(),
        "-C".into(),
        repo.to_string_lossy().into_owned(),
    ];
    let call = |args: &[&str]| {
        let mut command = prefix.clone();
        command.extend(args.iter().map(|s| s.to_string()));
        run_cli(&command, None, 120, false)
    };
    let (code, sha) = call(&["rev-parse", "HEAD"]);
    let (status, lines) = call(&["status", "--porcelain", "--untracked-files=normal"]);
    if code != 0 || status != 0 {
        return Tree {
            sha: "unknown".into(),
            dirty: "unknown".into(),
            lines: vec![],
        };
    }
    let lines: Vec<_> = lines
        .lines()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .collect();
    Tree {
        sha: sha.trim().into(),
        dirty: if lines.is_empty() { "false" } else { "true" }.into(),
        lines,
    }
}
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    // Reuse the private-state writer: randomized create-new temporary, private
    // Windows owner/ACL, same-directory atomic replace and durable file sync.
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::board::state::atomic_write(path, bytes, None).map_err(|_| {
        UpdateError::new("cannot save update state; restore free disk space and retry")
    })
}
/// The system temporary folder with its symlinks resolved. Private state
/// refuses any redirected ancestor, and on macOS the temporary folder sits
/// below one (`/var` -> `/private/var`, `$TMPDIR` under it); a Linux host may
/// link `/tmp` too. Windows keeps its path (canonical paths there carry the
/// `\\?\` prefix other tools refuse, and its redirect check is its own).
/// Only tests stage files there since shadow mode's role script left.
#[cfg(test)]
pub(crate) fn temp_root() -> PathBuf {
    resolved(std::env::temp_dir())
}
fn resolved(base: PathBuf) -> PathBuf {
    if cfg!(unix) {
        std::fs::canonicalize(&base).unwrap_or(base)
    } else {
        base
    }
}
/// A new private folder `<prefix>-<uuid>` under the temporary folder.
pub(crate) fn private_scratch(prefix: &str) -> std::result::Result<PathBuf, String> {
    private_scratch_in(std::env::temp_dir(), prefix)
}
pub(crate) fn private_scratch_in(
    base: PathBuf,
    prefix: &str,
) -> std::result::Result<PathBuf, String> {
    // A link that leads nowhere (a dangling TMPDIR) cannot be resolved.
    let dangling = std::fs::symlink_metadata(&base).is_ok() && std::fs::metadata(&base).is_err();
    let scratch = resolved(base).join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
    crate::board::state::private_dir(&scratch).map_err(|cause| {
        if cause == "invalid_state" || dangling {
            format!(
                "could not create the private folder {}: one of its parent folders is a link that could not be resolved, or the folder could not be made private; set {} to a real folder you own, then retry",
                scratch.display(),
                if cfg!(windows) { "TEMP" } else { "TMPDIR" }
            )
        } else {
            format!(
                "could not create the private folder {}; check that the temporary folder exists, is writable by this account and has free space, then retry",
                scratch.display()
            )
        }
    })?;
    Ok(scratch)
}

pub(crate) fn stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}
pub(crate) fn quote(s: &str) -> String {
    if cfg!(windows) {
        format!("'{}'", s.replace('\'', "''"))
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}
pub(crate) fn display(args: &[String]) -> String {
    args.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" ")
}
