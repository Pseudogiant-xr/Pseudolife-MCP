//! An undo (`memory_dream(action="rollback")`) and what came after the
//! dream (#2721): values, members and contenders written later stay, each
//! slot is undone whole or not at all whatever fails, and a dream and an
//! undo never run together.
//!
//! Every test has its near miss beside it: a slot nobody touched since the
//! dream, which the undo takes back as before.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`) on a disposable bank
//! with the offline embedder.

use super::*;
use crate::dream::rollback::gap;

/// The current scalar's or member's, and the contender's, values of a slot.
fn values(ready: &Ready, entity: &str, attribute: &str) -> Vec<(String, String)> {
    resident(ready, entity, attribute)
        .into_iter()
        .map(|(value, status, ..)| (value, status))
        .collect()
}

/// The same from the saved rows.
async fn saved(ready: &Ready, entity: &str, attribute: &str) -> Vec<(String, String)> {
    stored(ready, entity, attribute)
        .await
        .into_iter()
        .map(|(value, status, ..)| (value, status))
        .collect()
}

/// The slot holds exactly `want` (`(value, status)`), resident and saved.
async fn left(
    ready: &Ready,
    entity: &str,
    attribute: &str,
    want: &[(&str, &str)],
    context: &Value,
) {
    let mut want: Vec<(String, String)> = want
        .iter()
        .map(|(v, s)| (v.to_string(), s.to_string()))
        .collect();
    want.sort();
    assert_eq!(
        values(ready, entity, attribute),
        want,
        "{entity}.{attribute} (resident): {context}"
    );
    assert_eq!(
        saved(ready, entity, attribute).await,
        want,
        "{entity}.{attribute} (saved): {context}"
    );
}

/// The outcome of the answer's one row for `attribute`.
fn outcome(rolled: &Value, attribute: &str) -> String {
    let (rows, _) = details(rolled);
    let got: Vec<&Row> = rows.iter().filter(|r| r.0 == attribute).collect();
    assert_eq!(got.len(), 1, "{attribute}: {rolled}");
    got[0].2.clone()
}

/// The undo as the service runs it, whatever it answers.
async fn undo(svc: &Arc<Service>, ready: &Arc<Ready>) -> Result<Value, String> {
    crate::dream::rollback::rollback(svc, ready, &caller(), "fixture", None)
        .await
        .map_err(|e| format!("{e:?}"))
}

async fn sql(ready: &Ready, text: &str) {
    crate::txn::run(ready.storage.client(), |c| async move {
        c.batch_execute(text).await
    })
    .await
    .unwrap_or_else(|e| panic!("{text}: {e:?}"));
}

/// Case 1: a value the dream put in an empty slot and somebody corrected
/// since. The near misses are the same slot shape nobody touched, and one
/// already taken back by hand.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_value_corrected_after_the_dream_filled_the_slot() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    pass_over(
        &svc,
        &ready,
        &[],
        &[
            said("Dana", "team", "payments", 0.7, None),
            said("Dana", "office", "Perth", 0.7, None),
            said("Dana", "desk", "12", 0.7, None),
        ],
        &[],
    )
    .await;
    fact(&app, "Dana", "team", "ledger", Some("user")).await;
    fact(&app, "Dana", "office", "Hobart", None).await;
    before(
        &ready,
        "Dana",
        "team",
        vec![scalar("ledger", &["user"], &[])],
    );
    before(
        &ready,
        "Dana",
        "office",
        vec![scalar("Hobart", &["agent"], &[])],
    );

    let rolled = rollback(&app, None).await;
    left(&ready, "Dana", "team", &[("ledger", "current")], &rolled).await;
    left(&ready, "Dana", "office", &[("Hobart", "current")], &rolled).await;
    left(&ready, "Dana", "desk", &[], &rolled).await;
    for kept in ["team", "office"] {
        assert_eq!(outcome(&rolled, kept), "skipped:superseded_by_later");
    }
    assert_eq!(outcome(&rolled, "desk"), "reverted");
}

