//! `pseudolife-mcp telemetry report`: one read-only, aggregate-only JSON-lines
//! report of the retrieval log, modelled on `board-audit stats`.
//!
//! Access is the operator's, as for `board-audit`: the database URL in
//! `PSEUDOLIFE_MCP_DATABASE_URL`, else the same command run inside the
//! `pseudolife-mcp-daemon` container. There is no daemon route and no MCP tool,
//! so no agent session gains a view of the bank-wide log it did not have.
//!
//! Failure handling, in the order things can go wrong: usage and window errors
//! and an existing `--out` are refused before any connection; the read runs in
//! one read-only repeatable-read snapshot (concurrent writers cannot make two
//! sections disagree) with statement and idle timeouts inside the database and
//! one overall deadline outside it (a stalled connection never answers a
//! server-side timeout); the whole report, from the database or from the
//! container, is held in memory and checked complete before anything is
//! written, `--out` through a private staging file published without replacing
//! anything, so a failed run leaves no file and an interrupted one at worst an
//! owner-only staging file; the `end` record lets a reader of stdout tell a cut
//! report.
mod args;
mod query;
mod report;

use std::{ffi::OsString, io::Write, path::Path, process::Stdio, time::Duration};

const HELP: &str = include_str!("help.txt");
/// The widest window one report reads, so one command cannot scan an unbounded log.
const MAX_WINDOW_DAYS: f64 = 366.0;
const DEFAULT_WINDOW_DAYS: f64 = 7.0;
/// One overall deadline for the database read (connect, statements, close). A
/// report is about ten statements of at most 60 s each in the database; this is
/// far above a healthy run (seconds) and still ends a connection that stopped
/// answering. On the container route the same read runs inside the container
/// under this deadline, and the host waits `CONTAINER_DEADLINE` for it after up
/// to two 30 s `docker inspect` probes, so a host run is bounded by about 320 s.
const DEADLINE: Duration = Duration::from_secs(240);
/// The largest report accepted from a container: a report is a few kilobytes.
const MAX_REPORT_BYTES: usize = 1 << 20;
/// The host's wait for `docker exec`, longer than the read inside it so the
/// inside's own, more specific refusal normally arrives first. The host's time
/// also covers starting the command and draining its output, so a shorter inner
/// limit alone does not guarantee that. It does not include the `docker inspect`
/// probes that choose the container.
const CONTAINER_DEADLINE: Duration = Duration::from_secs(260);
/// Test seams, not settings: they only shorten the two deadlines (never lengthen
/// them), so a test can wait seconds instead of minutes. A real `docker exec`
/// does not carry the host's environment into the container, so a shortened read
/// deadline is passed to the container as an exec option (`forward_read_deadline`),
/// so the host is not waiting on a longer read than the one it started; with no
/// seam set the exec arguments are exactly the ordinary ones. A variable left
/// exported on purpose therefore shortens real Docker reads too, and a report
/// slower than it fails until the variable is unset.
const DEADLINE_ENV: &str = "PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS";
const CONTAINER_DEADLINE_ENV: &str = "PSEUDOLIFE_TELEMETRY_CONTAINER_DEADLINE_SECONDS";

/// The two deadlines of one run. The host's wait always exceeds the read's, so the
/// read's own refusal normally arrives before the host gives up on it (the host's
/// time also covers startup and draining, so the margin is not a guarantee).
#[derive(Debug, PartialEq)]
struct Deadlines {
    read: Duration,
    container: Duration,
    /// The read deadline was set by the seam, so the container must be told.
    pass_read: bool,
}

