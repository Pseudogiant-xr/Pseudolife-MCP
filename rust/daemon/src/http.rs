//! The HTTP surface: route order and gates of `web/api.py:404-886` (spec
//! section R), `/health` (section H), `/ui` and the request-body plumbing.
//! The handlers behind the gates live in `crate::routes`.

use crate::auth::{self, Resolved};
use crate::service::Service;
use crate::{health, static_files};
use axum::body::{Body, HttpBody};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::{BodyExt, Limited};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub const UNAUTHORIZED_HINT: &str = "Authorization: Bearer <PSEUDOLIFE_MCP_TOKEN>";
const BROWSER_HINT: &str =
    "tokenless /api serves loopback browsers only; set PSEUDOLIFE_MCP_TOKEN for remote access";
const CONTROL_BODY_LIMIT: usize = 256 * 1024;
const TEXT_BODY_LIMIT: usize = 4 * 1024 * 1024;
const COORDINATION_BODY_LIMIT: usize = 32 * 1024;
const REFUSAL_DRAIN_DEADLINE: Duration = Duration::from_millis(250);
/// Bytes a refusal discards after its answer before giving up on keeping the
/// connection: twice the MCP body budget, the largest any route admits, so a
/// body just over any limit is always discarded and its connection kept.
const REFUSAL_DISCARD_BUDGET: usize = 8 * 1024 * 1024;
const TEXT_BODY_PATHS: [&str; 3] = ["/api/facts/set", "/api/consolidate", "/api/supersede"];
const OPERATOR_POST_PATHS: [&str; 2] = ["/api/config", "/api/daemon-notice"];
/// Console sessions (schema v59) resolve on `/api/*` except these and
/// `/api/coordination/*`: the board's mailbox routes (a session must never
/// become an agent credential) and the daemon notice. `/api/console/link`
/// resolves one only to refuse it by name. Hooks and `/mcp` never reach the
/// session lookup at all (spec 2026-11-02, section 3).
const SESSIONLESS_API_PATHS: [&str; 2] = ["/api/console/link", "/api/daemon-notice"];
const SESSION_CANNOT_ISSUE_HINT: &str = "a sign-in link needs a client's own token: run \
     `pseudolife-mcp console` on a machine that uses Pseudolife";
pub struct App {
    pub service: Arc<Service>,
    pub env_tokens: auth::EnvTokens,
    pub store: Arc<auth::PrincipalStore>,
    pub static_dir: Option<PathBuf>,
    pub board: Arc<crate::board::Board>,
    pub(crate) pair_limiter: crate::routes::pair::PairLimiter,
    pub mcp: crate::mcp::McpState,
    /// v58: where the gate notes each request's outcome (`None`: open
    /// daemon, or a test app).
    pub activity: Option<Arc<crate::principal_activity::Recorder>>,
    /// v59: the Console sessions' view (`None`: open daemon, or a test app
    /// that installs none), and what a session's issuer and principal are
    /// checked against.
    pub sessions: Option<Arc<crate::console_sessions::SessionSnapshot>>,
    pub(crate) env_issuers: HashMap<String, String>,
    pub(crate) env_principals: std::collections::HashSet<String>,
    /// Sign-in's own failure budget and two slots, apart from pairing's, so
    /// a burst of bad pairing codes cannot lock sign-in out, nor the reverse.
    pub(crate) signin_limiter: crate::routes::pair::PairLimiter,
    /// The passkey challenge's own failure budget and two slots, and its
    /// cap on challenges issued (`passkey_issued`, 30 a minute: a design
    /// bound, a person signs in a few times a day, not a measurement).
    pub(crate) passkey_limiter: crate::routes::pair::PairLimiter,
    pub(crate) passkey_issued: crate::routes::pair::PairLimiter,
}

impl App {
    pub fn new(
        service: Arc<Service>,
        env_tokens: auth::EnvTokens,
        store: Arc<auth::PrincipalStore>,
        static_dir: Option<PathBuf>,
        board: Arc<crate::board::Board>,
    ) -> App {
        let mcp = crate::mcp::McpState::from_env(env_tokens.configured());
        let env_issuers = crate::console_sessions::environment_issuers(&env_tokens);
        let env_principals = crate::console_sessions::environment_principals(&env_tokens);
        App {
            service,
            env_tokens,
            store,
            static_dir,
            board,
            pair_limiter: Default::default(),
            mcp,
            activity: None,
            sessions: None,
            env_issuers,
            env_principals,
            signin_limiter: Default::default(),
            passkey_limiter: Default::default(),
            passkey_issued: crate::routes::pair::PairLimiter::with_limit(30),
        }
    }

    pub fn with_sessions(
        mut self,
        sessions: Option<Arc<crate::console_sessions::SessionSnapshot>>,
    ) -> App {
        self.sessions = sessions;
        self
    }

    pub fn with_activity(
        mut self,
        activity: Option<Arc<crate::principal_activity::Recorder>>,
    ) -> App {
        self.activity = activity;
        self
    }

    pub(crate) fn auth_configured(&self) -> bool {
        self.env_tokens.configured()
    }
}

pub fn json_response(status: u16, body: &Value) -> Response {
    // `json.dumps(payload, default=str)`, byte for byte (pyjson.rs).
    let bytes = if crate::mutants::active("serde-json-writer") {
        serde_json::to_vec(body).expect("serializable")
    } else {
        crate::pyjson::dumps(body).into_bytes()
    };
    (
        StatusCode::from_u16(status).expect("valid status"),
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response()
}

pub(crate) fn text_response(
    status: u16,
    body: Vec<u8>,
    ctype: &str,
    cache: Option<&str>,
) -> Response {
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = StatusCode::from_u16(status).expect("valid status");
    let h = r.headers_mut();
    // A static file's type can come from the platform's MIME table (the
    // Windows registry, /etc/mime.types), so a control character there is
    // served as an opaque type, not a panic of the request.
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(ctype)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    if let Some(cache) = cache {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_str(cache).expect("ascii"),
        );
    }
    r
}

/// A route whose handler belongs to a later slice (declared divergence).
pub(crate) fn not_implemented(path: &str) -> Response {
    json_response(501, &json!({"error": "not_implemented", "path": path}))
}

/// uvicorn's answer when an exception escapes the ASGI app.
pub(crate) fn uvicorn_500() -> Response {
    text_response(
        500,
        b"Internal Server Error".to_vec(),
        "text/plain; charset=utf-8",
        None,
    )
}

fn latin1(v: &HeaderValue) -> String {
    v.as_bytes().iter().map(|&b| b as char).collect()
}

/// `_hdr`: the first value.
pub(crate) fn first_header(h: &HeaderMap, name: &str) -> Option<String> {
    if crate::mutants::active("security-browser-last") {
        h.get_all(name).iter().next_back().map(latin1)
    } else {
        h.get(name).map(latin1)
    }
}

/// The resolver reads headers through a dict: the last value wins.
fn last_header(h: &HeaderMap, name: &str) -> Option<String> {
    if crate::mutants::active("security-auth-first") {
        h.get(name).map(latin1)
    } else {
        h.get_all(name).iter().next_back().map(latin1)
    }
}

