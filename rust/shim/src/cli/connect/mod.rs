//! `pseudolife-mcp connect`: re-point this machine's existing client
//! registrations (Claude Code with its settings copy, Codex through its own
//! app-server, Claude Desktop, Gemini CLI, Google Antigravity) and a Windows User-scope daemon
//! URL and the unattended-update schedules at a daemon, after an
//! unauthenticated health probe, a plan, a confirmation at a terminal, and
//! verification of every credential against the target; writes are all or
//! nothing with backups beside each file. With `--code` / `--read-code` it
//! first pairs this machine (the native `pair` transport), only on an
//! applying run.
//!
//! Unsupported input is refused with its cause before any configuration write.
//!
//! A refused stdout (a closed pipe) changes only the final status: the
//! oracle's stdout is block-buffered, so its prints succeed, every step
//! runs, and CPython's interpreter-shutdown flush then fails and exits 120.
//! That holds while the buffered output stays within CPython's 8192-byte
//! buffer (measured 2026-10-10, CPython 3.11.9 on Windows: one print of
//! more than 8192 encoded bytes raises at that print instead). connect's
//! plan and JSON report are far smaller; a longer refused output is not
//! modelled: this leaf still runs every step and exits 120.
use std::cell::Cell;
use std::ffi::OsString;
use std::io::Read as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

mod antigravity;
mod args;
mod codex;
mod discover;
pub(in crate::cli) mod files;
#[cfg(test)]
#[path = "native_tests.rs"]
mod native_tests;
pub(in crate::cli) mod net;
pub(in crate::cli) mod paths;
mod procs;
pub(in crate::cli) mod pyjson;
mod schedule;
pub(super) mod terminal;
mod url;
mod user_env;

use discover::{Ctx, Row};
use pyjson::J;

pub(super) type ProcessTable = procs::Table;

/// `sys.stdin.isatty()` as CPython answers it (on Windows any character
/// device, `NUL` included), for the other modes' confirmations.
pub(super) fn stdin_is_tty() -> bool {
    procs::stdin_is_tty()
}

pub(super) fn process_table() -> Result<Option<ProcessTable>, ()> {
    procs::list()
}

/// `update_cli.interactive()`: `sys.stdin.isatty() and sys.stdout.isatty()`,
/// and on Windows both handles also consoles (`GetConsoleMode`), since the
/// CRT's `isatty()` is true for `NUL`. Rust's `is_terminal()` is that console
/// check, but it also accepts an MSYS pty pipe, which `isatty()` refuses: the
/// character-device check first keeps a pipe out. `connect`'s own gate reads
/// `procs` directly and is unchanged.
pub(super) fn interactive() -> bool {
    use std::io::IsTerminal;
    procs::stdin_is_tty()
        && procs::stdout_is_tty()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
}

/// A native refusal. Messages identify the input but never its secret value.
#[derive(Debug)]
pub(super) struct Refusal(String);

/// Compatibility marker for the schedule module's unchanged interface.
#[derive(Debug)]
pub(super) struct Defer;

impl From<Refusal> for Defer {
    fn from(_: Refusal) -> Self {
        Self
    }
}

impl From<Defer> for Refusal {
    fn from(_: Defer) -> Self {
        Self("the unattended-update schedule could not be read; repair the schedule and re-run connect".into())
    }
}

const URL_KEY: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
const FILE_KEY: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
const TOKEN_KEY: &str = "PSEUDOLIFE_MCP_TOKEN";
const NO_SPAWN_KEY: &str = "PSEUDOLIFE_MCP_NO_SPAWN";
const STATE_KEY: &str = "PSEUDOLIFE_AGENT_STATE";
const SERVER: &str = "pseudolife-memory";
const DESKTOP_SERVER: &str = "pseudolife-desktop";
const DEFAULT_URL: &str = "http://127.0.0.1:8765";
/// The token file a pairing run names before the daemon names its principal.
const PAIRED_TOKEN_FILE: &str = "~/.pseudolife-mcp/<principal>.token (name from the daemon)";
const CLIENTS: [&str; 5] = [
    "claude-code",
    "codex",
    "claude-desktop",
    "gemini",
    antigravity::CLIENT,
];

const EXIT_OK: u8 = 0;
const EXIT_FAILED: u8 = 1;
const EXIT_USAGE: u8 = 2;
const EXIT_NOTHING: u8 = 3;
const EXIT_REFUSED: u8 = 4;
const EXIT_UNVERIFIED: u8 = 5;
/// CPython's exit when a print to stderr raised: the traceback cannot reach
/// stderr either, and the interpreter-shutdown flush fails.
const EXIT_STDERR_REFUSED: u8 = 120;
/// CPython's exit when stdout refused its buffered prints at the
/// interpreter-shutdown flush, whatever `main` returned.
const EXIT_STDOUT_REFUSED: u8 = 120;

const BOARD_HINT: &str = "to admit this principal, list it under coordination.allowed_principals in the daemon's config.yaml, or invite this machine with `pseudolife-mcp invite <machine>` on the daemon host (an invited principal is admitted to the board)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Cred {
    File(String),
    Literal(String),
    None,
}

/// `line` and a newline, flushed; false when the stream refused either.
fn emit(stream: &mut dyn std::io::Write, line: &str) -> bool {
    stream
        .write_all(&super::text_bytes(&format!("{line}\n")))
        .and_then(|()| stream.flush())
        .is_ok()
}

struct Report {
    json: bool,
    url: Option<String>,
    remote: Option<bool>,
    dry_run: bool,
    daemon: Option<(J, J)>,
    rows: Vec<J>,
    verification: Vec<J>,
    warnings: Vec<String>,
    notes: Vec<String>,
    restart: Option<J>,
    rollback: Vec<J>,
    error: Option<String>,
    /// `--code`/`--read-code`: the redeemed pairing, after the other keys.
    pairing: Option<J>,
    /// Google Antigravity's entry is all this run had left to do and did
    /// not do; its row says why. `move` reads it.
    only_antigravity_left: bool,
    /// A stdout write or flush failed: the run carries on, and the final
    /// status becomes `EXIT_STDOUT_REFUSED`.
    stdout_refused: Cell<bool>,
}

impl Report {
    fn new(json: bool) -> Self {
        Self {
            json,
            url: None,
            remote: None,
            dry_run: false,
            daemon: None,
            rows: Vec::new(),
            verification: Vec::new(),
            pairing: None,
            only_antigravity_left: false,
            warnings: Vec::new(),
            notes: Vec::new(),
            restart: None,
            rollback: Vec::new(),
            error: None,
            stdout_refused: Cell::new(false),
        }
    }

    /// Write `line` to stdout, remembering a refusal for the final status.
    fn out(&self, line: &str) {
        if !emit(&mut std::io::stdout().lock(), line) {
            self.stdout_refused.set(true);
        }
    }

    /// `print(line)`. The oracle's stdout is block-buffered on a pipe, so a
    /// refused stdout raises only at its exit, after every step has run:
    /// this run carries on too, and `finish` returns the refusal's status.
    fn say(&self, line: &str) {
        if !self.json {
            self.out(line);
        }
    }

    /// `print(line, file=sys.stderr)`. The oracle's stderr is line-buffered,
    /// so a refused stderr raises right here, before any later step; false
    /// tells the caller to stop at once with `EXIT_STDERR_REFUSED`.
    #[must_use]
    fn warn(&mut self, line: String) -> bool {
        if !self.json && !emit(&mut std::io::stderr().lock(), &line) {
            return false;
        }
        self.warnings.push(line);
        true
    }

