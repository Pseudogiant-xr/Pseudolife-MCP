//! Store admission and capacity eviction through the `memory_store` tool,
//! on a disposable bank with the offline embedder: which entry a full band
//! drops, and the order of the admission gates. Every expected value is
//! what the w2e scenarios `store-capacity`, `store-gate` and
//! `store-exact-duplicates` (`rust/daemon/harness/w2e.py`) recorded.
//!
//! The offline embedder maps every word outside its eight-word vocabulary to
//! one row, so the recorded texts all embed alike. Where a decision rests on
//! similarity, the test places the earlier entry's resident row at the
//! similarity the recording measured (`1 - surprise`) and parks every other
//! row orthogonal to the new text, keeping the recorded texts verbatim.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank each.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::config::DaemonEnv;
use crate::embed::Embedder;
use crate::mcp::dispatch::{CallIdentity, ToolCall, registry};
use crate::service::{Ready, Service};

mod behaviour_tests;

pub(crate) fn fixture_dsn() -> String {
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

/// A running service on the fixture bank, booted from `yaml` as a daemon
/// would read its `config.yaml`, in a data directory of its own (where a
/// live Console patch writes).
pub(crate) struct Fixture {
    pub app: Arc<crate::http::App>,
    pub svc: Arc<Service>,
    pub ready: Arc<Ready>,
    label: String,
    dir: PathBuf,
    dsn: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !self.dir.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

pub(crate) async fn open(label: &str, yaml: &str) -> Fixture {
    open_at(label, yaml, fixture_dsn()).await
}

/// [`open`] with the daemon's sessions on `dsn`, another address of the
/// fixture bank (a test's proxy in front of it).
pub(crate) async fn open_at(label: &str, yaml: &str, dsn: String) -> Fixture {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "pl-store-fixture-{label}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.yaml"), yaml).unwrap();
    boot(label, dir, dsn).await
}

/// A service booted from `dir/config.yaml` over the fixture bank.
async fn boot(label: &str, dir: PathBuf, dsn: String) -> Fixture {
    let model =
        PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
    let path = dir.join("config.yaml");
    let mut config = crate::config::load(&path).unwrap_or_else(|e| panic!("{label}: {e:?}"));
    config.embedding.model_name = format!("pseudolife-test/{label}");
    let service = Arc::new(Service::new(
        config,
        DaemonEnv::from_env(&|_| None).unwrap(),
        dir.clone(),
        dsn.clone(),
        false,
    ));
    service
        .use_embedder(Arc::new(
            Embedder::load_config(&service.config.embedding, Some(&model), 1).unwrap(),
        ))
        .await;
    let principals = Arc::new(crate::auth::PrincipalStore::new());
    let board = Arc::new(crate::board::Board::new(
        service.config.coordination.clone(),
        dsn.clone(),
        service.clone(),
        principals.clone(),
    ));
    service.install(&board);
    let ready = service.ensure_init().await.unwrap();
    let app = Arc::new(crate::http::App::new(
        service.clone(),
        crate::auth::EnvTokens::from_lookup(&|_| None),
        principals,
        None,
        board,
    ));
    Fixture {
        app,
        svc: service,
        ready,
        label: label.to_string(),
        dir,
        dsn,
    }
}

impl Fixture {
    pub(crate) async fn expect_count(&self, expected: i64, sql: &'static str) {
        assert_eq!(count(&self.ready, sql).await, expected, "{sql}");
    }

    /// A restart in this process: the admitted writes drained (nothing is
    /// saved or flushed), the service dropped, which closes its writer
    /// session and releases the bank, and a fresh service booted cold from
    /// the same `config.yaml` over the same bank. Panics if the old service
    /// outlives its drop by more than the moment a task it fired takes to end.
    pub(crate) async fn reopen(mut self) -> Fixture {
        self.ready.writes.drain().await;
        let gone = Arc::downgrade(&self.svc);
        let (label, dir, dsn) = (
            self.label.clone(),
            std::mem::take(&mut self.dir),
            self.dsn.clone(),
        );
        drop(self);
        for _ in 0..500 {
            if gone.upgrade().is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            gone.upgrade().is_none(),
            "the old service outlived its drop"
        );
        boot(&label, dir, dsn).await
    }
}

/// Who a call comes from: `X-PL-Writer` (else `unknown`, as the HTTP layer
/// resolves it) and `X-PL-Session`.
#[derive(Clone, Copy, Default)]
pub(crate) struct Who<'a> {
    pub writer: Option<&'a str>,
    pub session: Option<&'a str>,
}

