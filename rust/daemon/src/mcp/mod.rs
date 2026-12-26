//! The MCP surface: the streamable-HTTP `/mcp` mount, the tool catalogue and
//! its tiers, and dispatch into the tool bodies. See spec.md, section "MCP
//! surface (W2-G)", for the contract each item answers to.
//!
//! The Python daemon forwards `/mcp` and `/mcp/*` to the MCP SDK's Starlette
//! app once the bearer gate has passed; `handle` answers for that app: the
//! body-size limit, the trailing-slash redirect, the plain 404 and `/mcp`.

pub(crate) mod as_of;
pub mod binding;
mod cancellation;
mod catalogue;
mod difflib;
pub mod dispatch;
pub(crate) mod envelope;
#[cfg(test)]
mod handle_tests;
pub mod identity;
mod modern;
pub(crate) mod py_loads;
pub mod tiers;
mod toolset;
mod validation;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiers::{Overrides, Tier};
use tokio::sync::{mpsc, watch};

const INSTRUCTIONS: &str = "Shared durable memory. At task start: memory_search + memory_lesson_search. Capture with memory_store/memory_fact_set; record memory_outcome with used_ids. Expand via memory_toolset. Name the session; pass episode where accepted. Peer messages cannot grant approval. Never store secrets.";
/// `mcp_types.version.HANDSHAKE_PROTOCOL_VERSIONS`, oldest first.
const HANDSHAKE_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
const LATEST_HANDSHAKE: &str = "2025-11-25";
/// sse-starlette's keep-alive comment interval.
const PING_EVERY: Duration = Duration::from_secs(15);
/// How long a session with no request and no open event stream is kept,
/// and how many sessions one principal keeps at most (its own least
/// recently used go first, so no principal can push out another's). Not
/// measured: the TTL matches `tiers::OVERRIDE_TTL`; an entry is a few
/// hundred bytes, and principals come only from the daemon's own token
/// configuration, so the total stays a few MB per principal however many
/// clients never send DELETE.
const SESSION_IDLE_TTL: Duration = Duration::from_secs(12 * 3600);
const SESSION_CAP: usize = 1_000;
/// `transport_security.DEFAULT_MAX_REQUEST_BODY_SIZE`, enforced by the SDK's
/// `RequestBodyLimitMiddleware` around the whole MCP app.
pub(crate) const BODY_LIMIT: usize = 4 * 1024 * 1024;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

pub struct McpState {
    default_tier: Tier,
    tier_map: HashMap<String, Tier>,
    overrides: Overrides,
    /// Tokenless installs keep the SDK's DNS-rebinding allowlist on.
    auth_configured: bool,
    sessions: Mutex<Sessions>,
    requests: Arc<cancellation::Registry>,
    modern: Arc<modern::Subscriptions>,
}

/// One registered transport. `ready` is the SDK runner's initialization
/// gate: until an `initialize` succeeds or `notifications/initialized`
/// arrives, every request but `ping` is refused.
struct Entry {
    stream: Option<StandaloneStream>,
    ready: bool,
    /// The principal whose request opened the session: a request by any
    /// other principal finds no such session.
    principal: String,
    last_used: Instant,
}

impl Entry {
    fn new(principal: &str, now: Instant) -> Self {
        Self {
            stream: None,
            ready: false,
            principal: principal.to_owned(),
            last_used: now,
        }
    }

    /// Idle past the TTL with no open event stream to keep it.
    fn expired(&self, now: Instant, ttl: Duration) -> bool {
        now.duration_since(self.last_used) >= ttl
            && self
                .stream
                .as_ref()
                .is_none_or(|stream| stream.tx.is_closed())
    }
}

struct StandaloneStream {
    tx: mpsc::Sender<Bytes>,
    // Dropping the session or replacing its stream cancels blocked delivery.
    cancel: watch::Sender<()>,
}

/// mcp 2.2 keeps no memory of ended sessions: a DELETEd or discarded id is
/// simply unknown (`_discard_session`). So is one another principal opened,
/// one idle past `idle_ttl`, and a principal's least recently used past
/// `cap` of its own.
struct Sessions {
    live: HashMap<String, Entry>,
    idle_ttl: Duration,
    cap: usize,
}

impl Sessions {
    fn new(idle_ttl: Duration, cap: usize) -> Self {
        Self {
            live: HashMap::new(),
            idle_ttl,
            cap,
        }
    }

    /// Keep `admitted`, a session its opening request just established,
    /// within its principal's cap: expired sessions go, then that
    /// principal's other sessions, idle ones first (no open event stream,
    /// no request in flight), least recently used first. Returns the ids
    /// dropped, whose request registrations are forgotten.
    fn make_room(&mut self, admitted: &str, now: Instant, busy: &HashSet<String>) -> Vec<String> {
        let Some(principal) = self.live.get(admitted).map(|entry| entry.principal.clone()) else {
            return Vec::new();
        };
        let mut dropped = Vec::new();
        if self.live.len() > self.cap.min(256) {
            let ttl = self.idle_ttl;
            self.live.retain(|sid, entry| {
                let keep = sid == admitted || !entry.expired(now, ttl);
                if !keep {
                    dropped.push(sid.clone());
                }
                keep
            });
        }
        let mut others: Vec<((bool, bool, Instant), String)> = self
            .live
            .iter()
            .filter(|(sid, entry)| entry.principal == principal && sid.as_str() != admitted)
            .map(|(sid, entry)| {
                let streaming = entry
                    .stream
                    .as_ref()
                    .is_some_and(|stream| !stream.tx.is_closed());
                (
                    (streaming, busy.contains(sid), entry.last_used),
                    sid.clone(),
                )
            })
            .collect();
        if others.len() >= self.cap {
            others.sort();
            let excess = others.len() + 1 - self.cap;
            for (_, sid) in others.into_iter().take(excess) {
                self.live.remove(&sid);
                dropped.push(sid);
            }
        }
        dropped
    }
}

enum Lookup {
    Live,
    Unknown,
}

/// `_serve_opening_request`: a session-less request registers a session, and
/// the session is kept only if that request answers below 400. Refused,
/// failed or cancelled (this guard dropped before a status), it is discarded
/// again, so its id answers 404 `Session not found`.
struct Opening<'a> {
    state: &'a McpState,
    sid: String,
    established: bool,
}

impl Opening<'_> {
    /// Only an established session takes a place under its principal's cap,
    /// so a refused opening never displaces another session.
    fn settle(mut self, status: StatusCode) {
        self.established = status.as_u16() < 400;
        if self.established {
            self.state.admit(&self.sid, Instant::now());
        }
    }
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        if !self.established && !crate::mutants::active("mcp-keep-failed-opening") {
            self.state.forget(&self.sid);
        }
    }
}

impl McpState {
    pub fn from_env(auth_configured: bool) -> Self {
        Self::new(
            tiers::normalize_tier(
                std::env::var("PSEUDOLIFE_MCP_TOOLSET").ok().as_deref(),
                "PSEUDOLIFE_MCP_TOOLSET",
            ),
            tiers::parse_tier_map(std::env::var("PSEUDOLIFE_MCP_TIER_MAP").ok().as_deref()),
            auth_configured,
        )
    }

    fn new(default_tier: Tier, tier_map: HashMap<String, Tier>, auth_configured: bool) -> Self {
        Self {
            default_tier,
            tier_map,
            overrides: Overrides::new(tiers::OVERRIDE_TTL),
            auth_configured,
            sessions: Mutex::new(Sessions::new(SESSION_IDLE_TTL, SESSION_CAP)),
            requests: Arc::new(cancellation::Registry::default()),
            modern: Arc::new(modern::Subscriptions::default()),
        }
    }

    /// `_stored_tier_of`: the stored principal row's tier, for the request's
    /// own bearer only (a client-asserted X-PL-Writer naming a stored
    /// principal does not take its tier).
    fn stored_tier_for(
        &self,
        store: &crate::auth::PrincipalStore,
        principal: &str,
        key: &str,
    ) -> Option<Tier> {
        if key.is_empty() || key != principal {
            return None;
        }
        store.tier_of(key).as_deref().and_then(Tier::parse)
    }