impl Deadlines {
    fn from_env() -> Result<Self, String> {
        let get = |name: &str| match std::env::var(name) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(format!(
                "{name} is not Unicode; unset it or give whole seconds"
            )),
        };
        Self::resolve(
            get(DEADLINE_ENV)?.as_deref(),
            get(CONTAINER_DEADLINE_ENV)?.as_deref(),
        )
    }

    fn resolve(read: Option<&str>, container: Option<&str>) -> Result<Self, String> {
        let seconds = |name: &str, value: Option<&str>, lowest: u64, highest: u64, default| {
            match value {
                None => Ok(default),
                Some(text) => match text.parse::<u64>() {
                    Ok(n) if (lowest..=highest).contains(&n) => Ok(n),
                    _ => Err(format!(
                        "{name} must be whole seconds from {lowest} to {highest}; unset it to use {default}"
                    )),
                },
            }
        };
        let read_set = read.is_some();
        let read = seconds(
            DEADLINE_ENV,
            read,
            1,
            DEADLINE.as_secs(),
            DEADLINE.as_secs(),
        )?;
        let container = seconds(
            CONTAINER_DEADLINE_ENV,
            container,
            read + 1,
            CONTAINER_DEADLINE.as_secs(),
            CONTAINER_DEADLINE.as_secs(),
        )?;
        Ok(Self {
            pass_read: read_set,
            read: Duration::from_secs(read),
            container: Duration::from_secs(container),
        })
    }
}

fn fail(message: impl std::fmt::Display) -> u8 {
    crate::stderrln!("pseudolife-mcp telemetry: {message}");
    2
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |v| v.as_secs_f64())
}

/// The resolved window, or the refusal. `until` defaults to now and `since` to a
/// week before it; both are echoed in the report so the defaults are never hidden.
fn resolve_window(options: &args::Options, now: f64) -> Result<(f64, f64), String> {
    let until = options.until.unwrap_or(now);
    let since = options
        .since
        .unwrap_or(until - DEFAULT_WINDOW_DAYS * 86400.0);
    if since >= until {
        return Err("--since must be before --until".into());
    }
    let days = (until - since) / 86400.0;
    if days > MAX_WINDOW_DAYS {
        return Err(format!(
            "the window is {days:.0} days; a report reads at most {MAX_WINDOW_DAYS:.0} days: narrow --since or --until"
        ));
    }
    Ok((since, until))
}

fn print_help() -> u8 {
    let mut out = std::io::stdout().lock();
    if out
        .write_all(&super::super::text_bytes(HELP))
        .and_then(|()| out.flush())
        .is_ok()
    {
        0
    } else {
        120
    }
}

/// An existing destination is refused before a bank is read, as `Staged` would
/// refuse it later; the dangling link and directory cases count as existing.
fn destination_free(path: &str) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Err(format!(
            "{path} exists; the report never replaces a file; choose an unused --out path"
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(output_failure("destination inspection", &error)),
    }
}

/// An `--out` failure with its one cause and one fix.
fn output_failure(operation: &str, error: &std::io::Error) -> String {
    use std::io::ErrorKind::{
        AlreadyExists, NotADirectory, NotFound, PermissionDenied, ReadOnlyFilesystem, StorageFull,
    };
    let (cause, fix) = match error.kind() {
        NotFound if operation == "staging" => (
            "the parent directory does not exist",
            "create the parent directory first",
        ),
        NotFound => (
            "the staged file or its directory went missing",
            "keep the destination directory in place and rerun",
        ),
        PermissionDenied => (
            "permission denied",
            "choose a destination writable by your user",
        ),
        AlreadyExists => (
            "the destination already exists",
            "choose an unused --out path",
        ),
        NotADirectory => (
            "a parent path component is not a directory",
            "choose an --out path inside an existing directory",
        ),
        StorageFull => ("the filesystem is full", "free space there and rerun"),
        ReadOnlyFilesystem => (
            "the filesystem is read-only",
            "choose a destination on a writable filesystem",
        ),
        _ => (
            "the filesystem refused the operation",
            "choose a writable destination that supports exclusive rename",
        ),
    };
    let code = error
        .raw_os_error()
        .map(|code| format!(" (OS error {code})"))
        .unwrap_or_default();
    format!("--out {operation} failed: {cause}{code}; {fix}; no report was written")
}

fn write_stdout(text: &str) -> u8 {
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => 0,
        Err(_) => fail(
            "stdout closed before the report was complete, so it is cut short (it has no end record); rerun with --out to a writable file",
        ),
    }
}

