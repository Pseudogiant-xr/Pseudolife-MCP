//! The Console routes on a real bank: what `POST /api/dream/run` accepts
//! and how its `limit` reaches the pull, its single flight, and how the
//! graph, provenance and recall reads take their parameters. Expected
//! answers come from the `console-dream-*`, `console-graph-reads` and
//! `recall-config-defaults` recordings. The refusals that never reach the
//! bank are ordinary tests (`routes::writes::dream_run_route_tests`,
//! `read::graph::tests`).
//!
//! The dreams read with a loopback model that finds nothing, because
//! without one a pass takes no memory (#2503). Run by `startup_ci.py`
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
use crate::read::fact_get::alias_tests::call;
use crate::service::{Ready, Service};

#[path = "console_behaviour_tests.rs"]
mod behaviour_tests;

const DREAM: &str = "/api/dream/run";
const TOKEN: &str = "fixture-token";

fn fixture_dsn() -> String {
    let dsn = crate::bank_for_tests::SERVICE.dsn();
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
pub(crate) async fn bank(tweak: impl FnOnce(&mut Config)) -> (Arc<Service>, Arc<Ready>) {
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

/// [`bank`] whose dreams read with a model that finds nothing.
async fn dreaming_bank() -> (Arc<Service>, Arc<Ready>) {
    let model = crate::dream::run::preimage_tests::storable_claims::finds_nothing();
    bank(|c| {
        c.dream.extractor_base_url = Some(model.as_compat().unwrap().base_url.clone());
        c.dream.extractor_model = Some("m".into());
        c.dream.extractor_mode = "primary".into();
    })
    .await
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
    let (svc, _ready) = dreaming_bank().await;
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
    let (svc, ready) = dreaming_bank().await;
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
    let (svc, ready) = dreaming_bank().await;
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
    // An extractor address nothing listens on.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nowhere = format!("http://{}/v1", closed.local_addr().unwrap());
    drop(closed);
    let (svc, ready) = bank(|c| {
        c.memory.recall.default_hops = 2;
        c.memory.recall.default_top_k = 1;
        // `recall-config-defaults` ran with no time budget; nothing here
        // depends on a clock.
        c.memory.recall.time_budget_seconds = 0.0;
        // Every note is a search hit, so the width alone sets the count.
        c.memory.search.min_score = 0.0;
        // No pass runs here; only doctor's question below dials it.
        c.dream.extractor_base_url = Some(nowhere);
        c.dream.extractor_model = Some("extractor".into());
        c.dream.extractor_mode = "primary".into();
    })
    .await;
    let open = app(&svc, None);
    // `extractor=check` answers that alone; the plain status is as it was.
    let (status, body) = get(&open, "/api/dream/status?extractor=check").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body.as_object().unwrap().len(), 1, "{body}");
    assert_eq!(body["extractor_check"]["state"], "unreachable", "{body}");
    let line = body["extractor_check"]["line"].as_str().unwrap();
    assert!(line.contains("refused the connection"), "{line}");
    let (status, body) = get(&open, "/api/dream/status").await;
    assert_eq!(status, 200, "{body}");
    assert!(body.get("extractor_check").is_none(), "{body}");
    assert!(body.as_object().unwrap().len() > 1, "{body}");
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

/// `n` current lessons, `Task <first>` on, asserted long before any fact of
/// the test, each about a name of its own that neither the facts nor the
/// graph knows; written to PostgreSQL, then read back into the resident
/// store.
async fn add_lessons(ready: &Ready, first: i32, n: i32) {
    let db = ready.storage.client();
    db.execute(
        "INSERT INTO lessons (entity, attribute, entity_norm, attribute_norm, value, about, \
         status, confidence, origin, asserted_at, last_confirmed) \
         SELECT 'Task '||i, 'approach', 'task-'||i, 'approach', 'Lesson '||i, 'Stranger '||i, \
         'current', 0.7, 'agent', 1700000000, 1700000000 FROM generate_series($1::int, $2::int) i",
        &[&first, &(first + n - 1)],
    )
    .await
    .unwrap();
    let lessons = crate::stores::lessons::hydrate(db).await.unwrap();
    ready.lessons.write(|s| *s = lessons);
}

/// How many times statements of the daemon's session have read `tables`.
/// With the session's index and nested-loop plans off (`count_statements`),
/// a statement reads each table it names once, however many rows it asks
/// for.
pub(crate) async fn table_reads(ready: &Ready, tables: &[&str]) -> i64 {
    let db = ready.storage.client();
    db.batch_execute("SELECT pg_stat_force_next_flush()")
        .await
        .unwrap();
    db.query_one(
        "SELECT sum(seq_scan + coalesce(idx_scan, 0))::bigint FROM pg_stat_user_tables \
         WHERE relname = ANY($1)",
        &[&tables],
    )
    .await
    .unwrap()
    .get(0)
}

pub(crate) async fn count_statements(ready: &Ready) {
    ready
        .storage
        .client()
        .batch_execute(
            "SET enable_indexscan = off; SET enable_indexonlyscan = off; \
             SET enable_bitmapscan = off; SET enable_nestloop = off",
        )
        .await
        .unwrap();
}

/// Issue #2549: opening the Lessons page or the Overview on a bank with
/// many lessons ran one graph query for each. A page reads the graph as
/// often on a bank with 2,000 lessons as on one with 10, a page that holds
/// all 2,000 no more often than a page of five, and the overview counts the
/// lessons without looking one up.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_lessons_page_reads_the_graph_as_often_whatever_the_number_of_lessons() {
    let (svc, ready) = bank(|_| {}).await;
    let app = app(&svc, None);
    // Without a fact there is nothing to compare a lesson with, and no lookup.
    call(
        &app,
        "memory_fact_set",
        json!({"entity": "Ledger", "attribute": "tier", "value": "gold"}),
    )
    .await;
    count_statements(&ready).await;
    const NAMES: [&str; 2] = ["entities", "entity_aliases"];
    let reads = async |uri: &str| {
        let before = table_reads(&ready, &NAMES).await;
        let (status, body) = get(&app, uri).await;
        assert_eq!(status, 200, "{uri}: {body}");
        (table_reads(&ready, &NAMES).await - before, body)
    };
    const PAGE: &str = "/api/lessons?limit=5";
    const OVERVIEW: &str = "/api/overview";
    let (overview_without, _) = reads(OVERVIEW).await;
    add_lessons(&ready, 1, 10).await;
    let (few, page) = reads(PAGE).await;
    assert_eq!((&page["count"], &page["total"]), (&json!(5), &json!(10)));
    assert!(
        few > 0,
        "the page looked no name up: the count proves nothing"
    );
    let (overview_few, _) = reads(OVERVIEW).await;
    add_lessons(&ready, 11, 1990).await;
    let (many, page) = reads(PAGE).await;
    assert_eq!((&page["count"], &page["total"]), (&json!(5), &json!(2000)));
    let (all, page) = reads("/api/lessons?limit=2000").await;
    assert_eq!(page["count"], 2000);
    let (overview_many, body) = reads(OVERVIEW).await;
    assert_eq!(body["counts"]["lessons"], 2000);
    assert_eq!(
        (many, all, overview_few, overview_many),
        (few, few, overview_without, overview_without),
        "reads of the name tables: five of 2,000 lessons, all 2,000, the overview with 10 and \
         with 2,000 lessons; expected: five of 10 lessons, the overview without a lesson"
    );
}

/// `n` ended sessions, `<prefix>-0` on, each with a memory of its own.
pub(crate) async fn add_ended_sessions(ready: &Ready, prefix: &str, n: usize) {
    let mut ws = ready.write.lock().await;
    let mut bank = ready.bank.write().unwrap();
    let row = vec![0.0; bank.dim];
    for i in 0..n {
        let id = format!("{prefix}-{i}");
        // From its columns, as a row is read: what the struct keeps beside
        // them is no part of this fixture.
        let session = json!({
            "id": id, "title": id, "hint": null, "started_at": 1.7e9,
            "ended_at": 1.7e9 + i as f64, "closed_by_new_start": false,
            "session_key": format!("key-{id}"), "parent_id": null,
        });
        ws.log
            .episodes
            .push(serde_json::from_value(session).unwrap());
        let memory = crate::bank::Entry {
            episode_id: Some(id),
            ..Default::default()
        };
        bank.push(memory, &row);
    }
}

pub(crate) async fn add_outcomes(ready: &Ready, prefix: &str, n: i32) {
    ready
        .storage
        .client()
        .execute(
            "INSERT INTO outcome_signals (task, outcome, episode_id, created_at) \
             SELECT 'x', 'success', $1 || '-' || i, 1.7e9 FROM generate_series(0, $2 - 1) i",
            &[&prefix, &n],
        )
        .await
        .unwrap();
}

/// Issue #2549: the Overview's dream status, which holds the write lock
/// too, ran one query for each ended session that had logged an outcome. It
/// reads the outcomes as often for 400 such sessions as for 10, and still
/// counts the sessions without one, up to the pass's limit of eight.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_overview_reads_the_outcomes_as_often_whatever_the_number_of_sessions() {
    let (svc, ready) = bank(|config| {
        // Only a configured extractor makes the status count them; a status
        // dials nothing.
        config.dream.extractor_mode = "primary".into();
        config.dream.extractor_base_url = Some("http://127.0.0.1:9/v1".into());
        config.dream.extractor_model = Some("fixture".into());
    })
    .await;
    let app = app(&svc, None);
    count_statements(&ready).await;
    let overview = async || {
        let before = table_reads(&ready, &["outcome_signals"]).await;
        let (status, body) = get(&app, "/api/overview").await;
        assert_eq!(status, 200, "{body}");
        let reads = table_reads(&ready, &["outcome_signals"]).await - before;
        (reads, body["dream"]["infer_outcomes"]["pending"].clone())
    };
    add_ended_sessions(&ready, "few", 10).await;
    add_outcomes(&ready, "few", 10).await;
    let few = overview().await;
    assert_eq!(few.1, 0, "every session logged an outcome");
    add_ended_sessions(&ready, "many", 390).await;
    add_outcomes(&ready, "many", 390).await;
    let many = overview().await;
    add_ended_sessions(&ready, "silent", 3).await;
    let silent = overview().await;
    add_ended_sessions(&ready, "more", 20).await;
    let more = overview().await;
    assert_eq!(
        (&silent.1, &more.1),
        (&json!(3), &json!(8)),
        "sessions without an outcome, counted up to the limit"
    );
    assert_eq!(
        (many, silent.0, more.0),
        (few.clone(), few.0, few.0),
        "reads of outcome_signals (and sessions pending) for 400 sessions; expected: for 10"
    );
}

