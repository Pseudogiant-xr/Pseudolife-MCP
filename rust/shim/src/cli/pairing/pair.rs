//! Native HTTP(S) pairing: mint an owner-only local token, send its hash,
//! retain it on uncertain outcomes, and verify authenticated access.
use super::pyjson::{self, J};
use super::token_file::{self, Failure, Moved};
use super::{Refusal, net, url};
use crate::bank_address::Address;
use crate::bank_store::{BankStore, StoreError};
use std::path::{Path, PathBuf};
use std::time::Duration;

const EXIT_OK: u8 = 0;
const EXIT_USAGE: u8 = 2;
const EXIT_REFUSED: u8 = 4;
const EXIT_UNKNOWN: u8 = 5;
/// `RETRIES` and `BACKOFF_S`.
const RETRIES: usize = 3;
const BACKOFF_S: [u64; 3] = [1, 2, 4];
const RATE_LIMITED: &str = "pairing is rate-limited on the daemon, try again in a minute";
const ALPHABET: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

struct Args {
    url: String,
    code: Option<String>,
    read_code: bool,
    token_file: Option<String>,
    json: bool,
}

fn parse(arguments: &[String]) -> Result<Args, Refusal> {
    let mut items = arguments.iter();
    let mut args = Args {
        url: String::new(),
        code: None,
        read_code: false,
        token_file: None,
        json: false,
    };
    let mut positionals = 0;
    let mut positional_only = false;
    while let Some(item) = items.next() {
        if item == "--" && !positional_only {
            positional_only = true;
            continue;
        }
        if positional_only || !item.starts_with('-') {
            match positionals {
                0 => args.url = item.clone(),
                1 => args.code = Some(item.clone()),
                _ => {
                    return Err(Refusal::usage(
                        "pair takes a URL and one code; remove the extra argument (see pair --help)",
                    ));
                }
            }
            positionals += 1;
            continue;
        }
        let (option, inline) = item
            .split_once('=')
            .map_or((item.as_str(), None), |(k, v)| (k, Some(v)));
        match option {
            "--read-code" if inline.is_none() => args.read_code = true,
            "--json" if inline.is_none() => args.json = true,
            "--token-file" => {
                if args.token_file.is_some() {
                    return Err(Refusal::usage(
                        "--token-file was repeated; supply one destination",
                    ));
                }
                let value = inline
                    .map(str::to_owned)
                    .or_else(|| items.next().filter(|v| !v.starts_with('-')).cloned());
                args.token_file = Some(value.ok_or(Refusal::usage(
                    "--token-file requires a path; supply the new token file's destination",
                ))?);
            }
            _ => {
                return Err(Refusal::usage(
                    "unrecognized pair option or a value on a flag; use pair --help for the supported options",
                ));
            }
        }
    }
    if positionals == 0 {
        return Err(Refusal::usage(
            "the daemon URL is missing; give an http(s) origin as shown by pair --help",
        ));
    }
    Ok(args)
}

pub(super) fn refusal(error: Refusal, json: bool) -> u8 {
    Report::new(None)
        .done(
            if error.exit == EXIT_USAGE {
                "usage"
            } else {
                "refused"
            },
            error.exit,
            Some(error.message.to_owned()),
        )
        .emit(json)
}

struct Report {
    url: Option<String>,
    state: &'static str,
    refusal_state: Option<&'static str>,
    principal: Option<String>,
    tier: Option<String>,
    bank: Option<String>,
    token_file: Option<String>,
    warnings: Vec<String>,
    error: Option<String>,
    exit: u8,
}

impl Report {
    fn new(url: Option<&str>) -> Self {
        Self {
            url: url.map(str::to_owned),
            state: "",
            refusal_state: None,
            principal: None,
            tier: None,
            bank: None,
            token_file: None,
            warnings: Vec::new(),
            error: None,
            exit: 0,
        }
    }

    fn done(mut self, state: &'static str, exit: u8, error: Option<String>) -> Self {
        self.state = state;
        self.exit = exit;
        self.error = error;
        self
    }

    fn json(&self) -> J {
        let text = |value: &Option<String>| value.clone().map_or(J::Null, J::Str);
        let mut fields = vec![
            ("url".into(), text(&self.url)),
            ("state".into(), J::Str(self.state.into())),
            ("principal".into(), text(&self.principal)),
            ("tier".into(), text(&self.tier)),
            ("bank".into(), text(&self.bank)),
            ("token_file".into(), text(&self.token_file)),
            (
                "warnings".into(),
                J::List(self.warnings.iter().cloned().map(J::Str).collect()),
            ),
            ("error".into(), text(&self.error)),
            ("exit".into(), J::Int(self.exit.to_string())),
        ];
        if let Some(state) = self.refusal_state {
            fields.push(("refusal_state".into(), J::Str(state.into())));
        }
        J::Dict(fields)
    }