/// Case 2: a value the dream replaced, and somebody corrected the dream's
/// since: the undo writes nothing over the correction, whatever tier made
/// it. The near miss nobody touched gets its old value back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_never_overrules_a_correction_of_the_dreams_value() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for (attribute, old) in [("team", "billing"), ("office", "Sydney"), ("desk", "4")] {
        fact(&app, "Dana", attribute, old, None).await;
    }
    pass_over(
        &svc,
        &ready,
        &[],
        &[
            said("Dana", "team", "payments", 0.8, None),
            said("Dana", "office", "Perth", 0.8, None),
            said("Dana", "desk", "12", 0.8, None),
        ],
        &[],
    )
    .await;
    fact(&app, "Dana", "team", "ledger", Some("user")).await;
    fact(&app, "Dana", "office", "Hobart", None).await;
    before(
        &ready,
        "Dana",
        "team",
        vec![scalar("ledger", &["user"], &[])],
    );
    before(
        &ready,
        "Dana",
        "office",
        vec![scalar("Hobart", &["agent"], &[])],
    );

    let rolled = rollback(&app, None).await;
    left(&ready, "Dana", "team", &[("ledger", "current")], &rolled).await;
    left(&ready, "Dana", "office", &[("Hobart", "current")], &rolled).await;
    left(&ready, "Dana", "desk", &[("4", "current")], &rolled).await;
    for kept in ["team", "office"] {
        assert_eq!(outcome(&rolled, kept), "skipped:superseded_by_later");
    }
    assert_eq!(outcome(&rolled, "desk"), "reverted");
}

/// Cases 1 and 2 for a quarantine promotion, onto an empty slot and over a
/// value. (`a_rollback_reverses_a_quarantine_promotion` is the near miss.)
async fn an_undo_keeps_a_correction_of_a_promoted_value(previous: Option<&str>) {
    let (svc, ready) = fixture_service_with(|c| c.dream.quarantine_low_trust = true).await;
    let app = app(&svc);
    if let Some(v) = previous {
        fact(&app, "Cache", "eviction", v, None).await;
    }
    for (text, source) in GATE_NOTES {
        note(&svc, &ready, text, source).await;
    }
    let texts: Vec<&str> = GATE_NOTES.iter().map(|(t, _)| *t).collect();
    pass_over(
        &svc,
        &ready,
        &texts,
        &[
            said("Cache", "eviction", "LRU", 0.7, Some(0)),
            said("Cache", "eviction", "LRU", 0.7, Some(1)),
            said("Cache", "eviction", "LRU", 0.7, Some(2)),
        ],
        &[],
    )
    .await;
    before(
        &ready,
        "Cache",
        "eviction",
        vec![scalar("LRU", &["action", "agent"], &["action"])],
    );
    fact(&app, "Cache", "eviction", "ARC", Some("user")).await;
    let rolled = rollback(&app, None).await;
    left(&ready, "Cache", "eviction", &[("ARC", "current")], &rolled).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_correction_of_a_value_promoted_onto_an_empty_slot() {
    an_undo_keeps_a_correction_of_a_promoted_value(None).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_correction_of_a_value_promoted_over_another() {
    an_undo_keeps_a_correction_of_a_promoted_value(Some("FIFO")).await;
}

/// Case 3: a contender parked before the dream, which the dream only said
/// again, and one the dream parked and an agent said again since: both stay
/// parked. The near miss is the contender only the dream parked.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_leaves_parked_what_somebody_else_parked() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for attribute in ["role", "desk", "city"] {
        fact(&app, "Alice", attribute, "the user's own", Some("user")).await;
    }
    fact(&app, "Alice", "role", "billing manager", None).await;
    before(
        &ready,
        "Alice",
        "role",
        vec![
            scalar("the user's own", &["user"], &[]),
            contender("billing manager", &["agent"]),
        ],
    );
    pass_over(
        &svc,
        &ready,
        &[],
        &[
            said("Alice", "role", "billing manager", 0.8, None),
            said("Alice", "desk", "twelve", 0.8, None),
            said("Alice", "city", "Perth", 0.8, None),
        ],
        &[],
    )
    .await;
    fact(&app, "Alice", "desk", "twelve", None).await;

    let rolled = rollback(&app, None).await;
    let mine = ("the user's own", "current");
    let parked = |v: &'static str| [mine, (v, "contested")];
    left(&ready, "Alice", "role", &parked("billing manager"), &rolled).await;
    left(&ready, "Alice", "desk", &parked("twelve"), &rolled).await;
    left(&ready, "Alice", "city", &[mine], &rolled).await;
    assert_eq!(outcome(&rolled, "role"), "skipped:also_written_elsewhere");
    assert_eq!(outcome(&rolled, "desk"), "skipped:also_written_elsewhere");
    assert_eq!(outcome(&rolled, "city"), "reverted");
}

