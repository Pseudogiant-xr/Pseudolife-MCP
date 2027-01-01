//! The members hint's live changes through a whole claim pass (#2352 step
//! 3): the literal gate's exemption for an add that names a current member
//! exactly (and for nothing else), the dream's tally of adds beside a contained
//! member, and the hint's ranking after a daemon restart.

use std::collections::HashSet;
use std::time::Duration;

use super::preimage_tests::{claim, fixture_service, pass};
use super::*;

fn caller() -> Caller {
    Caller {
        header_session: None,
        transport_session: None,
    }
}

async fn seed(svc: &Arc<Service>, ready: &Arc<Ready>, attribute: &str, member: &str) {
    let a = crate::set_members::SetAddArgs::new("user", attribute, member);
    let out = crate::set_members::set_add(svc, ready, &caller(), "fixture".into(), a)
        .await
        .unwrap();
    assert_eq!(out["action"], "member_added", "{out}");
}

/// A vector in pgvector's text form: `cos` along e0, the rest along e`i`,
/// at the bank's dimension.
fn vector_text(dim: usize, i: usize, cos: f32) -> String {
    let mut v = vec![0.0_f32; dim];
    v[0] = cos;
    v[i] = (1.0 - cos * cos).max(0.0).sqrt();
    let parts: Vec<String> = v.iter().map(f32::to_string).collect();
    format!("[{}]", parts.join(","))
}

fn dim(ready: &Ready) -> usize {
    ready
        .cortex
        .snapshot()
        .retrievable_records()
        .find_map(|r| r.embedding.as_deref().map(<[f32]>::len))
        .expect("a written fact carries its embedding")
}

/// A stored memory the claims cite, so their traces have an entry.
async fn entry(ready: &Ready, text: &str) -> i64 {
    let v = vector_text(dim(ready), 1, 1.0);
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one(
            "INSERT INTO entries (band, text, embedding, ts, source) \
             VALUES ('flat', $1, $2::text::vector, 1000.0, 'user') RETURNING id",
            &[&text, &v],
        )
        .await
    })
    .await
    .unwrap()
    .get(0)
}

/// The fixture's dream settings with the members hint on: the literal
/// gate's exemption applies only then.
fn hint_on(svc: &Service) -> DreamConfig {
    let mut cfg = svc.runtime_config().dream.clone();
    cfg.known_members_window = 30;
    cfg
}

/// How many traces cite the stored memory `src`.
async fn traces_of(ready: &Ready, src: i64) -> i64 {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one(
            "SELECT count(*) FROM memory_traces WHERE entry_id = $1",
            &[&src],
        )
        .await
    })
    .await
    .unwrap()
    .get(0)
}

/// Whether the graph holds an entity node for `name`.
async fn has_entity(ready: &Ready, name: &str) -> bool {
    let canonical = crate::storage::graph::norm_name(name);
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_opt(
            "SELECT id FROM entities WHERE canonical = $1",
            &[&canonical],
        )
        .await
    })
    .await
    .unwrap()
    .is_some()
}

fn current(ready: &Ready, attribute: &str) -> Vec<String> {
    ready
        .cortex
        .snapshot()
        .members("user", attribute)
        .iter()
        .map(|r| r.value.clone())
        .collect()
}

