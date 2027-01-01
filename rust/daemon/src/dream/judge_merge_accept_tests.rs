//! A review accept happens whole or not at all (#2289), and a merge keeps
//! what its duplicate edges rested on (#2280).
//!
//! The breaks are PostgreSQL triggers on the disposable bank, so every
//! statement an accept makes fails in turn, before and after it runs, and so
//! does its COMMIT, with no test switch in the daemon. A trigger is
//! statement-level: it fires for a statement that matches no row too.

use super::*;

/// Every table a review accept or a fold writes.
const TABLES: [&str; 11] = [
    "entities",
    "entity_aliases",
    "entity_sources",
    "edges",
    "edge_evidence",
    "edge_proposals",
    "entity_proposals",
    "merge_decisions",
    "dismissed_pairs",
    "facts",
    "lessons",
];

/// Every row of [`TABLES`].
async fn rows(c: &Client) -> Result<BTreeMap<&'static str, Value>, tokio_postgres::Error> {
    let mut out = BTreeMap::new();
    for table in TABLES {
        let sql = format!(
            "SELECT COALESCE(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), '[]'::jsonb) \
             FROM {table} r"
        );
        out.insert(table, c.query_one(&sql, &[]).await?.get(0));
    }
    Ok(out)
}

async fn bank(c: &Client) -> BTreeMap<&'static str, Value> {
    crate::txn::with_client(c, |c| async move { rows(c).await })
        .await
        .unwrap()
}

/// The tables whose rows differ.
fn changed(
    before: &BTreeMap<&'static str, Value>,
    after: &BTreeMap<&'static str, Value>,
) -> Vec<&'static str> {
    TABLES
        .into_iter()
        .filter(|t| before[t] != after[t])
        .collect()
}

pub(super) async fn ddl(c: &Client, sql: &str) {
    crate::txn::run(c, |c| async move { c.batch_execute(sql).await })
        .await
        .unwrap_or_else(|e| panic!("fixture: {sql}: {e}"));
}

/// The function every break runs. The daemon's answer says only `db error`,
/// so a break is known by the sequence, which keeps its count when the
/// transaction it stopped rolls back.
const BREAK: &str = "CREATE SEQUENCE fixture_fired; \
     CREATE FUNCTION fixture_break() RETURNS trigger LANGUAGE plpgsql AS \
     $$ BEGIN PERFORM nextval('fixture_fired'); RAISE EXCEPTION 'fixture break'; END $$";

/// How often a break has fired.
async fn fired(c: &Client) -> i64 {
    sql_one(
        c,
        "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM fixture_fired",
        &[],
    )
    .await
}

/// The trigger that breaks one step: `at` is `BEFORE` or `AFTER`, or
/// `COMMIT` for one that fires at the end of a transaction that ran `op`.
fn trigger(at: &str, op: &str, table: &str) -> String {
    if at == "COMMIT" {
        format!(
            "CREATE CONSTRAINT TRIGGER fixture_break AFTER {op} ON {table} \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fixture_break()"
        )
    } else {
        format!(
            "CREATE TRIGGER fixture_break {at} {op} ON {table} \
             FOR EACH STATEMENT EXECUTE FUNCTION fixture_break()"
        )
    }
}

/// Break `action` on proposal `id` at each step in turn: each attempt fails
/// and leaves every row as it was. Then, unbroken, the same accept through
/// the Console settles it with one record, and `gone` is deleted.
async fn whole_or_not_at_all(
    app: &crate::http::App,
    action: &str,
    id: i64,
    gone: i64,
    steps: &[(&str, &str)],
) {
    let mut fails: Vec<String> = Vec::new();
    let ready = app.service.ensure_init().await.unwrap();
    ddl(ready.storage.client(), BREAK).await;
    let breaks = steps
        .iter()
        .flat_map(|(op, table)| [("BEFORE", *op, *table), ("AFTER", *op, *table)])
        .chain([("COMMIT", "DELETE", "entities")]);
    for (at, op, table) in breaks {
        let what = format!("{action} broken {at} {op} {table}");
        // A failed COMMIT makes the next call read the bank again.
        let ready = app.service.ensure_init().await.unwrap();
        let c = ready.storage.client();
        let (before, count) = (bank(c).await, fired(c).await);
        ddl(c, &trigger(at, op, table)).await;
        let out = try_call(
            app,
            "memory_graph_review",
            json!({"action": action, "proposal_id": id}),
        )
        .await;
        let ready = app.service.ensure_init().await.unwrap();
        let c = ready.storage.client();
        ddl(c, &format!("DROP TRIGGER fixture_break ON {table}")).await;
        if out.is_ok() || fired(c).await != count + 1 {
            // The step never ran, or the accept went through: the rest would
            // test a proposal that is already settled.
            fails.push(format!("{what}: the break did not stop it: {out:?}"));
            break;
        }
        let differ = changed(&before, &bank(c).await);
        if !differ.is_empty() {
            fails.push(format!("{what}: left changes in {differ:?}"));
        }
    }
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let out = {
        let _ws = ready.write.lock().await;
        crate::graph_review_tools::actions::console_decide(&ready, action, json!(id), "maintainer")
            .await
    };
    if !matches!(&out, Ok(v) if v["accepted"] == json!(true)) {
        fails.push(format!("{action} unbroken: {out:?}"));
    }
    let records: Vec<Value> = decisions(c)
        .await
        .into_iter()
        .filter(|d| d["proposal_id"] == json!(id) && d["status"] == "accepted")
        .collect();
    if records.len() != 1 || records[0]["decided_by"] != "maintainer" {
        fails.push(format!(
            "{action}: {} accepted records of one accept: {records:?}",
            records.len()
        ));
    }
    if entity_exists(c, gone).await {
        fails.push(format!("{action}: entity {gone} is still there"));
    }
    assert!(
        fails.is_empty(),
        "{} failure(s):\n{}",
        fails.len(),
        fails.join("\n")
    );
}

