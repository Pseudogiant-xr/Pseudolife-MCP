//! `POST /api/dream/run` through the daemon's HTTP handler: every refusal
//! the Console's dream route gives before it reaches the bank, each beside
//! the request that only just passes it. Expected answers are the ones the
//! `console-dream-bodies`, `console-dream-integer-body`,
//! `console-dream-http-gates` and `console-dream-tokenless-gates` recordings
//! hold. The app here has no reachable bank, so no request in this file is
//! one the route would accept: a near miss is shown passing its gate by
//! reaching the next refusal (an unparseable `limit`). The accepted
//! requests and the single flight are bank tests
//! (`routes::console::bank_tests`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::State;
use axum::http::Request;
use serde_json::{Value, json};

use crate::http::{App, handle};
use crate::service::Service;

const PATH: &str = "/api/dream/run";
const TOKEN: &str = "fixture-token";
/// A body every gate before the bank lets through, refused only by the
/// adapter's `int(limit)`: the near miss's evidence that it passed.
const BAD_LIMIT: &str = r#"{"limit":"bad"}"#;
const BAD_LIMIT_ERROR: &str = "invalid literal for int() with base 10: 'bad'";

/// A bank-less app: with `token`, a configured bearer; without, the
/// tokenless install the browser gate guards.
fn app(token: Option<&str>) -> Arc<App> {
    let env = crate::config::DaemonEnv::from_env(&|_| None).unwrap();
    let dsn = "postgresql://unused@127.0.0.1:1/pl_cf_w2g_unused".to_string();
    let service = Arc::new(Service::new(
        crate::config::Config::default(),
        env,
        PathBuf::from("unused"),
        dsn.clone(),
        true,
    ));
    let store = Arc::new(crate::auth::PrincipalStore::new());
    // A loaded (empty) principal store, so a bearer the environment does
    // not name is refused rather than answered `principals_unavailable`.
    store.refresh(vec![], None, &[], Instant::now());
    let board = Arc::new(crate::board::Board::new(
        service.config.coordination.clone(),
        dsn,
        service.clone(),
        store.clone(),
    ));
    Arc::new(App::new(
        service,
        crate::auth::EnvTokens {
            single: token.map(str::to_string),
            map: vec![],
        },
        store,
        None,
        board,
    ))
}