/// Issue #2549: while a Lessons page reads the graph, the write lock is
/// free, so the searches and saves that take it do not wait for the page.
/// Another session locks the graph's `entities` table; once the page's
/// statement waits for it, the lock must be available, and the page still
/// answers when the table is let go.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_lessons_page_leaves_the_write_lock_free_while_it_reads_the_graph() {
    let (svc, ready) = bank(|_| {}).await;
    let app = app(&svc, None);
    call(
        &app,
        "memory_fact_set",
        json!({"entity": "Ledger", "attribute": "tier", "value": "gold"}),
    )
    .await;
    add_lessons(&ready, 1, 10).await;
    let (other, connection) = tokio_postgres::connect(&fixture_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    let connection = tokio::spawn(connection);
    other
        .batch_execute("BEGIN; LOCK TABLE entities IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let page = tokio::spawn({
        let app = app.clone();
        async move { get(&app, "/api/lessons?limit=5").await }
    });
    let waiting = async || {
        other
            .query_one(
                "SELECT count(*) FROM pg_locks \
                 WHERE relation = 'entities'::regclass AND NOT granted",
                &[],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while waiting().await == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the page never asked the graph for a name"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let free = ready.write.try_lock().is_ok();
    assert_eq!(waiting().await, 1, "the page stopped waiting too early");
    other.batch_execute("COMMIT").await.unwrap();
    let (status, body) = page.await.unwrap();
    assert_eq!((status, &body["count"]), (200, &json!(5)), "{body}");
    drop(other);
    connection.await.unwrap().unwrap();
    assert!(
        free,
        "the page held the write lock while it waited for the graph"
    );
}

/// What a page says of its lessons, whichever way it looks the names up: a
/// name that has facts itself, one that is an entity's alias, one that is an
/// alias and also another entity's own name (that entity's, which has no
/// facts), a name nobody knows, the task where a lesson is about nothing,
/// two lessons about one name, and a lesson confirmed after the change. A
/// shorter page is the start of the longer one with the same total, and
/// `memory_lesson_search` and the briefing mark the same lessons.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_lessons_page_marks_the_lessons_whose_facts_changed() {
    let (svc, ready) = bank(|_| {}).await;
    let app = app(&svc, None);
    call(
        &app,
        "memory_fact_set",
        json!({"entity": "Ledger", "attribute": "tier", "value": "gold"}),
    )
    .await;
    let db = ready.storage.client();
    db.batch_execute(
        "INSERT INTO entities (canonical, display, created_at) \
         VALUES ('quiet-host', 'Quiet Host', 0); \
         INSERT INTO entity_aliases (alias, entity_id) \
         SELECT a, e.id FROM entities e, unnest(ARRAY['the-book', 'caf\u{e9}', 'quiet-host']) a \
         WHERE e.canonical = 'ledger'",
    )
    .await
    .unwrap();
    // (task, about, confirmed, marked). Tasks sort as they are listed here,
    // whatever their case.
    let changed = "facts about @ changed since this lesson";
    let cases: [(&str, Option<&str>, f64, Option<&str>); 10] = [
        ("a direct", Some("Ledger"), 1.7e9, Some("Ledger")),
        ("B alias", Some(" The Book "), 1.7e9, Some("The Book")),
        ("c same alias", Some("the_book"), 1.7e9, Some("the_book")),
        ("D accent", Some("Caf\u{c9}"), 1.7e9, Some("Caf\u{c9}")),
        ("e shadowed", Some("Quiet Host"), 1.7e9, None),
        ("F stranger", Some("Nobody"), 1.7e9, None),
        ("g separators", Some("--"), 1.7e9, None),
        ("H confirmed since", Some("The Book"), 1e10, None),
        ("ledger", None, 1.7e9, Some("ledger")),
        ("The Book", Some(""), 1.7e9, Some("The Book")),
    ];
    // Every lesson carries one vector, that of the text searched for below.
    const TEXT: &str = "memory cache document partition";
    store(&svc, &ready, TEXT).await;
    // Stored in reverse, so the order is the page's own.
    for (task, about, confirmed, _) in cases.iter().rev() {
        let norm = crate::stores::cortex::norm_key(task);
        db.execute(
            "INSERT INTO lessons (entity, attribute, entity_norm, attribute_norm, value, about, \
             status, confidence, asserted_at, last_confirmed, embedding) \
             SELECT $1, 'approach', $2, 'approach', 'x', $3, 'current', 0.7, 1.7e9, $4, \
             embedding FROM entries LIMIT 1",
            &[task, &norm, about, confirmed],
        )
        .await
        .unwrap();
    }
    let lessons = crate::stores::lessons::hydrate(db).await.unwrap();
    ready.lessons.write(|s| *s = lessons);

    let (status, all) = get(&app, "/api/lessons").await;
    assert_eq!(status, 200, "{all}");
    let told = |answer: &Value| -> Vec<(String, Value, Value)> {
        let entries = answer["entries"].as_array().unwrap().iter();
        entries
            .map(|e| {
                (
                    e["task"].as_str().unwrap().to_string(),
                    e["re_verify"].clone(),
                    e["re_verify_reason"].clone(),
                )
            })
            .collect()
    };
    let mut want: Vec<(String, Value, Value)> = cases
        .iter()
        .map(|(task, _, _, marked)| match marked {
            Some(name) => (
                task.to_string(),
                json!(true),
                json!(changed.replace('@', name)),
            ),
            None => (task.to_string(), Value::Null, Value::Null),
        })
        .collect();
    assert_eq!(told(&all), want);
    assert_eq!(
        (&all["count"], &all["total"], &all["truncated"]),
        (&json!(10), &json!(10), &json!(false))
    );
    let (_, start) = get(&app, "/api/lessons?limit=4").await;
    assert_eq!(
        (&start["count"], &start["total"], &start["truncated"]),
        (&json!(4), &json!(10), &json!(true))
    );
    assert_eq!(
        start["entries"].as_array().unwrap()[..],
        all["entries"].as_array().unwrap()[..4]
    );
    let found = call(
        &app,
        "memory_lesson_search",
        json!({"query": TEXT, "top_k": 10}),
    )
    .await;
    let mut found = told(&found);
    found.sort_by(|a, b| a.0.cmp(&b.0));
    want.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(found, want, "memory_lesson_search");
    let (status, briefing) = get(&app, "/api/briefing?max_lessons=10").await;
    assert_eq!(status, 200, "{briefing}");
    let mut briefed = told(&json!({"entries": briefing["lessons"]}));
    briefed.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(briefed, want, "the session-start briefing");
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn overview_distinguishes_an_empty_bank_from_one_it_cannot_open() {
    let (svc, _) = bank(|_| {}).await;
    let (status, body) = get(&app(&svc, None), "/api/overview").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["counts"]["entries"], 0);
    assert_eq!(body["counts"]["facts"], 0);

    let refused = crate::http::tests::mcp_refusal_app();
    let (status, body) = send(
        &refused,
        "GET",
        "/api/overview",
        &[("authorization", "Bearer fixture-token")],
        "",
    )
    .await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body, json!({"error": "bank_unavailable"}));
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn episodes_report_the_total_before_the_limit() {
    let (svc, ready) = bank(|_| {}).await;
    let app = app(&svc, None);
    add_ended_sessions(&ready, "session", 3).await;
    for (limit, count) in [(2, 2), (3, 3), (-1, 3)] {
        let (status, body) = get(&app, &format!("/api/episodes?limit={limit}")).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["total"], 3, "{body}");
        assert_eq!(body["count"], count);
        assert_eq!(body["episodes"].as_array().unwrap().len(), count);
        assert_eq!(body["truncated"], count < 3);
    }
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn wiki_facts_name_their_own_history_slots() {
    let (svc, _) = bank(|_| {}).await;
    let app = app(&svc, None);
    for (name, old) in [("Orion", "red"), ("gateway", "blue"), ("port:east", "gold")] {
        if name == "gateway" {
            crate::read::fact_get::alias_tests::alias(&app, "Orion", name).await;
        }
        for value in [old, "green"] {
            let result = call(
                &app,
                "memory_fact_set",
                json!({"entity": name, "attribute": "colour", "value": value}),
            )
            .await;
            assert!(result.get("error").is_none(), "{result}");
        }
    }
    for (name, count) in [("Orion", 2), ("gateway", 2), ("port-east", 1)] {
        let (status, page) = get(&app, &format!("/api/wiki?entity={name}")).await;
        assert_eq!(status, 200, "{page}");
        let facts = page["facts"].as_array().unwrap();
        assert_eq!(facts.len(), count, "{page}");
        for fact in facts {
            assert_eq!(fact["history_available"], true);
            let entity = fact["entity"].as_str().expect("stored fact name");
            let query = form_urlencoded::Serializer::new(String::new())
                .append_pair("entity", entity)
                .append_pair("attribute", fact["attribute"].as_str().unwrap())
                .finish();
            let (status, history) = get(&app, &format!("/api/facts/history?{query}")).await;
            assert_eq!(status, 200, "{history}");
            assert_eq!(history["count"], 2, "{history}");
            let old = match entity {
                "Orion" => "red",
                "gateway" => "blue",
                "port:east" => "gold",
                _ => panic!("unexpected fact name {entity}"),
            };
            assert_eq!(history["versions"][0]["value"], old);
            assert_eq!(history["versions"][1]["value"], "green");
        }
    }
}
