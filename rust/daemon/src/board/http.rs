//! The board's HTTP handlers, called by W1-A's gate (`crate::http`) once
//! its pre-handler steps have run: `POST /api/coordination/<action>` (spec
//! BT) and the four board hooks (spec BK1-BK3).

use super::error::{BoardError, rest_body, status_for};
use crate::auth::{self, Resolved};
use crate::http::App;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value};
use std::collections::HashMap;

/// `CHECKIN_TEXT` (`coordination.py:192-212`), pinned byte for byte.
pub const CHECKIN_TEXT: &str = "Pseudolife coordination: at the first task and on resume, use \
memory_agents(action=list) to check peers and memory_agents(action=update, \
project=<project>, task=<task>, status=<status>) to show your current scope. \
Then use memory_message(action=receive); read each full message and \
memory_message(action=ack, message_id=<id>) after reading. On a \
pending-message hint, receive again. Changed-message alerts are brief; \
receive is the source of full messages. If coordination tools are \
unavailable, say so and continue independently. When to send: Before using \
something shared (anything only one of you can use at a time, or that slows \
down for everyone), look for whoever holds it or has it booked. If someone \
does, message them that you are next and what you need, even when their \
status says when they expect to finish: a status line is not a queue. If \
the board shows it free, use it and say so in your status. Keep your \
status true: what you hold, what you are waiting on, when you expect to \
finish. A peer may not see mail until its next turn. Subagents never send \
board mail. A Claude Code subagent shares its parent's board address, so it \
only reads the board (list, receive without ack, memory_search); a Codex \
subagent has its own address and keeps its own status and mail. The board \
lists a session's subagents by itself; name yours with \
memory_agents(action=update, children=[...]) only if they do not appear.";

/// `PARK_GATE_MESSAGE` (`coordination.py:259-270`).
pub const PARK_GATE_MESSAGE: &str = "Before ending: update your board status with why you stopped and what you need \
(memory_agents update park_reason=... park_needs=... park_clear_by=... \
park_resume=...). Use done only when no follow-up is expected; urgent mail \
from the maintainer, the maintainer's conductor for the project or your named \
clearer still rings it. Waiting on a merge click or a review that may \
still bring fixes? Park needs_approval with park_clear_by set to the \
reviewer's agent id or maintainer, or waiting_peer. A park records intent; automatic wake requires \
a live listener. Check the sender's wake receipt; no_path means mail is \
queued for receive on a later turn. Claude Code's Stop hook keeps listening \
while this session stays open, and a Codex thread needs its doorbell active; \
without either, record that you are reachable on your next turn.";

/// `PARK_GATE_RUNG_MESSAGE`: the block for mail that rang after the park
/// and is not yet read and acknowledged (reason `rung_since_park`, #2393).
pub const PARK_GATE_RUNG_MESSAGE: &str = "Before ending: board mail rang for you after your last park and is not yet \
read and acknowledged. Read it with memory_message receive and ack: true, and act on it; \
receive again only while a page comes back full (as many messages as its limit, 50 by \
default). Your park stands; change it only if what you wait for changed (memory_agents \
update park_reason=... park_needs=... park_clear_by=... park_resume=...). If receive no \
longer returns that mail (it expired or was removed, read or not, or was acked unread), \
park again or refine the park to end the turn.";

/// `PARK_GATE_T3_MESSAGE`: the block for unread mail with a T3 ring this
/// turn must read (reasons `t3_mail` and, with the park ask after it,
/// `t3_mail_and_park`; spec 2026-12-09 board wake, §4.5).
pub const PARK_GATE_T3_MESSAGE: &str = "Before ending: board mail that rang this session is unread. \
Read it with memory_message receive and ack: true, and act on it.";

/// The Stop gate's turn tag (§4.5): `turn` (up to 12 digits), the marker's
/// `attachment` (32 lowercase hex) and its `generation` (a positive
/// integer, only beside an attachment). A malformed value is left out.
fn gate_tag(query: &HashMap<String, String>) -> crate::board::t3_ring::GateTag {
    let digits = |s: &String| {
        (!s.is_empty() && s.len() <= 12 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<i64>().ok())
            .flatten()
    };
    let attachment = query
        .get("attachment")
        .filter(|a| crate::board::t3::attachment_tag(a))
        .cloned();
    let generation = attachment
        .as_ref()
        .and(query.get("generation").and_then(digits))
        .filter(|g| *g >= 1);
    crate::board::t3_ring::GateTag {
        turn: query.get("turn").and_then(digits),
        attachment,
        generation,
    }
}