/// Case 3, the race: another value is parked in the place of the dream's
/// contender while the undo is on its way to that slot. The undo decides on
/// what is parked at the moment it writes.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_never_rejects_a_contender_parked_while_it_ran() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Alice", "role", "billing lead", Some("user")).await;
    pass_over(
        &svc,
        &ready,
        &[],
        &[said("Alice", "role", "billing manager", 0.8, None)],
        &[],
    )
    .await;
    let (reached, go) = gap::install("rollback-read");
    let (rolled, ()) = tokio::join!(undo(&svc, &ready), async {
        reached.notified().await;
        fact(&app, "Alice", "role", "treasurer", None).await;
        assert_eq!(
            values(&ready, "Alice", "role"),
            [
                ("billing lead".into(), "current".into()),
                ("treasurer".to_string(), "contested".to_string()),
            ],
            "the race was not staged"
        );
        go.notify_one();
    });
    let rolled = rolled.unwrap();
    left(
        &ready,
        "Alice",
        "role",
        &[("billing lead", "current"), ("treasurer", "contested")],
        &rolled,
    )
    .await;
}

/// Case 4: a list the dream made out of a single value, whose unwinding
/// fails after its first step, at each place it can: a read between the two
/// steps, and the write of the single value. The slot is whole either way,
/// the run is not marked undone, and a second undo finishes it.
async fn a_failed_unwind_leaves_the_list_whole(break_it: &str, mend_it: &str) {
    let (svc, ready) = fixture_service().await;
    let first = "Build Host OS is Debian 12.";
    let second = "Build Host OS now also includes Ubuntu 24.04.";
    for text in [first, second] {
        note(&svc, &ready, text, "conversation").await;
    }
    // From a note, so that restoring it reads that note's row.
    pass_over(
        &svc,
        &ready,
        &[first],
        &[said("Build Host", "OS", "Debian 12", 0.8, Some(0))],
        &[],
    )
    .await;
    let run_id = pass_over(
        &svc,
        &ready,
        &[second],
        &[
            op("Build Host", "OS", "Ubuntu 24.04", "add", 0),
            said("Dana", "desk", "12", 0.7, None),
        ],
        &[],
    )
    .await;
    let list = [("Debian 12", "current"), ("Ubuntu 24.04", "current")];
    left(&ready, "Build Host", "OS", &list, &json!("before")).await;

    sql(&ready, break_it).await;
    let failed = undo(&svc, &ready).await;
    sql(&ready, mend_it).await;
    let failed = json!(format!("{failed:?}"));
    left(&ready, "Build Host", "OS", &list, &failed).await;
    assert_eq!(
        run_status(&ready, run_id).await,
        ("committed".into(), false),
        "marked undone while a part failed: {failed}"
    );

    let rolled = undo(&svc, &ready).await.unwrap();
    left(
        &ready,
        "Build Host",
        "OS",
        &[("Debian 12", "current")],
        &rolled,
    )
    .await;
    left(&ready, "Dana", "desk", &[], &rolled).await;
    assert_eq!(
        run_status(&ready, run_id).await,
        ("rolled_back".into(), true)
    );
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_unwind_whose_read_fails_leaves_the_list_whole() {
    a_failed_unwind_leaves_the_list_whole(
        "ALTER TABLE entries RENAME TO entries_away",
        "ALTER TABLE entries_away RENAME TO entries",
    )
    .await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_unwind_whose_write_fails_leaves_the_list_whole() {
    a_failed_unwind_leaves_the_list_whole(
        "CREATE FUNCTION undo_fails() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF NEW.kind = 'scalar' AND NEW.status = 'current' AND NEW.value = 'Debian 12' THEN \
         RAISE EXCEPTION 'fixture failure'; END IF; RETURN NEW; END $$; \
         CREATE TRIGGER undo_fails BEFORE INSERT ON facts \
         FOR EACH ROW EXECUTE FUNCTION undo_fails()",
        "DROP TRIGGER undo_fails ON facts; DROP FUNCTION undo_fails()",
    )
    .await;
}

/// Case 4 at the COMMIT itself: its answer is an error, so whether the bank
/// took the slot is unknown. The undo stops there, says the rest was not
/// reached and leaves the run committed; the next call reads the bank again
/// and does the rest.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_whose_commit_fails_stops_and_the_next_one_does_the_rest() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for attribute in ["team", "office", "desk"] {
        fact(&app, "Dana", attribute, "old", None).await;
    }
    let run_id = pass_over(
        &svc,
        &ready,
        &[],
        &[
            said("Dana", "team", "new", 0.8, None),
            said("Dana", "office", "new", 0.8, None),
            said("Dana", "desk", "new", 0.8, None),
        ],
        &[],
    )
    .await;
    // Newest first: desk is undone, office fails as it commits.
    sql(
        &ready,
        "CREATE FUNCTION undo_fails() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF NEW.attribute = 'office' THEN RAISE EXCEPTION 'fixture failure'; END IF; \
         RETURN NULL; END $$; \
         CREATE CONSTRAINT TRIGGER undo_fails AFTER INSERT ON facts \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION undo_fails()",
    )
    .await;
    let failed = undo(&svc, &ready).await.unwrap();
    assert!(crate::txn::commit_outcome_unknown(), "{failed}");
    assert_eq!(outcome(&failed, "desk"), "reverted", "{failed}");
    assert!(
        outcome(&failed, "office").starts_with("partial:error:"),
        "{failed}"
    );
    assert_eq!(outcome(&failed, "team"), "partial:not_reached", "{failed}");
    assert_eq!(failed["finished"], false, "{failed}");
    assert!(failed["next"].is_string(), "{failed}");
    left(&ready, "Dana", "desk", &[("old", "current")], &failed).await;
    for attribute in ["office", "team"] {
        left(&ready, "Dana", attribute, &[("new", "current")], &failed).await;
    }
    assert_eq!(
        run_status(&ready, run_id).await,
        ("committed".into(), false)
    );
    sql(
        &ready,
        "DROP TRIGGER undo_fails ON facts; DROP FUNCTION undo_fails()",
    )
    .await;
    // Corrected between the two undos: the slot already undone is not
    // looked at again.
    fact(&app, "Dana", "desk", "new", Some("user")).await;

    let rolled = rollback(&app, None).await;
    assert_eq!(rolled["done_by_an_earlier_undo"], 1, "{rolled}");
    assert_eq!(rolled["reverted"], 2, "{rolled}");
    left(&ready, "Dana", "desk", &[("new", "current")], &rolled).await;
    for attribute in ["office", "team"] {
        left(&ready, "Dana", attribute, &[("old", "current")], &rolled).await;
    }
    assert_eq!(
        run_status(&ready, run_id).await,
        ("rolled_back".into(), true)
    );
    let tallies: Value = ready
        .storage
        .client()
        .query_one("SELECT tallies FROM dream_runs WHERE id = $1", &[&run_id])
        .await
        .unwrap()
        .get(0);
    assert!(tallies.get("undone").is_none(), "{tallies}");
}

