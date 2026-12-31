//! The dream-stall wording: what failed, why, and the one fix, from one
//! stall record. Every surface that reports a stall renders it here, so two
//! surfaces cannot drift apart: the session-start line, the briefing,
//! `dream_status`' `stall_line`, the board notice, and (without the
//! identifiers) `/health`'s `stall.line`, which doctor prints.
//!
//! The record's `cause` is set where the failure was classified (the
//! extract call or the primary probe, `extractor.rs`), so the wording never
//! guesses from `last_error`'s text; a record without one falls back to its
//! `reason` and says what it does not know.
//!
//! No line here quotes the upstream's own words: each is pushed into an
//! agent's context or a maintainer's mail, so it carries only the daemon's
//! wording and fields the daemon produced or validated. The upstream's
//! scrubbed first line stays in the record as `upstream_said`, which only
//! pulled surfaces (`dream_status`' `stall` and `last_stall`) show.

use serde_json::{Map, Value};

/// `DAEMON_MACHINE` (`memory/dream.py`).
pub(crate) const DAEMON_MACHINE: &str = "the machine running the Pseudolife daemon";

/// The causes a stall record names, set where the failure is classified.
pub(crate) mod cause {
    /// A CLI shim's `/health` answered `login_required` (naming its
    /// provider, or not).
    pub const SIGNED_OUT: &str = "signed_out";
    /// The extract call got HTTP 401/403 or sign-in words in the answer, or
    /// the primary probe got 401/403 for the key it sent.
    pub const AUTH_REFUSED: &str = "auth_refused";
    pub const CONNECTION_REFUSED: &str = "connection_refused";
    pub const TIMEOUT: &str = "timeout";
    /// The endpoint's host name does not resolve from the daemon.
    pub const UNRESOLVED: &str = "unresolved";
    /// Any other transport failure.
    pub const UNREACHABLE: &str = "unreachable";
    /// A 404 or 400 whose body names the model the call asked for.
    pub const MODEL_NOT_SERVED: &str = "model_not_served";
    /// OpenAI refused the Codex CLI behind a shim the model a call named.
    pub const CODEX_REFUSED_MODEL: &str = "codex_refused_model";
    /// The same for the shim's own model, which its `/health` tests and the
    /// model set for the calls does not change.
    pub const CODEX_REFUSED_SHIM_MODEL: &str = "codex_refused_shim_model";
    /// A CLI shim's `/health` answered `cli_error`.
    pub const CLI_ERROR: &str = "cli_error";
    /// Any other non-2xx answer.
    pub const HTTP_ERROR: &str = "http_error";
    /// The endpoint's answer was not a chat-completion reply.
    pub const BAD_REPLY: &str = "bad_reply";
    /// The reply arrived, and the model's content was not the JSON the
    /// dream asked for.
    pub const BAD_OUTPUT: &str = "bad_output";
    /// The endpoint the extractor mode uses has no address in the settings.
    pub const MISSING_URL: &str = "missing_url";
    /// It has an address and no model name.
    pub const MISSING_MODEL: &str = "missing_model";
    /// The primary probe got 401/403 for a GET that carried no key: none is
    /// set, or the check was redirected (and made again without the key).
    pub const PROBE_REFUSED: &str = "probe_refused";
    /// The overdue rule: no dream succeeded while memories waited, and no
    /// pass recorded why.
    pub const OVERDUE: &str = "overdue";
    /// A failure the daemon does not classify.
    pub const UNKNOWN: &str = "unknown";

    /// Every cause above, for the tests that must cover each one.
    #[cfg(test)]
    pub const ALL: [&str; 18] = [
        SIGNED_OUT,
        AUTH_REFUSED,
        CONNECTION_REFUSED,
        TIMEOUT,
        UNRESOLVED,
        UNREACHABLE,
        MODEL_NOT_SERVED,
        CODEX_REFUSED_MODEL,
        CODEX_REFUSED_SHIM_MODEL,
        CLI_ERROR,
        HTTP_ERROR,
        BAD_REPLY,
        BAD_OUTPUT,
        MISSING_URL,
        MISSING_MODEL,
        PROBE_REFUSED,
        OVERDUE,
        UNKNOWN,
    ];
}

/// The settings of the endpoint a record is about: the primary's, or the
/// fallback's when `extractor_mode` is `fallback` and only it is dialled.
/// The env owns the URL and model unless the Console's Extractor panel was
/// switched to `config`; a key is read from the env, else from the
/// daemon's config file (`build_extractor_with`), and the panel has none.
struct Settings {
    subject: &'static str,
    url: &'static str,
    key: &'static str,
    model: &'static str,
}

