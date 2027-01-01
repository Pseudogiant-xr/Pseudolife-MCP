//! `conductor-watch`: wake the conductor session with board mail only when
//! something needs a decision.
//!
//! This file answers what comes before the watch: help and argument
//! errors, `--stop` (by `--state`, `--owner` or the session's digest), the
//! owner refusals, and a start that finds a watcher already running on its
//! state (same owner: exit 0; another: exit 2), with or without `--detach`.
//! `start.rs` runs the watch (`watch.rs`) in the foreground or detached.
//! Every invocation is answered natively, including preflight refusals.
//!
//! `--stop` never kills: it writes the `.stop` request only when the pid
//! record names a live process whose start time is the one recorded, and
//! the watcher, which checks for the request every second, exits cleanly.
mod args;
mod events;
mod sources;
mod start;
mod watch;

use super::pyjson::{self, J};
use std::{
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
};

/// A preflight refusal: no files have been changed and no child started.
type Res<T> = Result<T, String>;

const EXIT_OK: u8 = 0;
const EXIT_SETUP: u8 = 2;
const EXIT_USAGE: u8 = 2;
const PROG: &str = "pseudolife-mcp conductor-watch";
/// `conductor_watch_cli.DEPRECATED_MODE`, printed by `cli.py` first.
const DEPRECATED_MODE: &str =
    "pseudolife-mcp delegate-watch is deprecated: use pseudolife-mcp conductor-watch";
const CLEARS: &str = "decision events";
/// Refuse excessively nested pid records before querying or changing anything.
const DEPTH: usize = 500;

/// Python `repr()` of a str.
fn py_repr(text: &str) -> String {
    pyjson::py_value_repr(&J::Str(text.to_owned()))
}

/// `str(value)` (an f-string field) as the reconfigured streams write it:
/// UTF-8 with `errors="replace"`, so a lone surrogate prints as `?`.
fn py_str(value: Option<&J>) -> String {
    let units = value.map_or_else(|| "None".encode_utf16().collect(), J::py_str_units);
    char::decode_utf16(units)
        .map(|unit| unit.unwrap_or('?'))
        .collect()
}

/// `str(path)`: pathlib's spelling, which must be text to be printed here.
fn shown(path: &Path) -> Res<String> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        "a watcher path is not Unicode; use a Unicode --state path and home directory".into()
    })
}

/// `Path.with_suffix(suffix)` (CPython 3.11), for a last component that is
/// UTF-8 text, neither empty nor ending in a dot (where versions differ or
/// pathlib raises).
fn with_suffix(path: &Path, suffix: &str) -> Res<PathBuf> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("--state has no Unicode file name; use a Unicode file path")?;
    if name.is_empty() || name.ends_with('.') {
        return Err("--state file name ends in a dot; remove the trailing dot".into());
    }
    let stem = match name.rfind('.') {
        Some(index) if index > 0 => &name[..index],
        _ => name,
    };
    Ok(path.with_file_name(format!("{stem}{suffix}")))
}

/// What one run answers: the streams it writes, in order, and its code.
#[derive(Debug, Default, PartialEq, Eq)]
struct Out {
    stdout: String,
    stderr: String,
    code: u8,
    /// `--stop`'s request file, written before the streams.
    stop_file: Option<PathBuf>,
    /// No watcher runs on the state: start one (after the notice).
    start: Option<start::Start>,
}

impl Out {
    fn stdout(text: String, code: u8) -> Self {
        Self {
            stdout: text + "\n",
            code,
            ..Self::default()
        }
    }
    fn say(text: &str, code: u8) -> Self {
        Self {
            stderr: format!("conductor-watch: {text}\n"),
            code,
            ..Self::default()
        }
    }
}

/// The process environment and stream facts a decision reads.
struct Context<'a> {
    var: &'a dyn Fn(&str) -> Option<OsString>,
}

impl Context<'_> {
    fn text(&self, name: &str) -> Res<Option<String>> {
        match (self.var)(name) {
            None => Ok(None),
            Some(value) => value
                .into_string()
                .map(Some)
                .map_err(|_| format!("{name} is not Unicode; set {name} to a Unicode value")),
        }
    }
}