/// Case 5: two undos at once. The second is refused and says so, nothing
/// is undone twice, and a value written while the first waits is kept.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_second_undo_is_refused_while_one_runs() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    let run_id = pass_over(
        &svc,
        &ready,
        &[],
        &[said("Dana", "team", "payments", 0.8, None)],
        &[],
    )
    .await;
    let (reached, go) = gap::install("rollback-admitted");
    let (first, second) = tokio::join!(undo(&svc, &ready), async {
        reached.notified().await;
        let second = undo(&svc, &ready).await.unwrap();
        let state = (
            values(&ready, "Dana", "team"),
            run_status(&ready, run_id).await,
        );
        go.notify_one();
        (second, state)
    });
    let (second, (held, status)) = second;
    assert_eq!(
        (held, status),
        (
            vec![("payments".to_string(), "current".to_string())],
            ("committed".to_string(), false)
        ),
        "the second undo worked beside the first: {second}"
    );
    assert_eq!(second["error"], "undo_in_progress", "{second}");
    let first = first.unwrap();
    assert_eq!(first["reverted"], 1, "{first}");
    left(&ready, "Dana", "team", &[("billing", "current")], &first).await;
    assert_eq!(
        run_status(&ready, run_id).await,
        ("rolled_back".into(), true)
    );
}