/// Publish through a private staging file: the destination appears whole or not
/// at all, and a failure removes the staging file.
fn write_file(path: &str, text: &str) -> u8 {
    let staged = match super::output::Staged::create(Path::new(path)) {
        Ok(staged) => staged,
        Err(error) => return fail(output_failure("staging", &error)),
    };
    if let Err(error) = staged.file().write_all(text.as_bytes()) {
        return fail(output_failure("write", &error));
    }
    match staged.publish() {
        Ok(()) => 0,
        Err(error) => fail(output_failure("publication", &error)),
    }
}

fn emit(out: &Option<String>, text: &str) -> u8 {
    match out {
        Some(path) => write_file(path, text),
        None => write_stdout(text),
    }
}

/// The bank URL, when set. An invalid explicit setting never falls through to
/// another bank: it is refused with the true cause.
enum Bank {
    Url(Box<crate::pg::Dsn>),
    Elsewhere,
    Refused(u8),
}

fn bank() -> Bank {
    match std::env::var("PSEUDOLIFE_MCP_DATABASE_URL") {
        Ok(value) if !value.is_empty() => {
            match crate::pg::Dsn::parse_with_connection_options(&value) {
                Ok(dsn) => Bank::Url(Box::new(dsn)),
                Err(error) => Bank::Refused(fail(query::connection_failure(&error))),
            }
        }
        Err(std::env::VarError::NotUnicode(_)) => Bank::Refused(fail(
            "PSEUDOLIFE_MCP_DATABASE_URL is not Unicode; set it to a valid PostgreSQL database URL",
        )),
        _ => Bank::Elsewhere,
    }
}

const NO_BANK: &str = "no bank found: set PSEUDOLIFE_MCP_DATABASE_URL to the bank's database URL (Docker tier: start the daemon, or run `docker exec -it pseudolife-mcp-daemon pseudolife-mcp telemetry report ...` on its host)";

fn local_refusal() -> Option<u8> {
    let bank = crate::cli::retired::find_lite_bank(None)?;
    Some(fail(crate::cli::retired::found_lite_refusal(
        &bank,
        "telemetry report",
    )))
}

/// A report is only ever written whole: from either source it must end in its
/// own `end` record, whose count matches the lines.
const INCOMPLETE: &str = "the report arrived without its end record, so it is cut short; nothing was written; rerun the report";