/// `lease_cli._pid_alive` for a pid inside every platform's range.
fn alive(pid: i64) -> bool {
    pid > 0 && u32::try_from(pid).is_ok_and(super::lease::pid_alive)
}

/// `_process_start(pid)`: an opaque token for when `pid` started, `None`
/// when it cannot be read (then `running` lets the state's lock decide):
/// Windows's creation FILETIME, Linux's `/proc/<pid>/stat` field 22,
/// macOS's `proc_pidinfo` start time; other systems read none.
#[cfg_attr(any(windows, target_os = "macos"), allow(unsafe_code))]
fn process_start(pid: u32) -> Res<Option<String>> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{CloseHandle, FILETIME},
            System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        };
        let empty = || FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        // SAFETY: a query-only handle, closed on every path; the four
        // FILETIME out-parameters are live locals.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return Ok(None);
            }
            let (mut created, mut exited, mut kernel, mut user) =
                (empty(), empty(), empty(), empty());
            let read = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
            CloseHandle(handle);
            if read == 0 {
                return Ok(None);
            }
            Ok(Some(
                ((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
                    .to_string(),
            ))
        }
    }
    #[cfg(target_os = "linux")]
    {
        // Field 22, counted after the name's last `)`; everything after the
        // name is ASCII, so a name that is not UTF-8 is read lossily. A stat
        // that cannot be read, or has no field 22, is not provable (`None`):
        // the caller's lock rule then decides.
        let Ok(raw) = fs::read(format!("/proc/{pid}/stat")) else {
            return Ok(None);
        };
        Ok(stat_start(&raw))
    }
    #[cfg(target_os = "macos")]
    {
        // The kernel's start time for `pid`, in place of the oracle's `ps`.
        // SAFETY: `info` is a live, zeroed, correctly sized out-parameter.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let Ok(pid) = libc::c_int::try_from(pid) else {
            return Ok(None);
        };
        // SAFETY: `info` outlives the call, and `size` is its exact size, so
        // the kernel writes inside it.
        let read = unsafe {
            libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
        };
        if read != size {
            return Ok(None);
        }
        Ok(Some(format!(
            "{}.{:06}",
            info.pbi_start_tvsec, info.pbi_start_tvusec
        )))
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        // No start time read here: not provable, so the lock decides.
        let _ = pid;
        Ok(None)
    }
}

/// `int(record["pid"])`: `Ok(None)` where the oracle's `_running` catches
/// the failure (ValueError, KeyError, TypeError, OverflowError) or refuses
/// the pid (at or past `_PID_LIMIT`, 2**31, or at or below 0 for
/// `_pid_alive`), and so reads no watcher.
fn record_pid(value: Option<&J>) -> Res<Option<i64>> {
    // Decimal digits with an optional sign: outside i32 the pid is past
    // the limit or not positive, no watcher either way.
    let small = |text: &str| text.parse::<i32>().ok().map(i64::from);
    Ok(match value {
        None | Some(J::Null | J::List(_) | J::Dict(_)) => None,
        Some(J::Bool(flag)) => Some(i64::from(*flag)),
        Some(J::Int(text)) => small(text),
        Some(J::Float(number)) if !number.is_finite() => None,
        Some(J::Float(number)) => {
            let whole = number.trunc();
            if whole.abs() > f64::from(i32::MAX) {
                return Ok(None);
            }
            // Bounded above: the cast is exact.
            #[allow(clippy::cast_possible_truncation)]
            Some(whole as i64)
        }
        Some(J::Wtf(_)) => None,
        Some(J::Str(text)) => {
            if !text.is_ascii() || text.contains('_') {
                return Err("has non-ASCII digits or underscores; restore a valid watcher pid record before retrying".into());
            }
            // An ASCII str reaches `PyLong_FromString` unchanged, which
            // strips C `isspace` only; U+001C..U+001F stay and raise.
            let digits = text
                .trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r'));
            let unsigned = digits.strip_prefix(['+', '-']).unwrap_or(digits);
            if unsigned.is_empty() || !unsigned.bytes().all(|b| b.is_ascii_digit()) {
                None
            } else {
                small(digits.strip_prefix('+').unwrap_or(digits))
            }
        }
    })
}