/// An add that names a current member of its slot exactly is kept although
/// the batch lacks its digit; a remove of the same member, an add of a
/// member the slot does not hold, an add naming another slot's member, a
/// retired member or a scalar's value, and a plain claim, all stay gated.
/// The kept confirm writes no trace: a note that did not state the member
/// must not become the slot's evidence, or forgetting it would retire the
/// whole collection.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn only_an_add_of_a_current_member_passes_the_literal_gate() {
    let (svc, ready) = fixture_service().await;
    assert_eq!(svc.runtime_config().dream.literal_gate, "enforce");
    assert_eq!(svc.runtime_config().dream.literal_gate_scope, "batch");
    seed(&svc, &ready, "consoles", "Switch 2").await;
    seed(&svc, &ready, "phones", "Pixel 7").await;
    let removed = crate::set_members::set_remove(
        &svc,
        &ready,
        crate::set_members::SetRemoveArgs::new("user", "phones", "Pixel 7"),
    )
    .await
    .unwrap();
    assert_eq!(removed["action"], "member_removed", "{removed}");
    crate::fact_set::cortex_write(
        &svc,
        &ready,
        &caller(),
        "fixture".into(),
        CortexWriteArgs::new("user", "favourite console", "Switch 2"),
    )
    .await
    .unwrap();

    let caller = caller();
    let on = hint_on(&svc);
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.cfg = &on;
    // No digit anywhere: every digit-bearing value is uncited.
    let note = "I still play my Switch every weekend; sold my old Pixel.";
    let src = entry(&ready, note).await;
    pass.batch_text = note.into();
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    for c in [
        // Kept: the exact member, in another case and spacing.
        claim("user", "consoles", " switch 2 ", Some("add")),
        // Gated, each for its own reason.
        claim("user", "consoles", "Switch 2", Some("remove")),
        claim("user", "consoles", "Switch 3", Some("add")),
        claim("user", "consoles sold", "Switch 2", Some("add")),
        claim("user", "phones", "Pixel 7", Some("add")),
        claim("user", "favourite console", "Switch 2", Some("add")),
        claim("user", "favourite console", "Switch 2", None),
    ] {
        pass.claim(&c, Some(src), None, &known, &mut new_entities)
            .await
            .unwrap();
    }
    assert_eq!(
        pass.c.tally["member_confirmed"],
        json!(1),
        "{:?}",
        pass.c.tally
    );
    assert_eq!(pass.c.literal_flagged, 6);
    assert_eq!(pass.c.literal_dropped, 6);
    assert_eq!(pass.c.literal_exempt_confirmed, 1);
    assert_eq!(current(&ready, "consoles"), ["Switch 2"]);
    assert!(current(&ready, "phones").is_empty());
    assert!(current(&ready, "consoles sold").is_empty());
    assert!(svc.config.memory.traces_enabled);
    assert_eq!(pass.c.traces, 0);
    let traced: i64 = crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one(
            "SELECT count(*) FROM memory_traces WHERE entry_id = $1",
            &[&src],
        )
        .await
    })
    .await
    .unwrap()
    .get(0);
    assert_eq!(traced, 0, "the exempt confirm traced its uncited note");
}

