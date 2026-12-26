//! What the deep dream merges on its own, and what it deletes after a merge.
//!
//! Two entities are folded without a verdict only when their names are the
//! same name; a pair that shares its words but not its name waits in the
//! review queue, once, and a pair somebody told apart is left alone. An
//! entity another one was folded into is not deleted as junk in that pass,
//! and a junk delete counts links and facts again as it deletes.

use std::collections::BTreeSet;

use super::accepts::ddl;
use super::*;

async fn apply(app: &crate::http::App) -> Map<String, Value> {
    let ready = app.service.ensure_init().await.unwrap();
    let out = crate::dream::deep::deep(&app.service, &ready, true, false)
        .await
        .unwrap();
    let out = out.as_object().unwrap().clone();
    assert_eq!(out.get("applied"), Some(&json!(true)), "{out:?}");
    out
}

/// An entity with two links of its own, so no junk rule looks at it.
async fn linked(c: &Client, display: &str) -> i64 {
    let id = entity(c, display).await;
    for side in ["alder", "birch"] {
        let h = entity(c, &format!("Hub {side} no{id}")).await;
        edge(c, id, h).await;
    }
    id
}

/// The other ends of an entity's live links.
async fn neighbours(c: &Client, id: i64) -> BTreeSet<i64> {
    crate::txn::with_client(c, |c| async move {
        c.query(
            "SELECT CASE WHEN src_id = $1 THEN dst_id ELSE src_id END FROM edges \
             WHERE (src_id = $1 OR dst_id = $1) AND superseded_at IS NULL",
            &[&id],
        )
        .await
    })
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect()
}

fn pair(a: i64, b: i64) -> (i64, i64) {
    (a.min(b), a.max(b))
}

/// The pending merge proposals: row id by unordered pair, one row a pair.
async fn queued(c: &Client) -> BTreeMap<(i64, i64), i64> {
    let mut out = BTreeMap::new();
    for (id, r) in entity_rows(c).await {
        if r["kind"] == "merge" && r["status"] == "pending" {
            let key = pair(
                r["entity_id"].as_i64().unwrap(),
                r["into_id"].as_i64().unwrap(),
            );
            assert_eq!(out.insert(key, id), None, "pair {key:?} filed twice");
        }
    }
    out
}

/// A current fact on `name`, linked to the entity when `id` is given.
async fn fact(c: &Client, name: &str, id: Option<i64>, attribute: &str) {
    sql_exec(
        c,
        "INSERT INTO facts (entity, attribute, entity_norm, attribute_norm, value, status, \
         confidence, asserted_at, last_confirmed, entity_id) \
         VALUES ($1, $2, lower($1), $2, 'v', 'current', 0.9, 1, 1, $3)",
        &[&name, &attribute, &id],
    )
    .await;
}

/// Names that differ in a sign, a letter or the word order are different
/// names: nothing is folded, each pair waits in the queue, and a second pass
/// adds nothing.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn names_that_differ_stay_two_entities_and_are_queued_once() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let mut want = BTreeSet::new();
    let mut all = Vec::new();
    for group in [
        vec!["C", "C++", "C#"],
        vec!["M\u{fc}ller GmbH", "M\u{f6}ller GmbH"],
        vec!["\u{6771}\u{4eac} 2024", "\u{5927}\u{962a} 2024"],
        vec!["A before B", "B before A"],
        vec!["PR #2411", "pr-2411"],
        vec!["R&D budget", "R/D budget"],
        // Unquoted these two share a canonical name, so they are one entity.
        vec!["gauge 1.2", "'gauge 1-2'"],
    ] {
        let mut ids = Vec::new();
        for name in group {
            let id = linked(c, name).await;
            all.push((name, id, neighbours(c, id).await));
            ids.push(id);
        }
        for (n, &a) in ids.iter().enumerate() {
            want.extend(ids[n + 1..].iter().map(|&b| pair(a, b)));
        }
    }
    // A version conflict: filing refuses the pair, whoever proposes it.
    for name in ["Service 1.2", "Service 2.1"] {
        let id = linked(c, name).await;
        all.push((name, id, neighbours(c, id).await));
    }
    let dry = crate::dream::deep::deep(&app.service, &ready, false, false)
        .await
        .unwrap();
    assert_eq!(dry["would_merge"], json!([]));
    let listed = dry["would_merge_propose"].as_array().unwrap();
    assert_eq!(listed.len(), want.len(), "{listed:?}");
    assert!(
        listed
            .iter()
            .all(|p| p["reason"].as_str().unwrap().starts_with("same-words")
                && p["already_proposed"] == json!(false)),
        "{listed:?}"
    );

    let out = apply(&app).await;
    assert_eq!(out["merged"], json!(0), "{out:?}");
    assert_eq!(out["merge_proposed"], json!(want.len()), "{out:?}");
    for (name, id, links) in &all {
        assert!(entity_exists(c, *id).await, "{name:?} is gone");
        assert_eq!(neighbours(c, *id).await, *links, "{name:?} lost links");
    }
    let first = queued(c).await;
    assert_eq!(first.keys().copied().collect::<BTreeSet<_>>(), want);

    let again = apply(&app).await;
    assert_eq!(
        (&again["merged"], &again["merge_proposed"]),
        (&json!(0), &json!(0))
    );
    assert_eq!(queued(c).await, first, "the second pass changed the queue");
}