/// `_running(state)`: the pid file's record when it names a live process
/// that started when the record says.
fn running(state: &Path) -> Res<Option<pyjson::Dict>> {
    let pid_file = with_suffix(state, ".pid")?;
    let Ok(raw) = fs::read(&pid_file) else {
        return Ok(None);
    };
    let Ok(text) = String::from_utf8(raw) else {
        return Ok(None);
    };
    let record = match pyjson::loads(&text, DEPTH) {
        Ok(J::Dict(record)) => record,
        Ok(_) | Err(pyjson::Refused::NotJson) => return Ok(None),
        Err(pyjson::Refused::TooDeep) => {
            return Err(format!(
                "pid record at {} exceeds 500 nesting levels; restore a valid watcher pid record before retrying",
                shown(&pid_file)?
            ));
        }
    };
    // `int(record["pid"])`: a missing key and a JSON null both fail there.
    let pid = match record_pid(pyjson::get(&record, "pid")) {
        Ok(pid) => pid,
        Err(reason) => return Err(format!("pid record at {} {reason}", shown(&pid_file)?)),
    };
    let Some(pid) = pid else {
        return Ok(None);
    };
    if !alive(pid) {
        return Ok(None);
    }
    let recorded = pyjson::get(&record, "process_start");
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let started = process_start(pid as u32)?;
    if let (Some(recorded), Some(current)) = (recorded, started.clone())
        && recorded != &J::Str(current)
        && !legacy_start_matches(recorded, started.as_deref())
    {
        return Ok(None);
    }
    // Proven only when both start times were read and agree. Otherwise (no
    // recorded time, or a process this user cannot query) the state's lock
    // decides: a watcher holds it for its whole life, so a free lock means
    // the record outlived its watcher, whatever now has that pid.
    if (recorded.is_none() || started.is_none()) && !lock_held(state)? {
        return Ok(None);
    }
    Ok(Some(record))
}

/// Field 22 of a Linux `/proc/<pid>/stat`, counted after the name's last
/// `)`. The fields after the name are ASCII, so a name that is not UTF-8
/// is read lossily; no field 22 is `None` (not provable).
#[cfg(any(target_os = "linux", test))]
fn stat_start(raw: &[u8]) -> Option<String> {
    String::from_utf8_lossy(raw)
        .rsplit_once(')')
        .and_then(|(_, tail)| tail.split_whitespace().nth(19).map(str::to_owned))
}

/// Whether a watcher holds the lock beside `state`.
fn lock_held(state: &Path) -> Res<bool> {
    Ok(matches!(
        super::lease::lock::probe(&with_suffix(state, ".lock")?),
        Ok(Some(true))
    ))
}

/// The per-owner lock and the note naming the state its holder watches:
/// one watcher per owner, whatever state file each start was given.
pub(super) fn owner_files(home: &Path, owner: &str) -> (PathBuf, PathBuf) {
    let folder = home.join(".pseudolife-mcp").join("watch");
    (
        folder.join(format!("{owner}.owner.lock")),
        folder.join(format!("{owner}.owner.json")),
    )
}

/// The state file of the watcher that holds `owner`'s lock, if one does.
pub(super) fn owner_watcher(home: &Path, owner: &str) -> Option<PathBuf> {
    let (lock, note) = owner_files(home, owner);
    if !matches!(super::lease::lock::probe(&lock), Ok(Some(true))) {
        return None;
    }
    let note: serde_json::Value = serde_json::from_slice(&fs::read(note).ok()?).ok()?;
    note["state"].as_str().map(PathBuf::from)
}

