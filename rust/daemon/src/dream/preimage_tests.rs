//! The dream journals a claim's rollback pre-image from the slot as the
//! writer finds it under the write lock, so a forget that lands while the
//! claim waits for the lock is not journaled as the state it replaced.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use super::*;
use crate::config::{Config, DaemonEnv};
use crate::embed::Embedder;

const ENTITY: &str = "Preimage Fixture";
const ATTRIBUTE: &str = "owner";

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

pub(super) async fn fixture_service() -> (Arc<Service>, Arc<Ready>) {
    fixture_service_with(|_| {}).await
}

/// [`fixture_service`] with `tweak` applied to its configuration last.
pub(in crate::dream) async fn fixture_service_with(
    tweak: impl FnOnce(&mut Config),
) -> (Arc<Service>, Arc<Ready>) {
    let dsn = fixture_dsn();
    let model =
        PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
    let mut config = Config::default();
    config.embedding.model_name = "pseudolife-test/dream-preimage-fixture".into();
    // Pinned, though defaults: slot matching would take the write lock the
    // interleave test holds, and quarantine routing reads the slot early.
    config.memory.cortex.dream_slot_match_threshold = 0.0;
    config.dream.quarantine_low_trust = false;
    tweak(&mut config);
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
        principals,
    ));
    service.install(&board);
    let ready = service.ensure_init().await.unwrap();
    (service, ready)
}

pub(super) fn claim(entity: &str, attribute: &str, value: &str, op: Option<&str>) -> Claim {
    Claim {
        entity: entity.into(),
        attribute: attribute.into(),
        value: value.into(),
        confidence: 0.9,
        origin: "agent".into(),
        value_coerced: false,
        op: op.map(str::to_string),
        stance: None,
        quote: None,
        speaker: None,
        source: None,
    }
}

pub(super) fn pass<'a>(
    svc: &'a Arc<Service>,
    ready: &'a Arc<Ready>,
    caller: &'a Caller,
    run_id: i64,
) -> Pass<'a> {
    Pass {
        svc,
        ready,
        cfg: &Box::leak(Box::new(svc.runtime_config())).dream,
        caller,
        writer: "fixture",
        entries: Vec::new(),
        batch_text: String::new(),
        batch_has_date: false,
        run_id: Some(run_id),
        c: Counts::new(),
        constraint_idx: Vec::new(),
    }
}