/// The exemption's snapshot is read without the write lock, so a member
/// retired after it and before the add takes the lock must not come back:
/// the add only confirms, under the lock, and writes nothing when the
/// member is gone; the claim counts as the gate would have counted it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_member_retired_while_an_exempt_add_waits_is_not_restored() {
    let (svc, ready) = fixture_service().await;
    seed(&svc, &ready, "consoles", "Switch 2").await;
    let caller = caller();
    let on = hint_on(&svc);
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.cfg = &on;
    let note = "I still play my Switch every weekend.";
    let src = entry(&ready, note).await;
    pass.batch_text = note.into();
    // Another spelling of the member, so its embedding text is not cached
    // from the seed: the claim's one forward pass is set_add's, after the
    // gate let it through.
    let exempt = claim("user", "consoles", " SWITCH 2", Some("add"));
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    let rows = ready.cortex.snapshot().records.len();

    let held = ready.write.lock().await;
    let before = ready.embedder.forwards().unwrap();
    let (r, sv) = (&ready, &svc);
    let retire = async move {
        let embedded = tokio::time::timeout(Duration::from_secs(20), async {
            while r.embedder.forwards().unwrap() < before + 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        let removed = r
            .cortex
            .write(|c| c.remove_member("user", "consoles", "Switch 2", 2000.0, None, false));
        crate::fact_set::save_cortex(sv, r).await.unwrap();
        drop(held);
        (embedded, removed.action)
    };
    let (claimed, (embedded, removed)) = tokio::join!(
        pass.claim(&exempt, Some(src), None, &known, &mut new_entities),
        retire
    );
    claimed.unwrap();
    embedded.expect("the exempt add never reached set_add");
    assert_eq!(removed, "member_removed");
    assert!(
        current(&ready, "consoles").is_empty(),
        "the removed member came back"
    );
    // The removal retired the seeded row in place; the add wrote no row.
    let snap = ready.cortex.snapshot();
    assert_eq!(snap.records.len(), rows, "a member row was written");
    assert_eq!(pass.c.literal_flagged, 1);
    assert_eq!(pass.c.literal_dropped, 1);
    assert_eq!(pass.c.literal_exempt_confirmed, 0);
    assert!(
        !pass.c.tally.contains_key("member_added"),
        "{:?}",
        pass.c.tally
    );
    assert!(
        !pass.c.tally.contains_key("member_confirm_missed"),
        "{:?}",
        pass.c.tally
    );
    assert_eq!(pass.c.claims(), 0);
}

/// The exemption ships off with the hint: with `known_members_window` at 0
/// an uncited add of an exact current member is flagged and dropped, as
/// before the hint existed, and only a window above 0 lets it confirm,
/// counted as an exempt confirm.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_literal_gate_exemption_is_off_with_the_hint() {
    let (svc, ready) = fixture_service().await;
    assert_eq!(svc.runtime_config().dream.known_members_window, 0);
    seed(&svc, &ready, "consoles", "Switch 2").await;
    let caller = caller();
    let note = "I still play my Switch every weekend.";
    let src = entry(&ready, note).await;
    let exact = claim("user", "consoles", " switch 2 ", Some("add"));
    let known = HashSet::new();
    let mut new_entities = Vec::new();

    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut off = pass(&svc, &ready, &caller, run_id);
    off.batch_text = note.into();
    off.claim(&exact, Some(src), None, &known, &mut new_entities)
        .await
        .unwrap();
    assert_eq!(
        (off.c.literal_flagged, off.c.literal_dropped),
        (1, 1),
        "{:?}",
        off.c.tally
    );
    assert!(
        !off.c.tally.contains_key("member_confirmed"),
        "{:?}",
        off.c.tally
    );
    assert_eq!(off.c.literal_exempt_confirmed, 0);
    let mut m = Map::new();
    counters_tail(&mut m, &off.c, true);
    assert!(!m.contains_key("literal_exempt_confirmed"), "{m:?}");

    let on_cfg = hint_on(&svc);
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut on = pass(&svc, &ready, &caller, run_id);
    on.cfg = &on_cfg;
    on.batch_text = note.into();
    on.claim(&exact, Some(src), None, &known, &mut new_entities)
        .await
        .unwrap();
    assert_eq!((on.c.literal_flagged, on.c.literal_dropped), (0, 0));
    assert_eq!(on.c.tally["member_confirmed"], json!(1), "{:?}", on.c.tally);
    assert_eq!(on.c.literal_exempt_confirmed, 1);
    let mut m = Map::new();
    counters_tail(&mut m, &on.c, true);
    assert_eq!(m["literal_exempt_confirmed"], json!(1));
    assert_eq!(current(&ready, "consoles"), ["Switch 2"]);
}

/// Under `literal_gate = "log"` nothing is dropped, so nothing is exempt:
/// with the hint on, an uncited add of an exact member is an ordinary add,
/// flagged, confirmed and traced like any other.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn under_the_log_gate_an_exact_member_add_is_an_ordinary_add() {
    let (svc, ready) = fixture_service().await;
    seed(&svc, &ready, "consoles", "Switch 2").await;
    let caller = caller();
    let mut log = hint_on(&svc);
    log.literal_gate = "log".into();
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.cfg = &log;
    let note = "I still play my Switch every weekend.";
    let src = entry(&ready, note).await;
    pass.batch_text = note.into();
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    pass.claim(
        &claim("user", "consoles", " switch 2 ", Some("add")),
        Some(src),
        None,
        &known,
        &mut new_entities,
    )
    .await
    .unwrap();
    assert_eq!((pass.c.literal_flagged, pass.c.literal_dropped), (1, 0));
    assert_eq!(pass.c.literal_exempt_confirmed, 0);
    assert_eq!(
        pass.c.tally["member_confirmed"],
        json!(1),
        "{:?}",
        pass.c.tally
    );
    assert!(svc.config.memory.traces_enabled);
    assert_eq!(pass.c.traces, 1);
    assert_eq!(traces_of(&ready, src).await, 1);
}