/// Whether `recorded` is the start time a Python watcher wrote for the
/// process whose native token is `current`: on macOS it ran `ps -o
/// lstart=`, local time as `Fri Nov 14 14:09:28 2026`, so a watcher still
/// running from before an upgrade is still found. Elsewhere the Python and
/// native tokens are the same.
fn legacy_start_matches(recorded: &J, current: Option<&str>) -> bool {
    let (J::Str(recorded), Some(current)) = (recorded, current) else {
        return false;
    };
    cfg!(target_os = "macos")
        && current
            .split_once('.')
            .and_then(|(seconds, _)| seconds.parse::<i64>().ok())
            .and_then(lstart)
            .is_some_and(|rendered| rendered == recorded.trim())
}

/// `ps -o lstart=` for a start at `seconds` since the epoch, in local time.
fn lstart(seconds: i64) -> Option<String> {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(seconds, 0)
        .single()
        .map(|at| at.format("%a %b %e %H:%M:%S %Y").to_string())
}

/// `resolve_digest_path(session)`: the session's digest file.
fn digest(session: &str) -> Res<PathBuf> {
    super::wait_mail::digest_path(&OsString::from(session)).ok_or_else(||
        "cannot resolve the session digest path; set PSEUDOLIFE_DIGEST_DIR to a readable Unicode directory".into())
}

/// `CLAUDE_CODE_SESSION_ID`, `None` when unset or empty (`if not session`).
fn session(context: &Context<'_>) -> Res<Option<String>> {
    Ok(context
        .text("CLAUDE_CODE_SESSION_ID")?
        .filter(|session| !session.is_empty()))
}

/// Whether a Codex session's id is in the environment, alone or beside a
/// Claude Code one. Only presence is read, so a value that is not Unicode
/// counts and is never refused here.
fn codex_marker(context: &Context<'_>) -> bool {
    ["CODEX_THREAD_ID", "CODEX_SESSION_ID"].iter().any(|key| {
        (context.var)(key).is_some_and(|value| !value.to_string_lossy().trim().is_empty())
    })
}

fn is_agent_id(bytes: &[u8]) -> bool {
    bytes.len() == 32
        && bytes
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

/// `resolve_owner(flag)`: the owner, or the `OwnerError` text. Without the
/// flag only a Claude Code session's own owner is found. A Codex session has
/// to name it, and so does a shell that carries both hosts' ids: one was
/// started inside the other, so which of them asks is unknown, the rule
/// `lease run` follows too (`lease::hold::launcher`).
fn resolve_owner(flag: Option<&str>, context: &Context<'_>) -> Res<Result<String, String>> {
    if let Some(flag) = flag {
        return Ok(if is_agent_id(flag.as_bytes()) {
            Ok(flag.to_owned())
        } else if flag.starts_with('-') {
            Err("--owner is not an agent id (32 lowercase hex)".into())
        } else {
            Err(format!(
                "--owner {} is not an agent id (32 lowercase hex)",
                py_repr(flag)
            ))
        });
    }
    let session = session(context)?;
    if codex_marker(context) {
        return Ok(Err(format!(
            "{}; {OWN_ADDRESS}",
            if session.is_some() {
                "this shell carries a Claude Code session id and a Codex one, so which session to wake is unknown"
            } else {
                "a Codex session's board address is not looked up here"
            }
        )));
    }
    let Some(session) = session else {
        return Ok(Err(
            "no session to read the owner from (CLAUDE_CODE_SESSION_ID is unset)".into(),
        ));
    };
    let path = with_suffix(&digest(&session)?, ".agent")?;
    let name = shown(&path)?;
    let info = match fs::symlink_metadata(&path) {
        Ok(info) => info,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Err(format!("no board address file at {name}")));
        }
        Err(error) => return Err(agent_read_error(&error)),
    };
    if info.file_type().is_symlink() {
        return Ok(Err(format!("{name} is a link, not a regular file")));
    }
    if info.is_dir() {
        // os.open refuses a directory on Windows (EACCES) and opens it on
        // POSIX, where fstat then says it is not a regular file.
        return Ok(Err(if cfg!(windows) {
            format!("{name} could not be read (Permission denied)")
        } else {
            format!("{name} is not a regular file")
        }));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(&path)
        .map_err(|error| agent_read_error(&error))?;
    if !file
        .metadata()
        .map_err(|error| agent_read_error(&error))?
        .is_file()
    {
        return Ok(Err(format!("{name} is not a regular file")));
    }
    let mut head = Vec::new();
    file.take(256)
        .read_to_end(&mut head)
        .map_err(|error| agent_read_error(&error))?;
    let first = head.split(|b| *b == b'\n').next().unwrap_or_default();
    let mut end = first.len();
    while end > 0 && first[end - 1] == b'\r' {
        end -= 1;
    }
    let first = &first[..end];
    Ok(if is_agent_id(first) {
        Ok(String::from_utf8_lossy(first).into_owned())
    } else {
        Err(format!(
            "{name} does not hold an agent id (32 lowercase hex)"
        ))
    })
}