/// Case 5: a dream already under way refuses an undo, which changes
/// nothing, and an undo under way refuses a dream; afterwards both may run.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_and_a_dream_never_run_together() {
    use crate::dream::flight::Trigger;
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    let run_id = pass_over(
        &svc,
        &ready,
        &[],
        &[said("Dana", "team", "payments", 0.8, None)],
        &[],
    )
    .await;
    let dreaming = ready.dream_run.flight.begin(Trigger::Sweep, 1.0);
    let refused = undo(&svc, &ready).await.unwrap();
    assert_eq!(
        (
            values(&ready, "Dana", "team"),
            run_status(&ready, run_id).await
        ),
        (
            vec![("payments".to_string(), "current".to_string())],
            ("committed".to_string(), false)
        ),
        "an undo ran beside a dream: {refused}"
    );
    assert_eq!(refused["error"], "dream_in_progress", "{refused}");
    drop(dreaming);

    let (reached, go) = gap::install("rollback-admitted");
    let (rolled, dream) = tokio::join!(undo(&svc, &ready), async {
        reached.notified().await;
        let refused = ready.dream_run.flight.begin(Trigger::Sweep, 2.0).is_err();
        go.notify_one();
        refused
    });
    let rolled = rolled.unwrap();
    assert!(dream, "a dream started beside an undo: {rolled}");
    left(&ready, "Dana", "team", &[("billing", "current")], &rolled).await;
    assert!(ready.dream_run.flight.begin(Trigger::Sweep, 3.0).is_ok());
}

/// Case 5, the last step: a run whose status changed meanwhile is not
/// marked undone over it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_marks_only_a_run_that_is_still_committed() {
    let (svc, ready) = fixture_service().await;
    let run_id = pass_over(
        &svc,
        &ready,
        &[],
        &[said("Dana", "team", "payments", 0.8, None)],
        &[],
    )
    .await;
    let (reached, go) = gap::install("rollback-admitted");
    let (rolled, ()) = tokio::join!(undo(&svc, &ready), async {
        reached.notified().await;
        sql(&ready, "UPDATE dream_runs SET status = 'failed'").await;
        go.notify_one();
    });
    assert_eq!(
        run_status(&ready, run_id).await,
        ("failed".into(), false),
        "{rolled:?}"
    );
}

/// An ordinary write lands while an undo is under way: the undo holds the
/// write lock for one slot at a time, never across the whole of it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_write_lands_while_an_undo_is_under_way() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for attribute in ["team", "desk"] {
        fact(&app, "Dana", attribute, "old", None).await;
    }
    pass_over(
        &svc,
        &ready,
        &[],
        &[
            said("Dana", "team", "payments", 0.8, None),
            said("Dana", "desk", "twelve", 0.8, None),
        ],
        &[],
    )
    .await;
    let (reached, go) = gap::install("rollback-read");
    let (rolled, ()) = tokio::join!(undo(&svc, &ready), async {
        reached.notified().await;
        tokio::time::timeout(
            Duration::from_secs(20),
            fact(&app, "Bob", "drink", "coffee", None),
        )
        .await
        .expect("the undo held the write lock");
        go.notify_one();
    });
    let rolled = rolled.unwrap();
    left(&ready, "Bob", "drink", &[("coffee", "current")], &rolled).await;
    for attribute in ["team", "desk"] {
        left(&ready, "Dana", attribute, &[("old", "current")], &rolled).await;
    }
}