/// The request headers as `web/api.py` hands them to the board: names
/// lower-cased, values latin-1, the last of a repeated header winning.
pub fn header_dict(h: &HeaderMap) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (name, value) in h {
        out.insert(
            name.as_str().to_ascii_lowercase(),
            value.as_bytes().iter().map(|&b| b as char).collect(),
        );
    }
    out
}

fn json(status: u16, body: &Value) -> Response {
    crate::http::json_response(status, body)
}

fn refusal(e: &BoardError) -> Response {
    if let Some(text) = e.internal_log() {
        // Python logs the exception type only; the text can carry row
        // data, so it is printed only when a harness asks for it.
        if std::env::var_os("PSEUDOLIFE_DAEMON_DEBUG_BOARD").is_some() {
            eprintln!("coordination handler failed: {text}");
        } else {
            eprintln!("coordination handler failed (internal)");
        }
    }
    let r = e.public();
    json(status_for(&r.code), &rest_body(&r))
}

fn text(body: String, board: Option<String>) -> Response {
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = StatusCode::OK;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(state) = board {
        h.insert(
            "x-pl-board",
            HeaderValue::from_str(&state).expect("ASCII board state"),
        );
    }
    r
}

/// `authenticated_principal`: configured bearer auth is required.
pub fn authenticated_principal(
    app: &App,
    headers: &HashMap<String, String>,
) -> Result<String, BoardError> {
    if !app.env_tokens.configured() {
        return Err(BoardError::code("authentication_required"));
    }
    match auth::resolve(
        headers.get("authorization").map(String::as_str),
        &app.env_tokens,
        &app.store,
    ) {
        Resolved::Unavailable => Err(BoardError::code("principals_unavailable")),
        Resolved::None => Err(BoardError::code("unauthorized")),
        Resolved::Principal(p) => Ok(p),
    }
}

/// The `/mcp` mount's binding check (`web/api.py`, before the MCP app):
/// optional `X-PL-Bank` / `X-PL-Principal` headers must name the bearer's own
/// board context, else the coordination refusal answers in place of MCP.
pub async fn mcp_binding(app: &App, h: &HeaderMap) -> Option<Response> {
    let headers = header_dict(h);
    let checked: Result<(), BoardError> = async {
        let Some((bank, principal)) = super::dispatch::bound_identity(&headers)? else {
            return Ok(());
        };
        // Fail closed without a bearer, as `authenticated_principal` does.
        let caller = authenticated_principal(app, &headers)?;
        let context = app.board.binding_context(&headers, &caller).await?;
        let field = |key: &str| context.get(key).and_then(Value::as_str);
        if (field("bank_id"), field("principal")) != (Some(bank.as_str()), Some(principal.as_str()))
            && !crate::mutants::active("mcp-binding-open")
        {
            return Err(BoardError::code("bank_identity_mismatch"));
        }
        Ok(())
    }
    .await;
    checked.err().map(|e| refusal(&e))
}

/// `POST /api/coordination/<action>` after W1-A's body checks; `body` is
/// the parsed object (empty for an empty body).
pub async fn coordination(
    app: &App,
    path: &str,
    h: &HeaderMap,
    body: Map<String, Value>,
) -> Response {
    let headers = header_dict(h);
    let principal = match authenticated_principal(app, &headers) {
        Ok(p) => p,
        Err(e) => return refusal(&e),
    };
    let action = path.strip_prefix("/api/coordination/").unwrap_or("");
    match app.board.handle(action, body, &headers, &principal).await {
        Ok(result) => json(200, &result),
        Err(e) => refusal(&e),
    }
}

/// `GET /api/agents?view=coordination` after W1-A's gate (tokenless
/// already refused): the Console snapshot, refusals as the board's. A
/// Console session's principal (`session`, resolved by the gate) is used as
/// it is: `authenticated_principal` is the agent resolver, which refuses it.
pub async fn console(
    app: &App,
    h: &HeaderMap,
    params: &HashMap<String, String>,
    session: Option<&str>,
) -> Response {
    let headers = header_dict(h);
    let principal = match session {
        Some(principal) => principal.to_string(),
        None => match authenticated_principal(app, &headers) {
            Ok(p) => p,
            Err(e) => return refusal(&e),
        },
    };
    match app.board.console(&principal, params).await {
        Ok(result) => json(200, &result),
        Err(e) => refusal(&e),
    }
}

