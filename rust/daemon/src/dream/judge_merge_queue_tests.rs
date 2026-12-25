//! Folding one entity into another keeps the review queue whole (#1516).
//!
//! Every pending merge, junk and link proposal on the folded entity is
//! re-pointed to the survivor or closed with a `merge_decisions` row that
//! names the fold, and a decided link row keeps its verdict. A re-pointed
//! row takes a new id, so a caller still holding the old one (a batch, a
//! stale listing) is refused instead of settling a pair it never saw, and
//! an automatic rejection's record retires instead of reopening the row. A
//! moved pending row carries none of the old pair's votes (they are kept in
//! its `moved` row and never count), so the judge judges the new pair
//! afresh.
//! Checked through
//! each fold the daemon makes on its own (the Console accept, the merge
//! judge's accept, the deep dream's exact-duplicate merge), in both stored
//! directions: the fold direction is re-derived from the evidence, so the
//! entity a proposal stored as the target can be the one folded.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`) on a disposable bank
//! with the offline embedder, through the real tool bodies.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio_postgres::Client;

use super::{Compat, Review, Row, accept_locked, in_txn, rj};
use crate::config::{Config, DaemonEnv};
use crate::embed::Embedder;
use crate::mcp::dispatch::{CallIdentity, ToolCall, registry};
use crate::service::Service;
use crate::storage::graph::{self, norm_name};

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

async fn fixture_app() -> crate::http::App {
    let dsn = fixture_dsn();
    let model =
        PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
    let mut config = Config::default();
    config.embedding.model_name = "pseudolife-test/merge-queue-fixture".into();
    let service = Arc::new(Service::new(
        config,
        DaemonEnv::from_env(&|_| None).unwrap(),
        model.parent().unwrap().to_owned(),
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
        dsn,
        service.clone(),
        principals.clone(),
    ));
    service.install(&board);
    service.ensure_init().await.unwrap();
    crate::http::App::new(
        service,
        crate::auth::EnvTokens::from_lookup(&|_| None),
        principals,
        None,
        board,
    )
}

/// One tool call through the binder and the registered body.
async fn call(app: &crate::http::App, tool: &str, args: Value) -> Value {
    try_call(app, tool, args)
        .await
        .unwrap_or_else(|e| panic!("{tool} failed: {e:?}"))
}

/// [`call`], with the body's error.
async fn try_call(
    app: &crate::http::App,
    tool: &str,
    args: Value,
) -> Result<Value, crate::mcp::dispatch::ToolError> {
    let ident = CallIdentity {
        principal: "default".into(),
        writer: "fixture".into(),
        header_session: None,
        transport_session: None,
        headers: Default::default(),
    };
    let raw: Map<String, Value> = args.as_object().unwrap().clone();
    let bound = crate::mcp::binding::tool(tool)
        .unwrap_or_else(|| panic!("{tool} has no binding"))
        .bind(tool, &raw)
        .unwrap_or_else(|e| panic!("{tool} refused {raw:?}: {e}"));
    registry()[tool](
        app,
        ToolCall {
            args: &bound,
            ident: &ident,
        },
    )
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Caller {
    Console,
    Judge,
    Deep,
}

impl Caller {
    fn decided_by(self) -> &'static str {
        match self {
            Caller::Console => "agent",
            Caller::Judge => "dream-judge",
            Caller::Deep => "dream-auto",
        }
    }
}

/// The ids one scenario seeded. `folded` is the entity the fold must
/// remove and `survivor` the one it keeps, whatever the stored direction.
#[derive(Debug, Default)]
struct Seed {
    folded: i64,
    survivor: i64,
    peer: i64,
    dup_peer: i64,
    /// The merge proposal the caller accepts (Console, judge), or a pending
    /// merge proposal on the folded pair (deep exact merge).
    accepted: i64,
    repoint_merge: i64,
    dup_merge: i64,
    dup_merge_target: i64,
    dismissed_merge: i64,
    junk: i64,
    repoint_link: i64,
    dup_link: i64,
    dup_link_target: i64,
    self_link: i64,
    rejected_link: i64,
    rejected_meets_pending: i64,
    pending_target: i64,
    accepted_dup: i64,
    accepted_target: i64,
    rejected_self: i64,
    /// A link the merge judge rejected on its own, with its automatic
    /// decision record.
    auto_rejected: i64,
    /// Rows naming the folded entity in their second column.
    repoint_merge_into: i64,
    repoint_link_dst: i64,
    /// A pending merge duplicating a rejected one once moved.
    decided_dup: i64,
    decided_dup_target: i64,
    /// A decided analyzer link on the folded entity, and its other end.
    analyzer_link: i64,
    analyzer_peer: i64,
}

