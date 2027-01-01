//! Check what a second reader can still see after a correction or deletion.
use super::*;
use crate::store::gate_tests::{Who, call, count, execute, try_call};

async fn write(app: &crate::http::App, attr: &str, value: &str) {
    let args = json!({"entity":"Straße","attribute":attr,"value":value,"origin":"user"});
    let out = call(app, "memory_fact_set", args).await;
    assert!(
        matches!(out["action"].as_str(), Some("inserted" | "superseded")),
        "{out}"
    );
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn fact_forget_erases_matching_corrections_including_identical_signals() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    for (attr, old, new) in [
        ("site", "east: red", "blue"),
        ("site: east", "red", "blue"),
        ("site: west", "red", "blue"),
    ] {
        write(&app, attr, old).await;
        write(&app, attr, new).await;
    }
    execute(&ready, "UPDATE outcome_signals SET consumed_at=created_at WHERE id=(SELECT min(id) FROM outcome_signals)").await;
    let args = json!({"task":"Straße","about":"Straße","outcome":"correction","detail":"site: east: red → blue"});
    assert_eq!(call(&app, "memory_outcome", args).await["recorded"], true);
    assert_eq!(
        count(&ready, "SELECT count(*) FROM outcome_signals").await,
        4
    );
    let out = post(
        &svc,
        "/api/facts/forget",
        json!({"entity":"STRASSE","attribute":"SITE"}),
    )
    .await;
    assert_eq!(out["removed"], 2);
    assert_eq!(
        count(&ready, "SELECT count(*) FROM outcome_signals").await,
        1
    );
    assert_eq!(
        count(
            &ready,
            "SELECT count(*) FROM outcome_signals WHERE detail='site: west: red → blue'"
        )
        .await,
        1
    );
    assert_eq!(out["signals_deleted_count"], 3);
    assert_eq!(ready.cortex.snapshot().supersession_log.len(), 2);
    assert_eq!(
        count(&ready, "SELECT count(*) FROM facts WHERE status='current'").await,
        2
    );
    write(&app, "site", "green").await;
    write(&app, "site", "orange").await;
    assert_eq!(count(&ready, "SELECT count(*) FROM meta WHERE key='cortex_supersession_log' AND value::text LIKE '%east: red%'").await, 0);
    let out = call(
        &app,
        "memory_forget",
        json!({"scope":"fact","entity":"Straße"}),
    )
    .await;
    assert_eq!(out["signals_deleted_count"], 2);
    assert_eq!(
        count(&ready, "SELECT count(*) FROM outcome_signals").await,
        0
    );
    assert!(ready.cortex.snapshot().supersession_log.is_empty());
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_reused_slot_has_no_old_evidence_but_the_dream_remembers_the_read() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    let note = "The office is in Perth.";
    let id = store_note(&svc, &ready, &caller(), note).await;
    let claims = [
        scalar("office", "Perth", 0.9),
        scalar("region", "West", 0.9),
    ];
    dream(&svc, &ready, note, id, &claims).await;
    assert_eq!(count(&ready, "SELECT count(*) FROM memory_traces").await, 2);
    let args = json!({"scope":"fact","entity":"user","attribute":"office"});
    assert_eq!(call(&app, "memory_forget", args).await["removed"], 1);
    assert_eq!(count(&ready, "SELECT count(*) FROM memory_traces").await, 1);
    assert_eq!(
        count(
            &ready,
            "SELECT count(*) FROM dream_run_slots WHERE new_value='Perth'"
        )
        .await,
        0
    );
    dream(&svc, &ready, note, id, &claims).await;
    assert!(resident(&ready, "user", "office").is_empty());
    let args = json!({"entity":"user","attribute":"office","value":"Adelaide","origin":"user"});
    assert_eq!(
        call(&app, "memory_fact_set", args).await["action"],
        "inserted"
    );
    let back = call(&app, "memory_get", json!({"entry_id":id})).await;
    assert!(!back["consolidated_into"].to_string().contains("Adelaide"));
    let args = json!({"entry_id":id,"new_text":"We no longer have an office."});
    assert_eq!(
        call(&app, "memory_supersede", args).await["superseded_count"],
        1
    );
    for (attr, warned) in [("office", false), ("region", true)] {
        let args = json!({"entity":"user","attribute":attr,"verbose":true});
        let out = call(&app, "memory_fact_get", args).await;
        assert_eq!(out["record"]["re_verify"] == true, warned, "{out}");
    }
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_refused_signal_delete_keeps_the_fact_and_log() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    write(&app, "team", "blue").await;
    write(&app, "team", "red").await;
    execute(&ready, "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'blocked'; END $$; CREATE TRIGGER refuse BEFORE DELETE ON outcome_signals FOR EACH ROW EXECUTE FUNCTION refuse()").await;
    let args = json!({"scope":"fact","entity":"Straße"});
    assert!(
        try_call(&app, "memory_forget", args.clone(), Who::default())
            .await
            .is_err()
    );
    assert_eq!(ready.cortex.snapshot().records.len(), 2);
    assert_eq!(ready.cortex.snapshot().supersession_log.len(), 1);
    assert_eq!(count(&ready, "SELECT count(*) FROM facts").await, 2);
    execute(&ready, "DROP TRIGGER refuse ON outcome_signals").await;
    assert_eq!(call(&app, "memory_forget", args).await["removed"], 2);
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_trace_waiting_to_be_written_cannot_attach_to_a_reused_slot() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    let note = "The office is in Perth.";
    let id = store_note(&svc, &ready, &caller(), note).await;
    let claims = [scalar("office", "Perth", 0.9)];
    let (reached, go) = crate::dream::rollback::gap::install("trace-write");
    tokio::join!(dream(&svc, &ready, note, id, &claims), async {
        reached.notified().await;
        // The trace is about to be written. Forget must still be excluded.
        assert!(ready.dream_run.claim_journal.try_lock().is_err());
        go.notify_one();
        let args = json!({"scope":"fact","entity":"user","attribute":"office"});
        let out = call(&app, "memory_forget", args).await;
        assert_eq!(out["removed"], 1);
        assert_eq!(out["traces_deleted_count"], 1);
        let args = json!({"entity":"user","attribute":"office","value":"Adelaide","origin":"user"});
        assert_eq!(
            call(&app, "memory_fact_set", args).await["action"],
            "inserted"
        );
    });
    assert_eq!(count(&ready, "SELECT count(*) FROM memory_traces").await, 0);
    assert!(has_trace(&ready, "user", "office", id, true).await.unwrap());
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forgetting_a_list_blocks_replay_without_losing_a_second_member() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    let note = "I play Catan and Wingspan.";
    let id = store_note(&svc, &ready, &caller(), note).await;
    let claims = [add("games", "Catan"), add("games", "Wingspan")];
    dream(&svc, &ready, note, id, &claims).await;
    let args = json!({"scope":"fact","entity":"user","attribute":"games"});
    assert_eq!(call(&app, "memory_forget", args).await["removed"], 2);
    dream(&svc, &ready, note, id, &claims).await;
    assert!(resident(&ready, "user", "games").is_empty());
    assert_eq!(count(&ready, "SELECT count(*) FROM memory_traces").await, 0);
    let next = store_note(&svc, &ready, &caller(), "I play Azul.").await;
    dream(&svc, &ready, "I play Azul.", next, &[add("games", "Azul")]).await;
    assert_eq!(resident(&ready, "user", "games").len(), 1);
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn an_undo_cannot_apply_a_forgotten_journal_to_a_new_value() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    let note = "The office is in Perth.";
    let id = store_note(&svc, &ready, &caller(), note).await;
    dream(&svc, &ready, note, id, &[scalar("office", "Perth", 0.9)]).await;
    let (reached, go) = crate::dream::rollback::gap::install("rollback-read");
    let (rolled, ()) = tokio::join!(roll_back(&svc, &ready), async {
        reached.notified().await;
        let args = json!({"scope":"fact","entity":"user","attribute":"office"});
        assert_eq!(call(&app, "memory_forget", args).await["removed"], 1);
        let args = json!({"entity":"user","attribute":"office","value":"Perth","origin":"user"});
        assert_eq!(
            call(&app, "memory_fact_set", args).await["action"],
            "inserted"
        );
        go.notify_one();
    });
    assert_eq!(outcomes(&rolled), ["skipped:deleted_later"], "{rolled}");
    assert_eq!(resident(&ready, "user", "office").len(), 1);
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn the_journal_uses_the_same_slot_name_as_undo_after_an_upgrade() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    let note = "The first unit is red and the second is blue.";
    let id = store_note(&svc, &ready, &caller(), note).await;
    // Python folded the micro sign and Greek mu together. Undo today
    // distinguishes them by the original spelling in the journal.
    let claims = [scalar("µ", "red", 0.9), scalar("μ", "blue", 0.9)];
    dream(&svc, &ready, note, id, &claims).await;
    // Leave just the journal link for Greek mu, as after a stop before tracing.
    execute(
        &ready,
        "UPDATE dream_run_slots SET attribute_norm='μ'; \
         UPDATE dream_runs SET status='running'; \
         DELETE FROM memory_traces WHERE attribute_norm='μ'",
    )
    .await;
    let args = json!({"scope":"fact","entity":"user","attribute":"μ"});
    assert_eq!(call(&app, "memory_forget", args).await["removed"], 1);
    assert!(!has_trace(&ready, "user", "μ", id, true).await.unwrap());
    assert!(has_trace(&ready, "user", "µ", id, true).await.unwrap());
    assert_eq!(
        count(&ready, "SELECT count(*) FROM dream_run_slots").await,
        1
    );
    assert_eq!(
        count(
            &ready,
            "SELECT count(*) FROM dream_run_slots WHERE new_value='red'"
        )
        .await,
        1
    );
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn only_surviving_facts_block_reinstating_a_corrected_source() {
    use crate::store::gate_tests::try_call_as;
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    let note = "The office is in Perth.";
    let id = store_note(&svc, &ready, &caller(), note).await;
    dream(&svc, &ready, note, id, &[scalar("office", "Perth", 0.9)]).await;
    let new = "There is no office.";
    let args = json!({"entry_id":id,"new_text":new});
    assert_eq!(
        call(&app, "memory_supersede", args).await["superseded_count"],
        1
    );
    let row = ready
        .storage
        .client()
        .query_one(
            "SELECT source, superseded_at FROM entries WHERE id=$1",
            &[&id],
        )
        .await
        .unwrap();
    let sha = |v: &str| hex::encode(<sha2::Sha256 as sha2::Digest>::digest(v.as_bytes()));
    let args = json!({
        "entry_id":id, "operation_id":uuid::Uuid::new_v4().to_string(),
        "expected_text_sha256":sha(note), "expected_source_sha256":sha(row.get(0)),
        "expected_superseded_at":row.get::<_, f64>(1),
        "expected_superseded_by_text_sha256":sha(new),
        "evidence_packet_sha256":sha("evidence"), "reviewer_ids":["reviewer"],
        "reason":"Recheck the original source"
    });
    let forget = json!({"scope":"fact","entity":"user","attribute":"office"});
    assert_eq!(call(&app, "memory_forget", forget).await["removed"], 1);
    let out = try_call_as("reviewer", &app, "memory_reinstate", args, Who::default())
        .await
        .unwrap();
    assert_eq!(out["action"], "reinstated", "{out}");
}

async fn keep_other_facts(merged: bool) {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    for (entity, value) in [("Oak", "ash"), ("Weiss", "cedar"), ("Weiss", "birch")] {
        let args = json!({"entity":entity,"attribute":"desk","value":value,"origin":"user"});
        let out = call(&app, "memory_fact_set", args).await;
        assert!(
            matches!(out["action"].as_str(), Some("inserted" | "superseded")),
            "{out}"
        );
    }
    if merged {
        use crate::storage::graph::ensure_entity;
        // The graph keeps the side with more evidence.
        for attribute in ["city", "country", "region"] {
            let args =
                json!({"entity":"Maple","attribute":attribute,"value":"north","origin":"user"});
            assert_eq!(
                call(&app, "memory_fact_set", args).await["action"],
                "inserted"
            );
        }
        let db = ready.storage.client();
        let from = ensure_entity(db, "weiss", None, None).await.unwrap();
        let into = ensure_entity(db, "maple", None, None).await.unwrap();
        let id: i64 = db.query_one(
            "INSERT INTO entity_proposals (kind, entity_id, into_id, score, reason, created_at) \
             VALUES ('merge', $1, $2, 0.9, 'fixture', 1) RETURNING id",
            &[&from, &into],
        ).await.unwrap().get(0);
        let args = json!({"action":"accept_merge","proposal_id":id});
        let out = call(&app, "memory_graph_review", args).await;
        assert_eq!(out["accepted"], true, "{out}");
        assert_eq!(out["into"], "Maple", "{out}");
    }
    let args = json!({"entity":"Oak","alias":"Weiß"});
    let out = call(&app, "memory_alias", args).await;
    assert!(
        out["aliases"].as_array().unwrap().contains(&json!("weiß")),
        "{out}"
    );
    let out = if merged {
        post(&svc, "/api/facts/forget", json!({"entity":"Oak"})).await
    } else {
        call(
            &app,
            "memory_forget",
            json!({"scope":"fact","entity":"Oak"}),
        )
        .await
    };
    assert_eq!(out["removed"], 1, "{out}");
    let rows = "SELECT count(*) FROM facts WHERE entity_norm='weiss'";
    assert_eq!(count(&ready, rows).await, 2);
    assert_eq!(
        count(
            &ready,
            "SELECT count(*) FROM outcome_signals WHERE about='Weiss'"
        )
        .await,
        1
    );
    let args = json!({"entity":"Weiss","attribute":"desk"});
    assert_eq!(
        call(&app, "memory_fact_get", args).await["record"]["value"],
        "birch"
    );
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forgetting_oak_keeps_another_entitys_records() {
    keep_other_facts(false).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forgetting_oak_keeps_maples_records() {
    keep_other_facts(true).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn an_uncited_confirmation_does_not_block_a_later_add_after_forget() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    set_add(&svc, &ready, "consoles", "Switch 2", Source::Hand).await;
    let who = caller();
    let note = "I play on PlayStation 5.";
    let id = store_note(&svc, &ready, &who, note).await;
    let run = start_run(&ready, 0.0, 1, "fixture").await.unwrap();
    let mut cfg = svc.runtime_config().dream.clone();
    cfg.known_members_window = 30;
    let mut pass = pass(&svc, &ready, &who, run);
    pass.cfg = &cfg;
    pass.batch_text = note.into();
    let known_entities = HashSet::new();
    let mut entities = Vec::new();
    pass.claim(
        &add("consoles", "Switch 2").0,
        Some(id),
        None,
        &known_entities,
        &mut entities,
    )
    .await
    .unwrap();
    assert_eq!(pass.c.literal_exempt_confirmed, 1);
    assert_eq!(count(&ready, "SELECT count(*) FROM memory_traces").await, 0);
    assert_eq!(
        count(&ready, "SELECT count(*) FROM dream_run_slots").await,
        1
    );
    let args = json!({"scope":"fact","entity":"user","attribute":"consoles"});
    let out = call(&app, "memory_forget", args).await;
    assert_eq!(out["journal_entries_deleted_count"], 1);
    assert!(out.get("traces_deleted_count").is_none());
    pass.claim(
        &add("consoles", "PlayStation 5").0,
        Some(id),
        None,
        &known_entities,
        &mut entities,
    )
    .await
    .unwrap();
    assert_eq!(
        stored(&ready, "user", "consoles").await,
        [live("PlayStation 5", "current", known(&[id], false))]
    );
}