/// Every kind of write a merge accept makes, in no particular order.
const MERGE_STEPS: [(&str, &str); 17] = [
    ("INSERT", "merge_decisions"),
    ("DELETE", "entity_proposals"),
    ("INSERT", "entity_proposals"),
    ("UPDATE", "entity_proposals"),
    ("DELETE", "edge_proposals"),
    ("INSERT", "edge_proposals"),
    ("INSERT", "dismissed_pairs"),
    ("DELETE", "edges"),
    ("UPDATE", "edges"),
    ("INSERT", "edge_evidence"),
    ("DELETE", "edge_evidence"),
    ("UPDATE", "facts"),
    ("UPDATE", "lessons"),
    ("INSERT", "entity_aliases"),
    ("UPDATE", "entity_aliases"),
    ("INSERT", "entity_sources"),
    ("DELETE", "entities"),
];

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_merge_accept_that_breaks_at_any_step_changes_nothing() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let s = seed(c, "brk", false).await;
    // Two dreamed edges to join, one with a recorded source and one without:
    // the merge records the independent support and keeps the source.
    let text = "The brk lighthouse keeper logs the tide in a green book.";
    let note = store_note(&app, text).await;
    let peer = entity(c, "Lapwing brk weir").await;
    let gone = twin(c, s.folded, peer, dreamed(&[0]), &[note]).await;
    let kept = twin(c, s.survivor, peer, dreamed(&[]), &[]).await;
    whole_or_not_at_all(&app, "accept_merge", s.accepted, s.folded, &MERGE_STEPS).await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    assert_eq!(sources(c, kept).await, [note]);
    assert!(live(c, kept).await);
    let named = decisions(c)
        .await
        .into_iter()
        .filter_map(|d| d["reason"].as_str().map(str::to_string))
        .filter(|r| r.starts_with(&format!("edge #{kept} ")))
        .collect::<Vec<_>>();
    assert!(
        named.len() == 1
            && named[0].contains(&format!("joined with edge #{gone} "))
            && named[0].contains(&format!("(entries {note})")),
        "{named:?}"
    );
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_junk_accept_that_breaks_at_any_step_changes_nothing() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let e = entity(c, "Bittern scrap label").await;
    let id = entity_prop(c, "junk", e, None, true).await;
    let steps = [
        ("INSERT", "merge_decisions"),
        ("UPDATE", "facts"),
        ("UPDATE", "lessons"),
        ("DELETE", "entities"),
        ("UPDATE", "entity_proposals"),
    ];
    whole_or_not_at_all(&app, "accept_junk", id, e, &steps).await;
}

/// The database connection dies in the middle of a merge accept, as it does
/// when the daemon is killed: the bank holds nothing of it, and the same
/// daemon then accepts the same proposal, once.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_merge_accept_cut_off_in_the_middle_changes_nothing() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let s = seed(c, "cut", false).await;
    ddl(
        c,
        "CREATE FUNCTION fixture_wait() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN PERFORM pg_advisory_xact_lock(2289); RETURN NULL; END $$; \
         CREATE TRIGGER fixture_wait BEFORE DELETE ON entities \
         FOR EACH STATEMENT EXECUTE FUNCTION fixture_wait()",
    )
    .await;
    let (side, connection) = tokio_postgres::connect(&fixture_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    let side_io = tokio::spawn(connection);
    let before = rows(&side).await.unwrap();
    side.execute("SELECT pg_advisory_lock(2289)", &[])
        .await
        .unwrap();
    // The accept is at its last delete, everything before it done, when its
    // connection is ended.
    let cut = async {
        loop {
            let ended = side
                .execute(
                    "SELECT pg_terminate_backend(l.pid) FROM pg_locks l \
                     JOIN pg_database d ON d.oid = l.database \
                     WHERE l.locktype = 'advisory' AND NOT l.granted \
                     AND d.datname = current_database()",
                    &[],
                )
                .await
                .unwrap();
            if ended > 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let accept = try_call(
        &app,
        "memory_graph_review",
        json!({"action": "accept_merge", "proposal_id": s.accepted}),
    );
    let (out, ()) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(accept, cut)
    })
    .await
    .expect("the accept reached its last delete and was cut off");
    assert!(out.is_err(), "an accept that was cut off answered {out:?}");
    let differ = changed(&before, &rows(&side).await.unwrap());
    assert!(differ.is_empty(), "left changes in {differ:?}");
    // The daemon's own connection was the one cut; it learns of it shortly
    // after the statement's error.
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while !c.is_closed() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the daemon's connection was cut");
    // Ends the wait too: the lock goes with its session.
    drop(side);
    side_io.await.unwrap().unwrap();
    let out = call(
        &app,
        "memory_graph_review",
        json!({"action": "accept_merge", "proposal_id": s.accepted}),
    )
    .await;
    assert_eq!(out["accepted"], json!(true), "{out}");
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let records: Vec<Value> = decisions(c)
        .await
        .into_iter()
        .filter(|d| d["proposal_id"] == json!(s.accepted) && d["status"] == "accepted")
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    assert!(!entity_exists(c, s.folded).await && entity_exists(c, s.survivor).await);
}