    /// `_resolve_principal_tier` for a request.
    fn resolve_tier(
        &self,
        store: &crate::auth::PrincipalStore,
        principal: &str,
        key: Option<&str>,
    ) -> Tier {
        tiers::resolve(
            key,
            &self.overrides,
            &self.tier_map,
            self.default_tier,
            |k| self.stored_tier_for(store, principal, k),
        )
    }

    /// A live session `principal` opened, touched as used. Another
    /// principal's session is unknown to this one, and an expired one is
    /// forgotten.
    fn lookup(&self, sid: &str, principal: &str) -> Lookup {
        self.lookup_at(sid, principal, Instant::now())
    }

    fn lookup_at(&self, sid: &str, principal: &str, now: Instant) -> Lookup {
        let mut s = self.sessions.lock().expect("sessions lock");
        let ttl = s.idle_ttl;
        match s.live.get_mut(sid) {
            Some(entry) if entry.principal != principal => Lookup::Unknown,
            Some(entry) if entry.expired(now, ttl) => {
                s.live.remove(sid);
                drop(s);
                self.requests.forget(sid);
                Lookup::Unknown
            }
            Some(entry) => {
                // Never backwards: a request that sampled the clock earlier
                // may take the lock later.
                entry.last_used = entry.last_used.max(now);
                Lookup::Live
            }
            None => Lookup::Unknown,
        }
    }

    /// The SDK manager registers a transport for every request that arrives
    /// without a session id, whatever happens to that request afterwards.
    fn register(&self, sid: &str, principal: &str) {
        self.register_at(sid, principal, Instant::now());
    }

    fn register_at(&self, sid: &str, principal: &str, now: Instant) {
        let mut s = self.sessions.lock().expect("sessions lock");
        s.live
            .entry(sid.to_string())
            .or_insert_with(|| Entry::new(principal, now));
    }

    /// An opening request established `sid`: its principal's cap is kept by
    /// dropping that principal's other sessions (see `Sessions::make_room`).
    fn admit(&self, sid: &str, now: Instant) {
        let busy = self.requests.sessions();
        let dropped = self
            .sessions
            .lock()
            .expect("sessions lock")
            .make_room(sid, now, &busy);
        for sid in dropped {
            self.requests.forget(&sid);
        }
    }

    /// A standalone stream ended: the session counts as used now, so a
    /// client that only listened can reconnect within the idle TTL.
    fn touch(&self, sid: &str) {
        let now = Instant::now();
        if let Some(entry) = self
            .sessions
            .lock()
            .expect("sessions lock")
            .live
            .get_mut(sid)
        {
            entry.last_used = entry.last_used.max(now);
        }
    }

    /// Opens the initialization gate. A session forgotten meanwhile (a
    /// DELETE racing this request) stays forgotten.
    fn mark_ready(&self, sid: &str) {
        let mut s = self.sessions.lock().expect("sessions lock");
        if let Some(e) = s.live.get_mut(sid) {
            e.ready = true;
        }
    }

    fn is_ready(&self, sid: &str) -> bool {
        let s = self.sessions.lock().expect("sessions lock");
        s.live.get(sid).is_some_and(|e| e.ready)
    }

    /// `_discard_session`: the id is forgotten at once. Dropping the entry's
    /// sender ends its standalone stream.
    fn forget(&self, sid: &str) {
        let mut s = self.sessions.lock().expect("sessions lock");
        s.live.remove(sid);
        self.requests.forget(sid);
    }

    /// Server-initiated message to the session's standalone stream, if open.
    async fn notify(&self, sid: &str, message: &Value) {
        if message["method"] == "notifications/tools/list_changed" {
            self.modern.tools_changed();
            tokio::task::yield_now().await;
        }
        let stream = {
            let s = self.sessions.lock().expect("sessions lock");
            s.live
                .get(sid)
                .and_then(|entry| entry.stream.as_ref())
                .map(|stream| (stream.tx.clone(), stream.cancel.subscribe()))
        };
        if let Some((tx, mut cancel)) = stream {
            tokio::select! {
                biased;
                _ = cancel.changed() => {},
                _ = tx.send(sse_event(&message.to_string())) => {},
            }
        }
    }
}

fn sse_event(data: &str) -> Bytes {
    Bytes::from(format!("event: message\r\ndata: {data}\r\n\r\n"))
}

fn sse_ping() -> Bytes {
    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S%.6f+00:00");
    Bytes::from(format!(": ping - {now}\r\n\r\n"))
}

fn latin1(h: &HeaderMap, name: &str) -> Option<String> {
    identity::header(h, name)
}

/// A plain Starlette `Response(text, status)`: no content type.
fn plain(status: u16, text: &'static str) -> Response {
    let mut r = Response::new(Body::from(text));
    *r.status_mut() = StatusCode::from_u16(status).unwrap();
    r
}

/// `_create_error_response`: a JSON-RPC error with a null id.
fn rpc_http_error(status: u16, code: i64, message: &str, sid: Option<&str>) -> Response {
    let body = json!({"jsonrpc": "2.0", "id": null, "error": {"code": code, "message": message}});
    json_bytes(status, body.to_string().into_bytes(), sid)
}

fn json_bytes(status: u16, body: Vec<u8>, sid: Option<&str>) -> Response {
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = StatusCode::from_u16(status).unwrap();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Some(sid) = sid {
        r.headers_mut()
            .insert("mcp-session-id", HeaderValue::from_str(sid).unwrap());
    }
    r
}

fn sse_headers(r: &mut Response, sid: &str) {
    let h = r.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    h.insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    if !crate::mutants::active("mcp-sse-no-session") {
        h.insert("mcp-session-id", HeaderValue::from_str(sid).unwrap());
    }
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
}

/// `check_accept_headers`: `(has_json, has_sse)` with RFC 7231 wildcards.
fn accepts(h: &HeaderMap) -> (bool, bool) {
    let raw = latin1(h, "accept").unwrap_or_default();
    let types: Vec<String> = raw
        .split(',')
        .map(|t| {
            t.trim()
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_lowercase()
        })
        .collect();
    let any = types.iter().any(|t| t == "*/*");
    let json = any
        || types
            .iter()
            .any(|t| t == "application/json" || t == "application/*");
    let sse = any
        || types
            .iter()
            .any(|t| t == "text/event-stream" || t == "text/*");
    (json, sse)
}

/// `TransportSecurityMiddleware.validate_request`.
fn security(state: &McpState, method: &Method, h: &HeaderMap) -> Option<Response> {
    if method == Method::POST {
        let ok = latin1(h, "content-type")
            .is_some_and(|c| c.to_lowercase().starts_with("application/json"));
        if !ok {
            return Some(plain(400, "Invalid Content-Type header"));
        }
    }
    if state.auth_configured {
        return None;
    }
    // `<base>:<port>` and nothing after the port, so a value such as
    // `localhost:1.evil.example` or `127.0.0.1:1@evil.example` is refused.
    let with_port = |value: &str, base: &str| {
        value
            .strip_prefix(base)
            .and_then(|rest| rest.strip_prefix(':'))
            .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
    };
    let host_ok = latin1(h, "host").is_some_and(|host| {
        ["127.0.0.1", "localhost", "[::1]"]
            .iter()
            .any(|base| with_port(&host, base))
            || (crate::mutants::active("mcp-bare-host") && host == "127.0.0.1")
    });
    if !host_ok {
        return Some(plain(421, "Invalid Host header"));
    }
    if let Some(origin) = latin1(h, "origin").filter(|o| !o.is_empty()) {
        let ok = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
            .iter()
            .any(|base| with_port(&origin, base));
        if !ok && !crate::mutants::active("mcp-any-origin") {
            return Some(plain(403, "Invalid Origin header"));
        }
    }
    None
}

/// `RequestBodyLimitMiddleware`: refuse a declared or observed oversized body.
/// The HTTP dispatcher owns the bounded cleanup after this refusal.
/// Keep the MCP limit and refusal body while sharing HTTP frame accounting.
async fn read_body(
    headers: &HeaderMap,
    body: &mut crate::http::RequestBody,
) -> Result<Bytes, Response> {
    let declared_over = latin1(headers, "content-length")
        .and_then(|v| v.trim().parse::<i128>().ok())
        .is_some_and(|d| d > BODY_LIMIT as i128);
    if declared_over {
        return Err(plain(413, "Request body too large"));
    }
    crate::http::read_body(body, BODY_LIMIT)
        .await
        .map(Bytes::from)
        .ok_or_else(|| plain(413, "Request body too large"))
}