/// No URL here: run the same command inside the daemon container, on the same
/// resolved window so both sides read the same span, and bring the whole report
/// back before anything is written (so an interrupt or a failed run leaves no
/// staging file behind). An image that predates this command answers "unknown
/// mode", which is named as the cause; any other failure is relayed as it is.
async fn from_container(since: f64, until: f64, deadlines: &Deadlines) -> Result<String, u8> {
    let wait = deadlines.container;
    if let Some(code) = local_refusal() {
        return Err(code);
    }
    let (docker, rust) = crate::pg::resolution::daemon()
        .await
        .map_err(|missing| fail(missing.say(NO_BANK)))?;
    let arguments: Vec<OsString> = vec![
        "report".into(),
        format!("--since={}", crate::pytext::float_repr(since)).into(),
        format!("--until={}", crate::pytext::float_repr(until)).into(),
    ];
    let mut invocation = crate::pg::resolution::container_exec_for_engine(
        &docker,
        false,
        "telemetry",
        &arguments,
        rust,
    );
    if deadlines.pass_read && !forward_read_deadline(&mut invocation, deadlines.read) {
        return Err(fail(
            "could not pass the read deadline to the container; unset PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS",
        ));
    }
    crate::stderrln!(
        "pseudolife-mcp telemetry: no bank in this shell; running it inside the pseudolife-mcp-daemon container"
    );
    if let Some(note) = crate::cli::retired::containers_bank("telemetry report") {
        crate::stderrln!("{note}");
    }
    let child = tokio::process::Command::new(&invocation[0])
        .args(&invocation[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| {
            fail("could not start docker; start Docker, or set PSEUDOLIFE_MCP_DATABASE_URL to the bank's database URL")
        })?;
    let output = match tokio::time::timeout(wait, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => {
            return Err(fail(
                "the container run could not be read; nothing was written; rerun the report",
            ));
        }
        Err(_) => return Err(fail(exec_deadline_message(wait))),
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let code = crate::pg::resolution::exit_code(output.status);
        if stderr.contains("unknown mode 'telemetry'") {
            return Err(fail(
                "the daemon container's pseudolife-mcp predates this command; update the daemon (pseudolife-mcp update) and rerun",
            ));
        }
        for line in stderr.lines().take(20) {
            crate::stderrln!("{line}");
        }
        return Err(fail(format!(
            "the container run failed (exit {code}); nothing was written; fix the cause above and rerun the report"
        )));
    }
    if output.stdout.len() > MAX_REPORT_BYTES {
        return Err(fail(
            "the container's report is larger than a report can be; nothing was written",
        ));
    }
    let Ok(text) = String::from_utf8(output.stdout) else {
        return Err(fail(
            "the container's report is not UTF-8; nothing was written",
        ));
    };
    if !report::is_complete(&text) {
        return Err(fail(INCOMPLETE));
    }
    Ok(text)
}

/// The host's wait for `docker exec` ran out. It says what is known (the
/// end-to-end wait expired and nothing was written) and where to look first, and
/// does not claim which phase stalled: the host's time covers starting the
/// command, the read and draining its output.
fn exec_deadline_message(limit: Duration) -> String {
    format!(
        "docker exec did not finish within {} seconds; nothing was written; check that Docker and the daemon container respond, then rerun the report",
        limit.as_secs()
    )
}

/// Put `-e NAME=seconds` before the container name, where `docker exec` takes its
/// options. False when the container name is not found (never for the command
/// this builds), so a caller never believes the deadline was passed when it was not.
fn forward_read_deadline(invocation: &mut Vec<OsString>, read: Duration) -> bool {
    let Some(at) = invocation
        .iter()
        .position(|argument| argument == "pseudolife-mcp-daemon")
    else {
        return false;
    };
    let option = format!("{DEADLINE_ENV}={}", read.as_secs());
    invocation.splice(at..at, [OsString::from("-e"), OsString::from(option)]);
    true
}

fn deadline_message(limit: Duration) -> String {
    format!(
        "the read ran past {} seconds (a stalled connection never answers the database's own timeouts); nothing was written; rerun the report, or narrow it with --since and --until",
        limit.as_secs()
    )
}

/// Bound a read by the overall deadline; the future, and the connection it owns,
/// is dropped when it expires.
async fn bounded<T>(
    limit: Duration,
    work: impl std::future::Future<Output = Result<T, query::Refusal>>,
) -> Result<T, String> {
    match tokio::time::timeout(limit, work).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(message)) => Err(message.to_owned()),
        Err(_) => Err(deadline_message(limit)),
    }
}

fn report(options: args::Options) -> u8 {
    let now = now();
    let (since, until) = match resolve_window(&options, now) {
        Ok(window) => window,
        Err(message) => return fail(message),
    };
    if let Some(path) = &options.out
        && let Err(message) = destination_free(path)
    {
        return fail(message);
    }
    let deadlines = match Deadlines::from_env() {
        Ok(deadlines) => deadlines,
        Err(message) => return fail(message),
    };
    let bank = bank();
    if let Bank::Refused(code) = bank {
        return code;
    }
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return fail("could not start; free system resources and rerun");
    };
    let text = match bank {
        Bank::Url(dsn) => {
            let counts =
                match runtime.block_on(bounded(deadlines.read, query::read(&dsn, since, until))) {
                    Ok(counts) => counts,
                    Err(message) => return fail(message),
                };
            let window = report::Window {
                since,
                until,
                generated_at: now,
            };
            match report::render(&report::records(&window, &counts)) {
                Ok(text) => text,
                Err(()) => {
                    return fail(
                        "the report holds a value JSON cannot spell; report this internal failure",
                    );
                }
            }
        }
        _ => match runtime.block_on(from_container(since, until, &deadlines)) {
            Ok(text) => text,
            Err(code) => return code,
        },
    };
    emit(&options.out, &text)
}

