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
    pass.batch_text = "I still play my Switch every weekend; sold my old Pixel.".into();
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
        pass.claim(&c, Some(1), None, &known, &mut new_entities)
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
/// them after a restart as before it; a window of 0 selects nothing.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_hint_ranks_hydrated_members_by_their_own_embedding() {
    let (svc, ready) = fixture_service().await;
    for m in ["alpha bike", "middle bike", "zebra bike"] {
        seed(&svc, &ready, "bikes", m).await;
    }
    crate::fact_set::save_cortex(&svc, &ready).await.unwrap();
    let live = ready.cortex.snapshot();
    let zebra: Vec<f32> = live
        .members("user", "bikes")
        .iter()
        .find(|r| r.value == "zebra bike")
        .and_then(|r| r.embedding.as_deref())
        .expect("a member carries its embedding")
        .to_vec();
    let hydrated = crate::stores::cortex::hydrate(ready.storage.client(), zebra.len())
        .await
        .unwrap();
    let members = hydrated.members("user", "bikes");
    assert_eq!(members.len(), 3);
    assert!(members.iter().all(|r| r.embedding.is_some()));
    assert!(members.iter().all(|r| r.slot_embedding.is_none()));
    let after = members_ranked(&hydrated, &zebra, 50);
    assert_eq!(after, members_ranked(&live, &zebra, 50));
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].members[0], "zebra bike", "{after:?}");

    let texts = vec!["I ride my zebra bike to work.".to_string()];
    let (_, _, off) = hints(&ready, &texts, 0, 0).await;
    assert!(off.is_empty());
    let (_, facts, on) = hints(&ready, &texts, 0, 50).await;
    assert!(facts.is_empty());
    assert_eq!(on.len(), 1);
    assert_eq!(on[0].total, 3);
}