/// A pair somebody told apart is never folded, whichever way it was said: a
/// dismissal, a rejected proposal alone, a dismissal of a name the entity
/// absorbed, a rejection of such a name that only the decision log still
/// holds, or one between two spellings a third would join. The last three
/// say nothing of the pair itself, so it waits in the queue.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_pair_told_apart_is_never_merged_by_itself() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let mut ids = BTreeMap::new();
    for name in [
        "C++",
        "C#",
        "Heron ledger",
        "'Heron ledger'",
        "Tern book",
        "'Tern book'",
        "Lark desk",
        "'Lark desk'",
        "Nuthatch bureau",
        "Siskin note",
        "'Siskin note'",
        "\"Siskin note\"",
        "Plover log",
        "'Plover log'",
        "\"Plover log\"",
    ] {
        ids.insert(name, linked(c, name).await);
    }
    for (a, b) in [
        ("C++", "C#"),
        ("Heron ledger", "'Heron ledger'"),
        ("Nuthatch bureau", "'Lark desk'"),
        ("'Plover log'", "\"Plover log\""),
    ] {
        let out = call(
            &app,
            "memory_graph_review",
            json!({"action": "dismiss_pair", "src": a, "dst": b}),
        )
        .await;
        assert_eq!(out["new"], json!(true), "{a} / {b}: {out}");
    }
    // A rejection from before rejections wrote a dismissal; the fold below
    // takes its proposal along.
    let old = entity_prop(
        c,
        "merge",
        ids["Siskin note"],
        Some(ids["'Siskin note'"]),
        false,
    )
    .await;
    sql_exec(
        c,
        "UPDATE entity_proposals SET status = 'rejected' WHERE id = $1",
        &[&old],
    )
    .await;
    sql_exec(
        c,
        "INSERT INTO merge_decisions (proposal_id, entity_display, into_display, status, \
         decided_by, decided_at) VALUES ($1, $2, $3, 'rejected', 'agent', 1)",
        &[&old, &"Siskin note", &"'Siskin note'"],
    )
    .await;
    // The absorbed names keep what was said of them.
    for (from, into) in [
        ("Nuthatch bureau", "Lark desk"),
        ("Siskin note", "\"Siskin note\""),
    ] {
        assert!(
            graph::merge_entity(
                c,
                ids[from],
                ids[into],
                graph::MergeCause::unproposed("fixture", "human", graph::Guards::NONE),
            )
            .await
            .unwrap()
        );
        ids.remove(from);
    }
    assert!(!entity_rows(c).await.contains_key(&old));
    // A rejection from before rejections wrote a dismissal.
    let old = entity_prop(
        c,
        "merge",
        ids["Tern book"],
        Some(ids["'Tern book'"]),
        false,
    )
    .await;
    sql_exec(
        c,
        "UPDATE entity_proposals SET status = 'rejected' WHERE id = $1",
        &[&old],
    )
    .await;

    for pass in ["first", "second"] {
        let out = apply(&app).await;
        assert_eq!(out["merged"], json!(0), "{pass}: {out:?}");
        for (name, &id) in &ids {
            assert!(entity_exists(c, id).await, "{pass}: {name:?} is gone");
        }
        let plover = ids["Plover log"];
        assert_eq!(
            queued(c).await.into_keys().collect::<BTreeSet<_>>(),
            BTreeSet::from([
                pair(ids["Lark desk"], ids["'Lark desk'"]),
                pair(ids["'Siskin note'"], ids["\"Siskin note\""]),
                pair(plover, ids["'Plover log'"]),
                pair(plover, ids["\"Plover log\""]),
            ]),
            "{pass}: only the undecided pairs wait"
        );
        assert_eq!(
            sql_one(
                c,
                "SELECT count(*) FROM entity_proposals WHERE status = 'pending' \
                 AND reason LIKE 'same-words: one name in two spellings,%'",
                &[],
            )
            .await,
            4,
            "{pass}: each says why it waits"
        );
    }
}