const PRIMARY_SETTINGS: Settings = Settings {
    subject: "the extractor",
    url: "`PSEUDOLIFE_DREAM_BASE_URL`, or the Console's Extractor panel when its settings source is `config`",
    key: "`PSEUDOLIFE_DREAM_API_KEY` (or `memory.dream.extractor_api_key` in the daemon's config file)",
    model: "the Console's Dreamer card",
};

const FALLBACK_SETTINGS: Settings = Settings {
    subject: "the fallback extractor",
    url: "`PSEUDOLIFE_DREAM_FALLBACK_BASE_URL`, or the Console's Extractor panel when its settings source is `config`",
    key: "`PSEUDOLIFE_DREAM_FALLBACK_API_KEY` (or `memory.dream.fallback_api_key` in the daemon's config file)",
    model: "`PSEUDOLIFE_DREAM_FALLBACK_MODEL`, or the Console's Extractor panel when its settings source is `config`",
};

/// Where the extractor mode is set.
const MODE_SETTING: &str = "`PSEUDOLIFE_DREAM_EXTRACTOR_MODE`, or the Console's Extractor panel when its settings source is `config`";

/// The `/health` status tokens the daemon knows; any other token a probe
/// read stays in the record and off the pushed lines.
const KNOWN_STATUS_TOKENS: [&str; 2] = ["login_required", "cli_error"];

/// The record's endpoint role, set when the record is about the fallback.
pub(crate) const ENDPOINT_ROLE: &str = "endpoint_role";

/// The quoted upstream line's length cap, in characters.
const DETAIL_CHARS: usize = 120;

/// The stall record's field for the upstream's own first line, scrubbed and
/// cut: its words, not the daemon's, so it is named for who said it. Only
/// pulled surfaces show it (`dream_status`' `stall` and `last_stall`).
pub(crate) const UPSTREAM_SAID: &str = "upstream_said";

/// `_stall_reason`: a known reason, else `extractor_error`.
pub(crate) fn stall_reason(record: &Map<String, Value>) -> String {
    let reason = match record.get("reason") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    match reason.as_str() {
        "login_expired" | "extractor_unreachable" | "extractor_error" | "served_by_fallback" => {
            reason
        }
        _ => "extractor_error".into(),
    }
}

/// Who reads the text. `/health` is unauthenticated, so its reader gets the
/// cause and the fix but no URL, OS user, host, upstream text or error.
#[derive(Clone, Copy, PartialEq)]
enum Audience {
    Private,
    Public,
}

fn text<'a>(record: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    record
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// The record's cause, or the one its reason implies when it has none.
fn cause_of(record: &Map<String, Value>, reason: &str) -> String {
    if let Some(c) = text(record, "cause") {
        return c.to_string();
    }
    if matches!(text(record, "provider"), Some("claude" | "codex"))
        && matches!(reason, "login_expired" | "served_by_fallback")
    {
        return cause::SIGNED_OUT.into();
    }
    match reason {
        "login_expired" => cause::AUTH_REFUSED,
        "extractor_unreachable" => cause::UNREACHABLE,
        _ => cause::UNKNOWN,
    }
    .into()
}

/// The label in the line's parentheses: the reason, except for the overdue
/// rule, whose reason was never observed.
fn label(record: &Map<String, Value>) -> String {
    let reason = stall_reason(record);
    if cause_of(record, &reason) == cause::OVERDUE {
        "overdue".into()
    } else {
        reason
    }
}

/// The signed-out CLI, where it runs, as which OS user, and the commands.
fn signed_out(
    record: &Map<String, Value>,
    serving: &str,
    where_: Option<&str>,
    audience: Audience,
) -> Option<String> {
    let (name, sign_in) = match text(record, "provider")? {
        "claude" => (
            "Claude Code",
            "run `claude auth login` (or `claude`, then `/login`); `claude auth status` confirms it",
        ),
        "codex" => ("Codex", "run `codex login`"),
        _ => return None,
    };
    let as_user = match (audience, text(record, "shim_user")) {
        (Audience::Private, Some(u)) => format!(" as {u}"),
        _ => String::new(),
    };
    // The sign-in lives where the shim runs: a shim on another machine is
    // named by its own host, whatever `where_` says of the daemon.
    let remote = text(record, "shim_host").is_some()
        || record.get("shim_remote") == Some(&Value::Bool(true));
    let place = match (audience, text(record, "shim_host")) {
        (Audience::Private, Some(host)) => format!("the machine running the CLI shim ({host})"),
        (Audience::Public, _) if remote => "the machine running the CLI shim".to_string(),
        _ if remote => "the machine running the CLI shim, not the daemon's".to_string(),
        _ => match audience {
            Audience::Private => where_.filter(|w| !w.is_empty()).unwrap_or(DAEMON_MACHINE),
            Audience::Public => DAEMON_MACHINE,
        }
        .to_string(),
    };
    Some(format!(
        "the {name} CLI is signed out on {place}{serving}; sign it in there{as_user}: {sign_in}"
    ))
}