    fn note(&mut self, line: String) {
        self.say(&line);
        self.notes.push(line);
    }

    fn fail(&mut self, code: u8, line: String) -> u8 {
        if !self.json && !emit(&mut std::io::stderr().lock(), &format!("connect: {line}")) {
            return EXIT_STDERR_REFUSED;
        }
        self.error = Some(line);
        self.finish(code)
    }

    fn finish(&self, code: u8) -> u8 {
        if self.json {
            let text = |value: &Option<String>| value.clone().map_or(J::Null, J::Str);
            let strings = |values: &[String]| J::List(values.iter().cloned().map(J::Str).collect());
            let mut data = vec![
                ("url".into(), text(&self.url)),
                ("remote".into(), self.remote.map_or(J::Null, J::Bool)),
                ("dry_run".into(), J::Bool(self.dry_run)),
                (
                    "daemon".into(),
                    self.daemon.clone().map_or(J::Null, |(version, auth)| {
                        J::Dict(vec![("version".into(), version), ("auth".into(), auth)])
                    }),
                ),
                ("rows".into(), J::List(self.rows.clone())),
                ("verification".into(), J::List(self.verification.clone())),
                ("warnings".into(), strings(&self.warnings)),
                ("notes".into(), strings(&self.notes)),
                ("restart".into(), self.restart.clone().unwrap_or(J::Null)),
                ("rollback".into(), J::List(self.rollback.clone())),
                ("error".into(), text(&self.error)),
                ("exit".into(), J::Int(code.to_string())),
            ];
            if let Some(pairing) = &self.pairing {
                data.push(("pairing".into(), pairing.clone()));
            }
            if self.only_antigravity_left {
                data.push(("only_antigravity_left".into(), J::Bool(true)));
            }
            self.out(&pyjson::dumps(&J::Dict(data), true));
        }
        if self.stdout_refused.get() {
            EXIT_STDOUT_REFUSED
        } else {
            code
        }
    }

    fn plan(&mut self, rows: &[Row]) {
        self.rows = rows.iter().map(Row::public).collect();
        for row in rows {
            let key = row.key.as_ref().map(|key| format!("[{key}]"));
            let where_ = [row.file.as_deref(), key.as_deref()]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let mut line = format!("  {:<8} {} {}", row.state, row.client, row.place);
            if !where_.is_empty() {
                line.push_str(&format!(": {where_}"));
            }
            self.say(&line);
            for (key, old, new) in &row.changes {
                self.say(&format!(
                    "             {key}: {} -> {}",
                    old.as_deref().unwrap_or("(unset)"),
                    new.as_deref().unwrap_or("(removed)")
                ));
            }
            if !row.detail.is_empty() {
                self.say(&format!("             {}", row.detail));
            }
            for note in &row.notes {
                self.say(&format!("             note: {note}"));
            }
        }
    }
}

fn places(count: usize) -> String {
    format!(
        "{count} place{} need{}",
        if count != 1 { "s" } else { "" },
        if count == 1 { "s" } else { "" }
    )
}

/// `runtimes.home`-relative `--token-file` as `os.path.abspath(os.path.expanduser(...))`.
fn token_file_path(value: &str) -> Result<String, Refusal> {
    let path =
        crate::credentials::absolute_expanded(std::path::Path::new(value)).map_err(|_| {
            Refusal("--token-file could not be resolved; pass an absolute Unicode file path".into())
        })?;
    path.to_str().map(str::to_owned).ok_or_else(|| {
        Refusal(
            "--token-file resolves to a non-Unicode path; pass an absolute Unicode file path"
                .into(),
        )
    })
}

/// `_clients(value)`: `Ok(None)` is the usage refusal.
fn clients(value: &str) -> Option<Vec<&'static str>> {
    let names: Vec<&str> = value
        .split(',')
        .map(pyjson::py_strip)
        .filter(|name| !name.is_empty())
        .collect();
    if names.is_empty() || names == ["all"] {
        return Some(CLIENTS.to_vec());
    }
    if names.iter().any(|name| !CLIENTS.contains(name)) {
        return None;
    }
    Some(
        CLIENTS
            .iter()
            .copied()
            .filter(|client| names.contains(client))
            .collect(),
    )
}

/// Every connect invocation is handled natively, including usage errors.
pub(super) fn run(values: Vec<OsString>) -> Option<ExitCode> {
    let json = values.iter().any(|value| value == "--json");
    let args = match args::parse(&values) {
        Ok(args) => args,
        Err(error) => return Some(ExitCode::from(Report::new(json).fail(EXIT_USAGE, error.0))),
    };
    if args.help {
        return Some(ExitCode::from(
            if emit(&mut std::io::stdout().lock(), args::HELP) {
                EXIT_OK
            } else {
                EXIT_STDOUT_REFUSED
            },
        ));
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return Some(ExitCode::from(Report::new(json).fail(EXIT_FAILED, format!("connect could not start its I/O runtime ({error}); resolve that system error and re-run (nothing was changed)")))),
    };
    let result = runtime.block_on(interruptible(args));
    // A question's stdin read may still be pending after an interrupt; the
    // process ends now rather than waiting for its line.
    runtime.shutdown_background();
    match result {
        Ok(code) => Some(ExitCode::from(code)),
        Err(error) => Some(ExitCode::from(
            Report::new(json).fail(EXIT_USAGE, format!("{}; nothing was changed", error.0)),
        )),
    }
}

/// The apply is running: an interrupt now waits until everything it wrote
/// is written or rolled back, since it is all or nothing.
static APPLYING: AtomicBool = AtomicBool::new(false);
/// An interrupt arrived while the apply was running.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// `connect`, still stopped by Ctrl-C after a prompt without echo: on POSIX
/// the prompt's SIGINT listener leaves Tokio's handler installed for the
/// rest of the process, which would otherwise swallow every later Ctrl-C.
async fn interruptible(args: args::Args) -> Result<u8, Refusal> {
    #[cfg(unix)]
    if (args.read_code || args.read_token) && terminal::interactive() {
        let mut interrupt =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
                .map_err(|error| Refusal(format!("connect could not listen for interrupts ({error}); re-run from a terminal with working signal support")))?;
        let listen = async move {
            loop {
                interrupt.recv().await;
                if APPLYING.load(Ordering::SeqCst) {
                    INTERRUPTED.store(true, Ordering::SeqCst);
                } else {
                    return Ok(130);
                }
            }
        };
        return tokio::select! {
            biased;
            code = listen => code,
            result = connect(args) => result,
        };
    }
    connect(args).await
}

/// Validate transport compatibility without exposing the credential. Files that
/// fail the existing credential checks remain subject to normal verification.
fn tokens_sendable(rows: &[Row], token_file: Option<&str>) -> Result<(), Refusal> {
    for row in rows
        .iter()
        .filter(|row| matches!(row.state, "current" | "change"))
    {
        let Some(Some(credential)) = &row.credential else {
            continue;
        };
        let (del, setting) = match credential {
            Cred::Literal(token) => (token.contains('\u{7f}'), TOKEN_KEY),
            Cred::File(path) => (
                crate::credentials::CredentialProvider::new(None, Some(path.into()))
                    .and_then(|provider| provider.snapshot())
                    .is_ok_and(|snapshot| snapshot.token().unwrap_or_default().contains('\u{7f}')),
                if token_file.is_some_and(|selected| selected == path) {
                    "the file --token-file names"
                } else {
                    "the file PSEUDOLIFE_MCP_TOKEN_FILE names"
                },
            ),
            Cred::None => (false, TOKEN_KEY),
        };
        if del {
            return Err(Refusal(format!(
                "{} {setting} contains a DEL control character; replace that credential with a valid token from the daemon host",
                row.client
            )));
        }
    }
    Ok(())
}