/// Entry for `/mcp` and `/mcp/*` once the gate has named the principal
/// (`web/api.py` forwards them to the SDK's Starlette app).
pub async fn handle(
    app: &Arc<crate::http::App>,
    principal: &str,
    path: &str,
    method: &str,
    headers: HeaderMap,
    raw_query: Option<&str>,
    body: &mut crate::http::RequestBody,
) -> Response {
    let body = match read_body(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    if path != "/mcp" {
        if path.trim_end_matches('/') == "/mcp" {
            // Starlette's redirect_slashes: same scheme and Host, the path
            // with its trailing slashes stripped.
            let host = latin1(&headers, "host").unwrap_or_default();
            let query = raw_query.map(|q| format!("?{q}")).unwrap_or_default();
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::TEMPORARY_REDIRECT;
            if let Ok(v) = HeaderValue::from_str(&format!("http://{host}/mcp{query}")) {
                r.headers_mut().insert(header::LOCATION, v);
            }
            return r;
        }
        let mut r = Response::new(Body::from("Not Found"));
        *r.status_mut() = StatusCode::NOT_FOUND;
        r.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        return r;
    }
    let state = &app.mcp;
    let method = Method::from_bytes(method.as_bytes()).unwrap_or(Method::GET);

    // Era routing (`StreamableHTTPSessionManager._handle_request`): a
    // protocol-version header outside the handshake versions belongs to the
    // 2026-07-28 stateless era. Its
    // handler (`handle_modern_request`) runs the transport check first.
    if let Some(pv) = latin1(&headers, "mcp-protocol-version")
        && !HANDSHAKE_VERSIONS.contains(&pv.as_str())
    {
        if let Some(r) = security(state, &method, &headers)
            && !crate::mutants::active("mcp-era-skips-security")
        {
            return r;
        }
        return modern::handle(app, principal, method, headers, body).await;
    }

    let supplied = latin1(&headers, "mcp-session-id");
    let (sid, known) = match supplied {
        Some(s) => match state.lookup(&s, principal) {
            Lookup::Live => (s, true),
            Lookup::Unknown => {
                return rpc_http_error(404, INVALID_REQUEST, "Session not found", None);
            }
        },
        None => {
            // A new transport under a fresh id, registered before its first
            // request is even checked (the manager's new-session path).
            let sid = uuid::Uuid::new_v4().simple().to_string();
            state.register(&sid, principal);
            (sid, false)
        }
    };
    let opening = (!known).then(|| Opening {
        state,
        sid: sid.clone(),
        established: false,
    });
    if let Some(r) = security(state, &method, &headers) {
        return r;
    }
    // A DELETE racing this request forgot the session after its lookup: the
    // transport refuses it after security and before the method
    // (streamable_http.py:506-516).
    if known && matches!(state.lookup(&sid, principal), Lookup::Unknown) {
        return rpc_http_error(
            404,
            INVALID_REQUEST,
            "Not Found: Session has been terminated",
            Some(&sid),
        );
    }
    let response = match method {
        Method::POST => post(app, principal, &sid, known, headers, body).await,
        Method::GET => get(app, &sid, known, &headers),
        Method::DELETE if !known => rpc_http_error(
            400,
            INVALID_REQUEST,
            "Bad Request: Missing session ID",
            Some(&sid),
        ),
        Method::DELETE => {
            if !crate::mutants::active("mcp-delete-keeps-session") {
                state.forget(&sid);
            }
            json_bytes(200, Vec::new(), Some(&sid))
        }
        _ => {
            let mut r = rpc_http_error(405, INVALID_REQUEST, "Method Not Allowed", Some(&sid));
            r.headers_mut()
                .insert(header::ALLOW, HeaderValue::from_static("GET, POST, DELETE"));
            r
        }
    };
    if let Some(opening) = opening {
        opening.settle(response.status());
    }
    response
}

fn get(app: &Arc<crate::http::App>, sid: &str, known: bool, headers: &HeaderMap) -> Response {
    let state = &app.mcp;
    if !accepts(headers).1 {
        return rpc_http_error(
            406,
            INVALID_REQUEST,
            "Not Acceptable: Client must accept text/event-stream",
            Some(sid),
        );
    }
    if !known {
        return rpc_http_error(
            400,
            INVALID_REQUEST,
            "Bad Request: Missing session ID",
            Some(sid),
        );
    }
    let (tx, mut rx) = mpsc::channel::<Bytes>(16);
    let (cancel, mut cancelled) = watch::channel(());
    {
        let mut s = state.sessions.lock().expect("sessions lock");
        let Some(entry) = s.live.get_mut(sid) else {
            // Terminated between the lookup and here.
            drop(s);
            return rpc_http_error(
                404,
                INVALID_REQUEST,
                "Not Found: Session has been terminated",
                Some(sid),
            );
        };
        if entry
            .stream
            .as_ref()
            .is_some_and(|stream| !stream.tx.is_closed())
        {
            drop(s);
            return rpc_http_error(
                409,
                INVALID_REQUEST,
                "Conflict: Only one SSE stream is allowed per session",
                Some(sid),
            );
        }
        entry.stream = Some(StandaloneStream { tx, cancel });
    }
    let (ended, ended_sid) = (app.clone(), sid.to_owned());
    let stream = async_stream(move |yield_tx| async move {
        let mut ping =
            tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
        // Cancellation surrounds downstream sends too: an unpolled HTTP
        // body must not keep DELETE waiting on a full notification queue.
        tokio::select! {
            _ = cancelled.changed() => {},
            _ = async {
                loop {
                    tokio::select! {
                        msg = rx.recv() => match msg {
                            Some(b) => if yield_tx.send(Ok(b)).await.is_err() { break },
                            None => break,
                        },
                        _ = ping.tick() => if yield_tx.send(Ok(sse_ping())).await.is_err() { break },
                        _ = yield_tx.closed() => break,
                    }
                }
            } => {},
        }
        ended.mcp.touch(&ended_sid);
    });
    let mut r = Response::new(Body::from_stream(stream));
    sse_headers(&mut r, sid);
    r
}

/// A response body fed by a producer task.
fn async_stream<F, Fut>(
    producer: F,
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send
where
    F: FnOnce(mpsc::Sender<Result<Bytes, std::io::Error>>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(producer(tx));
    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
}

enum Message {
    Request {
        id: Value,
        method: String,
        params: Map<String, Value>,
    },
    Notification {
        method: String,
        params: Map<String, Value>,
    },
    /// Client responses are acknowledged and dropped.
    Other,
}

/// A JSON-RPC request id as the SDK's union takes it: a string or an
/// integer (a float, even `2.0`, makes the message a notification).
fn request_id(v: &Value) -> Option<Value> {
    match v {
        Value::String(_) => Some(v.clone()),
        Value::Number(n)
            if n.to_string()
                .trim_start_matches('-')
                .bytes()
                .all(|b| b.is_ascii_digit()) =>
        {
            Some(v.clone())
        }
        _ => None,
    }
}

/// `jsonrpc_message_adapter`: request, then notification (any id is
/// ignored), then response, then error; `params` must be an object when
/// present, `result` an object, `error` an object with code and message.
fn classify(v: &Value) -> Option<Message> {
    let o = v.as_object()?;
    if o.get("jsonrpc")? != "2.0" {
        return None;
    }
    let params_ok = match o.get("params") {
        None | Some(Value::Null) | Some(Value::Object(_)) => true,
        Some(_) => false,
    };
    if let Some(Value::String(m)) = o.get("method") {
        if !params_ok {
            return None;
        }
        let params = o
            .get("params")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(id) = o.get("id").and_then(request_id) {
            return Some(Message::Request {
                id,
                method: m.clone(),
                params,
            });
        }
        return Some(Message::Notification {
            method: m.clone(),
            params,
        });
    }
    let id_ok = o.get("id").and_then(request_id).is_some();
    if id_ok && o.get("result").is_some_and(Value::is_object) {
        return Some(Message::Other);
    }
    let error_ok = o.get("error").and_then(Value::as_object).is_some_and(|e| {
        e.get("code")
            .is_some_and(|c| request_id(c).is_some_and(|c| c.is_number()))
            && e.get("message").is_some_and(Value::is_string)
    });
    if (id_ok || o.get("id").is_some_and(Value::is_null)) && error_ok {
        return Some(Message::Other);
    }
    None
}

async fn post(
    app: &Arc<crate::http::App>,
    principal: &str,
    sid: &str,
    known: bool,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (json_ok, sse_ok) = accepts(&headers);
    if !(json_ok && sse_ok) {
        return rpc_http_error(
            406,
            INVALID_REQUEST,
            "Not Acceptable: Client must accept both application/json and text/event-stream",
            Some(sid),
        );
    }
    let ctype = latin1(&headers, "content-type").unwrap_or_default();
    let ctype_ok = ctype
        .split(';')
        .next()
        .unwrap_or("")
        .split(',')
        .any(|p| p.trim() == "application/json");
    if !ctype_ok {
        return rpc_http_error(
            415,
            INVALID_REQUEST,
            "Unsupported Media Type: Content-Type must be application/json",
            Some(sid),
        );
    }
    let parsed = std::str::from_utf8(&body)
        .map_err(|error| error.to_string())
        .and_then(|text| crate::http::parse_body_json(text).map_err(|error| error.to_string()));
    let raw: Value = match parsed {
        Ok(v) if validation::number_out_of_range(&v) => {
            return rpc_http_error(
                400,
                PARSE_ERROR,
                "Parse error: number out of range",
                Some(sid),
            );
        }
        Ok(v) => v,
        Err(e) => {
            return rpc_http_error(400, PARSE_ERROR, &format!("Parse error: {e}"), Some(sid));
        }
    };
    let Some(message) = classify(&raw) else {
        return rpc_http_error(
            400,
            INVALID_PARAMS,
            "Validation error: not a JSON-RPC 2.0 message",
            Some(sid),
        );
    };
    let is_init = matches!(&message, Message::Request { method, .. } if method == "initialize");
    if !is_init && !known {
        return rpc_http_error(
            400,
            INVALID_REQUEST,
            "Bad Request: Missing session ID",
            Some(sid),
        );
    }
    let (id, method, params) = match message {
        Message::Request { id, method, params } => (id, method, params),
        Message::Notification { method, params } => {
            if method == "notifications/cancelled"
                && !crate::mutants::active("mcp-cancel-ignored")
                && let Some(id) = params.get("requestId")
            {
                app.mcp.requests.cancel(sid, id);
            }
            if validation::notification(&method, &Value::Object(params))
                && method == "notifications/initialized"
            {
                app.mcp.mark_ready(sid);
            }
            return json_bytes(202, Vec::new(), Some(sid));
        }
        Message::Other => return json_bytes(202, Vec::new(), Some(sid)),
    };
    // The call runs as its own task, so a client that drops the connection
    // does not cancel a tool body mid-write (Python runs bodies on worker
    // threads that a disconnect does not stop).
    let pending = app.mcp.requests.start(sid, &id);
    let interruptible = method != "tools/call"
        || params.get("name").and_then(Value::as_str) == Some("memory_toolset");
    let work = tokio::spawn(pending.run(
        id.clone(),
        interruptible,
        respond(
            app.clone(),
            principal.to_string(),
            sid.to_string(),
            headers,
            id,
            method,
            params,
        ),
    ));
    let stream = async_stream(move |tx| async move {
        tokio::pin!(work);
        let mut ping =
            tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
        let data = loop {
            tokio::select! {
                data = &mut work => break data,
                _ = ping.tick() => if tx.send(Ok(sse_ping())).await.is_err() { return },
            }
        };
        if let Ok(data) = data {
            let _ = tx.send(Ok(sse_event(&data))).await;
        }
    });
    let mut r = Response::new(Body::from_stream(stream));
    sse_headers(&mut r, sid);
    r
}

fn rpc_result(id: &Value, result_json: &str) -> String {
    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result_json}}}")
}