/// `last_error` as a pushed line may print it: the classifier's fixed
/// shapes, with a probe's status token only when the daemon knows it
/// (`/health HTTP 503 (login_required)`), else the HTTP status alone.
fn pushed_error(error: &str) -> String {
    static TOKEN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"HTTP (\d{3}) \(([^)]*)\)").expect("status token pattern")
    });
    TOKEN
        .replace_all(error, |c: &regex::Captures| {
            if KNOWN_STATUS_TOKENS.contains(&&c[2]) {
                c[0].to_string()
            } else {
                format!("HTTP {}", &c[1])
            }
        })
        .into_owned()
}

/// The extensions of a model file a server is asked for by its path.
const MODEL_FILE_EXTENSIONS: [&str; 3] = [".gguf", ".bin", ".safetensors"];

/// A model id a pushed line may name: not a file path (a llama.cpp server
/// is asked for a model by its file path), which starts with a slash, a
/// tilde, `./`, `../`, a drive letter or a `file:` scheme, holds a
/// backslash, or ends in a model file's extension; an `org/model` id
/// prints.
pub(super) fn nameable_model(model: &str) -> bool {
    let b = model.as_bytes();
    let lower = model.to_ascii_lowercase();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    !(model.starts_with(['/', '~'])
        || model.starts_with("./")
        || model.starts_with("../")
        || model.contains('\\')
        || lower.starts_with("file:")
        || MODEL_FILE_EXTENSIONS.iter().any(|e| lower.ends_with(e))
        || drive)
}

/// Where the upstream's own words are, when the record kept them: the
/// line never quotes them, since a pushed line reaches an agent's context
/// and an upstream message is text nobody vetted.
fn upstream_words(record: &Map<String, Value>) -> &'static str {
    if text(record, UPSTREAM_SAID).is_some() {
        "; `memory_dream(action=\"status\")` shows its answer's first line as `upstream_said`"
    } else {
        ""
    }
}