/// The near miss (spec RV12): a merge whose target is gone fails nothing, so
/// its decision is recorded and the proposal settles, once.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_merge_accept_with_no_target_left_is_still_recorded() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let e = entity(c, "Curlew orphan ledger").await;
    let id = entity_prop(c, "merge", e, None, true).await;
    let args = json!({"action": "accept_merge", "proposal_id": id});
    let out = call(&app, "memory_graph_review", args.clone()).await;
    assert_eq!(out["accepted"], json!(false), "{out}");
    assert!(out.get("reason").is_none(), "{out}");
    let again = call(&app, "memory_graph_review", args).await;
    assert_eq!(again["reason"], "not_pending", "{again}");
    let records = decisions(c).await;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["status"], "accepted", "{records:?}");
    assert_eq!(entity_rows(c).await[&id]["status"], "accepted");
    assert!(entity_exists(c, e).await);
}

/// The deep dream's own junk delete: when its record cannot be written, the
/// entity stays, and the next pass deletes and records it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_automatic_junk_delete_and_its_record_go_together() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let e = entity(c, "Dunlin stray token").await;
    let id = entity_prop(c, "junk", e, None, true).await;
    ddl(c, BREAK).await;
    ddl(c, &trigger("BEFORE", "INSERT", "merge_decisions")).await;
    let config = app.service.runtime_config();
    let broken = crate::dream::deep::deep_dream(&app.service, &config, &ready, true, false).await;
    ddl(c, "DROP TRIGGER fixture_break ON merge_decisions").await;
    assert!(
        broken.is_err() && fired(c).await == 1,
        "the break did not stop it: {broken:?}"
    );
    assert!(
        entity_exists(c, e).await,
        "deleted with no record of the decision"
    );
    assert_eq!(entity_rows(c).await[&id]["status"], "pending");
    let out = crate::dream::deep::deep_dream(&app.service, &config, &ready, true, false)
        .await
        .unwrap();
    assert_eq!(out.get("junk_deleted"), Some(&json!(1)), "{out:?}");
    assert!(!entity_exists(c, e).await);
    let records: Vec<Value> = decisions(c)
        .await
        .into_iter()
        .filter(|d| d["proposal_id"] == json!(id))
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["decided_by"], "dream-auto", "{records:?}");
    assert_eq!(
        records[0]["votes"]["judge"]["verdict"], "accept",
        "{records:?}"
    );
}

/// One of the two edges a merge joins: its origin, its confidence, the notes
/// (by index) recorded as its sources, and whether it is retired.
#[derive(Clone, Copy, Debug)]
struct Twin {
    origin: Option<&'static str>,
    confidence: f32,
    notes: &'static [usize],
    retired: bool,
}

const fn dreamed(notes: &'static [usize]) -> Twin {
    Twin {
        origin: Some("agent"),
        confidence: 0.6,
        notes,
        retired: false,
    }
}

const fn stated(origin: Option<&'static str>) -> Twin {
    Twin {
        origin,
        confidence: 0.9,
        notes: &[],
        retired: false,
    }
}

/// What is joined: the edge of the entity the merge deletes, then the edge
/// of the one it keeps.
const PAIRS: [(&str, Twin, Twin); 9] = [
    ("both recorded", dreamed(&[0]), dreamed(&[1])),
    ("only the kept one recorded", dreamed(&[]), dreamed(&[1])),
    ("only the deleted one recorded", dreamed(&[0]), dreamed(&[])),
    ("neither recorded", dreamed(&[]), dreamed(&[])),
    ("a shared note", dreamed(&[0]), dreamed(&[0, 1])),
    (
        "the deleted one stated",
        stated(Some("user")),
        dreamed(&[1]),
    ),
    (
        "the deleted one of unknown origin",
        stated(None),
        dreamed(&[1]),
    ),
    ("the kept one stated", dreamed(&[0]), stated(Some("action"))),
    (
        "the deleted one retired beside a stated link",
        Twin {
            retired: true,
            ..dreamed(&[0])
        },
        Twin {
            notes: &[1],
            ..stated(Some("action"))
        },
    ),
];