    /// `_emit`.
    fn emit(&self, as_json: bool) -> u8 {
        if as_json {
            super::print(&pyjson::dumps(&self.json(), true));
            return self.exit;
        }
        for line in &self.warnings {
            super::eprint(&format!("pair: warning: {line}"));
        }
        if self.exit == EXIT_OK {
            let tier = self
                .tier
                .as_ref()
                .map_or(String::new(), |tier| format!(" (tier {tier})"));
            let principal = self
                .principal
                .as_deref()
                .unwrap_or("a principal whose name could not be used");
            super::print(&format!(
                "paired: {principal}{tier} on {}",
                self.url.as_deref().unwrap_or("None")
            ));
            super::print(&format!(
                "token file: {}",
                self.token_file.as_deref().unwrap_or("None")
            ));
        } else if let Some(error) = &self.error {
            super::eprint(&format!("pair: {error}"));
        }
        self.exit
    }
}

/// `principals.normalize_pairing_code`, including Unicode uppercase expansion.
fn normalize_code(text: &str) -> Result<Option<String>, Refusal> {
    let code: String = pyjson::py_strip(text)
        .to_uppercase()
        .chars()
        .filter(|c| *c != '-')
        .map(|c| match c {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        })
        .collect();
    Ok((code.len() == 12 && code.chars().all(|c| ALPHABET.contains(c))).then_some(code))
}

/// `sys.stdin.readline()` on a piped stdin: up to and including the first
/// line end (universal newlines), decoding the UTF-8 CLI stream.
#[allow(unsafe_code)]
async fn read_line() -> Result<String, Refusal> {
    #[cfg(not(unix))]
    use std::io::Read;
    let mut line = Vec::new();
    #[cfg(not(unix))]
    let mut stdin = std::io::stdin().lock();
    let mut byte = [0u8; 1];
    loop {
        #[cfg(unix)]
        let read = {
            // Check readiness without changing the open-file-description flags
            // shared with the parent. SIGTERM/SIGHUP/SIGKILL cannot run Drop.
            // poll also accepts regular files, unlike epoll registration.
            let mut descriptor = libc::pollfd {
                fd: libc::STDIN_FILENO,
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut descriptor, 1, 0) };
            if ready == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            }
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    tokio::task::yield_now().await;
                    continue;
                }
                return Err(Refusal::new(
                    "--read-code could not read stdin; supply the code through a readable input stream",
                ));
            }
            // Read exactly one byte directly: StdinLock can buffer ahead, and
            // buffered bytes would no longer appear in the readiness check.
            let count = unsafe { libc::read(libc::STDIN_FILENO, byte.as_mut_ptr().cast(), 1) };
            if count < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(count as usize)
            }
        };
        #[cfg(not(unix))]
        let read = stdin.read(&mut byte);
        match read {
            Ok(0) => break,
            Ok(_) => {
                if matches!(byte[0], b'\n' | b'\r') {
                    line.push(b'\n');
                    break;
                }
                line.push(byte[0]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                tokio::task::yield_now().await;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(_) => {
                return Err(Refusal::new(
                    "--read-code could not read stdin; supply the code through a readable input stream",
                ));
            }
        }
        if !line.is_empty() && line.len().is_multiple_of(1024) {
            tokio::task::yield_now().await;
        }
    }
    String::from_utf8(line).map_err(|_| {
        Refusal::usage("--read-code input is not UTF-8; supply the pairing code as UTF-8 text")
    })
}