/// What the line says after the colon: the cause the record holds, the
/// endpoint the daemon tried, and the one fix. Every word is the daemon's,
/// or a field the daemon produced or validated (the cause, the HTTP status,
/// the scrubbed URL, the provider, the OS user, the shim's host, the model
/// it asked for); the upstream's own message never appears here.
fn cause_and_fix(record: &Map<String, Value>, where_: Option<&str>, audience: Audience) -> String {
    let reason = stall_reason(record);
    let cause = cause_of(record, &reason);
    let fallback = reason == "served_by_fallback";
    let serving = if fallback {
        ", so the fallback is serving"
    } else {
        ""
    };
    let private = audience == Audience::Private;
    let set = if text(record, ENDPOINT_ROLE) == Some("fallback") {
        &FALLBACK_SETTINGS
    } else {
        &PRIMARY_SETTINGS
    };
    let subject = if fallback {
        "the primary extractor"
    } else {
        set.subject
    };
    let (url_setting, key_setting, model_setting) = (set.url, set.key, set.model);
    let at = match text(record, "endpoint") {
        Some(url) if private => format!(" at {url}"),
        _ => String::new(),
    };
    let s = format!("{subject}{at}");
    // The fixed-shape error the classifier wrote ("HTTP 502", "timed out"),
    // without the probe's "primary " prefix the subject already says.
    let err = text(record, "last_error")
        .map(|e| e.strip_prefix("primary ").unwrap_or(e))
        .filter(|_| private)
        .map(|e| format!(" ({})", pushed_error(e)))
        .unwrap_or_default();
    let said = if private { upstream_words(record) } else { "" };
    let keyed_model = record.get("keyed_model") == Some(&Value::Bool(true));
    let advice = match cause.as_str() {
        cause::SIGNED_OUT => match signed_out(record, serving, where_, audience) {
            Some(t) => t,
            None => format!(
                "{s} reports a signed-out CLI{serving}; sign in the CLI the shim runs, on the machine running it"
            ),
        },
        cause::AUTH_REFUSED => {
            // From the primary's health check, not an extract call: some
            // servers take a key for the model and refuse it on /health.
            let checked = fallback
                || text(record, "last_error").is_some_and(|e| e.starts_with("primary /"));
            let or_skip = if checked {
                format!(
                    "; if that key is right and only the health check refuses it, set the extractor mode to `primary` ({MODE_SETTING}) and recreate the daemon, so dreams go to it without a check first"
                )
            } else {
                String::new()
            };
            format!(
                "{s} refused the daemon's credentials{err}{serving}; sign in the CLI it runs, or set the API key it expects in {key_setting} and recreate the daemon{or_skip}{said}"
            )
        }
        cause::PROBE_REFUSED => format!(
            "{s} refused the daemon's health check{err}, which carried no API key{serving}; set the key it expects in {key_setting} and recreate the daemon; if one is set already, the server redirected the check, which is then made again without the key: if it redirects every request, set its base URL to the API address on the server it redirects to, keeping the path and not `/health` ({url_setting}), for example `http://host/v1` becomes `https://host/v1`; if it redirects nothing but the health check, set the extractor mode to `primary` ({MODE_SETTING}) instead, so dreams go to it without a check first; then recreate the daemon"
        ),
        cause::CONNECTION_REFUSED => format!(
            "{s} refused the connection (nothing listens there){serving}; start it, or point its URL at where it listens ({url_setting})"
        ),
        cause::TIMEOUT => format!(
            "{s} did not answer in time{serving}; check that it is running and not stuck (its log shows what it is doing)"
        ),
        cause::UNRESOLVED => format!(
            "{s} has a host name that does not resolve from the daemon{serving}; if the host is a container, start it (its name resolves only while it runs), otherwise fix the host in its URL ({url_setting})"
        ),
        cause::UNREACHABLE => format!(
            "{s} could not be reached{err}{serving}; check that it is running and reachable from the daemon"
        ),
        cause::MODEL_NOT_SERVED => {
            // A model id can be a file path (llama.cpp): never on `/health`,
            // and on the private lines only when it is not one.
            let model = match text(record, "model").filter(|_| private) {
                Some(m) if nameable_model(m) => format!("the model {m}"),
                Some(_) => "the configured model".to_string(),
                None => "the model".to_string(),
            };
            let available = if keyed_model {
                "one available with this API key"
            } else {
                "one its /models lists"
            };
            format!(
                "{s} does not serve {model}{serving}; set its model to {available} ({model_setting})"
            )
        }
        cause::CODEX_REFUSED_MODEL => format!(
            "OpenAI refused the Codex CLI behind {s} the model{serving}; update the Codex CLI on the machine running the shim, as an older one is refused newer models, or if it is current set a model the ChatGPT plan has ({model_setting}){said}"
        ),
        cause::CODEX_REFUSED_SHIM_MODEL => format!(
            "OpenAI refused the Codex CLI behind {s} the model the shim itself is set to, so its health check fails{serving}; update the Codex CLI on the machine running the shim, as an older one is refused newer models, or if it is current set the shim to a model the ChatGPT plan has (rerun the installer with that `--model`, or start a shim of your own with it){said}"
        ),
        cause::CLI_ERROR => format!(
            "the CLI behind {s} returned an error the daemon could not classify{serving}; the CLI shim's log, on the machine running it, has the error{said}"
        ),
        cause::HTTP_ERROR => format!(
            "{s} answers with an error{err}{serving}; its log has the cause{said}"
        ),
        cause::BAD_REPLY => format!(
            "{s} sent an answer that is not a chat-completion reply{err}{serving}; check that its URL is an OpenAI-compatible /v1 endpoint ({url_setting})"
        ),
        cause::BAD_OUTPUT => format!(
            "the model behind {s} answered, but not with the JSON a dream asks for{err}{serving}; use a model that follows JSON instructions ({model_setting}), and the daemon's log has the error"
        ),
        cause::MISSING_URL => format!("{s} has no address{serving}; set it ({url_setting})"),
        cause::MISSING_MODEL => {
            format!("{s} has an address but no model name{serving}; set one ({model_setting})")
        }
        cause::OVERDUE => "no dream has succeeded for 3 sweep intervals while memories were waiting, and no pass recorded a cause, so the cause is unknown; `memory_dream(action=\"status\")` shows whether the extractor answers, and the daemon's log has each pass".to_string(),
        _ => format!(
            "{s} failed{err}, a failure the daemon does not classify{serving}; `memory_dream(action=\"status\")` shows whether it answers, and the daemon's log has the rest{}",
            if said.is_empty() { "" } else { " (the status shows its answer's first line as `upstream_said`)" }
        ),
    };
    // A gateway may route keyed calls elsewhere. Never turn an unkeyed
    // model list into a claim about the server that answered.
    let probe = matches!(
        cause.as_str(),
        cause::CLI_ERROR | cause::CODEX_REFUSED_SHIM_MODEL
    );
    if keyed_model
        && (probe
            || matches!(
                cause.as_str(),
                cause::HTTP_ERROR | cause::CODEX_REFUSED_MODEL | cause::MODEL_NOT_SERVED
            ))
    {
        let launch = if probe {
            " and as the shim's launch model, which its health check tests"
        } else {
            ""
        };
        return format!(
            "{advice}. With {key_setting} set, the daemon cannot recognise an older Codex shim. If you use one, set the successor in {model_setting}{launch} (gpt-6.1-terra for gpt-5.6-terra, gpt-6.2-sol for gpt-5.6-sol)"
        );
    }
    advice
}