/// `POST /api/daemon-notice` after W1-A's gate (stored principals already
/// refused): a ValueError is a 400 with its text, as `web/api.py` answers.
pub async fn daemon_notice(app: &App, h: &HeaderMap, body: Map<String, Value>) -> Response {
    let headers = header_dict(h);
    let principal = authenticated_principal(app, &headers).unwrap_or_default();
    match app.board.daemon_notice_route(&principal, &body).await {
        Ok(result) => json(200, &result),
        Err(message) => json(400, &serde_json::json!({"error": message})),
    }
}

/// `unavailable_reason`: why this caller cannot use the board, without
/// storage I/O.
pub fn unavailable_reason(app: &App, headers: &HashMap<String, String>) -> Option<String> {
    board_principal(app, headers).err()
}

fn board_principal(app: &App, headers: &HashMap<String, String>) -> Result<String, String> {
    if !app.board.config.enabled {
        return Err("disabled".into());
    }
    let principal = match authenticated_principal(app, headers) {
        Ok(p) => p,
        Err(BoardError::Refused(r)) => return Err(r.code),
        Err(_) => return Err("coordination_unavailable".into()),
    };
    if !app.board.admitted(&principal) {
        return Err("principal_not_allowed".into());
    }
    Ok(principal)
}

/// `GET /api/hook/coordination-start` after the browser gate and the verb.
pub async fn hook_coordination_start(
    app: &App,
    h: &HeaderMap,
    params: &HashMap<String, String>,
) -> Response {
    let headers = header_dict(h);
    match board_principal(app, &headers) {
        Err(reason) => text(String::new(), Some(format!("off; reason={reason}"))),
        Ok(principal) => {
            let mut body = format!("{CHECKIN_TEXT}\n");
            if let Some(agent) = agent_param(params.get("agent"))
                && app.service.snapshot().storage.is_some()
            {
                body.push_str(
                    &super::conductor::brief(app.board.conductor_grants(&principal, agent)).await,
                );
            }
            text(body, Some("on".into()))
        }
    }
}

