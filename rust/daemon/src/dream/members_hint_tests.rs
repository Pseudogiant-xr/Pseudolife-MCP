//! The members hint's live changes through a whole claim pass (#2352 step
//! 3): the literal gate's exemption for an add that names a current member
//! exactly (and for nothing else), the dream's tally of adds beside a close
//! member, and the hint's ranking after a daemon restart.

use std::collections::HashSet;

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
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn only_an_add_of_a_current_member_passes_the_literal_gate() {
    let (svc, ready) = fixture_service().await;
    assert_eq!(svc.config.dream.literal_gate, "enforce");
    assert_eq!(svc.config.dream.literal_gate_scope, "batch");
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
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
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
    assert_eq!(current(&ready, "consoles"), ["Switch 2"]);
    assert!(current(&ready, "phones").is_empty());
    assert!(current(&ready, "consoles sold").is_empty());
}

/// An add beside a current member whose words it contains is tallied
/// outside the action counts; an add with no such member, and a confirm,
/// are not, and `claims` counts each claim once.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_add_beside_a_close_member_is_tallied() {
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
    assert_eq!(pass.c.added_with_close, 1);
    assert_eq!(pass.c.claims(), 3);
    let mut m = Map::new();
    counters_tail(&mut m, &pass.c, true);
    assert_eq!(m["member_added_with_close"], json!(1));
    let mut none = Map::new();
    counters_tail(&mut none, &Counts::new(), true);
    assert!(!none.contains_key("member_added_with_close"), "{none:?}");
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