async fn sql_one(
    c: &Client,
    sql: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> i64 {
    crate::txn::run(c, |c| async move { c.query_one(sql, params).await })
        .await
        .unwrap_or_else(|e| panic!("fixture: {sql}: {e}"))
        .get(0)
}

async fn sql_exec(c: &Client, sql: &str, params: &[&(dyn tokio_postgres::types::ToSql + Sync)]) {
    crate::txn::run(c, |c| async move { c.execute(sql, params).await })
        .await
        .unwrap_or_else(|e| panic!("fixture: {sql}: {e}"));
}

async fn entity(c: &Client, display: &str) -> i64 {
    graph::ensure_entity(c, &norm_name(display), Some(display), None)
        .await
        .unwrap()
}

async fn edge(c: &Client, src: i64, dst: i64) {
    graph::upsert_edge(
        c,
        graph::Edge {
            src_id: src,
            relation: "uses",
            dst_id: dst,
            confidence: 0.8,
            origin: Some("action"),
            revive: true,
            source_entry_ids: &[],
        },
    )
    .await
    .unwrap();
}

/// A merge (`into = Some`) or junk proposal; `voted` stamps two agreeing
/// judge opinions.
async fn entity_prop(
    c: &Client,
    kind: &str,
    entity_id: i64,
    into: Option<i64>,
    voted: bool,
) -> i64 {
    let (v, conf, model) = if voted {
        (Some("accept"), Some(0.91_f32), Some("fixture-judge"))
    } else {
        (None, None, None)
    };
    sql_one(
        c,
        "INSERT INTO entity_proposals (kind, entity_id, into_id, score, reason, created_at, \
         judge_verdict, judge_confidence, judge_model, judge_served_model, \
         judge2_verdict, judge2_confidence, judge2_model) \
         VALUES ($1, $2, $3, 0.7, 'fixture', 1, $4, $5, $6, $6, $4, $5, $6) RETURNING id",
        &[&kind, &entity_id, &into, &v, &conf, &model],
    )
    .await
}

async fn link_prop(
    c: &Client,
    src: i64,
    relation: &str,
    dst: i64,
    status: &str,
    voted: bool,
) -> i64 {
    let (v, conf, model) = if voted {
        (Some("accept"), Some(0.9_f32), Some("fixture-judge"))
    } else {
        (None, None, None)
    };
    let decided: Option<f64> = (status != "pending").then_some(5.0);
    let by: Option<&str> = (status != "pending").then_some("agent");
    sql_one(
        c,
        "INSERT INTO edge_proposals (src_id, relation, dst_id, confidence, similarity, rationale, \
         source, created_at, status, decided_by, decided_at, \
         judge_verdict, judge_confidence, judge_model, \
         judge2_verdict, judge2_confidence, judge2_model) \
         VALUES ($1, $2, $3, 0.6, NULL, 'fixture', 'deep-dream', 1, $4, $5, $6, \
         $7, $8, $9, $7, $8, $9) RETURNING id",
        &[
            &src, &relation, &dst, &status, &by, &decided, &v, &conf, &model,
        ],
    )
    .await
}

/// Seed one scenario. `flip` stores the folded pair the other way round
/// (and creates its entities in the other order), so the fold runs against
/// the stored direction.
async fn seed(c: &Client, tag: &str, flip: bool) -> Seed {
    let mut s = Seed::default();
    // An exact-duplicate pair (same token set), so the deep dream folds it.
    let (f_name, s_name) = (
        format!("Osprey {tag} anchor"),
        format!("anchor {tag} osprey"),
    );
    if flip {
        s.survivor = entity(c, &s_name).await;
        s.folded = entity(c, &f_name).await;
    } else {
        s.folded = entity(c, &f_name).await;
        s.survivor = entity(c, &s_name).await;
    }
    s.peer = entity(c, &format!("Kestrel {tag} harbor")).await;
    s.dup_peer = entity(c, &format!("Heron {tag} beacon")).await;
    let dismissed_peer = entity(c, &format!("Plover {tag} lantern")).await;
    let other = entity(c, &format!("Gannet {tag} quarry")).await;
    // The survivor carries the evidence: every caller folds the other one.
    for hub in [format!("Wren {tag} meadow"), format!("Finch {tag} orchard")] {
        let h = entity(c, &hub).await;
        edge(c, s.survivor, h).await;
    }
    let (f, sv) = (s.folded, s.survivor);
    s.accepted = if flip {
        entity_prop(c, "merge", sv, Some(f), true).await
    } else {
        entity_prop(c, "merge", f, Some(sv), true).await
    };
    s.repoint_merge = entity_prop(c, "merge", f, Some(s.peer), true).await;
    s.dup_merge_target = entity_prop(c, "merge", sv, Some(s.dup_peer), false).await;
    s.dup_merge = entity_prop(c, "merge", s.dup_peer, Some(f), true).await;
    s.dismissed_merge = entity_prop(c, "merge", f, Some(dismissed_peer), false).await;
    let mut pair = [
        norm_name(&s_name),
        norm_name(&format!("Plover {tag} lantern")),
    ];
    pair.sort();
    sql_exec(
        c,
        "INSERT INTO dismissed_pairs (a_norm, b_norm, dismissed_at) VALUES ($1, $2, 3)",
        &[&pair[0], &pair[1]],
    )
    .await;
    s.junk = entity_prop(c, "junk", f, None, true).await;
    s.repoint_link = link_prop(c, f, "depends-on", s.peer, "pending", true).await;
    s.dup_link_target = link_prop(c, s.peer, "uses", sv, "pending", false).await;
    s.dup_link = link_prop(c, s.peer, "uses", f, "pending", true).await;
    s.self_link = link_prop(c, f, "part-of", sv, "pending", true).await;
    s.rejected_link = link_prop(c, f, "configures", s.dup_peer, "rejected", true).await;
    s.pending_target = link_prop(c, s.dup_peer, "uses", sv, "pending", false).await;
    s.rejected_meets_pending = link_prop(c, s.dup_peer, "uses", f, "rejected", true).await;
    s.accepted_target = link_prop(c, other, "uses", sv, "accepted", false).await;
    s.accepted_dup = link_prop(c, other, "uses", f, "accepted", true).await;
    s.rejected_self = link_prop(c, sv, "hosts", f, "rejected", true).await;
    let tern = entity(c, &format!("Tern {tag} jetty")).await;
    let lark = entity(c, &format!("Lark {tag} cellar")).await;
    s.repoint_merge_into = entity_prop(c, "merge", tern, Some(f), true).await;
    s.repoint_link_dst = link_prop(c, tern, "depends-on", f, "pending", true).await;
    s.decided_dup_target = entity_prop(c, "merge", sv, Some(lark), false).await;
    sql_exec(
        c,
        "UPDATE entity_proposals SET status = 'rejected', decided_by = 'agent', \
         decided_at = 4 WHERE id = $1",
        &[&s.decided_dup_target],
    )
    .await;
    s.decided_dup = entity_prop(c, "merge", lark, Some(f), true).await;
    s.analyzer_peer = other;
    s.analyzer_link = link_prop(c, f, "configures", other, "rejected", true).await;
    sql_exec(
        c,
        "UPDATE edge_proposals SET source = 'analyzer' WHERE id = $1",
        &[&s.analyzer_link],
    )
    .await;
    s.auto_rejected = link_prop(c, f, "configures", s.peer, "rejected", true).await;
    sql_exec(
        c,
        "UPDATE edge_proposals SET decided_by = 'dream-judge' WHERE id = $1",
        &[&s.auto_rejected],
    )
    .await;
    s
}

fn fixture_judge() -> Compat {
    Compat::new("http://127.0.0.1:9/v1", "fixture-judge", None, 1, 1.0, None)
}

/// Record the link judge's automatic decision for rejected link `id`, as
/// `record_proposal_terminal` does after a judge reject, signed with the
/// row's real fingerprint.
async fn record_auto_reject(app: &crate::http::App, c: &Client, id: i64) {
    let (config, ex) = (&app.service.runtime_config(), fixture_judge());
    let ex = &ex;
    in_txn(c, |c| async move {
        let row = rj::get_row(c, rj::Queue::Link, id)
            .await?
            .expect("the auto-rejected link");
        let g = graph::load_graph_body(c).await.unwrap();
        let disp = |k: &str| {
            let id = row.get(k).and_then(Value::as_i64);
            g["entities"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|e| e["id"].as_i64() == id)
                .map(|e| e["display"].clone())
                .unwrap_or(Value::Null)
        };
        let mut projection = row.clone();
        projection.insert("status".into(), json!("pending"));
        projection.insert("decided_by".into(), Value::Null);
        projection.insert("decided_at".into(), Value::Null);
        let (src, dst) = (disp("src_id"), disp("dst_id"));
        projection.insert("src".into(), src);
        projection.insert("dst".into(), dst);
        let mut review = Review::new(config, ex, rj::Queue::Link, Vec::new(), None);
        review.expected = review.signatures(c, &[projection]).await?;
        let prior = rj::capture_proposal_pair(c, rj::Queue::Link, &row).await?;
        rj::record_proposal_terminal(c, &review, &row, &prior, None).await
    })
    .await
    .unwrap();
}

/// One reconsideration pass over the link queue's automatic decisions.
async fn refresh_link_terminals(app: &crate::http::App, c: &Client) -> Value {
    let ex = fixture_judge();
    let review = Review::new(
        &app.service.runtime_config(),
        &ex,
        rj::Queue::Link,
        Vec::new(),
        None,
    );
    rj::refresh_proposal_terminals(c, &review, 50, None)
        .await
        .unwrap()
}

/// The new id of row `old`, moved: `old` is gone and exactly one other row
/// equals `want`.
fn moved(rows: &BTreeMap<i64, Value>, old: i64, want: &Value) -> Result<i64, String> {
    if let Some(r) = rows.get(&old) {
        return Err(format!(
            "#{old} kept its id: {r}, want {want} under a new id"
        ));
    }
    let hits: Vec<i64> = rows
        .iter()
        .filter(|(id, r)| **id != old && *r == want)
        .map(|(id, _)| *id)
        .collect();
    match hits.as_slice() {
        [id] => Ok(*id),
        _ => Err(format!("#{old}: {} rows equal {want}", hits.len())),
    }
}

/// The new id of pending row `old`, moved with its votes cleared: found as
/// [`moved`] with votes ignored, then required to carry none.
fn moved_unvoted(
    errs: &mut Vec<String>,
    rows: &BTreeMap<i64, Value>,
    old: i64,
    want: &Value,
) -> Result<i64, String> {
    let unvoted_rows: BTreeMap<i64, Value> = rows.iter().map(|(id, r)| (*id, unvoted(r))).collect();
    let new = moved(&unvoted_rows, old, &unvoted(want))?;
    if rows[&new] != unvoted(want) {
        errs.push(format!(
            "moved #{old} (now #{new}) kept the old pair's votes: {}",
            rows[&new]
        ));
    }
    Ok(new)
}

/// `row` with the folded entity replaced by the survivor in `keys`.
fn refolded(row: &Value, keys: [&str; 2], folded: i64, survivor: i64) -> Value {
    let mut want = row.clone();
    for k in keys {
        if want[k] == json!(folded) {
            want[k] = json!(survivor);
        }
    }
    want
}

/// `row` with no judge votes, as a moved pending row must be.
fn unvoted(row: &Value) -> Value {
    let mut row = row.clone();
    for k in [
        "judge_verdict",
        "judge_confidence",
        "judge_model",
        "judge2_verdict",
        "judge2_model",
    ] {
        row[k] = Value::Null;
    }
    row
}

/// The list answer's items of one finding type (`merges`, `links`).
fn listed_items(listed: &Value, kind: &str, key: &str) -> Vec<Value> {
    listed["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["type"] == kind)
        .flat_map(|f| f[key].as_array().cloned().unwrap_or_default())
        .collect()
}

/// One `moved` record: names the new id, the fold's cause and decider, and
/// carries the moved row's votes.
fn move_record(
    errs: &mut Vec<String>,
    what: &str,
    rows: &[Value],
    new: Option<i64>,
    cause: &str,
    decider: &str,
) {
    if rows.len() != 1 {
        errs.push(format!(
            "{what}: {} moved records, want 1: {rows:?}",
            rows.len()
        ));
        return;
    }
    let d = &rows[0];
    let reason = d["reason"].as_str().unwrap_or_default();
    let to = new.map(|n| format!("moved to #{n} ")).unwrap_or_default();
    if !reason.contains(&to) || !reason.contains(cause) {
        errs.push(format!(
            "{what}: moved reason {reason:?} does not say {to:?} and {cause:?}"
        ));
    }
    if d["decided_by"] != decider {
        errs.push(format!("{what}: moved decided_by {}", d["decided_by"]));
    }
    if d["votes"]["judge"]["verdict"] != "accept" {
        errs.push(format!(
            "{what}: moved record lost the votes: {}",
            d["votes"]
        ));
    }
}

/// The proposal rows by id, as comparable JSON.
async fn entity_rows(c: &Client) -> BTreeMap<i64, Value> {
    crate::txn::with_client(c, |c| async move {
        c.query(
            "SELECT id, kind, entity_id, into_id, status, judge_verdict, \
             judge_confidence::text::double precision, judge_model, judge2_verdict, \
             judge2_model, decided_by, decided_at FROM entity_proposals",
            &[],
        )
        .await
    })
    .await
    .unwrap()
    .iter()
    .map(|r| {
        (
            r.get::<_, i64>(0),
            json!({"kind": r.get::<_, String>(1), "entity_id": r.get::<_, i64>(2),
                   "into_id": r.get::<_, Option<i64>>(3), "status": r.get::<_, String>(4),
                   "judge_verdict": r.get::<_, Option<String>>(5),
                   "judge_confidence": r.get::<_, Option<f64>>(6),
                   "judge_model": r.get::<_, Option<String>>(7),
                   "judge2_verdict": r.get::<_, Option<String>>(8),
                   "judge2_model": r.get::<_, Option<String>>(9),
                   "decided_by": r.get::<_, Option<String>>(10),
                   "decided_at": r.get::<_, Option<f64>>(11)}),
        )
    })
    .collect()
}

async fn link_rows(c: &Client) -> BTreeMap<i64, Value> {
    crate::txn::with_client(c, |c| async move {
        c.query(
            "SELECT id, src_id, relation, dst_id, status, judge_verdict, \
             judge_confidence::text::double precision, judge_model, judge2_verdict, \
             judge2_model, decided_by, decided_at FROM edge_proposals",
            &[],
        )
        .await
    })
    .await
    .unwrap()
    .iter()
    .map(|r| {
        (
            r.get::<_, i64>(0),
            json!({"src_id": r.get::<_, i64>(1), "relation": r.get::<_, String>(2),
                   "dst_id": r.get::<_, i64>(3), "status": r.get::<_, String>(4),
                   "judge_verdict": r.get::<_, Option<String>>(5),
                   "judge_confidence": r.get::<_, Option<f64>>(6),
                   "judge_model": r.get::<_, Option<String>>(7),
                   "judge2_verdict": r.get::<_, Option<String>>(8),
                   "judge2_model": r.get::<_, Option<String>>(9),
                   "decided_by": r.get::<_, Option<String>>(10),
                   "decided_at": r.get::<_, Option<f64>>(11)}),
        )
    })
    .collect()
}

async fn decisions(c: &Client) -> Vec<Value> {
    crate::txn::with_client(c, |c| async move {
        c.query(
            "SELECT id, proposal_id, entity_display, into_display, status, reason, \
             decided_by, votes FROM merge_decisions ORDER BY id",
            &[],
        )
        .await
    })
    .await
    .unwrap()
    .iter()
    .map(|r| {
        json!({"id": r.get::<_, i64>(0), "proposal_id": r.get::<_, Option<i64>>(1),
               "entity_display": r.get::<_, Option<String>>(2),
               "into_display": r.get::<_, Option<String>>(3),
               "status": r.get::<_, String>(4), "reason": r.get::<_, Option<String>>(5),
               "decided_by": r.get::<_, Option<String>>(6),
               "votes": r.get::<_, Option<Value>>(7)})
    })
    .collect()
}

async fn entity_exists(c: &Client, id: i64) -> bool {
    crate::txn::with_client(c, |c| async move {
        c.query_opt("SELECT 1 FROM entities WHERE id = $1", &[&id])
            .await
    })
    .await
    .unwrap()
    .is_some()
}

/// The fold under test, through the caller's own code path.
async fn fold(app: &crate::http::App, caller: Caller, s: &Seed) {
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    match caller {
        Caller::Console => {
            let out = call(
                app,
                "memory_graph_review",
                json!({"action": "accept_merge", "proposal_id": s.accepted}),
            )
            .await;
            assert_eq!(out["accepted"], json!(true), "Console accept: {out}");
        }
        Caller::Judge => {
            let ex = fixture_judge();
            let mut review = Review::new(
                &app.service.runtime_config(),
                &ex,
                rj::Queue::Merge,
                Vec::new(),
                None,
            );
            review.valid.insert(s.accepted);
            let mut row = Row::new();
            row.insert("id".into(), json!(s.accepted));
            let (review, row, id) = (&review, &row, s.accepted);
            let ok = in_txn(
                c,
                |c| async move { accept_locked(c, review, row, id).await },
            )
            .await
            .unwrap();
            assert!(ok, "the judge's accept did not apply");
        }
        Caller::Deep => {
            let out = crate::dream::deep::deep_dream(
                &app.service,
                &app.service.runtime_config(),
                &ready,
                true,
                false,
            )
            .await
            .unwrap();
            assert!(
                out.get("error").is_none(),
                "deep dream apply refused: {out:?}"
            );
        }
    }
}

/// Every way the fold can lose or misfile a review row, collected.
async fn check(
    app: &crate::http::App,
    caller: Caller,
    tag: &str,
    flip: bool,
    fails: &mut Vec<String>,
) {
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let s = seed(c, tag, flip).await;
    record_auto_reject(app, c, s.auto_rejected).await;
    let control = refresh_link_terminals(app, c).await;
    if control["reopened"] != json!(0) || control["superseded"] != json!(0) {
        fails.push(format!(
            "{caller:?} flip={flip}: fixture: the automatic decision did not hold \
             before the fold: {control}"
        ));
        return;
    }
    let (ents0, links0) = (entity_rows(c).await, link_rows(c).await);
    let decided0 = decisions(c).await.len();
    let stats0 = call(app, "memory_graph_review", json!({"action": "list"})).await
        ["merge_decision_stats"]["total"]
        .as_i64()
        .unwrap_or(0);
    fold(app, caller, &s).await;
    let at = format!("{caller:?} flip={flip}");
    let mut errs: Vec<String> = Vec::new();
    if entity_exists(c, s.folded).await || !entity_exists(c, s.survivor).await {
        fails.push(format!(
            "{at}: fixture: expected {} folded into {}",
            s.folded, s.survivor
        ));
        return;
    }
    let (ents, links) = (entity_rows(c).await, link_rows(c).await);
    let new_decisions: Vec<Value> = decisions(c).await.into_iter().skip(decided0).collect();
    let closed_entity = |id: i64| {
        new_decisions
            .iter()
            .filter(|d| d["status"] == "closed" && d["proposal_id"] == json!(id))
            .cloned()
            .collect::<Vec<_>>()
    };
    let link_tag = |id: i64| format!("link #{id} ");
    let closed_link = |id: i64| {
        new_decisions
            .iter()
            .filter(|d| {
                d["status"] == "closed"
                    && d["proposal_id"].is_null()
                    && d["reason"]
                        .as_str()
                        .is_some_and(|r| r.starts_with(&link_tag(id)))
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    let moved_entity = |id: i64| {
        new_decisions
            .iter()
            .filter(|d| d["status"] == "moved" && d["proposal_id"] == json!(id))
            .cloned()
            .collect::<Vec<_>>()
    };
    let moved_link = |id: i64| {
        new_decisions
            .iter()
            .filter(|d| {
                d["status"] == "moved"
                    && d["proposal_id"].is_null()
                    && d["reason"]
                        .as_str()
                        .is_some_and(|r| r.starts_with(&link_tag(id)))
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    let cause = match caller {
        Caller::Deep => "exact-duplicate merge".to_string(),
        _ => format!("accepted merge proposal #{}", s.accepted),
    };
    let decider = caller.decided_by();
    let one_closure =
        |errs: &mut Vec<String>, what: &str, rows: Vec<Value>, needles: &[&str], voted: bool| {
            closure_record(errs, what, &rows, needles, &cause, decider, voted)
        };

    // The accepted proposal: one accepted decision, no closure, no row.
    match caller {
        Caller::Deep => one_closure(
            &mut errs,
            "pending merge on the folded pair",
            closed_entity(s.accepted),
            &["self-pair"],
            true,
        ),
        _ => {
            let accepted: Vec<&Value> = new_decisions
                .iter()
                .filter(|d| d["proposal_id"] == json!(s.accepted))
                .collect();
            if accepted.len() != 1
                || accepted[0]["status"] != "accepted"
                || accepted[0]["votes"]["judge"]["verdict"] != "accept"
            {
                errs.push(format!("accepted proposal's records: {accepted:?}"));
            }
            if let Some(row) = ents.get(&s.accepted) {
                errs.push(format!("accepted proposal's row survived the fold: {row}"));
            }
        }
    }
    // Re-pointed merge: a new id, survivor in the folded side's column,
    // still pending, the old pair's votes off the row and in its `moved`
    // record.
    let mut want = unvoted(&ents0[&s.repoint_merge]);
    want["entity_id"] = json!(s.survivor);
    let merge_now = moved_unvoted(&mut errs, &ents, s.repoint_merge, &want)
        .map_err(|e| errs.push(format!("merge proposal not re-pointed: {e}")))
        .ok();
    move_record(
        &mut errs,
        "moved merge",
        &moved_entity(s.repoint_merge),
        merge_now,
        &cause,
        decider,
    );
    // Duplicate merge: closed, naming the row it duplicates; that row kept.
    if ents.contains_key(&s.dup_merge) {
        errs.push(format!("duplicate merge #{} still queued", s.dup_merge));
    }
    one_closure(
        &mut errs,
        "duplicate merge",
        closed_entity(s.dup_merge),
        &[&format!("#{}", s.dup_merge_target)],
        true,
    );
    if ents.get(&s.dup_merge_target) != ents0.get(&s.dup_merge_target) {
        errs.push(format!("merge #{} changed", s.dup_merge_target));
    }
    // A pending merge meeting a decided one on the survivor's pair closes
    // too, the decided row untouched.
    if ents.contains_key(&s.decided_dup) {
        errs.push(format!(
            "merge duplicating a rejected one #{} still queued",
            s.decided_dup
        ));
    }
    one_closure(
        &mut errs,
        "merge duplicating a rejected one",
        closed_entity(s.decided_dup),
        &[&format!("#{} (rejected)", s.decided_dup_target)],
        true,
    );
    if ents.get(&s.decided_dup_target) != ents0.get(&s.decided_dup_target) {
        errs.push(format!("rejected merge #{} changed", s.decided_dup_target));
    }
    // The folded entity in the second column moves too.
    let mut want = unvoted(&ents0[&s.repoint_merge_into]);
    want["into_id"] = json!(s.survivor);
    let merge_into_now = moved_unvoted(&mut errs, &ents, s.repoint_merge_into, &want)
        .map_err(|e| {
            errs.push(format!(
                "merge proposal (folded as target) not re-pointed: {e}"
            ))
        })
        .ok();
    move_record(
        &mut errs,
        "moved merge (folded as target)",
        &moved_entity(s.repoint_merge_into),
        merge_into_now,
        &cause,
        decider,
    );
    if ents.contains_key(&s.dismissed_merge) {
        errs.push(format!(
            "merge onto a dismissed pair #{} still queued",
            s.dismissed_merge
        ));
    }
    one_closure(
        &mut errs,
        "merge onto a dismissed pair",
        closed_entity(s.dismissed_merge),
        &["dismissed"],
        false,
    );
    // Junk on the folded entity: closed, never moved onto the survivor.
    if ents.contains_key(&s.junk) {
        errs.push(format!("junk #{} still queued", s.junk));
    }
    one_closure(
        &mut errs,
        "junk on the folded entity",
        closed_entity(s.junk),
        &["junk"],
        true,
    );
    // Re-pointed pending link: no votes on the row, kept in its record.
    let mut want = unvoted(&links0[&s.repoint_link]);
    want["src_id"] = json!(s.survivor);
    let link_now = moved_unvoted(&mut errs, &links, s.repoint_link, &want)
        .map_err(|e| errs.push(format!("link not re-pointed: {e}")))
        .ok();
    move_record(
        &mut errs,
        "moved link",
        &moved_link(s.repoint_link),
        link_now,
        &cause,
        decider,
    );
    let mut want = unvoted(&links0[&s.repoint_link_dst]);
    want["dst_id"] = json!(s.survivor);
    let link_dst_now = moved_unvoted(&mut errs, &links, s.repoint_link_dst, &want)
        .map_err(|e| errs.push(format!("link (folded as dst) not re-pointed: {e}")))
        .ok();
    move_record(
        &mut errs,
        "moved link (folded as dst)",
        &moved_link(s.repoint_link_dst),
        link_dst_now,
        &cause,
        decider,
    );
    for (what, id, needles) in [
        (
            "duplicate pending link",
            s.dup_link,
            vec![format!("#{}", s.dup_link_target)],
        ),
        (
            "self-pair pending link",
            s.self_link,
            vec!["self-pair".to_string()],
        ),
        (
            "rejected link meeting a pending one",
            s.rejected_meets_pending,
            vec![format!("#{}", s.pending_target), "rejected".to_string()],
        ),
    ] {
        if links.contains_key(&id) {
            errs.push(format!("{what} #{id} still queued"));
        }
        let needles: Vec<&str> = needles.iter().map(String::as_str).collect();
        one_closure(&mut errs, what, closed_link(id), &needles, true);
    }
    for id in [s.dup_link_target, s.pending_target, s.accepted_target] {
        if links.get(&id) != links0.get(&id) {
            errs.push(format!(
                "survivor-side link #{id} changed: {:?}",
                links.get(&id)
            ));
        }
    }
    // A decided link keeps its verdict on the survivor.
    let mut want = links0[&s.rejected_link].clone();
    want["src_id"] = json!(s.survivor);
    let rejected_now = moved(&links, s.rejected_link, &want)
        .map_err(|e| {
            errs.push(format!(
                "rejected link not re-pointed with its verdict: {e}"
            ))
        })
        .ok();
    move_record(
        &mut errs,
        "moved rejected link",
        &moved_link(s.rejected_link),
        rejected_now,
        &cause,
        decider,
    );
    let mut want = links0[&s.auto_rejected].clone();
    want["src_id"] = json!(s.survivor);
    let auto_now = moved(&links, s.auto_rejected, &want)
        .map_err(|e| errs.push(format!("auto-rejected link not re-pointed: {e}")))
        .ok();
    // A decided analyzer link dismisses its new pair at once, whatever the
    // analyzer's reconcile cursor says.
    let mut want = links0[&s.analyzer_link].clone();
    want["src_id"] = json!(s.survivor);
    if let Err(e) = moved(&links, s.analyzer_link, &want) {
        errs.push(format!("analyzer link not re-pointed: {e}"));
    }
    let (sv, ap) = (s.survivor, s.analyzer_peer);
    let dismissed = crate::txn::with_client(c, |c| async move {
        c.query_opt(
            "SELECT 1 FROM dismissed_pairs d, entities a, entities b \
             WHERE a.id = $1 AND b.id = $2 \
             AND d.a_norm = LEAST(a.canonical, b.canonical) \
             AND d.b_norm = GREATEST(a.canonical, b.canonical)",
            &[&sv, &ap],
        )
        .await
    })
    .await
    .unwrap()
    .is_some();
    if !dismissed {
        errs.push("the moved analyzer link's new pair is not dismissed".into());
    }
    // A decided row meeting the same verdict, or a decided self-pair, goes
    // without a record: the verdict stands on the survivor's row, or names
    // no pair.
    for (what, id) in [
        ("accepted link meeting an accepted one", s.accepted_dup),
        ("rejected self-pair link", s.rejected_self),
    ] {
        if links.contains_key(&id) {
            errs.push(format!("{what} #{id} still queued"));
        }
        if !closed_link(id).is_empty() {
            errs.push(format!("{what} #{id} got a closure record"));
        }
    }
    // A rejected link cannot be proposed again on the survivor.
    let (sv, dp) = (s.survivor, s.dup_peer);
    let refiled = in_txn(c, |c| async move {
        crate::graph_review_tools::actions::insert_proposal_body(
            c,
            sv,
            "configures",
            dp,
            0.6,
            None,
            None,
            "deep-dream",
            9.0,
        )
        .await
    })
    .await
    .unwrap();
    if refiled.is_some() {
        errs.push("a rejected link was proposed again on the survivor".into());
    }
    // The readers: the Console's recent merges list closed merge and junk
    // proposals but never a closed link (it would read as a merge); the
    // accept rate counts only accepts and rejects; judge agreement keeps
    // the re-pointed decided link and never reads a closure.
    let listed = call(app, "memory_graph_review", json!({"action": "list"})).await;
    let recent = listed["recent_merges"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if recent
        .iter()
        .any(|m| m["status"] == "closed" && m["proposal_id"].is_null())
    {
        errs.push(format!("recent_merges lists a closed link: {recent:?}"));
    }
    if !recent
        .iter()
        .any(|m| m["status"] == "closed" && m["proposal_id"] == json!(s.dup_merge))
    {
        errs.push(format!(
            "recent_merges does not list closed merge #{}",
            s.dup_merge
        ));
    }
    let want_total = stats0 + i64::from(caller != Caller::Deep);
    if listed["merge_decision_stats"]["total"] != json!(want_total) {
        errs.push(format!(
            "merge_decision_stats {}, want total {want_total}",
            listed["merge_decision_stats"]
        ));
    }
    let (merge_votes, link_votes) = crate::dream::judge_agreement::judge_vote_decisions(c, 0.0)
        .await
        .unwrap();
    if merge_votes.iter().any(|m| m["status"] == "closed") {
        errs.push("judge agreement reads a closure as a decision".into());
    }
    if !link_votes
        .iter()
        .any(|l| rejected_now.is_some_and(|id| l["id"] == json!(id)))
    {
        errs.push(format!(
            "judge agreement lost the re-pointed rejected link (#{} now {rejected_now:?})",
            s.rejected_link
        ));
    }
    // The Console list shows a moved pending row with no votes.
    for (kind, key, new) in [
        ("merge_candidate", "merges", merge_now),
        ("merge_candidate", "merges", merge_into_now),
        ("proposed_link", "links", link_now),
        ("proposed_link", "links", link_dst_now),
    ] {
        let Some(new) = new else { continue };
        let items = listed_items(&listed, kind, key);
        match items.iter().find(|i| i["id"] == json!(new)) {
            None => errs.push(format!("moved {kind} #{new} is not listed")),
            Some(i)
                if ["judge", "judge2", "judge3"]
                    .iter()
                    .any(|k| i.get(*k).is_some()) =>
            {
                errs.push(format!("moved {kind} #{new} is listed with votes: {i}"))
            }
            Some(_) => {}
        }
    }
    // `moved` rows count nowhere: judge agreement, the accept rate and the
    // recent decisions read the same with and without them.
    let readers = |listed: &Value, votes: &(Vec<Value>, Vec<Value>)| {
        json!([
            listed["merge_decision_stats"],
            listed["recent_merges"],
            votes.0,
            votes.1
        ])
    };
    let with_moved = readers(
        &listed,
        &crate::dream::judge_agreement::judge_vote_decisions(c, 0.0)
            .await
            .unwrap(),
    );
    if recent.iter().any(|m| m["status"] == "moved") {
        errs.push(format!("recent_merges lists a moved row: {recent:?}"));
    }
    sql_exec(c, "DELETE FROM merge_decisions WHERE status = 'moved'", &[]).await;
    let relisted = call(app, "memory_graph_review", json!({"action": "list"})).await;
    let without_moved = readers(
        &relisted,
        &crate::dream::judge_agreement::judge_vote_decisions(c, 0.0)
            .await
            .unwrap(),
    );
    if with_moved != without_moved {
        errs.push(format!(
            "the readers count moved rows: {with_moved} vs {without_moved}"
        ));
    }
    // The judge takes a moved pending row as unjudged and signs it as the
    // new pair.
    for (queue, new) in [(rj::Queue::Merge, merge_now), (rj::Queue::Link, link_now)] {
        let Some(new) = new else { continue };
        let rows = rj::pending_rows(c, queue).await.unwrap();
        let ex = fixture_judge();
        let mut review = Review::new(&app.service.runtime_config(), &ex, queue, rows, None);
        review.prepare(c, 10_000).await.unwrap();
        review.sign().await.unwrap();
        let row = review
            .pending
            .iter()
            .find(|p| p.get("id") == Some(&json!(new)));
        let judged = row
            .and_then(|r| r.get("judge_verdict"))
            .and_then(Value::as_str);
        let signed = review.expected.contains_key(&new.to_string());
        let names_survivor = signed
            && row.is_some_and(|p| {
                ["entity_id", "into_id", "src_id", "dst_id"]
                    .iter()
                    .any(|k| p.get(*k) == Some(&json!(s.survivor)))
            });
        if row.is_none() || judged.is_some_and(|v| !v.is_empty()) || !names_survivor {
            errs.push(format!(
                "{queue:?} #{new} is not judged afresh as the new pair: \
                 row {row:?}, signed for the survivor {names_survivor}"
            ));
        }
    }
    // The judge's automatic rejection survives reconsideration: its record
    // retires with the old row, and the moved row stays rejected.
    let refreshed = refresh_link_terminals(app, c).await;
    if refreshed["reopened"] != json!(0) {
        errs.push(format!(
            "reconsideration reopened a moved rejection: {refreshed}"
        ));
    }
    let after = link_rows(c).await;
    let auto_row = after.get(&auto_now.unwrap_or(s.auto_rejected));
    if auto_row.is_none_or(|r| r["status"] != "rejected" || r["decided_by"] != "dream-judge") {
        errs.push(format!(
            "auto-rejected link lost its verdict after reconsideration: {auto_row:?}"
        ));
    }
    // A caller holding a moved row's old id (a batch, a stale listing) is
    // refused, never settling a pair it did not review.
    for (action, old) in [
        ("accept_merge", s.repoint_merge),
        ("accept_link", s.repoint_link),
    ] {
        let out = call(
            app,
            "memory_graph_review",
            json!({"action": action, "proposal_id": old}),
        )
        .await;
        if out["accepted"] != json!(false) || out["reason"] != "not_pending" {
            errs.push(format!("{action} of moved #{old} was not refused: {out}"));
        }
    }
    // Nothing pending vanished without a record.
    for (id, row) in &ents0 {
        if row["status"] != "pending" || (caller != Caller::Deep && *id == s.accepted) {
            continue;
        }
        let want = unvoted(&refolded(
            row,
            ["entity_id", "into_id"],
            s.folded,
            s.survivor,
        ));
        let kept = ents.values().any(|r| unvoted(r) == want);
        if !kept && closed_entity(*id).is_empty() {
            errs.push(format!(
                "pending entity proposal #{id} vanished without a record: {row}"
            ));
        }
    }
    for (id, row) in &links0 {
        if row["status"] != "pending" {
            continue;
        }
        let want = unvoted(&refolded(row, ["src_id", "dst_id"], s.folded, s.survivor));
        let kept = links.values().any(|r| unvoted(r) == want);
        if !kept && closed_link(*id).is_empty() {
            errs.push(format!(
                "pending link proposal #{id} vanished without a record: {row}"
            ));
        }
    }
    // Accepting the moved merge snapshots no vote cast on the old pair.
    if let Some(new) = merge_now {
        let out = call(
            app,
            "memory_graph_review",
            json!({"action": "accept_merge", "proposal_id": new}),
        )
        .await;
        let recs: Vec<Value> = decisions(c)
            .await
            .into_iter()
            .filter(|d| d["status"] == "accepted" && d["proposal_id"] == json!(new))
            .collect();
        if out["accepted"] != json!(true) || recs.len() != 1 || !recs[0]["votes"].is_null() {
            errs.push(format!(
                "accepting moved merge #{new} recorded old votes: {out} {recs:?}"
            ));
        }
    }
    fails.extend(errs.into_iter().map(|m| format!("{at}: {m}")));
}

/// One closure record, naming the fold and why, by the fold's decider,
/// carrying the closed row's votes when it had any.
fn closure_record(
    errs: &mut Vec<String>,
    what: &str,
    rows: &[Value],
    needles: &[&str],
    cause: &str,
    decider: &str,
    voted: bool,
) {
    if rows.len() != 1 {
        errs.push(format!(
            "{what}: {} closure records, want 1: {rows:?}",
            rows.len()
        ));
        return;
    }
    let d = &rows[0];
    let reason = d["reason"].as_str().unwrap_or_default();
    for needle in needles.iter().copied().chain([cause]) {
        if !reason.contains(needle) {
            errs.push(format!("{what}: reason {reason:?} does not say {needle:?}"));
        }
    }
    if d["decided_by"] != decider {
        errs.push(format!(
            "{what}: decided_by {}, want {decider}",
            d["decided_by"]
        ));
    }
    if voted && d["votes"]["judge"]["verdict"] != "accept" {
        errs.push(format!("{what}: votes not kept: {}", d["votes"]));
    }
}

async fn run(caller: Caller, tag: &str) {
    let app = fixture_app().await;
    let mut fails = Vec::new();
    for flip in [false, true] {
        check(
            &app,
            caller,
            &format!("{tag}{}", u8::from(flip)),
            flip,
            &mut fails,
        )
        .await;
    }
    assert!(
        fails.is_empty(),
        "{} failure(s):\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// A pending link whose new endpoint breaks its relation's type
/// constraints is closed, not moved; one with no constraint moves.
async fn type_guard(app: &crate::http::App, caller: Caller, tag: &str, fails: &mut Vec<String>) {
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    // `windows ...` reads as a runtime, `... sidecar ...` as a service and
    // `...-service` as a service: `runs-on` takes a runtime target.
    let f = entity(c, &format!("windows {tag} box")).await;
    let sv = entity(c, &format!("{tag} sidecar box")).await;
    for hub in [format!("Wren {tag} meadow"), format!("Finch {tag} orchard")] {
        let h = entity(c, &hub).await;
        edge(c, sv, h).await;
    }
    let x = entity(c, &format!("billing {tag}-service")).await;
    let y = entity(c, &format!("Puffin {tag} ledger")).await;
    let accepted = entity_prop(c, "merge", f, Some(sv), true).await;
    let typed = link_prop(c, x, "runs-on", f, "pending", true).await;
    let plain = link_prop(c, y, "uses", f, "pending", true).await;
    let s = Seed {
        folded: f,
        survivor: sv,
        accepted,
        ..Default::default()
    };
    let decided0 = decisions(c).await.len();
    fold(app, caller, &s).await;
    let at = format!("{caller:?} type guard");
    let mut errs = Vec::new();
    if entity_exists(c, f).await {
        fails.push(format!("{at}: fixture: {f} not folded into {sv}"));
        return;
    }
    let links = link_rows(c).await;
    let new_decisions: Vec<Value> = decisions(c).await.into_iter().skip(decided0).collect();
    if links.contains_key(&typed) {
        errs.push(format!("link #{typed} breaking runs-on still queued"));
    }
    let closed: Vec<Value> = new_decisions
        .iter()
        .filter(|d| {
            d["status"] == "closed"
                && d["reason"]
                    .as_str()
                    .is_some_and(|r| r.starts_with(&format!("link #{typed} ")))
        })
        .cloned()
        .collect();
    closure_record(
        &mut errs,
        "link breaking runs-on",
        &closed,
        &["type constraints"],
        &format!("accepted merge proposal #{accepted}"),
        caller.decided_by(),
        true,
    );
    let plain_moved = links
        .values()
        .any(|r| r["src_id"] == json!(y) && r["dst_id"] == json!(sv) && r["relation"] == "uses");
    if links.contains_key(&plain) || !plain_moved {
        errs.push(format!("unconstrained link #{plain} did not move"));
    }
    fails.extend(errs.into_iter().map(|m| format!("{at}: {m}")));
}

/// The closure record of one closed proposal among `decided`: a merge's by
/// its old id, a link's by its reason's `link #<id> ` prefix.
fn closed_records(decided: &[Value], merge: Option<i64>, link: Option<i64>) -> Vec<Value> {
    decided
        .iter()
        .filter(|d| d["status"] == "closed")
        .filter(|d| match (merge, link) {
            (Some(id), _) => d["proposal_id"] == json!(id),
            (_, Some(id)) => {
                d["proposal_id"].is_null()
                    && d["reason"]
                        .as_str()
                        .is_some_and(|r| r.starts_with(&format!("link #{id} ")))
            }
            _ => false,
        })
        .cloned()
        .collect()
}

/// A moved pending proposal still passes what filing would refuse on its
/// new pair: a merge onto a pair the name veto refuses, a merge onto a pair
/// a decided analyzer link the same fold moves has dismissed, and a link
/// the survivor already holds as an active edge are closed, not moved.
async fn filing_refusals(
    app: &crate::http::App,
    caller: Caller,
    tag: &str,
    fails: &mut Vec<String>,
) {
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let at = format!("{caller:?} filing refusals");
    let (fd, sd, vd) = (
        format!("Heron {tag} relay"),
        format!("Heron {tag} relay v1"),
        format!("Heron {tag} relay v2"),
    );
    // Filing would propose the folded name with `v2` but not the survivor's.
    if crate::graph_review::merge_veto(&fd, &vd).is_some()
        || crate::graph_consolidation::variant_conflict(&fd, &vd)
        || crate::graph_review::merge_veto(&sd, &vd).is_none()
    {
        fails.push(format!(
            "{at}: fixture: the name veto does not split {fd:?} / {sd:?} against {vd:?}"
        ));
        return;
    }
    let f = entity(c, &fd).await;
    let sv = entity(c, &sd).await;
    let mut hubs = Vec::new();
    for hub in [format!("Wren {tag} meadow"), format!("Finch {tag} orchard")] {
        let h = entity(c, &hub).await;
        edge(c, sv, h).await;
        hubs.push(h);
    }
    let v = entity(c, &vd).await;
    let a = entity(c, &format!("Osprey {tag} quay")).await;
    let accepted = entity_prop(c, "merge", f, Some(sv), true).await;
    let vetoed = entity_prop(c, "merge", v, Some(f), true).await;
    let dismissed = entity_prop(c, "merge", f, Some(a), true).await;
    let analyzer = link_prop(c, f, "configures", a, "rejected", true).await;
    sql_exec(
        c,
        "UPDATE edge_proposals SET source = 'analyzer' WHERE id = $1",
        &[&analyzer],
    )
    .await;
    // The survivor already holds `uses` to the first hub as an edge.
    let held = link_prop(c, f, "uses", hubs[0], "pending", true).await;
    let s = Seed {
        folded: f,
        survivor: sv,
        accepted,
        ..Default::default()
    };
    let decided0 = decisions(c).await.len();
    fold(app, caller, &s).await;
    if entity_exists(c, f).await {
        fails.push(format!("{at}: fixture: {f} not folded into {sv}"));
        return;
    }
    let mut errs = Vec::new();
    let entities = entity_rows(c).await;
    let links = link_rows(c).await;
    let decided: Vec<Value> = decisions(c).await.into_iter().skip(decided0).collect();
    let cause = format!("accepted merge proposal #{accepted}");
    let pair = |r: &Value, x: i64, y: i64| {
        let ends = [r["entity_id"].as_i64(), r["into_id"].as_i64()];
        ends == [Some(x), Some(y)] || ends == [Some(y), Some(x)]
    };
    for (what, id, other, needle) in [
        (
            "merge the name veto refuses",
            vetoed,
            v,
            "filing refuses the pair",
        ),
        (
            "merge onto a pair the fold dismissed",
            dismissed,
            a,
            "was dismissed",
        ),
    ] {
        if entities
            .values()
            .any(|r| r["status"] == "pending" && pair(r, sv, other))
        {
            errs.push(format!("{what}: #{id} still queued on the survivor"));
        }
        closure_record(
            &mut errs,
            what,
            &closed_records(&decided, Some(id), None),
            &[needle],
            &cause,
            caller.decided_by(),
            true,
        );
    }
    if links.values().any(|r| {
        r["status"] == "pending"
            && r["src_id"] == json!(sv)
            && r["relation"] == "uses"
            && r["dst_id"] == json!(hubs[0])
    }) {
        errs.push(format!(
            "link #{held} the survivor holds as an edge still queued"
        ));
    }
    closure_record(
        &mut errs,
        "link the survivor holds as an edge",
        &closed_records(&decided, None, Some(held)),
        &["already holds it as edge"],
        &cause,
        caller.decided_by(),
        true,
    );
    fails.extend(errs.into_iter().map(|m| format!("{at}: {m}")));
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_fold_closes_what_filing_would_refuse_on_the_new_pair() {
    let app = fixture_app().await;
    let mut fails = Vec::new();
    type_guard(&app, Caller::Console, "tgc", &mut fails).await;
    type_guard(&app, Caller::Judge, "tgj", &mut fails).await;
    filing_refusals(&app, Caller::Console, "frc", &mut fails).await;
    filing_refusals(&app, Caller::Judge, "frj", &mut fails).await;
    assert!(
        fails.is_empty(),
        "{} failure(s):\n{}",
        fails.len(),
        fails.join("\n")
    );
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_console_merge_accept_keeps_the_folded_entitys_review_rows() {
    run(Caller::Console, "con").await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_judge_merge_accept_keeps_the_folded_entitys_review_rows() {
    run(Caller::Judge, "jdg").await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_deep_exact_merge_keeps_the_folded_entitys_review_rows() {
    run(Caller::Deep, "dpx").await;
}

#[path = "judge_merge_accept_tests.rs"]
mod accepts;

#[path = "judge_votes_tests.rs"]
mod votes;