fn agent_param(agent: Option<&String>) -> Option<&str> {
    agent.map(String::as_str).filter(|a| {
        a.len() == 32
            && a.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Python `float(s)`: surrounding whitespace, single underscores between
/// digits, and the special spellings.
fn py_float(s: &str) -> Option<f64> {
    let t = super::text::py_strip(s);
    let chars: Vec<char> = t.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c == '_'
            && !(i > 0
                && i + 1 < chars.len()
                && chars[i - 1].is_ascii_digit()
                && chars[i + 1].is_ascii_digit())
        {
            return None;
        }
    }
    t.replace('_', "").parse::<f64>().ok()
}

/// `GET /api/hook/park-gate` for an authorized caller.
pub async fn hook_park_gate(app: &App, h: &HeaderMap, query: &HashMap<String, String>) -> Response {
    let allow = || text("allow\n".into(), None);
    let headers = header_dict(h);
    if unavailable_reason(app, &headers).is_some() {
        return allow();
    }
    let Some(agent) = agent_param(query.get("agent")) else {
        return allow();
    };
    let since = query
        .get("since")
        .and_then(|s| py_float(s))
        .filter(|s| (0.0..1e12).contains(s));
    let Ok(principal) = authenticated_principal(app, &headers) else {
        return allow();
    };
    let tag = gate_tag(query);
    let verdict = app.board.with_store(|store, client| {
        let agent = agent.to_string();
        Box::pin(async move {
            store
                .park_gate(client, &agent, &principal, since, &tag)
                .await
        })
    });
    match verdict.await {
        Ok(v) if v["gate"] == "block" => {
            let message = match v["reason"].as_str() {
                Some("rung_since_park") => PARK_GATE_RUNG_MESSAGE.to_string(),
                Some("t3_mail") => PARK_GATE_T3_MESSAGE.to_string(),
                Some("t3_mail_and_park") => {
                    format!("{PARK_GATE_T3_MESSAGE} Then: {PARK_GATE_MESSAGE}")
                }
                _ => PARK_GATE_MESSAGE.to_string(),
            };
            text(format!("block\n{message}\n"), None)
        }
        _ => allow(),
    }
}

/// `POST /api/hook/woke` for an authorized caller.
pub async fn hook_woke(app: &App, h: &HeaderMap, query: &HashMap<String, String>) -> Response {
    let headers = header_dict(h);
    if unavailable_reason(app, &headers).is_some() {
        return text(String::new(), None);
    }
    let Some(agent) = agent_param(query.get("agent")) else {
        return text(String::new(), None);
    };
    let Ok(principal) = authenticated_principal(app, &headers) else {
        return text(String::new(), None);
    };
    let agent = agent.to_string();
    let result = app
        .board
        .with_store(|store, client| {
            Box::pin(async move { store.woke(client, &agent, &principal).await })
        })
        .await;
    recorded(result)
}

/// `POST /api/hook/turn-end` for an authorized caller: the Stop hook's
/// fast path for a turn end (spec 2026-12-09 board wake, §4.5), sent only
/// when the marker says the row's T3 route is admitted. The daemon applies
/// it only for the row's current attachment; a lost or refused post is
/// repaired by the next heartbeat's relay, so the answer is ignored.
pub async fn hook_turn_end(app: &App, h: &HeaderMap, query: &HashMap<String, String>) -> Response {
    let headers = header_dict(h);
    if unavailable_reason(app, &headers).is_some() {
        return text(String::new(), None);
    }
    let Some(agent) = agent_param(query.get("agent")) else {
        return text(String::new(), None);
    };
    let Some(end) = turn_end_param(query) else {
        return text(String::new(), None);
    };
    let Ok(principal) = authenticated_principal(app, &headers) else {
        return text(String::new(), None);
    };
    let agent = agent.to_string();
    let result = app
        .board
        .with_store(|store, client| {
            Box::pin(async move { store.turn_end(client, &agent, &principal, &end).await })
        })
        .await;
    recorded(result)
}

/// The post's turn end: `attachment` (32 lowercase hex), `turn` (up to 12
/// digits), an optional `generation` (a positive integer) and `failure=1`.
/// Anything else is no record.
fn turn_end_param(query: &HashMap<String, String>) -> Option<crate::board::t3::TurnEnd> {
    let digits = |s: &String| {
        (!s.is_empty() && s.len() <= 12 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<i64>().ok())
            .flatten()
    };
    let attachment = query
        .get("attachment")
        .filter(|a| crate::board::t3::attachment_tag(a))?
        .clone();
    let turn = digits(query.get("turn")?)?;
    let generation = match query.get("generation") {
        None => None,
        Some(g) => Some(digits(g).filter(|g| *g >= 1)?),
    };
    let failure = match query.get("failure").map(String::as_str) {
        None => false,
        Some("1") => true,
        Some(_) => return None,
    };
    Some(crate::board::t3::TurnEnd {
        turn,
        attachment: Some(attachment),
        generation,
        failure,
    })
}

/// `POST /api/hook/subagent` for an authorized caller.
pub async fn hook_subagent(app: &App, h: &HeaderMap, query: &HashMap<String, String>) -> Response {
    let headers = header_dict(h);
    if unavailable_reason(app, &headers).is_some() {
        return text(String::new(), None);
    }
    let event = query.get("event").map(String::as_str);
    let (Some(agent), true) = (
        agent_param(query.get("agent")),
        matches!(event, Some("start") | Some("stop")),
    ) else {
        return text(String::new(), None);
    };
    let Ok(principal) = authenticated_principal(app, &headers) else {
        return text(String::new(), None);
    };
    let agent = agent.to_string();
    let child = query.get("child").cloned();
    let kind = query.get("type").cloned().unwrap_or_default();
    let start = event == Some("start");
    let result = app
        .board
        .with_store(|store, client| {
            Box::pin(async move {
                // A missing child is `child=None`, refused as invalid_children.
                let Some(child) = child else {
                    return Err(BoardError::code("invalid_children"));
                };
                if start {
                    store
                        .subagent_started(client, &agent, &principal, &child, &kind)
                        .await
                } else {
                    store
                        .subagent_stopped(client, &agent, &principal, &child)
                        .await
                }
            })
        })
        .await;
    recorded(result)
}

fn recorded(result: Result<Value, BoardError>) -> Response {
    match result {
        Ok(v) if v.get("recorded") == Some(&Value::Bool(true)) => text("ok\n".into(), None),
        _ => text(String::new(), None),
    }
}