/// The user or an agent says the dream's own value again after the dream:
/// it is theirs now and the undo leaves it. The near misses are the same
/// slot shapes nobody said again.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_value_said_again_after_the_dream() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "office", "Sydney", None).await;
    fact(&app, "Dana", "desk", "four", None).await;
    pass_over(
        &svc,
        &ready,
        &[],
        &[
            said("Dana", "team", "payments", 0.7, None),
            said("Dana", "office", "Perth", 0.8, None),
            said("Dana", "desk", "twelve", 0.8, None),
            said("Dana", "floor", "three", 0.7, None),
        ],
        &[],
    )
    .await;
    fact(&app, "Dana", "team", "payments", Some("user")).await;
    fact(&app, "Dana", "office", "Perth", None).await;

    let rolled = rollback(&app, None).await;
    left(&ready, "Dana", "team", &[("payments", "current")], &rolled).await;
    left(&ready, "Dana", "office", &[("Perth", "current")], &rolled).await;
    left(&ready, "Dana", "desk", &[("four", "current")], &rolled).await;
    left(&ready, "Dana", "floor", &[], &rolled).await;
    for kept in ["team", "office"] {
        assert_eq!(outcome(&rolled, kept), "skipped:also_written_elsewhere");
    }
}

/// The evidence trap of the test above: the dream's value took over an
/// agent's hand-written contender, so its record already carries a hand
/// mark. Without a later write it is undone and the contender parked again;
/// with one it stays.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_tells_a_hand_mark_from_before_the_dream_from_one_after_it() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for attribute in ["port", "host"] {
        fact(&app, "Cache", attribute, "first", None).await;
        // Too unsure to replace it, so it parks.
        let args = json!({"entity": "Cache", "attribute": attribute, "value": "second",
                          "confidence": 0.3});
        let out = tool(&app, "memory_fact_set", args).await;
        assert_eq!(out["action"], "contested", "{out}");
    }
    pass_over(
        &svc,
        &ready,
        &[],
        &[
            said("Cache", "port", "second", 0.9, None),
            said("Cache", "host", "second", 0.9, None),
        ],
        &[],
    )
    .await;
    before(
        &ready,
        "Cache",
        "port",
        vec![scalar("second", &["agent"], &[])],
    );
    fact(&app, "Cache", "host", "second", None).await;

    let rolled = rollback(&app, None).await;
    left(
        &ready,
        "Cache",
        "port",
        &[("first", "current"), ("second", "contested")],
        &rolled,
    )
    .await;
    left(&ready, "Cache", "host", &[("second", "current")], &rolled).await;
    assert_eq!(outcome(&rolled, "host"), "skipped:also_written_elsewhere");
}

/// Where nothing tells the two apart, the value stays: a run made an
/// agent's hand-written contender current, a newer run confirmed it, and
/// that confirm's stamp stands where a later hand write's would. Undoing
/// both in turn leaves it and says so. The near miss is the same value
/// without a hand mark (`undoing_two_runs_in_turn_undoes_both`).
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_value_whose_last_writer_cannot_be_told() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Cache", "port", "first", None).await;
    let args = json!({"entity": "Cache", "attribute": "port", "value": "second",
                      "confidence": 0.3});
    let out = tool(&app, "memory_fact_set", args).await;
    assert_eq!(out["action"], "contested", "{out}");
    let again = [said("Cache", "port", "second", 0.9, None)];
    pass_over(&svc, &ready, &[], &again, &[]).await;
    fact(&app, "Cache", "port", "second", None).await;
    let desk = [
        said("Cache", "port", "second", 0.9, None),
        said("Dana", "desk", "12", 0.7, None),
    ];
    pass_over(&svc, &ready, &[], &desk, &[]).await;
    let newer = rollback(&app, None).await;
    left(&ready, "Cache", "port", &[("second", "current")], &newer).await;
    left(&ready, "Dana", "desk", &[], &newer).await;
    let older = rollback(&app, None).await;
    left(&ready, "Cache", "port", &[("second", "current")], &older).await;
    assert_eq!(outcome(&older, "port"), "skipped:also_written_elsewhere");
    let (rows, _) = details(&older);
    assert_eq!(rows.len(), 1, "{older}");
    assert!(older["details"][0]["why"].is_string(), "{older}");
}

