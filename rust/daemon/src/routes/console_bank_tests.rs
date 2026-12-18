//! The Console routes on a real bank: what `POST /api/dream/run` accepts
//! and how its `limit` reaches the pull, its single flight, and how the
//! graph, provenance and recall reads take their parameters. Expected
//! answers come from the `console-dream-*`, `console-graph-reads` and
//! `recall-config-defaults` recordings. The refusals that never reach the
//! bank are ordinary tests (`routes::writes::dream_run_route_tests`,
//! `read::graph::tests`).
//!
//! No extractor is configured, so a pass that pulls a memory extracts
//! nothing and nothing is dialled. Run by `startup_ci.py`
//! (`BANK_IDENTITY_CHECKS`) on a disposable bank with the offline
//! embedder.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::Request;
use serde_json::{Map, Value, json};

use crate::config::{Config, DaemonEnv};
use crate::embed::Embedder;
use crate::http::{App, handle};
use crate::service::{Ready, Service};

const DREAM: &str = "/api/dream/run";
const TOKEN: &str = "fixture-token";

fn fixture_dsn() -> String {
    let dsn = std::env::var("PL_BANK_IDENTITY_TEST_DSN").expect("disposable fixture bank DSN");
    let parsed = crate::storage::parse_dsn(&dsn).expect("parse fixture DSN");
    assert!(
        matches!(parsed.get_hosts(), [tokio_postgres::config::Host::Tcp(host)] if host == "127.0.0.1")
    );
    assert!(
        parsed
            .get_dbname()
            .is_some_and(|name| name.starts_with("pl_cf_pgs_identity_"))
    );
    dsn
}

/// The fixture service on the disposable bank, `tweak` applied last.
async fn bank(tweak: impl FnOnce(&mut Config)) -> (Arc<Service>, Arc<Ready>) {
    let dsn = fixture_dsn();
    let model =
        PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
    let mut config = Config::default();
    config.embedding.model_name = "pseudolife-test/console-route-fixture".into();
    // The extractor from the config alone, which names none, so no
    // runner's environment can point a pass at a real endpoint.
    config.dream.extractor_source = "config".into();
    tweak(&mut config);
    let service = Arc::new(Service::new(
        config,
        DaemonEnv::from_env(&|_| None).unwrap(),
        model.parent().unwrap().to_owned(),
        dsn,
        false,
    ));
    service
        .use_embedder(Arc::new(
            Embedder::load_config(&service.config.embedding, Some(&model), 1).unwrap(),
        ))
        .await;
    let ready = service.ensure_init().await.unwrap();
    (service, ready)
}

/// The daemon's app over `svc`: tokenless, or with a configured bearer.
fn app(svc: &Arc<Service>, token: Option<&str>) -> Arc<App> {
    let principals = Arc::new(crate::auth::PrincipalStore::new());
    principals.refresh(vec![], None, &[], std::time::Instant::now());
    let board = Arc::new(crate::board::Board::new(
        svc.config.coordination.clone(),
        fixture_dsn(),
        svc.clone(),
        principals.clone(),
    ));
    svc.install(&board);
    Arc::new(App::new(
        svc.clone(),
        crate::auth::EnvTokens {
            single: token.map(str::to_string),
            map: vec![],
        },
        principals,
        None,
        board,
    ))
}

