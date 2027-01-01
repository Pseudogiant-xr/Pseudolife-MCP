//! Forget through both public paths. Inspect the saved rows before any undo.
use super::*;
use crate::store::gate_tests::{Fixture, Who, count, execute, open, try_call};

async fn erase(svc: &Arc<Service>, note: &str) {
    let out = mcp(svc, "memory_forget", json!({"scope":"memory","text":note})).await;
    assert_eq!(out["deleted_count"], 1, "{out}");
}

pub(super) async fn values(ready: &Ready, attr: &str) -> Value {
    let attr = attr.to_owned();
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one(
            "SELECT jsonb_agg(jsonb_build_array(prev_value, new_value) ORDER BY id) \
             FROM dream_run_slots WHERE attribute=$1",
            &[&attr],
        )
        .await
    })
    .await
    .unwrap()
    .get(0)
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_clears_both_sides_and_undo_keeps_the_earlier_sources() {
    let f = open(
        "journal",
        "memory:\n  cortex:\n    dream_slot_match_threshold: 0.0\n",
    )
    .await;
    let (svc, ready) = (&f.svc, &f.ready);
    fact_set(svc, ready, "team", "billing", "agent", 0.5).await;
    let first = "Our office opened in Sydney.";
    let middle = "Payments moved to Perth.";
    let last = "Shipping moved to Adelaide.";
    let a = store_note(svc, ready, &caller(), first).await;
    let b = store_note(svc, ready, &caller(), middle).await;
    let c = store_note(svc, ready, &caller(), last).await;
    dream(svc, ready, first, a, &[scalar("office", "Sydney", 0.5)]).await;
    dream(
        svc,
        ready,
        middle,
        b,
        &[
            scalar("office", "Perth", 0.8),
            scalar("team", "payments", 0.8),
        ],
    )
    .await;
    dream(
        svc,
        ready,
        last,
        c,
        &[
            scalar("office", "Adelaide", 0.99),
            scalar("team", "shipping", 0.99),
        ],
    )
    .await;
    assert_eq!(
        values(ready, "office").await,
        json!([[null, "Sydney"], ["Sydney", "Perth"], ["Perth", "Adelaide"]])
    );
    erase(svc, middle).await;
    let f = f.reopen().await;
    let (svc, ready) = (&f.svc, &f.ready);
    assert_eq!(
        values(ready, "office").await,
        json!([[null, "Sydney"], ["Sydney", null], [null, "Adelaide"]])
    );
    assert_eq!(
        values(ready, "team").await,
        json!([["billing", null], [null, "shipping"]])
    );
    let undone = roll_back(svc, ready).await;
    assert_eq!(undone["partial"], 2, "{undone}");
    assert!(!undone.to_string().contains("Perth"));
    let earlier = roll_back(svc, ready).await;
    assert_eq!(earlier["reverted"], 2, "{earlier}");
    assert_eq!(
        stored(ready, "user", "team").await,
        [live("billing", "current", hand())]
    );
    assert_eq!(
        resident(ready, "user", "office"),
        [live("Sydney", "current", known(&[a], false))]
    );
    let out = post(svc, "/api/delete", json!({"text":first})).await;
    assert_eq!(out["deleted_count"], 1);
    assert_eq!(
        values(ready, "office").await,
        json!([[null, null], [null, null], [null, "Adelaide"]])
    );
    assert!(resident(ready, "user", "office").is_empty());
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn confirmations_survive_until_the_last_source_goes() {
    let (svc, ready) = fixture_service().await;
    let notes = [
        "We live in Perth.",
        "Our house is in Perth.",
        "Our home is still in Perth.",
    ];
    for text in notes {
        let id = store_note(&svc, &ready, &caller(), text).await;
        dream(&svc, &ready, text, id, &[scalar("city", "Perth", 0.8)]).await;
    }
    let all = json!([[null, "Perth"], ["Perth", "Perth"], ["Perth", "Perth"]]);
    for text in &notes[..2] {
        erase(&svc, text).await;
        assert_eq!(values(&ready, "city").await, all);
    }
    let out = post(&svc, "/api/delete", json!({"text":notes[2]})).await;
    assert_eq!(out["deleted_count"], 1);
    assert_eq!(
        values(&ready, "city").await,
        json!([[null, null], [null, null], [null, null]])
    );
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_refused_scrub_or_delete_rolls_back_the_other() {
    let (svc, ready) = fixture_service().await;
    let text = "We live in Perth.";
    let id = store_note(&svc, &ready, &caller(), text).await;
    dream(&svc, &ready, text, id, &[scalar("city", "Perth", 0.8)]).await;
    execute(
        &ready,
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ \
      BEGIN RAISE EXCEPTION 'blocked'; END $$; CREATE TRIGGER refuse BEFORE DELETE ON entries \
      FOR EACH ROW EXECUTE FUNCTION refuse()",
    )
    .await;
    let app = test_app(&svc);
    for attempt in 0..2 {
        let args = json!({"scope":"memory","text":text});
        assert!(
            try_call(&app, "memory_forget", args, Who::default())
                .await
                .is_err()
        );
        assert_eq!(values(&ready, "city").await, json!([[null, "Perth"]]));
        assert_eq!(count(&ready, "SELECT count(*) FROM entries").await, 1);
        assert_eq!(
            resident(&ready, "user", "city"),
            [live("Perth", "current", known(&[id], false))]
        );
        if attempt == 0 {
            execute(&ready,"DROP TRIGGER refuse ON entries; CREATE TRIGGER refuse BEFORE UPDATE ON dream_run_slots FOR EACH ROW EXECUTE FUNCTION refuse()").await;
        }
    }
    execute(&ready, "DROP TRIGGER refuse ON dream_run_slots").await;
    erase(&svc, text).await;
    assert_eq!(values(&ready, "city").await, json!([[null, null]]));
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_trace_alone_finds_the_slot_after_an_upgrade() {
    let (svc, ready) = fixture_service().await;
    let a = "Red sample on the desk.";
    let b = "Blue sample at home.";
    for (text, attr, value) in [(a, "µ", "red"), (b, "μ", "blue")] {
        let id = store_note(&svc, &ready, &caller(), text).await;
        dream(&svc, &ready, text, id, &[scalar(attr, value, 0.8)]).await;
    }
    as_written_before_the_fix(&svc, &ready).await;
    execute(
        &ready,
        "UPDATE dream_run_slots SET src_entry_id=NULL, attribute_norm='μ'",
    )
    .await;
    erase(&svc, a).await;
    assert_eq!(values(&ready, "μ").await, json!([[null, "blue"]]));
    assert_eq!(values(&ready, "µ").await, json!([[null, null]]));
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn no_trace_is_needed_to_clear_a_claim_or_an_echo() {
    let (svc, ready) = fixture_service_with(|c| c.memory.traces_enabled = false).await;
    let text = "The deploy pipeline runs nightly in Perth.";
    let full = "the deploy pipeline runs nightly on the bench box";
    let short = "deploy pipeline runs nightly";
    fact_set(&svc, &ready, "schedule", full, "agent", 0.8).await;
    let id = store_note(&svc, &ready, &caller(), text).await;
    dream(
        &svc,
        &ready,
        text,
        id,
        &[scalar("city", "Perth", 0.8), scalar("schedule", short, 0.8)],
    )
    .await;
    assert_eq!(values(&ready, "schedule").await, json!([[full, short]]));
    erase(&svc, text).await;
    assert_eq!(values(&ready, "schedule").await, json!([[full, null]]));
    assert_eq!(values(&ready, "city").await, json!([[null, null]]));
    assert_eq!(
        resident(&ready, "user", "city"),
        [live("Perth", "current", Attribution::Unknown)]
    );
}

async fn unsourced(lost: bool) {
    let (svc, ready) = fixture_service().await;
    let who = caller();
    let text = "Perth opened the fair on 2026-10-04.";
    let a = store_note(&svc, &ready, &who, text).await;
    let b = store_note(&svc, &ready, &who, "Azul joined the games.").await;
    let run = start_run(&ready, 0.0, 2, "fixture").await.unwrap();
    let mut p = pass(&svc, &ready, &who, run);
    p.entries = parse_entries(
        &json!({"entries":[{"db_id":a,"text":text},{"db_id":b,"text":"Azul joined the games."}]}),
    );
    p.batch_text = text.into();
    p.batch_has_date = true;
    if lost {
        crate::txn::lost_answer::arm(1);
        let mut args = Map::new();
        args.insert("text".into(), json!(text));
        assert!(
            crate::forget_tools::delete(&svc, &ready, &args)
                .await
                .is_err()
        );
        assert!(crate::txn::take_commit_outcome_unknown());
        assert!(!ready.write.lock().await.forgotten_entries.contains(&a));
    } else {
        erase(&svc, text).await;
    }
    assert_eq!(count(&ready, "SELECT count(*) FROM entries").await, 1);
    let event = Event {
        actor: "Perth".into(),
        description: "opened the fair".into(),
        date: Some("2026-10-04".into()),
        date_phrase: None,
        source: None,
    };
    p.write_event(&event, None).await.unwrap();
    for c in [
        claim("user", "city", "Perth", None),
        claim("user", "games", "Perth", Some("add")),
    ] {
        p.claim(&c, None, None, &HashSet::new(), &mut Vec::new())
            .await
            .unwrap();
    }
    p.claim(
        &claim("user", "games", "Azul", Some("add")),
        Some(b),
        Some(1),
        &HashSet::new(),
        &mut Vec::new(),
    )
    .await
    .unwrap();
    p.finish_run("committed", Some(0.0)).await;
    assert_eq!(values(&ready, "games").await, json!([[null, "Azul"]]));
    assert_eq!(
        count(&ready, "SELECT count(*) FROM chronicle_events").await,
        0
    );
    assert_eq!(
        count(&ready, "SELECT count(*) FROM dream_run_slots").await,
        1
    );
    assert_eq!(count(&ready,"SELECT count(*) FROM dream_runs WHERE tallies @> '{\"source_forgotten\":2,\"events_source_forgotten\":1}'").await,1);
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn unattributed_claims_and_events_check_the_entire_batch() {
    unsourced(false).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_missing_batch_note_counts_even_after_a_lost_reply() {
    unsourced(true).await;
}

/// An undo has already read both changes. Forget just the first note
/// before the slot lock, then undo the unrelated slot in the same run.
#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn undo_reloads_every_row_in_the_slot_before_reversing_it() {
    let (svc, ready) = fixture_service().await;
    let who = caller();
    let text = "Our office opened in Perth.";
    let next = "Our office moved to Adelaide and gained a desk.";
    let a = store_note(&svc, &ready, &who, text).await;
    let b = store_note(&svc, &ready, &who, next).await;
    let run = start_run(&ready, 0.0, 2, "fixture").await.unwrap();
    let mut p = pass(&svc, &ready, &who, run);
    p.batch_text = format!("{text}\n{next}");
    for (attr, val, id) in [
        ("desk", "oak", b),
        ("office", "Perth", a),
        ("office", "Adelaide", b),
    ] {
        p.claim(
            &claim("user", attr, val, None),
            Some(id),
            None,
            &HashSet::new(),
            &mut Vec::new(),
        )
        .await
        .unwrap();
    }
    p.finish_run("committed", Some(0.0)).await;
    assert_eq!(
        values(&ready, "office").await,
        json!([[null, "Perth"], ["Perth", "Adelaide"]])
    );
    // No source marks on the old records. Replaying the cached rows
    // would overwrite the surviving unknown value.
    as_written_before_the_fix(&svc, &ready).await;
    let (reached, go) = crate::dream::rollback::gap::install("rollback-read");
    let (rolled, ()) = tokio::join!(roll_back(&svc, &ready), async {
        reached.notified().await;
        erase(&svc, text).await;
        go.notify_one();
    });
    assert_eq!(rolled["skipped"], 2, "{rolled}");
    assert_eq!(rolled["reverted"], 1, "{rolled}");
    assert!(rolled["details"][0]["why"].is_string());
    assert!(!rolled.to_string().contains("Perth"));
    assert_eq!(
        stored(&ready, "user", "office").await,
        [live("Adelaide", "current", Attribution::Unknown)]
    );
    assert!(resident(&ready, "user", "desk").is_empty());
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_forget_keeps_an_evicted_predecessor_and_an_independent_member() {
    let (svc, ready) = fixture_service().await;
    let first = "The office was in Perth and we played Azul.";
    let next = "The office moved to Adelaide and we sold Azul.";
    let a = store_note(&svc, &ready, &caller(), first).await;
    let b = store_note(&svc, &ready, &caller(), next).await;
    dream(
        &svc,
        &ready,
        first,
        a,
        &[scalar("office", "Perth", 0.5), add("games", "Azul")],
    )
    .await;
    dream(
        &svc,
        &ready,
        next,
        b,
        &[
            scalar("office", "Adelaide", 0.9),
            (claim("user", "games", "Azul", Some("remove")), 0.9),
        ],
    )
    .await;
    evict(&ready, a).await;
    erase(&svc, next).await;
    assert_eq!(
        values(&ready, "office").await,
        json!([[null, "Perth"], ["Perth", null]])
    );
    assert_eq!(
        values(&ready, "games").await,
        json!([[null, "Azul"], ["Azul", "Azul"]])
    );
    let rolled = roll_back(&svc, &ready).await;
    assert_eq!(rolled["reverted"], 2, "{rolled}");
    assert_eq!(
        resident(&ready, "user", "office"),
        [live("Perth", "current", Attribution::Unknown)]
    );
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_contender_forgotten_after_undo_is_absent_from_the_reply() {
    let (svc, ready) = fixture_service().await;
    let who = caller();
    let first = "Catan might be my favourite game.";
    let next = "Catan is definitely my favourite game now.";
    let a = store_note(&svc, &ready, &who, first).await;
    let b = store_note(&svc, &ready, &who, next).await;
    fact_set(&svc, &ready, "game", "Azul", "agent", 0.9).await;
    let mut c = claim("user", "game", "Catan", None);
    c.origin = "user".into();
    dream(&svc, &ready, first, a, &[(c.clone(), 0.7)]).await;
    let run = start_run(&ready, 0.0, 1, "fixture").await.unwrap();
    let mut p = pass(&svc, &ready, &who, run);
    p.batch_text = next.into();
    let event = Event {
        actor: "Club".into(),
        description: "held a game night".into(),
        date: None,
        date_phrase: None,
        source: Some(0),
    };
    p.write_event(&event, Some(b)).await.unwrap();
    assert_eq!(p.c.events_inserted, 1);
    c.confidence = 0.99;
    p.claim(&c, Some(b), None, &HashSet::new(), &mut Vec::new())
        .await
        .unwrap();
    p.finish_run("committed", Some(0.0)).await;
    let (reached, go) = crate::dream::rollback::gap::install("event-undo");
    let (rolled, ()) = tokio::join!(roll_back(&svc, &ready), async {
        reached.notified().await;
        assert!(resident(&ready, "user", "game").contains(&live(
            "Catan",
            "contested",
            known(&[a], false)
        )));
        erase(&svc, first).await;
        go.notify_one();
    });
    assert_eq!(
        resident(&ready, "user", "game"),
        [live("Azul", "current", hand())]
    );
    assert!(!rolled.to_string().contains("Catan"), "{rolled}");
}

/// The add's run is gone. Only its trace and the removal row still
/// carry the spelling used before the bank was upgraded.
#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_trace_under_an_old_name_reaches_the_removed_member() {
    let f = open("older-trace", "").await;
    let (svc, ready) = (&f.svc, &f.ready);
    let old = "The latency list includes red.";
    let other = "The other two lists include blue and green.";
    let removed = "Take red off the latency list.";
    let a = store_note(svc, ready, &caller(), old).await;
    let b = store_note(svc, ready, &caller(), other).await;
    let c = store_note(svc, ready, &caller(), removed).await;
    dream(svc, ready, old, a, &[add("latency µs", "red")]).await;
    dream(
        svc,
        ready,
        other,
        b,
        &[add("latency μs", "blue"), add("other", "green")],
    )
    .await;
    as_written_before_the_fix(svc, ready).await;
    let live_note = "The list also includes amber.";
    let live_id = store_note(svc, ready, &caller(), live_note).await;
    dream(
        svc,
        ready,
        live_note,
        live_id,
        &[add("latency μs", "amber")],
    )
    .await;
    dream(
        svc,
        ready,
        removed,
        c,
        &[(claim("user", "latency µs", "red", Some("remove")), 0.9)],
    )
    .await;
    execute(
        ready,
        "DELETE FROM dream_runs WHERE id=(SELECT min(id) FROM dream_runs);
        UPDATE dream_run_slots SET attribute_norm='latency-μs' WHERE attribute='latency µs';
        UPDATE memory_traces SET attribute_norm='latency-μs' WHERE attribute_norm='latency-µs';
        UPDATE facts SET attribute_norm='latency-μs' WHERE attribute='latency µs'",
    )
    .await;
    let f = f.reopen().await;
    let (svc, ready) = (&f.svc, &f.ready);
    assert_eq!(values(ready, "latency µs").await, json!([["red", "red"]]));
    async fn facts(ready: &Ready) -> Value {
        ready
            .storage
            .client()
            .query_one(
                "SELECT jsonb_agg(to_jsonb(f) ORDER BY id) FROM facts f",
                &[],
            )
            .await
            .unwrap()
            .get(0)
    }
    let before = facts(ready).await;
    erase(svc, old).await;
    assert_eq!(facts(ready).await, before);
    assert_eq!(values(ready, "latency µs").await, json!([[null, null]]));
    assert_eq!(
        values(ready, "latency μs").await,
        json!([[null, null], [null, "amber"]])
    );
    assert_eq!(values(ready, "other").await, json!([[null, "green"]]));
    let out = roll_back(svc, ready).await;
    assert_eq!(
        out["details"][0]["outcome"], "partial:source_forgotten",
        "{out}"
    );
    assert_eq!(facts(ready).await, before);
    assert!(resident(ready, "user", "latency µs").is_empty());
    assert_eq!(
        resident(ready, "user", "latency μs"),
        [
            live("amber", "current", known(&[live_id], false)),
            live("blue", "current", Attribution::Unknown)
        ]
    );
}

async fn store_digest(svc: &Arc<Service>, ready: &Arc<Ready>, digest: &str) -> i64 {
    let args = json!({"text":digest,"source":"digest"});
    crate::store::memory_store(
        svc,
        ready,
        &svc.config.memory,
        &caller(),
        "fixture",
        args.as_object().unwrap(),
    )
    .await
    .unwrap();
    *live_digests(ready).first().unwrap()
}

async fn digest_after_disconnect(committed: bool) {
    let f = open("digest-disconnect", "").await;
    let (svc, ready) = (&f.svc, &f.ready);
    let who = caller();
    ready
        .write
        .lock()
        .await
        .log
        .start_session("fixture session".into(), None);
    let note = "We met in Perth.";
    let digest = "Session digest: Perth hosted the fair.";
    store_note(svc, ready, &who, note).await;
    let d = store_digest(svc, ready, digest).await;
    let b = store_note(svc, ready, &who, "Azul joined the games.").await;
    let entries = parse_entries(
        &json!({"entries":[{"db_id":d,"text":digest},{"db_id":b,"text":"Azul joined the games."}]}),
    );
    let run = start_run(ready, 0.0, 2, "fixture").await.unwrap();
    let recovered = crate::store::lost_answer_tests::unanswered(
        &f,
        "memory_forget",
        &json!({"scope":"memory","text":note}),
        committed,
    )
    .await;
    assert_eq!(live_digests(&recovered).contains(&d), !committed);
    assert!(!recovered.write.lock().await.forgotten_entries.contains(&d));
    let mut p = pass(svc, &recovered, &who, run);
    p.entries = entries;
    p.batch_text = digest.into();
    let event = Event {
        actor: "Perth".into(),
        description: "hosted the fair".into(),
        date: None,
        date_phrase: None,
        source: None,
    };
    if !committed {
        // The digest survived. An unreadable source must fail the write,
        // not count as a forgotten note or let the batch move on.
        let dsn = crate::storage::parse_dsn(&crate::store::gate_tests::fixture_dsn()).unwrap();
        let (side, _task) = crate::storage::connect(&dsn, std::time::Duration::from_secs(10))
            .await
            .unwrap();
        side.batch_execute("BEGIN; SELECT id FROM entries WHERE source='digest' FOR UPDATE")
            .await
            .unwrap();
        execute(&recovered, "SET lock_timeout='100ms'").await;
        assert!(p.write_event(&event, None).await.is_err());
        assert!(
            p.claim(
                &claim("user", "city", "Perth", None),
                None,
                None,
                &HashSet::new(),
                &mut Vec::new()
            )
            .await
            .is_err()
        );
        assert_eq!(
            count(&recovered, "SELECT count(*) FROM dream_run_slots").await,
            0
        );
        side.batch_execute("ROLLBACK").await.unwrap();
        execute(&recovered, "RESET lock_timeout").await;
    }
    p.write_event(&event, None).await.unwrap();
    for (slot, src) in [("city", None), ("host", Some(d))] {
        p.claim(
            &claim("user", slot, "Perth", None),
            src,
            src.map(|_| 0),
            &HashSet::new(),
            &mut Vec::new(),
        )
        .await
        .unwrap();
    }
    p.finish_run("committed", Some(0.0)).await;
    assert_eq!(
        count(&recovered, "SELECT count(*) FROM dream_run_slots").await,
        if committed { 0 } else { 3 }
    );
    assert_eq!(
        count(&recovered, "SELECT count(*) FROM chronicle_events").await,
        i64::from(!committed)
    );
    assert_eq!(p.c.events_source_forgotten, i64::from(committed));
    assert_eq!(
        p.c.tally
            .get("source_forgotten")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        if committed { 2 } else { 0 }
    );

    // A new pass must not acknowledge the surviving notes while throwing
    // away their uncited result. Two notes rule out automatic attribution.
    let last = store_note(svc, &recovered, &who, "The winner of the games was Jo.").await;
    let extractor = storable_claims::model(
        json!({"claims":[{"entity":"user","attribute":"winner","value":"Jo"}]}),
        json!({"lessons":[]}),
    );
    let mut cfg = (*svc.runtime_config()).clone();
    cfg.dream.exclude_sources.retain(|s| s != "digest");
    cfg.dream.enabled = true;
    cfg.dream.min_batch = 1;
    cfg.dream.extractor_source = "config".into();
    cfg.dream.extractor_base_url = Some(extractor.as_compat().unwrap().base_url.clone());
    cfg.dream.extractor_model = Some("m".into());
    svc.publish_config(cfg);
    let cfg = svc.runtime_config();
    let flight = recovered
        .dream_run
        .flight
        .begin(Trigger::Mcp, now())
        .unwrap();
    let out = Box::pin(dream_run(
        svc, &cfg, &recovered, &who, "fixture", &extractor, None, flight,
    ))
    .await
    .unwrap();
    let acknowledged =
        "SELECT count(*) FROM entries WHERE source <> 'digest' AND dream_state = 'acknowledged'";
    assert_eq!(
        count(&recovered, acknowledged).await,
        if committed { 2 } else { 3 }
    );
    let winners =
        "SELECT count(*) FROM facts WHERE attribute='winner' AND value='Jo' AND status='current'";
    assert_eq!(count(&recovered, winners).await, 1, "{out:?}");
    assert_eq!(out["pulled"], if committed { 2 } else { 4 });
    let status = crate::dream::service::status(&recovered, &cfg)
        .await
        .unwrap();
    assert_eq!(status["backlog"], 0);
    assert_eq!(status["would_fire"], false);
    assert_eq!(
        crate::dream::service::oldest_unread(&recovered, &cfg.dream),
        None
    );
    let last_ts = recovered
        .bank
        .read()
        .unwrap()
        .entries
        .iter()
        .find(|e| e.id == last)
        .unwrap()
        .ts;
    assert_eq!(status["dream_cursor"], json!(last_ts));
    let next = crate::dream::service::pull(&recovered, &cfg.dream, 50)
        .await
        .unwrap();
    assert_eq!(next["count"], 0);
    let (_stop, stopped) = tokio::sync::watch::channel(false);
    Box::pin(crate::dream::ticks::sweep(svc, &recovered, &stopped))
        .await
        .unwrap();
    let after = crate::dream::service::status(&recovered, &cfg)
        .await
        .unwrap();
    assert_eq!(after["last_run"], status["last_run"]);
    // Doctor uses the stall in /health, not a separate unread count.
    let health = crate::health::payload(svc, &crate::auth::PrincipalStore::new(), false).await;
    assert_eq!(health["extractor"], "configured", "{health}");
    assert!(health["stall"].is_null());
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_disconnect_after_forget_commit_stops_digest_writes() {
    digest_after_disconnect(true).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_disconnect_before_forget_commit_allows_digest_writes() {
    digest_after_disconnect(false).await;
}

/// A correction can replace a digest without a forget. It withdraws the
/// digest from extraction but leaves earlier facts' source tokens intact.
#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn replacing_a_digest_stops_extraction_but_preserves_undo_sources() {
    let (svc, ready) = fixture_service().await;
    let who = caller();
    let digest = "Session digest: the team played Root.";
    let note = "Then the team played Splendor.";
    let d = store_digest(&svc, &ready, digest).await;
    let b = store_note(&svc, &ready, &who, note).await;
    dream(&svc, &ready, digest, d, &[scalar("game", "Root", 0.5)]).await;
    dream(&svc, &ready, note, b, &[scalar("game", "Splendor", 0.9)]).await;
    let mut cfg = svc.runtime_config().dream.clone();
    cfg.exclude_sources.retain(|s| s != "digest");
    let pulled = crate::dream::service::pull(&ready, &cfg, 50).await.unwrap();
    let entries = parse_entries(&pulled);
    assert_eq!(batch_ids(&entries), [d, b]);
    let out = mcp(&svc, "memory_consolidate", json!({
        "replaces":[digest, note], "source":"digest", "new_text":"Session digest: two games were played."
    })).await;
    assert_eq!(out["superseded_count"], 2, "{out}");
    let rolled = roll_back(&svc, &ready).await;
    let prior = [live("Root", "current", known(&[d], false))];
    assert_eq!(resident(&ready, "user", "game"), prior, "{rolled}");
    assert_eq!(stored(&ready, "user", "game").await, prior);

    let run = start_run(&ready, 0.0, 2, "fixture").await.unwrap();
    let mut p = pass(&svc, &ready, &who, run);
    p.entries = entries;
    p.batch_text = format!("{digest}\n{note}");
    for (slot, value, src) in [
        ("old", "Root", Some(d)),
        ("uncited", "Root", None),
        ("ordinary", "Splendor", Some(b)),
    ] {
        p.claim(
            &claim("user", slot, value, None),
            src,
            src.map(|id| usize::from(id == b)),
            &HashSet::new(),
            &mut Vec::new(),
        )
        .await
        .unwrap();
    }
    p.write_event(
        &Event {
            actor: "Team".into(),
            description: "played Root".into(),
            date: None,
            date_phrase: None,
            source: None,
        },
        None,
    )
    .await
    .unwrap();
    p.finish_run("committed", Some(0.0)).await;
    assert_eq!(
        values(&ready, "ordinary").await,
        json!([[null, "Splendor"]])
    );
    assert_eq!(
        count(
            &ready,
            "SELECT count(*) FROM dream_run_slots WHERE attribute IN ('old', 'uncited')"
        )
        .await,
        0
    );
    assert_eq!(p.c.events_source_forgotten, 1);
    let new_digest = *live_digests(&ready).first().unwrap();
    let next = crate::dream::service::pull(&ready, &cfg, 50).await.unwrap();
    assert_eq!(batch_ids(&parse_entries(&next)), [b, new_digest]);
}

const NOTE: &str = "Bought Root on Saturday.";
const SALE: &str = "Sold Root on Sunday.";

async fn prepare_changes(traces: bool) -> Fixture {
    let config = format!(
        "memory:\n  traces:\n    enabled: {traces}\n  cortex:\n    dream_slot_match_threshold: 0.0\n"
    );
    let f = open("pending-change", &config).await;
    assert_eq!(f.svc.config.memory.traces_enabled, traces);
    let (svc, ready) = (&f.svc, &f.ready);
    let note = NOTE;
    let sold = SALE;
    let a = store_note(svc, ready, &caller(), note).await;
    let b = store_note(svc, ready, &caller(), sold).await;
    dream(svc, ready, note, a, &[add("games", "Root")]).await;
    dream(
        svc,
        ready,
        sold,
        b,
        &[(claim("user", "games", "Root", Some("remove")), 0.9)],
    )
    .await;
    let original = json!([[null, "Root"], ["Root", "Root"]]);
    assert_eq!(values(ready, "games").await, original);
    assert!(resident(ready, "user", "games").is_empty());

    execute(
        ready,
        "CREATE FUNCTION refuse_add() RETURNS trigger LANGUAGE plpgsql AS $$ \
        BEGIN RAISE EXCEPTION 'member save refused'; END $$; \
        CREATE TRIGGER refuse_add BEFORE INSERT ON facts FOR EACH ROW \
        WHEN (NEW.status = 'current' AND NEW.value = 'Root') EXECUTE FUNCTION refuse_add()",
    )
    .await;
    f
}

async fn failed_add(f: &Fixture, attribute: &str, member: &str) {
    let args = json!({"entity":"user","attribute":attribute,"member":member});
    let add = try_call(&f.app, "memory_set_add", args, Who::default()).await;
    assert!(add.unwrap_err().to_string().contains("member save refused"));
    assert_eq!(
        resident(&f.ready, "user", attribute),
        [live(member, "current", hand())]
    );
    assert!(stored(&f.ready, "user", attribute).await.is_empty());
}

async fn pending_change(traces: bool, attribute: &str) -> Fixture {
    let f = prepare_changes(traces).await;
    failed_add(&f, attribute, "Root").await;
    f
}

async fn allow_save(ready: &Ready) {
    execute(
        ready,
        "DROP TRIGGER refuse_add ON facts; DROP FUNCTION refuse_add()",
    )
    .await;
}

async fn expect_refusal(f: &Fixture) {
    let before = f.ready.cortex.snapshot();
    let rows = values(&f.ready, "games").await;
    let args = json!({"scope":"memory","text":NOTE});
    let err = try_call(&f.app, "memory_forget", args, Who::default())
        .await
        .unwrap_err();
    assert!(Arc::ptr_eq(&before, &f.ready.cortex.snapshot()));
    assert!(
        f.ready
            .bank
            .read()
            .unwrap()
            .entries
            .iter()
            .any(|e| e.text == NOTE)
    );
    assert!(f.ready.write.lock().await.forgotten_entries.is_empty());
    assert_eq!(count(&f.ready, "SELECT count(*) FROM entries").await, 2);
    assert_eq!(values(&f.ready, "games").await, rows);
    let text = err.to_string();
    assert!(
        text.contains("pending_save_failed")
            && text.contains("deleted nothing")
            && text.contains("Try forgetting the note again")
            && !text.contains("Root"),
        "{err}"
    );
}

async fn check_empty(f: &Fixture) {
    assert_eq!(
        values(&f.ready, "games").await,
        json!([[null, null], [null, null]])
    );
    let undo = roll_back(&f.svc, &f.ready).await;
    assert_eq!(outcomes(&undo), ["partial:source_forgotten"], "{undo}");
    assert!(resident(&f.ready, "user", "games").is_empty());
    assert!(stored(&f.ready, "user", "games").await.is_empty());
}

async fn check_pending(traces: bool) {
    let f = pending_change(traces, "games").await;
    expect_refusal(&f).await;
    let f = Box::pin(f.reopen()).await;
    allow_save(&f.ready).await;
    assert!(resident(&f.ready, "user", "games").is_empty());
    erase(&f.svc, NOTE).await;
    check_empty(&f).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_pending_changes_without_traces() {
    Box::pin(check_pending(false)).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_pending_changes_with_traces() {
    Box::pin(check_pending(true)).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_pending_changes_by_trace_alone() {
    let f = pending_change(false, "games").await;
    execute(&f.ready, "INSERT INTO memory_traces SELECT entity_norm, attribute_norm, src_entry_id, 0 \
        FROM dream_run_slots WHERE action='member_added'; UPDATE dream_run_slots SET src_entry_id=NULL").await;
    expect_refusal(&f).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_pending_changes_by_stored_record() {
    let f = pending_change(false, "games").await;
    execute(
        &f.ready,
        "UPDATE facts SET provenance=jsonb_build_array('entry:' || s.src_entry_id) \
        FROM dream_run_slots s WHERE s.action='member_added' AND facts.status='removed'; \
        UPDATE dream_run_slots SET src_entry_id=NULL",
    )
    .await;
    expect_refusal(&f).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_pending_changes_on_retry() {
    let f = pending_change(false, "games").await;
    expect_refusal(&f).await;
    allow_save(&f.ready).await;
    let out = post(&f.svc, "/api/delete", json!({"text":NOTE})).await;
    assert_eq!(out["deleted_count"], 1);
    let f = Box::pin(f.reopen()).await;
    let kept = [live("Root", "current", hand())];
    assert_eq!(resident(&f.ready, "user", "games"), kept);
    let undo = roll_back(&f.svc, &f.ready).await;
    assert_eq!(outcomes(&undo), ["reverted"], "{undo}");
    let backed = "SELECT count(*) FROM facts WHERE attribute='games' AND value='Root' \
                  AND status='current' AND provenance ? 'hand'";
    assert_eq!(count(&f.ready, backed).await, 1);
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_pending_changes_needs_a_save_answer() {
    let f = pending_change(false, "games").await;
    allow_save(&f.ready).await;
    crate::txn::lost_answer::arm(1);
    expect_refusal(&f).await;
    assert!(crate::txn::commit_outcome_unknown());
    let ready = f.svc.ensure_init().await.unwrap();
    assert!(!crate::txn::commit_outcome_unknown());
    assert_eq!(
        resident(&ready, "user", "games"),
        [live("Root", "current", hand())]
    );
    erase(&f.svc, NOTE).await;
    assert_eq!(count(&ready, "SELECT count(*) FROM entries").await, 1);
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_pending_changes_leaves_other_slots_alone() {
    let f = pending_change(false, "wishlist").await;
    erase(&f.svc, NOTE).await;
    assert_eq!(
        resident(&f.ready, "user", "wishlist"),
        [live("Root", "current", hand())]
    );
    assert!(stored(&f.ready, "user", "wishlist").await.is_empty());
    let f = Box::pin(f.reopen()).await;
    allow_save(&f.ready).await;
    assert!(resident(&f.ready, "user", "wishlist").is_empty());
    check_empty(&f).await;
}

async fn check_recovered(ready: &Ready, committed: bool) {
    use crate::store::gate_tests::{resident_texts, stored_texts};

    assert_eq!(resident_texts(ready), [SALE]);
    assert_eq!(stored_texts(ready).await, [SALE]);
    let saved = [live("Chess", "current", hand())];
    assert_eq!(resident(ready, "user", "shelf"), saved);
    assert_eq!(stored(ready, "user", "shelf").await, saved);
    assert!(resident(ready, "user", "wishlist").is_empty());
    assert!(stored(ready, "user", "wishlist").await.is_empty());
    let games = resident(ready, "user", "games");
    assert_eq!(games, stored(ready, "user", "games").await);
    if committed {
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].0, "Root");
        let backed = "SELECT count(*) FROM facts WHERE attribute='games' AND value='Root' \
                      AND status='current' AND provenance ? 'hand'";
        assert_eq!(count(ready, backed).await, 1);
    } else {
        assert!(games.is_empty());
        assert_eq!(
            values(ready, "games").await,
            json!([[null, null], [null, null]])
        );
    }
}

async fn save_after_disconnect(committed: bool) {
    let f = prepare_changes(false).await;
    set_add(&f.svc, &f.ready, "shelf", "Chess", Source::Hand).await;
    failed_add(&f, "games", "Root").await;
    failed_add(&f, "wishlist", "Azul").await;
    allow_save(&f.ready).await;
    let ready = crate::store::lost_answer_tests::unanswered(
        &f,
        "memory_forget",
        &json!({"scope":"memory","text":NOTE}),
        committed,
    )
    .await;
    assert_eq!(
        crate::store::gate_tests::stored_texts(&ready).await,
        [NOTE, SALE]
    );
    assert!(resident(&ready, "user", "wishlist").is_empty());
    assert_eq!(
        resident(&ready, "user", "games").len(),
        usize::from(committed)
    );
    erase(&f.svc, NOTE).await;
    check_recovered(&ready, committed).await;
    let undo = roll_back(&f.svc, &ready).await;
    let expected = if committed {
        "reverted"
    } else {
        "partial:source_forgotten"
    };
    assert_eq!(outcomes(&undo), [expected], "{undo}");
    assert!(!undo.to_string().contains("Root"));
    check_recovered(&ready, committed).await;
    drop(ready);
    let f = Box::pin(f.reopen()).await;
    check_recovered(&f.ready, committed).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_pending_changes_before_commit() {
    Box::pin(save_after_disconnect(false)).await;
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_pending_changes_after_commit() {
    Box::pin(save_after_disconnect(true)).await;
}