/// Two spellings of one name are still folded, and the survivor holds the
/// links of both.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn two_spellings_of_one_name_merge_and_their_links_join() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    for (a, b) in [
        ("release 0.32.0", "\"Release-0.32.0\""),
        ("Gannet quarry", "\u{201c}gannet_quarry\u{201d}"),
        // Composed and decomposed spellings of one syllable.
        ("'2024 \u{304c}'", "2024 \u{304b}\u{3099}"),
    ] {
        let (into, from) = (linked(c, a).await, linked(c, b).await);
        let shared = entity(c, &format!("Shared hub no{into}")).await;
        edge(c, into, shared).await;
        edge(c, from, shared).await;
        let mut links = neighbours(c, into).await;
        links.extend(neighbours(c, from).await);
        let out = apply(&app).await;
        assert_eq!(out["merged"], json!(1), "{a:?} / {b:?}: {out:?}");
        assert!(!entity_exists(c, from).await, "{b:?} was not folded");
        assert_eq!(neighbours(c, into).await, links, "{a:?}");
    }
    assert_eq!(queued(c).await, BTreeMap::new());
}

/// An entity with an open junk proposal that another one is folded into
/// keeps what it received, a fact or links, in that pass and the next.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_entity_just_merged_into_is_not_deleted_as_junk() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    // No link on either side, and one fact on the folded one.
    let bare = entity(c, "Dunlin stray token").await;
    let quoted = entity(c, "'Dunlin stray token'").await;
    fact(c, "'Dunlin stray token'", Some(quoted), "colour").await;
    // One link each, and a name a junk verdict was once accepted for.
    let once = entity(c, "Curlew stray token").await;
    let twice = entity(c, "'Curlew stray token'").await;
    for (id, hub) in [(once, "Wren meadow"), (twice, "Finch orchard")] {
        let h = entity(c, hub).await;
        edge(c, id, h).await;
    }
    sql_exec(
        c,
        "INSERT INTO merge_decisions (entity_display, status, decided_by, decided_at) \
         VALUES ('Curlew stray token', 'accepted', 'human', 1)",
        &[],
    )
    .await;
    let mut open = Vec::new();
    for id in [bare, once] {
        open.push(entity_prop(c, "junk", id, None, false).await);
    }
    let mut links = neighbours(c, once).await;
    links.extend(neighbours(c, twice).await);
    assert_eq!(links.len(), 2);
    for (pass, merged) in [("first", 2), ("second", 0)] {
        let out = apply(&app).await;
        assert_eq!(out["merged"], json!(merged), "{pass}: {out:?}");
        assert_eq!(out["junk_deleted"], json!(0), "{pass}: {out:?}");
        for id in [bare, once] {
            assert!(
                entity_exists(c, id).await,
                "{pass}: the survivor {id} was deleted"
            );
        }
    }
    assert_eq!(neighbours(c, once).await, links);
    assert_eq!(
        sql_one(
            c,
            "SELECT count(*) FROM facts WHERE entity_id = $1",
            &[&bare]
        )
        .await,
        1
    );
    let rows = entity_rows(c).await;
    assert!(open.iter().all(|id| rows[id]["status"] == "pending"));
}