/// Resolve USERPROFILE, then HOME; formatting differences do not change access checks.
fn home() -> Result<PathBuf, Refusal> {
    let value = ["USERPROFILE", "HOME"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .ok_or(Refusal::new("USERPROFILE and HOME contain no readable home directory; set HOME to an absolute directory or supply --token-file"))?;
    let path = PathBuf::from(&value);
    if !path.is_absolute() {
        return Err(Refusal::new(
            "USERPROFILE or HOME is relative; set it to an absolute home directory or supply --token-file",
        ));
    }
    Ok(path)
}

fn display(path: &Path) -> Result<String, Refusal> {
    path.to_str().map(str::to_owned).ok_or(Refusal::new("the --token-file destination is not valid Unicode; choose a Unicode path for the token file"))
}

const KEPT: &str = "{path} is kept: the code may already be spent, and this file is the only copy of a token the daemon may now accept. Re-run `pseudolife-mcp connect <url> --token-file {path}` once the daemon answers; delete the file only if the operator re-invites this machine";

fn kept(path: &str, retry: Option<&Retry>) -> String {
    match retry {
        Some(retry) => format!(
            "{path} is kept: the code may already be spent, and this file is the only copy of a token the daemon may now accept. Once the daemon answers, run: {}",
            retry(path)
        ),
        None => KEPT.replace("{path}", path),
    }
}

/// `_text`: a printable string of 1..=128 characters from the daemon.
fn text(value: Option<&J>) -> Option<String> {
    let value = value?.as_str()?;
    let count = value.chars().count();
    ((1..=128).contains(&count) && value.chars().all(super::printable)).then(|| value.to_owned())
}

/// Where the new token goes.
struct Target {
    file: PathBuf,
    /// The file takes the name the bank gives this computer, in its folder.
    renamed: bool,
    /// The folder is that of the bank's address, still to be made.
    stored: Option<(BankStore, Address)>,
    /// The command that goes on when nobody knows whether the bank took the
    /// code; `None` for `pair` itself.
    retry: Option<Retry>,
}

/// The command that goes on with the login in this file.
type Retry = Box<dyn Fn(&str) -> String + Send + Sync>;

impl Target {
    /// The file `--token-file` names, if it does.
    fn given(token_file: Option<&str>) -> Result<Option<Self>, Refusal> {
        token_file
            .map(|value| {
                Ok(Self {
                    file: crate::credentials::absolute_expanded(Path::new(value)).map_err(|_| Refusal::new("the --token-file path could not be expanded to an absolute destination; supply an absolute path"))?,
                    renamed: false,
                    stored: None,
                    retry: None,
                })
            })
            .transpose()
    }

    /// A new file in `folder`, under a name of its own until the bank has
    /// given one.
    fn new_in(folder: &Path) -> Result<Self, Refusal> {
        let suffix: String = super::random_bytes(4)?
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok(Self {
            file: folder.join(format!("pairing-{suffix}.token")),
            renamed: true,
            stored: None,
            retry: None,
        })
    }

    /// A new file in the folder of the bank at `url`.
    fn stored_for(url: &str) -> Result<Self, Refusal> {
        let store = BankStore::at(home()?.join(".pseudolife-mcp").join("banks"));
        let address = Address::parse(url)
            .map_err(|_| Refusal::new("the daemon URL has no address to store a token for; give one such as http://100.64.0.2:8765"))?;
        let mut target = Self::new_in(&store.folder(&address))?;
        target.stored = Some((store, address));
        Ok(target)
    }

    /// Make the bank's folder and hold it, where the file goes into one.
    fn hold(&self) -> Result<Option<crate::setup::files::TransactionLock>, StoreError> {
        self.stored
            .as_ref()
            .map(|(store, address)| store.prepare(address))
            .transpose()
    }
}

/// Redeem a normalized code without printing, for the native connect workflow.
/// Without `token_file` the new login lies in the folder of the bank, under
/// the pairing's own name: `connect` stores it under each app's name next.
/// `retry` gives the command that goes on with that file when the bank's
/// answer is lost.
pub(super) async fn redeem_for_connect(
    url: &str,
    code: &str,
    token_file: Option<&str>,
    retry: impl Fn(&str) -> String + Send + Sync + 'static,
) -> Result<serde_json::Value, ()> {
    let mut target = match Target::given(token_file).map_err(|_| ())? {
        Some(target) => target,
        None => Target {
            renamed: false,
            ..Target::stored_for(url).map_err(|_| ())?
        },
    };
    target.retry = Some(Box::new(retry));
    let report = redeem(url, code, target).await.map_err(|_| ())?;
    serde_json::from_str(&pyjson::dumps_line(&report.json())).map_err(|_| ())
}

pub(super) fn normalize_for_connect(text: &str) -> Option<String> {
    normalize_code(text).ok().flatten()
}

pub(super) async fn run(arguments: &[String]) -> Result<u8, Refusal> {
    #[cfg(unix)]
    {
        // Tokio retains its process signal handler after a listener is dropped.
        // Keep a listener through the requests following terminal code input;
        // cancellation drops the prompt guard and retains any minted token.
        let mut interrupt =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
                .map_err(|_| Refusal::new("pair could not install its interrupt handler; restore operating-system signal resources and retry"))?;
        tokio::select! {
            biased;
            _ = interrupt.recv() => Ok(130),
            result = run_inner(arguments) => result,
        }
    }
    #[cfg(not(unix))]
    run_inner(arguments).await
}

async fn run_inner(arguments: &[String]) -> Result<u8, Refusal> {
    let args = parse(arguments)?;
    let usage = |line: &str, url: Option<&str>| {
        Report::new(url)
            .done("usage", EXIT_USAGE, Some(line.to_owned()))
            .emit(args.json)
    };
    let url = match url::validated(&args.url)? {
        Ok(url) => url,
        Err(()) => {
            let shown = url::shown(&args.url)?;
            return Ok(usage(
                &format!(
                    "the daemon URL given ({shown}) is not an http(s) origin: give one such as http://100.64.0.2:8765, with no path, query, fragment or credentials"
                ),
                None,
            ));
        }
    };
    if args.code.is_some() && args.read_code {
        return Ok(usage(
            "give the pairing code as an argument or with --read-code, not both",
            Some(&url),
        ));
    }
    if args.code.is_none() && !args.read_code {
        return Ok(usage(
            "no pairing code: give it as an argument, or pass --read-code and write it on stdin",
            Some(&url),
        ));
    }
    // Resolve the origin and destination before reading a secret.
    let remote = !url::is_loopback(&url)?;
    let target = match Target::given(args.token_file.as_deref())? {
        Some(target) => target,
        None => Target::stored_for(&url)?,
    };
    let text = if args.read_code {
        let line = if super::stdin_is_terminal() {
            match super::prompt::password("pairing code: ").await {
                Ok(line) => line,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => return Ok(130),
                Err(_) => {
                    return Err(Refusal::new(
                        "--read-code could not read hidden terminal input; pipe the code through stdin with --read-code",
                    ));
                }
            }
        } else {
            read_line().await?
        };
        if pyjson::py_strip(&line).is_empty() {
            return Ok(usage("--read-code read no code on stdin", Some(&url)));
        }
        line
    } else {
        args.code.clone().unwrap_or_default()
    };
    let Some(code) = normalize_code(&text)? else {
        return Ok(usage(
            "that is not a pairing code: it has 12 letters and digits, shown as XXXX-XXXX-XXXX",
            Some(&url),
        ));
    };
    let mut report = redeem(&url, &code, target).await?;
    if remote && url.starts_with("http://") {
        report.warnings.insert(0, format!("WARNING: {url} is plain HTTP: the link itself is unencrypted, so it must be a private network such as a tailnet, or a TLS reverse proxy must front the daemon."));
    }
    Ok(report.emit(args.json))
}

/// `pair_cli.redeem`.
async fn redeem(url: &str, code: &str, place: Target) -> Result<Report, Refusal> {
    let report = Report::new(Some(url));
    let mut target = place.file.clone();
    let shown = display(&target)?;
    if token_file::present(&target).map_err(|()| Refusal::new("the --token-file destination could not be inspected; correct access to its parent directory before retrying"))? {
        return Ok(report.done(
            "refused",
            EXIT_REFUSED,
            Some(format!(
                "{shown} already exists; pairing creates a token file but never replaces one. Nothing was changed"
            )),
        ));
    }
    // A folder of the store gets its address with its first token, below.
    if place.stored.is_none()
        && let Some(why) = crate::bank_login::other_folder(&target, url)
    {
        return Ok(report.done(
            "refused",
            EXIT_REFUSED,
            Some(format!("{why}. Nothing was changed")),
        ));
    }
    // Draw the token before any request or file write.
    let token = base64_urlsafe(&super::random_bytes(32)?);
    // Refuse an excessive health response before creating a token file.
    let health = net::pair_health(url).await.map_err(|_| Refusal::new("the daemon /health response exceeds the JSON nesting limit; update the daemon before pairing"))?;
    let Some(health) =
        health.filter(|health| pyjson::get(health, "status").and_then(J::as_str) == Some("ok"))
    else {
        return Ok(report.done(
            "refused",
            EXIT_REFUSED,
            Some(format!(
                "the daemon at {url} did not answer /health with status ok; nothing was changed"
            )),
        ));
    };
    let auth = pyjson::get(&health, "auth");
    if auth != Some(&J::Bool(true)) {
        let shown_auth = match auth {
            Some(value @ (J::Bool(_) | J::Null)) => pyjson::dumps_line(value),
            None => "null".to_owned(),
            _ => "<invalid auth value>".to_owned(),
        };
        return Ok(report.done(
            "refused",
            EXIT_REFUSED,
            Some(format!(
                "the daemon at {url} does not report authentication (auth: {shown_auth}); pairing needs a daemon with a bearer token. Nothing was changed"
            )),
        ));
    }
    let held = match place.hold() {
        Ok(held) => held,
        Err(error) => return Ok(report.done("refused", EXIT_REFUSED, Some(error.to_string()))),
    };
    let written = token_file::write(&target, &token);
    drop(held);
    if let Err(failure) = written {
        let error = match failure {
            Failure::Exists => format!(
                "{shown} already exists; the installer creates a token file but never replaces one; nothing was changed"
            ),
            Failure::Credential => format!(
                "CredentialError while writing {shown}; check its directory's permissions. Nothing was changed"
            ),
            Failure::Os(class) => format!(
                "{class} while writing {shown}; check its directory's permissions. Nothing was changed"
            ),
        };
        return Ok(report.done("refused", EXIT_REFUSED, Some(error)));
    }
    let mut report = report;
    report.token_file = Some(shown.clone());
    let body = format!(
        "{{\"code\": \"{code}\", \"token_sha256\": \"{}\"}}",
        super::sha256_hex(&token)
    );
    // A confirmed refusal permits removing only our unused token. If removal
    // fails, retain its path in the report and explain the required cleanup.
    let refused = |mut report: Report, state: &'static str, error: String| {
        match std::fs::remove_file(&target) {
            Err(problem) if problem.kind() != std::io::ErrorKind::NotFound => {
                report.refusal_state = Some(state);
                let message = format!(
                    "pairing was {state}: {error}. The unused token file {shown} could not be removed ({}); remove that file before retrying pairing",
                    token_file::os_class(&problem)
                );
                Ok(report.done("cleanup_failed", EXIT_UNKNOWN, Some(message)))
            }
            _ => {
                report.token_file = None;
                Ok(report.done(state, EXIT_REFUSED, Some(error)))
            }
        }
    };
    let mut answer = None;
    let mut uncertain = false;
    for attempt in 0..=RETRIES {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(BACKOFF_S[(attempt - 1).min(2)])).await;
        }
        let Ok((status, payload)) = net::post_pair(url, &body).await else {
            uncertain = true;
            continue;
        };
        if status == 200
            && let Some(payload) = payload
        {
            answer = Some(payload);
            break;
        }
        if uncertain && (300..500).contains(&status) {
            let error = format!(
                "the daemon then answered HTTP {status}, after an attempt whose answer was lost. {}",
                kept(&shown, place.retry.as_ref())
            );
            return Ok(report.done("unknown", EXIT_UNKNOWN, Some(error)));
        }
        if status == 400 {
            return refused(report, "refused", "the daemon refused the pairing code (unknown, expired, already used or revoked); ask the operator for a new one (`pseudolife-mcp invite <machine>` on the daemon host)".to_owned());
        }
        if status == 429 {
            return refused(report, "rate_limited", RATE_LIMITED.to_owned());
        }
        if matches!(status, 401 | 404 | 405) {
            return refused(
                report,
                "refused",
                format!(
                    "the daemon does not offer pairing (HTTP {status}); update the daemon first, then re-run with the same code"
                ),
            );
        }
        if (300..500).contains(&status) {
            return refused(
                report,
                "refused",
                format!("the daemon refused the pairing request (HTTP {status})"),
            );
        }
        uncertain = true;
    }
    let Some(payload) = answer else {
        let error = format!(
            "no answer from the daemon at {url} after {} attempts. {}",
            1 + RETRIES,
            kept(&shown, place.retry.as_ref())
        );
        return Ok(report.done("unknown", EXIT_UNKNOWN, Some(error)));
    };
    report.tier = text(pyjson::get(&payload, "tier"));
    report.bank = text(pyjson::get(&payload, "bank"));
    let principal = pyjson::get(&payload, "principal")
        .and_then(J::as_str)
        .filter(|name| super::valid_principal_name(name) && !super::RESERVED.contains(name));
    if let Some(principal) = principal {
        report.principal = Some(principal.to_owned());
        if place.renamed {
            let finale = target.with_file_name(format!("{principal}.token"));
            let final_shown = display(&finale).unwrap_or_default();
            let moved = match place.hold() {
                Ok(_held) => token_file::move_no_replace(&target, &finale),
                Err(_) => Moved::Refused,
            };
            match moved {
                Moved::Done => {
                    target = finale;
                    report.token_file = Some(final_shown);
                }
                Moved::LinkedTwice => {
                    report.warnings.push(format!(
                        "the token is in both {final_shown} and {}: the new name was linked but the pairing name could not be removed; delete {} once {final_shown} works",
                        display(&target).unwrap_or_default(),
                        display(&target).unwrap_or_default(),
                    ));
                    target = finale;
                    report.token_file = Some(final_shown);
                }
                Moved::Refused => report.warnings.push(format!(
                    "{final_shown} already exists (or could not be created); it was left as it is, and the new token stays in {}",
                    display(&target).unwrap_or_default()
                )),
            }
        }
    } else if place.renamed || place.stored.is_none() {
        let name = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        report.warnings.push(format!(
            "the daemon returned a principal name that is not a valid file name; the token file keeps its pairing name {name}"
        ));
    }
    let path = display(&target).unwrap_or_default();
    if !net::credential_valid(&crate::bank_store::given(url, &token)).await {
        let error = format!(
            "the daemon at {url} accepted the code but refused the new token on an authenticated request. {}",
            kept(&path, place.retry.as_ref())
        );
        return Ok(report.done("unverified", EXIT_UNKNOWN, Some(error)));
    }
    Ok(report.done("paired", EXIT_OK, None))
}