fn shown_credential(credential: &Cred, label: &str) -> String {
    match credential {
        Cred::File(value) => format!("token file {value}"),
        Cred::Literal(_) => format!("the literal {TOKEN_KEY} of {label}"),
        Cred::None => "no token".to_owned(),
    }
}

/// `client_config.check_token_file`: the token, or the recovery text.
fn check_token_file(value: &str) -> Result<String, String> {
    let snapshot = crate::credentials::CredentialProvider::new(None, Some(value.into()))
        .and_then(|provider| provider.snapshot())
        .map_err(|error| error.0.to_owned())?;
    let token = snapshot.token().unwrap_or_default().to_owned();
    if token.starts_with('\u{feff}') {
        return Err("the file starts with a UTF-8 byte-order mark, which the shim would send as part of the token; write it without one".to_owned());
    }
    Ok(token)
}

/// One credential against the target: what it was accepted for, and the
/// board's warning if there is one.
async fn verify_one(
    ctx: &Ctx,
    credential: &Cred,
    shown: String,
    token: Option<&str>,
) -> Result<(J, Option<String>), String> {
    if let Some(token) = token {
        net::verify_credential(&ctx.url, &shown, token).await?;
    }
    let tools = net::handshake(&ctx.url, credential).await.map_err(|error| {
        format!(
            "the MCP handshake with {shown} failed ({error}); check the daemon's MCP access and compare daemon and shim versions"
        )
    })?;
    let board = net::board_line(&ctx.url, token).await;
    let warning = (!board.starts_with("on")).then(|| {
        format!(
            "the agent board for {shown}: {board}. Memory works without the board; {BOARD_HINT}"
        )
    });
    Ok((
        J::Dict(vec![
            ("credential".into(), J::Str(shown)),
            ("tools".into(), J::Int(tools.to_string())),
            ("board".into(), J::Str(board)),
        ]),
        warning,
    ))
}

/// `connect_cli.verify`: `(results, warnings)` or the first refusal. The
/// token file only Google Antigravity's entry names is not in it (`check_own`).
async fn verify(ctx: &Ctx, rows: &[Row], auth: bool) -> Result<(Vec<J>, Vec<String>), String> {
    let mut credentials: Vec<(Cred, String)> = Vec::new();
    for row in rows {
        if !matches!(row.state, "current" | "change") {
            continue;
        }
        let Some(credential) = &row.credential else {
            continue;
        };
        let Some(credential) = credential else {
            if auth && row.place == "registration" {
                return Err(format!(
                    "{}: the registration in {} has no credential and the daemon requires one; pass --token-file <owner-only file holding its token>",
                    row.client,
                    row.file.as_deref().unwrap_or("None")
                ));
            }
            continue;
        };
        if !credentials.iter().any(|(known, _)| known == credential) {
            credentials.push((
                credential.clone(),
                format!(
                    "{} {} ({})",
                    row.client,
                    row.place,
                    row.file.as_deref().unwrap_or("None")
                ),
            ));
        }
    }
    let own = rows.iter().any(|row| {
        row.antigravity
            .as_ref()
            .is_some_and(|plan| plan.has_token())
    });
    // Its token is checked apart (`check_antigravity`). Other registrations
    // that send none are still checked with none.
    let others = rows.iter().any(|row| {
        row.client != antigravity::CLIENT
            && matches!(row.state, "current" | "change")
            && row.credential.is_some()
    });
    if credentials.is_empty() && (others || !own) {
        credentials.push((Cred::None, "no credential".to_owned()));
    }
    let mut results = Vec::new();
    let mut warnings = Vec::new();
    for (credential, label) in credentials {
        let shown = shown_credential(&credential, &label);
        let token = match &credential {
            Cred::File(value) => {
                Some(check_token_file(value).map_err(|recovery| format!("{shown}: {recovery}"))?)
            }
            Cred::Literal(value) => {
                if crate::credentials::decode_token(value.as_bytes()).is_err() {
                    return Err(format!("{shown} is not a well-formed token"));
                }
                Some(value.clone())
            }
            Cred::None => None,
        };
        let (result, warning) = verify_one(ctx, &credential, shown, token.as_deref()).await?;
        results.push(result);
        warnings.extend(warning);
    }
    Ok((results, warnings))
}

/// Google Antigravity's token against the target: the token it accepted, with
/// its result and warning. Apart from `verify`, because a refusal here must
/// not stop the other clients.
async fn check_antigravity(
    ctx: &Ctx,
    plan: &antigravity::Plan,
) -> Result<(String, J, Option<String>), String> {
    let (file, token) = plan.token()?;
    let shown = shown_credential(&Cred::File(file), "");
    // Both requests send what was read once: the file may change meanwhile.
    let credential = Cred::Literal(token.clone());
    let (result, warning) = verify_one(ctx, &credential, shown, Some(&token)).await?;
    Ok((token, result, warning))
}

/// Add Google Antigravity's row after the other clients' rows. It is decided
/// from theirs, and from whether the target needs a token.
fn add_antigravity(ctx: &Ctx, rows: &mut Vec<Row>, needs_token: bool) -> Result<(), Refusal> {
    if let Some(row) = antigravity::row(ctx, rows, needs_token)? {
        let index = rows
            .iter()
            .rposition(|row| CLIENTS.contains(&row.client))
            .map_or(0, |last| last + 1);
        rows.insert(index, row);
    }
    Ok(())
}

struct Step {
    path: PathBuf,
    original: Option<Vec<u8>>,
    written: Option<Vec<u8>>,
    backup: Option<String>,
}

struct WriteFailed {
    path: PathBuf,
    reason: String,
    /// What a transaction that compensated itself did (Codex's app-server
    /// write), in the rollback list's shape; its files are not this run's
    /// to restore.
    events: Vec<J>,
}

/// `_apply_json`'s read-back: `Ok(Some(reason))` raises `_WriteFailed`
/// as it stands; `Err` takes the except branch, which refreshes `written`.
fn read_back(path: &std::path::Path, data: &pyjson::Dict) -> Result<Option<String>, files::Fail> {
    let differs = || {
        Ok(Some(
            "the read-back differs from what was written".to_owned(),
        ))
    };
    match files::load_json(path) {
        Ok(files::Read::Ok(read)) => {
            if pyjson::py_eq(&J::Dict(read), &J::Dict(data.clone())) {
                Ok(None)
            } else {
                differs()
            }
        }
        // HelperError from _load_json is caught like any write failure.
        Ok(files::Read::Error(message)) => Err(files::Fail::Helper(message)),
        // A missing file reads as {}; Python's reading of what this reader
        // cannot hold (a lone surrogate, deep nesting) is not what was written.
        Ok(files::Read::Missing) | Err(_) => differs(),
    }
}