/// `urllib.parse.urlsplit(value).netloc` (Python 3.11): leading C0 and
/// space stripped, tab/CR/LF removed anywhere, a scheme only when it is
/// `[A-Za-z][A-Za-z0-9+.-]*` before the first colon, a netloc only after
/// `//`. Bracket errors raise `ValueError` (Err), which escapes the ASGI
/// app as uvicorn's 500.
fn urlsplit_netloc(value: &str) -> Result<String, ()> {
    let url: String = value
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut rest = url.as_str();
    if let Some(i) = rest.find(':')
        && i > 0
        && rest.as_bytes()[0].is_ascii_alphabetic()
        && rest[..i]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        rest = &rest[i + 1..];
    }
    let Some(after) = rest.strip_prefix("//") else {
        return Ok(String::new());
    };
    let netloc = after.split(['/', '?', '#']).next().unwrap_or(after);
    let (open, close) = (netloc.contains('['), netloc.contains(']'));
    if open != close {
        return Err(()); // "Invalid IPv6 URL"
    }
    if open {
        let host = netloc.split_once('[').map_or("", |x| x.1);
        let host = host.split_once(']').map_or(host, |x| x.0);
        let valid = if let Some(v) = host.strip_prefix('v') {
            // `\Av[a-fA-F0-9]+\..+\Z`
            v.split_once('.').is_some_and(|(hex, tail)| {
                !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()) && !tail.is_empty()
            })
        } else {
            // ipaddress.ip_address: IPv6 (scope id allowed); IPv4 in brackets refuses.
            host.split('%')
                .next()
                .unwrap_or("")
                .parse::<std::net::Ipv6Addr>()
                .is_ok()
        };
        if !valid {
            return Err(());
        }
    }
    Ok(netloc.to_string())
}

/// `_host_part`: lower-cased host of a Host header or an Origin URL.
fn host_part(value: &str) -> Result<String, ()> {
    let mut v = value.to_string();
    if value.contains("://") {
        let netloc = urlsplit_netloc(value)?;
        if !netloc.is_empty() {
            v = netloc; // urlsplit().netloc keeps any userinfo
        }
    }
    let v = crate::storage::py_strip(&v).to_lowercase();
    if let Some(rest) = v.strip_prefix('[') {
        // A bracketed host is the whole host: `]` then nothing or `:<port>`.
        // Anything else (`[::1]@evil.example`, `[::1]x`, no `]`) is no host
        // the gate trusts, so the whole value is compared, and never matches.
        let whole = rest.split_once(']').filter(|(host, after)| {
            !host.contains(['[', '@'])
                && (after.is_empty()
                    || after
                        .strip_prefix(':')
                        .is_some_and(|port| port.bytes().all(|b| b.is_ascii_digit())))
        });
        return Ok(whole.map_or(v.clone(), |(host, _)| host.to_string()));
    }
    if v.matches(':').count() == 1 {
        return Ok(v.rsplit_once(':').map(|(h, _)| h.to_string()).unwrap_or(v));
    }
    Ok(v)
}

/// `_browser_gate`: tokenless installs serve loopback browsers only.
/// Err: the header made `urlsplit` raise (answered as uvicorn's 500).
pub(crate) fn browser_gate(app: &App, h: &HeaderMap) -> Result<Option<&'static str>, ()> {
    if app.auth_configured() {
        return Ok(None);
    }
    let loopback = |v: &str| -> Result<bool, ()> {
        Ok(matches!(
            host_part(v)?.as_str(),
            "127.0.0.1" | "::1" | "localhost"
        ))
    };
    if let Some(o) = first_header(h, "origin")
        && !loopback(&o)?
        && !crate::mutants::active("security-origin-open")
    {
        return Ok(Some("forbidden_origin"));
    }
    if let Some(host) = first_header(h, "host")
        && !loopback(&host)?
        && !crate::mutants::active("security-host-open")
    {
        return Ok(Some("forbidden_host"));
    }
    Ok(None)
}

/// The transport gate's one resolution per request (`_resolve_detailed`),
/// so also where its outcome is noted for `invite --list` (v58). A route
/// that needs the bound principal again uses `auth::resolve`.
pub(crate) fn resolve(app: &App, h: &HeaderMap) -> Resolved {
    let header = authorization(h);
    let (resolved, source) = auth::resolve_detailed(header.as_deref(), &app.env_tokens, &app.store);
    if !app.service.config.read_only
        && let Some(activity) = &app.activity
    {
        activity.note(header.as_deref(), &resolved, source);
    }
    resolved
}

/// What the `/api` gate resolved (`_resolve_detailed`): the principal, the
/// source of the credential that named it and, for a Console session, the
/// source of the credential that issued the session.
pub(crate) struct ApiCaller {
    pub principal: String,
    pub source: Option<auth::PrincipalSource>,
    pub issued_by: Option<auth::PrincipalSource>,
    /// The Console session that signed this request in, if one did.
    pub session_id: Option<String>,
}

pub(crate) enum ApiResolved {
    Caller(ApiCaller),
    None,
    Unavailable,
}

/// The `/api` transport gate's one resolution per request
/// (`_resolve_detailed`): the agent credential resolver first, unchanged,
/// then, only where `sessions` opts in, the Console session lookup. A
/// session hit has source `Session` and carries its issuer's source. A
/// stale view behind either answer is `Unavailable` (503), never `None`
/// (401). The outcome is noted once for `invite --list` (v58), a session's
/// under its principal with the issuing source.
fn resolve_api(app: &App, h: &HeaderMap, sessions: bool) -> ApiResolved {
    let header = authorization(h);
    let (resolved, source) = auth::resolve_detailed(header.as_deref(), &app.env_tokens, &app.store);
    let unavailable = matches!(resolved, Resolved::Unavailable);
    let mut caller = match resolved {
        Resolved::Principal(principal) => Some(ApiCaller {
            principal,
            source,
            issued_by: None,
            session_id: None,
        }),
        Resolved::None | Resolved::Unavailable => None,
    };
    if caller.is_none() && sessions {
        match crate::console_sessions::resolve(
            header.as_deref(),
            app.sessions.as_deref(),
            &app.env_issuers,
            &app.env_principals,
            &app.store,
            crate::console_sessions::wall_now(),
        ) {
            Err(crate::console_sessions::Unavailable) => return ApiResolved::Unavailable,
            Ok(Some(hit)) => {
                caller = Some(ApiCaller {
                    principal: hit.principal,
                    source: Some(auth::PrincipalSource::Session),
                    issued_by: Some(hit.issued_by),
                    session_id: Some(hit.session.session_id),
                });
            }
            Ok(None) => {}
        }
    }
    if caller.is_none() && unavailable {
        return ApiResolved::Unavailable;
    }
    if !app.service.config.read_only
        && let Some(activity) = &app.activity
    {
        let noted = caller.as_ref().and_then(|c| match c.source {
            Some(auth::PrincipalSource::Session) => c.issued_by,
            other => other,
        });
        activity.note_outcome(
            header.as_deref(),
            caller.as_ref().map(|c| c.principal.as_str()),
            noted,
        );
    }
    match caller {
        Some(caller) => ApiResolved::Caller(caller),
        None => ApiResolved::None,
    }
}

/// `_authorization`: the Authorization value `resolve` judges, the last one sent.
pub(crate) fn authorization(h: &HeaderMap) -> Option<String> {
    last_header(h, "authorization")
}