fn retry_line(record: &Map<String, Value>, minute: impl Fn(f64) -> String) -> String {
    match record.get("retry_at").and_then(Value::as_f64) {
        Some(at) => format!(
            " The memories are still waiting. The next automatic attempt can start from {}.",
            minute(at)
        ),
        None => String::new(),
    }
}

fn line_with(
    stall: Option<&Map<String, Value>>,
    where_: Option<&str>,
    audience: Audience,
    minute: impl Fn(f64) -> String,
) -> String {
    let Some(stall) = stall.filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let Some(since) = stall.get("since").and_then(Value::as_f64) else {
        return String::new();
    };
    let since = minute(since);
    if since.is_empty() {
        return String::new();
    }
    let head = if stall_reason(stall) == "served_by_fallback" {
        "dream primary extractor down"
    } else {
        "dreams stalled"
    };
    format!(
        "Pseudolife-MCP: {head} since {since} ({}): {}.{}",
        label(stall),
        cause_and_fix(stall, where_, audience),
        retry_line(stall, minute)
    )
}

/// `dream_stall_line(stall, where)`: the one line the session start, the
/// briefing and `dream_status`' `stall_line` show while dreams are stalled
/// (or the fallback is serving), else `""`.
pub(crate) fn stall_line(stall: Option<&Map<String, Value>>, where_: Option<&str>) -> String {
    stall_line_with(stall, where_, super::run::local_minute)
}

pub(crate) fn stall_line_with(
    stall: Option<&Map<String, Value>>,
    where_: Option<&str>,
    minute: impl Fn(f64) -> String,
) -> String {
    line_with(stall, where_, Audience::Private, minute)
}

/// The cause and the fix of a failed check, for the bearer who asked for it
/// (`extractor::check`): the stall wording with no stall behind it.
pub(crate) fn check_line(record: &Map<String, Value>) -> String {
    cause_and_fix(record, None, Audience::Private)
}

/// `dream_status`' `stall_line` where the settings name no usable extractor
/// and no dream met that yet: memories wait, and nothing failed.
pub(crate) fn waiting_line(missing: &str) -> String {
    format!("Pseudolife-MCP: new memories wait to be read: {missing}.")
}

/// The same line for `/health`'s unauthenticated reader: the cause and the
/// fix, without the URL, OS user, host, upstream text or error.
pub(crate) fn public_stall_line(stall: Option<&Map<String, Value>>) -> String {
    public_stall_line_with(stall, super::run::local_minute)
}

pub(crate) fn public_stall_line_with(
    stall: Option<&Map<String, Value>>,
    minute: impl Fn(f64) -> String,
) -> String {
    line_with(stall, None, Audience::Public, minute)
}

/// `dream_stall_notice_text(kind, record)`: the board notice.
pub(crate) fn stall_notice_text(kind: &str, record: &Map<String, Value>) -> String {
    stall_notice_text_with(kind, record, super::run::local_minute)
}