/// One request: `(status, body)`, the body as JSON where it is JSON.
async fn send(app: &Arc<App>, method: &str, headers: &[(&str, &str)], body: &str) -> (u16, Value) {
    let mut request = Request::builder().method(method).uri(PATH);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = handle(
        State(app.clone()),
        request.body(Body::from(body.to_string())).unwrap(),
    )
    .await;
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

fn bearer() -> String {
    format!("Bearer {TOKEN}")
}

/// A JSON POST with the configured bearer.
async fn post(body: &str) -> (u16, Value) {
    let app = app(Some(TOKEN));
    let auth = bearer();
    send(
        &app,
        "POST",
        &[
            ("authorization", auth.as_str()),
            ("content-type", "application/json"),
        ],
        body,
    )
    .await
}

fn error(text: &str) -> Value {
    json!({ "error": text })
}

/// `console-dream-http-gates`: no bearer is 401; the same request with
/// the bearer passes the gate.
#[tokio::test]
async fn the_dream_route_refuses_a_request_without_the_bearer() {
    let app = app(Some(TOKEN));
    let json = ("content-type", "application/json");
    let (status, body) = send(&app, "POST", &[json], BAD_LIMIT).await;
    assert_eq!(status, 401, "{body}");
    assert_eq!(body["error"], "unauthorized", "{body}");
    let auth = bearer();
    let (status, body) = send(
        &app,
        "POST",
        &[("authorization", auth.as_str()), json],
        BAD_LIMIT,
    )
    .await;
    assert_eq!((status, body), (400, error(BAD_LIMIT_ERROR)));
}

/// `console-dream-http-gates`: a body sent as `text/plain` is 415, the
/// recorded `{}` included (the same `{}` as JSON is accepted: a bank test);
/// the same request with only its content type changed to JSON is parsed.
/// An Origin of another site is no refusal once a bearer is configured.
#[tokio::test]
async fn the_dream_route_takes_only_a_json_body() {
    let app = app(Some(TOKEN));
    let auth = bearer();
    let plain = [
        ("authorization", auth.as_str()),
        ("content-type", "text/plain"),
    ];
    assert_eq!(
        send(&app, "POST", &plain, "{}").await,
        (415, error("content_type_must_be_application_json"))
    );
    for (content_type, want) in [
        (
            "text/plain",
            (415, error("content_type_must_be_application_json")),
        ),
        ("application/json", (400, error(BAD_LIMIT_ERROR))),
        (
            "application/json; charset=utf-8",
            (400, error(BAD_LIMIT_ERROR)),
        ),
    ] {
        let headers = [
            ("authorization", auth.as_str()),
            ("content-type", content_type),
            ("origin", "https://evil.example"),
        ];
        assert_eq!(
            send(&app, "POST", &headers, BAD_LIMIT).await,
            want,
            "{content_type}"
        );
    }
}

/// `console-dream-http-gates`: the route answers GET with 405 naming it.
#[tokio::test]
async fn the_dream_route_refuses_get() {
    let app = app(Some(TOKEN));
    let auth = bearer();
    let (status, body) = send(&app, "GET", &[("authorization", auth.as_str())], "").await;
    assert_eq!(
        (status, body),
        (405, json!({"error": "method_not_allowed", "path": PATH}))
    );
}

/// `console-dream-tokenless-gates`: with no bearer configured, a browser
/// on another site (by Origin or by Host) is refused 403; a loopback one
/// passes to the body.
#[tokio::test]
async fn a_tokenless_dream_route_serves_loopback_browsers_only() {
    let app = app(None);
    let json = ("content-type", "application/json");
    for (header, value, refusal) in [
        ("origin", "https://evil.example", "forbidden_origin"),
        ("host", "evil.example", "forbidden_host"),
    ] {
        let (status, body) = send(&app, "POST", &[json, (header, value)], BAD_LIMIT).await;
        assert_eq!(status, 403, "{header}: {body}");
        assert_eq!(body["error"], refusal, "{header}: {body}");
    }
    let (status, body) = send(
        &app,
        "POST",
        &[
            json,
            ("host", "127.0.0.1:8765"),
            ("origin", "http://127.0.0.1:8765"),
        ],
        BAD_LIMIT,
    )
    .await;
    assert_eq!((status, body), (400, error(BAD_LIMIT_ERROR)));
}

/// `console-dream-bodies`: a body that is not JSON, or JSON but not an
/// object, is 400 by name.
#[tokio::test]
async fn the_dream_route_refuses_a_body_that_is_not_a_json_object() {
    assert_eq!(post("{").await, (400, error("invalid_json")));
    for raw in ["[]", "null", "\"body\""] {
        assert_eq!(
            post(raw).await,
            (400, error("body_must_be_object")),
            "{raw}"
        );
    }
}

/// `console-dream-bodies`: `int(limit)` refuses a string that is no
/// integer and NaN with 400, and a list, an object and infinity with 500,
/// in Python's words.
#[tokio::test]
async fn the_dream_route_refuses_a_limit_int_cannot_read() {
    for (limit, status, message) in [
        (json!("bad"), 400, BAD_LIMIT_ERROR),
        (
            json!("1.5"),
            400,
            "invalid literal for int() with base 10: '1.5'",
        ),
        (
            json!([]),
            500,
            "int() argument must be a string, a bytes-like object or a real number, not 'list'",
        ),
        (
            json!({}),
            500,
            "int() argument must be a string, a bytes-like object or a real number, not 'dict'",
        ),
        (
            json!([1]),
            500,
            "int() argument must be a string, a bytes-like object or a real number, not 'list'",
        ),
    ] {
        let raw = json!({ "limit": limit }).to_string();
        assert_eq!(post(&raw).await, (status, error(message)), "{raw}");
    }
    assert_eq!(
        post(r#"{"limit":NaN}"#).await,
        (400, error("cannot convert float NaN to integer"))
    );
    assert_eq!(
        post(r#"{"limit":Infinity}"#).await,
        (500, error("cannot convert float infinity to integer"))
    );
}

/// `console-dream-integer-body`: a JSON integer of more than 4300 digits
/// anywhere in the body (the limit, either sign, a list item, a repeated
/// key) is the server error Python's `json.loads` raised; the same digits
/// inside a string are no integer (that body, and a 4300-digit limit, are
/// accepted: bank tests).
#[tokio::test]
async fn the_dream_route_fails_on_a_json_integer_past_4300_digits() {
    let n = "9".repeat(4301);
    for raw in [
        format!(r#"{{"limit":{n}}}"#),
        format!(r#"{{"limit":-{n}}}"#),
        format!(r#"{{"unused":[{n}],"limit":0}}"#),
        format!(r#"{{"limit":{n},"limit":0}}"#),
    ] {
        let (status, body) = post(&raw).await;
        assert_eq!(status, 500, "{} bytes: {body}", raw.len());
        assert_eq!(body, json!("Internal Server Error"), "{} bytes", raw.len());
    }
    // The near miss: the same digits in a string, beside a limit that
    // still fails, reach the adapter.
    let raw = format!(r#"{{"unused":"{n}","limit":"bad"}}"#);
    assert_eq!(post(&raw).await, (400, error(BAD_LIMIT_ERROR)));
}