/// Two spellings of one name wait in the queue when one of them is an alias
/// of a third entity: whose name it is is open, and a fold could not leave
/// the survivor the alias that keeps it from the junk delete.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_name_a_third_entity_answers_to_is_queued() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let plain = linked(c, "Avocet ledger").await;
    let quoted = linked(c, "'Avocet ledger'").await;
    let third = linked(c, "Linnet copse").await;
    sql_exec(
        c,
        "INSERT INTO entity_aliases (alias, entity_id) \
         SELECT canonical, $2 FROM entities WHERE id = $1",
        &[&quoted, &third],
    )
    .await;
    let out = apply(&app).await;
    assert_eq!(out["merged"], json!(0), "{out:?}");
    assert!(entity_exists(c, plain).await && entity_exists(c, quoted).await);
    assert_eq!(
        queued(c).await.into_keys().collect::<Vec<_>>(),
        [pair(plain, quoted)]
    );
    assert_eq!(
        sql_one(
            c,
            "SELECT count(*) FROM entity_proposals WHERE reason LIKE '%alias of a third entity'",
            &[],
        )
        .await,
        1
    );
}

/// A junk delete reads links and facts again in its own transaction: what
/// gained some since the pass read the bank stays, the rest goes.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_junk_delete_counts_links_and_facts_again() {
    let app = fixture_app().await;
    let ready = app.service.ensure_init().await.unwrap();
    let c = ready.storage.client();
    let gone = entity(c, "Sanderling stray token").await;
    let hub = entity(c, "Wren meadow").await;
    let gained_link = entity(c, "Turnstone stray token").await;
    let gained_facts = entity(c, "Whimbrel stray token").await;
    let named_facts = entity(c, "Godwit stray token").await;
    let gained_name = entity(c, "Ruff stray token").await;
    let one_more = entity(c, "Knot stray token").await;
    fact(c, "Knot stray token", None, "colour").await;
    let last = entity(c, "Redshank stray token").await;
    for id in [
        gone,
        gained_link,
        gained_facts,
        named_facts,
        gained_name,
        one_more,
        last,
    ] {
        entity_prop(c, "junk", id, None, false).await;
    }
    // The first delete's record is where the others gain their evidence.
    let insert = |name: &str, id: &str, attr: &str| {
        format!(
            "INSERT INTO facts (entity, attribute, entity_norm, attribute_norm, value, status, \
             confidence, asserted_at, last_confirmed, entity_id) VALUES \
             ('{name}', '{attr}', lower('{name}'), '{attr}', 'v', 'current', 0.9, 1, 1, {id});"
        )
    };
    let id = gained_facts.to_string();
    ddl(
        c,
        &format!(
            "CREATE FUNCTION fixture_gain() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             IF NEW.entity_display = 'Sanderling stray token' THEN \
             INSERT INTO edges (src_id, relation, dst_id, confidence, origin, asserted_at) \
             VALUES ({gained_link}, 'uses', {hub}, 0.8, 'action', 1); \
             INSERT INTO entity_aliases (alias, entity_id) \
             VALUES ('ruff-old-token', {gained_name}); \
             {}{}{}{}{} END IF; RETURN NEW; END $$; \
             CREATE TRIGGER fixture_gain AFTER INSERT ON merge_decisions \
             FOR EACH ROW EXECUTE FUNCTION fixture_gain()",
            insert("Whimbrel under another name", &id, "colour"),
            insert("Whimbrel under another name", &id, "size"),
            insert("Knot stray token", "NULL", "size"),
            insert("Godwit stray token", "NULL", "colour"),
            insert("godwit_stray_token", "NULL", "size"),
        ),
    )
    .await;

    let out = apply(&app).await;
    assert!(!entity_exists(c, gone).await, "{out:?}");
    assert!(!entity_exists(c, last).await, "{out:?}");
    for (what, id) in [
        ("a link", gained_link),
        ("facts", gained_facts),
        ("facts on its name alone", named_facts),
        ("a second fact on its name", one_more),
        ("a former name", gained_name),
    ] {
        assert!(entity_exists(c, id).await, "deleted after it gained {what}");
    }
    assert_eq!(out["junk_deleted"], json!(2), "{out:?}");
}