/// One journal row: action, op ("" for a scalar), prev_kind, prev_value,
/// prev_status.
type JournalRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn journal_rows(ready: &Ready, run_id: i64) -> Vec<JournalRow> {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query(
            "SELECT action, COALESCE(op, ''), prev_kind, prev_value, prev_status \
             FROM dream_run_slots WHERE run_id = $1 ORDER BY seq",
            &[&run_id],
        )
        .await
    })
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
    .collect()
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_forget_while_a_claim_waits_for_the_lock_is_not_its_pre_image() {
    let (svc, ready) = fixture_service().await;
    let caller = Caller {
        header_session: None,
        transport_session: None,
    };
    crate::fact_set::cortex_write(
        &svc,
        &ready,
        &caller,
        "fixture".into(),
        CortexWriteArgs::new(ENTITY, ATTRIBUTE, "seeded"),
    )
    .await
    .unwrap();
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    let dreamed = claim(ENTITY, ATTRIBUTE, "dreamed", None);
    let known = HashSet::new();
    let mut new_entities = Vec::new();

    // The claim embeds its texts and then queues on the write lock the test
    // holds; the forget runs under that lock, so it lands after anything the
    // claim read before its embedding and before its write. The slot text is
    // cached from the seed write, so only the claim text costs a forward pass.
    let held = ready.write.lock().await;
    let before = ready.embedder.forwards().unwrap();
    let (r, s) = (&ready, &svc);
    let forget = async move {
        let embedded = tokio::time::timeout(Duration::from_secs(20), async {
            while r.embedder.forwards().unwrap() < before + 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        let removed = r.cortex.write(|c| c.forget(ENTITY, Some(ATTRIBUTE)));
        crate::fact_set::save_cortex(s, r).await.unwrap();
        drop(held);
        (embedded, removed)
    };
    let (claimed, (embedded, removed)) = tokio::join!(
        pass.claim(&dreamed, None, None, &known, &mut new_entities),
        forget
    );
    claimed.unwrap();
    embedded.expect("the claim never embedded its texts");
    assert_eq!(removed, 1, "the seeded fact was not forgotten");
    let journal = journal_rows(&ready, run_id).await;

    // The dreamed fact went into an empty slot, so the rollback retires it.
    finish_run_row(&ready, run_id, "committed", Some(0.0), 1, json!({}))
        .await
        .unwrap();
    let rolled = crate::dream::rollback::rollback(&svc, &ready, &caller, "fixture", None)
        .await
        .unwrap();
    assert!(
        ready.cortex.snapshot().lookup(ENTITY, ATTRIBUTE).is_none(),
        "the rollback left the dreamed fact in place: {rolled}; journal {journal:?}"
    );
    assert_eq!(
        journal,
        [("inserted".into(), String::new(), None, None, None)],
        "the journal holds the forgotten fact as the slot's pre-image"
    );
}

/// Every writer a claim reaches journals the slot it found: a scalar
/// supersede, a member add to a set and a member removal from it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn each_claim_writer_journals_the_slot_it_found() {
    let (svc, ready) = fixture_service().await;
    let caller = Caller {
        header_session: None,
        transport_session: None,
    };
    let mut seed = CortexWriteArgs::new(ENTITY, ATTRIBUTE, "seeded");
    seed.confidence = 0.5;
    crate::fact_set::cortex_write(&svc, &ready, &caller, "fixture".into(), seed)
        .await
        .unwrap();
    let member = crate::set_members::SetAddArgs::new(ENTITY, "members", "first");
    crate::set_members::set_add(&svc, &ready, &caller, "fixture".into(), member)
        .await
        .unwrap();
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    for c in [
        claim(ENTITY, ATTRIBUTE, "dreamed", None),
        claim(ENTITY, "members", "second", Some("add")),
        claim(ENTITY, "members", "first", Some("remove")),
    ] {
        pass.claim(&c, None, None, &known, &mut new_entities)
            .await
            .unwrap();
    }
    // "second" is a different text from "first", so it is added beside it
    // (only the same text confirms a member, #2285); no member held its
    // value before the run, so its preimage is empty.
    let some = |s: &str| Some(s.to_string());
    let rows: Vec<_> = journal_rows(&ready, run_id)
        .await
        .into_iter()
        .map(|(_, op, kind, value, status)| (op, kind, value, status))
        .collect();
    assert_eq!(
        rows,
        [
            (
                String::new(),
                some("scalar"),
                some("seeded"),
                some("current")
            ),
            ("add".into(), some("set"), None, None),
            ("remove".into(), some("set"), some("first"), some("current")),
        ]
    );
}

/// The current values of a slot in PostgreSQL, sorted: what the forget's SQL
/// half left current, beside the resident cortex.
async fn pg_current(ready: &Ready, entity: &str, attribute: &str) -> Vec<String> {
    let (e, a) = (
        crate::stores::cortex::norm_key(entity),
        crate::stores::cortex::norm_key(attribute),
    );
    let mut values: Vec<String> = crate::txn::with_client(ready.storage.client(), |c| {
        let (e, a) = (&e, &a);
        async move {
            c.query(
                "SELECT value FROM facts WHERE entity_norm = $1 AND attribute_norm = $2 \
                 AND status = 'current'",
                &[e, a],
            )
            .await
        }
    })
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect();
    values.sort();
    values
}

/// Stores `note` and returns its entry id.
async fn store_note(svc: &Arc<Service>, ready: &Arc<Ready>, caller: &Caller, note: &str) -> i64 {
    let mut args = Map::new();
    args.insert("text".into(), json!(note));
    crate::store::memory_store(svc, ready, &svc.config.memory, caller, "fixture", &args)
        .await
        .unwrap();
    let bank = ready.bank.read().expect("bank lock");
    bank.entries
        .iter()
        .find(|e| e.text == note)
        .map(|e| e.id)
        .expect("the note was stored")
}

/// Forgetting the one note a dream traced to a list retires only what that
/// note supplied: members added by hand, which no note supplied, stay
/// current.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn forgetting_a_traced_note_keeps_the_members_it_never_supplied() {
    let (svc, ready) = fixture_service().await;
    let caller = Caller {
        header_session: None,
        transport_session: None,
    };
    assert!(svc.config.memory.traces_enabled);
    for m in ["Catan", "Azul"] {
        // `memory_set_add`, as its MCP binding passes it: a hand write.
        let mut a = crate::set_members::SetAddArgs::new("user", "board games", m);
        a.source = crate::stores::sources::Source::Hand;
        let out = crate::set_members::set_add(&svc, &ready, &caller, "fixture".into(), a)
            .await
            .unwrap();
        assert_eq!(out["action"], "member_added", "{out}");
    }
    let note = "Bought Wingspan at the weekend and played it twice.";
    let mut args = Map::new();
    args.insert("text".into(), json!(note));
    crate::store::memory_store(&svc, &ready, &svc.config.memory, &caller, "fixture", &args)
        .await
        .unwrap();
    let src = {
        let bank = ready.bank.read().expect("bank lock");
        bank.entries
            .iter()
            .find(|e| e.text == note)
            .map(|e| e.id)
            .expect("the note was stored")
    };
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.batch_text = note.into();
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    pass.claim(
        &claim("user", "board games", "Wingspan", Some("add")),
        Some(src),
        None,
        &known,
        &mut new_entities,
    )
    .await
    .unwrap();
    assert_eq!(pass.c.traces, 1, "the dream traced the note to the list");

    let mut forget = Map::new();
    forget.insert("text".into(), json!(note));
    let out = crate::forget_tools::delete(&svc, &ready, &forget)
        .await
        .unwrap();
    let current: Vec<String> = ready
        .cortex
        .snapshot()
        .members("user", "board games")
        .iter()
        .map(|r| r.value.clone())
        .collect();
    let stored = pg_current(&ready, "user", "board games").await;
    for kept in ["Catan", "Azul"] {
        assert!(
            current.iter().any(|v| v == kept) && stored.iter().any(|v| v == kept),
            "forgetting the Wingspan note retired {kept}, which it never supplied: \
             current {current:?}; PostgreSQL current {stored:?}; delete answered {out}"
        );
    }
}