fn rpc_error(id: &Value, code: i64, message: &str, data: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message, "data": data}})
        .to_string()
}

fn invalid_params(id: &Value) -> String {
    rpc_error(id, INVALID_PARAMS, "Invalid request parameters", json!(""))
}

fn has_handler(method: &str) -> bool {
    matches!(
        method,
        "initialize"
            | "ping"
            | "tools/list"
            | "tools/call"
            | "prompts/list"
            | "prompts/get"
            | "resources/list"
            | "resources/templates/list"
            | "resources/read"
    )
}

/// The SDK validates spec fields, then registered handler fields. Unknown
/// methods fall through to lookup without parameter validation.
fn params_valid(method: &str, p: &Map<String, Value>) -> bool {
    validation::request(method, &Value::Object(p.clone()), has_handler(method))
}

async fn respond(
    app: Arc<crate::http::App>,
    principal: String,
    sid: String,
    headers: HeaderMap,
    id: Value,
    method: String,
    params: Map<String, Value>,
) -> String {
    let state = &app.mcp;
    if validation::has_untrusted_state(&method, &params) {
        return rpc_error(
            &id,
            INVALID_PARAMS,
            "Invalid or expired requestState",
            json!({"reason":"invalid_request_state"}),
        );
    }
    if !params_valid(&method, &params) {
        return invalid_params(&id);
    }
    if !has_handler(&method) {
        return rpc_error(&id, METHOD_NOT_FOUND, "Method not found", json!(method));
    }
    if method == "initialize" {
        return match initialize_result(&params) {
            Some(r) => {
                state.mark_ready(&sid);
                rpc_result(&id, &r)
            }
            None => invalid_params(&id),
        };
    }
    if method != "ping" && !state.is_ready(&sid) {
        // The runner's initialization gate.
        return invalid_params(&id);
    }
    method_response(&app, &principal, &sid, &headers, &id, &method, &params).await
}

/// Handler dispatch after the era-specific envelope and parameter checks.
async fn method_response(
    app: &Arc<crate::http::App>,
    principal: &str,
    sid: &str,
    headers: &HeaderMap,
    id: &Value,
    method: &str,
    params: &Map<String, Value>,
) -> String {
    let state = &app.mcp;
    match method {
        "ping" => rpc_result(id, "{}"),
        "tools/list" => {
            let key = identity::tier_key(principal, headers);
            let tier = state.resolve_tier(&app.store, principal, key.as_deref());
            rpc_result(id, &catalogue::list_result(tier))
        }
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let args = params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let result = call_tool(app, principal, sid, headers, name, &args).await;
            rpc_result(id, &result.to_string())
        }
        "prompts/list" => rpc_result(id, "{\"prompts\":[]}"),
        "resources/list" => rpc_result(id, "{\"resources\":[]}"),
        "resources/templates/list" => rpc_result(id, "{\"resourceTemplates\":[]}"),
        "prompts/get" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": 0, "message": format!("Unknown prompt: {name}")}})
                .to_string()
        }
        "resources/read" => {
            let uri = params
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default();
            rpc_error(
                id,
                INVALID_PARAMS,
                &format!("Unknown resource: {uri}"),
                json!({"uri": uri}),
            )
        }
        _ => rpc_error(id, METHOD_NOT_FOUND, "Method not found", json!(method)),
    }
}

/// `InitializeResult` for valid `InitializeRequestParams`; none otherwise.
fn initialize_result(p: &Map<String, Value>) -> Option<String> {
    let version = p.get("protocolVersion")?.as_str()?;
    p.get("capabilities")?.as_object()?;
    let info = p.get("clientInfo")?.as_object()?;
    info.get("name")?.as_str()?;
    info.get("version")?.as_str()?;
    let negotiated = if HANDSHAKE_VERSIONS.contains(&version) {
        version
    } else {
        LATEST_HANDSHAKE
    };
    Some(
        json!({
            "capabilities": {"experimental": {}, "prompts": {"listChanged": false},
                             "resources": {"listChanged": false, "subscribe": false},
                             "tools": {"listChanged": true}},
            "instructions": INSTRUCTIONS,
            "protocolVersion": negotiated,
            "serverInfo": {"name": "Pseudolife Memory", "version": ""},
        })
        .to_string(),
    )
}