/// Where a session finds the value for `--owner`.
const OWN_ADDRESS: &str =
    "that session's address is the agent_id its memory_agents(action=\"update\") returns";

fn agent_read_error(error: &io::Error) -> String {
    format!(
        "cannot read the session .agent file ({}); pass --owner <32-hex board agent id of the session to wake>",
        error.kind()
    )
}

/// `default_state(environ, owner)`.
fn default_state(owner: Option<&str>, context: &Context<'_>) -> Res<Option<PathBuf>> {
    if let Some(session) = session(context)? {
        return with_suffix(&digest(&session)?, ".dwatch.json").map(Some);
    }
    let Some(owner) = owner else {
        return Ok(None);
    };
    #[cfg(unix)]
    if context.text("HOME")?.is_some_and(|home| home.is_empty()) {
        return Err("HOME is empty; set HOME to your home directory or pass --state <path>".into());
    }
    let home = crate::credentials::python_home_with(|key| (context.var)(key));
    Ok(Some(super::wait_mail::pathlib(
        &home
            .join(".pseudolife-mcp")
            .join("watch")
            .join(format!("{owner}.json")),
    )))
}

/// `_park_hint(agent_id)`.
fn park_hint(agent: &str) -> String {
    format!("park with park_needs=\"{CLEARS}\" park_clear_by={agent}")
}

/// `_foreign` once it found another owner: exit 2.
fn foreign(record: &pyjson::Dict, owner: &str, state: &Path) -> Res<Out> {
    Ok(Out::say(
        &format!(
            "{} belongs to the watcher for {}; pass --state <another path> to watch for {owner}",
            shown(state)?,
            py_str(pyjson::get(record, "owner"))
        ),
        EXIT_SETUP,
    ))
}

/// `_already(record)`: exit 0.
fn already(record: &pyjson::Dict) -> Out {
    let agent = py_str(pyjson::get(record, "agent_id"));
    Out::stdout(
        format!(
            "conductor-watch {agent} already running for {}; {}",
            py_str(pyjson::get(record, "owner")),
            park_hint(&agent)
        ),
        EXIT_OK,
    )
}