pub fn run(arguments: Vec<OsString>) -> u8 {
    match args::parse(&arguments) {
        args::Action::Help => print_help(),
        args::Action::Error(message) => {
            crate::stderrln!("{message}");
            2
        }
        args::Action::Report(options) => report(options),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(since: Option<f64>, until: Option<f64>) -> args::Options {
        args::Options {
            since,
            until,
            out: None,
        }
    }

    #[test]
    fn the_default_window_is_a_week_ending_now() {
        let (since, until) = resolve_window(&options(None, None), 1_800_000_000.0).unwrap();
        assert_eq!(until, 1_800_000_000.0);
        assert_eq!(since, 1_800_000_000.0 - 7.0 * 86400.0);
        let (since, until) = resolve_window(&options(Some(10.0), None), 1_000_000.0).unwrap();
        assert_eq!((since, until), (10.0, 1_000_000.0));
    }

    #[test]
    fn an_empty_inverted_or_oversized_window_is_refused_with_its_fix() {
        for (since, until, needle) in [
            (100.0, 100.0, "--since must be before --until"),
            (200.0, 100.0, "--since must be before --until"),
            (0.0, 400.0 * 86400.0, "narrow --since or --until"),
        ] {
            let error = resolve_window(&options(Some(since), Some(until)), 0.0).unwrap_err();
            assert!(error.contains(needle), "{error}");
        }
        // Exactly the limit is allowed; one second past it is not.
        assert!(resolve_window(&options(Some(0.0), Some(366.0 * 86400.0)), 0.0).is_ok());
        assert!(resolve_window(&options(Some(0.0), Some(366.0 * 86400.0 + 1.0)), 0.0).is_err());
    }

    #[test]
    fn output_failures_name_one_cause_and_one_fix_and_say_nothing_was_written() {
        for (kind, needle) in [
            (std::io::ErrorKind::PermissionDenied, "permission denied"),
            (std::io::ErrorKind::StorageFull, "filesystem is full"),
            (std::io::ErrorKind::AlreadyExists, "unused --out path"),
        ] {
            let message = output_failure("write", &std::io::Error::from(kind));
            assert!(message.contains(needle), "{message}");
            assert!(message.ends_with("no report was written"), "{message}");
        }
        let missing = output_failure(
            "staging",
            &std::io::Error::from(std::io::ErrorKind::NotFound),
        );
        assert!(missing.contains("parent directory does not exist"));
    }

    #[test]
    fn a_read_that_stalls_ends_at_the_deadline_with_nothing_written() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let stalled = runtime.block_on(bounded(
            Duration::from_millis(20),
            std::future::pending::<Result<(), query::Refusal>>(),
        ));
        let message = stalled.unwrap_err();
        assert!(message.contains("ran past") && message.contains("nothing was written"));
        assert!(message.contains("rerun"), "{message}");
        assert!(deadline_message(DEADLINE).contains("ran past 240 seconds"));
        assert!(deadline_message(CONTAINER_DEADLINE).contains("ran past 260 seconds"));
        // A prompt answer, good or refused, passes through untouched.
        assert_eq!(
            runtime.block_on(bounded(Duration::from_secs(5), async {
                Ok::<_, query::Refusal>(7)
            })),
            Ok(7)
        );
        assert_eq!(
            runtime.block_on(bounded(Duration::from_secs(5), async {
                Err::<(), _>("refused")
            })),
            Err("refused".to_owned())
        );
    }

    #[test]
    fn the_deadline_seams_only_shorten_and_keep_the_host_waiting_longer() {
        let secs = Duration::from_secs;
        assert_eq!(
            Deadlines::resolve(None, None),
            Ok(Deadlines {
                read: secs(240),
                container: secs(260),
                pass_read: false
            })
        );
        assert_eq!(
            Deadlines::resolve(Some("2"), Some("9")),
            Ok(Deadlines {
                read: secs(2),
                container: secs(9),
                pass_read: true
            })
        );
        // A shortened read alone leaves the host's default wait, still longer.
        assert_eq!(
            Deadlines::resolve(Some("1"), None).map(|d| (d.read, d.container, d.pass_read)),
            Ok((secs(1), secs(260), true))
        );
        // A host wait alone must still clear the read the container really runs
        // for (the default), so it is longer than that read.
        assert!(Deadlines::resolve(None, Some("240")).is_err());
        assert_eq!(
            Deadlines::resolve(None, Some("241")).map(|d| (d.read, d.container, d.pass_read)),
            Ok((secs(240), secs(241), false))
        );
        for (read, container, name) in [
            (Some("0"), None, DEADLINE_ENV),
            (Some("241"), None, DEADLINE_ENV),
            (Some("1.5"), None, DEADLINE_ENV),
            (Some("-3"), None, DEADLINE_ENV),
            (Some(""), None, DEADLINE_ENV),
            (Some("soon"), None, DEADLINE_ENV),
            // Never the same as the read's (the host would speak first or tie)...
            (Some("5"), Some("5"), CONTAINER_DEADLINE_ENV),
            (Some("5"), Some("4"), CONTAINER_DEADLINE_ENV),
            // ...and never longer than the production wait.
            (Some("5"), Some("261"), CONTAINER_DEADLINE_ENV),
        ] {
            let message = Deadlines::resolve(read, container).unwrap_err();
            assert!(
                message.starts_with(name),
                "{read:?} {container:?}: {message}"
            );
            assert!(message.contains("whole seconds"), "{message}");
        }
    }

    #[test]
    fn a_shortened_read_deadline_is_passed_to_the_container_before_its_name() {
        let ordinary = |terminal: bool| {
            crate::pg::resolution::container_exec_for_engine(
                std::ffi::OsStr::new("docker"),
                terminal,
                "telemetry",
                &[OsString::from("report")],
                true,
            )
        };
        let mut invocation = ordinary(false);
        assert!(forward_read_deadline(
            &mut invocation,
            Duration::from_secs(7)
        ));
        let words: Vec<_> = invocation
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            words.join(" "),
            "docker exec -i -e PSEUDOLIFE_DAEMON_EXEC=1 -e PSEUDOLIFE_TELEMETRY_DEADLINE_SECONDS=7 pseudolife-mcp-daemon pseudolife-mcp telemetry report"
        );
        // Not found is reported, never silently skipped.
        let mut other = vec![OsString::from("docker"), OsString::from("exec")];
        assert!(!forward_read_deadline(&mut other, Duration::from_secs(7)));
        assert_eq!(other.len(), 2);
    }

    #[test]
    fn the_hosts_exec_timeout_blames_docker_not_the_read_or_the_window() {
        let message = exec_deadline_message(Duration::from_secs(260));
        assert!(message.contains("docker exec did not finish within 260 seconds"));
        assert!(message.contains("nothing was written"), "{message}");
        assert!(
            message.contains("Docker and the daemon container"),
            "{message}"
        );
        assert!(message.contains("rerun"), "{message}");
        assert!(!message.contains("--since"), "{message}");
        assert!(!message.contains("ran past"), "{message}");
        // The read's own refusal keeps pointing at the window.
        assert!(deadline_message(DEADLINE).contains("narrow it with --since and --until"));
    }

    #[test]
    fn an_existing_destination_including_a_directory_is_refused() {
        let directory =
            std::env::temp_dir().join(format!("telemetry-dest-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let file = directory.join("kept.jsonl");
        std::fs::write(&file, b"keep").unwrap();
        assert!(destination_free(directory.join("fresh.jsonl").to_str().unwrap()).is_ok());
        for existing in [&file, &directory] {
            let message = destination_free(existing.to_str().unwrap()).unwrap_err();
            assert!(message.contains("exists") && message.contains("unused --out path"));
        }
        assert_eq!(std::fs::read(&file).unwrap(), b"keep");
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