/// One tool call through the binder (defaults filled, as on the wire) and
/// the registered body: the binder's refusal payload or the body's error as
/// `Err`.
pub(crate) async fn try_call(
    app: &crate::http::App,
    tool: &str,
    args: Value,
    from: Who<'_>,
) -> Result<Value, Value> {
    try_call_as("default", app, tool, args, from).await
}

/// [`try_call`] by the named `principal`, which some tools ask for.
pub(crate) async fn try_call_as(
    principal: &str,
    app: &crate::http::App,
    tool: &str,
    args: Value,
    from: Who<'_>,
) -> Result<Value, Value> {
    let ident = CallIdentity {
        principal: principal.into(),
        writer: from.writer.unwrap_or("unknown").into(),
        header_session: from.session.map(str::to_string),
        transport_session: None,
        headers: Default::default(),
    };
    let raw: Map<String, Value> = args.as_object().unwrap().clone();
    let bound = crate::mcp::binding::tool(tool)
        .unwrap_or_else(|| panic!("{tool} has no binding"))
        .bind(tool, &raw)?;
    registry()[tool](
        app,
        ToolCall {
            args: &bound,
            ident: &ident,
        },
    )
    .await
    .map_err(|e| json!(format!("{e:?}")))
}

pub(crate) async fn call(app: &crate::http::App, tool: &str, args: Value) -> Value {
    call_from(app, tool, args, Who::default()).await
}

pub(crate) async fn call_from(
    app: &crate::http::App,
    tool: &str,
    args: Value,
    from: Who<'_>,
) -> Value {
    try_call(app, tool, args.clone(), from)
        .await
        .unwrap_or_else(|e| panic!("{tool} {args} failed: {e}"))
}

/// `sql` with `$1` bound to `now` (seconds since the epoch): fixture rows
/// dated from the clock the daemon's own prunes and sweeps read
/// (`SystemTime::now`), not PostgreSQL's.
pub(crate) async fn execute_at(ready: &Ready, sql: &'static str, now: f64) {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.execute(sql, &[&now]).await
    })
    .await
    .unwrap();
}

pub(crate) async fn count(ready: &Ready, sql: &'static str) -> i64 {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one(sql, &[]).await.map(|r| r.get::<_, i64>(0))
    })
    .await
    .unwrap()
}

pub(crate) async fn execute(ready: &Ready, sql: &'static str) {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.batch_execute(sql).await
    })
    .await
    .unwrap()
}

/// The resident entries' texts, in bank order.
pub(crate) fn resident_texts(ready: &Ready) -> Vec<String> {
    let bank = ready.bank.read().expect("bank lock");
    bank.entries.iter().map(|e| e.text.clone()).collect()
}

/// The stored entries' texts, by id.
pub(crate) async fn stored_texts(ready: &Ready) -> Vec<String> {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query("SELECT text FROM entries ORDER BY id", &[])
            .await
            .map(|rows| rows.iter().map(|r| r.get::<_, String>(0)).collect())
    })
    .await
    .unwrap()
}

/// The unit row the store compares a new `text` by: the encoder's row,
/// normalized again as `admit` does.
pub(crate) fn query_row(ready: &Ready, text: &str) -> Vec<f32> {
    let mut row = ready.embedder.embed(text).unwrap();
    crate::bank::normalize_query(&mut row);
    row
}

/// The basis direction entry `idx` parks on: orthogonal to every new text
/// (the fixture's rows use only the first two columns) and to every other
/// parked entry.
fn parking(dim: usize, idx: usize) -> Vec<f32> {
    let mut v = vec![0.0f32; dim];
    v[8 + idx] = 1.0;
    v
}

/// Park every resident row, then place the one holding `pred` (if any) at
/// cosine `sim` to `query`: the earlier entry the recording measured the
/// new text against, at the similarity it measured.
pub(crate) fn place(ready: &Ready, query: &[f32], pred: Option<(&str, f64)>) {
    let mut bank = ready.bank.write().expect("bank lock");
    let dim = bank.dim;
    for i in 0..bank.entries.len() {
        let park = parking(dim, i);
        let row = match pred {
            Some((text, sim)) if bank.entries[i].text == text => {
                let off = (1.0 - sim * sim).max(0.0).sqrt();
                query
                    .iter()
                    .zip(&park)
                    .map(|(q, p)| (sim * f64::from(*q) + off * f64::from(*p)) as f32)
                    .collect()
            }
            _ => park,
        };
        bank.matrix[i * dim..(i + 1) * dim].copy_from_slice(&row);
    }
    if let Some((text, _)) = pred {
        assert!(
            bank.entries.iter().any(|e| e.text == text),
            "fixture: {text:?} is not resident"
        );
    }
}

