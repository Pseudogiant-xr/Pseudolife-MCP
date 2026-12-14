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
//! sections disagree) with statement, lock and idle timeouts; the whole report
//! is built in memory and only then written, `--out` through a private staging
//! file published without replacing anything, so a failed or interrupted run
//! leaves no file; the `end` record lets a reader of stdout tell a cut report.
mod args;
mod query;
mod report;

use std::{ffi::OsString, io::Write, path::Path, process::Stdio};

const HELP: &str = include_str!("help.txt");
/// The widest window one report reads, so one command cannot scan an unbounded log.
const MAX_WINDOW_DAYS: f64 = 366.0;
const DEFAULT_WINDOW_DAYS: f64 = 7.0;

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
    Some(fail(crate::cli::retired::lite_bank_refusal(&bank)))
}

/// No URL here: run the same command inside the daemon container, on the same
/// resolved window so both sides read the same span, and bring the output back
/// through the same staged publication. An image that predates this command is
/// named as the cause rather than left to say "unknown mode".
fn forward(since: f64, until: f64, out: &Option<String>) -> u8 {
    if let Some(code) = local_refusal() {
        return code;
    }
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return fail("could not start; free system resources and rerun");
    };
    let arguments: Vec<OsString> = vec![
        "report".into(),
        "--since".into(),
        crate::cli::pyjson::float_repr(since).into(),
        "--until".into(),
        crate::cli::pyjson::float_repr(until).into(),
    ];
    runtime.block_on(async {
        let probe: [OsString; 1] = ["--help".into()];
        match crate::pg::resolution::run_in_daemon(
            "telemetry",
            &probe,
            Some(Stdio::null()),
            Some(Stdio::null()),
        )
        .await
        {
            None => return fail(NO_BANK),
            Some(0) => {}
            Some(_) => {
                return fail(
                    "the daemon container's pseudolife-mcp does not provide this command; update the daemon (pseudolife-mcp update) and rerun",
                );
            }
        }
        let Some(path) = out else {
            return crate::pg::resolution::run_in_daemon("telemetry", &arguments, None, None)
                .await
                .map_or_else(|| fail(NO_BANK), |code| code as u8);
        };
        let staged = match super::output::Staged::create(Path::new(path)) {
            Ok(staged) => staged,
            Err(error) => return fail(output_failure("staging", &error)),
        };
        let Ok(copy) = staged.file().try_clone() else {
            return fail(output_failure(
                "staging",
                &std::io::Error::other("staging file could not be shared with the container run"),
            ));
        };
        let code = crate::pg::resolution::run_in_daemon(
            "telemetry",
            &arguments,
            None,
            Some(Stdio::from(copy)),
        )
        .await
        .map_or_else(|| fail(NO_BANK), |code| code as u8);
        if code != 0 {
            return code;
        }
        match staged.publish() {
            Ok(()) => 0,
            Err(error) => fail(output_failure("publication", &error)),
        }
    })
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
    let dsn = match bank() {
        Bank::Url(dsn) => dsn,
        Bank::Refused(code) => return code,
        Bank::Elsewhere => return forward(since, until, &options.out),
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return fail("could not start; free system resources and rerun");
    };
    let counts = match runtime.block_on(query::read(&dsn, since, until)) {
        Ok(counts) => counts,
        Err(message) => return fail(message),
    };
    let window = report::Window {
        since,
        until,
        generated_at: now,
    };
    let Ok(text) = report::render(&report::records(&window, &counts)) else {
        return fail("the report holds a value JSON cannot spell; report this internal failure");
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
