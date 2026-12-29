//! The plugin's two UserPromptSubmit hooks, each done whole by this program:
//! `plugin-prompt note` (the memory-change note) and `plugin-prompt board`
//! (the board digest). They print what `session-start.sh memory-changes` and
//! `coordination-prompt.sh` print; with `--json` (Codex on Windows, whose
//! hook is `lifecycle.ps1`) the same text goes into the hook JSON.
//!
//! A prompt waits for this, so every failure is silent and exits 0. An exit
//! code other than 0 means that nothing was read from stdin, and the script
//! that started this runs its own copy: for the note of an https bank, for
//! every login that is not plain (see `login`), where the digests' folder is
//! not found, and for a client older than this mode, which answers it with 2.
use super::briefing_hook as hook;
use super::doorbell_seen;
use crate::board::identity::hex_hash;
use crate::credentials::{self, CredentialError, CredentialProvider};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::ExitCode,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const MODE: &str = "plugin-prompt";
/// The whole request, inside the hook's five-second budget.
const REQUEST: Duration = Duration::from_secs(2);
/// Its connection, where the bash script had `curl --connect-timeout 1`. The
/// PowerShell script had only the limit above.
const CONNECT: Duration = Duration::from_secs(1);
const LEDGER_LIMIT: u64 = 1_048_576;
const LEDGER_LINES: usize = 2000;

pub fn run(arguments: &[OsString]) -> ExitCode {
    let words: Vec<_> = arguments.iter().filter_map(|a| a.to_str()).collect();
    let (note, json) = match words[..] {
        ["note"] => (true, false),
        ["note", "--json"] => (true, true),
        ["board"] => (false, false),
        ["board", "--json"] => (false, true),
        _ => {
            crate::stderrln!("usage: pseudolife-mcp {MODE} note|board [--json]");
            return ExitCode::from(2);
        }
    };
    // The script saw this folder. Where its name says something else here (a
    // name that Git Bash rewrote, say), the script does the work.
    let Some(directory) = hook::mark_directory().filter(|folder| folder.is_dir()) else {
        return ExitCode::FAILURE;
    };
    let request = if note {
        let codex = json || codex_context();
        let request = login(codex, json)
            .filter(|(url, _)| url.starts_with("http://"))
            .and_then(|(url, token)| Some((url, hook::bearer(token.as_deref())?)));
        let Some((url, bearer)) = request else {
            return ExitCode::FAILURE;
        };
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => Some((runtime, codex, url, bearer)),
            Err(_) => return ExitCode::FAILURE,
        }
    } else {
        None
    };
    let mut input = Vec::new();
    if io::stdin().lock().read_to_end(&mut input).is_ok()
        && let Some(session) = session(&input)
    {
        match request {
            Some((runtime, codex, url, bearer)) => {
                let note = memory_note(&directory, &session, json, codex, &url, bearer.as_deref());
                let _ = finish(runtime, note);
            }
            None => {
                let _ = board(&directory, &input, &session, json);
            }
        }
    }
    ExitCode::SUCCESS
}

/// Runs `work` and leaves behind what it could not stop: a runtime that is
/// dropped waits for the system's name lookup, which can take ten seconds.
fn finish<T>(runtime: tokio::runtime::Runtime, work: impl Future<Output = T>) -> T {
    let result = runtime.block_on(work);
    runtime.shutdown_background();
    result
}