async fn twin(c: &Client, src: i64, dst: i64, t: Twin, notes: &[i64]) -> i64 {
    let retired: Option<f64> = t.retired.then_some(2.0);
    let id = sql_one(
        c,
        "INSERT INTO edges (src_id, relation, dst_id, confidence, origin, asserted_at, \
         superseded_at) VALUES ($1, 'uses', $2, $3, $4, 1, $5) RETURNING id",
        &[&src, &dst, &t.confidence, &t.origin, &retired],
    )
    .await;
    for n in t.notes {
        sql_exec(
            c,
            "INSERT INTO edge_evidence (edge_id, entry_id) VALUES ($1, $2)",
            &[&id, &notes[*n]],
        )
        .await;
    }
    id
}

async fn live(c: &Client, edge: i64) -> bool {
    sql_one(
        c,
        "SELECT count(*) FROM edges WHERE id = $1 AND superseded_at IS NULL",
        &[&edge],
    )
    .await
        == 1
}

/// The entries recorded as `edge`'s sources.
async fn sources(c: &Client, edge: i64) -> Vec<i64> {
    crate::txn::with_client(c, |c| async move {
        c.query(
            "SELECT entry_id FROM edge_evidence WHERE edge_id = $1 ORDER BY entry_id",
            &[&edge],
        )
        .await
    })
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

/// Store a note and answer its entry id.
async fn store_note(app: &crate::http::App, text: &str) -> i64 {
    call(app, "memory_store", json!({"text": text})).await;
    let ready = app.service.ensure_init().await.unwrap();
    let bank = ready.bank.read().expect("bank lock");
    let stored = bank.entries.iter().find(|e| e.text == text).map(|e| e.id);
    stored.expect("the note was stored")
}

/// The entity a merge folds and the one it keeps.
async fn sides(c: &Client, tag: &str) -> (i64, i64) {
    let folded = entity(c, &format!("Avocet {tag} pier")).await;
    let kept = entity(c, &format!("Whimbrel {tag} mole")).await;
    // More evidence on the kept side: it decides which entity survives.
    for n in 0..4 {
        let hub = entity(c, &format!("Hub {tag} number {n}")).await;
        edge(c, kept, hub).await;
    }
    (folded, kept)
}

/// A review and a dream can assert the same link in either order (#2609).
/// Only the link supported by the note alone should go with that note.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn forgetting_a_note_keeps_independent_link_support() {
    use crate::dream::{extractor::RelationClaim, relations::link_relations, run::PEntry};
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let mut failures = Vec::new();
    for (src, dst, independent) in [
        ("Alder", "Compass", Some(true)),
        ("Kestrel", "Sextant", Some(false)),
        ("Plover", "Atlas", None),
    ] {
        let args = json!({"action":"relate","src":src,"relation":"uses","dst":dst});
        if independent == Some(true) {
            let out = call(&app, "memory_graph_review", args.clone()).await;
            assert_eq!(out["pair_dismissed"], true, "{out}");
        }
        let text = format!("{src} uses {dst} to chart the harbour at night.");
        let note = store_note(&app, &text).await;
        let claim = RelationClaim {
            src: src.into(),
            relation: "uses".into(),
            dst: dst.into(),
            confidence: 0.9,
        };
        let entry = PEntry {
            text: text.clone(),
            db_id: Some(note),
            source: None,
            episode_id: None,
            authority: None,
            distortion: None,
            saved_at: None,
        };
        {
            let _ws = ready.write.lock().await;
            let cfg = app.service.runtime_config();
            let n = link_relations(&app.service, &cfg.dream, c, &[claim], &[], &[entry])
                .await
                .unwrap();
            assert_eq!(n, 1);
        }
        let id = sql_one(
            c,
            "SELECT edge_id FROM edge_evidence WHERE entry_id=$1",
            &[&note],
        )
        .await;
        if independent == Some(false) {
            let out = call(&app, "memory_graph_review", args).await;
            assert_eq!(out["pair_dismissed"], true, "{out}");
        }
        assert_eq!(sources(c, id).await, [note]);
        let out = call(&app, "memory_forget", json!({"scope":"memory","text":text})).await;
        assert!(sources(c, id).await.is_empty(), "{out}");
        if live(c, id).await != independent.is_some() {
            failures.push(src);
        }
    }
    assert!(
        failures.is_empty(),
        "wrong links after forget: {failures:?}"
    );
}

async fn assert_agent_link(c: &Client, src: i64, dst: i64, notes: &[i64], revive: bool) -> Value {
    graph::upsert_edge(
        c,
        graph::Edge {
            src_id: src,
            relation: "uses",
            dst_id: dst,
            confidence: 0.8,
            origin: Some("agent"),
            revive,
            source_entry_ids: notes,
        },
    )
    .await
    .unwrap()
}