async fn send(
    app: &Arc<App>,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, Value) {
    let mut request = Request::builder().method(method).uri(uri);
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

const LOOPBACK: [(&str, &str); 3] = [
    ("host", "127.0.0.1:8765"),
    ("origin", "http://127.0.0.1:8765"),
    ("content-type", "application/json"),
];

/// A loopback browser's POST to a tokenless daemon.
async fn post(app: &Arc<App>, body: &str) -> (u16, Value) {
    send(app, "POST", DREAM, &LOOPBACK, body).await
}

async fn get(app: &Arc<App>, uri: &str) -> (u16, Value) {
    send(app, "GET", uri, &LOOPBACK[..2], "").await
}

/// A dream pass ran and answered: no refusal, no skip, the extractor the
/// recording named.
fn ran(answer: &(u16, Value), pulled: u64, context: &str) {
    let (status, body) = answer;
    assert_eq!(*status, 200, "{context}: {body}");
    assert!(body.get("error").is_none(), "{context}: {body}");
    assert!(body.get("skipped").is_none(), "{context}: {body}");
    assert_eq!(body["pulled"], pulled, "{context}: {body}");
    assert_eq!(body["claims"], 0, "{context}: {body}");
    assert_eq!(body["extractor"], "primary", "{context}: {body}");
}

async fn store(svc: &Arc<Service>, ready: &Arc<Ready>, text: &str) {
    let mut args = Map::new();
    args.insert("text".into(), json!(text));
    args.insert("source".into(), json!("conversation"));
    let caller = crate::episodes::Caller {
        header_session: None,
        transport_session: None,
    };
    let out = crate::store::memory_store(svc, ready, &svc.config.memory, &caller, "fixture", &args)
        .await
        .unwrap();
    assert_eq!(out["stored"], true, "{text}: {out}");
}

/// `console-dream-bodies`, `-integer-body` and `-http-gates`: every body
/// shape the recordings accepted runs a pass (an empty bank pulls
/// nothing): no body, an empty object, a null, empty, zero, false, true,
/// negative, float, underscored, Arabic-Indic or beyond-i64 `limit`, a
/// 4300-digit JSON integer, and 4301 digits inside a string. With a bearer
/// configured, an Origin of another site is accepted too.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_dream_route_accepts_each_recorded_body_shape() {
    let (svc, _ready) = bank(|_| {}).await;
    let open = app(&svc, None);
    let mut bodies: Vec<String> = vec![String::new(), "{}".into()];
    for limit in [
        json!(null),
        json!(""),
        json!(0),
        json!(false),
        json!(true),
        json!(-1),
        json!(2.9),
        json!(" +2_0 "),
        json!("\u{0662}"),
        json!("999999999999999999999999"),
        json!("-999999999999999999999999"),
    ] {
        bodies.push(json!({ "limit": limit }).to_string());
    }
    bodies.push(format!(r#"{{"limit":{}}}"#, "9".repeat(4300)));
    bodies.push(format!(r#"{{"unused":"{}","limit":0}}"#, "9".repeat(4301)));
    for body in &bodies {
        let context = if body.len() > 80 {
            format!("{} bytes", body.len())
        } else {
            body.clone()
        };
        ran(&post(&open, body).await, 0, &context);
    }
    let bearer = format!("Bearer {TOKEN}");
    let guarded = app(&svc, Some(TOKEN));
    let answer = send(
        &guarded,
        "POST",
        DREAM,
        &[
            ("authorization", bearer.as_str()),
            ("origin", "https://evil.example"),
            ("content-type", "application/json"),
        ],
        "",
    )
    .await;
    ran(&answer, 0, "a bearer from another Origin");
}

/// `console-dream-limits`: `int(limit)` reaches the pull as Python's slice
/// bound. Two memories wait: a limit of -1, 0, false or below i64 pulls
/// nothing, 1.9 pulls one, and the Arabic-Indic one pulls the other.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_dream_route_limit_bounds_the_pull_as_python_int_reads_it() {
    let (svc, ready) = bank(|_| {}).await;
    let open = app(&svc, None);
    store(&svc, &ready, "The Console limit fixture has a first note.").await;
    store(&svc, &ready, "The Console limit fixture has a second note.").await;
    for (limit, pulled) in [
        (json!(-1), 0),
        (json!(0), 0),
        (json!(false), 0),
        (json!("-999999999999999999999999"), 0),
        (json!(1.9), 1),
        (json!("\u{0661}"), 1),
    ] {
        let body = json!({ "limit": limit }).to_string();
        ran(&post(&open, &body).await, pulled, &body);
    }
    ran(&post(&open, "{}").await, 0, "nothing left to pull");
}

/// `console-dream-concurrent`: a request while another dream holds the
/// single flight does not run and is not queued; it is answered at once
/// with the running dream's record and the sentence naming it (the
/// harness definition's expected answer). Once the flight is free the same
/// request runs.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dream_request_while_one_runs_is_skipped_not_queued() {
    let (svc, ready) = bank(|_| {}).await;
    let open = app(&svc, None);
    store(
        &svc,
        &ready,
        "The Console flight fixture records no claims.",
    )
    .await;
    let flight = ready
        .dream_run
        .flight
        .begin(crate::dream::flight::Trigger::Rest, 1_700_000_000.0)
        .expect("the flight is free");
    flight.advance(|p| {
        p.phase = "extract";
        p.pulled = Some(1);
    });
    let (status, body) = post(&open, "").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["skipped"], "dream_in_progress", "{body}");
    assert_eq!(
        (&body["pulled"], &body["claims"]),
        (&json!(0), &json!(0)),
        "{body}"
    );
    assert_eq!(
        body["running"],
        json!({"trigger": "rest", "started_at": 1_700_000_000.0, "phase": "extract",
               "pulled": 1, "extracted": 0, "done": 0, "claims": 0, "claims_done": 0}),
        "{body}"
    );
    assert_eq!(
        body["detail"],
        "A dream started by the Console or the REST API is already running \
         (extracting 1 memory). Only one dream runs at a time, so this request \
         did not run and was not queued. The running dream's result shows as \
         last_run in memory_dream(action=\"status\") when it finishes; run again \
         after that if memories are still waiting."
    );
    assert!(body.get("extractor").is_none(), "{body}");
    flight.withdraw();
    ran(&post(&open, "").await, 1, "the flight released");
}

/// `console-graph-reads`, `console-graph-dossier` and
/// `recall-config-defaults`: the reads take their parameters through the
/// route's parser.
/// - Recall's hops come from the config when omitted (2 here, so it differs
///   from both rules below), from the Console's fallback 3 when blank, as
///   given when valid, and are clamped to 1 below it. Its search width
///   (`top_k`, seen as how many notes seed the recall) comes from the config
///   when omitted (1, as recorded), as given when valid, and from the
///   Console's fallback 5 when invalid.
/// - The graph's depth is 1 unless given and `include_facts=false` drops the
///   facts; the whole graph is capped by `limit` (2 keeps the two last
///   peeled, a negative cap is refused) and filtered by `scope`; `max_hops`
///   bounds the path.
/// - The provenance `limit` bounds the entries returned, is refused beyond
///   i64 or at 4300 digits, falls back to 20 at 4301, and a negative one
///   reaches the database, which refuses it.
#[test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
fn console_reads_take_their_parameters_through_the_route() {
    // Measured 19 December 2026 on the Linux dev box: in the debug test
    // build, recall's search path overflowed the test thread's default
    // 2 MiB stack ("fatal runtime error: stack overflow") once a non-blank
    // query reached it. The test runs on a thread of its own with 16 MiB.
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(console_reads())
        })
        .expect("spawn the test thread")
        .join()
        .expect("console reads");
}