/// The host's session id, when it is id-shaped. The prompt can quote
/// `"session_id"`, so only a key of the object counts. A prompt with half a
/// surrogate pair is no valid JSON text here; the scripts' rule then finds
/// the key: after `{` or `,`, which JSON escaping never leaves before a bare
/// quote inside a string.
fn session(input: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(input);
    let found = match super::hook_json::input(&text) {
        Ok(value) => value.get("session_id")?.as_str()?.to_owned(),
        Err(()) => scan(&text)?.to_owned(),
    };
    (!found.is_empty()
        && found.len() <= 128
        && found
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
    .then_some(found)
}

fn scan(text: &str) -> Option<&str> {
    const KEY: &str = "\"session_id\"";
    let space = |c: char| c.is_ascii_whitespace();
    text.match_indices(KEY).find_map(|(at, _)| {
        text[..at]
            .trim_end_matches(space)
            .ends_with(['{', ','])
            .then_some(())?;
        let value = text[at + KEY.len()..].trim_start_matches(space);
        let value = value.strip_prefix(':')?.trim_start_matches(space);
        let value = value.strip_prefix('"')?;
        let value = &value[..value.find(['"', '\\'])?];
        text[value.as_ptr() as usize - text.as_ptr() as usize + value.len()..]
            .starts_with('"')
            .then_some(value)
    })
}

/// Codex runs the hook: it reads the connection the installer saved for it.
fn codex_context() -> bool {
    let variable = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    std::env::var_os("PSEUDOLIFE_CODEX_HOOK").as_deref() == Some(OsStr::new("1"))
        || variable("PLUGIN_ROOT").is_some_and(|root| variable("CLAUDE_PLUGIN_ROOT") == Some(root))
}

/// The address and the token for it when the login is a plain one, which the
/// scripts cannot read in another way than this program. `None` leaves every
/// other login to the script, a refused one too, whose reason it names.
fn login(codex: bool, json: bool) -> Option<(String, Option<String>)> {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let saved = if codex {
        saved_connection(&connection_file(json, set("CODEX_HOME"))?, json)?
    } else {
        None
    };
    login_from(saved, set)
}

type Saved = Option<(String, String)>;

/// A saved connection that can be used whole counts before every variable that
/// Codex inherited. Weighing one that cannot is the script's.
fn login_from(
    saved: Saved,
    set: impl Fn(&str) -> Option<OsString>,
) -> Option<(String, Option<String>)> {
    if let Some((url, file)) = saved {
        let url = address(&url)?;
        let token = match file.as_str() {
            "" => None,
            file => Some(token_in(&url, file)?),
        };
        return Some((url, token));
    }
    let text = |name| match set(name) {
        Some(value) => value.into_string().ok().map(Some),
        None => Some(None),
    };
    let url = text("PSEUDOLIFE_MCP_DAEMON_URL")?;
    let url = address(url.as_deref().unwrap_or(crate::daemon_url::DEFAULT_URL))?;
    let token = match text("PSEUDOLIFE_MCP_TOKEN_FILE")? {
        Some(file) => Some(token_in(&url, &file)?),
        None => text("PSEUDOLIFE_MCP_TOKEN")?,
    };
    token
        .as_deref()
        .is_none_or(plain_token)
        .then_some((url, token))
}

/// An http(s) address of a host and a port, one `/` after it aside.
fn address(url: &str) -> Option<String> {
    let url = url.strip_suffix('/').unwrap_or(url);
    url.strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b))
        .then_some(())?;
    crate::daemon_url::validate(url).ok()
}

/// A bearer token's own characters (RFC 6750), all of one byte. Git Bash
/// rewrites a variable that starts with `/`, taking it for a path.
fn plain_token(token: &str) -> bool {
    !token.is_empty()
        && !token.starts_with('/')
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
}

/// A full path as the system itself writes it, with no link in it, so that
/// every program finds the same file there.
fn plain_path(text: &str) -> bool {
    let path = Path::new(text);
    let parts: PathBuf = path.components().collect();
    let written = if cfg!(windows) {
        // Windows drops a dot or a space at the end of a name, and `:` names a
        // stream of a file.
        let odd = |name: &str| name.ends_with(['.', ' ']) || name.contains(':');
        let mut names = path.components().skip(1);
        if text.starts_with(['/', '\\'])
            || names.any(|name| name.as_os_str().to_str().is_none_or(odd))
        {
            return false;
        }
        text.replace('/', "\\")
    } else {
        text.to_owned()
    };
    path.is_absolute()
        && parts.as_os_str() == OsStr::new(&written)
        && !path.components().any(|part| part == Component::ParentDir)
        && !text.contains(char::is_control)
        && path
            .ancestors()
            .all(|part| match credentials::inspect_redirect(part) {
                Ok(link) => !link,
                Err(error) => error.kind() == io::ErrorKind::NotFound,
            })
}