/// `connect_cli._apply_json`.
fn apply_json(row: &mut Row, steps: &mut Vec<Step>) -> Result<(), WriteFailed> {
    let spec = row.json.as_ref().expect("a change row of a JSON file");
    let path = spec.path.clone();
    // The preflight read every target before any effect; a read error now
    // is a change under the run (where the oracle's `_bytes` would raise).
    let original = match files::bytes(&path) {
        Ok(original) => original,
        Err(error) => {
            return Err(WriteFailed {
                reason: files::os_error_name(&error).to_owned(),
                path,
                events: Vec::new(),
            });
        }
    };
    steps.push(Step {
        path: path.clone(),
        original,
        written: None,
        backup: None,
    });
    let record = steps.len() - 1;
    let pointer = spec.pointer.clone();
    let edits = spec.edits.clone();
    let mut backup = None;
    let mut created = false;
    let outcome = (|| -> Result<Option<String>, files::Fail> {
        let mut data = match files::load_json(&path) {
            Ok(files::Read::Ok(data)) => data,
            Ok(files::Read::Error(message)) => return Err(files::Fail::Helper(message)),
            Ok(files::Read::Missing) => Vec::new(),
            Err(_) => return Err(files::Fail::Name("ValueError")),
        };
        let (last, parents) = pointer.split_last().expect("a pointer");
        let mut node = &mut data;
        for part in parents {
            node = match pyjson::get_mut(node, part) {
                Some(J::Dict(child)) => child,
                Some(_) => return Err(files::Fail::Name("TypeError")),
                None => return Err(files::Fail::Name("KeyError")),
            };
        }
        let env = match node.iter().find(|(k, _)| k == last).map(|(_, v)| v) {
            None | Some(J::Null) => Vec::new(),
            Some(J::Dict(env)) => env.clone(),
            Some(_) => {
                return Err(files::Fail::Helper(format!(
                    "{} is not a JSON object",
                    pointer.join(".")
                )));
            }
        };
        pyjson::set(node, last, J::Dict(discover::after(&env, &edits)));
        if steps[record].original.is_some() {
            backup = Some(files::backup(&path)?);
        } else {
            created = true;
        }
        files::write_json(&path, &data)?;
        steps[record].written = files::bytes(&path).ok().flatten();
        read_back(&path, &data)
    })();
    steps[record].backup = backup.clone();
    row.backup = backup;
    row.created |= created;
    match outcome {
        Ok(None) => Ok(()),
        Ok(Some(reason)) => Err(WriteFailed {
            path,
            reason,
            events: Vec::new(),
        }),
        Err(fail) => {
            steps[record].written = files::bytes(&path).ok().flatten();
            Err(WriteFailed {
                path,
                reason: match fail {
                    files::Fail::Helper(message) => message,
                    files::Fail::Name(name) => name.to_owned(),
                },
                events: Vec::new(),
            })
        }
    }
}

