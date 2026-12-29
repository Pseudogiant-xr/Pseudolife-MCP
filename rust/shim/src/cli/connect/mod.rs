//! `pseudolife-mcp connect`: re-point this machine's existing client
//! registrations (Claude Code with its settings copy, Codex through its own
//! app-server, Claude Desktop, Gemini CLI, Google Antigravity) and the
//! unattended-update schedules at a daemon.
//!
//! Every entry it writes names the address and a token file, so nothing that an
//! app inherits decides about its connection. What others inherit, such as the
//! Windows variables, is never changed.
//!
//! The order of a run: an unauthenticated health probe; which login each app
//! uses there (`login.rs`); the plan; one question at a terminal; pairing
//! (`--code` / `--read-code`, the native `pair` transport); every login checked
//! at the daemon; every login stored; then the entries one by one, address and
//! login in one write each, with the earlier file kept. So a run that stops
//! anywhere leaves each app with a pair that works, and the next run finishes
//! without a question. An app whose login the daemon does not accept stays as
//! it is, and one command is named for exactly the apps that are left.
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
use crate::bank_address::Address;
use crate::bank_store::{self, TokenFor};
use crate::cli::entries::Replaced;
use crate::cli::entries::json;
use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

mod args;
mod codex;
mod discover;
pub(in crate::cli) mod files;
#[cfg(test)]
mod kill_tests;
mod login;
#[cfg(test)]
#[path = "native_tests.rs"]
mod native_tests;
pub(in crate::cli) mod net;
pub(in crate::cli) mod pair;
#[cfg(test)]
mod pairs_tests;
pub(in crate::cli) mod paths;
mod procs;
pub(in crate::cli) mod pyjson;
mod schedule;
pub(in crate::cli) mod starts;
pub(super) mod terminal;
mod url;
mod user_env;

use crate::cli::entries::{DESKTOP_SERVER, FILE_KEY, SERVER, TOKEN_KEY, URL_KEY};
use discover::{Ctx, Row};
pub(in crate::cli) use login::moving;
use login::{Given, Logins, argument};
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

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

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

const NO_SPAWN_KEY: &str = "PSEUDOLIFE_MCP_NO_SPAWN";
const STATE_KEY: &str = "PSEUDOLIFE_AGENT_STATE";
const DEFAULT_URL: &str = "http://127.0.0.1:8765";
const CLIENTS: [&str; 5] = [
    "claude-code",
    "codex",
    "claude-desktop",
    "gemini",
    "antigravity",
];
/// The scheduled update's rows.
const SCHEDULE: &str = "unattended-update";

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