/// Both names have a note. The folded link also has independent support.
/// Neither the merge nor a later repeat can make either note its sole support.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn merged_link_keeps_support_when_forgetting_either_name() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    for (tag, order) in [("North", [0, 1]), ("South", [1, 0])] {
        let (folded, kept) = sides(c, tag).await;
        let peer = entity(c, &format!("{tag} lighthouse")).await;
        let names = [format!("Avocet {tag} pier"), format!("Whimbrel {tag} mole")];
        let mut notes = Vec::new();
        for name in &names {
            notes.push(store_note(&app, &format!("{name} uses the {tag} lighthouse.")).await);
        }
        assert_agent_link(c, folded, peer, &[], true).await;
        assert_agent_link(c, folded, peer, &notes[..1], false).await;
        let link = assert_agent_link(c, kept, peer, &notes[1..], false).await["id"]
            .as_i64()
            .unwrap();
        let id = entity_prop(c, "merge", folded, Some(kept), false).await;
        let out = call(
            &app,
            "memory_graph_review",
            json!({"action":"accept_merge","proposal_id":id}),
        )
        .await;
        assert_eq!(out["accepted"], true, "{out}");
        assert_eq!(sources(c, link).await, notes);
        assert_agent_link(c, kept, peer, &notes, false).await;
        for i in order {
            let out = call(
                &app,
                "memory_forget",
                json!({"scope":"memory","substring":names[i]}),
            )
            .await;
            assert!(!sources(c, link).await.contains(&notes[i]), "{out}");
            assert!(
                live(c, link).await,
                "lost link after forgetting {}",
                names[i]
            );
        }
    }
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_revived_link_starts_with_its_own_support() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let src = entity(c, "Sandpiper").await;
    let dst = entity(c, "Lantern").await;
    let old = store_note(&app, "Sandpiper uses Lantern on the beach.").await;
    let fresh = "Sandpiper uses Lantern to find the return path.";
    let new = store_note(&app, fresh).await;
    let link = assert_agent_link(c, src, dst, &[], true).await["id"]
        .as_i64()
        .unwrap();
    assert_agent_link(c, src, dst, &[old], false).await;
    assert!(graph::supersede_edge(c, src, "uses", dst).await.unwrap());
    assert_agent_link(c, src, dst, &[old], false).await;
    assert!(!live(c, link).await);
    assert_agent_link(c, src, dst, &[new], true).await;
    assert!(live(c, link).await);
    assert_eq!(sources(c, link).await, [new]);
    assert!(assert_agent_link(c, src, dst, &[-1], false).await.is_null());
    call(
        &app,
        "memory_forget",
        json!({"scope":"memory","text":fresh}),
    )
    .await;
    assert!(!live(c, link).await);
}

/// A removal meets a live link on either side of a merge (#2607).
/// Only the winning row's evidence belongs to the resulting link.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_removed_twin_yields_only_to_a_stated_link_in_either_direction() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let notes = [
        store_note(&app, "The pilot keeps a compass on the ferry.").await,
        store_note(&app, "A tailor found silver thread in the market.").await,
    ];
    let (folded, kept) = sides(c, "twin").await;
    let mut cases = Vec::new();
    let mut pending = Vec::new();
    for origin in ["user", "action", "agent"] {
        for live_on_kept in [false, true] {
            for outgoing in [false, true] {
                let tag = format!("{origin} kept={live_on_kept} outgoing={outgoing}");
                let peer = entity(c, &format!("Peer {tag}")).await;
                let ends = |own| if outgoing { (own, peer) } else { (peer, own) };
                let (a, b) = if live_on_kept {
                    (kept, folded)
                } else {
                    (folded, kept)
                };
                let (src, dst) = ends(a);
                let current = Twin {
                    origin: Some(origin),
                    ..dreamed(&[0])
                };
                twin(c, src, dst, current, &notes).await;
                let (src, dst) = ends(b);
                let removed = Twin {
                    notes: &[1],
                    ..stated(Some("user"))
                };
                twin(c, src, dst, removed, &notes).await;
                assert!(graph::supersede_edge(c, src, "uses", dst).await.unwrap());
                if live_on_kept {
                    // Only a surviving live edge can make this proposal redundant.
                    let id = link_prop(c, src, "uses", dst, "pending", true).await;
                    if origin == "agent" {
                        pending.push(id);
                    }
                }
                cases.push((tag, ends(kept), origin, current, removed));
            }
        }
    }
    let before = link_rows(c).await;
    let id = entity_prop(c, "merge", folded, Some(kept), false).await;
    let out = call(
        &app,
        "memory_graph_review",
        json!({"action": "accept_merge", "proposal_id": id}),
    )
    .await;
    assert_eq!(out["accepted"], true, "{out}");
    assert!(!entity_exists(c, folded).await);
    let mut failures = Vec::new();
    for (tag, (src, dst), origin, current, removed) in cases {
        let row = crate::txn::with_client(c, |c| async move {
            c.query_one(
                "SELECT id, origin, confidence, superseded_at IS NULL FROM edges \
                 WHERE src_id = $1 AND relation = 'uses' AND dst_id = $2",
                &[&src, &dst],
            )
            .await
        })
        .await
        .unwrap();
        let stated = origin != "agent";
        let want = if stated { current } else { removed };
        let have = sources(c, row.get(0)).await;
        if row.get::<_, bool>(3) != stated
            || row.get::<_, Option<String>>(1).as_deref() != want.origin
            || row.get::<_, f32>(2) != want.confidence
            || have != [notes[want.notes[0]]]
        {
            failures.push(tag);
        }
    }
    assert!(failures.is_empty(), "wrong twin kept for {failures:?}");
    let after = link_rows(c).await;
    assert_eq!(after.len(), pending.len(), "{after:?}");
    for id in pending {
        let want = refolded(&before[&id], ["src_id", "dst_id"], folded, kept);
        moved(&after, id, &unvoted(&want)).unwrap();
    }
}