pub(crate) fn stall_notice_text_with(
    kind: &str,
    record: &Map<String, Value>,
    minute: impl Fn(f64) -> String,
) -> String {
    let reason = stall_reason(record);
    let ts = |k: &str| record.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let since = minute(ts("since"));
    if kind == "clear" {
        let at = minute(ts("recovered_at"));
        // A healthy probe closed it: the endpoint answers, but no dream has
        // shown that extraction works again.
        if record.get("recovered_by").and_then(Value::as_str)
            == Some(super::run::RECOVERED_BY_PROBE)
        {
            let who = if reason == "served_by_fallback" {
                "The primary dream extractor"
            } else {
                "The dream extractor"
            };
            return format!(
                "{who} answers its health check again at {at} (was {reason} since {since}); no dream has run on it yet."
            );
        }
        if record.get("recovered_by").and_then(Value::as_str)
            == Some(super::run::RECOVERED_BY_SETTINGS)
        {
            return format!(
                "The dream settings changed at {at}, which ended the stall over a missing one (since {since}); no dream has run with them yet."
            );
        }
        return format!("Dream extraction recovered at {at} (was {reason} since {since}).");
    }
    let head = if reason == "served_by_fallback" {
        "degraded"
    } else {
        "stalled"
    };
    let remedy = cause_and_fix(record, None, Audience::Private);
    let mut chars = remedy.chars();
    let first = chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_default();
    format!(
        "Dream extraction {head} since {since}: {}. {first}{}.{}",
        label(record),
        chars.as_str(),
        retry_line(record, minute)
    )
}

// ---------------------------------------------------------------------------
// What the record may quote
// ---------------------------------------------------------------------------

/// A URL as the line may show it: scheme, host, port and path, without
/// userinfo, query or fragment (either can carry a key).
pub(crate) fn safe_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = parsed.path().trim_end_matches('/');
    Some(format!("{}://{host}{port}{path}", parsed.scheme()))
}

/// A part of a word shaped like a token: a known key prefix, or a long run
/// of key-like characters with letters and digits mixed in.
fn secret_word(word: &str) -> bool {
    let w = word.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let lower = w.to_ascii_lowercase();
    if ["sk-", "sk_", "ghp_", "gho_", "ghs_", "xox", "eyj", "aiza"]
        .iter()
        .any(|p| lower.starts_with(p))
        && w.len() >= 12
    {
        return true;
    }
    let keyish = w
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '='));
    keyish
        && w.len() >= 24
        && w.chars().any(|c| c.is_ascii_digit())
        && w.chars().any(|c| c.is_ascii_alphabetic())
}

/// The shortest daemon key the line is searched for: a placeholder key such
/// as `EMPTY` must not blank ordinary words.
pub(crate) const MIN_KEY_CHARS: usize = 8;

/// The words a credential's name ends in.
const CREDENTIAL_WORDS: [&str; 9] = [
    "key",
    "token",
    "secret",
    "password",
    "passwd",
    "auth",
    "authorization",
    "credential",
    "credentials",
];

/// A name (a run of letters, digits, `_`, `-` and `.`) that names a
/// credential: a credential word, or one after `_`, `-` or `.`
/// (`access_token`, `x-api-key`), at a camelCase boundary read from the
/// original bytes (`apiKey`, `refreshToken`), after an acronym of two
/// capitals or more (`APIToken`, `IDToken`, `DBPassword`), or a
/// run-together `apikey` / `accesstoken`. A name in capitals only, as an
/// environment variable is written (`PGPASSWORD`), names one when it ends
/// in a credential word other than `key` and `auth`, which ordinary
/// capitalised words end in. `max_tokens`, `maxTokens`, `monkey`, `MONKEY`,
/// `OAuth` and `NOAUTH` are not one.
fn credential_key(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "apikey" | "accesstoken" | "authtoken" | "secretkey"
    ) {
        return true;
    }
    let b = name.as_bytes();
    let capitals_only =
        b.iter().any(u8::is_ascii_uppercase) && !b.iter().any(u8::is_ascii_lowercase);
    CREDENTIAL_WORDS.iter().any(|cw| {
        lower.strip_suffix(cw).is_some_and(|head| {
            let at = head.len();
            head.is_empty()
                || head.ends_with(['_', '-', '.'])
                || (b[at].is_ascii_uppercase()
                    && (b[at - 1].is_ascii_lowercase() || b[at - 1].is_ascii_digit()))
                || (at >= 2
                    && b[at].is_ascii_uppercase()
                    && b[at + 1].is_ascii_lowercase()
                    && b[at - 1].is_ascii_uppercase()
                    && b[at - 2].is_ascii_uppercase())
                || (capitals_only && !matches!(*cw, "key" | "auth"))
        })
    })
}

/// A byte of a name `credential_key` reads.
fn name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')
}