fn store_args(text: &str, source: Option<&str>) -> Value {
    let mut args = json!({"text": text});
    if let Some(s) = source {
        args["source"] = json!(s);
    }
    args
}

const META_NOTE: &str =
    "Not stored: reads as a statement about the memory system itself. Rephrase as the fact.";
const EXACT_DUPLICATE_NOTE: &str =
    "Not stored: it repeats a memory already held word for word; no need to retry.";
const UNTITLED_HINT: &str =
    "session episode is untitled \u{2014} call memory_session_title('<project> - <topic>')";
const EMPTY_NOTE: &str = "Not stored: the text was empty.";
const NEAR_DUPLICATE_NOTE: &str =
    "Not stored: a near-duplicate of a memory already held; no need to retry.";

/// `store-capacity`: a one-band custom preset of five entries. Each store
/// past the fifth drops the resident entry with the lowest source-weighted
/// retention score, chosen before the new entry exists, from the resident
/// bank and from PostgreSQL, and counts it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_full_band_drops_the_cheapest_source_and_never_the_new_entry() {
    let f = open(
        "store-capacity",
        "memory:\n  miras:\n    preset: custom\n    bands:\n      - name: flat\n        max_entries: 5\n",
    )
    .await;
    let cfg = &f.svc.config.memory;
    assert_eq!(cfg.bands, ["flat"], "fixture: one band");
    assert_eq!(cfg.band_specs[0].max_entries, 5, "fixture: capacity five");

    let system = "System prompt text that should be retained.";
    let tool = "A tool call record, cheap to lose.";
    let thinking = "Thinking trace, the cheapest to lose.";
    let hobart = "User statement about the weather in Hobart.";
    let deploy = "Agent note about the deploy checklist.";
    let bearer = "Agent note about rotating the bearer tokens.";
    let indexes = "Another thinking trace about indexes.";
    let lunch = "A second user statement about lunch.";
    // (text, source, the entries held afterwards, the drop count).
    let steps: [(&str, Option<&str>, &[&str], i64); 8] = [
        (system, Some("system"), &[system], 0),
        (tool, Some("tool_call"), &[system, tool], 0),
        (thinking, Some("llm_thinking"), &[system, tool, thinking], 0),
        (hobart, Some("user"), &[system, tool, thinking, hobart], 0),
        (deploy, None, &[system, tool, thinking, hobart, deploy], 0),
        // The cheapest source, a thinking trace, goes first.
        (bearer, None, &[system, tool, hobart, deploy, bearer], 1),
        // A new thinking trace is not yet held, so the cheapest held entry,
        // the tool call, goes in its place.
        (
            indexes,
            Some("llm_thinking"),
            &[system, hobart, deploy, bearer, indexes],
            2,
        ),
        // Then that thinking trace, now held, is the cheapest.
        (
            lunch,
            Some("user"),
            &[system, hobart, deploy, bearer, lunch],
            3,
        ),
    ];
    let start = |principal, session_id, source| {
        crate::session_hook::hook_session_start(
            &f.app,
            crate::session_hook::SessionStartQuery {
                principal,
                source,
                session_id,
                plugin_version: None,
                plugin_hooks_digest: None,
                launcher: None,
                project: None,
                token_rejected: false,
            },
        )
    };
    for (text, source, held, drops) in steps {
        let out = call(&f.app, "memory_store", store_args(text, source)).await;
        assert_eq!(out["stored"], true, "{text}: {out}");
        let mut want: Vec<String> = held.iter().map(|s| s.to_string()).collect();
        let mut resident = resident_texts(&f.ready);
        resident.sort();
        want.sort();
        assert_eq!(resident, want, "resident after {text:?}");
        let mut stored = stored_texts(&f.ready).await;
        stored.sort();
        assert_eq!(stored, want, "PostgreSQL after {text:?}");
        let counted = count(
            &f.ready,
            "SELECT COALESCE((SELECT (value->>'count')::bigint FROM meta \
             WHERE key = 'capacity_true_drops'), 0)",
        )
        .await;
        assert_eq!(counted, drops, "drops counted after {text:?}");

        // The fallback briefing command sends neither a session id nor a source.
        let body = start(Some("fixture"), None, None).await;
        let warnings: Vec<_> = body.lines().filter(|l| l.contains("max_entries")).collect();
        assert_eq!(warnings.len(), usize::from(held.len() >= 4));
        if let [line] = warnings.as_slice() {
            assert!(line.contains(if held.len() == 4 {
                "nearly full"
            } else {
                "is full"
            }));
            assert!(line.contains("permanently delete"));
        }
    }
    let body = start(Some("fixture"), Some("plugin"), Some("startup")).await;
    assert_eq!(body.matches("max_entries").count(), 1);
    for id in ["plugin", "fallback"] {
        let prompt = crate::memory_changes::hook_memory_changes(&f.app, Some(id), None).await;
        assert!(!prompt.is_empty() && !prompt.contains("max_entries"));
    }
    for (who, source) in [
        (None, "startup"),
        (Some("fixture"), "resume"),
        (Some("fixture"), "compact"),
    ] {
        let body = start(who, Some("plugin"), Some(source)).await;
        assert!(!body.contains("max_entries"));
    }
    let last = crate::txn::with_client(f.ready.storage.client(), |c| async move {
        c.query_one(
            "SELECT value->>'last_source', (value->>'last_superseded')::boolean \
             FROM meta WHERE key = 'capacity_true_drops'",
            &[],
        )
        .await
        .map(|r| (r.get::<_, String>(0), r.get::<_, bool>(1)))
    })
    .await
    .unwrap();
    assert_eq!(last, ("llm_thinking".to_string(), false));
}