/// `base64.urlsafe_b64encode(data).rstrip(b"=")` (`secrets.token_urlsafe`).
fn base64_urlsafe(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let bytes = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let value = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
        for index in 0..=chunk.len() {
            out.push(char::from(
                TABLE[((value >> (18 - 6 * index)) & 63) as usize],
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn native_argument_shapes() {
        for good in [
            &["http://h:1", "ABCD-EFGH-JKMN"][..],
            &["--json", "http://h:1", "c"],
            &["http://h:1", "--json", "c"],
            &["http://h:1", "--json", "--json"],
            &["http://h:1", "--token-file=f"],
            &["http://h:1", "--"],
            &["http://h:1", "--read-code", "--token-file", "f", "--json"],
            &["http://h:1", "c", "--json"],
            &["http://h:1"],
        ] {
            assert!(parse(&strings(good)).is_ok(), "{good:?}");
        }
        for invalid in [
            &[][..],
            &["http://h:1", "c", "d"],
            &["http://h:1", "--token-file"],
            &["http://h:1", "--token-file", "-1"],
            &["http://h:1", "--read"],
            &["http://h:1", "--help"],
        ] {
            assert!(parse(&strings(invalid)).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn codes_normalize_as_python() {
        assert_eq!(
            normalize_code(" abcd-efgh-jkmn\n").unwrap().as_deref(),
            Some("ABCDEFGHJKMN")
        );
        assert_eq!(
            normalize_code("oil0-0000-0000").unwrap().as_deref(),
            Some("011000000000")
        );
        for bad in [
            "ABCD-EFGH",
            "ABCD-EFGH-JKMU",
            "ABCD-EFGH-JKMN-P",
            "!!!!-????-****",
            "",
        ] {
            assert_eq!(normalize_code(bad).unwrap(), None, "{bad}");
        }
        assert_eq!(
            normalize_code("\u{131}bcd-efgh-jkmn").unwrap(),
            Some("1BCDEFGHJKMN".into())
        );
    }

    #[test]
    fn tokens_are_urlsafe_base64_without_padding() {
        assert_eq!(base64_urlsafe(&[0xfb, 0xff, 0xbf]), "-_-_");
        assert_eq!(base64_urlsafe(b"ab"), "YWI");
        assert_eq!(base64_urlsafe(&[0; 32]).len(), 43);
    }

    #[test]
    fn server_text_is_short_and_printable() {
        assert_eq!(
            text(Some(&J::Str("writer".into()))).as_deref(),
            Some("writer")
        );
        assert_eq!(text(Some(&J::Str(String::new()))), None);
        assert_eq!(text(Some(&J::Str("a\nb".into()))), None);
        assert_eq!(text(Some(&J::Str("x".repeat(129)))), None);
        assert_eq!(text(Some(&J::Int("1".into()))), None);
        assert_eq!(text(None), None);
    }
}