async fn console_reads() {
    let (svc, ready) = bank(|c| {
        c.memory.recall.default_hops = 2;
        c.memory.recall.default_top_k = 1;
        // `recall-config-defaults` ran with no time budget; nothing here
        // depends on a clock.
        c.memory.recall.time_budget_seconds = 0.0;
        // Every note is a search hit, so the width alone sets the count.
        c.memory.search.min_score = 0.0;
    })
    .await;
    let open = app(&svc, None);
    let notes = [
        "The web app runs on host-1 in the main rack.",
        "The web app keeps its sessions in Postgres.",
        "The web app caches pages in Redis on host-2.",
        "The web app is written in Django.",
        "The web app sends its logs to Loki.",
        "The web app is deployed by the release train.",
    ];
    for note in notes {
        store(&svc, &ready, note).await;
    }
    let tools = crate::read::fact_get::alias_tests::call;
    let out = tools(
        &open,
        "memory_fact_set",
        json!({"entity": "Alpha", "attribute": "color", "value": "blue"}),
    )
    .await;
    assert!(out.get("error").is_none(), "{out}");
    for (src, dst) in [
        ("Alpha", "Beta"),
        ("Beta", "Gamma"),
        ("Alpha", "Delta"),
        ("Delta", "Gamma"),
    ] {
        let out = tools(
            &open,
            "memory_graph_relate",
            json!({"src": src, "relation": "related_to", "dst": dst}),
        )
        .await;
        assert!(out.get("error").is_none(), "{src}->{dst}: {out}");
    }

    // A blank query answers its hops without a search.
    for (query, hops) in [("", 2), ("&hops=", 3), ("&hops=4", 4), ("&hops=-2", 1)] {
        let (status, body) = get(&open, &format!("/api/recall?q=%20{query}")).await;
        assert_eq!(status, 200, "{query}: {body}");
        assert_eq!(body["hops"], hops, "{query}: {body}");
    }
    for (query, width) in [("", 1), ("&top_k=3", 3), ("&top_k=invalid", 5)] {
        let (status, body) = get(&open, &format!("/api/recall?q=web+app&hops=1{query}")).await;
        assert_eq!(status, 200, "{query}: {body}");
        assert_eq!(body["seed_text_count"], width, "{query}: {body}");
    }

    let (status, body) = get(&open, "/api/graph?entity=Alpha").await;
    assert_eq!((status, &body["depth"]), (200, &json!(1)), "{body}");
    let alpha = body["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["entity"] == "Alpha")
        .cloned()
        .unwrap_or_default();
    assert_eq!(alpha["facts"][0]["value"], "blue", "{body}");
    let (status, body) = get(
        &open,
        "/api/graph?entity=Alpha&to=Gamma&depth=2&include_facts=false",
    )
    .await;
    assert_eq!((status, &body["depth"]), (200, &json!(2)), "{body}");
    assert!(
        body["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| n.get("facts").is_none()),
        "{body}"
    );
    let names = |body: &Value| -> Vec<String> {
        let mut n: Vec<String> = body["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["entity"].as_str().unwrap_or("").to_string())
            .collect();
        n.sort();
        n
    };
    let (status, body) = get(&open, "/api/graph?limit=2").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(names(&body), ["Delta", "Gamma"], "{body}");
    assert_eq!(
        (&body["truncated"], &body["total_nodes"]),
        (&json!(true), &json!(4)),
        "{body}"
    );
    let (status, body) = get(&open, "/api/graph").await;
    assert_eq!((status, names(&body).len()), (200, 4), "{body}");
    assert_eq!(body["truncated"], false, "{body}");
    assert_eq!(
        get(&open, "/api/graph?limit=-1").await,
        (500, json!({"error": "index out of range"}))
    );
    crate::txn::run(ready.storage.client(), |c| async move {
        c.batch_execute(
            "INSERT INTO entity_sources (entity_id, source, count, origin, updated_at) \
             SELECT id, 'read-demo', 2, 'manual', 1700000000 FROM entities \
             WHERE canonical = 'alpha'; \
             INSERT INTO memory_traces (entity_norm, attribute_norm, entry_id, created_at) \
             SELECT 'alpha', 'color', id, 1700000000 FROM entries",
        )
        .await
    })
    .await
    .unwrap();
    let (status, body) = get(&open, "/api/graph?scope=read-demo").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(names(&body), ["Alpha"], "{body}");
    assert_eq!(
        (&body["total_nodes"], &body["edges"]),
        (&json!(1), &json!([])),
        "{body}"
    );
    let (status, body) = get(&open, "/api/graph?scope=missing").await;
    assert_eq!((status, names(&body).len()), (200, 0), "{body}");

    let (status, body) = get(&open, "/api/graph/path?source=Alpha&target=Gamma").await;
    assert_eq!(
        (status, &body["found"], &body["hops"]),
        (200, &json!(true), &json!(2)),
        "{body}"
    );
    let (status, body) = get(
        &open,
        "/api/graph/path?source=Alpha&target=Gamma&max_hops=1",
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        (&body["found"], &body["hops"], &body["path"]),
        (&json!(true), &Value::Null, &json!([])),
        "{body}"
    );

    let provenance =
        |limit: String| format!("/api/graph/entity-provenance?entity=Alpha&limit={limit}");
    for limit in [
        "999999999999999999999999".to_string(),
        "-999999999999999999999999".to_string(),
        "9".repeat(4300),
    ] {
        assert_eq!(
            get(&open, &provenance(limit.clone())).await,
            (500, json!({"error": "bigint out of range"})),
            "{} digits",
            limit.len()
        );
    }
    let entries = |body: &Value| body["entries"].as_array().map_or(0, Vec::len);
    let (status, body) = get(&open, &provenance("1".into())).await;
    assert_eq!((status, entries(&body)), (200, 1), "{body}");
    let (status, body) = get(&open, "/api/graph/entity-provenance?entity=Alpha").await;
    assert_eq!((status, entries(&body)), (200, notes.len()), "{body}");
    let (status, body) = get(&open, &provenance("9".repeat(4301))).await;
    assert_eq!((status, &body["found"]), (200, &json!(true)), "{body}");
    assert_eq!(entries(&body), notes.len(), "{body}");
    assert_eq!(
        get(&open, &provenance("-1".into())).await,
        (500, json!({"error": "LIMIT must not be negative"}))
    );
}
