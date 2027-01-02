//! `pseudolife-mcp doctor`: read-only runtime diagnostics and an explicit
//! disposable proof through the native daemon. A check whose input the
//! native reader does not parse (a client file, a daemon answer, a
//! proxy or an unusable credential) is named in the report while
//! every unrelated check still runs. Malformed command lines receive a
//! usage error; environmental failures are diagnostic findings.
mod agent;
mod clients;
mod handshake;
mod probes;
mod proof;
mod pyenv;
mod pyjson;
mod setup;

use pyenv::{Env, Finding};
use serde_json::{Map, Value, json};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
    time::Duration,
};

const HOSTS: [&str; 4] = ["codex", "claude-code", "claude-desktop", "generic"];
const REFUSAL: &str = "{\"ok\": false, \"error\": \"ExplicitDisposableDatabaseRequired\", \"recovery\": \"Set PSEUDOLIFE_TEST_DATABASE_URL to an explicitly disposable fixture server; no configured bank or bench default is used.\"}\n";
const BEARER_MISSING: &str = "The daemon requires bearer authentication (/health reports auth=true) and doctor found no credential: neither PSEUDOLIFE_MCP_TOKEN_FILE nor PSEUDOLIFE_MCP_TOKEN is set in this shell, and no Claude Code (~/.claude.json) or Codex (config.toml) registration of pseudolife-memory carries one in its env block. Set PSEUDOLIFE_MCP_TOKEN_FILE=<path to a private file holding the token> (or PSEUDOLIFE_MCP_TOKEN=<the token>) and retry; to give one client a login, run `pseudolife-mcp invite <name>` on the daemon host, then here `pseudolife-mcp connect <daemon URL> --client <client> --read-code`.";

struct Args {
    proof: bool,
    timeout: f64,
    host: &'static str,
    agent_state: Option<std::path::PathBuf>,
}

/// Bound deadlines to a duration representable on every supported platform.
const MAX_TIMEOUT: f64 = u32::MAX as f64;
const HELP: &str = "Usage: pseudolife-mcp doctor [--timeout SECONDS] [--host HOST] [--agent-state FILE] [--disposable-proof]\n\nRead-only diagnostics; --disposable-proof instead uses an explicitly disposable database.\n  --timeout SECONDS  Positive finite seconds, at most 4294967295 (default 20).\n  --host HOST        codex, claude-code, claude-desktop, or generic (default).\n  --agent-state FILE Read a private saved registration; never rewrites it.\n  -h, --help         Show this help.\nOptions accept --name=value; repeated options use the last value.\n";

/// Keep an OS path intact when it follows an ASCII option prefix.
fn inline_agent_path(raw: &std::ffi::OsStr) -> Option<OsString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        raw.as_bytes()
            .strip_prefix(b"--agent-state=")
            .map(|path| OsString::from_vec(path.to_vec()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let raw: Vec<u16> = raw.encode_wide().collect();
        let prefix: Vec<u16> = "--agent-state=".encode_utf16().collect();
        raw.strip_prefix(prefix.as_slice()).map(OsString::from_wide)
    }
}

fn parse(values: &[OsString]) -> Result<Args, String> {
    let mut args = Args {
        proof: false,
        timeout: 20.0,
        host: "generic",
        agent_state: None,
    };
    let mut values = values.iter();
    while let Some(raw) = values.next() {
        if let Some(path) = inline_agent_path(raw) {
            if path.is_empty() {
                return Err(
                    "--agent-state is empty; supply the saved registration file path".into(),
                );
            }
            args.agent_state = Some(path.into());
            continue;
        }
        let raw = raw
            .to_str()
            .ok_or("option name is not valid Unicode; use --help for supported options")?;
        if raw == "--" && values.len() == 0 {
            break;
        }
        let (name, inline) = raw
            .split_once('=')
            .map_or((raw, None), |(name, value)| (name, Some(value)));
        if name == "--disposable-proof" {
            if inline.is_some() {
                return Err("--disposable-proof takes no value; pass the flag alone".into());
            }
            args.proof = true;
            continue;
        }
        if !["--timeout", "--host", "--agent-state"].contains(&name) {
            return Err("unknown option or positional argument; use --help for supported options (abbreviations are not accepted)".into());
        }
        let value = match inline {
            Some(value) => OsString::from(value),
            None => values
                .next()
                .cloned()
                .ok_or_else(|| format!("{name} requires a value; supply it after the option"))?,
        };
        if name == "--agent-state" {
            if value.is_empty() {
                return Err(
                    "--agent-state is empty; supply the saved registration file path".into(),
                );
            }
            args.agent_state = Some(value.into());
        } else if name == "--host" {
            args.host = HOSTS
                .iter()
                .find(|host| Some(**host) == value.to_str())
                .ok_or(
                    "--host is invalid; choose codex, claude-code, claude-desktop, or generic",
                )?;
        } else {
            let timeout = value.to_str().and_then(|value| value.parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value > 0.0 && *value <= MAX_TIMEOUT)
                .and_then(|value| Duration::try_from_secs_f64(value).ok().filter(|d| !d.is_zero()).map(|_| value))
                .ok_or("--timeout is outside the supported duration range; supply finite positive seconds from 0.000000001 through 4294967295")?;
            args.timeout = timeout;
        }
    }
    Ok(args)
}

fn emit(text: &str, code: u8) -> ExitCode {
    if io::stdout()
        .lock()
        .write_all(&super::text_bytes(text))
        .is_ok()
    {
        ExitCode::from(code)
    } else {
        ExitCode::FAILURE
    }
}

mod display;
use display::{display_path, display_text, redact_report};