/// Decide every preflight before taking the state lock.
fn decide(argv: &[String], context: &Context<'_>) -> Res<Out> {
    let parsed = args::parse(argv);
    let args = match parsed {
        args::Parsed::Help => return Ok(Out::stdout(args::HELP.trim_end().to_owned(), EXIT_OK)),
        args::Parsed::Error(message) => {
            return Ok(Out {
                stderr: format!("{}{PROG}: error: {message}\n", args::usage()),
                code: EXIT_USAGE,
                ..Out::default()
            });
        }
        args::Parsed::Args(args) => args,
    };
    let owner = match resolve_owner(args.owner.as_deref(), context) {
        Ok(owner) => owner,
        // An explicit state identifies the watcher to stop without an owner.
        Err(reason) if args.stop && args.state.is_some() => Err(reason),
        Err(reason) => return Err(reason),
    };
    let state = match &args.state {
        Some(state) => Some(super::wait_mail::pathlib(Path::new(state))),
        None => default_state(owner.as_ref().ok().map(String::as_str), context)?,
    };
    let home = crate::credentials::python_home_with(|key| (context.var)(key));
    if args.stop {
        let Some(state) = state else {
            return Ok(Out::say(
                "no session to find the watcher by; pass --owner <id> or --state <path>",
                EXIT_SETUP,
            ));
        };
        if let Some((path, record)) =
            stop_target(&state, &args, owner.as_deref().ok(), running, |id| {
                owner_watcher(&home, id)
            })?
        {
            return stop(&path, &record);
        }
        // With both hosts' ids the owner is unknown, so a watcher on
        // another state file cannot be ruled out.
        if args.state.is_none() && args.owner.is_none() && codex_marker(context) {
            return Ok(Out::say(
                &format!(
                    "no watcher running for {}, and this shell carries a Claude Code session id and a Codex one, so whose watcher to stop is unknown; pass --owner <id> or --state <path>",
                    shown(&state)?
                ),
                EXIT_SETUP,
            ));
        }
        // A foreign watcher can still be running on this session's file.
        let target = match (&args.owner, &args.state) {
            (Some(id), None) if session(context)?.is_some() => id.clone(),
            _ => shown(&state)?,
        };
        return Ok(Out::stdout(
            format!("conductor-watch: no watcher running for {target}; nothing changed"),
            EXIT_OK,
        ));
    }
    let owner = match owner {
        Ok(owner) => owner,
        Err(why) => {
            return Ok(Out::say(
                &format!("{why}; pass --owner <32-hex board agent id of the session to wake>"),
                EXIT_SETUP,
            ));
        }
    };
    let state = state.ok_or("cannot choose a state path; pass --state <path>")?;
    // One watcher per owner: one already watching for this owner from
    // another state file answers the start.
    let record = match running(&state)? {
        Some(record) => Some(record),
        None => match owner_watcher(&home, &owner) {
            Some(other) if other != state => running(&other)?,
            _ => None,
        },
    };
    let Some(record) = record else {
        // `--detach` starts a watcher; the foreground run takes the lock.
        let files = watch::Files {
            pid: with_suffix(&state, ".pid")?,
            lock: with_suffix(&state, ".lock")?,
            stop: with_suffix(&state, ".stop")?,
            log: with_suffix(&state, ".log")?,
            ledger: with_suffix(&state, ".ledger")?,
            state,
        };
        return Ok(Out {
            start: Some(start::Start {
                owner,
                files,
                args,
                argv: argv.to_vec(),
                home,
            }),
            ..Out::default()
        });
    };
    if pyjson::get(&record, "owner") != Some(&J::Str(owner.clone())) {
        return foreign(&record, &owner, &state);
    }
    Ok(already(&record))
}

/// Prefer the session state, then the state named by the owner's lock.
fn stop_target(
    state: &Path,
    args: &args::Args,
    owner: Option<&str>,
    lookup: impl Fn(&Path) -> Res<Option<pyjson::Dict>>,
    by_owner: impl FnOnce(&str) -> Option<PathBuf>,
) -> Res<Option<(PathBuf, pyjson::Dict)>> {
    // --state identifies a watcher by its file. Only an explicit --owner
    // without --state restricts both lookups, including a stale owner note.
    let matches = |record: &pyjson::Dict| {
        args.state.is_some()
            || args.owner.is_none()
            || matches!(pyjson::get(record, "owner"), Some(J::Str(id)) if Some(id.as_str()) == owner)
    };
    if let Some(record) = lookup(state)?.filter(matches) {
        return Ok(Some((state.to_owned(), record)));
    }
    if let Some(other) = owner.and_then(by_owner)
        && other != state
        && let Some(record) = lookup(&other)?.filter(matches)
    {
        return Ok(Some((other, record)));
    }
    Ok(None)
}

fn stop(state: &Path, record: &pyjson::Dict) -> Res<Out> {
    let mut out = Out::stdout(
        format!(
            "conductor-watch {} asked to stop; it exits at its next poll",
            py_str(pyjson::get(record, "agent_id"))
        ),
        EXIT_OK,
    );
    out.stop_file = Some(with_suffix(state, ".stop")?);
    Ok(out)
}

