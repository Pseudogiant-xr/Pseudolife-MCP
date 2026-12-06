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
    /// The extract call, which sends the daemon's credentials, got HTTP
    /// 401/403 or sign-in words in the answer.
    pub const AUTH_REFUSED: &str = "auth_refused";
    pub const CONNECTION_REFUSED: &str = "connection_refused";
    pub const TIMEOUT: &str = "timeout";
    /// The endpoint's host name does not resolve from the daemon.
    pub const UNRESOLVED: &str = "unresolved";
    /// Any other transport failure.
    pub const UNREACHABLE: &str = "unreachable";
    /// A 404 or 400 whose body names the model the call asked for.
    pub const MODEL_NOT_SERVED: &str = "model_not_served";
    /// A CLI shim's `/health` answered `cli_error`.
    pub const CLI_ERROR: &str = "cli_error";
    /// Any other non-2xx answer.
    pub const HTTP_ERROR: &str = "http_error";
    /// The endpoint's answer was not a chat-completion reply.
    pub const BAD_REPLY: &str = "bad_reply";
    /// The reply arrived, and the model's content was not the JSON the
    /// dream asked for.
    pub const BAD_OUTPUT: &str = "bad_output";
    /// The primary probe's GET (sent without credentials) got 401/403, so
    /// it says nothing of the key the extract calls send.
    pub const PROBE_REFUSED: &str = "probe_refused";
    /// The overdue rule: no dream succeeded while memories waited, and no
    /// pass recorded why.
    pub const OVERDUE: &str = "overdue";
    /// A failure the daemon does not classify.
    pub const UNKNOWN: &str = "unknown";

    /// Every cause above, for the tests that must cover each one.
    #[cfg(test)]
    pub const ALL: [&str; 14] = [
        SIGNED_OUT,
        AUTH_REFUSED,
        CONNECTION_REFUSED,
        TIMEOUT,
        UNRESOLVED,
        UNREACHABLE,
        MODEL_NOT_SERVED,
        CLI_ERROR,
        HTTP_ERROR,
        BAD_REPLY,
        BAD_OUTPUT,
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

/// A model id a pushed line may name: not a file path (a llama.cpp server
/// is asked for a model by its file path), which starts with a slash, a
/// tilde, a backslash, `./`, `../` or a drive letter; an `org/model` id
/// prints.
fn nameable_model(model: &str) -> bool {
    let b = model.as_bytes();
    let drive =
        b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/');
    !(model.starts_with(['/', '~', '\\'])
        || model.starts_with("./")
        || model.starts_with("../")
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
    match cause.as_str() {
        cause::SIGNED_OUT => match signed_out(record, serving, where_, audience) {
            Some(t) => t,
            None => format!(
                "{s} reports a signed-out CLI{serving}; sign in the CLI the shim runs, on the machine running it"
            ),
        },
        cause::AUTH_REFUSED => format!(
            "{s} refused the daemon's credentials{err}{serving}; sign in the CLI it runs, or set the API key it expects in {key_setting} and recreate the daemon{said}"
        ),
        cause::PROBE_REFUSED => format!(
            "{s} refused the daemon's health check{err}, which carries no API key{serving}; if it needs a key even for /health and /models, let those two answer without one, or set the extractor mode to `primary` ({MODE_SETTING}) so dreams go to it and their own answer shows whether the key works"
        ),
        cause::CONNECTION_REFUSED => format!(
            "{s} refused the connection (nothing listens there){serving}; start it, or point its URL at where it listens ({url_setting})"
        ),
        cause::TIMEOUT => format!(
            "{s} did not answer in time{serving}; check that it is running and not stuck (its log shows what it is doing)"
        ),
        cause::UNRESOLVED => format!(
            "{s} has a host name that does not resolve from the daemon{serving}; fix the host in its URL ({url_setting})"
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
            format!(
                "{s} does not serve {model}{serving}; set its model to one its /models lists ({model_setting})"
            )
        }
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
        cause::OVERDUE => "no dream has succeeded for 3 sweep intervals while memories were waiting, and no pass recorded a cause, so the cause is unknown; `memory_dream(action=\"status\")` shows whether the extractor answers, and the daemon's log has each pass".to_string(),
        _ => format!(
            "{s} failed{err}, a failure the daemon does not classify{serving}; `memory_dream(action=\"status\")` shows whether it answers, and the daemon's log has the rest{}",
            if said.is_empty() { "" } else { " (the status shows its answer's first line as `upstream_said`)" }
        ),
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
        "Pseudolife-MCP: {head} since {since} ({}): {}.",
        label(stall),
        cause_and_fix(stall, where_, audience)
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
        return format!(
            "Dream extraction recovered at {} (was {reason} since {since}).",
            minute(ts("recovered_at"))
        );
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
        "Dream extraction {head} since {since}: {}. {first}{}.",
        label(record),
        chars.as_str()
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
    // A long run of key-like characters with letters and digits mixed in.
    let keyish = w
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '='));
    keyish
        && w.len() >= 24
        && w.chars().any(|c| c.is_ascii_digit())
        && w.chars().any(|c| c.is_ascii_alphabetic())
}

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

/// The single credential words prose uses on their own ("invalid token"),
/// which name nothing without a separator after them.
const GENERIC_CREDENTIAL_WORDS: [&str; 7] = [
    "key",
    "token",
    "secret",
    "auth",
    "authorization",
    "credential",
    "credentials",
];

/// The words that may follow a credential name as prose rather than as its
/// value (`x-api-key header is required`).
const PROSE_AFTER_NAME: [&str; 32] = [
    "a",
    "an",
    "and",
    "are",
    "empty",
    "expired",
    "field",
    "for",
    "from",
    "has",
    "have",
    "header",
    "headers",
    "in",
    "invalid",
    "is",
    "missing",
    "must",
    "not",
    "of",
    "or",
    "parameter",
    "rejected",
    "required",
    "should",
    "the",
    "to",
    "too",
    "value",
    "was",
    "were",
    "with",
];

/// A word without the quotes, brackets and punctuation around it
/// (`"api_key"` is `api_key`).
fn bare(word: &str) -> &str {
    word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
}

/// A word naming a credential (`token`, `x-api-key`, `"password"`,
/// `refreshToken`): it is a credential word, or ends in one after `_`, `-`
/// or `.` (`access_token`) or at a camelCase boundary (`apiKey`), or is a
/// run-together `apikey` / `accesstoken`. `max_tokens` and `maxTokens` are
/// not one.
fn credential_key(word: &str) -> bool {
    let w = bare(word);
    let lower = w.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "apikey" | "accesstoken" | "authtoken" | "secretkey"
    ) {
        return true;
    }
    CREDENTIAL_WORDS.iter().any(|cw| {
        lower.strip_suffix(cw).is_some_and(|head| {
            head.is_empty()
                || head.ends_with(['_', '-', '.'])
                || (w.as_bytes()[head.len()].is_ascii_uppercase()
                    && head
                        .chars()
                        .last()
                        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
        })
    })
}

/// A word that names a credential with no separator after it
/// (`api_key abc123`): any credential name but a generic word prose uses on
/// its own ("invalid token").
fn credential_name(word: &str) -> bool {
    credential_key(word)
        && !GENERIC_CREDENTIAL_WORDS.contains(&bare(word).to_ascii_lowercase().as_str())
}

/// A word that may follow a credential name as prose, not as its value.
fn prose_after_name(word: &str) -> bool {
    PROSE_AFTER_NAME.contains(&bare(word).to_ascii_lowercase().as_str())
}

/// Format characters that reorder, hide or split text (bidi controls,
/// zero-width characters, the soft hyphen, the Unicode tag block, the line
/// and paragraph separators), dropped from a quoted line.
fn format_char(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{2028}' | '\u{2029}'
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

fn path_word(word: &str) -> bool {
    let w = word.trim_start_matches(['(', '[', '{', '\'', '"', '<']);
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

/// The first line of an upstream error, as the record may keep it: control
/// characters made spaces and format characters dropped; home and other
/// paths, URLs' paths, e-mail addresses and anything shaped like a key
/// replaced; everything after a credential word (`token:`, `api_key`,
/// `password=`) redacted to the end of the line; cut to `DETAIL_CHARS`
/// characters. `None` when nothing is left.
pub(crate) fn safe_detail(raw: &str) -> Option<String> {
    let first = raw
        .lines()
        .map(|l| l.chars().filter(|c| !format_char(*c)).collect::<String>())
        .map(|l| l.trim().to_string())
        .find(|l| !l.is_empty())?;
    let clean: String = first
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut out: Vec<String> = Vec::new();
    // The word after `token:` / `Authorization:` / `Bearer` is the value.
    let mut redact_next = false;
    // A path can hold a space: the next slashed word continues it.
    let mut in_path = false;
    let words: Vec<&str> = clean.split_whitespace().collect();
    for (i, &word) in words.iter().enumerate() {
        let next = words.get(i + 1).copied();
        let lower = word.to_ascii_lowercase();
        let was_path = std::mem::take(&mut in_path);
        if lower == "bearer" || lower == "basic" {
            // `Authorization: Bearer <x>`: the scheme word is kept and the
            // value after it redacted.
            out.push(word.to_string());
            redact_next = true;
            continue;
        }
        if std::mem::take(&mut redact_next) {
            out.push("<redacted>".into());
            continue;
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
        // After a credential word the rest of the line is its value
        // (`password: correct horse`), so nothing after it is kept.
        if let Some(key) = word.strip_suffix([':', '=']).filter(|k| credential_key(k)) {
            // `token: <x>`, `x-api-key: <x>`, `password= <x>`; the
            // placeholder only when a value follows.
            out.push(word[..key.len() + 1].to_string());
            if next.is_some() {
                out.push("<redacted>".into());
            }
            break;
        }
        if let Some((key, _)) = word
            .split_once(['=', ':'])
            .filter(|(k, v)| !v.is_empty() && credential_key(k))
        {
            let sep = &word[key.len()..key.len() + 1];
            out.push(format!("{key}{sep}<redacted>"));
            break;
        }
        if credential_name(word) && next.is_some_and(|n| !prose_after_name(n)) {
            // `api_key abc123`, `password correct horse`: the name, then
            // its value; `x-api-key header is required` stays whole.
            out.push(word.to_string());
            out.push("<redacted>".into());
            break;
        }
        if email_word(word) {
            out.push("<redacted>".into());
            continue;
        }
        if secret_word(word) {
            out.push("<redacted>".into());
            continue;
        }
        out.push(word.to_string());
    }
    let joined = out.join(" ");
    if joined.is_empty() {
        return None;
    }
    if joined.chars().count() <= DETAIL_CHARS {
        return Some(joined);
    }
    let cut: String = joined.chars().take(DETAIL_CHARS).collect();
    Some(format!("{}\u{2026}", cut.trim_end()))
}