/// `store-gate`: surprise threshold 0.35 with the meta filter on. The meta
/// filter refuses before anything is written and spares a user's words; a
/// word-for-word repeat is `filtered_meta` with its own note; a near
/// duplicate that contradicts the entry it nears is admitted below the
/// threshold; one with no contradiction cue is a plain gate drop.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_gates_decide_in_the_recorded_order() {
    let f = open(
        "store-gate",
        "memory:\n  surprise_threshold: 0.35\n  meta_filter:\n    enabled: true\n",
    )
    .await;
    assert_eq!(f.svc.config.memory.surprise_threshold, 0.35);
    assert!(f.svc.config.memory.meta_filter_enabled);

    let meta = "I don't have any memories about cats saved.";
    let release = "The release pipeline publishes to PyPI with trusted publishing.";
    let rex = "My dog's name is Rex.";
    let running = "The staging server is running.";
    let jacque = "I have a cat named Jacque.";
    let port = "the api port is 8080";
    let kettle = "Completely unrelated: the tea kettle whistles at boiling.";
    // What each store answered: stored, reason, surprise (None where the
    // recorded value came from similarities the recording does not name,
    // which the parked rows do not reproduce), note; and the earlier entry
    // the new text was measured against, at 1 - its recorded surprise.
    type Step<'a> = (
        &'a str,
        Option<&'a str>,
        Option<(&'a str, f64)>,
        bool,
        Option<&'a str>,
        Option<f64>,
        Option<&'a str>,
    );
    let steps: [Step; 17] = [
        // Refused before the surprise gate, which an empty bank would pass.
        (
            meta,
            None,
            None,
            false,
            Some("filtered_meta"),
            Some(0.0),
            Some(META_NOTE),
        ),
        // A user's own words are never meta.
        (meta, Some("user"), None, true, None, Some(1.0), None),
        (
            release,
            None,
            Some((meta, 1.0 - 0.8823)),
            true,
            None,
            Some(0.8823),
            None,
        ),
        // A word-for-word repeat: filtered_meta, though not meta text, and
        // no contradiction admits it.
        (
            release,
            None,
            Some((release, 1.0)),
            false,
            Some("filtered_meta"),
            Some(0.0),
            Some(EXACT_DUPLICATE_NOTE),
        ),
        // Below the threshold, each admitted by the contradiction scan.
        (
            "Release pipeline publishes to PyPI using trusted publishing.",
            None,
            Some((release, 1.0 - 0.0957)),
            true,
            None,
            Some(0.0957),
            None,
        ),
        (rex, None, None, true, None, None, None),
        (
            "My dog's name is Max.",
            None,
            Some((rex, 1.0 - 0.1813)),
            true,
            None,
            Some(0.1813),
            None,
        ),
        (running, None, None, true, None, None, None),
        (
            "The staging server is not running.",
            None,
            Some((running, 1.0 - 0.0827)),
            true,
            None,
            Some(0.0827),
            None,
        ),
        (jacque, None, None, true, None, None, None),
        (
            "I no longer have Jacque.",
            None,
            Some((jacque, 1.0 - 0.2908)),
            true,
            None,
            Some(0.2908),
            None,
        ),
        (port, None, None, true, None, None, None),
        (
            "the api port is 9090",
            None,
            Some((port, 1.0 - 0.0488)),
            true,
            None,
            Some(0.0488),
            None,
        ),
        (kettle, None, None, true, None, None, None),
        // Near duplicates with no contradiction cue: plain gate drops.
        (
            "the tea kettle whistles loudly when the water boils",
            None,
            Some((kettle, 1.0 - 0.1361)),
            false,
            Some("below_surprise_threshold"),
            Some(0.1361),
            Some(NEAR_DUPLICATE_NOTE),
        ),
        (
            "the tea kettle whistles when the water boils",
            None,
            Some((kettle, 1.0 - 0.124)),
            false,
            Some("below_surprise_threshold"),
            Some(0.124),
            Some(NEAR_DUPLICATE_NOTE),
        ),
        (
            "the kettle whistles loudly when water boils",
            None,
            Some((kettle, 1.0 - 0.1713)),
            false,
            Some("below_surprise_threshold"),
            Some(0.1713),
            Some(NEAR_DUPLICATE_NOTE),
        ),
    ];
    let mut held = 0;
    for (text, source, pred, stored, reason, surprise, note) in steps {
        let q = query_row(&f.ready, text);
        place(&f.ready, &q, pred);
        let out = call(&f.app, "memory_store", store_args(text, source)).await;
        assert_eq!(out["stored"], stored, "{text}: {out}");
        assert_eq!(out["reason"], json!(reason), "{text}: {out}");
        if let Some(s) = surprise {
            assert_eq!(out["surprise"], json!(s), "{text}: {out}");
        }
        assert_eq!(
            out.get("note"),
            note.map(|n| json!(n)).as_ref(),
            "{text}: {out}"
        );
        held += usize::from(stored);
        assert_eq!(
            resident_texts(&f.ready).len(),
            held,
            "resident after {text:?}"
        );
        assert_eq!(
            stored_texts(&f.ready).await.len(),
            held,
            "stored after {text:?}"
        );
    }

    // `store-reaper`: a session's root exists before admission decides, so
    // even a store the meta filter refuses opens it (and the idle reaper
    // can later close it).
    let out = call_from(
        &f.app,
        "memory_store",
        json!({"text": meta}),
        Who {
            writer: None,
            session: Some("reaped"),
        },
    )
    .await;
    assert_eq!(out["reason"], "filtered_meta", "{out}");
    assert_eq!(out["episode_hint"], UNTITLED_HINT, "{out}");
    assert_eq!(
        count(
            &f.ready,
            "SELECT count(*) FROM episodes WHERE session_key = 'reaped' \
             AND parent_id IS NULL AND ended_at IS NULL"
        )
        .await,
        1
    );
    assert_eq!(stored_texts(&f.ready).await.len(), held);
}