fn show(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `connect_cli._rollback`.
fn rollback(steps: &[Step], created: &[PathBuf]) -> Vec<J> {
    let mut outcome = Vec::new();
    let text = |value: &Option<String>| value.clone().map_or(J::Null, J::Str);
    for record in steps.iter().rev() {
        let file = J::Str(show(&record.path));
        if record.written == record.original {
            if record.backup.is_some() {
                outcome.push(J::Dict(vec![
                    ("file".into(), file),
                    ("state".into(), J::Str("unchanged".into())),
                    ("backup".into(), text(&record.backup)),
                    (
                        "detail".into(),
                        J::Str("not changed by this run; its backup can be deleted".into()),
                    ),
                ]));
            }
            continue;
        }
        // A file that cannot be read now is left as it is, with its backup.
        if !matches!(files::bytes(&record.path), Ok(current) if current == record.written) {
            outcome.push(J::Dict(vec![
                ("file".into(), file),
                ("state".into(), J::Str("left".into())),
                ("backup".into(), text(&record.backup)),
                (
                    "detail".into(),
                    J::Str(
                        "changed under the edit since this run wrote it; left as it is now, backup kept"
                            .into(),
                    ),
                ),
            ]));
            continue;
        }
        let restored = match &record.original {
            None => std::fs::remove_file(&record.path)
                .map(|()| {
                    J::Dict(vec![
                        ("file".into(), file.clone()),
                        ("state".into(), J::Str("removed".into())),
                    ])
                })
                .map_err(|error| files::os_error_name(&error)),
            Some(original) => files::write_private(&record.path, original)
                .map(|()| {
                    J::Dict(vec![
                        ("file".into(), file.clone()),
                        ("state".into(), J::Str("restored".into())),
                        ("backup".into(), text(&record.backup)),
                    ])
                })
                .map_err(|fail| match fail {
                    files::Fail::Name(name) => name,
                    files::Fail::Helper(_) => "OSError",
                }),
        };
        outcome.push(restored.unwrap_or_else(|name| {
            J::Dict(vec![
                ("file".into(), file),
                ("state".into(), J::Str("failed".into())),
                ("backup".into(), text(&record.backup)),
                (
                    "detail".into(),
                    J::Str(format!(
                        "could not be restored ({name}); restore it from its backup"
                    )),
                ),
            ])
        }));
    }
    for path in created {
        match std::fs::remove_file(path) {
            Ok(()) => outcome.push(J::Dict(vec![
                ("file".into(), J::Str(show(path))),
                ("state".into(), J::Str("removed".into())),
            ])),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => outcome.push(J::Dict(vec![
                ("file".into(), J::Str(show(path))),
                ("state".into(), J::Str("failed".into())),
                (
                    "detail".into(),
                    J::Str(format!(
                        "could not be removed ({})",
                        files::os_error_name(&error)
                    )),
                ),
            ])),
        }
    }
    outcome
}

/// `connect_cli._restart`.
fn restart(ctx: &Ctx, rows: &[Row]) -> J {
    let desktop = rows
        .iter()
        .any(|row| row.client == "claude-desktop" && row.state == "change");
    let table = procs::list().ok().flatten();
    let (pids, detail) = match (table, &ctx.layout) {
        (Some(table), Some(layout)) => {
            let held = paths::forms(&layout.root);
            let own = [Some(std::process::id()), procs::parent_pid(&table)];
            let mut pids: Vec<u32> = table
                .iter()
                .filter(|(pid, _, image)| {
                    !own.contains(&Some(*pid)) && paths::inside(image, &held)
                })
                .map(|(pid, _, _)| *pid)
                .collect();
            pids.sort_unstable();
            let detail = if pids.is_empty() {
                "no process runs a shim runtime".to_owned()
            } else {
                format!(
                    "{} process{} run a shim runtime ({}): restart those sessions; each keeps the old daemon until it restarts",
                    pids.len(),
                    if pids.len() != 1 { "es" } else { "" },
                    pids.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
                )
            };
            (pids, detail)
        }
        _ => (
            Vec::new(),
            "the process table could not be read: restart every running Claude Code, Codex and Gemini CLI session".to_owned(),
        ),
    };
    J::Dict(vec![
        (
            "pids".into(),
            J::List(pids.iter().map(|pid| J::Int(pid.to_string())).collect()),
        ),
        ("claude_desktop".into(), J::Bool(desktop)),
        ("detail".into(), J::Str(detail)),
    ])
}

fn health_ok(health: &Option<J>) -> bool {
    health
        .as_ref()
        .and_then(J::as_dict)
        .and_then(|health| pyjson::get(health, "status"))
        .and_then(J::as_str)
        == Some("ok")
}

/// Read stdin's first bytes the way `stream.read(MAX_TOKEN_BYTES + 3)` does.
/// Re-point the Windows User-scope daemon URL a change row names, keeping
/// its registry type, and tell running programs; the note to print, or the
/// failure (the registrations are already re-pointed) with the one command
/// that finishes it.
fn apply_user_env(
    rows: &[Row],
    url: &str,
    backend: &dyn user_env::Backend,
) -> Result<Option<String>, String> {
    let Some(old) = rows
        .iter()
        .find(|row| row.state == "change" && row.user_env.is_some())
        .and_then(|row| row.user_env.clone())
    else {
        return Ok(None);
    };
    let before = url::shown(&old.data).unwrap_or_else(|_| "another daemon".to_owned());
    let wanted = user_env::Value {
        kind: old.kind.clone(),
        data: url.to_owned(),
    };
    match backend.set_user(URL_KEY, &wanted) {
        Ok(()) => {
            backend.broadcast();
            Ok(Some(format!(
                "the Windows User-scope {URL_KEY} now names {url} (it named {before}); new processes inherit it, and programs already running keep the old value until they restart"
            )))
        }
        Err(cause) => Err(format!(
            "{}the Windows User-scope {URL_KEY} was not changed ({cause}) and still names {before}; finish it in PowerShell: {}",
            if files_moved(rows) {
                format!("the client registrations now name {url} (backups above), but ")
            } else {
                String::new()
            },
            user_env::powershell_set(URL_KEY, url, "User")
        )),
    }
}

/// Some client file was re-pointed (a registration, or Codex's), so a
/// later failure says the registrations already name the new daemon.
fn files_moved(rows: &[Row]) -> bool {
    rows.iter().any(|row| {
        row.state == "change"
            && (row.json.is_some() || row.codex.is_some() || row.antigravity.is_some())
    })
}

/// Discovery with the Codex rows, read from Codex's app-server when Codex
/// is selected and its registration exists.
async fn discover_rows(ctx: &Ctx) -> Result<Vec<Row>, Refusal> {
    let codex = if ctx.clients.contains(&"codex") {
        codex::rows(ctx, &codex::AppServer).await?
    } else {
        Vec::new()
    };
    discover::discover(ctx, codex)
}

/// One line from stdin (`--read-code` without a terminal).
fn stdin_line() -> String {
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    line
}

fn stdin_token() -> Vec<u8> {
    let mut data = Vec::new();
    let _ = std::io::stdin()
        .lock()
        .take((crate::credentials::MAX_TOKEN_BYTES + 3) as u64)
        .read_to_end(&mut data);
    data
}

async fn connect(args: args::Args) -> Result<u8, Refusal> {
    let pairing = args.code.is_some() || args.read_code;
    // Validate input and discover all write targets before any mutation.
    let url = match url::validated(&args.url)? {
        Ok(url) => url,
        Err(()) => {
            let shown = url::shown(&args.url)?;
            return Ok(Report::new(args.json).fail(
                EXIT_USAGE,
                format!(
                    "the daemon URL given ({shown}) is not an http(s) origin: give one such as http://100.64.0.2:8765, with no path, query, fragment or credentials"
                ),
            ));
        }
    };
    let leaving = match args.leaving.as_deref().map(url::validated).transpose()? {
        None => None,
        Some(Ok(url)) => Some(url),
        Some(Err(())) => {
            return Ok(Report::new(args.json).fail(
                EXIT_USAGE,
                "--leaving takes the http(s) origin the bank moved away from, such as http://127.0.0.1:8765"
                    .to_owned(),
            ));
        }
    };
    let client_value = args.client.clone().unwrap_or_else(|| "all".to_owned());
    let Some(selected) = clients(&client_value) else {
        let shown = pyjson::py_repr(&client_value);
        return Ok(Report::new(args.json).fail(
            EXIT_USAGE,
            format!("--client takes {} or all (got {shown})", CLIENTS.join(", ")),
        ));
    };
    if pairing && args.read_token {
        return Ok(Report::new(args.json).fail(
            EXIT_USAGE,
            "--code/--read-code pair a new token and --read-token stores one you already have; pass one of them"
                .to_owned(),
        ));
    }
    if args.code.is_some() && args.read_code {
        return Ok(Report::new(args.json).fail(
            EXIT_USAGE,
            "give the pairing code with --code or --read-code, not both".to_owned(),
        ));
    }
    if args.read_token && args.token_file.is_none() {
        return Ok(Report::new(args.json).fail(
            EXIT_USAGE,
            "--read-token creates the file --token-file names; pass both".to_owned(),
        ));
    }
    let token_file = args
        .token_file
        .as_deref()
        .map(token_file_path)
        .transpose()?;
    if (args.read_token || pairing)
        && let Some(token_file) = &token_file
        && std::fs::symlink_metadata(token_file).is_ok()
    {
        let flag = if args.read_token {
            "--read-token"
        } else {
            "pairing"
        };
        return Ok(Report::new(args.json).fail(
            EXIT_USAGE,
            format!(
                "{token_file} already exists; {flag} creates a token file but never replaces one"
            ),
        ));
    }
    // The code is read once, and never echoed or reported.
    let code = if pairing {
        let text = match &args.code {
            Some(code) => code.clone(),
            None if terminal::interactive() => match terminal::hidden("pairing code: ").await {
                Ok(line) => line,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => return Ok(130),
                Err(error) => {
                    return Ok(Report::new(args.json).fail(
                        EXIT_USAGE,
                        format!(
                            "the pairing code could not be read from the terminal ({error}); give it with --code, or write it on stdin with no terminal attached (nothing was changed)"
                        ),
                    ));
                }
            },
            None => stdin_line(),
        };
        match crate::cli::pairing::normalize_for_connect(&text) {
            Some(code) => Some(code),
            None => {
                return Ok(Report::new(args.json).fail(
                    EXIT_USAGE,
                    "that is not a pairing code: it has 12 letters and digits, shown as XXXX-XXXX-XXXX (nothing was changed)"
                        .to_owned(),
                ));
            }
        }
    } else {
        None
    };
    let remote = !url::is_loopback(&url)?;
    // Discovery prints nothing, so it runs before any
    // request; the oracle runs it after /health.
    let mut ctx = Ctx {
        url: url.clone(),
        remote,
        token_file: token_file
            .clone()
            .or_else(|| pairing.then(|| PAIRED_TOKEN_FILE.to_owned())),
        clients: selected.clone(),
        antigravity_named: client_value
            .split(',')
            .any(|name| pyjson::py_strip(name) == antigravity::CLIENT),
        leaving,
        layout: paths::layout()?,
    };
    let mut rows = discover_rows(&ctx).await?;
    // A Ctrl-C that stopped a scheduler query during discovery stops the run.
    if schedule::backend().cancelled() {
        return Ok(130);
    }
    // `_bytes` raises on anything but FileNotFoundError; read every target
    // now so an unreadable target is refused before any effect.
    for row in rows.iter().filter(|row| row.state == "change") {
        if let Some(spec) = &row.json {
            files::bytes(&spec.path).map_err(|error| {
                Refusal(format!(
                    "cannot back up {} ({}); restore read access before running connect",
                    spec.path.display(),
                    files::os_error_name(&error)
                ))
            })?;
        }
    }

    if !args.dry_run {
        tokens_sendable(&rows, token_file.as_deref())?;
    }

    let mut report = Report::new(args.json);
    for warning in paths::xdg_warnings() {
        if !report.warn(warning) {
            return Ok(EXIT_STDERR_REFUSED);
        }
    }
    report.url = Some(url.clone());
    report.remote = Some(remote);
    report.dry_run = args.dry_run;
    let health = net::probe_health(&url).await?;
    let health_dict = health.as_ref().and_then(J::as_dict).cloned();
    let Some(health_dict) = health_dict.filter(|_| health_ok(&health)) else {
        let status = match health.as_ref().and_then(J::as_dict) {
            Some(dict) => format!(
                " (status: {})",
                pyjson::get(dict, "status").map_or(Ok("None".to_owned()), J::py_str)?
            ),
            None => String::new(),
        };
        return Ok(report.fail(
            EXIT_REFUSED,
            format!(
                "the daemon at {url} did not answer /health with status ok{status}; nothing was changed"
            ),
        ));
    };
    let auth = pyjson::get(&health_dict, "auth").cloned();
    if remote && auth == Some(J::Bool(false)) {
        return Ok(report.fail(
            EXIT_REFUSED,
            format!(
                "the daemon at {url} runs without a bearer token (auth: false). An unauthenticated bank must never be reached over a network: set PSEUDOLIFE_MCP_TOKEN for the daemon on its host, restart it, and re-run. Nothing was changed"
            ),
        ));
    }
    if pairing && auth != Some(J::Bool(true)) {
        return Ok(report.fail(
            EXIT_REFUSED,
            format!(
                "the daemon at {url} does not report authentication, and pairing needs a daemon with a bearer token. Nothing was changed"
            ),
        ));
    }
    let version = pyjson::get(&health_dict, "version").cloned();
    let version_shown = match &version {
        Some(value) if value.truthy() => value.py_str()?,
        _ => "unknown".to_owned(),
    };

    let auth_required = auth != Some(J::Bool(false));
    add_antigravity(&ctx, &mut rows, auth_required)?;
    if !args.dry_run {
        tokens_sendable(&rows, token_file.as_deref())?;
    }

    // ---- report the plan before any mutation ----
    report.daemon = Some((version.unwrap_or(J::Null), auth.clone().unwrap_or(J::Null)));
    if remote
        && url.starts_with("http://")
        && !report.warn(format!(
            "WARNING: {url} is plain HTTP: the link itself is unencrypted, so it must be a private network such as a tailnet, or a TLS reverse proxy must front the daemon."
        ))
    {
        return Ok(EXIT_STDERR_REFUSED);
    }
    report.say(&format!(
        "connect: {url} ({}; daemon {version_shown}, auth {})",
        if remote {
            "another machine"
        } else {
            "this machine"
        },
        if auth.as_ref().is_some_and(J::truthy) {
            "on"
        } else {
            "off"
        }
    ));
    report.plan(&rows);
    let manual = rows.iter().filter(|row| row.state == "manual").count();
    let client_row =
        |row: &Row, states: &[&str]| CLIENTS.contains(&row.client) && states.contains(&row.state);
    if pairing {
        let mut sharing: Vec<&str> = rows
            .iter()
            .filter(|row| row.place == "registration" && client_row(row, &["current", "change"]))
            .map(|row| row.client)
            .collect();
        sharing.sort_unstable();
        sharing.dedup();
        if sharing.len() > 1
            && !report.warn(format!(
                "{} clients ({}) will share one principal through this pairing code; invite one name per client (`pseudolife-mcp invite <new name>` on the daemon host, then one `connect --code` per client with --client) to keep their writes apart",
                sharing.len(),
                sharing.join(", ")
            ))
        {
            return Ok(EXIT_STDERR_REFUSED);
        }
    }
    let unpaired = if pairing {
        " The pairing code was not redeemed: run the installer with it instead (option 2, or --pairing-code / -PairingCode)"
    } else {
        ""
    };
    if !rows
        .iter()
        .any(|row| client_row(row, &["current", "change"]))
    {
        // A machine without Google Antigravity is not told about it.
        let names = selected
            .iter()
            .copied()
            .filter(|name| {
                *name != antigravity::CLIENT || rows.iter().any(|row| row.client == *name)
            })
            .collect::<Vec<_>>()
            .join(", ");
        if rows.iter().any(|row| client_row(row, &["manual"])) {
            return Ok(report.fail(
                EXIT_NOTHING,
                format!(
                    "no registration connect can write was found for {names}: {} manual action (listed above).{unpaired}",
                    places(manual)
                ),
            ));
        }
        return Ok(report.fail(
            EXIT_NOTHING,
            format!(
                "no registration of the shim was found for {names}; register a client first (the commands are above), or run the installer.{unpaired}"
            ),
        ));
    }
    let changes = rows.iter().filter(|row| row.state == "change").count();
    if args.dry_run {
        report.note(format!(
            "dry run: nothing was written and no token was sent; the credentials are verified only on a real run{}",
            if pairing {
                "; the pairing code was not redeemed"
            } else {
                ""
            }
        ));
        return Ok(report.finish(EXIT_OK));
    }
    if changes == 0 {
        report.note(if manual > 0 {
            format!(
                "{} manual action (listed above); nothing else to write",
                places(manual)
            )
        } else {
            format!("every place already names {url}; nothing to write")
        });
        return Ok(report.finish(EXIT_OK));
    }
    // ---- confirm, before any authenticated request ----
    if !args.yes {
        if !terminal::interactive() {
            return Ok(report.fail(
                EXIT_USAGE,
                "this run is not interactive: re-run with --yes to apply the plan above (nothing was changed)"
                    .to_owned(),
            ));
        }
        if !terminal::ask("Apply these changes? [y/N] ").await {
            return Ok(report.fail(EXIT_USAGE, "not confirmed; nothing was changed".to_owned()));
        }
    }
    let mut created: Vec<PathBuf> = Vec::new();
    if args.read_token
        && let Some(token_file) = &token_file
    {
        // Read only now, just before the write, as the oracle reads it.
        let data = if terminal::interactive() {
            match terminal::hidden("token: ").await {
                Ok(line) => line.trim_end_matches(['\r', '\n']).as_bytes().to_vec(),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => return Ok(130),
                Err(error) => {
                    return Ok(report.fail(
                        EXIT_USAGE,
                        format!(
                            "the token could not be read from the terminal ({error}); write it on stdin with no terminal attached, or give --token-file an existing file without --read-token (nothing was changed)"
                        ),
                    ));
                }
            }
        } else {
            stdin_token()
        };
        match files::write_token_file_for(
            std::path::Path::new(token_file),
            &data,
            "stdin (--read-token)",
        ) {
            Ok(()) => created.push(PathBuf::from(token_file)),
            Err(files::TokenFail::Helper(message)) => {
                return Ok(report.fail(EXIT_USAGE, format!("{message}; nothing was changed")));
            }
            Err(files::TokenFail::Name(name)) => {
                return Ok(report.fail(
                    EXIT_USAGE,
                    format!(
                        "{name} while writing {token_file}; check its directory's permissions. Nothing was changed"
                    ),
                ));
            }
        }
    }

    // ---- pair: the code is spent from here on ----
    let mut kept = String::new();
    if let Some(code) = &code {
        // The paired file is never in `created`, so no failure below removes
        // the only copy of a token the daemon now accepts.
        // What this run is limited to, for the retry a lost reply asks for.
        let mut selection = String::new();
        if args.client.is_some() {
            // `all` stays `all`: a list that names Antigravity would also
            // take an entry along that this run was not to move.
            let named = if ctx.antigravity_named || selected.len() < CLIENTS.len() {
                selected.join(",")
            } else {
                "all".to_owned()
            };
            selection.push_str(&format!(" --client {named}"));
        }
        if let Some(leaving) = &ctx.leaving {
            let leaving = crate::cli::installer::antigravity::argument(leaving);
            selection.push_str(&format!(" --leaving {leaving}"));
        }
        let paired = match crate::cli::pairing::redeem_for_connect(
            &url,
            code,
            token_file.as_deref(),
            &selection,
        )
        .await
        {
            Ok(paired) => paired,
            Err(()) => {
                return Ok(report.fail(
                    EXIT_REFUSED,
                    "pairing did not complete: the pairing request could not be made here. No client configuration was written"
                        .to_owned(),
                ));
            }
        };
        let field = |key: &str| paired[key].as_str().map(str::to_owned);
        report.pairing = Some(J::Dict(
            ["state", "principal", "tier", "bank", "token_file"]
                .iter()
                .map(|key| ((*key).to_owned(), field(key).map_or(J::Null, J::Str)))
                .collect(),
        ));
        for line in paired["warnings"].as_array().into_iter().flatten() {
            if let Some(line) = line.as_str()
                && !report.warn(line.to_owned())
            {
                return Ok(EXIT_STDERR_REFUSED);
            }
        }
        if paired["exit"].as_i64() != Some(0) && paired["exit"].as_str() != Some("0") {
            return Ok(report.fail(
                EXIT_REFUSED,
                format!(
                    "pairing did not complete: {}. No client configuration was written",
                    field("error").unwrap_or_else(|| "the daemon gave no reason".to_owned())
                ),
            ));
        }
        let Some(paired_file) = field("token_file") else {
            return Ok(report.fail(
                EXIT_REFUSED,
                "pairing completed but named no token file. No client configuration was written"
                    .to_owned(),
            ));
        };
        kept = format!(
            " The paired token file {paired_file} is kept: the code is spent, and the daemon accepts this token"
        );
        report.say(&format!(
            "paired: {} on {url}; token file {paired_file}",
            field("principal")
                .unwrap_or_else(|| "a principal whose name could not be used".to_owned())
        ));
        ctx.token_file = Some(paired_file);
        let again = discover_rows(&ctx).await.and_then(|mut rows| {
            add_antigravity(&ctx, &mut rows, auth_required)?;
            Ok(rows)
        });
        rows = match again {
            Ok(rows) => rows,
            Err(_) => {
                return Ok(report.fail(
                    EXIT_REFUSED,
                    format!("the client registrations could not be read again after pairing. Nothing was written.{kept}"),
                ));
            }
        };
        report.rows = rows.iter().map(Row::public).collect();
    }

    let at = rows
        .iter()
        .position(|row| row.state == "change" && row.antigravity.is_some());
    let mut antigravity_left: Option<String> = None;
    if let Some(plan) = at.and_then(|at| rows[at].antigravity.as_mut())
        && let Err(cause) = plan.stage()
    {
        antigravity_left = Some(plan.left(&ctx, &cause));
    }
    let mut antigravity_token = None;

    // ---- verify every credential against the target ----
    let (mut results, mut warnings) = match verify(&ctx, &rows, auth_required).await {
        Ok(found) => found,
        Err(failure) => {
            for path in &created {
                let _ = std::fs::remove_file(path);
            }
            return Ok(report.fail(
                EXIT_REFUSED,
                format!("{failure}. Nothing was written.{kept}"),
            ));
        }
    };
    // Google Antigravity's token, whose refusal leaves only its entry.
    if let Some(at) = at
        && antigravity_left.is_none()
        && let Some(plan) = rows[at]
            .antigravity
            .as_ref()
            .filter(|plan| plan.has_token())
    {
        match check_antigravity(&ctx, plan).await {
            Ok((token, result, warning)) => {
                antigravity_token = Some(token);
                // Another client may have been checked with the same file.
                if !results.contains(&result) {
                    results.push(result);
                    warnings.extend(warning);
                }
            }
            Err(cause) => antigravity_left = Some(plan.left(&ctx, &cause)),
        }
    }
    if antigravity_left.is_none()
        && let Some(plan) = at.and_then(|at| rows[at].antigravity.as_mut())
        && let Err(cause) = plan.accept(antigravity_token.as_deref())
    {
        antigravity_left = Some(plan.left(&ctx, &cause));
    }
    if changes == 1
        && let (Some(at), Some(line)) = (at, &antigravity_left)
    {
        rows[at].leave(line);
        report.rows = rows.iter().map(Row::public).collect();
        report.only_antigravity_left = true;
        // A token typed for this entry stays where it was put. The file may be
        // somebody else's by now, so nobody is told to remove it.
        let typed = if created.is_empty() {
            ""
        } else {
            ". The next --read-token needs a file name that is not in use yet"
        };
        return Ok(report.fail(
            EXIT_REFUSED,
            format!("{line}. No registration was written.{typed}{kept}"),
        ));
    }
    report.verification = results.clone();
    for line in warnings {
        if !report.warn(line) {
            // The oracle stops here: nothing is written, and a token file
            // this run created stays.
            return Ok(EXIT_STDERR_REFUSED);
        }
    }

    // Antigravity comes last, and nothing is remembered between runs: this
    // line is what finishes a run that is stopped before that.
    if changes > 1
        && antigravity_left.is_none()
        && let Some(plan) = at.and_then(|at| rows[at].antigravity.as_ref())
    {
        report.say(&format!(
            "  Google Antigravity is written last. If this run is stopped before that: {}",
            plan.command(&ctx)
        ));
    }

    // ---- apply, all or nothing ----
    APPLYING.store(true, Ordering::SeqCst);
    let mut steps = Vec::new();
    let mut codex_done = false;
    for index in 0..rows.len() {
        if rows[index].state != "change" {
            continue;
        }
        let applied = if rows[index].json.is_some() {
            apply_json(&mut rows[index], &mut steps)
        } else if rows[index].codex.is_some() && !codex_done {
            codex_done = true;
            let mut codex_rows: Vec<&mut Row> =
                rows.iter_mut().filter(|row| row.codex.is_some()).collect();
            codex::apply(&ctx, &mut codex_rows, &mut steps, &codex::AppServer).await
        } else {
            continue;
        };
        if let Err(failure) = applied {
            let mut outcome = failure.events.clone();
            outcome.extend(rollback(&steps, &created));
            for item in &outcome {
                let item = item.as_dict().expect("an outcome");
                let field = |key: &str| {
                    pyjson::get(item, key)
                        .and_then(J::as_str)
                        .map(str::to_owned)
                };
                let state = field("state").unwrap_or_default();
                let mut line = format!("  {state:<8} {}", field("file").unwrap_or_default());
                if let Some(detail) = field("detail").filter(|d| !d.is_empty()) {
                    line.push_str(&format!(": {detail}"));
                }
                if let Some(backup) = field("backup").filter(|b| !b.is_empty())
                    && state != "restored"
                {
                    line.push_str(&format!(" (backup {backup})"));
                }
                report.say(&line);
            }
            report.rollback = outcome;
            return Ok(report.fail(
                EXIT_FAILED,
                format!(
                    "writing {} failed ({}); every file this run wrote was rolled back as listed above.{kept}",
                    show(&failure.path),
                    failure.reason
                ),
            ));
        }
    }

    // ---- Google Antigravity's entry, once the others stand ----
    let mut late_failures = Vec::new();
    if let Some(at) = at {
        let plan = rows[at].antigravity.as_ref().expect("its change row");
        if antigravity_left.is_none() {
            match plan.apply(antigravity_token.as_deref()) {
                Ok(backup) => rows[at].backup = backup.as_deref().map(show),
                Err(cause) => antigravity_left = Some(plan.left(&ctx, &cause)),
            }
        }
        if let Some(line) = &antigravity_left {
            rows[at].leave(line);
            if changes == 1 {
                // Nothing else was to be written. A token file this run
                // created stays: the command above names it.
                report.rows = rows.iter().map(Row::public).collect();
                report.only_antigravity_left = true;
                return Ok(report.fail(
                    EXIT_FAILED,
                    format!("{line}. Nothing else was written.{kept}"),
                ));
            }
            late_failures.push(line.clone());
        }
    }

    // ---- report and check ----
    report.rows = rows.iter().map(Row::public).collect();
    for row in &rows {
        if let Some(backup) = &row.backup {
            report.say(&format!("  backup: {backup}"));
        }
    }
    for result in &results {
        let result = result.as_dict().expect("a result");
        let field = |key: &str| match pyjson::get(result, key) {
            Some(J::Str(text)) => text.clone(),
            Some(J::Int(text)) => text.clone(),
            _ => String::new(),
        };
        report.say(&format!(
            "  verified: {}: {} tools; board {}",
            field("credential"),
            field("tools"),
            field("board")
        ));
    }
    // ---- the Windows User-scope daemon URL and the unattended-update
    // schedules, after the registrations ----
    // A failure here leaves the registrations re-pointed: the restart notes
    // and the post-apply check still run, then the run ends with every one.
    match apply_user_env(&rows, &url, user_env::backend().as_ref()) {
        Ok(Some(line)) => report.note(line),
        Ok(None) => {}
        Err(line) => late_failures.push(line),
    }
    let (notes, failures) = schedule::apply(
        &rows,
        &url,
        files_moved(&rows),
        schedule::backend().as_ref(),
    );
    for line in notes {
        report.note(line);
    }
    late_failures.extend(failures);
    APPLYING.store(false, Ordering::SeqCst);
    if INTERRUPTED.load(Ordering::SeqCst) || schedule::backend().cancelled() {
        late_failures.push(
            "interrupted: the changes above were written, and the restart notes and the post-apply check did not run; re-run connect to check them".to_owned(),
        );
        return Ok(report.fail(130, late_failures.join(". Also: ")));
    }
    let restarted = restart(&ctx, &rows);
    let detail = restarted
        .as_dict()
        .and_then(|r| pyjson::get(r, "detail"))
        .and_then(J::as_str)
        .unwrap_or_default()
        .to_owned();
    let desktop = restarted
        .as_dict()
        .and_then(|r| pyjson::get(r, "claude_desktop"))
        .is_some_and(J::truthy);
    report.restart = Some(restarted);
    report.note(format!("restart: {detail}"));
    if desktop {
        report.note(
            "restart Claude Desktop: fully quit it (tray/menu-bar icon, not just the window) and relaunch it"
                .to_owned(),
        );
    }
    if rows
        .iter()
        .any(|row| row.state == "change" && row.antigravity.is_some())
    {
        report.note(
            "restart Google Antigravity: it keeps the old daemon until its MCP servers start again"
                .to_owned(),
        );
    }
    report.note(format!(
        "the agent board keys each session's address by the daemon URL, so sessions get new addresses on {url}; the old state stays in place, and peers see this machine's sessions under the new ones"
    ));
    // The files are read last: that is how the run leaves them.
    let after = net::probe_health(&url).await.unwrap_or(None);
    let again = discover_rows(&ctx).await.and_then(|mut rows| {
        add_antigravity(&ctx, &mut rows, auth_required)?;
        Ok(rows)
    });
    // The entry this run wrote must still be there and usable: Antigravity
    // saves the file itself, and what is there now is its user's to look at.
    if antigravity_left.is_none()
        && let Some(at) = at
        && let Some(line) = rows[at]
            .antigravity
            .as_ref()
            .and_then(|plan| plan.disturbed(&ctx))
    {
        rows[at].leave(&line);
        report.rows = rows.iter().map(Row::public).collect();
        late_failures.push(line.clone());
        antigravity_left = Some(line);
    }
    let pending: Vec<String> = match again {
        Ok(again) => again
            .iter()
            .filter(|row| CLIENTS.contains(&row.client) && row.state == "change")
            // For an entry this run was to write, its own look above has the
            // last word: the file it was copied from may have changed since.
            .filter(|row| row.client != antigravity::CLIENT || at.is_none())
            .map(|row| {
                format!(
                    "{} {} ({})",
                    row.client,
                    row.place,
                    row.file.as_deref().unwrap_or("None")
                )
            })
            .collect(),
        Err(_) => vec!["the post-apply re-read".to_owned()],
    };
    if !pending.is_empty() || !health_ok(&after) {
        let what = if pending.is_empty() {
            format!("the daemon at {url} stopped answering /health")
        } else {
            pending.join(", ")
        };
        let check = format!(
            "applied, but the post-apply check failed: {what}. The backups are listed above; restore them or re-run connect"
        );
        late_failures.push(check);
        return Ok(report.fail(EXIT_UNVERIFIED, late_failures.join(". Also: ")));
    }
    report.note(
        "post-apply check: every place names the daemon, and it answers /health; run `pseudolife-mcp doctor` from a client's environment for the full check"
            .to_owned(),
    );
    if !late_failures.is_empty() {
        report.only_antigravity_left = antigravity_left.is_some() && late_failures.len() == 1;
        return Ok(report.fail(EXIT_UNVERIFIED, late_failures.join(". Also: ")));
    }
    Ok(report.finish(EXIT_OK))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("connect-unit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_read_back_that_is_not_json_takes_the_helper_error_branch() {
        // C1: _load_json raises HelperError, caught as a write failure whose
        // except branch refreshes `written` before the rollback compares it.
        let path = scratch("settings.json", "{\"env\": ");
        let data = pyjson::loads("{\"env\": {}}").unwrap().unwrap();
        let data = data.as_dict().unwrap();
        match read_back(&path, data) {
            Err(files::Fail::Helper(message)) => {
                assert_eq!(
                    message,
                    "settings.json is not readable JSON; fix it, then re-run"
                )
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_read_back_compares_as_python_dicts_do() {
        // C3: key order and 1 versus 1.0 do not make Python dicts unequal.
        let path = scratch("x.json", "{\"b\": 1.0, \"a\": {\"c\": true}}");
        let data = pyjson::loads("{\"a\": {\"c\": 1}, \"b\": 1}")
            .unwrap()
            .unwrap();
        assert!(matches!(
            read_back(&path, data.as_dict().unwrap()),
            Ok(None)
        ));
        let path = scratch("y.json", "{\"a\": 2}");
        let data = pyjson::loads("{\"a\": 1}").unwrap().unwrap();
        assert!(matches!(
            read_back(&path, data.as_dict().unwrap()),
            Ok(Some(_))
        ));
    }

    #[test]
    fn client_lists_follow_the_oracle() {
        assert_eq!(clients("all").unwrap(), CLIENTS.to_vec());
        assert_eq!(clients(" , ").unwrap(), CLIENTS.to_vec());
        assert_eq!(
            clients("gemini, claude-code").unwrap(),
            vec!["claude-code", "gemini"]
        );
        assert!(clients("all,codex").is_none());
        assert!(clients("cursor").is_none());
        assert_eq!(
            clients("antigravity,gemini").unwrap(),
            ["gemini", "antigravity"]
        );
        assert_eq!(places(1), "1 place needs");
        assert_eq!(places(2), "2 places need");
    }
}