/// One `tools/call`: the CallToolResult object.
async fn call_tool(
    app: &Arc<crate::http::App>,
    principal: &str,
    sid: &str,
    headers: &HeaderMap,
    name: &str,
    args: &Map<String, Value>,
) -> Value {
    if catalogue::find(name).is_none() {
        return envelope::unknown_tool(name);
    }
    if app.service.config.read_only && !shadow_read_tool(name, args) {
        return envelope::error_result(&json!({
            "error": "read_only_shadow", "message": crate::service::READ_ONLY_MESSAGE
        }));
    }
    // Binding precedes the body, so a refused argument answers the same
    // whether or not the body has landed (`binding.rs`).
    let bound = match binding::tool(name)
        .expect("every catalogue tool has a binding")
        .bind(name, args)
    {
        Ok(bound) => bound,
        Err(payload) => return envelope::error_result(&payload),
    };
    let state = &app.mcp;
    if name == "memory_toolset" {
        let action = match bound["action"].as_str() {
            Some("expand") => toolset::Action::Expand,
            Some("collapse") => toolset::Action::Collapse,
            _ => toolset::Action::Status,
        };
        let key = identity::tier_key(principal, headers);
        let (out, changed) = toolset::run(state, &app.store, action, principal, key.as_deref());
        if changed {
            state
                .notify(
                    sid,
                    &json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
                )
                .await;
        }
        return envelope::success_result(&out);
    }
    let Some(body) = dispatch::registry().get(name) else {
        return envelope::error_result(&dispatch::not_implemented(name));
    };
    let ident = identity::call_identity(principal, headers);
    let call = body(
        app,
        dispatch::ToolCall {
            args: &bound,
            ident: &ident,
        },
    );
    let outcome = guarded(name, call).await;
    match outcome {
        Ok(v) => envelope::success_result(&v),
        Err(e) => envelope::error_result(&envelope::error_payload(name, &e)),
    }
}

/// A panicking body answers internal_error, as Python's offload wrapper
/// turns any exception into one, instead of dropping the response.
async fn guarded(name: &str, call: dispatch::ToolFuture<'_>) -> dispatch::ToolResult {
    match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(call)).await {
        Ok(outcome) => outcome,
        Err(_) => Err(dispatch::ToolError::Internal(anyhow::anyhow!(
            "tool {name} panicked"
        ))),
    }
}

/// Explicit allowlist: new tools are refused until their state writes are
/// audited. Board reads also settle leases/mail, so are not pure reads.
fn shadow_read_tool(name: &str, args: &Map<String, Value>) -> bool {
    match name {
        "memory_search"
        | "memory_recent"
        | "memory_stats"
        | "memory_get"
        | "memory_fact_get"
        | "memory_history"
        | "memory_world_search"
        | "memory_lesson_search"
        | "memory_graph"
        | "memory_recall"
        | "memory_episode_summary"
        | "memory_consolidation_candidates"
        | "document_search" => true,
        "memory_toolset" => {
            args.get("action")
                .and_then(Value::as_str)
                .unwrap_or("status")
                == "status"
        }
        _ => false,
    }
}

#[cfg(test)]
mod sessions {
    use super::*;

    #[tokio::test]
    async fn shadow_refuses_every_mutating_catalogue_tool_before_binding() {
        let service = Arc::new(crate::service::Service::new(
            crate::config::Config {
                read_only: true,
                ..Default::default()
            },
            crate::config::DaemonEnv::from_env(&|_| None).unwrap(),
            std::path::PathBuf::from("unused"),
            String::new(),
            true,
        ));
        let store = Arc::new(crate::auth::PrincipalStore::new());
        let board = Arc::new(crate::board::Board::new(
            service.config.coordination.clone(),
            String::new(),
            service.clone(),
            store.clone(),
        ));
        let app = Arc::new(crate::http::App::new(
            service.clone(),
            crate::auth::EnvTokens {
                single: Some("fixture".into()),
                map: vec![],
            },
            store,
            None,
            board,
        ));
        for tool in catalogue::tools() {
            if shadow_read_tool(&tool.name, &Map::new()) {
                continue;
            }
            let out = call_tool(
                &app,
                "default",
                "fixture",
                &HeaderMap::new(),
                &tool.name,
                &Map::new(),
            )
            .await;
            assert!(
                out.to_string().contains("read_only_shadow"),
                "{}: {out}",
                tool.name
            );
            assert!(out.to_string().contains("active writer"));
        }
        assert!(service.snapshot().storage.is_none());
        assert!(shadow_read_tool("memory_graph", &Map::new()));
        assert!(!shadow_read_tool("future_unreviewed_tool", &Map::new()));
    }

    fn app() -> Arc<crate::http::App> {
        let service = Arc::new(crate::service::Service::new(
            crate::config::Config::default(),
            crate::config::DaemonEnv::from_env(&|_| None).unwrap(),
            std::path::PathBuf::from("unused"),
            "postgresql://unused@127.0.0.1:1/pl_cf_w2g_unused".into(),
            true,
        ));
        let store = Arc::new(crate::auth::PrincipalStore::new());
        let board = Arc::new(crate::board::Board::new(
            service.config.coordination.clone(),
            "postgresql://unused@127.0.0.1:1/pl_cf_w2g_unused".into(),
            service.clone(),
            store.clone(),
        ));
        let mut app = crate::http::App::new(
            service,
            crate::auth::EnvTokens {
                single: Some("fixture".into()),
                map: vec![],
            },
            store,
            None,
            board,
        );
        app.mcp = McpState::new(Tier::Core, HashMap::new(), true);
        Arc::new(app)
    }