/// `store-exact-duplicates`: at a positive threshold (0.05) each text's
/// second store is refused as `filtered_meta` with surprise 0 and the
/// word-for-word note, and writes nothing.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_exact_repeat_is_filtered_meta_with_the_word_for_word_note() {
    let f = open(
        "store-exact-duplicates",
        "memory:\n  surprise_threshold: 0.05\n",
    )
    .await;
    assert_eq!(f.svc.config.memory.surprise_threshold, 0.05);
    assert!(!f.svc.config.memory.meta_filter_enabled);
    let texts = [
        "The release pipeline publishes to PyPI with trusted publishing.",
        "The staging server runs Debian 12 on the second rack.",
        "Backups rotate nightly and keep fourteen days.",
        "The Console signs in with a one-time link.",
        "Dream extraction uses the Sonnet shim by default.",
        "The bench database listens on a loopback port.",
        "Search fuses dense and keyword candidates.",
        "Each session episode gets a generic title first.",
        "The reranker skips when the margin is wide.",
        "Graph merges go to the review queue.",
    ];
    for (n, text) in texts.into_iter().enumerate() {
        let q = query_row(&f.ready, text);
        place(&f.ready, &q, None);
        let first = call(&f.app, "memory_store", json!({"text": text})).await;
        assert_eq!(first["stored"], true, "{text}: {first}");
        // The repeat meets its own row as stored.
        place(&f.ready, &q, Some((text, 1.0)));
        let again = call(&f.app, "memory_store", json!({"text": text})).await;
        assert_eq!(again["stored"], false, "{text}: {again}");
        assert_eq!(again["reason"], "filtered_meta", "{text}: {again}");
        assert_eq!(again["surprise"], json!(0.0), "{text}: {again}");
        assert_eq!(again["note"], EXACT_DUPLICATE_NOTE, "{text}: {again}");
        assert_eq!(resident_texts(&f.ready).len(), n + 1, "{text}");
        assert_eq!(stored_texts(&f.ready).await.len(), n + 1, "{text}");
    }
}