pub(super) fn run(values: Vec<OsString>) -> Option<ExitCode> {
    if values
        .iter()
        .any(|value| value == "--help" || value == "-h")
    {
        return Some(emit(HELP, 0));
    }
    let args = match parse(&values) {
        Ok(args) => args,
        Err(cause) => {
            crate::stderrln!("pseudolife-mcp doctor: {cause}");
            return Some(ExitCode::from(2));
        }
    };
    let arguments = if args.proof {
        vec!["--disposable-proof".into()]
    } else {
        Vec::new()
    };
    let (environment, connection_problem) =
        match super::host_connection::Environment::discover("doctor", &arguments) {
            Ok(environment) => (environment, None),
            Err(error) => (
                super::host_connection::Environment::default(),
                Some(error.to_string()),
            ),
        };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return Some(emit(
                &(pyjson::dumps(&json!({"ok":false,
            "error":"RuntimeUnavailable", "recovery":format!("could not start doctor's I/O runtime ({:?}); free operating-system resources and retry", error.kind())}))
                    + "\n"),
                1,
            ));
        }
    };
    if args.proof {
        if args.agent_state.is_some() {
            let message = "Usage: pseudolife-mcp doctor [--timeout SECONDS] [--host HOST] [--agent-state FILE] [--disposable-proof]\npseudolife-mcp doctor: --disposable-proof cannot use a saved --agent-state\n";
            let _ = io::stderr().lock().write_all(&super::text_bytes(message));
            return Some(ExitCode::from(2));
        }
        if matches!(
            std::env::var("PSEUDOLIFE_TEST_DATABASE_URL"),
            Err(std::env::VarError::NotUnicode(_))
        ) {
            return Some(emit(
                "{\"ok\":false,\"error\":\"DisposableDatabaseInvalid\",\"recovery\":\"PSEUDOLIFE_TEST_DATABASE_URL is not valid Unicode; set a Unicode disposable database DSN and retry.\"}\n",
                2,
            ));
        }
        let Some(dsn) = std::env::var("PSEUDOLIFE_TEST_DATABASE_URL")
            .ok()
            .filter(|v| !v.is_empty())
        else {
            return Some(emit(REFUSAL, 2));
        };
        let Some(daemon) = proof::daemon() else {
            return Some(emit(&(pyjson::dumps(&proof::missing_daemon()) + "\n"), 2));
        };
        let Some(models) = proof::models() else {
            return Some(emit(&(pyjson::dumps(&proof::missing_models()) + "\n"), 2));
        };
        let report = runtime.block_on(proof::run(&dsn, &daemon, &models, args.timeout));
        let code = if report["ok"] == true { 0 } else { 1 };
        let text = if code == 0 {
            pyjson::dumps(&report)
        } else {
            // Python prints proof exceptions without indent. Error reports
            // contain only scalar values, preserving insertion order and ASCII.
            format!(
                "{{{}}}",
                report
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(key, value)| {
                        format!("{}: {}", pyjson::dumps(&json!(key)), pyjson::dumps(value))
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        return Some(emit(&(text + "\n"), code));
    }
    let (report, ok) = runtime.block_on(diagnose(&args, &environment, connection_problem));
    Some(emit(
        &(pyjson::dumps(&report) + "\n"),
        if ok { 0 } else { 1 },
    ))
}

/// The environment overrides a registration supplies, and one line for each
/// saved login that is for another address than this shell names.
pub(super) type Registration = (Vec<(String, String)>, Vec<String>);

/// `doctor_cli.registration_credentials(os.environ)` for another command
/// (`console`): the first usable overrides. This compatibility caller does not
/// display doctor's per-file findings; an unreadable Claude registration does
/// not hide an independent usable Codex credential.
pub(super) fn registration_credentials() -> Option<Registration> {
    let mut left_out = Vec::new();
    clients::registration_credentials(&Env::default(), &mut Vec::new(), &mut left_out)
        .ok()
        .map(|(overrides, _)| (overrides, left_out))
}

/// Python truthiness of a JSON value.
pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_none_or(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

/// The proxy variables this environment sets, by name only (a proxy URL
/// may carry credentials). Doctor's own probes connect to the daemon
/// directly; the shim it starts, like every client's shim, follows them as
/// [`crate::http_client`] does: `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` by
/// scheme, `NO_PROXY` exceptions, and never for a loopback address.
fn proxy_variables() -> Vec<String> {
    let mut names: Vec<String> = std::env::vars_os()
        .filter(|(name, value)| {
            !value.is_empty()
                && matches!(
                    name.to_string_lossy().to_ascii_lowercase().as_str(),
                    "http_proxy" | "https_proxy" | "all_proxy" | "no_proxy"
                )
        })
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The report line for set proxy variables (names only).
fn proxy_note(names: &[String], routes: bool) -> String {
    let names = names.join(", ");
    if routes {
        format!(
            "{names} set: doctor's own /health, board and maintainer probes connect to the daemon directly, while the shim this doctor starts, like every client's shim, connects to this daemon through the proxy; NO_PROXY naming the daemon's host would make it connect directly."
        )
    } else {
        format!(
            "{names} set: not used for this daemon (its address is this computer's own loopback, its scheme has no proxy set, or NO_PROXY names its host), so doctor's probes and the shim both connect directly."
        )
    }
}

/// Appended to a handshake recovery while the shim's rules proxy the
/// daemon URL.
const PROXY_RECOVERY: &str = " The shim connects to this daemon through the configured proxy: add the daemon's host to NO_PROXY (or unset the proxy for this client), then retry.";

/// A section whose input the native reader does not parse; the rest of
/// the report is unaffected.
fn unread(input: &str, cause: &Finding) -> String {
    format!("could not read {input}: {cause}")
}

/// Where the credential came from, which decides what the user can fix.
#[derive(Clone, Copy)]
enum Source {
    /// `PSEUDOLIFE_MCP_TOKEN_FILE` (from the shell or a registration).
    File,
    /// `PSEUDOLIFE_MCP_TOKEN` (from the shell or a registration).
    Inline,
    /// A variable that is not valid text.
    NotText,
}

/// Why the configured credential cannot be used. Its text never includes
/// the token or the token file's contents.
enum BearerProblem {
    /// The source could not be read or is configured wrongly.
    Unavailable(Source, &'static str),
    /// The configured token file exists in the configuration but the
    /// credential check refused it (`CredentialProvider::snapshot`): the
    /// reason and the file, for that reason's own fix.
    FileRefused(&'static str, std::path::PathBuf),
    /// The token is outside printable ASCII.
    Unsendable,
    /// The token file is not the one to use here: a folder above it is a
    /// link another account could change, or it is stored for another
    /// address. The line names the cause and the fix.
    Behind(String),
}

fn private_credential_reason(path: &std::path::Path) -> Option<String> {
    use crate::private_path::Cause;
    crate::private_path::check_ancestors(path).err().map(|refusal| {
        match *refusal.cause {
            Cause::LinkOwner { .. } | Cause::HolderOwner { .. } =>
                "a credential path ancestor link or its holder belongs to another account; fix: replace the link with a private folder you own",
            Cause::LinkWriter { .. } | Cause::HolderWritable { .. } =>
                "another account can replace a credential path ancestor link; fix: replace the link with a private folder you own",
            Cause::TooManyLinks =>
                "credential path link resolution exceeded its limit; fix: select the original credential file without the link chain",
            Cause::NotALink { .. } | Cause::UncheckableTarget { .. } =>
                "a credential path redirect cannot be checked; fix: select the credential file through a plain folder",
            Cause::Uninspectable { .. } =>
                "a credential path ancestor cannot be inspected; fix: let this account read its attributes and permissions",
        }.to_owned()
    })
}

impl BearerProblem {
    fn reason(&self) -> String {
        match self {
            Self::Behind(line) => line.clone(),
            other => other.fixed_reason().into(),
        }
    }
    fn fixed_reason(&self) -> &'static str {
        match self {
            Self::Behind(_) => "",
            // decode_token's refusal names a file even for an inline token.
            Self::Unavailable(Source::Inline, _) => {
                "the PSEUDOLIFE_MCP_TOKEN value is empty, longer than 4096 bytes, or contains whitespace or control characters (a space or tab from a paste counts)"
            }
            Self::Unavailable(Source::NotText, _) => {
                "PSEUDOLIFE_MCP_TOKEN or PSEUDOLIFE_MCP_TOKEN_FILE is not valid text"
            }
            Self::Unavailable(Source::File, reason) | Self::FileRefused(reason, _) => reason,
            Self::Unsendable => "the bearer token contains characters other than printable ASCII",
        }
    }
    fn board_line(&self) -> String {
        format!(
            "not checked - the credential is unusable ({})",
            self.reason()
        )
    }
    /// `source` is the report's `credential_source`: `environment` or a
    /// client registration's label.
    fn error(&self, source: &str) -> (&'static str, String) {
        if let Self::Behind(line) = self {
            return (
                "CredentialUnavailable",
                format!(
                    "doctor could not use the configured credential (source: {source}): {line} The checks that need no credential ran."
                ),
            );
        }
        let reason = self.reason();
        let registration = source != "environment";
        // The fix for a refused token file's own reason (the shim's startup
        // refusal gives the same); rerunning the installer is no general
        // fix, since its writer replaces only an owner-only file.
        if let Self::FileRefused(reason, path) = self {
            let fixed = crate::lifecycle::credential_file_fix(
                &crate::credentials::CredentialError(reason),
                path,
                cfg!(windows),
            );
            let fix = if registration {
                format!(
                    "Fix the token file that registration's env block names in PSEUDOLIFE_MCP_TOKEN_FILE: {fixed} Or point that registration's PSEUDOLIFE_MCP_TOKEN_FILE at another owner-only file that holds only the token. Then retry; setting shell variables would only make doctor pass while that client stays broken"
                )
            } else {
                format!(
                    "{fixed} Or unset PSEUDOLIFE_MCP_TOKEN_FILE and set PSEUDOLIFE_MCP_TOKEN instead (the file wins while it is set). Then retry"
                )
            };
            return (
                "CredentialUnavailable",
                format!(
                    "doctor could not use the configured credential ({reason}; source: {source}). {fix}; the checks that need no credential ran."
                ),
            );
        }
        let fix = match (self, registration) {
            (Self::Unavailable(Source::File, _), false) => {
                "Point PSEUDOLIFE_MCP_TOKEN_FILE at an owner-only file holding only the token, or unset PSEUDOLIFE_MCP_TOKEN_FILE and set PSEUDOLIFE_MCP_TOKEN instead (the file wins while it is set), then retry"
            }
            (Self::Unavailable(Source::Inline, _), false) => {
                "Set PSEUDOLIFE_MCP_TOKEN again in this shell without spaces, tabs or other invisible characters, then retry"
            }
            (Self::Unsendable, false) => {
                "Set PSEUDOLIFE_MCP_TOKEN (or the file PSEUDOLIFE_MCP_TOKEN_FILE names) again from where the token was issued (pseudolife-mcp invite on the daemon host, or the daemon's ops/.env), without extra characters, then retry"
            }
            (Self::Unavailable(Source::NotText, _), false) => {
                "Set the variable again as plain text, then retry"
            }
            (Self::Behind(_) | Self::FileRefused(..), _) => "",
            // Shell variables would only make doctor pass: the client reads
            // its own registration.
            (_, true) => {
                "Fix the credential in that registration's env block: point its PSEUDOLIFE_MCP_TOKEN_FILE at an owner-only file holding only the token, or run `pseudolife-mcp invite <name>` on the daemon host, then here `pseudolife-mcp connect <daemon URL> --client <client> --read-code`, which writes a new login for that client. Then retry; setting shell variables would only make doctor pass while that client stays broken"
            }
        };
        let (error, cause) = match self {
            Self::Unsendable => (
                "BearerUnsendable",
                format!(
                    "The configured bearer token (source: {source}) contains characters other than printable ASCII. The native shim sends such a token as UTF-8 while the daemon reads the Authorization header as Latin-1, so MCP calls can never authenticate with it (DEL and other control characters cannot be sent at all)."
                ),
            ),
            Self::Unavailable(..) | Self::Behind(_) | Self::FileRefused(..) => (
                "CredentialUnavailable",
                format!(
                    "doctor could not use the configured credential ({reason}; source: {source})."
                ),
            ),
        };
        (
            error,
            format!("{cause} {fix}; the checks that need no credential ran."),
        )
    }
}

/// `principal_activity.token_hash_prefix`: the first 8 hex of the SHA-256
/// of the token's UTF-8.
fn token_hash_prefix(token: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(token.as_bytes())
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A bearer the native shim authenticates with: printable ASCII.
/// `HeaderValue::from_str` (`lifecycle.rs` builds the shim's Authorization
/// header that way) refuses only DEL and C0 controls, so a non-ASCII token
/// is sent, as UTF-8, and the daemon decodes the header as Latin-1: it can
/// never match. Whitespace is already refused by `decode_token`.
fn sendable(token: &str) -> bool {
    token.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

/// This runtime's identity, in the fields the Python report fills from its
/// interpreter (declared substitution `doctor-runtime-identity`). Python's
/// `mcp` (its MCP SDK version) has no native counterpart and is omitted:
/// after cutover a placeholder would read as a broken install (maintainer
/// decision 2026-10-09).
/// A path this runtime cannot name (not UTF-8, or unresolvable) is
/// `unknown`; the version is always known.
fn identity(env: &Env, token: Option<&str>) -> Vec<(&'static str, String)> {
    let executable = std::env::current_exe().ok();
    let resolved = executable
        .as_deref()
        .and_then(|path| std::fs::canonicalize(path).ok());
    let interpreter = executable
        .as_deref()
        .and_then(std::path::Path::to_str)
        .map_or_else(|| "unknown".to_owned(), str::to_owned);
    let source = resolved
        .and_then(|resolved| {
            let parent = resolved.parent()?.to_str()?;
            Some(parent.strip_prefix("\\\\?\\").unwrap_or(parent).to_owned())
        })
        .unwrap_or_else(|| "unknown".to_owned());
    vec![
        ("interpreter", env.display_path(&interpreter, token)),
        ("source", env.display_path(&source, token)),
        ("pseudolife-mcp", env!("CARGO_PKG_VERSION").to_owned()),
    ]
}

fn put(report: &mut Map<String, Value>, key: &str, value: Value) {
    report.insert(key.to_owned(), value);
}

fn caps(health: Option<&Map<String, Value>>) -> Value {
    let Some(health) = health else {
        return json!("unknown (daemon unreachable)");
    };
    let wake = health
        .get("coordination")
        .and_then(Value::as_object)
        .and_then(|coordination| coordination.get("wake"))
        .and_then(Value::as_object);
    let Some(wake) = wake else {
        return json!("unknown (the daemon does not report them; update it)");
    };
    const KNOWN: [&str; 6] = [
        "per_recipient_per_hour",
        "urgent_per_sender_per_hour",
        "nightly_total",
        "fan_out_stagger_seconds",
        "active_seconds",
        "authority_per_sender_per_hour",
    ];
    let mut out = Map::new();
    for (key, value) in wake {
        if let Value::Number(number) = value
            && KNOWN.contains(&key.as_str())
        {
            let text = number.to_string();
            if pyjson::is_int_token(&text)
                && (!text.starts_with('-') || pyjson::python_int(&text) == "0")
            {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(out)
}

/// `dream_health_line(health, daemon_url)`: `unknown` with no `/health`
/// answer, `no stall reported` for any answer without a stall object (an
/// empty `{}` included, as Python's `isinstance(health, dict)` admits it).
/// A stall object's `line` (the daemon's own stall line without
/// identifiers: the cause and the fix) is shown as written; an older
/// daemon's stall, which has none, is named by its `reason` (a Python
/// daemon's `kind`) with where the cause is.
fn dreams(health: Option<&Map<String, Value>>) -> Value {
    /// The longest line doctor shows as the daemon wrote it.
    const MAX_LINE: usize = 1000;
    match health {
        None => json!("unknown"),
        Some(health) => match health.get("stall") {
            Some(Value::Object(stall)) => {
                if let Some(line) = stall.get("line").and_then(Value::as_str).filter(|line| {
                    !line.is_empty()
                        && line.chars().count() <= MAX_LINE
                        && !line.chars().any(char::is_control)
                }) {
                    return json!(line);
                }
                let reason = ["reason", "kind"]
                    .iter()
                    .find_map(|key| stall.get(*key).and_then(Value::as_str))
                    .filter(|reason| !reason.is_empty())
                    .unwrap_or("unknown");
                json!(format!(
                    "stalled ({reason}): the daemon reports a dream stall but /health sends no line for it; memory_dream(action=\"status\") shows the stall and its stall_line"
                ))
            }
            _ => json!("no stall reported"),
        },
    }
}

/// The step for a Codex plugin copy that is missing or differs from the
/// daemon's hooks, when its marketplace follows the release tag `pinned`.
/// Codex's plugin manager would only fetch that release again (#2314). The
/// clients' update moves the marketplace to the daemon's release; it is told
/// which, as [`version_recovery`] does, since a plain one follows the newest
/// and stops once the daemon runs that. Where the marketplace follows that
/// release already, the update may have nothing to move, so the reinstall is
/// named too, and where the steps end. Why the copy differs is not guessed
/// at: a changed file, a daemon built from a checkout and another client's
/// copy look alike from here. Only the user's own `config.toml` is read; when
/// another Codex layer sets the marketplace too, the update leaves it and
/// says so. `None` for any other verdict, whose own detail stands.
fn pinned_copy_advice(checked: &Value, pinned: &str, daemon_version: &str) -> Option<String> {
    const REINSTALL: &str =
        "reinstall it with Codex closed (codex plugin add pseudolife-memory@pseudolife-mcp)";
    if checked["source"] != "plugin" {
        return None;
    }
    let target = crate::setup::codex::marketplace::release_ref(daemon_version);
    let tag = target
        .as_ref()
        .map_or(String::new(), |_| format!(" --tag {daemon_version}"));
    let update = format!("run pseudolife-mcp update --clients-only{tag}");
    let found = match checked["state"].as_str()? {
        "plugin-managed" => {
            return Some(format!(
                "Codex runs the plugin's hooks but its copy is missing, and its marketplace follows release {pinned}; {update}, which installs the copy again; if it is still missing, {REINSTALL}, then inspect /hooks"
            ));
        }
        "behind" => "Codex's plugin scripts are behind the daemon's",
        "stale" => "Codex's hook definition differs from the daemon's or could not be verified",
        _ => return None,
    };
    Some(if target.as_deref() == Some(pinned) {
        format!(
            "{found}, and its marketplace already follows the daemon's release {pinned}; {update}, which checks the copy against that release and fetches it again if it is another; if the copy still differs from the daemon's, {REINSTALL}, then review /hooks. If it differs even then, the copy is that release and nothing in Codex is left to repair"
        )
    } else {
        format!(
            "{found}, and its marketplace follows release {pinned}; {update}, which moves the marketplace and its copy to the release it installs or says why it leaves them, then review /hooks"
        )
    })
}

/// `daemon_version` and `codex_hooks` from a `status: ok` health answer.
async fn health_details(
    health: &Map<String, Value>,
    hooks: clients::CodexHooks,
) -> (String, String) {
    let daemon_version = match health.get("version") {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        // A version that is not text is not one doctor can compare.
        _ => "unknown".into(),
    };
    let hooks_line = match hooks {
        clients::CodexHooks::Line(line) => line,
        clients::CodexHooks::Plugin => match health.get("hooks_digest") {
            None | Some(Value::Null) => "unknown".into(),
            Some(digest) => {
                let checked =
                    super::update::clients::check_codex_hooks(None, digest.as_str(), false);
                // Codex's own answer (hooks/list) decides approval whenever
                // Codex can be asked; see codex_hooks_doctor_fallback.
                match super::update::clients::codex_hooks_doctor_fallback(&checked) {
                    Some(fallback) => {
                        let trust = super::update::clients::runtime_hook_status().await;
                        super::update::clients::runtime_hook_line(trust, &fallback)
                    }
                    None => {
                        let state = checked["state"].as_str().unwrap_or("unknown");
                        let pinned = crate::setup::codex::marketplace::pinned_release(
                            &crate::runtime::registrations::codex_home(),
                        );
                        let advice = pinned.and_then(|pinned| {
                            pinned_copy_advice(&checked, &pinned, &daemon_version)
                        });
                        match advice
                            .as_deref()
                            .or(checked["detail"].as_str())
                            .filter(|detail| !detail.is_empty())
                        {
                            Some(detail) => format!("{state}: {detail}"),
                            None => state.to_owned(),
                        }
                    }
                }
            }
        },
    };
    (daemon_version, hooks_line)
}

fn coordination_snapshot(
    health: Option<&Map<String, Value>>,
    board_state: &str,
    wake: &Map<String, Value>,
    host: &str,
    registration: Option<&str>,
    tools_present: Option<bool>,
) -> Value {
    const REACHABLE: [&str; 9] = [
        "on",
        "unauthorized",
        "disabled",
        "authentication_required",
        "principal_not_allowed",
        "coordination_requires_postgres",
        "unsupported_capability",
        "transport_refused",
        "refused",
    ];
    let reachable = health.is_some() || REACHABLE.contains(&board_state);
    let auth = if !reachable {
        "offline"
    } else if board_state == "on" {
        "admitted"
    } else {
        board_state
    };
    let mut paths = Vec::new();
    if matches!(host, "generic" | "claude-code")
        && wake
            .get("claude_code")
            .and_then(|client| client.get("stop_hook"))
            .and_then(Value::as_str)
            == Some("on")
    {
        paths.push("Claude Code wakes via the plugin Stop hook; wake_enabled controls only the optional push path.");
    }
    if matches!(host, "generic" | "codex")
        && wake
            .get("codex")
            .and_then(|client| client.get("doorbell"))
            .and_then(Value::as_str)
            == Some("on")
    {
        paths.push("Codex wakes via the doorbell.");
    }
    let wake_state = if host == "claude-desktop" {
        "unsupported"
    } else if !paths.is_empty() {
        "configured"
    } else if host == "generic" {
        "unsupported"
    } else {
        "unavailable"
    };
    let health_ok = health.and_then(|h| h.get("status")) == Some(&json!("ok"));
    let mut next = Vec::new();
    if !reachable {
        next.push("Start the intended daemon and retry; HTTP health does not prove mail delivery.");
    } else if auth != "admitted" {
        next.push("Check the board reason and credential source; repair authentication or daemon coordination settings.");
    } else if registration == Some("principal_changed") {
        next.push("The daemon now maps this login to a different principal than the saved address was registered under (same bank); this file needs no repair: the shim registers a new address on its next start (mail sent to the old address is not carried over), or restart the session to do it now.");
    } else if matches!(
        registration,
        Some("invalid_state" | "invalid_credential" | "bank_identity_mismatch")
    ) {
        next.push("Preserve the saved instance file; verify its bank and principal and the client's credentials before explicit recovery.");
    } else if registration == Some("unsupported_capability") || tools_present == Some(false) {
        next.push("Update the daemon and shim together; this diagnostic requires coordination tools and read-only context support.");
    } else if registration != Some("authenticated") && host != "claude-desktop" {
        next.push("Start or reconnect the client, make a memory call, then use --agent-state with its private saved instance file to check registration.");
    }
    if host == "claude-desktop" {
        next.push("Claude Desktop shares its MCP process across conversations; use a supported session host for a mailbox.");
    } else if host == "generic" && paths.is_empty() {
        next.push("No host selected and no configured wake path detected; use --host claude-code or --host codex to diagnose that client's wake setup.");
    } else if wake_state == "unavailable" {
        next.push("This host has no configured idle wake path; check its stop_hook or doorbell reason above and enable that client's plugin or wake setting, or pull mail on the next turn.");
    } else {
        next.extend(paths);
        next.push("Configured wake is not delivery evidence; verify enqueue, hint/ring, receive and explicit ack in a disposable bank.");
    }
    json!({
        "daemon": if reachable { "reachable" } else { "offline" },
        "health": if health_ok { "ok" } else { "not_verified" },
        "authentication": auth,
        "registration": if host == "claude-desktop" {
            "unsupported_host"
        } else {
            registration.unwrap_or("not_checked")
        },
        "transport": {
            "coordination_tools": match tools_present {
                Some(true) => "advertised",
                Some(false) => "unsupported_capability",
                None => "not_checked",
            },
            "mailbox_pull": if registration == Some("authenticated") {
                "authenticated"
            } else {
                "not_verified"
            },
        },
        "host": host,
        "wake": {"state": wake_state, "evidence": "configuration_only"},
        "delivery": "unverified",
        "next": next,
    })
}

/// No Git Bash where a configured client needs it, then passkeys the daemon
/// refuses, fail the report; an earlier error keeps its name and recovery.
fn finalize(
    report: &mut Map<String, Value>,
    git_bash_required: bool,
    maintainer_invalid: bool,
    maintainer_recovery: Option<Value>,
) {
    if git_bash_required && report.get("git_bash") == Some(&Value::Null) {
        put(report, "ok", json!(false));
        if !report.contains_key("error") {
            put(report, "error", json!("GitBashMissing"));
            let recovery = report
                .get("git_bash_recovery")
                .cloned()
                .unwrap_or(Value::Null);
            put(report, "recovery", recovery);
        }
    }
    if maintainer_invalid {
        put(report, "ok", json!(false));
        if !report.contains_key("error") {
            put(report, "error", json!("MaintainerPasskeysInvalid"));
            put(
                report,
                "recovery",
                maintainer_recovery.unwrap_or(Value::Null),
            );
        }
    }
}

async fn diagnose(
    args: &Args,
    environment: &super::host_connection::Environment,
    connection_problem: Option<String>,
) -> (Value, bool) {
    // Everything before the first request: environment and client files.
    // A section whose input the native reader does not parse is named in
    // the report; it never ends the run.
    let proxy_names = proxy_variables();
    let mut env = Env::default();
    for (key, value) in environment.additions() {
        env.set(key, value.clone());
    }
    let mut registration_findings = Vec::new();
    let mut left_out = Vec::new();
    let (overrides, credential_source) =
        match clients::registration_credentials(&env, &mut registration_findings, &mut left_out) {
            Ok(found) => found,
            Err(error) => {
                registration_findings.push(error);
                (Vec::new(), None)
            }
        };
    let left_out = (!left_out.is_empty()).then(|| left_out.join("; "));
    let registrations_unread = (!registration_findings.is_empty()).then(|| {
        registration_findings
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ")
    });
    for (key, value) in overrides {
        env.set(&key, value);
    }
    // An invalid URL is a named error; nothing is requested.
    let url = env
        .var("PSEUDOLIFE_MCP_DAEMON_URL")
        .ok()
        .map(|value| value.unwrap_or_else(|| crate::daemon_url::DEFAULT_URL.to_owned()))
        .and_then(|value| crate::daemon_url::validate(&value).ok());
    let url = if connection_problem.is_some() {
        None
    } else {
        url
    };
    let mut problem = None;
    let provider = match (
        env.var("PSEUDOLIFE_MCP_TOKEN_FILE"),
        env.var("PSEUDOLIFE_MCP_TOKEN"),
    ) {
        (Ok(token_file), Ok(token_value)) => {
            // The file wins while it is set (`from_lookup`).
            let source = if token_file.is_some() {
                Source::File
            } else {
                Source::Inline
            };
            // Without a URL nothing is requested, so there is nothing to
            // compare a token file with.
            let made = match (&url, &token_file) {
                (None, Some(path)) => crate::credentials::CredentialProvider::new(
                    None,
                    Some(std::path::PathBuf::from(path)),
                ),
                _ => crate::credentials::CredentialProvider::from_lookup(
                    url.as_deref().unwrap_or_default(),
                    |key| match key {
                        "PSEUDOLIFE_MCP_TOKEN_FILE" => token_file.clone().map(OsString::from),
                        "PSEUDOLIFE_MCP_TOKEN" => token_value.clone().map(OsString::from),
                        _ => None,
                    },
                ),
            };
            match made {
                Ok(provider) => Some(provider),
                Err(error) => {
                    problem = Some(BearerProblem::Unavailable(source, error.0));
                    None
                }
            }
        }
        _ => {
            problem = Some(BearerProblem::Unavailable(Source::NotText, ""));
            None
        }
    };
    // A path that holds the configured inline token is never printed.
    let shown_file = |path: &std::path::Path| {
        let raw = path.to_string_lossy();
        if env.display_path(&raw, None) == raw {
            path.to_path_buf()
        } else {
            std::path::PathBuf::from("<the token file>")
        }
    };
    let elsewhere = provider
        .as_ref()
        .and_then(|provider| provider.address_refusal());
    let snapshot = match &elsewhere {
        Some(refusal) => {
            let mut refusal = refusal.clone();
            refusal.file = shown_file(&refusal.file);
            problem = Some(BearerProblem::Behind(refusal.to_string()));
            None
        }
        None => provider.as_ref().map(|provider| provider.snapshot()),
    };
    let token = match snapshot {
        Some(Ok(snapshot)) => snapshot.token().map(str::to_owned),
        // Only a file is read at snapshot time.
        Some(Err(error)) => {
            // A link above the file another account could change is named
            // with its one fix (`private_path`).
            let behind = provider
                .as_ref()
                .and_then(|provider| provider.path())
                .and_then(private_credential_reason);
            problem = Some(match (behind, provider.as_ref().and_then(|p| p.path())) {
                (Some(line), _) => BearerProblem::Behind(line),
                (None, Some(path)) => BearerProblem::FileRefused(error.0, shown_file(path)),
                (None, None) => BearerProblem::Unavailable(Source::File, error.0),
            });
            None
        }
        None => None,
    };
    if token.as_deref().is_some_and(|token| !sendable(token)) {
        problem = Some(BearerProblem::Unsendable);
    }
    // Only a configured client that runs Bash hooks makes a missing Git
    // Bash a failure (#1865).
    let git_bash_need = pyenv::WINDOWS.then(|| clients::git_bash_need(&env));
    let git_bash = git_bash_need.as_ref().map(|need| {
        clients::git_bash_report(&env, token.as_deref(), need).unwrap_or_else(|cause| {
            vec![(
                "git_bash",
                json!(unread(
                    "the Claude Code settings or PATH that locate Git Bash",
                    &cause
                )),
            )]
        })
    });
    let claude_wake = clients::claude_code_wake(&env).unwrap_or_else(|cause| {
        clients::ClaudeWake::Fixed(
            json!({"registered": unread("~/.claude.json or the Claude Code plugin list", &cause)}),
        )
    });
    let codex_wake = clients::codex_wake(&env).unwrap_or_else(|cause| {
        clients::CodexWake::Fixed(json!({"registered": unread("the Codex config.toml", &cause)}))
    });
    let hooks = clients::codex_hooks(&env).unwrap_or_else(|cause| {
        clients::CodexHooks::Line(unread("the Codex home or its config.toml", &cause))
    });
    let claude_hooks = setup::claude_hooks(&env);
    let codex_setup = setup::codex_hooks(&env, &hooks);
    let resolution = clients::path_resolution(&env, token.as_deref()).unwrap_or_else(
        |cause| json!({"on_path": unread("PATH or the launcher location", &cause)}),
    );
    let tunnel_root = clients::tunnel_root(&env).ok();
    let identity = identity(&env, token.as_deref());
    // A saved instance is read now; its context request runs after the
    // handshake, as in Python. Claude Desktop is never checked.
    let saved = match (&args.agent_state, &url) {
        (Some(path), Some(url)) if args.host != "claude-desktop" => Some(agent::read(path, url)),
        _ => None,
    };

    let short = Duration::from_secs_f64(args.timeout.min(2.0));
    // _maintainer_probe and the --agent-state check build a new provider
    // and snapshot it again (the token file is read again).
    let fresh = || -> Result<Option<String>, ()> {
        let provider = provider.as_ref().ok_or(())?;
        provider
            .snapshot()
            .map(|snapshot| snapshot.token().map(str::to_owned))
            .map_err(|_| ())
    };
    let mut report = Map::new();
    put(&mut report, "ok", json!(false));
    for (key, value) in identity {
        put(&mut report, key, json!(value));
    }
    let source = credential_source.as_deref().unwrap_or("none");
    let source_display = ["Claude Code registration (", "Codex registration ("]
        .iter()
        .find_map(|prefix| {
            source
                .strip_prefix(prefix)
                .and_then(|path| path.strip_suffix(')'))
                .map(|path| format!("{prefix}{})", env.display_path(path, token.as_deref())))
        })
        .unwrap_or_else(|| source.to_owned());
    put(&mut report, "credential_source", json!(&source_display));
    if let Some(cause) = &registrations_unread {
        put(
            &mut report,
            "registrations",
            json!(format!("could not read client registrations: {cause}")),
        );
    }
    if let Some(line) = clients::app_addresses(url.as_deref()).await {
        put(&mut report, "app_addresses", json!(line));
    }
    if let Some(line) = &left_out {
        put(&mut report, "saved_login", json!(line));
    }
    if let Some(cause) = &connection_problem {
        put(
            &mut report,
            "host_connection",
            json!(format!("could not read Codex saved connection: {cause}")),
        );
    }
    if let Some(Err(cause)) = &saved {
        put(
            &mut report,
            "agent_state",
            json!(format!("could not read --agent-state: {cause}")),
        );
    } else if matches!(saved, Some(Ok(agent::Saved::Missing))) {
        put(
            &mut report,
            "agent_state",
            json!(
                "could not read --agent-state: file not found; select the existing private registration file"
            ),
        );
    }
    // `_token_prefix` (v58): never the token, the 8 hex of its SHA-256 that
    // the daemon's `invite --list` shows when it refuses it.
    put(
        &mut report,
        "token_sha256_prefix",
        token
            .as_deref()
            .filter(|token| !token.is_empty())
            .map_or(Value::Null, |token| json!(token_hash_prefix(token))),
    );
    // Only a URL that validated can be proxied; nothing is sent otherwise.
    let proxy_routes = url.as_deref().is_some_and(crate::http_client::proxied);
    if url.is_some()
        && proxy_names
            .iter()
            .any(|name| !name.eq_ignore_ascii_case("no_proxy"))
    {
        put(
            &mut report,
            "proxy",
            json!(proxy_note(&proxy_names, proxy_routes)),
        );
    }
    let not_checked = |line: &str| {
        let mut off = Map::new();
        off.insert("state".into(), json!("not_checked"));
        off.insert("line".into(), json!(line));
        off
    };
    // Board and maintainer probes send the bearer: an unusable one is
    // never sent, and the probes are named as not checked.
    let no_connection = if connection_problem.is_some() {
        "not checked - the saved Codex connection could not be used"
    } else {
        "not checked - PSEUDOLIFE_MCP_DAEMON_URL is invalid"
    };
    let board = match (&url, &problem) {
        (None, _) => not_checked(no_connection),
        (Some(_), Some(problem)) => not_checked(&problem.board_line()),
        (Some(url), None) => probes::board(url, token.as_deref(), short)
            .await
            .unwrap_or_else(|cause| {
                not_checked(&format!(
                    "not checked - could not read board answer: {cause}"
                ))
            }),
    };
    let board_state = board
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    put(
        &mut report,
        "board",
        board.get("line").cloned().unwrap_or(Value::Null),
    );
    let maintainer = match (&url, board_state.as_str()) {
        (Some(url), "on") => match fresh() {
            Err(()) => not_checked("not checked - no usable credential or URL"),
            Ok(Some(token)) if !token.is_empty() => probes::maintainer(url, &token, short)
                .await
                .unwrap_or_else(|cause| {
                    not_checked(&format!(
                        "not checked - could not read maintainer answer: {cause}"
                    ))
                }),
            Ok(_) => {
                not_checked("not checked - no bearer token (a tokenless daemon refuses passkeys)")
            }
        },
        (None, _) => not_checked(no_connection),
        (Some(_), _) if problem.is_some() => not_checked("not checked - no usable credential"),
        (Some(_), "not_checked") => not_checked("not checked - the board answer could not be read"),
        _ => not_checked("not checked - the board is off for this token"),
    };
    let maintainer_invalid = maintainer.get("state") == Some(&json!("invalid"));
    let maintainer_recovery = maintainer.get("recovery").cloned();
    put(
        &mut report,
        "maintainer_passkeys",
        Value::Object(maintainer),
    );
    if let Some(git_bash) = &git_bash {
        for (key, value) in git_bash {
            put(&mut report, key, value.clone());
        }
    }
    // `None` for no answer; `Err` for an answer that is no daemon's health
    // report (not an object, a status that is not text, a redirect off HTTP).
    let mut health_findings = Vec::new();
    let answer = match &url {
        None => Ok(None),
        Some(url) => match probes::health(url, short, &mut health_findings).await {
            Ok(None) => Ok(None),
            Ok(Some(Value::Object(map))) => match map.get("status") {
                None | Some(Value::Null | Value::String(_)) => Ok(Some(map)),
                Some(_) => Err(Finding::new(
                    "GET /health status is not text or null; correct the daemon response schema",
                )),
            },
            Ok(Some(_)) => Err(Finding::new(
                "GET /health JSON is not an object; set PSEUDOLIFE_MCP_DAEMON_URL to the daemon origin",
            )),
            Err(cause) => Err(cause),
        },
    };
    if !health_findings.is_empty() {
        put(
            &mut report,
            "health_response",
            json!(
                health_findings
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        );
    }
    let unrecognized = answer.is_err();
    if let Err(cause) = &answer {
        put(
            &mut report,
            "health_response",
            json!(format!("could not read /health: {cause}")),
        );
    }
    let health = answer.unwrap_or(None);
    let present = health.as_ref().filter(|map| !map.is_empty());
    let status = present.map(|map| map.get("status").cloned().unwrap_or(Value::Null));
    put(
        &mut report,
        "daemon_status",
        if url.is_none() {
            json!("not_checked")
        } else if unrecognized {
            json!("unrecognized")
        } else {
            status
                .clone()
                .map(|mut value| {
                    if value != "ok" {
                        redact_report(&mut value, token.as_deref());
                    }
                    value
                })
                .unwrap_or_else(|| json!("unreachable"))
        },
    );
    let mut displayed_health = health.clone();
    if let Some(kind) = displayed_health
        .as_mut()
        .and_then(|map| map.get_mut("stall"))
        .and_then(|stall| stall.get_mut("kind"))
    {
        redact_report(kind, token.as_deref());
    }
    let mut dreams = dreams(displayed_health.as_ref());
    let mut dreams_broken = None;
    if let Some(health) = &displayed_health {
        // Asked only where an extractor is set and this login can ask.
        let said = health.get("extractor").and_then(Value::as_str);
        let check = match (&url, &problem) {
            (Some(url), None) if matches!(said, Some("configured" | "stalled")) => {
                // The daemon tries each of two endpoints twice, for up to 3
                // seconds a try.
                let limit = Duration::from_secs_f64(args.timeout);
                probes::extractor(url, token.as_deref(), limit).await
            }
            _ => None,
        };
        (dreams, dreams_broken) = setup::dreams(health, dreams, check.as_ref());
    }
    put(&mut report, "dreams", dreams);
    if let Some(health) = &displayed_health {
        let line = super::backup::job::doctor_line(health.get("last_backup"));
        put(&mut report, "backup", json!(line));
    }
    let mut tools_present = None;
    let healthy = present.filter(|_| status == Some(json!("ok")));
    if let Some(cause) = &connection_problem {
        put(&mut report, "error", json!("HostConnectionUnavailable"));
        put(&mut report, "recovery", json!(cause));
    } else if url.is_none() {
        put(&mut report, "error", json!("DaemonUrlInvalid"));
        put(
            &mut report,
            "recovery",
            json!(format!(
                "PSEUDOLIFE_MCP_DAEMON_URL is not a URL the client accepts: use an http(s) origin without credentials, a path, query, or fragment, such as {}. Correct it in this shell or in the client registration that sets it, then retry; doctor requested nothing.",
                crate::daemon_url::DEFAULT_URL
            )),
        );
    } else if let Some(problem) = &problem {
        let (error, recovery) = problem.error(if credential_source.is_some() {
            &source_display
        } else {
            "environment"
        });
        put(&mut report, "error", json!(error));
        put(&mut report, "recovery", json!(recovery));
        // The unauthenticated details still help; the handshake would only
        // fail on the same credential.
        if let Some(health) = healthy {
            let (daemon_version, hooks_line) = health_details(health, hooks).await;
            put(
                &mut report,
                "daemon_version",
                json!(display_text(&daemon_version, token.as_deref())),
            );
            put(
                &mut report,
                "codex_hooks",
                json!(setup::codex_line(&codex_setup, hooks_line)),
            );
            if let Some(line) = setup::claude_line(&claude_hooks) {
                put(&mut report, "claude_code_hooks", line);
            }
        }
    } else if unrecognized {
        put(&mut report, "error", json!("DaemonUnrecognized"));
        put(
            &mut report,
            "recovery",
            json!(
                "The daemon URL answered /health with something that is not a Pseudolife daemon's health report. Check that PSEUDOLIFE_MCP_DAEMON_URL names the Pseudolife daemon (not a proxy or another service), then retry."
            ),
        );
    } else if status != Some(json!("ok")) {
        if board_state == "unauthorized" {
            put(&mut report, "error", json!("BearerRejected"));
            put(
                &mut report,
                "recovery",
                json!(
                    "The endpoint is reachable but rejects this bearer; verify the credential source and daemon authentication configuration, then reconnect."
                ),
            );
        } else {
            put(&mut report, "error", json!("DaemonUnavailable"));
            put(
                &mut report,
                "recovery",
                json!("Start the intended daemon, then retry; doctor never starts one."),
            );
        }
    } else if let Some(health) = present
        && health.get("auth").is_some_and(truthy)
        && credential_source.is_none()
    {
        put(&mut report, "error", json!("BearerMissing"));
        let recovery = match (&left_out, &registrations_unread) {
            (Some(line), _) => format!(
                "The daemon requires bearer authentication (/health reports auth=true) and doctor has no login for it: {line}. Set PSEUDOLIFE_MCP_TOKEN_FILE=<path to a private file holding this daemon's token>, or unset PSEUDOLIFE_MCP_DAEMON_URL to check the daemon of that entry, and retry. If the entry is meant for this daemon, set PSEUDOLIFE_MCP_DAEMON_URL in it."
            ),
            (None, Some(cause)) => {
                format!("{BEARER_MISSING} Could not read client registrations: {cause}")
            }
            (None, None) => BEARER_MISSING.to_owned(),
        };
        put(&mut report, "recovery", json!(recovery));
    } else if let Some(health) = present {
        let (daemon_version, hooks_line) = health_details(health, hooks).await;
        put(
            &mut report,
            "daemon_version",
            json!(display_text(&daemon_version, token.as_deref())),
        );
        put(
            &mut report,
            "codex_hooks",
            json!(setup::codex_line(&codex_setup, hooks_line)),
        );
        if let Some(line) = setup::claude_line(&claude_hooks) {
            put(&mut report, "claude_code_hooks", line);
        }
        let proxy_hint = |text: &str| {
            if proxy_routes {
                format!("{text}{PROXY_RECOVERY}")
            } else {
                text.to_owned()
            }
        };
        // All local findings have been collected before starting the shim.
        let budget = Duration::from_secs_f64(args.timeout);
        match handshake::run(env.overlay(), budget).await {
            Ok(result) => {
                let ok = result.instructions_present
                    && result.tool_count > 0
                    && result.missing_annotations.is_empty();
                put(
                    &mut report,
                    "instructions_present",
                    json!(result.instructions_present),
                );
                put(&mut report, "tool_count", json!(result.tool_count));
                let mut annotations = json!(result.missing_annotations);
                redact_report(&mut annotations, token.as_deref());
                put(&mut report, "tools_missing_annotations", annotations);
                put(
                    &mut report,
                    "coordination_tools_present",
                    json!(result.coordination_tools),
                );
                tools_present = Some(result.coordination_tools);
                put(&mut report, "ok", json!(ok));
                if !ok {
                    put(
                        &mut report,
                        "recovery",
                        json!(proxy_hint(
                            "Check shim stderr and daemon MCP access, then compare daemon and shim versions; update the component missing instructions or annotations and reconnect."
                        )),
                    );
                }
                let installed = env!("CARGO_PKG_VERSION");
                if daemon_version != "unknown" && daemon_version != installed {
                    let daemon_version = display_text(&daemon_version, token.as_deref());
                    put(&mut report, "ok", json!(false));
                    put(&mut report, "version_mismatch", json!(true));
                    put(
                        &mut report,
                        "recovery",
                        json!(version_recovery(installed, &daemon_version)),
                    );
                }
            }
            Err(handshake::Failure::Timeout) => {
                put(&mut report, "error", json!("TimeoutError"));
                put(
                    &mut report,
                    "recovery",
                    json!(proxy_hint(
                        "Check daemon health and MCP access; if startup is slow, retry doctor with a larger --timeout budget."
                    )),
                );
            }
            Err(handshake::Failure::Group) => {
                put(&mut report, "error", json!("ExceptionGroup"));
                put(
                    &mut report,
                    "recovery",
                    json!(proxy_hint(&handshake_failed_recovery(env!(
                        "CARGO_PKG_VERSION"
                    )))),
                );
            }
        }
    }
    let enabled = health
        .as_ref()
        .and_then(|h| h.get("coordination"))
        .and_then(Value::as_object)
        .and_then(|c| c.get("enabled"))
        .and_then(Value::as_bool);
    let mut wake = Map::new();
    wake.insert("claude_code".into(), claude_wake.report(enabled));
    wake.insert("codex".into(), codex_wake.report(enabled));
    wake.insert("caps".into(), caps(health.as_ref()));
    // The snapshot comes first: its failure is `unavailable` whatever the
    // saved file holds (doctor_cli.py:650-655).
    let registration = match &saved {
        Some(_) if board_state != "on" => None,
        None => None,
        Some(saved) => Some(match (fresh(), saved) {
            (Err(()), _) => "unavailable",
            (_, Ok(agent::Saved::Missing)) => "missing_registration",
            (_, Err(_)) => "invalid_state",
            (token, Ok(agent::Saved::State(state))) => match &url {
                Some(url) => agent::probe(url, token, state, short).await,
                None => "unavailable",
            },
        }),
    };
    let mut snapshot = coordination_snapshot(
        health.as_ref(),
        &board_state,
        &wake,
        args.host,
        registration,
        tools_present,
    );
    // With an invalid URL no daemon was contacted: not "offline".
    if url.is_none() {
        snapshot["daemon"] = json!("not_checked");
        snapshot["authentication"] = json!("not_checked");
        if let Some(first) = snapshot["next"]
            .as_array_mut()
            .and_then(|next| next.first_mut())
        {
            *first = json!(
                "Correct PSEUDOLIFE_MCP_DAEMON_URL first (see recovery); doctor contacted no daemon."
            );
        }
    }
    let registered = snapshot.get("registration") == Some(&json!("authenticated"));
    put(&mut report, "wake", Value::Object(wake));
    put(&mut report, "coordination", snapshot);
    if args.agent_state.is_some() && !registered {
        put(&mut report, "ok", json!(false));
    }
    let git_bash_required = git_bash_need
        .as_ref()
        .is_some_and(clients::GitBashNeed::required);
    finalize(
        &mut report,
        git_bash_required,
        maintainer_invalid,
        maintainer_recovery,
    );
    let unfinished = super::update::interrupted::unfinished();
    setup::finalize(
        &mut report,
        unfinished,
        dreams_broken,
        &claude_hooks,
        &codex_setup,
    );
    put(&mut report, "path_resolution", resolution);
    // Where the last update's way back is written, while it still applies.
    let running = report
        .get("daemon_version")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(line) = super::update::record::way_back(running.as_deref()) {
        put(&mut report, "way_back", json!(line));
    }
    // A store the retired tunnel command left: one informational pointer
    // at its cleanup, from the directory listing alone; an absent or empty
    // directory adds nothing.
    if let Some(tunnels) = tunnel_root
        .as_deref()
        .and_then(|root| super::tunnel::leftover(std::path::Path::new(root)))
    {
        put(&mut report, "tunnels", tunnels);
    }
    // A note like that one: an app that is here without an entry is no fault.
    if let Some(line) =
        crate::runtime::registrations::antigravity_unconnected(&crate::runtime::home())
    {
        put(&mut report, "antigravity", json!(line));
    }
    let ok = report.get("ok") == Some(&json!(true));
    let mut report = Value::Object(report);
    redact_report(&mut report, None);
    (report, ok)
}

/// What doctor says when the daemon and this client run different releases.
fn version_recovery(installed: &str, daemon_version: &str) -> String {
    format!(
        "The shim is pseudolife-mcp {installed} but the daemon is {daemon_version}. Run pseudolife-mcp update --clients-only --tag {daemon_version} (the daemon's release as a new shim runtime beside the running one; no session has to close), or update the daemon with pseudolife-mcp update; then start a new session and retry."
    )
}

/// What doctor says when its own stdio shim, this executable started with
/// the daemon spawn off, cannot be started or does not finish the MCP
/// handshake. An installer rerun reuses a runtime that matches its release,
/// so the reinstall is the updater's.
fn handshake_failed_recovery(installed: &str) -> String {
    format!(
        "Check daemon health and the shim's stderr above: doctor could not start this pseudolife-mcp as a stdio shim or finish its MCP handshake. If the daemon is healthy, reinstall this client with pseudolife-mcp update --clients-only --reinstall --tag {installed}, then start a new session and retry."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(pairs: Value) -> Map<String, Value> {
        pairs.as_object().unwrap().clone()
    }

    #[test]
    fn the_version_recovery_names_only_native_steps() {
        let text = version_recovery("0.25.0", "0.25.1");
        assert_eq!(
            text,
            "The shim is pseudolife-mcp 0.25.0 but the daemon is 0.25.1. Run pseudolife-mcp update --clients-only --tag 0.25.1 (the daemon's release as a new shim runtime beside the running one; no session has to close), or update the daemon with pseudolife-mcp update; then start a new session and retry."
        );
        assert!(!text.contains("update_clients.py"), "{text}");
    }

    #[test]
    fn a_pinned_copys_advice_fits_its_marketplace_and_leaves_other_verdicts() {
        let advice = |state: &str, pinned: &str, daemon: &str| {
            let checked = json!({"state": state, "source": "plugin", "detail": "d"});
            pinned_copy_advice(&checked, pinned, daemon)
        };
        const REINSTALL: &str =
            "with Codex closed (codex plugin add pseudolife-memory@pseudolife-mcp)";
        for state in ["plugin-managed", "behind", "stale"] {
            let text = advice(state, "v0.31.0", "0.32.0").unwrap();
            assert!(text.contains("follows release v0.31.0"), "{text}");
            assert!(
                text.contains("; run pseudolife-mcp update --clients-only --tag 0.32.0, which"),
                "{text}"
            );
            // A version no release carries (none read, a build suffix) is no tag.
            for daemon in ["unknown", "0.32.0+local"] {
                let text = advice(state, "v0.31.0", daemon).unwrap();
                assert!(
                    text.contains("; run pseudolife-mcp update --clients-only, which"),
                    "{text}"
                );
            }
            // The marketplace is at the daemon's release already: the update
            // moves nothing, so the reinstall is named too.
            let text = advice(state, "v0.32.0", "0.32.0").unwrap();
            assert!(!text.contains("moves the marketplace"), "{text}");
            assert!(text.contains(REINSTALL), "{text}");
        }
        for state in ["behind", "stale"] {
            // The copy can be that release and differ all the same, from a
            // daemon built from a checkout: the steps have an end.
            let text = advice(state, "v0.32.0", "0.32.0").unwrap();
            assert!(
                text.ends_with(
                    "then review /hooks. If it differs even then, the copy is that release and nothing in Codex is left to repair"
                ),
                "{text}"
            );
            // Hooks the user installed by hand follow no marketplace.
            let manual = json!({"state": state, "source": "manual", "detail": "d"});
            assert_eq!(pinned_copy_advice(&manual, "v0.31.0", "0.32.0"), None);
        }
        for state in [
            "current",
            "needs-approval",
            "unknown",
            "failed",
            "not-configured",
        ] {
            assert_eq!(advice(state, "v0.31.0", "0.32.0"), None, "{state}");
        }
    }

    #[test]
    fn a_failed_handshake_names_no_python_interpreter() {
        let text = handshake_failed_recovery("0.25.0");
        assert!(
            text.contains("pseudolife-mcp update --clients-only --reinstall --tag 0.25.0"),
            "{text}"
        );
        assert!(
            !text.contains("pip") && !text.contains("interpreter"),
            "{text}"
        );
    }

    #[test]
    fn a_refused_token_file_is_given_its_reasons_fix_on_this_platform() {
        let path = std::path::PathBuf::from("fixture token");
        for source in ["environment", "Claude Code registration (fixture)"] {
            let problem =
                BearerProblem::FileRefused("credential file must be owner-only", path.clone());
            let (error, text) = problem.error(source);
            assert_eq!(error, "CredentialUnavailable");
            let command = if cfg!(windows) {
                "icacls 'fixture token' /inheritance:r /grant:r \"${env:USERNAME}:F\""
            } else {
                "chmod 600 'fixture token'"
            };
            assert!(text.contains(command), "{text}");
            assert!(!text.contains("re-run ops/install"), "{text}");
            assert!(
                text.contains("(credential file must be owner-only; source: "),
                "{text}"
            );
            assert!(
                text.ends_with("the checks that need no credential ran."),
                "{text}"
            );
            assert_eq!(
                text.contains("setting shell variables would only make doctor pass"),
                source != "environment",
                "{text}"
            );
        }
        // The near miss: an inline token keeps its own advice.
        let (_, inline) = BearerProblem::Unavailable(Source::Inline, "").error("environment");
        assert!(
            inline.contains("Set PSEUDOLIFE_MCP_TOKEN again in this shell"),
            "{inline}"
        );
    }

    #[test]
    fn a_token_file_behind_an_untrusted_link_is_reported_with_its_one_fix() {
        let line = "pseudolife-mcp keeps private files only behind links no other account can change, and /srv/x is a link owned by the account with uid 1001; fix: replace the link with a folder you own and move what it led to there.";
        let problem = BearerProblem::Behind(line.into());
        let (error, text) = problem.error("environment");
        assert_eq!(error, "CredentialUnavailable");
        assert!(text.contains(line), "{text}");
        assert_eq!(text.matches("fix:").count(), 1, "{text}");
        assert!(!text.contains("owner-only file"), "{text}");
        assert!(problem.board_line().contains(line));
    }

    #[test]
    fn coordination_reports_configured_wake_paths_without_claiming_delivery() {
        let health = report(json!({"status": "ok", "coordination": {"wake_enabled": false}}));
        let wake = report(json!({"claude_code": {"stop_hook": "on"}}));
        for host in ["generic", "claude-code"] {
            let snapshot = coordination_snapshot(Some(&health), "on", &wake, host, None, None);
            assert_eq!(snapshot["wake"]["state"], "configured");
            assert_eq!(snapshot["delivery"], "unverified");
            assert!(snapshot["next"].as_array().unwrap().contains(&json!(
                "Claude Code wakes via the plugin Stop hook; wake_enabled controls only the optional push path."
            )));
        }
        let codex = report(json!({"codex": {"doorbell": "on"}}));
        let snapshot = coordination_snapshot(Some(&health), "on", &codex, "generic", None, None);
        assert_eq!(snapshot["wake"]["state"], "configured");
        assert!(
            snapshot["next"]
                .as_array()
                .unwrap()
                .contains(&json!("Codex wakes via the doorbell."))
        );
        let disabled = report(json!({"claude_code": {"stop_hook": "off (plugin disabled)"}}));
        let snapshot =
            coordination_snapshot(Some(&health), "on", &disabled, "claude-code", None, None);
        assert_eq!(snapshot["wake"]["state"], "unavailable");
        assert!(
            snapshot["next"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()
                .as_str()
                .unwrap()
                .contains("no configured idle wake path")
        );
        let snapshot =
            coordination_snapshot(Some(&health), "on", &wake, "claude-desktop", None, None);
        assert_eq!(snapshot["wake"]["state"], "unsupported");
    }

    #[test]
    fn missing_git_bash_fails_and_names_itself_only_without_an_earlier_error() {
        // Unreachable through the harness on a host with Git for Windows in
        // its default directory: doctor_cli.py hard-codes those paths.
        let mut fresh = report(json!({"ok": true, "git_bash": null,
            "git_bash_recovery": "install Git", "wake": {}}));
        finalize(&mut fresh, true, false, None);
        assert_eq!(
            Value::Object(fresh),
            json!({"ok": false, "git_bash": null, "git_bash_recovery": "install Git",
                   "wake": {}, "error": "GitBashMissing", "recovery": "install Git"})
        );
        let mut earlier = report(json!({"ok": false, "error": "DaemonUnavailable",
            "recovery": "start it", "git_bash": null, "git_bash_recovery": "install Git"}));
        finalize(&mut earlier, true, true, Some(json!("fix passkeys")));
        assert_eq!(earlier["error"], json!("DaemonUnavailable"));
        assert_eq!(earlier["recovery"], json!("start it"));
        let mut passkeys = report(json!({"ok": true, "git_bash": "bash.exe"}));
        finalize(&mut passkeys, true, true, Some(json!("fix passkeys")));
        assert_eq!(
            Value::Object(passkeys),
            json!({"ok": false, "git_bash": "bash.exe", "error": "MaintainerPasskeysInvalid",
                   "recovery": "fix passkeys"})
        );
    }

    /// #1865: the report a Windows host gets with no Git Bash, from the
    /// clients configured in a throwaway home.
    fn without_git_bash(home: &clients::test_home::Home) -> Map<String, Value> {
        let need = clients::git_bash_need(&home.env());
        let mut map = report(json!({"ok": true}));
        for (key, value) in clients::git_bash_fields(None, None, false, None, &need) {
            put(&mut map, key, value);
        }
        finalize(&mut map, need.required(), false, None);
        map
    }

    #[test]
    fn a_codex_only_client_without_git_bash_is_healthy() {
        let home = clients::test_home::Home::new("codex-only");
        home.codex();
        let map = without_git_bash(&home);
        assert_eq!(map["ok"], json!(true), "{map:?}");
        assert!(!map.contains_key("error"), "{map:?}");
        assert!(!map.contains_key("git_bash_recovery"), "{map:?}");
        assert_eq!(map["git_bash"], Value::Null);
        assert!(
            map["git_bash_required"]
                .as_str()
                .unwrap()
                .starts_with("no (")
        );
    }

    #[test]
    fn claude_code_without_git_bash_still_fails_and_names_the_fix() {
        for both in [false, true] {
            let home = clients::test_home::Home::new("claude-code");
            home.claude_plugin();
            if both {
                home.codex();
            }
            let map = without_git_bash(&home);
            assert_eq!(map["ok"], json!(false), "{map:?}");
            assert_eq!(map["error"], json!("GitBashMissing"));
            assert_eq!(map["recovery"], map["git_bash_recovery"]);
            let recovery = map["recovery"].as_str().unwrap();
            assert!(
                recovery.starts_with("Claude Code")
                    && recovery.contains("install Git for Windows")
                    && recovery.contains("uninstall the Pseudolife plugin"),
                "{recovery}"
            );
            assert!(
                map["git_bash_required"]
                    .as_str()
                    .unwrap()
                    .starts_with("yes (")
            );
        }
    }

    #[test]
    fn the_dreams_line_follows_dream_health_line_and_names_a_stall() {
        let line = |health: Option<Value>| {
            let map = health.map(report);
            dreams(map.as_ref())
        };
        assert_eq!(line(None), json!("unknown"));
        assert_eq!(line(Some(json!({}))), json!("no stall reported"));
        assert_eq!(
            line(Some(json!({"status": "ok"}))),
            json!("no stall reported")
        );
        for stall in [json!(null), json!("stalled"), json!([]), json!(1)] {
            assert_eq!(
                line(Some(json!({"status": "ok", "stall": stall}))),
                json!("no stall reported")
            );
        }
        // A daemon's own stall line (cause and fix, no identifiers) is shown
        // as it wrote it.
        let said = "Pseudolife-MCP: dream primary extractor down since 2026-12-06 18:58+11:00 (served_by_fallback): the Claude Code CLI is signed out on the machine running the Pseudolife daemon, so the fallback is serving; sign it in there: run `claude auth login` (or `claude`, then `/login`); `claude auth status` confirms it.";
        assert_eq!(
            line(Some(json!({"status": "ok", "stall": {
                "reason": "served_by_fallback", "cause": "signed_out", "line": said}}))),
            json!(said)
        );
        // An older daemon sends no line: its reason is named, with where the
        // cause is.
        let older = |reason: &str| {
            json!(format!(
                "stalled ({reason}): the daemon reports a dream stall but /health sends no line for it; memory_dream(action=\"status\") shows the stall and its stall_line"
            ))
        };
        assert_eq!(
            line(Some(
                json!({"status": "ok", "stall": {"reason": "served_by_fallback"}})
            )),
            older("served_by_fallback")
        );
        assert_eq!(
            line(Some(json!({"status": "ok", "stall": {}}))),
            older("unknown")
        );
        // A Python daemon named the kind.
        assert_eq!(
            line(Some(
                json!({"status": "ok", "stall": {"kind": "signed_out"}})
            )),
            older("signed_out")
        );
        // A line that is not one printable line is not shown.
        for bad in [
            json!("two\nlines"),
            json!(""),
            json!(7),
            json!("x".repeat(2000)),
        ] {
            assert_eq!(
                line(Some(
                    json!({"status": "ok", "stall": {"reason": "extractor_error", "line": bad}})
                )),
                older("extractor_error")
            );
        }
    }

    #[test]
    fn timeouts_are_bounded_by_representable_deadlines() {
        let args = |value: &str| {
            parse(&[OsString::from("--timeout"), OsString::from(value)])
                .ok()
                .map(|args| args.timeout)
        };
        assert_eq!(args("1000000"), Some(1_000_000.0));
        assert_eq!(args("1000000.5"), Some(1_000_000.5));
        assert_eq!(args("100000000000000000000"), None);
    }
}