/// `_principal` / `_authorized`: an unavailable store counts as unauthorized.
pub(crate) fn authorized(app: &App, h: &HeaderMap) -> bool {
    matches!(resolve(app, h), Resolved::Principal(..))
}

pub(crate) fn unauthorized() -> Response {
    json_response(
        401,
        &json!({"error": "unauthorized", "hint": UNAUTHORIZED_HINT}),
    )
}

pub(crate) fn principals_unavailable() -> Response {
    if crate::mutants::active("security-unavailable-401") {
        unauthorized()
    } else {
        json_response(503, &json!({"error": "principals_unavailable"}))
    }
}

pub(crate) fn method_not_allowed() -> Response {
    json_response(405, &json!({"error": "method_not_allowed"}))
}

pub(crate) struct RequestBody {
    inner: Body,
    received: usize,
    frames: usize,
    max_frame: usize,
    read_failed: bool,
}

impl RequestBody {
    pub(crate) fn new(inner: Body) -> Self {
        Self {
            inner,
            received: 0,
            frames: 0,
            max_frame: 0,
            read_failed: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DrainOutcome {
    Complete,
    Cap,
    Deadline,
    ReadFailed,
}

/// Discard remaining frames without parsing, after the response is selected.
/// Frames are indivisible: never poll another frame after reaching the cap.
async fn finish_unread_body(
    body: &mut RequestBody,
    cap: usize,
    deadline: tokio::time::Instant,
) -> DrainOutcome {
    if body.read_failed {
        return DrainOutcome::ReadFailed;
    }
    loop {
        if body.received > cap {
            return DrainOutcome::Cap;
        }
        if body.inner.is_end_stream() {
            return DrainOutcome::Complete;
        }
        if body.received >= cap {
            return DrainOutcome::Cap;
        }
        if tokio::time::Instant::now() >= deadline {
            return DrainOutcome::Deadline;
        }
        match tokio::time::timeout_at(deadline, body.inner.frame()).await {
            Err(_) => return DrainOutcome::Deadline,
            Ok(None) => return DrainOutcome::Complete,
            Ok(Some(Err(_))) => {
                body.read_failed = true;
                return DrainOutcome::ReadFailed;
            }
            Ok(Some(Ok(frame))) => {
                let bytes = frame.data_ref().map_or(0, |b| b.len());
                body.received = body.received.saturating_add(bytes);
                body.frames = body.frames.saturating_add(1);
                body.max_frame = body.max_frame.max(bytes);
                if bytes == 0 {
                    tokio::task::yield_now().await;
                }
            }
        }
    }
}

/// `_read_body(receive, max_bytes)`: None when over the limit.
pub(crate) async fn read_body(body: &mut RequestBody, limit: usize) -> Option<Vec<u8>> {
    let limit = if crate::mutants::active("body-limit-inclusive") {
        limit.saturating_sub(1)
    } else {
        limit
    };
    let read_limit = if crate::mutants::active("body-stream-drain") {
        usize::MAX
    } else {
        limit
    };
    let RequestBody {
        inner,
        received,
        frames,
        max_frame,
        read_failed,
    } = body;
    let counted = (&mut *inner).inspect_frame(|frame| {
        let bytes = frame.data_ref().map_or(0, |b| b.len());
        *received = received.saturating_add(bytes);
        *frames = frames.saturating_add(1);
        *max_frame = (*max_frame).max(bytes);
    });
    match Limited::new(counted, read_limit).collect().await {
        Ok(collected) => {
            let bytes = collected.to_bytes();
            (bytes.len() <= limit).then(|| bytes.to_vec())
        }
        Err(error) => {
            // Crossing the limit leaves the stream readable, so the refusal
            // can discard the rest; only a failed read stops the cleanup.
            if !error.is::<http_body_util::LengthLimitError>() {
                *read_failed = true;
            }
            None
        }
    }
}

pub(crate) fn media_type(h: &HeaderMap) -> String {
    first_header(h, "content-type")
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase()
}

/// `parse_qsl(keep_blank_values=True)` into a dict: the last value wins.
pub fn parse_query(raw: Option<&str>) -> HashMap<String, String> {
    form_urlencoded::parse(raw.unwrap_or("").as_bytes())
        .into_owned()
        .collect()
}

fn oversized_json_integer(text: &str) -> bool {
    // Tokenize strings as well, so quoted digits and escaped quotes cannot
    // be mistaken for numeric literals. Keep floats outside Python's int cap.
    static TOKENS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#""(?:[^"\\]|\\.)*"|-?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?"#)
            .expect("JSON token regex")
    });
    TOKENS.find_iter(text).any(|token| {
        let digits = token.as_str().trim_start_matches('-');
        digits.len() > 4300 && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

/// Protect real object keys from serde_json's arbitrary-precision Number
/// transport, as the doorbell reader does. Prefixing every key is injective,
/// including escaped spellings; normal serde validation still owns syntax.
pub(crate) fn parse_body_json(text: &str) -> Result<Value, serde_json::Error> {
    let bytes = text.as_bytes();
    let mut encoded = String::with_capacity(text.len());
    let (mut index, mut copied) = (0, 0);
    while index < bytes.len() {
        if bytes[index] != b'"' {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while index < bytes.len() {
            match bytes[index] {
                b'\\' => index += 2,
                b'"' => break,
                _ => index += 1,
            }
        }
        let mut next = index.saturating_add(1);
        while bytes.get(next).is_some_and(u8::is_ascii_whitespace) {
            next += 1;
        }
        if bytes.get(next) == Some(&b':') {
            encoded.push_str(&text[copied..=start]);
            encoded.push('_');
            copied = start + 1;
        }
        index = index.saturating_add(1);
    }
    encoded.push_str(&text[copied..]);
    let mut value = serde_json::from_str(&encoded)?;
    restore_body_keys(&mut value);
    Ok(value)
}

fn restore_body_keys(value: &mut Value) {
    match value {
        Value::Object(object) => {
            *object = std::mem::take(object)
                .into_iter()
                .map(|(key, mut value)| {
                    restore_body_keys(&mut value);
                    (key[1..].to_owned(), value)
                })
                .collect();
        }
        Value::Array(array) => array.iter_mut().for_each(restore_body_keys),
        _ => (),
    }
}

fn body_limit(path: &str) -> usize {
    if crate::mutants::active("body-limit-off") {
        return usize::MAX;
    }
    if path.starts_with("/api/coordination/") {
        COORDINATION_BODY_LIMIT
    } else if TEXT_BODY_PATHS.contains(&path) && !crate::mutants::active("text-limit-control") {
        TEXT_BODY_LIMIT
    } else {
        CONTROL_BODY_LIMIT
    }
}

fn is_maintainer_path(path: &str) -> bool {
    path == "/api/maintainer" || path.starts_with("/api/maintainer/")
}

async fn api(
    app: &App,
    path: &str,
    method: &str,
    h: &HeaderMap,
    raw_query: Option<&str>,
    body: &mut RequestBody,
) -> Response {
    match browser_gate(app, h) {
        Err(()) => return uvicorn_500(),
        Ok(Some(denied)) => {
            return json_response(403, &json!({"error": denied, "hint": BROWSER_HINT}));
        }
        Ok(None) => {}
    }
    // `/api/console/link` resolves a session only to refuse it by name (a
    // session cannot issue a session), rather than a bare 401.
    let session_site = path == "/api/console/link"
        || !(path.starts_with("/api/coordination/") || SESSIONLESS_API_PATHS.contains(&path));
    let caller = match resolve_api(app, h, session_site) {
        ApiResolved::Unavailable => return principals_unavailable(),
        ApiResolved::Caller(caller)
            if path == "/api/console/link"
                && caller.source == Some(auth::PrincipalSource::Session) =>
        {
            return json_response(
                403,
                &json!({"error": "session_cannot_issue", "hint": SESSION_CANNOT_ISSUE_HINT}),
            );
        }
        ApiResolved::None => return unauthorized(),
        ApiResolved::Caller(caller) => caller,
    };
    if method != "GET" && method != "POST" {
        return method_not_allowed();
    }
    if app.service.config.read_only && method == "POST" {
        return shadow_refusal();
    }
    // An invited machine reads and writes the bank and the board, but does
    // not reconfigure the daemon or speak as it; nor does a Console session
    // it signed in (an allowlist, spec 2026-11-02 section 3). The body stays
    // the bare code, as Python's.
    if method == "POST"
        && OPERATOR_POST_PATHS.contains(&path)
        && !auth::operator(caller.source, caller.issued_by)
    {
        return json_response(403, &json!({"error": "operator_principal_required"}));
    }
    #[cfg(feature = "harness")]
    if method == "POST" && path.starts_with("/api/_harness/tool/") {
        return crate::harness_route::call(app, path, h, body).await;
    }
    let params = parse_query(raw_query);
    let coordination_path = path.starts_with("/api/coordination/");
    let coordination_errors = coordination_path
        || (path == "/api/agents"
            && params.get("view").map(String::as_str) == Some("coordination")
            && !crate::mutants::active("agents-view-default"));
    let maintainer_path = is_maintainer_path(path);
    if coordination_path && method != "POST" {
        return method_not_allowed();
    }
    let mut parsed_body = serde_json::Map::new();
    if method == "POST" {
        let Some(raw) = read_body(body, body_limit(path)).await else {
            return json_response(413, &json!({"error": "request_too_large"}));
        };
        if !raw.is_empty() {
            if media_type(h) != "application/json" {
                return json_response(
                    415,
                    &json!({"error": "content_type_must_be_application_json"}),
                );
            }
            let Ok(text) = std::str::from_utf8(&raw) else {
                // UnicodeDecodeError escapes the handler except on the board.
                return if coordination_path {
                    json_response(400, &json!({"error": "invalid_json"}))
                } else {
                    uvicorn_500()
                };
            };
            // The dream Console adapter uses Python json.loads, including
            // its non-finite constants, before int(limit) reports its error.
            let parsed = parse_body_json(text).or_else(|error| {
                if path == "/api/dream/run" {
                    crate::mcp::py_loads::loads(text).ok_or(error)
                } else {
                    Err(error)
                }
            });
            if path == "/api/dream/run" && parsed.is_ok() && oversized_json_integer(text) {
                // json.loads raises ValueError, outside the JSONDecodeError
                // handler, before the Console adapter or dream service runs.
                return uvicorn_500();
            }
            match parsed {
                Err(_) => return json_response(400, &json!({"error": "invalid_json"})),
                Ok(v) if !v.is_object() => {
                    return json_response(400, &json!({"error": "body_must_be_object"}));
                }
                Ok(Value::Object(m)) => parsed_body = m,
                Ok(_) => {}
            }
        }
    }
    if path.starts_with("/api/console/") {
        return crate::routes::signin::route(app, method, path, h, parsed_body, &caller).await;
    }
    if coordination_path {
        return crate::board::http::coordination(app, path, h, parsed_body).await;
    }
    if (coordination_errors || maintainer_path)
        && !app.auth_configured()
        && !crate::mutants::active("tokenless-maintainer-open")
    {
        // `authenticated_principal` refuses an open install outright.
        return json_response(401, &json!({"error": "authentication_required"}));
    }
    crate::routes::console::route(
        crate::routes::console::Request {
            app,
            method,
            path,
            headers: h,
            raw_query,
            params: &params,
            body: parsed_body,
            session: (caller.source == Some(auth::PrincipalSource::Session))
                .then_some(caller.principal.as_str()),
        },
        maintainer_path,
    )
    .await
}

pub async fn handle(State(app): State<Arc<App>>, req: Request<Body>) -> Response {
    // uvicorn percent-decodes the path; an empty one is "/".
    let decoded = percent_encoding::percent_decode_str(req.uri().path())
        .decode_utf8_lossy()
        .into_owned();
    let path = if decoded.is_empty() {
        "/".to_string()
    } else {
        decoded
    };
    let method = req.method().as_str().to_ascii_uppercase();
    let raw_query = req.uri().query().map(String::from);
    let (parts, body) = req.into_parts();
    let h = parts.headers;

    let expect_continue = h
        .get_all("expect")
        .iter()
        .any(|value| value.as_bytes().eq_ignore_ascii_case(b"100-continue"));
    let declared = h
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let mut body = RequestBody::new(body);
    let mut response = dispatch(&app, &path, &method, &h, raw_query.as_deref(), &mut body).await;
    // These hooks intentionally answer 200 without reading a rejected body.
    let bodyless_hook = response.status() == StatusCode::OK
        && crate::routes::hook::BODYLESS_OK_PATHS.contains(&path.as_str());
    if (response.status().as_u16() >= 400 || bodyless_hook) && !body.inner.is_end_stream() {
        // uvicorn answers at once and discards the rest of the body on the
        // kept connection. Discard at most REFUSAL_DISCARD_BUDGET more bytes
        // within REFUSAL_DRAIN_DEADLINE after the answer is selected; a body
        // read to its end keeps the connection. Otherwise dropping it closes
        // the connection after the answer, and the listener's lingering close
        // (`linger.rs`) reads what the client still sends, so the close is
        // never a reset that takes the answer with it.
        let cap = body.received.saturating_add(REFUSAL_DISCARD_BUDGET);
        // Polling an Expect body would send 100 Continue after admission
        // refused it, so that body is dropped unread (Hyper then skips the
        // 100), as is one declared longer than the budget. Either connection
        // will close, and the answer says so, so no client pools it.
        let beyond = declared.is_some_and(|length| length > cap as u64);
        if expect_continue || beyond {
            response
                .headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
            return response;
        }
        tokio::spawn(async move {
            let outcome = finish_unread_body(
                &mut body,
                cap,
                tokio::time::Instant::now() + REFUSAL_DRAIN_DEADLINE,
            )
            .await;
            if outcome != DrainOutcome::Complete {
                eprintln!(
                    "http refusal cleanup: outcome={outcome:?} received={} cap={cap} frames={} max_frame={}",
                    body.received, body.frames, body.max_frame
                );
            }
        });
    }
    response
}

async fn dispatch(
    app: &Arc<App>,
    path: &str,
    method: &str,
    h: &HeaderMap,
    raw_query: Option<&str>,
    body: &mut RequestBody,
) -> Response {
    if app.service.config.read_only
        && ((method == "GET" && !shadow_safe_get(path))
            || (path.starts_with("/api/") && method != "GET"))
    {
        return shadow_refusal();
    }
    if path == "/health" {
        let payload = health::payload(&app.service, &app.store, signin_link(app)).await;
        let status = if payload["status"] == "ok" { 200 } else { 503 };
        return json_response(status, &payload);
    }
    if path == "/" {
        let mut r = Response::new(Body::empty());
        *r.status_mut() = if crate::mutants::active("static-redirect") {
            StatusCode::FOUND
        } else {
            StatusCode::TEMPORARY_REDIRECT
        };
        r.headers_mut()
            .insert(header::LOCATION, HeaderValue::from_static("/ui/"));
        for (k, v) in static_files::SECURITY_HEADERS {
            if k == "content-security-policy" && crate::mutants::active("static-no-csp") {
                continue;
            }
            r.headers_mut().insert(k, HeaderValue::from_static(v));
        }
        return r;
    }
    if path == "/ui" || path.starts_with("/ui/") {
        let served = match &app.static_dir {
            Some(dir) => {
                let (dir, p) = (dir.clone(), path.to_string());
                tokio::task::spawn_blocking(move || static_files::serve(&dir, &p))
                    .await
                    .ok()
                    .and_then(Result::ok)
            }
            // No Console build: what Python answers with no index.html.
            None => Some(static_files::Served {
                status: 404,
                body: b"not found".to_vec(),
                content_type: "text/plain".into(),
                cache: "no-store",
            }),
        };
        let mut r = match served {
            Some(s) => text_response(s.status, s.body, &s.content_type, Some(s.cache)),
            None => text_response(
                500,
                b"static error".to_vec(),
                "text/plain",
                Some("no-cache"),
            ),
        };
        for (k, v) in static_files::SECURITY_HEADERS {
            if k == "content-security-policy" && crate::mutants::active("static-no-csp") {
                continue;
            }
            r.headers_mut().insert(k, HeaderValue::from_static(v));
        }
        return r;
    }
    if path.starts_with("/api/hook/") && crate::routes::hook::PATHS.contains(&path) {
        return crate::routes::hook::route(app, path, method, h, raw_query, body).await;
    }
    if path == "/api/pair" {
        return crate::routes::pair::route(app, method, h, body).await;
    }
    // Console sign-in-code redemption (spec 2026-11-02, section 4): the
    // second pre-auth route, browser-called, so it is routed before the
    // bearer gate and checks the Origin against the code's.
    if path == "/api/console/session" {
        return crate::routes::signin::redeem(app, method, h, body).await;
    }
    // The passkey sign-in's challenge (spec section 5): pre-auth too, at
    // the passkey origin only.
    if path == "/api/console/passkey-challenge" {
        return crate::routes::signin::passkey_challenge(app, method, h, body).await;
    }
    if path.starts_with("/api/") || path == "/api" {
        return api(app, path, method, h, raw_query, body).await;
    }
    crate::routes::mcp::route(app, path, method, h, raw_query, body).await
}

/// `/health` `console_signin.link`: a configured token and the bank's
/// session table (the Rust daemon always has its Postgres bank). A
/// read-only shadow refuses the sign-in POST, so it never offers sign-in.
fn signin_link(app: &App) -> bool {
    app.auth_configured() && app.sessions.is_some() && !app.service.config.read_only
}

fn shadow_refusal() -> Response {
    json_response(
        403,
        &json!({"error": "read_only_shadow", "message": crate::service::READ_ONLY_MESSAGE}),
    )
}

// Classified from state mutations, not the HTTP verb. New GET handlers are
// refused until audited; UI assets and MCP transport never touch bank state.
const SHADOW_SAFE_GETS: &[&str] = &[
    "/api/agents",
    "/api/briefing",
    "/api/chain",
    "/api/config",
    "/api/consolidation",
    "/api/curation/retired",
    "/api/entry",
    "/api/episodes",
    "/api/episodes/summary",
    "/api/facts",
    "/api/facts/history",
    "/api/graph",
    "/api/graph/communities",
    "/api/graph/digest",
    "/api/graph/entity-provenance",
    "/api/graph/path",
    "/api/graph/projects",
    "/api/graph/proposal-evidence",
    "/api/graph/review",
    "/api/lessons",
    "/api/maintainer",
    "/api/maintainer/inbox",
    "/api/maintainer/sent",
    "/api/overview",
    "/api/recall",
    "/api/recent",
    "/api/search",
    "/api/sources",
    "/api/stats",
    "/api/trace",
    "/api/wiki",
    "/api/world",
];

fn shadow_safe_get(path: &str) -> bool {
    SHADOW_SAFE_GETS.contains(&path)
        || matches!(
            path,
            "/" | "/health"
                | "/ui"
                | "/mcp"
                | "/api/hook/memory-policy"
                | "/api/hook/memory-changes"
        )
        || path.starts_with("/ui/")
}

// ---- GET /api/search (spec.md S1-S7) -------------------------------------

/// Python `str.strip()`: Unicode whitespace plus the U+001C..U+001F separators.
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn a_control_character_in_a_content_type_serves_an_opaque_type() {
        let r = super::text_response(200, b"x".to_vec(), "text/markdown\u{7}", None);
        assert_eq!(r.status(), 200);
        assert_eq!(
            r.headers()[super::header::CONTENT_TYPE],
            "application/octet-stream"
        );
        let r = super::text_response(200, b"x".to_vec(), "text/markdown; charset=utf-8", None);
        assert_eq!(
            r.headers()[super::header::CONTENT_TYPE],
            "text/markdown; charset=utf-8"
        );
    }

    #[test]
    fn shadow_get_inventory_is_explicit_and_new_routes_are_refused() {
        let routes: serde_json::Value =
            serde_json::from_str(include_str!("routes/routes.json")).unwrap();
        let refused = ["/api/dream/status", "/api/curation/duplicates"];
        for path in routes["GET"].as_array().unwrap() {
            let path = path.as_str().unwrap();
            assert!(
                super::SHADOW_SAFE_GETS.contains(&path) || refused.contains(&path),
                "classify new GET before enabling shadow: {path}"
            );
            assert_eq!(super::shadow_safe_get(path), !refused.contains(&path));
        }
        for path in [
            "/api/future-read",
            "/api/hook/session-start",
            "/api/pair",
            "/future",
        ] {
            assert!(!super::shadow_safe_get(path));
        }
    }
    use super::*;
    use std::time::Instant;

    /// An App with a configured bearer (`fixture-token`) and no reachable bank.
    pub(crate) fn mcp_refusal_app() -> Arc<App> {
        Arc::new(fixture_app())
    }

    fn fixture_app() -> App {
        let env = crate::config::DaemonEnv::from_env(&|_| None).unwrap();
        let service = Arc::new(Service::new(
            crate::config::Config::default(),
            env,
            PathBuf::from("unused"),
            "postgresql://unused@127.0.0.1:1/pl_cf_w2g_unused".into(),
            true,
        ));
        let store = Arc::new(auth::PrincipalStore::new());
        let board = Arc::new(crate::board::Board::new(
            service.config.coordination.clone(),
            "postgresql://unused@127.0.0.1:1/pl_cf_w2g_unused".into(),
            service.clone(),
            store.clone(),
        ));
        App::new(
            service,
            auth::EnvTokens {
                single: Some("fixture-token".into()),
                map: vec![],
            },
            store,
            None,
            board,
        )
    }

    /// v58: the gate notes each request once: a success by principal, a
    /// refused bearer by its hash prefix, nothing without a bearer.
    #[tokio::test]
    async fn the_gate_notes_each_requests_outcome() {
        let activity = Arc::new(crate::principal_activity::Recorder::new());
        let app = Arc::new(fixture_app().with_activity(Some(activity.clone())));
        let get = |path: &str, bearer: &str| {
            Request::builder()
                .method("GET")
                .uri(path)
                .header("authorization", format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap()
        };
        // A store never loaded answers an unknown bearer principals_unavailable:
        // it may be a valid stored token, so it is not counted as refused.
        let _ = handle(State(app.clone()), get("/api/stats", "fixture-wrong")).await;
        assert!(activity.take().is_none());
        app.store.refresh(vec![], None, &[], Instant::now());
        for (path, bearer) in [
            ("/api/stats", Some("fixture-wrong")),
            ("/api/hook/memory-policy", Some("fixture-wrong")),
            ("/api/hook/memory-policy", Some("fixture-token")),
            ("/api/hook/memory-policy", None),
        ] {
            let mut request = Request::builder().method("GET").uri(path);
            if let Some(token) = bearer {
                request = request.header("authorization", format!("Bearer {token}"));
            }
            let _ = handle(State(app.clone()), request.body(Body::empty()).unwrap()).await;
        }
        let batch = activity.take().unwrap();
        assert_eq!(batch.seen.keys().collect::<Vec<_>>(), vec!["default"]);
        let prefix = crate::principal_activity::bearer_hash_prefix("fixture-wrong");
        assert_eq!(batch.rejected.get(&prefix).map(|r| r.0), Some(2));
        assert_eq!(batch.rejected.len(), 1);
    }

    /// The operator gate reads the resolution's source, not the name: a
    /// paired machine is refused `POST /api/config` and
    /// `/api/daemon-notice` with the bare code, and reads them; the
    /// environment token is not refused.
    #[tokio::test]
    async fn the_operator_gate_refuses_a_paired_machine_by_its_source() {
        use sha2::Digest;
        let app = Arc::new(fixture_app());
        let hash = hex::encode(sha2::Sha256::digest(b"fixture-paired-token"));
        app.store.refresh(
            vec![auth::StoredPrincipal {
                principal: "laptop".into(),
                token_hash: Some(hash),
                tier: None,
                board: true,
                revoked: false,
                owned: true,
            }],
            None,
            &[],
            Instant::now(),
        );
        let call = |method: &str, path: &str, token: &str| {
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap()
        };
        for path in ["/api/config", "/api/daemon-notice"] {
            let response = handle(
                State(app.clone()),
                call("POST", path, "fixture-paired-token"),
            )
            .await;
            assert_eq!(response.status().as_u16(), 403, "{path}");
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert_eq!(&bytes[..], br#"{"error": "operator_principal_required"}"#);
            let response = handle(State(app.clone()), call("POST", path, "fixture-token")).await;
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert!(
                !String::from_utf8_lossy(&bytes).contains("operator_principal_required"),
                "{path}"
            );
        }
        let response = handle(
            State(app.clone()),
            call("GET", "/api/nope", "fixture-paired-token"),
        )
        .await;
        assert_eq!(response.status().as_u16(), 404);
    }

    #[tokio::test]
    async fn refusal_that_will_close_says_so() {
        let pending =
            || Body::from_stream(futures::stream::pending::<Result<Vec<u8>, std::io::Error>>());
        // (declared length, Expect, closes): only a body the cleanup will not
        // read to its end announces the close.
        let just_over = (crate::mcp::BODY_LIMIT + 1).to_string();
        let beyond = (REFUSAL_DISCARD_BUDGET + 1).to_string();
        for (length, expect, closes) in [
            (just_over.as_str(), false, false),
            (beyond.as_str(), false, true),
            (just_over.as_str(), true, true),
        ] {
            let mut request = Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-length", length);
            if expect {
                request = request.header("expect", "100-continue");
            }
            let response = tokio::time::timeout(
                REFUSAL_DRAIN_DEADLINE / 5,
                handle(State(mcp_refusal_app()), request.body(pending()).unwrap()),
            )
            .await
            .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                response
                    .headers()
                    .get(header::CONNECTION)
                    .is_some_and(|v| v == "close"),
                closes,
                "{length} expect={expect}"
            );
        }
    }

    #[tokio::test]
    async fn refusal_answers_before_cleanup_with_no_connection_header() {
        for path in ["/mcp", "/api/store", "/api/pair"] {
            let request = Request::builder()
                .method("POST")
                .uri(path)
                .header("origin", "http://evil.example")
                .body(Body::from_stream(futures::stream::pending::<
                    Result<Vec<u8>, std::io::Error>,
                >()))
                .unwrap();
            // A body that never ends no longer holds the answer back.
            let response = tokio::time::timeout(
                REFUSAL_DRAIN_DEADLINE / 5,
                handle(State(mcp_refusal_app()), request),
            )
            .await
            .unwrap();
            assert!(response.status().is_client_error(), "{path}");
            assert!(
                response.headers().get(header::CONNECTION).is_none(),
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn mcp_refusal_expect_does_not_poll_and_cap_stops_cleanup() {
        use futures::StreamExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        for expect in [false, true] {
            let polls = Arc::new(AtomicUsize::new(0));
            let count = polls.clone();
            let chunks = futures::stream::iter([vec![b' '; REFUSAL_DISCARD_BUDGET], vec![b' '; 1]])
                .map(move |chunk| {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, std::io::Error>(chunk)
                });
            let mut request = Request::builder().method("POST").uri("/mcp");
            if expect {
                request = request.header("expect", "100-continue");
            }
            let response = handle(
                State(mcp_refusal_app()),
                request.body(Body::from_stream(chunks)).unwrap(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            // An unread Expect body closes the connection, and says so.
            assert_eq!(response.headers().get(header::CONNECTION).is_some(), expect);
            // Cleanup runs after the answer: it takes the budget's one frame
            // and never polls past it; an Expect body is never polled.
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(polls.load(Ordering::SeqCst), usize::from(!expect));
        }
    }

    /// One request on a fresh connection: send all of it, then read the
    /// status line. A reset before the read returns the error, as Windows
    /// discards a received response when the peer's RST lands first.
    /// Connecting is retried: hundreds of loopback connections in a row can
    /// meet port exhaustion (WinError 10048, or a 21 s SYN timeout), which
    /// involves no refusal (measured 2026-10-20 with 17,500 sockets in
    /// TIME_WAIT after repeated loops).
    fn read_after_send(
        address: std::net::SocketAddr,
        head: &[u8],
        body: &[u8],
    ) -> std::io::Result<String> {
        use std::io::{Read, Write};
        let mut attempts = 0;
        let mut stream = loop {
            match std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2)) {
                Ok(stream) => break stream,
                Err(error) if attempts < 10 => {
                    attempts += 1;
                    eprintln!("connect retry {attempts}: {error}");
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(error) => panic!("loopback connect failed {attempts} times: {error}"),
            }
        };
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        // A daemon may answer before the upload ends; only the answer counts.
        let _ = stream.write_all(head).and_then(|()| stream.write_all(body));
        let mut seen = Vec::new();
        let mut chunk = [0u8; 4096];
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            seen.extend_from_slice(&chunk[..n]);
        }
        Ok(String::from_utf8_lossy(&seen).into_owned())
    }

    /// Early refusals through the production listener reach a client that
    /// reads only after sending: header-decided (Expect, declared length,
    /// Origin) and body-decided (chunked over the MCP budget).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn early_refusals_reach_a_read_after_send_client() {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let router = axum::Router::new()
            .fallback(handle)
            .with_state(mcp_refusal_app());
        let server =
            tokio::spawn(async move { axum::serve(crate::serving_listener(tcp), router).await });
        // The loss is Windows-only; elsewhere a few calls check the answers.
        let calls = if cfg!(windows) { 200 } else { 20 };
        let auth = "Authorization: Bearer fixture-token\r\nContent-Type: application/json\r\n";
        let declared = 5 * 1024 * 1024;
        let piece = 64 * 1024;
        let mut chunked = Vec::new();
        for _ in 0..(crate::mcp::BODY_LIMIT / piece + 1) {
            chunked.extend_from_slice(format!("{piece:x}\r\n").as_bytes());
            chunked.extend(std::iter::repeat_n(b' ', piece));
            chunked.extend_from_slice(b"\r\n");
        }
        chunked.extend_from_slice(b"0\r\n\r\n");
        let shapes: Vec<(&str, String, Vec<u8>, &str)> = vec![
            (
                "expect over the declared budget",
                format!(
                    "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Expect: 100-continue\r\nContent-Length: {declared}\r\n\r\n"
                ),
                vec![b' '; declared],
                "HTTP/1.1 413",
            ),
            (
                "chunked over the MCP budget",
                format!(
                    "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Transfer-Encoding: chunked\r\n\r\n"
                ),
                chunked,
                "HTTP/1.1 413",
            ),
            (
                "pair Origin before the body",
                "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: \r\nContent-Type: application/json\r\nContent-Length: 262145\r\n\r\n".to_string(),
                vec![b' '; 262145],
                "HTTP/1.1 403",
            ),
        ];
        let report = tokio::task::spawn_blocking(move || {
            let mut report = Vec::new();
            for (name, head, body, want) in shapes {
                let (mut lost, mut failed) = (0, Vec::new());
                for _ in 0..calls {
                    let started = Instant::now();
                    match read_after_send(address, head.as_bytes(), &body) {
                        Ok(answer) => assert!(answer.starts_with(want), "{name}: {answer:?}"),
                        Err(error)
                            if matches!(
                                error.kind(),
                                std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::ConnectionAborted
                            ) =>
                        {
                            lost += 1
                        }
                        // A refusal that never arrives (a hang) fails as well.
                        Err(error) => failed.push(format!("{error} after {:?}", started.elapsed())),
                    }
                }
                report.push(format!(
                    "{name}: {lost} of {calls} lost to a reset; other failures {failed:?}"
                ));
            }
            report
        })
        .await
        .unwrap();
        server.abort();
        assert!(
            report
                .iter()
                .all(|line| line.contains(": 0 of ") && line.ends_with("failures []")),
            "{report:#?}"
        );
    }

    /// After a refusal the rest of the body is discarded and the connection
    /// serves the next request, as uvicorn's does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refused_body_is_discarded_and_the_connection_kept() {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let router = axum::Router::new()
            .fallback(handle)
            .with_state(mcp_refusal_app());
        let server =
            tokio::spawn(async move { axum::serve(crate::serving_listener(tcp), router).await });
        let answers = tokio::task::spawn_blocking(move || {
            use std::io::{Read, Write};
            let mut stream = std::net::TcpStream::connect(address).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let body = vec![b' '; 300 * 1024];
            let refused = format!(
                "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: \r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            stream.write_all(refused.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
            stream
                .write_all(b"GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0u8; 4096];
            while seen.windows(9).filter(|w| w == b"HTTP/1.1 ").count() < 2 {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => seen.extend_from_slice(&chunk[..n]),
                }
            }
            String::from_utf8_lossy(&seen).into_owned()
        })
        .await
        .unwrap();
        server.abort();
        assert!(answers.starts_with("HTTP/1.1 403"), "{answers:?}");
        assert!(answers.contains("\r\n\r\n{\"error\""), "{answers:?}");
        assert!(answers.contains("HTTP/1.1 401"), "{answers:?}");
        assert!(
            !answers.to_ascii_lowercase().contains("connection: close"),
            "{answers:?}"
        );
    }

    /// A request carrying the fixture bearer, with a JSON body when given.
    pub(crate) fn authed_request(method: &str, path: &str, body: Option<&str>) -> Request<Body> {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", "Bearer fixture-token");
        match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap()
    }

    /// The answer is exactly `501 not_implemented` for the request's path,
    /// with the JSON transport headers.
    pub(crate) async fn assert_declared_501(app: &Arc<App>, request: Request<Body>) {
        let (method, path) = (request.method().clone(), request.uri().path().to_string());
        let response = handle(State(app.clone()), request).await;
        assert_eq!(
            response.status(),
            StatusCode::NOT_IMPLEMENTED,
            "{method} {path}"
        );
        let h = response.headers();
        assert_eq!(
            [
                h.get(header::CONTENT_TYPE),
                h.get(header::CACHE_CONTROL),
                h.get(header::X_CONTENT_TYPE_OPTIONS),
            ],
            [
                Some(&HeaderValue::from_static("application/json; charset=utf-8")),
                Some(&HeaderValue::from_static("no-store")),
                Some(&HeaderValue::from_static("nosniff")),
            ],
            "{method} {path}"
        );
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            payload,
            json!({"error": "not_implemented", "path": path}),
            "{method} {path}"
        );
    }

    #[test]
    fn body_json_preserves_object_keys_and_numeric_values() {
        let text = r#"{"\u0024serde_json::private::Number":"1","_":"prefix","":"empty","\u0000key":2,"nested":[{"$serde_json::private::Number":"text"}],"duplicate":0,"duplicate":3}"#;
        let value = parse_body_json(text).unwrap();
        assert_eq!(value["$serde_json::private::Number"], "1");
        assert_eq!(value["_"], "prefix");
        assert_eq!(value[""], "empty");
        assert_eq!(value["\u{0}key"], 2);
        assert_eq!(value["nested"][0]["$serde_json::private::Number"], "text");
        assert_eq!(value["duplicate"], 3);
        let integer = "9".repeat(401);
        assert_eq!(parse_body_json(&integer).unwrap().to_string(), integer);
        for malformed in [
            r#"{"key": "unterminated\"#,
            r#"{"key": "escaped\"quote",}"#,
            "{\"key\":",
        ] {
            assert!(parse_body_json(malformed).is_err());
        }
    }

    #[tokio::test]
    async fn body_stream_stops_after_the_first_over_limit_frame() {
        use futures::StreamExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        let stream =
            futures::stream::iter([vec![b' '; 200000], vec![b' '; 70000], vec![b' '; 1000]]).map(
                move |chunk| {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, std::io::Error>(chunk)
                },
            );
        let mut body = RequestBody::new(Body::from_stream(stream));
        assert!(read_body(&mut body, CONTROL_BODY_LIMIT).await.is_none());
        assert_eq!(seen.load(Ordering::SeqCst), 2);
        // Crossing the limit is not a read failure: the stream stays usable.
        assert!(!body.read_failed);
        assert_eq!(
            finish_unread_body(
                &mut body,
                CONTROL_BODY_LIMIT,
                tokio::time::Instant::now() + REFUSAL_DRAIN_DEADLINE
            )
            .await,
            DrainOutcome::Cap
        );
        assert_eq!(seen.load(Ordering::SeqCst), 2);
        // A refusal's discard budget starts at what was already received.
        let cap = body.received + REFUSAL_DISCARD_BUDGET;
        assert_eq!(
            finish_unread_body(
                &mut body,
                cap,
                tokio::time::Instant::now() + REFUSAL_DRAIN_DEADLINE
            )
            .await,
            DrainOutcome::Complete
        );
        assert_eq!(seen.load(Ordering::SeqCst), 3);
        let mut exact = RequestBody::new(Body::from("0123456789"));
        assert_eq!(read_body(&mut exact, 10).await.unwrap(), b"0123456789");
    }

    #[tokio::test]
    async fn refusal_cleanup_stops_at_the_first_budget_crossing_frame() {
        use futures::StreamExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        for (chunks, expected_polls, expected_bytes) in [
            (vec![vec![0; 2], vec![0; 2], vec![0; 1]], 2, 4),
            (vec![vec![0; 5], vec![0; 1]], 1, 5),
        ] {
            let seen = Arc::new(AtomicUsize::new(0));
            let count = seen.clone();
            let stream = futures::stream::iter(chunks).map(move |chunk| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok::<_, std::io::Error>(chunk)
            });
            let mut body = RequestBody::new(Body::from_stream(stream));
            assert_eq!(
                finish_unread_body(
                    &mut body,
                    4,
                    tokio::time::Instant::now() + REFUSAL_DRAIN_DEADLINE
                )
                .await,
                DrainOutcome::Cap
            );
            assert_eq!(seen.load(Ordering::SeqCst), expected_polls);
            assert_eq!(body.received, expected_bytes);
        }
    }

    #[tokio::test]
    async fn refusal_cleanup_does_not_probe_eof_past_an_exact_opaque_budget() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        let stream = futures::stream::unfold(false, move |done| {
            count.fetch_add(1, Ordering::SeqCst);
            async move { (!done).then_some((Ok::<_, std::io::Error>(vec![0; 4]), true)) }
        });
        let mut body = RequestBody::new(Body::from_stream(stream));
        assert_eq!(
            finish_unread_body(
                &mut body,
                4,
                tokio::time::Instant::now() + REFUSAL_DRAIN_DEADLINE
            )
            .await,
            DrainOutcome::Cap
        );
        assert_eq!(seen.load(Ordering::SeqCst), 1);
        assert_eq!(body.received, 4);
        let mut known = RequestBody::new(Body::from("1234"));
        assert_eq!(
            finish_unread_body(
                &mut known,
                4,
                tokio::time::Instant::now() + REFUSAL_DRAIN_DEADLINE
            )
            .await,
            DrainOutcome::Complete
        );
    }

    #[tokio::test(start_paused = true)]
    async fn refusal_cleanup_keeps_one_deadline_for_pending_and_empty_frames() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut pending = RequestBody::new(Body::from_stream(futures::stream::pending::<
            Result<Vec<u8>, std::io::Error>,
        >()));
        assert_eq!(
            finish_unread_body(
                &mut pending,
                4,
                tokio::time::Instant::now() + Duration::from_millis(10)
            )
            .await,
            DrainOutcome::Deadline
        );
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        let stream = futures::stream::repeat_with(move || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok::<_, std::io::Error>(Vec::<u8>::new())
        });
        let mut empty = RequestBody::new(Body::from_stream(stream));
        {
            // A stream of ready frames keeps the runtime busy, so advance
            // its clock explicitly after the first empty frame yields.
            let mut drain = std::pin::pin!(finish_unread_body(
                &mut empty,
                4,
                tokio::time::Instant::now() + Duration::from_millis(10)
            ));
            assert!(futures::poll!(&mut drain).is_pending());
            assert_eq!(seen.load(Ordering::SeqCst), 1);
            tokio::time::advance(Duration::from_millis(10)).await;
            assert_eq!(drain.await, DrainOutcome::Deadline);
            assert_eq!(seen.load(Ordering::SeqCst), 1);
        }
        assert_eq!(empty.received, 0);
    }

    #[tokio::test]
    async fn refusal_cleanup_does_not_retry_a_failed_stream() {
        use futures::StreamExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        let stream = futures::stream::iter([
            Err(std::io::Error::other("fixture body failure")),
            Ok(vec![0; 1]),
        ])
        .map(move |chunk| {
            count.fetch_add(1, Ordering::SeqCst);
            chunk
        });
        let mut body = RequestBody::new(Body::from_stream(stream));
        for _ in 0..2 {
            assert_eq!(
                finish_unread_body(
                    &mut body,
                    4,
                    tokio::time::Instant::now() + REFUSAL_DRAIN_DEADLINE
                )
                .await,
                DrainOutcome::ReadFailed
            );
        }
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn host_part_matches_python() {
        let ok = |v: &str| host_part(v).unwrap();
        assert_eq!(ok("http://localhost:5173"), "localhost");
        assert_eq!(ok("http://user@localhost"), "user@localhost");
        assert_eq!(ok("[::1]:8765"), "::1");
        assert_eq!(ok("127.0.0.1:8765"), "127.0.0.1");
        assert_eq!(ok("::1"), "::1");
        assert_eq!(ok(" LocalHost "), "localhost");
        // Python 3.11 urlsplit, probed 2026-10-09.
        assert_eq!(ok("x y://localhost"), "x y");
        assert_eq!(ok("http://local\thost"), "localhost");
        assert_eq!(ok("  http://localhost"), "localhost");
        assert_eq!(ok("1http://localhost"), "1http");
        assert_eq!(ok("http://[::1%eth0]:5"), "::1%eth0");
        assert_eq!(ok("http://[v1.x]"), "v1.x");
        assert!(host_part("http://[::1").is_err());
        assert!(host_part("http://[localhost]").is_err());
        assert!(host_part("http://[127.0.0.1]").is_err());
    }

    #[test]
    fn host_part_reads_a_bracket_only_as_the_whole_host() {
        let ok = |v: &str| host_part(v).unwrap();
        // Something after `]` other than a port: compared whole, never loopback.
        for value in [
            "[::1]@evil.example",
            "[::1]evil.example",
            "[::1]:8765]",
            "[::1]:80x",
            "[[::1]]",
        ] {
            assert_eq!(ok(value), value, "{value}");
            // As an Origin it is either refused by urlsplit or not loopback.
            if let Ok(host) = host_part(&format!("http://{value}")) {
                assert!(
                    !matches!(host.as_str(), "127.0.0.1" | "::1" | "localhost"),
                    "{value}: {host}"
                );
            }
        }
        // The near misses: a bare or ported bracketed host still reads.
        assert_eq!(ok("[::1]"), "::1");
        assert_eq!(ok("[::1]:8765"), "::1");
        assert_eq!(ok("http://[::1]:8765"), "::1");
        assert_eq!(ok("http://[::1%eth0]:5"), "::1%eth0");
    }
}

/// The off-loopback admission table (`tests/security_admission/cases.rs`).
#[cfg(test)]
#[path = "http_security_tests.rs"]
mod security_tests;

/// What each path answers to the wrong path, method or caller.
#[cfg(test)]
#[path = "http_route_tests.rs"]
mod route_tests;