/// With the hint on, a cited add is not exempt and keeps its trace: only
/// the exempt confirm skips one.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn with_the_hint_on_a_cited_add_still_traces() {
    let (svc, ready) = fixture_service().await;
    // Another slot's member, so the bank holds an embedding to size by.
    seed(&svc, &ready, "phones", "Pixel 8").await;
    let caller = caller();
    let on = hint_on(&svc);
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.cfg = &on;
    let note = "Bought a Switch 2 today.";
    let src = entry(&ready, note).await;
    pass.batch_text = note.into();
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    pass.claim(
        &claim("user", "consoles", "Switch 2", Some("add")),
        Some(src),
        None,
        &known,
        &mut new_entities,
    )
    .await
    .unwrap();
    assert_eq!(pass.c.tally["member_added"], json!(1), "{:?}", pass.c.tally);
    assert_eq!(pass.c.literal_exempt_confirmed, 0);
    assert_eq!(pass.c.traces, 1);
    assert_eq!(traces_of(&ready, src).await, 1);
}

/// An exempt confirm that hits mints no entity node either: the member is
/// written to the store alone, so its subject has no node, and the
/// confirm leaves it that way.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_exempt_confirm_that_hits_mints_no_entity() {
    let (svc, ready) = fixture_service().await;
    let subject = "Quillon Vantrel";
    // Another slot's member, so the bank holds an embedding to size by.
    seed(&svc, &ready, "phones", "Pixel 8").await;
    let embedding: std::sync::Arc<[f32]> = vec![0.0_f32; dim(&ready)].into();
    let added = ready.cortex.write(|c| {
        c.add_member(&crate::stores::cortex_members::MemberWrite {
            entity: subject,
            attribute: "consoles",
            member: "Switch 2",
            embedding: embedding.clone(),
            confidence: 0.7,
            now: 1000.0,
            hlc: (0, 0),
            writer_id: None,
            session_id: None,
            support: None,
            provenance: Vec::new(),
            source: Default::default(),
            dream: false,
            said_at: None,
            deliberate: false,
            confirm_only: false,
        })
    });
    assert_eq!(added.action, "member_added");
    crate::fact_set::save_cortex(&svc, &ready).await.unwrap();
    assert!(!has_entity(&ready, subject).await);

    let caller = caller();
    let on = hint_on(&svc);
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.cfg = &on;
    let note = "Quillon still plays the Switch.";
    let src = entry(&ready, note).await;
    pass.batch_text = note.into();
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    pass.claim(
        &claim(subject, "consoles", "switch 2", Some("add")),
        Some(src),
        None,
        &known,
        &mut new_entities,
    )
    .await
    .unwrap();
    assert_eq!(
        pass.c.tally["member_confirmed"],
        json!(1),
        "{:?}",
        pass.c.tally
    );
    assert_eq!(pass.c.literal_exempt_confirmed, 1);
    assert!(
        !has_entity(&ready, subject).await,
        "an exempt confirm minted the entity node"
    );
}

