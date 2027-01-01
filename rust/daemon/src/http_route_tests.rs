//! What the daemon answers, before it reads its bank, to a path it does not
//! have, a method the path does not take and a caller it does not accept:
//! with a configured token and without one.

use super::security_tests::daemon_app;
use super::*;

const TOKEN: &str = "tok-route-fixture-0001";
const OTHER: &str = "tok-route-fixture-0002";
const JSON: &str = "application/json; charset=utf-8";

/// Status, content type, the board header and the body, as JSON when it is.
async fn answer(
    app: &Arc<App>,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (u16, String, Option<String>, Value) {
    answer_at("127.0.0.1:8765", app, method, path, token, body).await
}

async fn answer_at(
    host: &str,
    app: &Arc<App>,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (u16, String, Option<String>, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", host);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let response = handle(State(app.clone()), request.body(body).unwrap()).await;
    let header = |name: &str| {
        let value = response.headers().get(name)?;
        Some(value.to_str().unwrap().to_string())
    };
    let (kind, board) = (header("content-type").unwrap(), header("x-pl-board"));
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!(String::from_utf8(bytes.to_vec()).unwrap()));
    (status, kind, board, body)
}

fn refused(error: &str) -> Value {
    json!({"error": error})
}

fn at(error: &str, path: &str) -> Value {
    json!({"error": error, "path": path})
}

/// Alike with a token and without one: `/health` for any method and
/// spelling, an unknown path 404, a known one 405 with its name, a hook's
/// wrong method 405 without it.
#[tokio::test]
async fn a_wrong_path_or_method_is_refused_by_name() {
    let hooks = [
        ("POST", "session-start"),
        ("PUT", "memory-policy"),
        ("POST", "memory-changes"),
        ("GET", "session-end"),
        ("POST", "coordination-start"),
        ("POST", "park-gate"),
        ("GET", "woke"),
        ("GET", "subagent"),
        ("GET", "turn-end"),
    ];
    for token in [None, Some(TOKEN)] {
        let app = daemon_app(&token.map_or(vec![], |t| vec![("PSEUDOLIFE_MCP_TOKEN", t)]));
        for (method, path) in [("POST", "/health"), ("GET", "/%68ealth")] {
            let (status, kind, _, body) = answer(&app, method, path, None, None).await;
            assert_eq!((status, kind.as_str()), (200, JSON), "{method} {path}");
            assert_eq!(body["status"], "ok", "{method} {path}");
        }
        let mut cases = vec![
            ("GET", "/api".to_string(), 404, at("not_found", "/api")),
            (
                "POST",
                "/api/nope".into(),
                404,
                at("not_found", "/api/nope"),
            ),
            (
                "DELETE",
                "/api/nope".into(),
                405,
                refused("method_not_allowed"),
            ),
            (
                "GET",
                "/api/hook/nope".into(),
                404,
                at("not_found", "/api/hook/nope"),
            ),
            (
                "GET",
                "/api/coordination/receive".into(),
                405,
                refused("method_not_allowed"),
            ),
        ];
        for (method, path) in [
            ("GET", "/api/delete"),
            ("GET", "/api/facts/set"),
            ("POST", "/api/stats"),
            ("POST", "/api/agents"),
        ] {
            let body = at("method_not_allowed", path);
            cases.push((method, path.into(), 405, body));
        }
        for (method, hook) in hooks {
            let path = format!("/api/hook/{hook}");
            cases.push((method, path, 405, refused("method_not_allowed")));
        }
        for (method, path, status, body) in cases {
            let got = answer(&app, method, &path, token, None).await;
            assert_eq!(got, (status, JSON.into(), None, body), "{method} {path}");
        }
    }
}

/// The maintainer and the board know their caller: without a token they
/// refuse everything alike, with one they say what is wrong.
#[tokio::test]
async fn the_maintainer_and_the_board_refuse_an_open_install() {
    let app = daemon_app(&[]);
    for (method, path) in [
        ("GET", "/api/maintainer"),
        ("GET", "/api/maintainer/nope"),
        ("GET", "/api/maintainer/send"),
        ("POST", "/api/maintainer/send"),
        ("GET", "/api/agents?view=coordination"),
        ("POST", "/api/agents?view=coordination"),
        ("POST", "/api/coordination/receive"),
        ("POST", "/api/coordination/agents"),
    ] {
        let got = answer(&app, method, path, None, None).await;
        let want = refused("authentication_required");
        assert_eq!(got, (401, JSON.into(), None, want), "{method} {path}");
    }

    let app = daemon_app(&[("PSEUDOLIFE_MCP_TOKEN", TOKEN)]);
    for (method, path, status, want) in [
        (
            "GET",
            "/api/maintainer",
            409,
            json!({"error": "maintainer_https_required", "config_problem": "unset"}),
        ),
        (
            "GET",
            "/api/maintainer/nope",
            404,
            at("not_found", "/api/maintainer/nope"),
        ),
        (
            "GET",
            "/api/maintainer/send",
            400,
            refused("invalid_request"),
        ),
        (
            "POST",
            "/api/agents?view=coordination",
            405,
            at("method_not_allowed", "/api/agents"),
        ),
    ] {
        let got = answer(&app, method, path, Some(TOKEN), None).await;
        assert_eq!(got, (status, JSON.into(), None, want), "{method} {path}");
    }
}

/// The check-in of a session start names in its header why the board is off.
#[tokio::test]
async fn the_board_check_in_says_why_the_board_is_off() {
    let vars = [
        ("PSEUDOLIFE_MCP_TOKEN", TOKEN),
        ("PSEUDOLIFE_MCP_TOKENS", "tok-route-fixture-0002:alice"),
    ];
    let (open, closed) = (daemon_app(&[]), daemon_app(&vars));
    for (app, token, board) in [
        (&open, None, "off; reason=authentication_required"),
        (&closed, None, "off; reason=unauthorized"),
        (&closed, Some(OTHER), "off; reason=principal_not_allowed"),
        (&closed, Some(TOKEN), "on"),
    ] {
        let path = "/api/hook/coordination-start";
        let (status, kind, got, body) = answer(app, "GET", path, token, None).await;
        assert_eq!((status, kind.as_str()), (200, "text/plain; charset=utf-8"));
        assert_eq!(got.as_deref(), Some(board));
        let text = body.as_str().unwrap();
        assert_eq!(text.starts_with("Pseudolife coordination:"), board == "on");
        assert!(board == "on" || text.is_empty(), "{board}: {text}");
    }
}

/// A session is closed for nobody without a bearer: the hook that ends it
/// checks its caller itself.
#[tokio::test]
async fn ending_a_session_takes_a_bearer() {
    let app = daemon_app(&[("PSEUDOLIFE_MCP_TOKEN", TOKEN)]);
    let path = "/api/hook/session-end";
    let body = Some(r#"{"session_id": "someone-elses"}"#);
    let (status, kind, board, got) = answer(&app, "POST", path, None, body).await;
    assert_eq!((status, kind.as_str(), board), (401, JSON, None));
    assert_eq!(got["error"], "unauthorized");
    assert!(got["hint"].is_string(), "{got}");
}

/// A pairing request that is not exactly a code and a token's hash is
/// refused before the bank is asked, with the same answer for each fault. A
/// good one reaches the bank, which is down here, unless there is no token.
/// The name the machine calls the daemon by does not matter.
#[tokio::test]
async fn a_malformed_pairing_request_is_refused_alike() {
    let hash = "a".repeat(64);
    for token in [None, Some(TOKEN)] {
        let app = daemon_app(&token.map_or(vec![], |t| vec![("PSEUDOLIFE_MCP_TOKEN", t)]));
        for body in [
            "{".to_string(),
            json!({"code": "ABCD-EFGH-JKMN", "token_sha256": hash, "x": 1}).to_string(),
            json!({"code": "UUUU-UUUU-UUUU", "token_sha256": hash}).to_string(),
            json!({"code": "ABCD-EFGH-JKMN", "token_sha256": "A".repeat(64)}).to_string(),
        ] {
            let got = answer(&app, "POST", "/api/pair", None, Some(&body)).await;
            let want = refused("pairing_refused");
            assert_eq!(got, (400, JSON.into(), None, want), "{body}");
        }
        let body = json!({"code": "ABCD-EFGH-JKMN", "token_sha256": hash}).to_string();
        let want = match token {
            Some(_) => (503, refused("pairing_unavailable")),
            None => (400, refused("pairing_refused")),
        };
        for host in ["127.0.0.1:8765", "bank.example:8765"] {
            let got = answer_at(host, &app, "POST", "/api/pair", None, Some(&body)).await;
            assert_eq!((got.0, &got.3), (want.0, &want.1), "{host}");
        }
    }
}

/// `GET /mcp` opens the event stream, so a client that does not accept one
/// is refused.
#[tokio::test]
async fn a_get_of_mcp_needs_the_event_stream() {
    for token in [None, Some(TOKEN)] {
        let app = daemon_app(&token.map_or(vec![], |t| vec![("PSEUDOLIFE_MCP_TOKEN", t)]));
        let (status, kind, _, body) = answer(&app, "GET", "/mcp", token, None).await;
        assert_eq!((status, kind.as_str()), (406, "application/json"));
        let message = "Not Acceptable: Client must accept text/event-stream";
        let error = json!({"code": -32600, "message": message});
        assert_eq!(body, json!({"jsonrpc": "2.0", "id": null, "error": error}));
    }
}