/// The near-miss partner: a list whose members the dream wrote, all from
/// the one forgotten note, is left with none of them current, as
/// `memory_forget` promises for facts the forget leaves unsupported.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn forgetting_the_only_source_of_dreamed_members_retires_them() {
    let (svc, ready) = fixture_service().await;
    let caller = Caller {
        header_session: None,
        transport_session: None,
    };
    let note = "Bought Wingspan and Gloomhaven at the weekend.";
    let src = store_note(&svc, &ready, &caller, note).await;
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.batch_text = note.into();
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    for m in ["Wingspan", "Gloomhaven"] {
        pass.claim(
            &claim("user", "board games", m, Some("add")),
            Some(src),
            None,
            &known,
            &mut new_entities,
        )
        .await
        .unwrap();
    }
    assert_eq!(pass.c.traces, 1, "the dream traced the note to the list");
    let before = pg_current(&ready, "user", "board games").await;
    assert_eq!(
        before,
        ["Gloomhaven", "Wingspan"],
        "the dream wrote both members"
    );

    let mut forget = Map::new();
    forget.insert("text".into(), json!(note));
    let out = crate::forget_tools::delete(&svc, &ready, &forget)
        .await
        .unwrap();
    let current: Vec<String> = ready
        .cortex
        .snapshot()
        .members("user", "board games")
        .iter()
        .map(|r| r.value.clone())
        .collect();
    let stored = pg_current(&ready, "user", "board games").await;
    assert!(
        current.is_empty() && stored.is_empty(),
        "members only the forgotten note supplied stayed current: resident {current:?}, \
         PostgreSQL {stored:?}; delete answered {out}"
    );
}

/// A scalar slot the dream traced to a note, then rewritten by hand: the
/// hand-written value is no note's, so forgetting the old note keeps it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn forgetting_a_traced_note_keeps_a_scalar_rewritten_by_hand() {
    let (svc, ready) = fixture_service().await;
    let caller = Caller {
        header_session: None,
        transport_session: None,
    };
    let note = "My favourite game these days is Wingspan.";
    let src = store_note(&svc, &ready, &caller, note).await;
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.batch_text = note.into();
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    pass.claim(
        &claim("user", "favourite game", "Wingspan", None),
        Some(src),
        None,
        &known,
        &mut new_entities,
    )
    .await
    .unwrap();
    assert_eq!(pass.c.traces, 1, "the dream traced the note to the slot");

    // `memory_fact_set(origin="user", confidence=0.95)`: the user's own
    // tier, more confident than the dreamed value, replaces it (at the
    // default 0.7 it would only contend with the dreamed 0.9).
    let mut hand = CortexWriteArgs::new("user", "favourite game", "Azul");
    hand.support = Some("user".into());
    hand.confidence = 0.95;
    hand.source = crate::stores::sources::Source::Hand;
    let wrote = crate::fact_set::cortex_write(&svc, &ready, &caller, "fixture".into(), hand)
        .await
        .unwrap();
    assert_eq!(
        pg_current(&ready, "user", "favourite game").await,
        ["Azul"],
        "the hand write replaced the dreamed value: {wrote}"
    );

    let mut forget = Map::new();
    forget.insert("text".into(), json!(note));
    let out = crate::forget_tools::delete(&svc, &ready, &forget)
        .await
        .unwrap();
    let current = ready
        .cortex
        .snapshot()
        .lookup("user", "favourite game")
        .map(|r| r.value.clone());
    let stored = pg_current(&ready, "user", "favourite game").await;
    assert_eq!(
        (current.as_deref(), stored.as_slice()),
        (Some("Azul"), ["Azul".to_string()].as_slice()),
        "forgetting the Wingspan note retired the hand-written value: delete answered {out}"
    );
    // The hand supersede started a fresh source set: the hand mark alone,
    // nothing inherited from the dreamed value it replaced.
    let snap = ready.cortex.snapshot();
    let azul = snap.lookup("user", "favourite game").unwrap();
    assert_eq!(
        crate::stores::sources::attribution(&azul.provenance),
        crate::stores::sources::Attribution::Known {
            entries: Default::default(),
            hand: true
        },
        "{:?}",
        azul.provenance
    );
}

#[path = "forget_source_tests.rs"]
mod forget_sources;

#[path = "rollback_recorded_tests.rs"]
mod rollback_recorded;

#[path = "storable_claim_tests.rs"]
mod storable_claims;