/// The line with everything after the first credential pair's separator
/// redacted: a credential name, an optional closing quote, an optional
/// closing bracket (`user[password]=<v>`), then `:` or `=` (spaced or not)
/// and a value. The pair can sit anywhere, inside JSON
/// (`{"model":"m","api_key":"<v>"}`) or a query (`x?a=1&api_key=<v>`), and
/// every later pair goes with it; a name with no separator (`api_key is
/// missing`) or no value after it (`missing token:`) is kept.
fn redact_pairs(s: &str) -> String {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !name_byte(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && name_byte(b[i]) {
            i += 1;
        }
        if !credential_key(&s[start..i]) {
            continue;
        }
        let mut j = i;
        if j < b.len() && matches!(b[j], b'"' | b'\'' | b'`') {
            j += 1;
        }
        if j < b.len() && b[j] == b']' {
            j += 1;
        }
        while j < b.len() && b[j] == b' ' {
            j += 1;
        }
        if j < b.len() && matches!(b[j], b':' | b'=') {
            let mut k = j + 1;
            while k < b.len() && b[k] == b' ' {
                k += 1;
            }
            if k < b.len() {
                return format!("{}<redacted>", &s[..k]);
            }
        }
    }
    s.to_string()
}

/// JSON and query punctuation a word is split on before its parts are
/// checked for a token shape or an auth scheme.
fn split_char(c: char) -> bool {
    matches!(
        c,
        '"' | '\''
            | '`'
            | '{'
            | '}'
            | '['
            | ']'
            | '('
            | ')'
            | ','
            | ';'
            | '&'
            | '?'
            | '='
            | ':'
            | '<'
            | '>'
    )
}

/// What the word after a scrubbed word is.
#[derive(Clone, Copy, PartialEq)]
enum Next {
    /// An ordinary word.
    Word,
    /// The value of the auth scheme the word ended on (`'Bearer <v>'`).
    Value,
    /// The value of a scheme written in lowercase, unless it is a plain
    /// lowercase word, as in prose (`Missing bearer or basic
    /// authentication in header`).
    ValueUnlessProse,
}

/// A word of letters `a` to `z` only.
fn prose_word(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|c| c.is_ascii_lowercase())
}

/// A word's parts: token-shaped ones redacted, and anything after a
/// `Bearer` or `Basic` part redacted. When the word ends on the scheme,
/// the next word is its value (`'Bearer <v>'`), unless the scheme is in
/// lowercase and the next word is plain prose.
fn scrub_parts(word: &str, out: &mut String) -> Next {
    let mut rest = word;
    while !rest.is_empty() {
        let cut = rest.find(split_char).unwrap_or(rest.len());
        let (part, after) = rest.split_at(cut);
        if part.is_empty() {
            let c = after.chars().next().map_or(0, char::len_utf8);
            out.push_str(&after[..c]);
            rest = &after[c..];
            continue;
        }
        if part.eq_ignore_ascii_case("bearer") || part.eq_ignore_ascii_case("basic") {
            out.push_str(part);
            let value = after.find(|c: char| c.is_alphanumeric());
            match value {
                Some(at) => {
                    out.push_str(&after[..at]);
                    out.push_str("<redacted>");
                    return Next::Word;
                }
                None => {
                    out.push_str(after);
                    return if prose_word(part) {
                        Next::ValueUnlessProse
                    } else {
                        Next::Value
                    };
                }
            }
        }
        if secret_word(part) {
            out.push_str("<redacted>");
        } else {
            out.push_str(part);
        }
        rest = after;
    }
    Next::Word
}

/// Format characters that reorder, hide or split text (bidi controls,
/// zero-width characters, the soft hyphen, the Unicode tag block), dropped
/// from a quoted line.
fn format_char(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}'
        | '\u{FEFF}' | '\u{E0000}'..='\u{E007F}')
}

/// `user@host`, with or without a dot in the host.
fn email_word(word: &str) -> bool {
    word.split_once('@').is_some_and(|(user, host)| {
        user.chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric())
            && host
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
    })
}

/// `/login`, `/models`: one name after a slash, as a slash command or an
/// endpoint is written, not a path that can hold a user's name.
fn command_word(word: &str) -> bool {
    let w = word.trim_end_matches(['.', ',', ';', ':', ')', ']', '}', '\'', '"', '`', '!', '?']);
    w.strip_prefix('/').is_some_and(|name| {
        name.bytes().next().is_some_and(|c| c.is_ascii_alphabetic())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    })
}

fn path_word(word: &str) -> bool {
    let w = word.trim_start_matches(['(', '[', '{', '\'', '"', '<']);
    if command_word(w) {
        return false;
    }
    w.starts_with('/')
        || w.starts_with('~')
        || w.starts_with("\\\\")
        || (w.len() >= 3
            && w.as_bytes()[0].is_ascii_alphabetic()
            && w.as_bytes()[1] == b':'
            && matches!(w.as_bytes()[2], b'\\' | b'/'))
        || (w.contains('/') && !w.contains("://") && w.matches('/').count() >= 2)
        || w.contains('\\')
}