/// A confirm-only add that finds no current member equal to its value
/// writes nothing: no member row, and no entity node for a subject the bank
/// has not seen.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_missed_confirm_mints_no_entity() {
    let (svc, ready) = fixture_service().await;
    let rows = ready.cortex.snapshot().records.len();
    let mut a = crate::set_members::SetAddArgs::new("Quillon Vantrel", "consoles", "Switch 2");
    a.dream = true;
    a.confirm_only = true;
    let out = crate::set_members::set_add(&svc, &ready, &caller(), "fixture".into(), a)
        .await
        .unwrap();
    assert_eq!(
        out["action"],
        crate::stores::cortex_members::CONFIRM_MISSED,
        "{out}"
    );
    assert_eq!(ready.cortex.snapshot().records.len(), rows);
    let node = crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_opt(
            "SELECT id FROM entities WHERE canonical = $1",
            &[&crate::storage::graph::norm_name("Quillon Vantrel")],
        )
        .await
    })
    .await
    .unwrap();
    assert!(node.is_none(), "a missed confirm minted the entity node");
}

/// An add beside a current member whose words it contains is tallied
/// outside the action counts; an add with no such member, and a confirm,
/// are not, and `claims` counts each claim once.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_add_beside_a_contained_member_is_tallied() {
    let (svc, ready) = fixture_service().await;
    seed(&svc, &ready, "habits", "Visits parents").await;
    let caller = caller();
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    for c in [
        claim("user", "habits", "Visits parents weekly", Some("add")),
        claim("user", "habits", "Plays chess", Some("add")),
        claim("user", "habits", "Visits parents", Some("add")),
    ] {
        pass.claim(&c, None, None, &known, &mut new_entities)
            .await
            .unwrap();
    }
    assert_eq!(pass.c.tally["member_added"], json!(2));
    assert_eq!(pass.c.tally["member_confirmed"], json!(1));
    assert_eq!(pass.c.added_with_contained, 1);
    assert_eq!(pass.c.claims(), 3);
    let mut m = Map::new();
    counters_tail(&mut m, &pass.c, true);
    assert_eq!(m["member_added_with_contained"], json!(1));
    let mut none = Map::new();
    counters_tail(&mut none, &Counts::new(), true);
    assert!(
        !none.contains_key("member_added_with_contained"),
        "{none:?}"
    );
}

/// Members carry their own embedding back from the bank, so the hint ranks
/// them after a restart by those vectors, not by their text; a window of 0
/// selects nothing.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_hint_ranks_hydrated_members_by_their_own_embedding() {
    let (svc, ready) = fixture_service().await;
    for m in ["alpha bike", "middle bike", "zebra bike"] {
        seed(&svc, &ready, "bikes", m).await;
    }
    crate::fact_set::save_cortex(&svc, &ready).await.unwrap();
    let dim = dim(&ready);
    // Known vectors whose order to the query is the reverse of the text's,
    // whatever the offline embedder made of the members.
    for (value, cos) in [
        ("alpha bike", 0.2_f32),
        ("middle bike", 0.5),
        ("zebra bike", 0.9),
    ] {
        let v = vector_text(dim, 2, cos);
        let n = crate::txn::with_client(ready.storage.client(), |c| async move {
            c.execute(
                "UPDATE facts SET embedding = $1::text::vector \
                 WHERE kind = 'member' AND value = $2",
                &[&v, &value],
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(n, 1, "{value}");
    }
    let hydrated = crate::stores::cortex::hydrate(ready.storage.client(), dim)
        .await
        .unwrap();
    let members = hydrated.members("user", "bikes");
    assert_eq!(members.len(), 3);
    assert!(members.iter().all(|r| r.embedding.is_some()));
    assert!(members.iter().all(|r| r.slot_embedding.is_none()));
    let mut q = vec![0.0_f32; dim];
    q[0] = 1.0;
    let after = members_ranked(&hydrated, &q, 50);
    assert_eq!(after.len(), 1);
    assert_eq!(
        after[0].members,
        ["zebra bike", "middle bike", "alpha bike"],
        "{after:?}"
    );

    let texts = vec!["I ride my zebra bike to work.".to_string()];
    let (_, _, off) = hints(&ready, &texts, 0, 0).await;
    assert!(off.is_empty());
    let (_, facts, on) = hints(&ready, &texts, 0, 50).await;
    assert!(facts.is_empty());
    assert_eq!(on.len(), 1);
    assert_eq!(on[0].total, 3);
}