/// One pair, joined by the merge, beside the same pair left alone.
struct Joined {
    what: String,
    kept: i64,
    apart: [i64; 2],
}

/// Merge every pair of [`PAIRS`] in both edge directions, then forget the
/// notes in `order`, and hold each joined edge to its pair left alone.
async fn forget_after_merge(app: &crate::http::App, tag: &str, order: [usize; 2]) -> Vec<String> {
    let mut fails = Vec::new();
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let texts = [
        format!("The {tag} harbour pilot moved the ferry timetable to a slate board."),
        format!("Quarterly {tag} budget: seventeen crates of copper wire, unpaid."),
    ];
    let mut notes = Vec::new();
    for text in &texts {
        notes.push(store_note(app, text).await);
    }
    let (folded, kept) = sides(c, tag).await;
    let apart_a = entity(c, &format!("Sanderling {tag} quay")).await;
    let apart_b = entity(c, &format!("Turnstone {tag} dock")).await;
    let mut joined = Vec::new();
    for (n, (name, f, t)) in PAIRS.iter().enumerate() {
        for out in [true, false] {
            let what = format!(
                "{tag}: {name}, {}",
                if out { "outgoing" } else { "incoming" }
            );
            let x = entity(c, &format!("Peer {tag} {n} {out}")).await;
            let y = entity(c, &format!("Mirror {tag} {n} {out}")).await;
            let ends = |own: i64, other: i64| if out { (own, other) } else { (other, own) };
            let (s, d) = ends(folded, x);
            let gone = twin(c, s, d, *f, &notes).await;
            let (s, d) = ends(kept, x);
            let stays = twin(c, s, d, *t, &notes).await;
            let (s, d) = ends(apart_a, y);
            let a = twin(c, s, d, *f, &notes).await;
            let (s, d) = ends(apart_b, y);
            let b = twin(c, s, d, *t, &notes).await;
            joined.push((
                Joined {
                    what,
                    kept: stays,
                    apart: [a, b],
                },
                gone,
                *f,
                *t,
            ));
        }
    }
    // An edge between the two becomes a loop and goes: its source must not
    // hold up a loop the kept entity already has.
    twin(c, folded, kept, dreamed(&[0]), &notes).await;
    let ring = twin(c, kept, kept, dreamed(&[1]), &notes).await;

    let id = entity_prop(c, "merge", folded, Some(kept), false).await;
    let out = call(
        app,
        "memory_graph_review",
        json!({"action": "accept_merge", "proposal_id": id}),
    )
    .await;
    assert_eq!(out["accepted"], json!(true), "{out}");
    assert!(!entity_exists(c, folded).await && entity_exists(c, kept).await);

    let records = decisions(c).await;
    for (j, gone, f, t) in &joined {
        let row = crate::txn::with_client(c, |c| async move {
            c.query_one(
                "SELECT origin, confidence FROM edges WHERE id = $1",
                &[&j.kept],
            )
            .await
        })
        .await
        .unwrap();
        let (origin, confidence): (Option<String>, f32) = (row.get(0), row.get(1));
        let both = !f.retired && !t.retired;
        let want_origin = if both && t.origin == Some("agent") {
            f.origin
        } else {
            t.origin
        };
        let want_confidence = if both {
            f.confidence.max(t.confidence)
        } else {
            t.confidence
        };
        if origin.as_deref() != want_origin || confidence != want_confidence {
            fails.push(format!(
                "{}: kept as {origin:?} at {confidence}, want {want_origin:?} at {want_confidence}",
                j.what
            ));
        }
        let mut union: Vec<i64> = t.notes.iter().map(|n| notes[*n]).collect();
        if both {
            union.extend(f.notes.iter().map(|n| notes[*n]));
        }
        union.sort_unstable();
        union.dedup();
        // Two dreamed edges, one with no recorded source: the joined edge
        // keeps the sources and records the independent support.
        let unknown = both
            && f.origin == Some("agent")
            && t.origin == Some("agent")
            && f.notes.is_empty() != t.notes.is_empty();
        let want = &union;
        let have = sources(c, j.kept).await;
        if &have != want {
            fails.push(format!("{}: sources {have:?}, want {want:?}", j.what));
        }
        let named: Vec<&Value> = records
            .iter()
            .filter(|d| {
                d["reason"]
                    .as_str()
                    .is_some_and(|r| r.starts_with(&format!("edge #{} ", j.kept)))
            })
            .collect();
        if named.len() != usize::from(unknown) {
            fails.push(format!("{}: records {named:?}", j.what));
        }
        if let Some(d) = named.first() {
            let ids: Vec<String> = union.iter().map(i64::to_string).collect();
            let without = if f.notes.is_empty() { *gone } else { j.kept };
            let reason = d["reason"].as_str().unwrap_or_default();
            for part in [
                format!("joined with edge #{gone} by the merge of"),
                format!("accepted merge proposal #{id}"),
                format!("(entries {})", ids.join(", ")),
                format!("because edge #{without} had none recorded"),
            ] {
                if !reason.contains(&part) {
                    fails.push(format!("{}: {reason:?} does not say {part:?}", j.what));
                }
            }
            if d["status"] != "moved" || !d["proposal_id"].is_null() {
                fails.push(format!("{}: would count as a decision: {d}", j.what));
            }
        }
    }
    if sources(c, ring).await != [notes[1]] {
        fails.push(format!(
            "{tag}: the loop took a source from an edge that went"
        ));
    }

    for (step, n) in order.into_iter().enumerate() {
        let mut args = Map::new();
        args.insert("text".into(), json!(texts[n]));
        let out = crate::forget_tools::delete(&app.service, &ready, &args)
            .await
            .unwrap();
        let after = ["one note", "all notes"][step];
        for (j, ..) in &joined {
            let apart = live(c, j.apart[0]).await || live(c, j.apart[1]).await;
            let have = live(c, j.kept).await;
            if have != apart {
                fails.push(format!(
                    "{}: after forgetting {after} (note {n}) the joined edge is live: {have}; \
                     one of the two left apart is: {apart} ({out})",
                    j.what
                ));
            }
        }
    }
    fails
}