/// A run under another: undoing the newer one, which had only confirmed or
/// replaced the older one's values, is no later write for the older one.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn undoing_two_runs_in_turn_undoes_both() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    let texts = [
        "Dana is in payments.",
        "Dana is still in payments, desk nine.",
    ];
    for text in texts {
        note(&svc, &ready, text, "conversation").await;
    }
    pass_over(
        &svc,
        &ready,
        &[texts[0]],
        &[
            said("Dana", "team", "payments", 0.8, Some(0)),
            said("Dana", "desk", "twelve", 0.8, None),
            op("Dana", "skills", "Rust", "add", 0),
        ],
        &[],
    )
    .await;
    pass_over(
        &svc,
        &ready,
        &[texts[1]],
        &[
            said("Dana", "team", "payments", 0.8, Some(0)),
            said("Dana", "desk", "nine", 0.8, Some(0)),
            op("Dana", "skills", "Rust", "add", 0),
        ],
        &[],
    )
    .await;
    let newer = rollback(&app, None).await;
    left(&ready, "Dana", "team", &[("payments", "current")], &newer).await;
    left(&ready, "Dana", "desk", &[("twelve", "current")], &newer).await;
    left(&ready, "Dana", "skills", &[("Rust", "current")], &newer).await;
    let older = rollback(&app, None).await;
    left(&ready, "Dana", "team", &[("billing", "current")], &older).await;
    left(&ready, "Dana", "desk", &[], &older).await;
    left(&ready, "Dana", "skills", &[], &older).await;
}

/// A third value parked against the dream's after the dream is still
/// parked once the old value is back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_contender_parked_after_the_dream() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    let text = "Dana moved to the payments team.";
    note(&svc, &ready, text, "conversation").await;
    pass_over(
        &svc,
        &ready,
        &[text],
        &[said("Dana", "team", "payments", 0.9, Some(0))],
        &[],
    )
    .await;
    fact(&app, "Dana", "team", "ledger", None).await;
    before(
        &ready,
        "Dana",
        "team",
        vec![
            scalar("payments", &["user"], &["user"]),
            contender("ledger", &["agent"]),
        ],
    );
    let rolled = rollback(&app, None).await;
    left(
        &ready,
        "Dana",
        "team",
        &[("billing", "current"), ("ledger", "contested")],
        &rolled,
    )
    .await;
}

/// The value the dream replaced, parked against the dream's since: the undo
/// makes it current and it is not parked beside itself.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_settles_a_contender_that_is_the_old_value() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    pass_over(
        &svc,
        &ready,
        &[],
        &[said("Dana", "team", "payments", 0.9, None)],
        &[],
    )
    .await;
    let args = json!({"entity": "Dana", "attribute": "team", "value": "billing",
                      "confidence": 0.3});
    let out = tool(&app, "memory_fact_set", args).await;
    assert_eq!(out["action"], "contested", "{out}");
    let rolled = rollback(&app, None).await;
    left(&ready, "Dana", "team", &[("billing", "current")], &rolled).await;
}