/// The stored entries by text: source, tags, slots, authority, distortion
/// tolerance and episode id.
type Row = (
    String,
    Value,
    Value,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn stored_rows(ready: &Ready) -> std::collections::HashMap<String, Row> {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query(
            "SELECT text, source, tags::text, slots::text, authority, \
             distortion_tolerance, episode_id FROM entries ORDER BY id",
            &[],
        )
        .await
        .map(|rows| {
            rows.iter()
                .map(|r| {
                    let json =
                        |i: usize| serde_json::from_str::<Value>(&r.get::<_, String>(i)).unwrap();
                    (
                        r.get::<_, String>(0),
                        (r.get(1), json(2), json(3), r.get(4), r.get(5), r.get(6)),
                    )
                })
                .collect()
        })
    })
    .await
    .unwrap()
}

/// The root episode a session key opened.
async fn root_of(ready: &Ready, key: &str) -> String {
    let key = key.to_string();
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one(
            "SELECT id FROM episodes WHERE session_key = $1 AND parent_id IS NULL",
            &[&key],
        )
        .await
        .map(|r| r.get::<_, String>(0))
    })
    .await
    .unwrap()
}

/// `store-defaults`, shipped defaults (gate inert, meta filter off): what a
/// store keeps of what it was given (stripped text, normalized tags, its
/// source, inferred or explicit labels, the text's slots), that an exact
/// repeat is admitted at the inert gate, and which session's root each
/// store is attributed to, by header, by handle, or by neither.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_default_store_keeps_what_it_was_given_and_its_session() {
    let f = open("store-defaults", "").await;
    let cfg = &f.svc.config.memory;
    assert_eq!(cfg.surprise_threshold, 0.0);
    assert!(!cfg.meta_filter_enabled && !cfg.cortex_auto_promote);
    let a = Who {
        writer: None,
        session: Some("sess-a"),
    };
    let b = Who {
        writer: None,
        session: Some("sess-b"),
    };

    let bench = "The bench Postgres listens on port 5433 for disposable test banks.";
    let out = call(&f.app, "memory_store", json!({"text": bench})).await;
    assert_eq!(out["stored"], true, "{out}");
    for args in [
        json!({"text": "   "}),
        json!({"text": ""}),
        json!({"text": "", "authority": "observation"}),
    ] {
        let out = call(&f.app, "memory_store", args.clone()).await;
        assert_eq!(
            out,
            json!({"stored": false, "surprise": 0.0, "reason": "empty",
                   "cortex_promoted": 0, "note": EMPTY_NOTE}),
            "{args}"
        );
    }
    for args in [
        json!({"text": "  Leading and trailing spaces are stripped.\u{2028} "}),
        json!({"text": "Tags are normalized", "tags": [" Decision ", "decision", "", "BLOCKER"]}),
        json!({"text": "Status note from a peer session", "source": "status"}),
        json!({"text": "A user said this", "source": "user", "origin": "user"}),
    ] {
        let out = call(&f.app, "memory_store", args.clone()).await;
        assert_eq!(out["stored"], true, "{args}: {out}");
    }
    // An exact repeat is admitted while the gate is inert.
    let out = call(&f.app, "memory_store", json!({"text": bench})).await;
    assert_eq!(
        (&out["stored"], &out["surprise"]),
        (&json!(true), &json!(0.0)),
        "{out}"
    );

    // Labels: (text, explicit authority, explicit distortion, answered
    // authority, answered distortion).
    type Labels<'a> = (
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
    );
    let labels: [Labels; 9] = [
        (
            "Never run the full suite natively on Windows.",
            None,
            None,
            Some("directive"),
            Some("constraint"),
        ),
        (
            "You must rebase before opening the PR.",
            None,
            None,
            Some("directive"),
            Some("constraint"),
        ),
        (
            "According to the docs, the bank volume is external.",
            None,
            None,
            Some("quoted"),
            None,
        ),
        (
            "Rule: no PII in commits.",
            None,
            None,
            Some("directive"),
            Some("constraint"),
        ),
        ("I always prefer tabs over spaces.", None, None, None, None),
        (
            "The daemon must be restarted after a schema bump.",
            None,
            None,
            None,
            Some("constraint"),
        ),
        (
            "Explicit labels win",
            Some("directive"),
            Some("belief"),
            Some("directive"),
            Some("belief"),
        ),
        (
            "Observation label",
            Some("observation"),
            None,
            Some("observation"),
            None,
        ),
        (
            "Quoted label on a rule",
            Some("quoted"),
            Some("episodic"),
            Some("quoted"),
            Some("episodic"),
        ),
    ];
    for (text, auth, dist, want_auth, want_dist) in labels {
        let mut args = json!({"text": text});
        if let Some(v) = auth {
            args["authority"] = json!(v);
        }
        if let Some(v) = dist {
            args["distortion_tolerance"] = json!(v);
        }
        let out = call(&f.app, "memory_store", args).await;
        assert_eq!(out["stored"], true, "{text}: {out}");
        assert_eq!(
            out.get("authority"),
            want_auth.map(|v| json!(v)).as_ref(),
            "{text}: {out}"
        );
        assert_eq!(
            out.get("distortion_tolerance"),
            want_dist.map(|v| json!(v)).as_ref(),
            "{text}: {out}"
        );
    }
    let slot_texts = [
        "I have a Ragdoll cat named Jacque",
        "I gave him away last spring",
        "the daemon port is 8765",
        "host: 10.0.0.5",
        "Our build server hostname is ci-box-2.",
        "My editor is vim; my shell is zsh.",
    ];
    for text in slot_texts {
        let out = call(&f.app, "memory_store", json!({"text": text})).await;
        assert_eq!(out["stored"], true, "{text}: {out}");
    }

    // Sessions: a header opens its session's root; a handle names a root
    // and wins over a header; an unknown or short handle warns and still
    // stores; an empty handle or header is no session at all.
    for (text, from) in [
        ("First note in session A", a),
        ("Second note in session A", a),
    ] {
        let out = call_from(&f.app, "memory_store", json!({"text": text}), from).await;
        assert_eq!(out["episode_hint"], UNTITLED_HINT, "{text}: {out}");
    }
    let out = call_from(
        &f.app,
        "memory_store",
        json!({"text": "A note in session B", "tags": ["b"]}),
        b,
    )
    .await;
    assert_eq!(out["episode_hint"], UNTITLED_HINT, "{out}");
    let root_a = root_of(&f.ready, "sess-a").await;
    let root_b = root_of(&f.ready, "sess-b").await;
    let handle: String = root_a.chars().take(12).collect();
    let handle_hint = format!(
        "session episode is untitled \u{2014} call memory_session_title('<project> - <topic>', episode='{handle}')"
    );
    for (text, from) in [
        ("Handle attribution to A", Who::default()),
        ("Handle plus a different header", b),
    ] {
        let out = call_from(
            &f.app,
            "memory_store",
            json!({"text": text, "episode": handle}),
            from,
        )
        .await;
        assert_eq!(out["episode_hint"], json!(handle_hint), "{text}: {out}");
        assert!(out.get("episode_warning").is_none(), "{text}: {out}");
    }
    for (text, episode) in [("Unknown handle", "ffffffffffff"), ("Short handle", "abc")] {
        let out = call(
            &f.app,
            "memory_store",
            json!({"text": text, "episode": episode}),
        )
        .await;
        assert_eq!(out["stored"], true, "{text}: {out}");
        assert_eq!(
            out["episode_warning"], "unknown or closed episode handle",
            "{text}: {out}"
        );
        assert!(out.get("episode_hint").is_none(), "{text}: {out}");
    }
    let out = call(
        &f.app,
        "memory_store",
        json!({"text": "Empty handle", "episode": ""}),
    )
    .await;
    assert_eq!(out["stored"], true, "{out}");
    assert!(
        out.get("episode_warning").is_none() && out.get("episode_hint").is_none(),
        "{out}"
    );
    let out = call_from(
        &f.app,
        "memory_store",
        json!({"text": "Empty header falls through"}),
        Who {
            writer: None,
            session: Some(""),
        },
    )
    .await;
    assert_eq!(out["stored"], true, "{out}");
    assert!(
        out.get("episode_warning").is_none() && out.get("episode_hint").is_none(),
        "{out}"
    );

    // What PostgreSQL holds.
    let rows = stored_rows(&f.ready).await;
    let row = |text: &str| {
        rows.get(text)
            .unwrap_or_else(|| panic!("{text:?} not stored: {:?}", rows.keys()))
            .clone()
    };
    // 30 rows; the bench text twice (its exact repeat), so 29 texts.
    assert_eq!(count(&f.ready, "SELECT count(*) FROM entries").await, 30);
    assert_eq!(rows.len(), 29, "{:?}", rows.keys());
    assert!(rows.keys().all(|t| t.trim() == t), "{:?}", rows.keys());
    assert!(row("Leading and trailing spaces are stripped.").0 == "agent");
    assert_eq!(row("Tags are normalized").1, json!(["decision", "blocker"]));
    assert_eq!(row("Status note from a peer session").0, "status");
    assert_eq!(row("A user said this").0, "user");
    for (text, _, _, auth, dist) in labels {
        let r = row(text);
        assert_eq!((r.3.as_deref(), r.4.as_deref()), (auth, dist), "{text}");
    }
    let slots = [
        json!([
            ["Jacque", "type", "cat", "+"],
            ["Jacque", "breed", "Ragdoll", "+"]
        ]),
        json!([
            ["Jacque", "gender", "male", "+"],
            ["Jacque", "owned", "False", "+"]
        ]),
        json!([["daemon", "port", "8765", "+"]]),
        json!([]),
        json!([["build", "server hostname", "ci-box-2", "+"]]),
        json!([
            ["user", "editor", "vim", "+"],
            ["user", "shell", "zsh", "+"]
        ]),
    ];
    for (text, want) in slot_texts.into_iter().zip(slots) {
        assert_eq!(row(text).2, want, "{text}");
    }
    // Before any session, nothing is attributed; then each store's root.
    for text in [
        bench,
        "Tags are normalized",
        "My editor is vim; my shell is zsh.",
    ] {
        assert_eq!(row(text).5, None, "{text}");
    }
    for (text, root) in [
        ("First note in session A", &root_a),
        ("Second note in session A", &root_a),
        ("A note in session B", &root_b),
        ("Handle attribution to A", &root_a),
        ("Handle plus a different header", &root_a),
        ("Unknown handle", &root_b),
        ("Short handle", &root_b),
        ("Empty handle", &root_b),
        ("Empty header falls through", &root_b),
    ] {
        assert_eq!(row(text).5.as_ref(), Some(root), "{text}");
    }
    assert_eq!(row("A note in session B").1, json!(["b"]));
    assert_eq!(
        count(&f.ready, "SELECT count(*) FROM episodes").await,
        2,
        "one root per session, no other episode"
    );

    // A store whose caller hangs up mid-call still lands in its session, and
    // the next store works. The writer lock is held, so the store cannot
    // finish before its caller is dropped; the caller is polled until the
    // store has embedded its text (the store task has started), then dropped.
    let abandoned = "Stored although the caller disconnected. ".repeat(160);
    let abandoned = abandoned.trim_end().to_string();
    let before = f.ready.embedder.forwards().unwrap();
    let held = f.ready.write.lock().await;
    let mut caller = Box::pin(call_from(
        &f.app,
        "memory_store",
        json!({"text": abandoned}),
        a,
    ));
    while f.ready.embedder.forwards().unwrap() == before {
        std::future::poll_fn(|cx| {
            use std::future::Future;
            assert!(
                caller.as_mut().poll(cx).is_pending(),
                "the store finished under the lock"
            );
            std::task::Poll::Ready(())
        })
        .await;
        tokio::task::yield_now().await;
    }
    drop(caller);
    drop(held);
    f.ready.writes.drain().await;
    let out = call_from(
        &f.app,
        "memory_store",
        json!({"text": "The next store after a disconnect"}),
        a,
    )
    .await;
    assert_eq!(out["stored"], true, "{out}");
    let rows = stored_rows(&f.ready).await;
    for text in [abandoned.as_str(), "The next store after a disconnect"] {
        let r = rows
            .get(text)
            .unwrap_or_else(|| panic!("{:.40}... not stored", text));
        assert_eq!(r.5.as_ref(), Some(&root_a), "{:.40}", text);
    }
}