#[cfg(test)]
thread_local! {
    /// What a run says, where a test runs it in its own process.
    static SAID: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

/// `line` and a newline, flushed; false when the stream refused either.
fn emit(stream: &mut dyn std::io::Write, line: &str) -> bool {
    #[cfg(test)]
    if SAID.with(|said| {
        let mut said = said.borrow_mut();
        said.as_mut()
            .map(|said| said.extend(line.bytes()))
            .is_some()
    }) {
        return true;
    }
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
    /// What the run does with each app's login, after the other keys; absent
    /// when a token file was given.
    logins: Option<J>,
    /// The one command that finishes what this run left.
    command: Option<String>,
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
            logins: None,
            command: None,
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

    /// Name the one command that finishes the job, on a line of its own.
    fn name_command(&mut self, command: String) {
        self.say(&command);
        self.command = Some(command);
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
            if let Some(logins) = &self.logins {
                data.push(("logins".into(), logins.clone()));
            }
            if let Some(command) = &self.command {
                data.push(("command".into(), J::Str(command.clone())));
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

    /// One line for each app: which login it uses, and where it goes.
    fn say_logins(&mut self, logins: &Logins) {
        let lines = logins.lines();
        for (client, kind, text) in &lines {
            // The row above says why an app stays, or that it is there.
            if !matches!(*kind, "left" | "apart" | "there") {
                self.say(&format!("  {client} {text}"));
            }
        }
        self.note_logins(logins);
    }

    /// The same for the report's own list.
    fn note_logins(&mut self, logins: &Logins) {
        let lines = logins.lines();
        if !lines.is_empty() {
            self.logins = Some(J::List(
                lines
                    .into_iter()
                    .map(|(client, kind, text)| {
                        J::Dict(vec![
                            ("client".into(), J::Str(client.into())),
                            ("login".into(), J::Str(kind.into())),
                            ("detail".into(), J::Str(text)),
                        ])
                    })
                    .collect(),
            ));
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

/// The places that a person has to look at. The Windows variables are nothing
/// that has to be done.
fn by_hand(rows: &[Row]) -> usize {
    rows.iter()
        .filter(|row| row.state == "manual" && !matches!(row.place, "user" | "machine"))
        .count()
}

/// The end of a run without a change, with `manual` places left for a person.
fn nothing_to_write(manual: usize, url: &str) -> String {
    if manual > 0 {
        format!(
            "{} manual action (listed above); nothing else to write",
            places(manual)
        )
    } else {
        format!("every place already names {url}; nothing to write")
    }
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

/// `client_config.check_token_file`: the token, paired with the address it is
/// about to go to, or the recovery text.
fn check_token_file(url: &str, value: &str) -> Result<TokenFor, String> {
    let pair = bank_store::open(url, Path::new(value))
        .map_err(|error| error.to_string())?
        .unwrap_or_else(|| bank_store::given(url, ""));
    if pair.token().starts_with('\u{feff}') {
        return Err("the file starts with a UTF-8 byte-order mark, which the shim would send as part of the token; write it without one".to_owned());
    }
    Ok(pair)
}

/// A login to check at the daemon, and who uses it.
struct Check {
    /// What a message calls it.
    credential: Cred,
    /// What the shim's own check is started with.
    started: Cred,
    pair: Option<TokenFor>,
    shown: String,
    clients: Vec<&'static str>,
    /// The scheduled update would get it.
    for_the_schedule: bool,
}

/// What the checks found.
struct Verified {
    results: Vec<J>,
    warnings: Vec<String>,
    /// The logins the daemon does not know, each with its users.
    refused: Vec<(Vec<&'static str>, String)>,
    /// Why the board does not let in the one that the scheduled update would get.
    not_let_in: Option<String>,
}

/// `connect_cli.verify`: every login the plan's entries use and every one this
/// run would store, checked at the daemon, with the one that its code brought.
/// `Err` when that cannot be told or the daemon cannot be used.
async fn verify(ctx: &mut Ctx, rows: &[Row], auth: bool) -> Result<Verified, String> {
    let mut refused = Vec::new();
    let mut checks: Vec<Check> = Vec::new();
    ctx.logins.read_logins();
    let paired = ctx.logins.paired();
    if let Some((file, login)) = paired {
        checks.push(Check {
            credential: Cred::File(file.clone()),
            started: Cred::File(file.clone()),
            pair: Some(login.clone()),
            shown: format!("token file {file}"),
            clients: Vec::new(),
            // Also where a file is named to store it in.
            for_the_schedule: ctx.logins.given_for(SCHEDULE).is_some()
                && rows
                    .iter()
                    .any(|row| row.client == SCHEDULE && row.held.is_some()),
        });
    }
    for row in rows {
        if !matches!(row.state, "current" | "change")
            || (paired.is_some() && ctx.logins.given_for(row.client).is_some())
        {
            continue;
        }
        let Some(credential) = &row.credential else {
            continue;
        };
        let label = format!(
            "{} {} ({})",
            row.client,
            row.place,
            row.file.as_deref().unwrap_or("None")
        );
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
        let new = row.schedule.as_ref().is_some_and(|plan| plan.gets_a_login);
        match ctx.logins.pair(row.client, credential) {
            Ok(login::Pair { login, shown, file }) => {
                match checks.iter_mut().find(|known| known.credential == shown) {
                    Some(known) if known.clients.contains(&row.client) => {}
                    Some(known) => {
                        known.clients.push(row.client);
                        known.for_the_schedule |= new;
                    }
                    None => checks.push(Check {
                        started: if file {
                            shown.clone()
                        } else {
                            Cred::Literal(login.token().to_owned())
                        },
                        shown: shown_credential(&shown, &label),
                        credential: shown,
                        pair: Some(login),
                        clients: vec![row.client],
                        for_the_schedule: new,
                    }),
                }
            }
            Err((credential, why)) => {
                let shown = shown_credential(&credential, &label);
                let why = if why.is_empty() {
                    format!("{shown} is not a well-formed token")
                } else {
                    format!("{shown}: {why}")
                };
                // A file the user named: there is no other login to go on with.
                if ctx.logins.given_for(row.client).is_some() {
                    return Err(why);
                }
                refused.push((vec![row.client], why));
            }
        }
    }
    if checks.is_empty() && refused.is_empty() {
        checks.push(Check {
            credential: Cred::None,
            started: Cred::None,
            pair: None,
            shown: "no token".to_owned(),
            clients: Vec::new(),
            for_the_schedule: false,
        });
    }
    check_all(ctx, checks, refused).await
}

/// The requests of [`verify`]: each login's own, then the MCP handshake and
/// the board. `refused` holds those that were not even sent.
async fn check_all(
    ctx: &Ctx,
    checks: Vec<Check>,
    refused: Vec<(Vec<&'static str>, String)>,
) -> Result<Verified, String> {
    let mut found = Verified {
        results: Vec::new(),
        warnings: Vec::new(),
        refused,
        not_let_in: None,
    };
    for check in checks {
        let shown = check.shown;
        if let Some(pair) = &check.pair {
            match net::verify_credential(pair, &shown).await {
                Ok(()) => {}
                Err(net::Unverified::Refused(why)) => {
                    found.refused.push((check.clients, why));
                    continue;
                }
                Err(net::Unverified::Unclear(why)) => return Err(why),
            }
        }
        let tools = net::handshake(&ctx.url, &check.started, check.pair.as_ref())
            .await
            .map_err(|error| {
                format!(
                    "the MCP handshake with {shown} failed ({error}); check the daemon's MCP access and compare daemon and shim versions"
                )
            })?;
        let board = net::board_line(check.pair.as_ref()).await;
        if check.for_the_schedule
            && let Err(why) = ctx.logins.board_for_writes(&board)
        {
            found.not_let_in = Some(why);
        }
        if !board.starts_with("on") {
            found.warnings.push(format!(
                "the agent board for {shown}: {board}. Memory works without the board; {BOARD_HINT}"
            ));
        }
        found.results.push(J::Dict(vec![
            ("credential".into(), J::Str(shown)),
            ("tools".into(), J::Int(tools.to_string())),
            ("board".into(), J::Str(board)),
        ]));
    }
    Ok(found)
}

/// Why one entry was not changed as planned.
enum Written {
    /// It is not the entry the plan was made from any more.
    Changed,
    Failed {
        reason: String,
        /// What a transaction that compensated itself did (Codex's
        /// app-server write), in the report's rollback shape.
        events: Vec<J>,
    },
}

/// One entry in a JSON file: its address and its login in one write, and only
/// while it is the entry the plan was made from.
fn apply_json(row: &mut Row) -> Result<(), Written> {
    let spec = row.json.as_ref().expect("a change row of a JSON file");
    let failed = |reason: String| Written::Failed {
        reason,
        events: Vec::new(),
    };
    let backup = match &spec.seen {
        Some(seen) => match spec.place.edit(seen, &spec.edits) {
            Ok(Replaced::Done { backup }) => backup,
            Ok(Replaced::Changed) => return Err(Written::Changed),
            Err(why) => return Err(failed(why)),
        },
        None => {
            let path = &spec.place.path;
            let before = crate::runtime::registrations::read_optional(path).map_err(&failed)?;
            let mut data = match files::load_json(path) {
                Ok(files::Read::Ok(data)) => data,
                Ok(files::Read::Missing) => Vec::new(),
                Ok(files::Read::Error(why)) => return Err(failed(why)),
                Err(why) => return Err(failed(why.0)),
            };
            if spec.place.within(&data).is_some() {
                return Err(Written::Changed);
            }
            let block = discover::after(&Vec::new(), &spec.edits);
            pyjson::set(&mut data, spec.place.key(), J::Dict(block));
            let mut after = pyjson::dumps(&J::Dict(data), false).into_bytes();
            after.push(b'\n');
            let kept = json::exchange(
                spec.place.app,
                path,
                before.as_deref().unwrap_or_default(),
                &after,
            )
            .map_err(|stopped| failed(stopped.why))?;
            row.created = before.is_none();
            before.map(|_| kept)
        }
    };
    // The first one is the file as it was before this run.
    let backup = backup.map(|path| paths::strip_verbatim(path).to_string_lossy().into_owned());
    row.backup = row.backup.take().or(backup);
    Ok(())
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

/// Some client file was re-pointed (a JSON registration or Codex), so a
/// later failure says the registrations already name the new daemon.
fn files_moved(rows: &[Row]) -> bool {
    rows.iter()
        .any(|row| row.state == "change" && (row.json.is_some() || row.codex.is_some()))
}

/// Discovery with the Codex rows, read from Codex's app-server when Codex
/// is selected and its registration exists.
async fn discover_rows(ctx: &Ctx) -> Result<Vec<Row>, Refusal> {
    ctx.seen.borrow_mut().clear();
    ctx.starts.forget();
    let codex = if ctx.clients.contains(&"codex") {
        codex::rows(ctx, &codex::AppServer).await?
    } else {
        Vec::new()
    };
    discover::discover(ctx, codex)
}

/// Look at every place again, because another login changes what there is to
/// write. What was decided, shown and confirmed comes from the look before, so
/// it holds only while both are the same: else the run writes no entry, and
/// `Err` says what changed.
async fn look_again(ctx: &Ctx) -> Result<Vec<Row>, String> {
    let before = ctx.seen.take();
    let rows = discover_rows(ctx).await.map_err(|error| {
        format!("settings could not be read again, so no app was moved ({error})")
    })?;
    let changed = discover::differing(&before, &ctx.seen.borrow());
    if changed.is_empty() {
        return Ok(rows);
    }
    Err(format!(
        "settings changed while connect ran, so no app was moved ({})",
        changed.join("; ")
    ))
}

/// One line from stdin (`--read-code` without a terminal).
fn stdin_line() -> String {
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    line
}

/// Read stdin's first bytes the way `stream.read(MAX_TOKEN_BYTES + 3)` does.
fn stdin_token() -> Vec<u8> {
    let mut data = Vec::new();
    let _ = std::io::stdin()
        .lock()
        .take((crate::credentials::MAX_TOKEN_BYTES + 3) as u64)
        .read_to_end(&mut data);
    data
}

/// The commands a run names for what it left. Each works as it is printed.
struct Commands<'a> {
    url: &'a str,
    /// `--client` as it was given.
    client: Option<&'a str>,
    /// Nobody is there to answer a question.
    yes: bool,
    /// The option that brings the login of this run, until it was used.
    brings: Cell<&'static str>,
}

impl Commands<'_> {
    fn with(&self, options: &str, client: Option<&str>) -> String {
        format!(
            "pseudolife-mcp connect {}{options}{}{}",
            argument(self.url),
            client.map_or(String::new(), |names| format!(" --client {names}")),
            if self.yes { " --yes" } else { "" }
        )
    }

    /// The same run, with the question answered.
    fn leaving(&self, logins: &Logins) -> String {
        self.with(&logins.leaving(), self.client)
    }

    /// A new login for the apps that are left, and for no app that has its
    /// login there: this would replace it.
    fn pairing(&self, logins: &Logins) -> String {
        let left: Vec<&str> = logins
            .left_without_login()
            .into_iter()
            .chain(logins.in_question())
            .filter(|client| CLIENTS.contains(client))
            .collect();
        let names = left.join(",");
        let client = if left.is_empty() {
            self.client
        } else if self.client.is_some() || logins.apps().any(|app| !left.contains(&app)) {
            Some(names.as_str())
        } else {
            None
        };
        self.new_code(logins, client)
    }

    fn new_code(&self, logins: &Logins, client: Option<&str>) -> String {
        self.with(&format!("{} --read-code", logins.only_from()), client)
    }

    /// The run that goes on once the code is spent, with its login in `file`.
    /// `only` keeps it to what this run was for.
    fn go_on(&self, file: &str, only: &str, client: Option<&str>) -> String {
        self.with(
            &format!(" --token-file {}{only}", argument_path(file)),
            client,
        )
    }

    /// The same run once more, which goes on where this one ended. `paired` is
    /// the file with the login of its code, which is spent.
    fn again(&self, logins: &Logins, paired: Option<&str>) -> String {
        let rest = format!("{}{}", self.brings.get(), logins.only_from());
        match paired.or(logins.file_to_name()) {
            Some(file) => self.go_on(file, &rest, self.client),
            None if !self.brings.get().is_empty() => self.with(&rest, self.client),
            None => self.leaving(logins),
        }
    }

    /// The command for what stays, and what to say with it.
    fn for_the_rest(&self, logins: &Logins) -> (String, String) {
        if logins.left_without_login().is_empty() {
            let command = self.again(logins, None);
            let how = format!("When that is solved, run: {command}");
            return (command, how);
        }
        let command = self.pairing(logins);
        let unknown = logins.unknown();
        // Nobody can say whether it is the same bank.
        let how = if unknown.is_empty() {
            with_a_code(&command)
        } else {
            let leaving: String = unknown
                .iter()
                .map(|old| format!(" --leaving {}", argument(old.as_str())))
                .collect();
            format!(
                "If it is the same bank at a new address, add{leaving} to your command. Otherwise it needs a new login. {}",
                with_a_code(&command)
            )
        };
        (command, how)
    }
}

/// A path as an argument, for the shell of this system.
fn argument_path(path: &str) -> String {
    if cfg!(windows) {
        discover::ps_word(path)
    } else {
        discover::sh_word(path)
    }
}

/// How to use a command that reads a pairing code.
fn with_a_code(command: &str) -> String {
    format!("On the bank's computer run `pseudolife-mcp invite <name>`, then here: {command}")
}

fn why_left(left: &[(&'static str, String)]) -> String {
    left.iter()
        .map(|(client, why)| format!("{client} {why}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// What the checks found out about the scheduled update, which the plan did not
/// say: a note when it is at the address already and keeps its login, or why it
/// stays where it is.
fn the_schedule(
    ctx: &Ctx,
    rows: &[Row],
    planned: &[(&'static str, String)],
) -> (Option<String>, Option<String>) {
    let mut beside = ctx.logins.beside();
    beside.retain(|item| !planned.contains(item));
    let Some((_, why)) = beside.pop() else {
        return (None, None);
    };
    let stays = rows
        .iter()
        .any(|row| row.client == SCHEDULE && row.state == "manual" && row.detail.contains(&why));
    if stays {
        (None, Some(format!("the scheduled update {why}")))
    } else {
        let note = format!("the scheduled update keeps its login: it {why}");
        (Some(note), None)
    }
}

/// The logins that the bank does not accept among those the entries of `rows`
/// hold already, and the one that was given in `file`; each with its users.
/// `Err` when the bank did not say.
async fn refused_logins(
    ctx: &Ctx,
    rows: &[Row],
    file: Option<&str>,
) -> Result<Vec<(Vec<&'static str>, String)>, String> {
    let mut held: Vec<(Vec<&'static str>, String, Result<TokenFor, String>)> = Vec::new();
    if let Some(file) = file {
        let shown = format!("token file {file}");
        held.push((Vec::new(), shown, check_token_file(&ctx.url, file)));
    }
    for row in rows.iter().filter(|row| row.state == "current") {
        let Some(Some(credential)) = &row.credential else {
            continue;
        };
        let shown = shown_credential(credential, row.client);
        let login = ctx.logins.pair(row.client, credential);
        let login = login.map(|pair| pair.login).map_err(|(_, why)| why);
        let known = held.iter_mut().find(|(_, _, known)| match (known, &login) {
            (Ok(known), Ok(login)) => known.token() == login.token(),
            _ => false,
        });
        match known {
            Some((clients, ..)) if clients.contains(&row.client) => {}
            Some((clients, ..)) => clients.push(row.client),
            None => held.push((vec![row.client], shown, login)),
        }
    }
    let mut refused = Vec::new();
    for (clients, shown, login) in held {
        let why = match login {
            Err(why) => why,
            Ok(login) => match net::verify_credential(&login, &shown).await {
                Ok(()) => continue,
                Err(net::Unverified::Refused(why)) => why,
                Err(net::Unverified::Unclear(why)) => return Err(why),
            },
        };
        refused.push((clients, why));
    }
    Ok(refused)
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
    let mut leaving = Vec::new();
    for old in &args.leaving {
        let address = url::validated(old)?
            .ok()
            .and_then(|old| Address::parse(&old).ok());
        let Some(address) = address else {
            let shown = url::shown(old)?;
            return Ok(Report::new(args.json).fail(
                EXIT_USAGE,
                format!(
                    "--leaving takes the bank's old address ({shown} is none): give one such as http://127.0.0.1:8765, with no path, query, fragment or credentials"
                ),
            ));
        };
        leaving.push(address);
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
    if let Some(why) = token_file
        .as_ref()
        .filter(|_| args.read_token || pairing)
        .and_then(|file| crate::bank_login::other_folder(Path::new(file), &url))
    {
        return Ok(Report::new(args.json).fail(EXIT_USAGE, format!("{why}; nothing was changed")));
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
    let given = token_file
        .clone()
        .map(Given::File)
        .or_else(|| pairing.then_some(Given::Pairing));
    let logins = Logins::new(&url, given, leaving).limited(args.only_leaving);
    let mut ctx = Ctx {
        url: url.clone(),
        remote,
        logins,
        antigravity_named: selected.contains(&"antigravity") && selected.len() < CLIENTS.len(),
        clients: selected.clone(),
        layout: paths::layout()?,
        seen: RefCell::default(),
        around: RefCell::default(),
        codex_takes_a_login: RefCell::default(),
        starts: starts::Starts::default(),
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
            files::bytes(&spec.place.path).map_err(|error| {
                Refusal(format!(
                    "cannot back up {} ({}); restore read access before running connect",
                    spec.place.path.display(),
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

    // ---- which login each app uses there ----
    let auth_required = auth != Some(J::Bool(false));
    let entries: Vec<(&'static str, login::Held)> = rows
        .iter()
        .filter(|row| matches!(row.state, "current" | "change") || row.held_up)
        .filter_map(|row| Some((row.client, row.held.clone()?)))
        .collect();
    let inherited = discover::inherited(&ctx);
    let held_up = rows
        .iter()
        .filter(|row| row.held_up && row.held.is_some())
        .map(|row| (row.client, row.detail.clone()))
        .collect();
    ctx.logins
        .look(
            login::Bank {
                auth: auth_required,
                id: login::fingerprint(&health_dict),
                read_only: pyjson::get(&health_dict, "read_only").is_some_and(J::truthy),
            },
            entries,
            inherited,
            held_up,
        )
        .await;
    let commands = Commands {
        url: &url,
        client: args.client.as_deref(),
        yes: args.yes || !terminal::interactive(),
        brings: Cell::new(if pairing {
            " --read-code"
        } else if args.read_token {
            " --read-token"
        } else {
            ""
        }),
    };
    if ctx.logins.decides(&rows) {
        let looked = look_again(&ctx).await;
        if schedule::backend().cancelled() {
            return Ok(130);
        }
        rows = match looked {
            Ok(rows) => rows,
            Err(why) => {
                return Ok(report.fail(
                    EXIT_REFUSED,
                    format!("{why}, and no login was sent. Run the same command again"),
                ));
            }
        };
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
    report.say_logins(&ctx.logins);
    let large = ctx.starts.cut();
    if !large.is_empty() && rows.iter().any(|row| row.state == "change") {
        let large: Vec<String> = large.iter().map(|dir| dir.display().to_string()).collect();
        report.note(format!(
            "{}: too large to be looked at as a whole, so connect looked at a part of it. If another folder has settings for Claude Code or Codex that name only an address or only a login for Pseudolife, give them both",
            large.join(", ")
        ));
    }
    let left = ctx.logins.left();
    let planned_beside = ctx.logins.beside();
    let manual = by_hand(&rows);
    let client_row =
        |row: &Row, states: &[&str]| CLIENTS.contains(&row.client) && states.contains(&row.state);
    let sharing = if pairing {
        let mut sharing: Vec<&str> = rows
            .iter()
            .filter(|row| row.place == "registration" && client_row(row, &["current", "change"]))
            .map(|row| row.client)
            .collect();
        sharing.sort_unstable();
        sharing.dedup();
        sharing
    } else {
        ctx.logins.sharing()
    };
    if sharing.len() > 1
        && !report.warn(format!(
            "{} clients ({}) will share one principal through {}; invite one name per client (`pseudolife-mcp invite <name>` on the daemon host, then one `connect --code` per client with --client) to keep their writes apart",
            sharing.len(),
            sharing.join(", "),
            if pairing {
                "this pairing code"
            } else {
                "the login that a pairing stored here"
            }
        ))
    {
        return Ok(EXIT_STDERR_REFUSED);
    }
    let unpaired = if code.is_some() {
        " The pairing code was not redeemed: run the installer with it instead (option 2, or --pairing-code / -PairingCode)"
    } else {
        ""
    };
    if left.is_empty()
        && !rows
            .iter()
            .any(|row| client_row(row, &["current", "change"]))
    {
        // Who has no Google Antigravity is not told about it.
        let names: Vec<&str> = selected
            .iter()
            .copied()
            .filter(|client| {
                *client != "antigravity"
                    || ctx.antigravity_named
                    || rows.iter().any(|row| row.client == *client)
            })
            .collect();
        let names = names.join(", ");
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
    let nobody = args.yes || !terminal::interactive();
    if args.dry_run {
        report.note(format!(
            "dry run: nothing was written and no token was sent; the credentials are verified only on a real run{}",
            if code.is_some() {
                "; the pairing code was not redeemed"
            } else {
                ""
            }
        ));
        if nobody && !args.leaving.is_empty() {
            ctx.logins.nobody_to_ask();
        }
        let left = ctx.logins.left();
        if ctx.logins.must_ask() {
            let (before, question) = ctx.logins.question();
            for line in [before, format!("a real run asks: {}", question.trim_end())] {
                if !line.is_empty() {
                    report.note(line);
                }
            }
            report.name_command(commands.leaving(&ctx.logins));
        } else if !left.is_empty() {
            let (command, how) = commands.for_the_rest(&ctx.logins);
            report.note(how);
            report.command = Some(command);
        }
        return Ok(report.finish(EXIT_OK));
    }
    // ---- the one question, before any authenticated request ----
    let mut asked = false;
    if ctx.logins.must_ask() {
        if !nobody {
            let (before, mut question) = ctx.logins.question();
            if args.json && !before.is_empty() {
                // The report says it too late for whoever answers.
                question = format!("{before}\n{question}");
            }
            if !before.is_empty() && !report.warn(before) {
                return Ok(EXIT_STDERR_REFUSED);
            }
            if !terminal::ask(&question).await {
                let command = commands.pairing(&ctx.logins);
                report.command = Some(command.clone());
                return Ok(report.fail(
                    EXIT_USAGE,
                    format!(
                        "not confirmed; nothing was sent and nothing was changed. {}",
                        with_a_code(&command)
                    ),
                ));
            }
            // It answers for the plan above as well.
            asked = true;
            ctx.logins.agreed();
        } else if args.leaving.is_empty() {
            let command = commands.leaving(&ctx.logins);
            report.command = Some(command.clone());
            return Ok(report.fail(
                EXIT_REFUSED,
                format!(
                    "{}{} Nothing was sent and nothing was changed. If it is, run: {command}",
                    ctx.logins.looks_the_same(),
                    if args.yes {
                        " --yes does not say whether it is."
                    } else {
                        ""
                    }
                ),
            ));
        } else {
            ctx.logins.nobody_to_ask();
        }
        for row in &mut rows {
            row.settle(&ctx.logins);
        }
    }
    let left = ctx.logins.left();
    let changes = rows.iter().filter(|row| row.state == "change").count();
    // What belongs to no app, such as a schedule, does not go alone.
    let goes = |rows: &[Row], left: &[(&'static str, String)]| {
        rows.iter().any(|row| {
            client_row(row, &["current", "change"])
                && !left.iter().any(|(client, _)| *client == row.client)
        })
    };
    let nothing = changes == 0;
    if !left.is_empty() && (nothing || !goes(&rows, &left)) {
        let (command, how) = commands.for_the_rest(&ctx.logins);
        report.command = Some(command);
        return Ok(report.fail(
            EXIT_REFUSED,
            format!(
                "{}. Nothing was sent and nothing was changed. {how}",
                why_left(&left)
            ),
        ));
    }
    if nothing && !pairing {
        // It is not called done when the bank does not accept a login that the
        // entries hold.
        if auth_required {
            let refused = match refused_logins(&ctx, &rows, token_file.as_deref()).await {
                Ok(refused) => refused,
                Err(why) => {
                    if !report.warn(format!("the logins could not be checked: {why}")) {
                        return Ok(EXIT_STDERR_REFUSED);
                    }
                    Vec::new()
                }
            };
            if !refused.is_empty() {
                let names: Vec<&str> = refused
                    .iter()
                    .flat_map(|(clients, _)| clients.iter().copied())
                    .filter(|client| CLIENTS.contains(client))
                    .collect();
                let every = names.is_empty() || token_file.is_some();
                let names = names.join(",");
                let client = if every {
                    commands.client
                } else {
                    Some(names.as_str())
                };
                let command = commands.new_code(&ctx.logins, client);
                report.command = Some(command.clone());
                let why: Vec<&str> = refused.iter().map(|(_, why)| why.as_str()).collect();
                return Ok(report.fail(
                    EXIT_REFUSED,
                    format!(
                        "{}. Nothing was written. It needs a new login. {}",
                        why.join(". "),
                        with_a_code(&command)
                    ),
                ));
            }
        }
        report.note(nothing_to_write(manual, &url));
        return Ok(report.finish(EXIT_OK));
    }
    // ---- confirm the plan ----
    if !args.yes && !asked {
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
            Ok(()) => {
                created.push(PathBuf::from(token_file));
                commands.brings.set("");
            }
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
    let mut paired_token = None;
    if let Some(code) = &code {
        // The paired file is never in `created`, so no failure below removes
        // the only copy of a token the daemon now accepts.
        let paired = match crate::cli::pairing::redeem_for_connect(
            &url,
            code,
            token_file.as_deref(),
            {
                let (url, yes) = (url.clone(), commands.yes);
                let (client, only) = (args.client.clone(), ctx.logins.only_from());
                move |file: &str| {
                    let client = client.as_deref();
                    Commands {
                        url: &url,
                        client,
                        yes,
                        brings: Cell::new(""),
                    }
                    .go_on(file, &only, client)
                }
            },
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
                    "pairing did not complete, and no client configuration was written: {}",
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
            " The paired token file {paired_file} is kept: the code is spent, and the daemon accepts this token. When that is solved, run: {}",
            commands.go_on(&paired_file, &ctx.logins.only_from(), commands.client)
        );
        report.say(&format!(
            "paired: {} on {url}; token file {paired_file}",
            field("principal")
                .unwrap_or_else(|| "a principal whose name could not be used".to_owned())
        ));
        // Read once: what is checked at the bank is what is stored.
        match check_token_file(&url, &paired_file) {
            Ok(login) => ctx.logins.brought(&paired_file, login),
            Err(why) => {
                return Ok(report.fail(
                    EXIT_REFUSED,
                    format!("the paired token could not be read again ({why}). Nothing was written.{kept}"),
                ));
            }
        }
        paired_token = Some(paired_file);
        commands.brings.set("");
    }

    // ---- verify every credential against the target ----
    let give_up = |report: &mut Report, created: &[PathBuf], why: String| {
        for path in created {
            let _ = std::fs::remove_file(path);
        }
        report.fail(EXIT_REFUSED, why)
    };
    let mut refusals: Vec<String> = Vec::new();
    let planned = ctx.logins.lines();
    let mut verified = loop {
        let found = match verify(&mut ctx, &rows, auth_required).await {
            Ok(found) => found,
            Err(failure) => {
                return Ok(give_up(
                    &mut report,
                    &created,
                    format!("{failure}. Nothing was written.{kept}"),
                ));
            }
        };
        let refused = found.refused.clone();
        if refused.is_empty() && found.not_let_in.is_none() {
            break found;
        }
        // A login the user gave has no other one behind it.
        if refused.iter().any(|(clients, _)| {
            clients.is_empty()
                || clients
                    .iter()
                    .any(|client| ctx.logins.given_for(client).is_some())
        }) {
            let why = format!("{}. Nothing was written.{kept}", refused[0].1);
            if paired_token.is_some() {
                return Ok(give_up(&mut report, &created, why));
            }
            // The file can be the one of a code that never arrived.
            let command = commands.new_code(&ctx.logins, commands.client);
            report.command = Some(command.clone());
            let how = with_a_code(&command);
            return Ok(give_up(
                &mut report,
                &created,
                format!("{why} It needs a new login. {how}"),
            ));
        }
        // Each app goes or stays by itself: another login stored for it is
        // tried, else it stays as it is.
        let mut again = found.not_let_in.is_some();
        if let Some(board) = &found.not_let_in {
            ctx.logins.not_let_in(board);
        }
        for (clients, why) in refused {
            for client in clients {
                again |= ctx.logins.refused(client);
            }
            refusals.push(why);
        }
        if again {
            rows = match look_again(&ctx).await {
                Ok(rows) => rows,
                // A file that this run made stays: the command names it.
                Err(why) => {
                    let command = commands.again(&ctx.logins, paired_token.as_deref());
                    report.command = Some(command.clone());
                    return Ok(
                        report.fail(EXIT_REFUSED, format!("{why}. To go on, run: {command}"))
                    );
                }
            };
        } else {
            for row in &mut rows {
                row.settle(&ctx.logins);
            }
        }
        if !again {
            break found;
        }
    };
    report.verification = verified.results.clone();
    // The plan named another login for these.
    for (client, kind, text) in ctx.logins.lines() {
        if matches!(kind, "along" | "stored")
            && !planned
                .iter()
                .any(|line| line.0 == client && line.1 == kind)
        {
            report.say(&format!("  {client} {text}"));
        }
    }
    for line in std::mem::take(&mut verified.warnings) {
        if !report.warn(line) {
            // The oracle stops here: nothing is written, and a token file
            // this run created stays.
            return Ok(EXIT_STDERR_REFUSED);
        }
    }
    let left = ctx.logins.left();
    let nothing = !rows.iter().any(|row| row.state == "change");
    if !pairing && (nothing || (!left.is_empty() && !goes(&rows, &left))) {
        let (note, stays) = the_schedule(&ctx, &rows, &planned_beside);
        if let Some(note) = note {
            report.note(note);
        }
        if left.is_empty() && stays.is_none() {
            report.note(nothing_to_write(by_hand(&rows), &url));
            return Ok(report.finish(EXIT_OK));
        }
        let (command, how) = commands.for_the_rest(&ctx.logins);
        report.command = Some(command);
        let mut why = refusals;
        if why.is_empty() && !left.is_empty() {
            why.push(why_left(&left));
        }
        why.extend(stays);
        return Ok(report.fail(
            EXIT_REFUSED,
            format!("{}. Nothing was written. {how}", why.join(". ")),
        ));
    }

    // ---- store every login, then write the entries one by one ----
    APPLYING.store(true, Ordering::SeqCst);
    ctx.logins.store();
    for row in &mut rows {
        row.settle(&ctx.logins);
        row.keep_to_stored(&ctx.logins);
    }
    let known = left.len();
    let left = ctx.logins.left();
    // The same command stores it once that is possible; no code is needed.
    let unstored = left.len() > known;
    if unstored && !goes(&rows, &left) {
        let command = commands.again(&ctx.logins, paired_token.as_deref());
        report.command = Some(command.clone());
        return Ok(report.fail(
            EXIT_REFUSED,
            format!(
                "{}, so no app was moved. When that is solved, run: {command}",
                why_left(&left)
            ),
        ));
    }
    // Every entry is whole by itself, so one that cannot be changed holds the
    // others up no more than it breaks: they go on.
    let mut unwritten = Vec::new();
    let mut wrote = false;
    let mut codex_done = false;
    // Claude Code's settings lie under its entry. An entry that names a login
    // goes first, and one that names none goes after settings with one.
    let mut order: Vec<usize> = (0..rows.len()).collect();
    if !auth_required {
        match discover::close_entry(&mut rows) {
            Ok(false) => {}
            Ok(true) => order.sort_by_key(|index| rows[*index].place != "settings"),
            Err(why) => {
                for row in rows.iter_mut().filter(|row| row.client == "claude-code") {
                    row.stay(why.clone());
                }
                let line = format!("claude-code was not changed as planned ({why})");
                unwritten.push(("claude-code", line));
            }
        }
    }
    for index in order {
        if rows[index].state != "change" {
            continue;
        }
        let client = rows[index].client;
        let file = rows[index].file.clone().unwrap_or_default();
        let applied = if rows[index].json.is_some() {
            match discover::still_goes(&ctx, &rows[index]) {
                Ok(()) => apply_json(&mut rows[index]),
                Err(reason) => Err(Written::Failed {
                    reason,
                    events: Vec::new(),
                }),
            }
        } else if rows[index].codex.is_some() && !codex_done {
            codex_done = true;
            let mut codex_rows: Vec<&mut Row> =
                rows.iter_mut().filter(|row| row.codex.is_some()).collect();
            codex::apply(&ctx, &mut codex_rows, &codex::AppServer).await
        } else {
            continue;
        };
        let why = match applied {
            Ok(()) => {
                wrote = true;
                continue;
            }
            Err(Written::Changed) => discover::CHANGED.to_owned(),
            Err(Written::Failed { reason, events }) => {
                report.rollback.extend(events);
                reason
            }
        };
        let line = format!("{client}: {file} was not changed as planned ({why})");
        for row in rows.iter_mut().filter(|row| {
            // Codex's two files change together or not at all.
            row.client == client && (row.file.as_ref() == Some(&file) || row.codex.is_some())
        }) {
            row.stay(why.clone());
        }
        unwritten.push((client, line));
    }
    let held_up: Vec<String> = rows
        .iter()
        .filter(|row| row.held_up)
        .map(|row| {
            let file = row.file.as_deref().unwrap_or_default();
            format!("{}: {file}: {}", row.client, row.detail)
        })
        .collect();

    // ---- report and check ----
    report.rows = rows.iter().map(Row::public).collect();
    report.note_logins(&ctx.logins);
    for row in &rows {
        if let Some(backup) = &row.backup {
            report.say(&format!("  backup: {backup}"));
        }
    }
    for result in &verified.results {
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
    // ---- the unattended-update schedules, after the registrations ----
    // A failure here leaves the registrations re-pointed: the restart notes
    // and the post-apply check still run, then the run ends with every one.
    let mut late_failures = Vec::new();
    let command = commands.again(&ctx.logins, paired_token.as_deref());
    if !unwritten.is_empty() {
        report.command = Some(command.clone());
        let lines: Vec<&str> = unwritten.iter().map(|(_, line)| line.as_str()).collect();
        let lines = lines.join(". ");
        if !wrote {
            return Ok(report.fail(
                EXIT_FAILED,
                format!("{lines}. When that is solved, run: {command}"),
            ));
        }
        late_failures.push(format!(
            "{lines}. The other entries are done. When that is solved, run: {command}"
        ));
    }
    let left = ctx.logins.left();
    if !left.is_empty() {
        let (command, how) = if let Some(file) = &paired_token {
            let names: Vec<&str> = left.iter().map(|(client, _)| *client).collect();
            let command = commands.go_on(file, &ctx.logins.only_from(), Some(&names.join(",")));
            let how = format!("When that is solved, run: {command}");
            (command, how)
        } else if unstored {
            let how = format!("When that is solved, run: {command}");
            (command.clone(), how)
        } else {
            commands.for_the_rest(&ctx.logins)
        };
        if report.command.is_none() {
            report.command = Some(command);
        }
        late_failures.push(format!(
            "the other apps are at {url}, but {}. {how}",
            why_left(&left)
        ));
    }
    late_failures.extend(held_up);
    let (note, stays) = the_schedule(&ctx, &rows, &planned_beside);
    if let Some(note) = note {
        report.note(note);
    }
    if let Some(stays) = stays {
        late_failures.push(format!("{stays}. When that is solved, run: {command}"));
        report.command.get_or_insert_with(|| command.clone());
    }
    let (notes, failures) = schedule::apply(
        &rows,
        &url,
        files_moved(&rows),
        &command,
        schedule::backend().as_ref(),
    );
    for line in notes {
        report.note(line);
    }
    if !failures.is_empty() {
        for row in rows.iter_mut().filter(|row| row.schedule.is_some()) {
            row.stay("it was not re-created".to_owned());
        }
    }
    late_failures.extend(failures);
    // The file of a code goes when all of this is done, and each app names its
    // own: until then the command goes on with it.
    if late_failures.is_empty() {
        if let Some(file) = paired_token.filter(|_| args.token_file.is_none())
            && let Some(own) = ctx.logins.a_stored_file()
        {
            if let Some(J::Dict(pairing)) = &mut report.pairing {
                pyjson::set(pairing, "token_file", J::Str(own));
            }
            let _ = std::fs::remove_file(file);
        }
    } else if report.command.is_none() {
        if paired_token.is_some() {
            late_failures.push(kept.trim().to_owned());
        }
        report.command = Some(command);
    }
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
        .any(|row| row.client == "antigravity" && row.state == "change")
    {
        report.note(
            "Google Antigravity: refresh its servers (Settings, Customizations, Installed MCP Servers), or restart it"
                .to_owned(),
        );
    }
    report.note(format!(
        "the agent board keys each session's address by the daemon URL, so sessions get new addresses on {url}; the old state stays in place, and peers see this machine's sessions under the new ones"
    ));
    let pending: Vec<String> = match discover_rows(&ctx).await {
        Ok(again) => again
            .iter()
            .filter(|row| CLIENTS.contains(&row.client) && row.state == "change")
            // What was named above is not named twice.
            .filter(|row| !unwritten.iter().any(|(client, _)| *client == row.client))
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
    let after = net::probe_health(&url).await.unwrap_or(None);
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
    if !late_failures.is_empty() {
        let code = if unwritten.is_empty() {
            EXIT_UNVERIFIED
        } else {
            EXIT_FAILED
        };
        return Ok(report.fail(code, late_failures.join(". Also: ")));
    }
    let every = if by_hand(&rows) > 0 {
        "every place that connect changed names"
    } else {
        "every place names"
    };
    report.note(format!(
        "post-apply check: {every} the daemon, and it answers /health; run `pseudolife-mcp doctor` from a client's environment for the full check"
    ));
    Ok(report.finish(EXIT_OK))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The named command brings the login of the run until it was used.
    #[test]
    fn the_same_run_again_brings_its_login() {
        let commands = Commands {
            url: "http://127.0.0.1:8766",
            client: Some("codex"),
            yes: true,
            brings: Cell::new(" --read-token"),
        };
        let start = "pseudolife-mcp connect http://127.0.0.1:8766";
        let given = |given| Logins::new(commands.url, given, Vec::new());
        let file = given(Some(Given::File("x.token".to_owned())));
        assert_eq!(
            commands.for_the_rest(&file).0,
            format!("{start} --token-file x.token --read-token --client codex --yes")
        );
        commands.brings.set("");
        assert_eq!(
            commands.for_the_rest(&file).0,
            format!("{start} --token-file x.token --client codex --yes")
        );
        commands.brings.set(" --read-code");
        assert_eq!(
            commands.for_the_rest(&given(Some(Given::Pairing))).0,
            format!("{start} --read-code --client codex --yes")
        );
        commands.brings.set("");
        assert_eq!(
            commands.for_the_rest(&given(None)).0,
            format!("{start} --client codex --yes")
        );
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
        assert_eq!(places(1), "1 place needs");
        assert_eq!(places(2), "2 places need");
    }
}