/// `exc.strerror` of the `OSError` Python's `open(path, "w")` raises for
/// the failure `error` stands for, `None` where it is not reproduced.
/// POSIX: the C library's `strerror`, the text Rust prints before ` (os
/// error N)`. Windows: Python's `open` reports the C runtime's errno for the
/// Win32 code (`_dosmaperr`), then that errno's message. Codes 3, 5 and 32
/// were measured against CPython 3.11 (2026-11-13: a missing directory, a
/// directory or hidden file, a file held with no sharing); 2, the rest of
/// 19..=36 and 112 follow the C runtime's documented table. Other codes use the native error description.
fn strerror(error: &io::Error) -> Option<String> {
    let code = error.raw_os_error()?;
    if cfg!(windows) {
        let text = match code {
            2 | 3 => "No such file or directory",
            // ERROR_ACCESS_DENIED, and the CRT's EACCES range from
            // ERROR_WRITE_PROTECT to ERROR_SHARING_BUFFER_EXCEEDED.
            5 | 19..=36 => "Permission denied",
            112 => "No space left on device",
            _ => return None,
        };
        return Some(text.to_owned());
    }
    error
        .to_string()
        .strip_suffix(&format!(" (os error {code})"))
        .map(str::to_owned)
}

/// `_stop`'s refusal when its request file cannot be written: `reason` is
/// the error's `strerror`.
fn stop_refusal(stop: &Path, reason: &str) -> Res<String> {
    // pathlib's parent of a bare name is ".".
    let parent = stop
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(format!(
        "cannot write {} ({reason}); nothing changed. Make {} writable, then run --stop again",
        shown(stop)?,
        shown(parent)?
    ))
}

/// `stop.write_text("")`: create or empty the request file.
fn write_stop(stop: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // The C runtime opens with CREATE_ALWAYS, which Windows refuses
        // (ERROR_ACCESS_DENIED) over a hidden or system file; Rust's
        // `File::create` empties one in place.
        const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
        if fs::metadata(stop).is_ok_and(|info| info.file_attributes() & HIDDEN_OR_SYSTEM != 0) {
            return Err(io::Error::from_raw_os_error(5));
        }
    }
    fs::write(stop, b"")
}

/// Write `text` whole; `Err(written)` with how much left before failing.
fn emit(stream: &mut impl io::Write, text: &str) -> Result<(), usize> {
    if text.is_empty() {
        return Ok(());
    }
    super::move_cli::emit(stream, &super::text_bytes(text))
}

/// Every invocation returns a native result, including stream failures.
pub(super) fn run(mode: &str, values: Vec<OsString>) -> Option<ExitCode> {
    let var = |name: &str| std::env::var_os(name);
    let context = Context { var: &var };
    let mut out = match values
        .into_iter()
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(argv) => decide(&argv, &context).unwrap_or_else(|reason| Out::say(&reason, EXIT_SETUP)),
        Err(_) => Out::say(
            "an argument is not Unicode; pass Unicode option values and file paths",
            EXIT_USAGE,
        ),
    };
    if mode == "delegate-watch"
        && emit(&mut io::stderr().lock(), &format!("{DEPRECATED_MODE}\n")).is_err()
    {
        return Some(ExitCode::from(1));
    }
    // Do not hold either output lock across the watch or the detached child.
    if let Some(start) = out.start.take() {
        return Some(ExitCode::from(if start.args.detach {
            start::detach(&start)
        } else {
            start::foreground(&start)
        }));
    }
    Some(ExitCode::from(finish(
        out,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    )))
}

/// Stream failures never turn an invocation into a dispatcher fallback.
fn finish(mut out: Out, stdout: &mut impl io::Write, stderr: &mut impl io::Write) -> u8 {
    if let Some(path) = out.stop_file.take()
        && let Err(error) = write_stop(&path)
    {
        let reason = strerror(&error).unwrap_or_else(|| error.to_string());
        out = Out::say(
            &stop_refusal(&path, &reason).unwrap_or_else(|reason| reason),
            EXIT_SETUP,
        );
    }
    if emit(stdout, &out.stdout).is_err() {
        let _ = emit(
            stderr,
            "conductor-watch: cannot write stdout; make stdout writable and retry\n",
        );
        return 1;
    }
    if emit(stderr, &out.stderr).is_err() {
        return 1;
    }
    out.code
}

#[cfg(test)]
mod tests;