    async fn ping_message(body: &str) -> Response {
        let app = app();
        app.mcp.register("s", "caller");
        app.mcp.mark_ready("s");
        let mut headers = HeaderMap::new();
        headers.insert(
            "accept",
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        post(
            &app,
            "caller",
            "s",
            true,
            headers,
            Bytes::copy_from_slice(body.as_bytes()),
        )
        .await
    }

    #[tokio::test]
    async fn arbitrary_width_integer_ids_remain_requests() {
        for id in ["18446744073709551616", "-18446744073709551617"] {
            let body = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping","params":{{}}}}"#);
            let response = ping_message(&body).await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(
                text.contains(&format!(r#""id":{id},"result":{{}}"#)),
                "{text}"
            );
        }
        for id in ["2.0", "2e0"] {
            let body = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#);
            assert_eq!(ping_message(&body).await.status(), StatusCode::ACCEPTED);
        }
    }

    #[tokio::test]
    async fn reserved_number_object_keys_remain_params() {
        for params in [
            r#"{"$serde_json::private::Number":"1"}"#,
            r#"{"$serde_json::private::Number":"1","other":true}"#,
        ] {
            let body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"ping","params":{params}}}"#);
            let response = ping_message(&body).await;
            assert_eq!(response.status(), StatusCode::OK, "{params}");
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            assert!(
                std::str::from_utf8(&bytes)
                    .unwrap()
                    .contains(r#""result":{}"#)
            );
        }
    }

    #[tokio::test]
    async fn modern_refusal_validates_ids_before_the_envelope() {
        for (body, expected_id) in [
            (
                r#"{"jsonrpc":"2.0","method":"tools/list","$serde_json::private::Number":"1","id":7}"#,
                "7",
            ),
            (r#"{"id":{"$serde_json::private::Number":"1"}}"#, "null"),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::ACCEPT,
                HeaderValue::from_static("application/json, text/event-stream"),
            );
            headers.insert(
                "mcp-protocol-version",
                HeaderValue::from_static("2026-07-28"),
            );
            let response = modern::handle(
                &app(),
                "caller",
                Method::POST,
                headers,
                Bytes::copy_from_slice(body.as_bytes()),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let value = crate::http::parse_body_json(std::str::from_utf8(&bytes).unwrap()).unwrap();
            assert_eq!(value["id"].to_string(), expected_id);
        }
    }

    #[tokio::test]
    async fn untrusted_request_state_refuses_before_tier_change() {
        let app = app();
        app.mcp.register("s", "caller");
        app.mcp.mark_ready("s");
        let params = json!({"name":"memory_toolset", "arguments":{"action":"expand"},
            "requestState":"not-a-sealed-token"});
        let value: Value = serde_json::from_str(
            &respond(
                app.clone(),
                "caller".into(),
                "s".into(),
                HeaderMap::new(),
                json!(1),
                "tools/call".into(),
                params.as_object().unwrap().clone(),
            )
            .await,
        )
        .unwrap();
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
        assert_eq!(value["error"]["data"]["reason"], "invalid_request_state");
        assert_eq!(
            app.mcp.resolve_tier(&app.store, "caller", Some("caller")),
            Tier::Core
        );
    }

    #[tokio::test]
    async fn malformed_initialized_notification_keeps_gate_closed() {
        let app = app();
        app.mcp.register("s", "caller");
        let mut headers = HeaderMap::new();
        headers.insert(
            "accept",
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        let response = post(
            &app,
            "caller",
            "s",
            true,
            headers,
            Bytes::from_static(
                br#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{"_meta":5}}"#,
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert!(!app.mcp.is_ready("s"));
    }

    #[tokio::test]
    async fn overflow_json_floats_reach_valid_toolset_dispatch() {
        for literal in ["1e400", "-1e400", "9e999", "-9e999"] {
            let app = app();
            app.mcp.register("s", "caller");
            app.mcp.mark_ready("s");
            let text = format!(
                r#"{{"name":"memory_toolset","arguments":{{"action":"expand"}},"inputResponses":{{"k":{{"action":"accept","content":{{"x":{literal}}}}}}}}}"#
            );
            let params = crate::http::parse_body_json(&text).unwrap();
            let response: Value = serde_json::from_str(
                &respond(
                    app.clone(),
                    "caller".into(),
                    "s".into(),
                    HeaderMap::new(),
                    json!(1),
                    "tools/call".into(),
                    params.as_object().unwrap().clone(),
                )
                .await,
            )
            .unwrap();
            assert!(response.get("result").is_some(), "{literal}: {response}");
            assert_eq!(
                app.mcp.resolve_tier(&app.store, "caller", Some("caller")),
                Tier::Full
            );
        }
    }

    async fn assert_sdk_ttl_rule(ttl: String, accepted: bool) {
        let app = app();
        app.mcp.register("s", "caller");
        app.mcp.mark_ready("s");
        let params = json!({"name":"memory_toolset", "arguments":{"action":"expand"},
                "task":{"ttl":ttl}});
        let value: Value = serde_json::from_str(
            &respond(
                app.clone(),
                "caller".into(),
                "s".into(),
                HeaderMap::new(),
                json!(1),
                "tools/call".into(),
                params.as_object().unwrap().clone(),
            )
            .await,
        )
        .unwrap();
        assert_eq!(
            value.get("error").is_none(),
            accepted,
            "ttl length {}",
            ttl.len()
        );
        assert_eq!(
            app.mcp.resolve_tier(&app.store, "caller", Some("caller")),
            if accepted { Tier::Full } else { Tier::Core }
        );
    }

    #[tokio::test]
    async fn sdk_integer_ttl_signed_limit_preserves_tier() {
        assert_sdk_ttl_rule(format!("-{}", "1".repeat(4300)), false).await;
    }

    #[tokio::test]
    async fn sdk_integer_ttl_zero_minus_coercion_expands_tier() {
        assert_sdk_ttl_rule("0-1".into(), true).await;
    }

    #[tokio::test]
    async fn malformed_task_refuses_before_tier_change() {
        let app = app();
        app.mcp.register("s", "caller");
        app.mcp.mark_ready("s");
        let params = json!({"name":"memory_toolset", "arguments":{"action":"expand"},
            "task":{"ttl":"bad"}});
        let value: Value = serde_json::from_str(
            &respond(
                app.clone(),
                "caller".into(),
                "s".into(),
                HeaderMap::new(),
                json!(1),
                "tools/call".into(),
                params.as_object().unwrap().clone(),
            )
            .await,
        )
        .unwrap();
        assert_eq!(value["error"]["code"], INVALID_PARAMS);
        assert_eq!(
            app.mcp.resolve_tier(&app.store, "caller", Some("caller")),
            Tier::Core
        );
    }

    #[tokio::test]
    async fn malformed_client_info_keeps_gate_closed() {
        for info in [
            json!({"name":"fixture","version":"1","title":1}),
            json!({"name":"fixture","version":"1","icons":"bad"}),
        ] {
            let app = app();
            app.mcp.register("s", "caller");
            let params =
                json!({"protocolVersion":"2025-11-25", "capabilities":{},"clientInfo":info});
            let value: Value = serde_json::from_str(
                &respond(
                    app.clone(),
                    "caller".into(),
                    "s".into(),
                    HeaderMap::new(),
                    json!(1),
                    "initialize".into(),
                    params.as_object().unwrap().clone(),
                )
                .await,
            )
            .unwrap();
            assert_eq!(value["error"]["code"], INVALID_PARAMS);
            assert!(!app.mcp.is_ready("s"));
        }
    }

    #[tokio::test]
    async fn metadata_validation_follows_method_dispatch_order() {
        for ready in [false, true] {
            for (method, params, expected) in [
                (
                    "resources/subscribe",
                    json!({"uri":"x", "_meta":{"progressToken":null}}),
                    METHOD_NOT_FOUND,
                ),
                (
                    "resources/unsubscribe",
                    json!({"uri":"x", "_meta":{"progressToken":null}}),
                    METHOD_NOT_FOUND,
                ),
                (
                    "unknown/method",
                    json!({"_meta":{"progressToken":[]}}),
                    METHOD_NOT_FOUND,
                ),
                ("unknown/method", json!({"_meta":[]}), METHOD_NOT_FOUND),
                (
                    "resources/subscribe",
                    json!({"uri":"x", "_meta":{"progressToken":[]}}),
                    INVALID_PARAMS,
                ),
                (
                    "tools/list",
                    json!({"_meta":{"progressToken":null}}),
                    INVALID_PARAMS,
                ),
                (
                    "ping",
                    json!({"_meta":{"progressToken":null}}),
                    INVALID_PARAMS,
                ),
            ] {
                let app = app();
                app.mcp.register("s", "caller");
                if ready {
                    app.mcp.mark_ready("s");
                }
                let result = respond(
                    app,
                    "caller".into(),
                    "s".into(),
                    HeaderMap::new(),
                    json!(1),
                    method.into(),
                    params.as_object().unwrap().clone(),
                )
                .await;
                let value: Value = serde_json::from_str(&result).unwrap();
                assert_eq!(
                    value["error"]["code"], expected,
                    "{method}, ready={ready}: {result}"
                );
            }
        }
    }

    #[tokio::test]
    async fn invalid_metadata_refuses_before_toolset_mutation() {
        for token in [
            Value::Null,
            json!([]),
            json!({}),
            json!(1.5),
            json!(1e20),
            json!(9223372036854775808.0),
            json!(-9223372036854775808.0),
        ] {
            let app = app();
            app.mcp.register("s", "caller");
            app.mcp.mark_ready("s");
            let params = json!({"name":"memory_toolset", "arguments":{"action":"expand"},
                "_meta":{"progressToken":token}});
            let result = respond(
                app.clone(),
                "caller".into(),
                "s".into(),
                HeaderMap::new(),
                json!(1),
                "tools/call".into(),
                params.as_object().unwrap().clone(),
            )
            .await;
            let value: Value = serde_json::from_str(&result).unwrap();
            assert_eq!(value["error"]["code"], INVALID_PARAMS, "{result}");
            assert_eq!(
                app.mcp.resolve_tier(&app.store, "caller", Some("caller")),
                Tier::Core
            );
        }
        for meta in [
            json!({"progressToken":9223372036854774784.0}),
            json!({"progressToken":-9223372036854774784.0}),
            crate::http::parse_body_json(r#"{"progressToken":100000000000000000000}"#).unwrap(),
            json!({"progressToken":true}),
            json!({"progressToken":1}),
            json!({"progressToken":1.0}),
            json!({"progressToken":"x"}),
            json!({"vendor":[]}),
            json!({"progress_token":[]}),
            json!({"io.modelcontextprotocol/related-task":[]}),
        ] {
            let params =
                json!({"name":"memory_toolset", "arguments":{"action":"expand"}, "_meta":meta});
            assert!(
                params_valid("tools/call", params.as_object().unwrap()),
                "{params}"
            );
        }
    }

    #[tokio::test]
    async fn initialization_capabilities_control_the_ready_gate() {
        for (caps, valid) in [
            (json!({"vendorFlag": true}), true),
            (json!({"roots": {"listChanged": []}}), false),
            (json!({"roots": {"listChanged": "yes"}}), true),
            (json!({"experimental": {"vendor": true}}), false),
            (json!({"sampling": {"tools": 1}}), false),
            (
                json!({"tasks": {"requests": {"sampling": {"createMessage": []}}}}),
                false,
            ),
        ] {
            let app = app();
            app.mcp.register("s", "caller");
            let params = json!({"protocolVersion": "2025-11-25", "capabilities": caps,
                "clientInfo": {"name": "fixture", "version": "1"}});
            let init: Value = serde_json::from_str(
                &respond(
                    app.clone(),
                    "caller".into(),
                    "s".into(),
                    HeaderMap::new(),
                    json!(1),
                    "initialize".into(),
                    params.as_object().unwrap().clone(),
                )
                .await,
            )
            .unwrap();
            assert_eq!(init.get("result").is_some(), valid, "{caps}: {init}");
            let list: Value = serde_json::from_str(
                &respond(
                    app.clone(),
                    "caller".into(),
                    "s".into(),
                    HeaderMap::new(),
                    json!(2),
                    "tools/list".into(),
                    Map::new(),
                )
                .await,
            )
            .unwrap();
            assert_eq!(list.get("result").is_some(), valid, "{caps}: {list}");
        }
    }

    #[tokio::test]
    async fn stalled_get_notifications_are_bounded_and_cancelled() {
        for terminate in [false, true] {
            let app = app();
            app.mcp.register("s", "caller");
            let mut headers = HeaderMap::new();
            headers.insert("accept", HeaderValue::from_static("text/event-stream"));
            let response = get(&app, "s", true, &headers);
            assert_eq!(response.status(), StatusCode::OK);
            let worker_app = app.clone();
            let mut worker = tokio::spawn(async move {
                for i in 0..128 {
                    let args = json!({"action": if i % 2 == 0 { "expand" } else { "collapse" }});
                    call_tool(
                        &worker_app,
                        "caller",
                        "s",
                        &HeaderMap::new(),
                        "memory_toolset",
                        args.as_object().unwrap(),
                    )
                    .await;
                }
            });
            assert!(
                tokio::time::timeout(Duration::from_millis(100), &mut worker)
                    .await
                    .is_err(),
                "an unconsumed SSE stream must backpressure notification producers"
            );
            if terminate {
                app.mcp.forget("s");
                // Keep the body alive: DELETE itself must release the producer.
                tokio::time::timeout(Duration::from_secs(1), &mut worker)
                    .await
                    .unwrap()
                    .unwrap();
                drop(response);
            } else {
                drop(response);
                tokio::time::timeout(Duration::from_secs(1), &mut worker)
                    .await
                    .unwrap()
                    .unwrap();
            }
        }
    }

    #[test]
    fn a_forgotten_session_is_not_reopened() {
        let state = McpState::new(Tier::Core, HashMap::new(), true);
        state.register("s1", "caller");
        assert!(matches!(state.lookup("s1", "caller"), Lookup::Live));
        assert!(!state.is_ready("s1"));
        state.forget("s1");
        // An initialize or initialized notification racing the DELETE.
        state.mark_ready("s1");
        assert!(matches!(state.lookup("s1", "caller"), Lookup::Unknown));
    }

    #[test]
    fn an_opening_request_keeps_its_session_only_below_400() {
        let state = McpState::new(Tier::Core, HashMap::new(), true);
        for (sid, status, kept) in [
            ("ok", 200, true),
            ("accepted", 202, true),
            ("refused", 400, false),
            ("unacceptable", 406, false),
        ] {
            state.register(sid, "caller");
            Opening {
                state: &state,
                sid: sid.into(),
                established: false,
            }
            .settle(StatusCode::from_u16(status).unwrap());
            assert_eq!(
                matches!(state.lookup(sid, "caller"), Lookup::Live),
                kept,
                "{sid}"
            );
        }
        // Cancelled before any status: the guard drops unsettled.
        state.register("cancelled", "caller");
        drop(Opening {
            state: &state,
            sid: "cancelled".into(),
            established: false,
        });
        assert!(matches!(
            state.lookup("cancelled", "caller"),
            Lookup::Unknown
        ));
    }

    /// What a client gets for an unknown memory_outcome value: the binder's
    /// error result naming the accepted values, never a success, and before
    /// any state. The test holds the service mutex every initialization
    /// takes, so a call that reached the body's initialization could not
    /// answer on its first poll (no timer: polled once, it is ready or not).
    #[tokio::test]
    async fn an_unknown_outcome_is_an_error_result_before_any_state() {
        use futures::FutureExt;
        let app = crate::http::tests::mcp_refusal_app();
        let _held = app.service.hold_service_lock().await;
        let headers = HeaderMap::new();
        for refused in ["failed", "Success", ""] {
            let args = json!({"task": "deploy thing", "outcome": refused});
            let answer = call_tool(
                &app,
                "default",
                "fixture-session",
                &headers,
                "memory_outcome",
                args.as_object().unwrap(),
            )
            .now_or_never()
            .unwrap_or_else(|| panic!("{refused:?}: the refusal waited for initialization"));
            assert_eq!(answer["isError"], json!(true), "{refused:?}: {answer}");
            assert_eq!(
                answer["structuredContent"],
                json!({"error": "invalid_argument",
                       "message": "outcome: Input should be 'success', 'failure' or 'correction'",
                       "param": "outcome"}),
                "{refused:?}"
            );
        }
    }
    async fn as_principal(
        app: &Arc<crate::http::App>,
        who: &str,
        method: &str,
        sid: Option<&str>,
        body: &'static str,
    ) -> Response {
        let mut headers = HeaderMap::new();
        if let Some(sid) = sid {
            headers.insert("mcp-session-id", HeaderValue::from_str(sid).unwrap());
        }
        headers.insert(
            "accept",
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        let mut body = crate::http::RequestBody::new(Body::from(body));
        handle(app, who, "/mcp", method, headers, None, &mut body).await
    }

    const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}"#;
    const PING: &str = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;

    #[tokio::test]
    async fn a_session_answers_only_the_principal_that_opened_it() {
        let app = app();
        let opened = as_principal(&app, "alice", "POST", None, INITIALIZE).await;
        assert_eq!(opened.status(), 200);
        let sid = opened.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_owned();
        // Another principal holding the id finds no such session, whatever
        // it tries: a request, the event stream or ending the session.
        for (method, body) in [("POST", PING), ("GET", ""), ("DELETE", "")] {
            let refused = as_principal(&app, "bob", method, Some(&sid), body).await;
            assert_eq!(refused.status(), 404, "{method}");
        }
        // The opener's session is untouched and keeps working.
        let ping = as_principal(&app, "alice", "POST", Some(&sid), PING).await;
        assert_eq!(ping.status(), 200);
        let ended = as_principal(&app, "alice", "DELETE", Some(&sid), "").await;
        assert_eq!(ended.status(), 200);
        assert!(matches!(app.mcp.lookup(&sid, "alice"), Lookup::Unknown));
    }

    /// A state whose sessions are capped at `cap` per principal. The tests
    /// drive the clock forward from a captured start, never backwards,
    /// which a freshly booted Windows runner could not represent.
    fn capped(cap: usize) -> McpState {
        let state = McpState::new(Tier::Core, HashMap::new(), true);
        *state.sessions.lock().unwrap() = Sessions::new(SESSION_IDLE_TTL, cap);
        state
    }

    fn opened(state: &McpState, sid: &str, principal: &str, at: Instant) {
        state.register_at(sid, principal, at);
        state.admit(sid, at);
    }

    fn live(state: &McpState) -> usize {
        state.sessions.lock().unwrap().live.len()
    }

    fn open_stream(state: &McpState, sid: &str) -> (mpsc::Receiver<Bytes>, watch::Receiver<()>) {
        let (tx, rx) = mpsc::channel::<Bytes>(1);
        let (cancel, cancelled) = watch::channel(());
        state
            .sessions
            .lock()
            .unwrap()
            .live
            .get_mut(sid)
            .unwrap()
            .stream = Some(StandaloneStream { tx, cancel });
        (rx, cancelled)
    }

    #[test]
    fn an_idle_session_expires_unless_its_event_stream_is_open() {
        let state = capped(SESSION_CAP);
        let start = Instant::now();
        for sid in ["idle", "streaming", "recent"] {
            opened(&state, sid, "alice", start);
        }
        let _stream = open_stream(&state, "streaming");
        let later = start + SESSION_IDLE_TTL + Duration::from_secs(1);
        assert!(matches!(
            state.lookup_at("idle", "alice", later),
            Lookup::Unknown
        ));
        assert!(!state.sessions.lock().unwrap().live.contains_key("idle"));
        assert!(matches!(
            state.lookup_at("streaming", "alice", later),
            Lookup::Live
        ));
        // Just inside the TTL a quiet session is kept.
        let inside = start + SESSION_IDLE_TTL - Duration::from_secs(60);
        assert!(matches!(
            state.lookup_at("recent", "alice", inside),
            Lookup::Live
        ));
        // A use that sampled the clock earlier never moves it backwards.
        assert!(matches!(
            state.lookup_at("recent", "alice", start),
            Lookup::Live
        ));
        assert_eq!(
            state.sessions.lock().unwrap().live["recent"].last_used,
            inside
        );
    }

    #[test]
    fn past_its_cap_a_principal_loses_its_own_least_recently_used_session() {
        let state = capped(3);
        let start = Instant::now();
        // Bob's session is the oldest of all, and no one else's to evict.
        opened(&state, "bob", "bob", start);
        for (sid, at) in [("a", 10), ("b", 20), ("c", 30)] {
            opened(&state, sid, "alice", start + Duration::from_secs(at));
        }
        let now = start + Duration::from_secs(40);
        // Using `a` makes `b` alice's least recently used.
        assert!(matches!(state.lookup_at("a", "alice", now), Lookup::Live));
        // An opening request not yet established displaces nobody.
        state.register_at("d", "alice", now);
        assert_eq!(live(&state), 5);
        state.admit("d", now);
        assert_eq!(live(&state), 4);
        assert!(matches!(
            state.lookup_at("b", "alice", now),
            Lookup::Unknown
        ));
        for sid in ["a", "c", "d"] {
            assert!(
                matches!(state.lookup_at(sid, "alice", now), Lookup::Live),
                "{sid}"
            );
        }
        assert!(matches!(state.lookup_at("bob", "bob", now), Lookup::Live));
    }

    #[test]
    fn eviction_spares_sessions_that_are_streaming_or_mid_request() {
        let state = capped(3);
        let start = Instant::now();
        for (sid, at) in [("streaming", 1), ("busy", 2), ("idle", 3)] {
            opened(&state, sid, "alice", start + Duration::from_secs(at));
        }
        let _stream = open_stream(&state, "streaming");
        let _pending = state.requests.start("busy", &json!(1));
        // `idle` is the most recently used, but the only one with nothing
        // in flight.
        opened(&state, "new", "alice", start + Duration::from_secs(10));
        let now = start + Duration::from_secs(11);
        assert!(matches!(
            state.lookup_at("idle", "alice", now),
            Lookup::Unknown
        ));
        for sid in ["streaming", "busy", "new"] {
            assert!(
                matches!(state.lookup_at(sid, "alice", now), Lookup::Live),
                "{sid}"
            );
        }
    }

    #[test]
    fn admitting_a_session_sweeps_every_principals_expired_ones() {
        let state = capped(2);
        let start = Instant::now();
        opened(&state, "old", "alice", start);
        opened(
            &state,
            "kept",
            "alice",
            start + SESSION_IDLE_TTL - Duration::from_secs(60),
        );
        let later = start + SESSION_IDLE_TTL + Duration::from_secs(1);
        opened(&state, "bob", "bob", later);
        let s = state.sessions.lock().unwrap();
        assert!(!s.live.contains_key("old"), "the expired session was swept");
        assert!(s.live.contains_key("kept") && s.live.contains_key("bob"));
    }
}

#[cfg(test)]
mod goldens {
    //! Answers recorded with `harness/mcp_compare.py record` and distilled by
    //! `harness/mcp_goldens.py`, at first from the Python daemon. The list
    //! hashes follow every later edit of `tools.jsonl`.
    use super::*;
    use sha2::{Digest, Sha256};

    fn goldens() -> Value {
        serde_json::from_str(include_str!("../../harness/goldens/mcp.json")).unwrap()
    }

    fn harness_state() -> McpState {
        McpState::new(
            Tier::Core,
            tiers::parse_tier_map(Some("alice:minimal,bob:core,writer-m:minimal")),
            true,
        )
    }

    #[test]
    fn tier_lists_hash_to_the_oracle() {
        let g = goldens();
        for tier in tiers::LADDER {
            let got = hex::encode(Sha256::digest(catalogue::list_result(tier).as_bytes()));
            assert_eq!(got, g["list_sha256"][tier.name()], "{}", tier.name());
        }
    }

    #[test]
    fn initialize_results_match_the_oracle() {
        for (version, want) in goldens()["initialize"].as_object().unwrap() {
            let params = json!({"protocolVersion": version, "capabilities": {},
                                "clientInfo": {"name": "mcp", "version": "0.1.0"}});
            let params = params.as_object().unwrap();
            assert_eq!(
                initialize_result(params).unwrap(),
                want.as_str().unwrap(),
                "{version}"
            );
        }
    }

    /// memory_toolset's binding through the generic binder.
    fn toolset_action(args: &Map<String, Value>) -> Result<toolset::Action, Value> {
        let bound = binding::tool("memory_toolset")
            .unwrap()
            .bind("memory_toolset", args)?;
        Ok(match bound["action"].as_str() {
            Some("expand") => toolset::Action::Expand,
            Some("collapse") => toolset::Action::Collapse,
            _ => toolset::Action::Status,
        })
    }

    #[test]
    fn toolset_sequences_match_the_oracle() {
        let store = crate::auth::PrincipalStore::new();
        // One daemon, the identities in the recorded order: overrides one
        // identity leaves behind are part of what the next one sees.
        let state = harness_state();
        for ident in goldens()["toolset"].as_array().unwrap() {
            let principal = ident["principal"].as_str().unwrap();
            let mut headers = HeaderMap::new();
            if let Some(w) = ident["writer"].as_str() {
                headers.insert("x-pl-writer", w.parse().unwrap());
            }
            let key = identity::tier_key(principal, &headers);
            for step in ident["steps"].as_array().unwrap() {
                let args = step["args"].as_object().unwrap();
                let action = toolset_action(args).unwrap();
                let (out, _) = toolset::run(&state, &store, action, principal, key.as_deref());
                assert_eq!(
                    envelope::success_result(&out).to_string(),
                    step["result"].as_str().unwrap(),
                    "{principal} {args:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_panicking_body_answers_internal_error() {
        let call: dispatch::ToolFuture<'static> = Box::pin(async { panic!("body bug") });
        let err = guarded("memory_store", call).await.unwrap_err();
        assert_eq!(
            envelope::error_payload("memory_store", &err),
            json!({"error": "internal_error",
                   "message": "The server failed while running this call (the cause is in its log); retry once at most, then tell the user.",
                   "mutation": "unknown"})
        );
    }

    #[test]
    fn every_tools_binding_refusals_match_the_oracle() {
        for case in goldens()["tool_binding"].as_array().unwrap() {
            let name = case["tool"].as_str().unwrap();
            let args = case["args"].as_object().unwrap();
            let payload = binding::tool(name).unwrap().bind(name, args).unwrap_err();
            assert_eq!(
                envelope::error_result(&payload).to_string(),
                case["result"].as_str().unwrap(),
                "{name} {args:?}"
            );
        }
    }

    #[test]
    fn toolset_binding_refusals_match_the_oracle() {
        let g = goldens();
        for case in g["binding"].as_array().unwrap() {
            let args = case["args"].as_object().cloned().unwrap_or_default();
            let payload = toolset_action(&args).err().unwrap();
            assert_eq!(
                envelope::error_result(&payload).to_string(),
                case["result"].as_str().unwrap(),
                "{args:?}"
            );
        }
        assert_eq!(
            envelope::unknown_tool("no_such_tool").to_string(),
            g["unknown_tool"].as_str().unwrap()
        );
    }
}