/// [`safe_detail_with`] without daemon keys, for tests of the other passes.
#[cfg(test)]
pub(crate) fn safe_detail(raw: &str) -> Option<String> {
    safe_detail_with(raw, &[])
}

/// Whether `text` holds one of the daemon's `keys`, by the length rule
/// [`safe_detail_with`] redacts with.
pub(crate) fn carries_key(text: &str, keys: &[String]) -> bool {
    keys.iter()
        .map(|k| k.trim())
        .any(|k| k.chars().count() >= MIN_KEY_CHARS && text.contains(k))
}

/// The first line of an upstream answer as the record may keep it
/// (`upstream_said`), or `None` when nothing is left. In order:
///
/// 1. Format characters are dropped, the first non-empty line is taken,
///    and control characters and the line and paragraph separators become
///    spaces.
/// 2. **The daemon's own keys:** each of `keys` (the extractor keys it
///    sends, trimmed of surrounding whitespace, [`MIN_KEY_CHARS`] or
///    longer) is redacted wherever it appears, inside a longer word too.
/// 3. URLs become `scheme://host` (no userinfo, path or query), paths
///    `<path>` (not one name after a slash, such as `/login`) and
///    `user@host` words `<redacted>`.
/// 4. **Shapes:** each word is split on JSON and query punctuation; a
///    token-shaped part is redacted, and so is the value after a `Bearer`
///    or `Basic` part (the rest of its word, or the next word, unless the
///    scheme is in lowercase and the next word is plain lowercase prose).
/// 5. **Every attached pair:** from the first `name:value` or `name=value`
///    whose name is a credential name (`api_key`, `"apiKey"`, `APIToken`,
///    `PGPASSWORD`, `user[password]`, `token =`), the rest of the line is
///    redacted.
/// 6. The line is cut to `DETAIL_CHARS` characters plus an ellipsis.
///
/// Those are its guarantees. A value with no separator before it (`password
/// hunter2`) is kept: it can only be an echo of text the extractor was
/// given, which every caller that can read `dream_status` can read already.
pub(crate) fn safe_detail_with(raw: &str, keys: &[String]) -> Option<String> {
    let first = raw
        .lines()
        .map(|l| l.chars().filter(|c| !format_char(*c)).collect::<String>())
        .map(|l| l.trim().to_string())
        .find(|l| !l.is_empty())?;
    let mut clean: String = first
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let mut keys: Vec<&str> = keys
        .iter()
        .map(|k| k.trim())
        .filter(|k| k.chars().count() >= MIN_KEY_CHARS)
        .collect();
    keys.sort_by_key(|k| std::cmp::Reverse(k.len()));
    for key in keys {
        clean = clean.replace(key, "<redacted>");
    }
    let mut out: Vec<String> = Vec::new();
    // The word after a `Bearer` or `Basic` that ends its word is the value.
    let mut next = Next::Word;
    // A path can hold a space: the next slashed word continues it.
    let mut in_path = false;
    for word in clean.split_whitespace() {
        let was_path = std::mem::take(&mut in_path);
        match std::mem::replace(&mut next, Next::Word) {
            Next::Value => {
                out.push("<redacted>".into());
                continue;
            }
            Next::ValueUnlessProse if !prose_word(word) => {
                out.push("<redacted>".into());
                continue;
            }
            _ => {}
        }
        if word.contains("://") {
            out.push(
                match safe_url(word.trim_end_matches(['.', ',', ';', ')'])) {
                    Some(u) => match reqwest::Url::parse(&u) {
                        Ok(p) => format!("{}://{}", p.scheme(), p.host_str().unwrap_or("")),
                        Err(_) => "<url>".into(),
                    },
                    None => "<url>".into(),
                },
            );
            continue;
        }
        if path_word(word) || (was_path && word.contains(['/', '\\'])) {
            out.push("<path>".into());
            in_path = true;
            continue;
        }
        if email_word(word) {
            out.push("<redacted>".into());
            continue;
        }
        let mut scrubbed = String::new();
        next = scrub_parts(word, &mut scrubbed);
        out.push(scrubbed);
    }
    let joined = redact_pairs(&out.join(" "));
    if joined.is_empty() {
        return None;
    }
    if joined.chars().count() <= DETAIL_CHARS {
        return Some(joined);
    }
    let cut: String = joined.chars().take(DETAIL_CHARS).collect();
    Some(format!("{}\u{2026}", cut.trim_end()))
}