/// A newer dream finished between a failed undo and the next one: the older
/// run is still refused by name, and is finished once the newer is undone.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_unfinished_undo_is_finished_after_a_newer_dream_is_undone() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "old", None).await;
    fact(&app, "Dana", "desk", "old", None).await;
    let first = [
        said("Dana", "team", "new", 0.8, None),
        said("Dana", "desk", "new", 0.8, None),
    ];
    let older = pass_over(&svc, &ready, &[], &first, &[]).await;
    sql(
        &ready,
        "CREATE FUNCTION undo_fails() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF NEW.attribute = 'team' THEN RAISE EXCEPTION 'fixture failure'; END IF; \
         RETURN NEW; END $$; \
         CREATE TRIGGER undo_fails BEFORE INSERT ON facts \
         FOR EACH ROW EXECUTE FUNCTION undo_fails()",
    )
    .await;
    let failed = rollback(&app, None).await;
    assert_eq!(failed["finished"], false, "{failed}");
    left(&ready, "Dana", "desk", &[("old", "current")], &failed).await;
    left(&ready, "Dana", "team", &[("new", "current")], &failed).await;
    sql(
        &ready,
        "DROP TRIGGER undo_fails ON facts; DROP FUNCTION undo_fails()",
    )
    .await;

    let second = [
        said("Dana", "desk", "newer", 0.8, None),
        said("Dana", "floor", "three", 0.8, None),
    ];
    let newer = pass_over(&svc, &ready, &[], &second, &[]).await;
    let refused = rollback(&app, Some(json!(older))).await;
    assert_eq!(refused["error"], "stale_run_id", "{refused}");
    assert_eq!(refused["latest"], newer, "{refused}");
    let undone = rollback(&app, Some(json!(newer))).await;
    left(&ready, "Dana", "desk", &[("old", "current")], &undone).await;
    left(&ready, "Dana", "floor", &[], &undone).await;
    let rolled = rollback(&app, Some(json!(older))).await;
    assert_eq!(rolled["done_by_an_earlier_undo"], 1, "{rolled}");
    left(&ready, "Dana", "desk", &[("old", "current")], &rolled).await;
    left(&ready, "Dana", "team", &[("old", "current")], &rolled).await;
    for run in [older, newer] {
        assert_eq!(run_status(&ready, run).await, ("rolled_back".into(), true));
    }
}

/// Members: one the dream added and somebody added again stays; a slot the
/// dream emptied and somebody then gave a single value stays that value.
/// Near misses: the member only the dream added, and the list it only took
/// a member from.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_members_and_values_written_after_the_dream() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    member(&app, "Dana", "skills", "SQL").await;
    member(&app, "Dana", "badge", "green").await;
    member(&app, "Dana", "tools", "awk").await;
    let text = "Dana knows Rust and Go; the green badge and awk are gone.";
    note(&svc, &ready, text, "conversation").await;
    pass_over(
        &svc,
        &ready,
        &[text],
        &[
            op("Dana", "skills", "Rust", "add", 0),
            op("Dana", "skills", "Go", "add", 0),
            op("Dana", "badge", "green", "remove", 0),
            op("Dana", "tools", "awk", "remove", 0),
        ],
        &[],
    )
    .await;
    member(&app, "Dana", "skills", "Rust").await;
    left(&ready, "Dana", "badge", &[], &json!("before")).await;
    fact(&app, "Dana", "badge", "red", Some("user")).await;

    let rolled = rollback(&app, None).await;
    left(
        &ready,
        "Dana",
        "skills",
        &[("SQL", "current"), ("Rust", "current")],
        &rolled,
    )
    .await;
    left(&ready, "Dana", "badge", &[("red", "current")], &rolled).await;
    left(&ready, "Dana", "tools", &[("awk", "current")], &rolled).await;
}

/// A slot deleted after the dream stays deleted: the undo does not write
/// the old value back into it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_does_not_bring_back_a_slot_deleted_after_the_dream() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    fact(&app, "Dana", "desk", "four", None).await;
    member(&app, "Dana", "tools", "awk").await;
    let text = "awk is gone from Dana's tools.";
    note(&svc, &ready, text, "conversation").await;
    pass_over(
        &svc,
        &ready,
        &[text],
        &[
            said("Dana", "team", "payments", 0.8, None),
            said("Dana", "desk", "twelve", 0.8, None),
            op("Dana", "tools", "awk", "remove", 0),
        ],
        &[],
    )
    .await;
    for attribute in ["team", "tools"] {
        let args = json!({"scope": "fact", "entity": "Dana", "attribute": attribute});
        let out = tool(&app, "memory_forget", args).await;
        assert!(out.get("error").is_none(), "{out}");
    }
    let rolled = rollback(&app, None).await;
    left(&ready, "Dana", "team", &[], &rolled).await;
    left(&ready, "Dana", "tools", &[], &rolled).await;
    left(&ready, "Dana", "desk", &[("four", "current")], &rolled).await;
}