/// The token in `file` when it may go to `url`: the client's own rules for
/// the file and for the address stored beside it.
fn token_in(url: &str, file: &str) -> Option<String> {
    fn one_line(bytes: &[u8]) -> Result<(), CredentialError> {
        let text = std::str::from_utf8(bytes).unwrap_or_default();
        let line = text.strip_suffix('\n').unwrap_or(text);
        let line = match line.strip_suffix('\r') {
            Some(before) if line.len() < text.len() => before,
            _ => line,
        };
        let error = CredentialError("not one line of plain characters");
        plain_token(line).then_some(()).ok_or(error)
    }
    if !plain_path(file) {
        return None;
    }
    let login = CredentialProvider::for_address(url, None, Some(file.into())).ok()?;
    let read = login.snapshot_checked(one_line).ok()?;
    read.token().map(str::to_owned)
}

/// Where each script looks for the connection that Codex saved: `$HOME` in
/// bash, and the account's own folder in PowerShell.
fn connection_file(json: bool, codex_home: Option<OsString>) -> Option<PathBuf> {
    let home = match codex_home {
        Some(folder) => folder.into(),
        None if json => dirs::home_dir()?.join(".codex"),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".codex"),
    };
    let file = crate::setup::codex::connection_path(&home);
    plain_path(file.to_str()?).then_some(file)
}

/// `Some(None)` without a saved connection; `None` for a file that is not
/// private or not, byte for byte, as `connect`, `update` and the installers
/// write it. The PowerShell script alone also takes Windows line ends.
fn saved_connection(path: &Path, json: bool) -> Option<Saved> {
    if fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Some(None);
    }
    let bytes = crate::board::state::read(path, 16384).ok()?;
    let (url, file) = crate::setup::codex::parse_connection(&bytes)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let written = String::from_utf8(crate::setup::codex::connection_bytes(&url, &file)).ok()?;
    let same = text == written || (json && text == written.replace('\n', "\r\n"));
    (same && !url.is_empty()).then_some(Some((url, file)))
}

