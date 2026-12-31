//! What a daemon that cannot serve its bank tells the one who asks: `/health`
//! answers 503 with the reason, a search answers it as an error, and a bank
//! refused before its schema is touched stays as it was.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), on one fresh bank.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::Request;
use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::config::{Config, DaemonEnv};
use crate::embed::Embedder;
use crate::service::Service;
use crate::storage::schema::SCHEMA_META_VERSION;
use crate::store::gate_tests::fixture_dsn;

async fn get(app: &Arc<crate::http::App>, path: &str) -> (u16, Value) {
    let request = Request::builder().uri(path).header("host", "127.0.0.1");
    let request = request.body(Body::empty()).unwrap();
    let response = crate::http::handle(State(app.clone()), request).await;
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX);
    (
        status,
        serde_json::from_slice(&bytes.await.unwrap()).unwrap(),
    )
}

/// The offline embedder is not the default model, whose files are checked.
fn fixture_config() -> Config {
    let mut config = Config::default();
    config.embedding.model_name = "pseudolife-test/refusal-fixture".into();
    config
}

/// `/health` of a daemon started on the bank as it is now, and the error of
/// a search when it does not serve. The daemon has ended when this returns.
async fn started(embedder: &Arc<Embedder>) -> (u16, Value, Option<String>) {
    let service = Arc::new(Service::new(
        fixture_config(),
        DaemonEnv::from_env(&|_| None).unwrap(),
        PathBuf::from("unused"),
        fixture_dsn(),
        false,
    ));
    service.use_embedder(embedder.clone()).await;
    let store = Arc::new(crate::auth::PrincipalStore::new());
    store.refresh(vec![], None, &[], std::time::Instant::now());
    let board = Arc::new(crate::board::Board::new(
        service.config.coordination.clone(),
        fixture_dsn(),
        service.clone(),
        store.clone(),
    ));
    let tokens = crate::auth::EnvTokens::from_lookup(&|_| None);
    let app = crate::http::App::new(service.clone(), tokens, store, None, board);
    let app = Arc::new(app);
    let refusal = service.ensure_init().await.err();
    if let Some(storage) = service.snapshot().storage {
        // As the daemon's own task does beside the start.
        let id = crate::board::store::initialize_bank_identity(&fixture_dsn()).await;
        service.publish_board_bank_identity(&storage, &id.unwrap());
    }
    let (status, health) = get(&app, "/health").await;
    let error = match refusal {
        None => None,
        Some(refusal) => {
            let (status, body) = get(&app, "/api/search?q=x").await;
            assert_eq!(status, 500, "{body}");
            let error = body["error"].as_str().unwrap().to_string();
            let start: String = refusal.chars().take(60).collect();
            assert!(error.contains(&start), "{error}");
            Some(error)
        }
    };
    let gone = Arc::downgrade(&service);
    drop((app, service));
    for _ in 0..500 {
        if gone.upgrade().is_none() {
            return (status, health, error);
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the daemon outlived its drop");
}

/// Refused: 503 and `reason` under `key` alone. `db` says whether the daemon
/// had opened the bank.
async fn refuses(embedder: &Arc<Embedder>, key: &str, reason: &str, db: bool) {
    let (status, health, error) = started(embedder).await;
    assert_eq!((status, &health["status"]), (503, &json!("degraded")));
    let given = health[key].as_str().unwrap_or_else(|| panic!("{health}"));
    assert!(given.starts_with(reason), "{given}");
    let other = match key {
        "init_refusal" => "not_ready",
        _ => "init_refusal",
    };
    assert!(health.get(other).is_none(), "{health}");
    assert_eq!(health.get("db"), db.then_some(&json!("ok")), "{health}");
    assert_eq!(
        (&health["ready"], &health["pending"]),
        (&json!(false), &json!(["init"]))
    );
    assert!(error.is_some());
}

async fn number(db: &Client, sql: &str) -> i64 {
    db.query_one(sql, &[]).await.unwrap().get(0)
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn health_and_search_say_why_the_bank_is_refused() {
    // The bank first: `database_tests.py` runs this without either.
    let config = crate::storage::parse_dsn(&fixture_dsn()).unwrap();
    let model =
        PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
    let embedding = fixture_config().embedding;
    let embedder = Arc::new(Embedder::load_config(&embedding, Some(&model), 1).unwrap());
    let wait = std::time::Duration::from_secs(10);
    let (db, _task) = crate::storage::connect(&config, wait).await.unwrap();

    // Vectors of another model's width: refused before any table is made.
    db.batch_execute(
        "CREATE EXTENSION IF NOT EXISTS vector; \
         CREATE TABLE entries (id BIGSERIAL PRIMARY KEY, embedding vector(384))",
    )
    .await
    .unwrap();
    let reason = "Refusing to start: entries.embedding is vector(384)";
    refuses(&embedder, "init_refusal", reason, false).await;
    let tables = "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'";
    assert_eq!(number(&db, tables).await, 1);
    db.batch_execute("DROP TABLE entries").await.unwrap();

    let (status, health, error) = started(&embedder).await;
    assert_eq!((status, &health["status"]), (200, &json!("ok")), "{health}");
    assert_eq!(
        (&health["ready"], &health["pending"]),
        (&json!(true), &json!([]))
    );
    assert_eq!((&health["db"], error), (&json!("ok"), None));
    assert_eq!(
        (&health["storage"], &health["persist_errors"]),
        (&json!("postgres"), &json!(0))
    );

    // A newer release's bank. A start would seed the missing relation again.
    db.batch_execute(
        "UPDATE meta SET value = '9999' WHERE key = 'schema_version'; \
         DELETE FROM relations WHERE name = 'uses'",
    )
    .await
    .unwrap();
    let reason = "Refusing to start: bank schema version 9999 is newer than";
    refuses(&embedder, "init_refusal", reason, false).await;
    let version = "SELECT value::text::bigint FROM meta WHERE key = 'schema_version'";
    assert_eq!(number(&db, version).await, 9999);
    let uses = "SELECT count(*) FROM relations WHERE name = 'uses'";
    assert_eq!(number(&db, uses).await, 0);
    let sql = "UPDATE meta SET value = $1 WHERE key = 'schema_version'";
    db.execute(sql, &[&json!(SCHEMA_META_VERSION)])
        .await
        .unwrap();

    // A note without a vector: it may be repaired, so the daemon tries again.
    db.batch_execute(
        "ALTER TABLE entries ALTER COLUMN embedding DROP NOT NULL; \
         INSERT INTO entries (band, text, embedding, ts, source) \
         VALUES ('flat', 'no vector', NULL, 1, 'agent')",
    )
    .await
    .unwrap();
    refuses(&embedder, "not_ready", "entry hydration failed: ", true).await;

    // A column of any width that holds another model's vectors.
    db.batch_execute(
        "DELETE FROM entries; ALTER TABLE entries ALTER COLUMN embedding TYPE vector; \
         INSERT INTO entries (band, text, embedding, ts, source) \
         VALUES ('flat', 'old model', array_fill(0.1::real, ARRAY[384])::vector, 1, 'agent')",
    )
    .await
    .unwrap();
    let reason = "Refusing to serve: 1 hydrated row(s)";
    refuses(&embedder, "init_refusal", reason, true).await;
}