/// A joined edge behaves like any dreamed edge with the sources it has, also
/// when one of the notes is replaced or evicted. Only an edge whose every
/// note was evicted before the merge differs: it has no recorded source left,
/// so the joined one also has independent support.
async fn a_note_that_ends_without_a_forget(app: &crate::http::App) -> Vec<String> {
    const REPLACE: &str = "UPDATE entries SET superseded_at = 2 WHERE id = $1";
    const EVICT: &str = "DELETE FROM entries WHERE id = $1";
    let mut fails = Vec::new();
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    for (tag, end, before, first, last) in [
        (
            "early replaced",
            REPLACE,
            true,
            "The orchard gate was painted by the miller's niece.",
            "Eleven barometers were shipped north without packing lists.",
        ),
        (
            "late replaced",
            REPLACE,
            false,
            "A blue kite is stuck in the poplar behind the school.",
            "Payroll moves to the second Tuesday from next spring.",
        ),
        (
            "early evicted",
            EVICT,
            true,
            "Nobody has tuned the chapel organ since the flood.",
            "A second ledger lists the winter coal by street.",
        ),
        (
            "late evicted",
            EVICT,
            false,
            "Three divers mapped the wreck before the storm season.",
            "The bakery on Quarry Lane stopped selling rye bread.",
        ),
    ] {
        let notes = [store_note(app, first).await, store_note(app, last).await];
        let (folded, kept) = sides(c, tag).await;
        let apart = entity(c, &format!("Sanderling {tag} quay")).await;
        let peer = entity(c, &format!("Peer {tag}")).await;
        twin(c, folded, peer, dreamed(&[0]), &notes).await;
        let joined = twin(c, kept, peer, dreamed(&[1]), &notes).await;
        let single = twin(c, apart, peer, dreamed(&[0, 1]), &notes).await;
        if before {
            sql_exec(c, end, &[&notes[0]]).await;
        }
        let id = entity_prop(c, "merge", folded, Some(kept), false).await;
        let args = json!({"action": "accept_merge", "proposal_id": id});
        let out = call(app, "memory_graph_review", args).await;
        assert_eq!(out["accepted"], json!(true), "{out}");
        if !before {
            sql_exec(c, end, &[&notes[0]]).await;
        }
        let unknown = before && end == EVICT;
        let want = match end {
            EVICT => vec![notes[1]],
            _ => notes.to_vec(),
        };
        let have = sources(c, joined).await;
        let named = decisions(c)
            .await
            .iter()
            .filter_map(|d| d["reason"].as_str())
            .filter(|r| r.starts_with(&format!("edge #{joined} ")))
            .count();
        if have != want || named != usize::from(unknown) {
            fails.push(format!(
                "{tag}: sources {have:?}, want {want:?}; {named} record(s)"
            ));
        }
        let was = (live(c, joined).await, live(c, single).await);
        let mut args = Map::new();
        args.insert("text".into(), json!(last));
        crate::forget_tools::delete(&app.service, &ready, &args)
            .await
            .unwrap();
        let is = (live(c, joined).await, live(c, single).await);
        if (was, is) != ((true, true), (unknown, false)) {
            fails.push(format!(
                "{tag}: the joined edge and an edge with both sources were live {was:?}, \
                 then {is:?}"
            ));
        }
    }
    fails
}