fn plain(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

/// The first line of a small state file, without its line end.
fn line(path: &Path) -> Option<String> {
    if !plain(path) {
        return None;
    }
    let text = String::from_utf8(fs::read(path).ok()?).ok()?;
    let first = text.split('\n').next().unwrap_or_default();
    Some(first.strip_suffix('\r').unwrap_or(first).to_owned())
}

/// The key of the files the shim writes for this session: Claude Code's shim
/// keeps its launch key across `/clear`, and names it in the process record.
fn shim_key(directory: &Path, own: &str, session: &str) -> String {
    super::wait_mail::recorded_key(directory, own, OsStr::new(session))
        .unwrap_or_else(|| own.to_owned())
}

async fn memory_note(
    directory: &Path,
    session: &str,
    json: bool,
    codex: bool,
    url: &str,
    bearer: Option<&[u8]>,
) -> Option<()> {
    let key = hex_hash(session.as_bytes());
    let mark = directory.join(format!("{key}.mark"));
    let mut target = format!("/api/hook/memory-changes?session_id={session}");
    let since = hook::first_line(&mark);
    if !since.is_empty() {
        target.push_str(&format!("&since={since}"));
    }
    let shim = if codex {
        key
    } else {
        shim_key(directory, &key, session)
    };
    let agent = line(&directory.join(format!("{shim}.agent"))).filter(|agent| {
        agent.len() == 32
            && agent
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    });
    if let Some(agent) = agent {
        target.push_str(&format!("&agent={agent}"));
    }
    let reply = tokio::time::timeout(
        REQUEST,
        super::hook_http::get_at_a_prompt(
            url,
            &target,
            bearer,
            REQUEST,
            if json { REQUEST } else { CONNECT },
        ),
    )
    .await
    .ok()??;
    if !(200..300).contains(&reply.status) {
        return None;
    }
    hook::deliver(directory, &mark, &reply.body, |note| emit(note, json))
}

fn emit(text: &[u8], json: bool) -> io::Result<()> {
    if json {
        return hook::prompt_payload(&String::from_utf8_lossy(text));
    }
    // The bytes as they came, on Windows too: no CRLF.
    let mut out = io::stdout().lock();
    out.write_all(text)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn write(path: &Path, text: &str, append: bool) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).append(append);
    if !append {
        options.write(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(text.as_bytes())
}

/// Replaces a state file in one step, for a reader that may be looking.
fn replace(path: &Path, text: &str) {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}", std::process::id()));
    let temporary = Path::new(&name);
    if write(temporary, text, false)
        .and_then(|()| fs::rename(temporary, path))
        .is_err()
    {
        let _ = fs::remove_file(temporary);
    }
}

fn number(text: &str) -> Option<i64> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn marker(path: &Path) -> Option<i64> {
    let text = String::from_utf8(fs::read(path).ok()?).ok()?;
    number(&text.replace(['\r', '\n', ' '], ""))
}

/// The turn's place in order (board wake across hosts, section 4.5): a
/// counter that this hook alone raises. Missing or malformed starts at 1.
fn next_turn(path: &Path) -> i64 {
    let last = line(path)
        .filter(|text| text.len() <= 12)
        .and_then(|text| number(&text))
        .unwrap_or(0);
    if last >= 999_999_999_999 { 1 } else { last + 1 }
}

fn board(directory: &Path, input: &[u8], session: &str, json: bool) -> Option<()> {
    let own = hex_hash(session.as_bytes());
    // A generic turn stamp is not queue consumption: the whole prompt is
    // compared with this thread's notice.
    if plain(&directory.join(format!("{own}.bell-pending"))) {
        doorbell_seen::note(input);
    }
    let key = if json {
        own
    } else {
        shim_key(directory, &own, session)
    };
    let file = |suffix: &str| directory.join(format!("{key}.{suffix}"));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    // When this turn began, for the Stop hook's park gate.
    replace(&file("turn"), &format!("{now}\n"));
    // Codex on Windows has no reader for the counter.
    let counter = file("turn-seq");
    if !json && !counter.is_symlink() {
        replace(&counter, &format!("{}\n", next_turn(&counter)));
    }
    let digest = file("txt");
    if plain(&digest)
        && let Ok(content) = fs::read(&digest)
    {
        // What could not be shown keeps the flag.
        show(&content, &file("seen"), &file("reprint"), &key, now, json).ok()?;
    }
    // The flag asks for one prompt only, digest or not.
    let _ = fs::remove_file(file("reprint"));
    Some(())
}

/// Prints a digest that is newer than what this session saw, once, or again
/// after a resume, compaction or `/clear` (the `.reprint` flag, unless
/// something showed the digest since: the marker moved past its value).
fn show(
    content: &[u8],
    seen: &Path,
    reprint: &Path,
    key: &str,
    now: u64,
    json: bool,
) -> io::Result<()> {
    let content: Vec<u8> = content.iter().copied().filter(|b| *b != b'\r').collect();
    let (first, body) = match content.iter().position(|b| *b == b'\n') {
        Some(at) => (&content[..at], &content[at + 1..]),
        None => (&content[..], &[][..]),
    };
    let end = body
        .iter()
        .rposition(|b| *b != b'\n')
        .map_or(0, |at| at + 1);
    let body = &body[..end];
    let watermark = std::str::from_utf8(first).ok().and_then(number);
    let last = marker(seen).unwrap_or(0);
    let again = plain(reprint) && last <= marker(reprint).unwrap_or(last);
    let mut printed = 0;
    if let Some(watermark) = watermark
        && (watermark > last || again)
    {
        // Each form in its script's order. In `lifecycle.ps1` mail whose mark
        // cannot be saved is not shown; in bash mail that could not be printed
        // stays unseen.
        let mark = || write(seen, &format!("{watermark}\n"), false);
        if json && watermark > last {
            mark()?;
        }
        if !body.is_empty() {
            emit(body, json)?;
            printed = String::from_utf8_lossy(body).chars().count() + 1;
        }
        if !json && watermark > last {
            let _ = mark();
        }
    }
    ledger(
        &seen.with_file_name("ledger.log"),
        &format!(
            "{now}\thook\t{}\t{}\t{printed}\n",
            &key[..8],
            watermark.unwrap_or(0)
        ),
    );
    Ok(())
}

/// The measurement ledger: when, which session, which watermark, how much.
fn ledger(path: &Path, entry: &str) {
    if fs::metadata(path).is_ok_and(|meta| meta.len() > LEDGER_LIMIT)
        && let Ok(old) = fs::read(path)
    {
        let lines: Vec<_> = old.split_inclusive(|b| *b == b'\n').collect();
        let kept = lines[lines.len().saturating_sub(LEDGER_LINES)..].concat();
        replace(path, &String::from_utf8_lossy(&kept));
    }
    let _ = write(path, entry, true);
}

#[cfg(test)]
#[path = "plugin_prompt_tests.rs"]
mod tests;