/// The rule: after a merge, forgetting a note does to the joined edge what
/// it would have done to the two edges before it, so the edge goes only when
/// both would have gone. `a_note_that_ends_without_a_forget` has the limit.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_forget_after_a_merge_does_what_it_would_have_done_before_it() {
    let app = fixture_app().await;
    let mut fails = forget_after_merge(&app, "alpha", [0, 1]).await;
    fails.extend(forget_after_merge(&app, "omega", [1, 0]).await);
    fails.extend(a_note_that_ends_without_a_forget(&app).await);
    assert!(
        fails.is_empty(),
        "{} failure(s):\n{}",
        fails.len(),
        fails.join("\n")
    );
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_failed_link_accept_leaves_no_edge_and_can_be_retried() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let src = entity(c, "Harbour").await;
    let dst = entity(c, "Pier").await;
    let id = link_prop(c, src, "uses", dst, "pending", false).await;
    let before = bank(c).await;
    ddl(c, BREAK).await;
    ddl(c, &trigger("BEFORE", "UPDATE", "edge_proposals")).await;
    let args = json!({"action": "accept_link", "proposal_id": id});
    let out = try_call(&app, "memory_graph_review", args.clone()).await;
    assert!(out.is_err(), "{out:?}");
    assert_eq!(fired(c).await, 1);
    assert_eq!(changed(&before, &bank(c).await), Vec::<&str>::new());

    ddl(c, "DROP TRIGGER fixture_break ON edge_proposals").await;
    let out = call(&app, "memory_graph_review", args).await;
    assert_eq!(
        out,
        json!({"accepted": true, "src": "Harbour", "relation": "uses",
               "dst": "Pier", "status": "accepted"})
    );
    let after = bank(c).await;
    assert_eq!(after["edge_proposals"][0]["status"], "accepted");
    assert_eq!(after["edges"][0]["origin"], "action");
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_batch_reports_the_failure_between_two_settled_links() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let src = entity(c, "Harbour").await;
    let mut ids = Vec::new();
    for name in ["Pier", "Jetty", "Dock"] {
        let dst = entity(c, name).await;
        ids.push(link_prop(c, src, "uses", dst, "pending", false).await);
    }
    ddl(c, BREAK).await;
    ddl(
        c,
        &format!(
            "CREATE TRIGGER fixture_break AFTER UPDATE ON edge_proposals \
             FOR EACH ROW WHEN (NEW.id = {}) EXECUTE FUNCTION fixture_break()",
            ids[1]
        ),
    )
    .await;
    let out = call(
        &app,
        "memory_graph_review",
        json!({"action": "accept_link", "proposal_ids": ids}),
    )
    .await;
    assert_eq!(fired(c).await, 1);
    assert_eq!(out["action"], "accept_link");
    assert_eq!(out["settled"], 2);
    let results = &out["results"];
    assert_eq!(results[0]["dst"], "Pier");
    assert_eq!(results[1]["id"], ids[1]);
    assert_eq!(results[1]["error"], "internal_error");
    assert_eq!(results[2]["dst"], "Dock");
    assert_eq!(sql_one(c, "SELECT count(*) FROM edges", &[]).await, 2);
    assert_eq!(
        sql_one(
            c,
            "SELECT id FROM edge_proposals WHERE status = 'pending'",
            &[]
        )
        .await,
        ids[1]
    );
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_failed_pair_dismissal_does_not_strengthen_the_link() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let args = json!({"action": "relate", "src": "Harbour", "relation": "uses", "dst": "Pier"});
    let out = call(&app, "memory_graph_review", args.clone()).await;
    assert_eq!(out["pair_dismissed"], true, "{out}");
    assert_eq!(out["confidence"], 0.8);
    let before = bank(c).await;
    ddl(c, BREAK).await;
    ddl(c, &trigger("BEFORE", "INSERT", "dismissed_pairs")).await;
    let out = try_call(&app, "memory_graph_review", args.clone()).await;
    assert!(out.is_err(), "{out:?}");
    assert_eq!(fired(c).await, 1);
    assert_eq!(changed(&before, &bank(c).await), Vec::<&str>::new());
    ddl(c, "DROP TRIGGER fixture_break ON dismissed_pairs").await;
    let out = call(&app, "memory_graph_review", args).await;
    assert_eq!(out["confidence"], 0.85);
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_failed_rejection_keeps_the_automatic_decision_active() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    ddl(c, BREAK).await;
    for console in [false, true] {
        let src = entity(c, "Harbour").await;
        let dst = entity(c, if console { "Pier" } else { "Dock" }).await;
        let id = link_prop(c, src, "uses", dst, "rejected", true).await;
        sql_exec(
            c,
            "UPDATE edge_proposals SET decided_by = 'dream-judge' WHERE id = $1",
            &[&id],
        )
        .await;
        record_auto_reject(&app, c, id).await;
        let active = "SELECT count(*) FROM meta WHERE key = 'automatic_review_decisions_v1' \
                      AND (value->'active') ? $1";
        let target = format!("link:{id}");
        assert_eq!(sql_one(c, active, &[&target]).await, 1);
        ddl(c, &trigger("BEFORE", "UPDATE", "edge_proposals")).await;
        let count = fired(c).await;
        let out = if console {
            let _ws = ready.write.lock().await;
            crate::graph_review_tools::actions::console_decide(
                &ready,
                "reject_link",
                json!(id),
                "maintainer",
            )
            .await
        } else {
            try_call(
                &app,
                "memory_graph_review",
                json!({"action": "reject_link", "proposal_id": id}),
            )
            .await
        };
        assert!(out.is_err(), "{out:?}");
        ddl(c, "DROP TRIGGER fixture_break ON edge_proposals").await;
        assert_eq!(fired(c).await, count + 1);
        assert_eq!(sql_one(c, active, &[&target]).await, 1);
    }
}
