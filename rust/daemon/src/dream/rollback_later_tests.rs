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
    fail_slot(&ready, "team").await;
    let failed = rollback(&app, None).await;
    assert_eq!(failed["finished"], false, "{failed}");
    left(&ready, "Dana", "desk", &[("old", "current")], &failed).await;
    left(&ready, "Dana", "team", &[("new", "current")], &failed).await;
    mend_slot(&ready).await;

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

/// A note the user stored after the dream says the dream's own value and is
/// promoted (`memory.cortex.auto_promote`). The next dream pulls that note
/// and confirms the value, so its journal cites the note too. Undoing both
/// dreams leaves the value. The near miss is the value only the dreams said.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_value_a_promoted_note_said_again() {
    let (svc, ready) = fixture_service_with(|c| c.memory.cortex_auto_promote = true).await;
    let app = app(&svc);
    let first = "The vet saw Jacque on Monday.";
    let again = "I have a Ragdoll cat named Jacque";
    note(&svc, &ready, first, "conversation").await;
    let claims = [
        said("Jacque", "type", "cat", 0.8, Some(0)),
        said("Dana", "desk", "12", 0.8, Some(0)),
    ];
    pass_over(&svc, &ready, &[first], &claims, &[]).await;
    note(&svc, &ready, again, "conversation").await;
    let slot = crate::stores::cortex::slot_key("Jacque", "type");
    let marks = ready
        .cortex
        .snapshot()
        .records
        .iter()
        .find(|r| r.key == slot)
        .map(|r| r.provenance.clone())
        .unwrap();
    assert!(
        marks.contains(&"conversation".to_string()),
        "the note was not promoted: {marks:?}"
    );
    pass_over(&svc, &ready, &[again], &claims, &[]).await;
    let newer = rollback(&app, None).await;
    left(&ready, "Jacque", "type", &[("cat", "current")], &newer).await;
    let older = rollback(&app, None).await;
    left(&ready, "Jacque", "type", &[("cat", "current")], &older).await;
    left(&ready, "Dana", "desk", &[], &older).await;
    assert_eq!(outcome(&older, "type"), "skipped:also_written_elsewhere");
}

/// The dream makes an agent's parked value current and then a list of it;
/// the agent adds that value to the list again. The undo takes the list
/// apart and leaves the value. The near miss is the list nobody touched.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_member_said_again_through_the_unwinding() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let text = "Cache ports and hosts: second, and third as well.";
    for attribute in ["port", "host"] {
        fact(&app, "Cache", attribute, "first", None).await;
        let args = json!({"entity": "Cache", "attribute": attribute, "value": "second",
                          "confidence": 0.3});
        let out = tool(&app, "memory_fact_set", args).await;
        assert_eq!(out["action"], "contested", "{out}");
    }
    note(&svc, &ready, text, "conversation").await;
    pass_over(
        &svc,
        &ready,
        &[text],
        &[
            said("Cache", "port", "second", 0.9, None),
            op("Cache", "port", "third", "add", 0),
            said("Cache", "host", "second", 0.9, None),
            op("Cache", "host", "third", "add", 0),
        ],
        &[],
    )
    .await;
    member(&app, "Cache", "port", "second").await;
    let rolled = rollback(&app, None).await;
    left(&ready, "Cache", "port", &[("second", "current")], &rolled).await;
    left(
        &ready,
        "Cache",
        "host",
        &[("first", "current"), ("second", "contested")],
        &rolled,
    )
    .await;
}

/// The old value said again after the dream, with a label of its own: the
/// undo adds the backing it had before and leaves the rest of that write.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_leaves_the_old_value_as_it_was_said_again() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Proxy", "port", "8080", None).await;
    pass_over(
        &svc,
        &ready,
        &[],
        &[said("Proxy", "port", "9090", 0.9, None)],
        &[],
    )
    .await;
    let args = json!({"entity": "Proxy", "attribute": "port", "value": "8080",
                      "origin": "user", "authority": "directive",
                      "distortion_tolerance": "constraint"});
    let out = tool(&app, "memory_fact_set", args).await;
    assert_eq!(out["action"], "superseded", "{out}");
    let current = || {
        let slot = crate::stores::cortex::slot_key("Proxy", "port");
        let snap = ready.cortex.snapshot();
        let r = &snap.records[snap.current[&slot]];
        (
            r.value.clone(),
            r.authority.clone(),
            r.distortion_tolerance.clone(),
            r.writer_id.clone(),
            r.valid_time,
            r.confidence,
        )
    };
    let said_again = current();
    assert_eq!(said_again.2.as_deref(), Some("constraint"));
    let rolled = rollback(&app, None).await;
    assert_eq!(current(), said_again, "{rolled}");
    holds(
        &ready,
        "Proxy",
        "port",
        vec![scalar("8080", &["agent", "user"], &[])],
        &rolled,
    )
    .await;
}

/// Two notes park the same value in one dream and nobody writes after it:
/// the answer does not speak of a later write.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_names_a_later_write_only_where_there_is_one() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Alice", "role", "billing lead", Some("user")).await;
    fact(&app, "Alice", "desk", "four", Some("user")).await;
    let claims = [
        said("Alice", "role", "billing manager", 0.8, None),
        said("Alice", "role", "billing manager", 0.8, None),
        said("Alice", "desk", "twelve", 0.8, None),
    ];
    pass_over(&svc, &ready, &[], &claims, &[]).await;
    fact(&app, "Alice", "desk", "nine", None).await;
    let rolled = rollback(&app, None).await;
    let (rows, _) = details(&rolled);
    let got: Vec<(&str, &str)> = rows.iter().map(|r| (r.0.as_str(), r.2.as_str())).collect();
    assert_eq!(
        got,
        [
            ("desk", "skipped:superseded_by_later"),
            ("role", "reverted"),
            ("role", "skipped:already_gone"),
        ],
        "{rolled}"
    );
}

/// A slot deleted after one dream and filled again by the next: undoing
/// both leaves it empty.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_does_not_bring_back_a_deleted_slot_a_newer_dream_filled() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    let claims = [said("Dana", "team", "payments", 0.8, None)];
    pass_over(&svc, &ready, &[], &claims, &[]).await;
    let args = json!({"scope": "fact", "entity": "Dana", "attribute": "team"});
    let out = tool(&app, "memory_forget", args).await;
    assert!(out.get("error").is_none(), "{out}");
    pass_over(&svc, &ready, &[], &claims, &[]).await;
    let newer = rollback(&app, None).await;
    left(&ready, "Dana", "team", &[], &newer).await;
    let older = rollback(&app, None).await;
    left(&ready, "Dana", "team", &[], &older).await;
    assert_eq!(older["details"], json!([]), "{older}");
}

/// An agent's parked value which a dream made current, a newer dream
/// replaced and the agent then set again. Undoing both dreams leaves it. The
/// near miss is the value nobody set again: it is parked as before.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_value_set_again_after_a_newer_dream_replaced_it() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for attribute in ["port", "host"] {
        fact(&app, "Cache", attribute, "first", None).await;
        let args = json!({"entity": "Cache", "attribute": attribute, "value": "second",
                          "confidence": 0.3});
        let out = tool(&app, "memory_fact_set", args).await;
        assert_eq!(out["action"], "contested", "{out}");
    }
    for (value, sure) in [("second", 0.9), ("third", 0.95)] {
        let claims = ["port", "host"].map(|a| said("Cache", a, value, sure, None));
        pass_over(&svc, &ready, &[], &claims, &[]).await;
        for attribute in ["port", "host"] {
            let held = values(&ready, "Cache", attribute);
            assert_eq!(held, [(value.to_string(), "current".to_string())]);
        }
    }
    let args = json!({"entity": "Cache", "attribute": "port", "value": "second",
                      "origin": "user", "confidence": 0.95});
    let out = tool(&app, "memory_fact_set", args).await;
    assert_eq!(out["action"], "superseded", "{out}");
    let newer = rollback(&app, None).await;
    for attribute in ["port", "host"] {
        left(&ready, "Cache", attribute, &[("second", "current")], &newer).await;
    }
    let older = rollback(&app, None).await;
    left(&ready, "Cache", "port", &[("second", "current")], &older).await;
    assert_eq!(outcome(&older, "port"), "skipped:also_written_elsewhere");
    left(
        &ready,
        "Cache",
        "host",
        &[("first", "current"), ("second", "contested")],
        &older,
    )
    .await;
}

/// With traces off a note promoted onto the dream's value leaves only its
/// name there, or `note` when it has none. A newer dream then replaced the
/// value and was undone, and compaction took what that dream had displaced:
/// the older dream's undo still leaves the value. The near miss is the value
/// no note said.
async fn an_undo_keeps_what_a_note_said(source: &str) {
    let (svc, ready) = fixture_service_with(|c| {
        c.memory.cortex_auto_promote = true;
        c.memory.traces_enabled = false;
    })
    .await;
    let app = app(&svc);
    let dream = |value: &'static str, desk: &'static str| {
        let claims = [
            said("Jacque", "type", value, 0.9, None),
            said("Dana", "desk", desk, 0.9, None),
        ];
        let (svc, ready) = (&svc, &ready);
        async move { pass_over(svc, ready, &[], &claims, &[]).await }
    };
    dream("cat", "12").await;
    note(&svc, &ready, "I have a Ragdoll cat named Jacque", source).await;
    dream("dog", "13").await;
    left(
        &ready,
        "Jacque",
        "type",
        &[("dog", "current")],
        &json!(source),
    )
    .await;
    let newer = rollback(&app, None).await;
    left(&ready, "Jacque", "type", &[("cat", "current")], &newer).await;
    {
        let _ws = ready.write.lock().await;
        let replayable = crate::dream::rollback::replayable_windows(&ready)
            .await
            .unwrap();
        let later = now() + 31.0 * 86400.0;
        let purged = ready
            .cortex
            .write(|s| s.compact(0, 30.0, later, &replayable, None));
        assert!(purged >= 2, "nothing was compacted: {purged}");
        crate::fact_set::save_cortex(&svc, &ready).await.unwrap();
    }
    let older = rollback(&app, None).await;
    left(&ready, "Jacque", "type", &[("cat", "current")], &older).await;
    assert_eq!(outcome(&older, "type"), "skipped:also_written_elsewhere");
    left(&ready, "Dana", "desk", &[], &older).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_value_a_note_said_whose_history_is_compacted() {
    an_undo_keeps_what_a_note_said("agent").await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_keeps_a_value_a_nameless_note_said() {
    an_undo_keeps_what_a_note_said("").await;
}

/// An undo failed at a slot; a newer dream then confirmed that slot's value
/// and was undone, and the retention prune took that dream's journal. The
/// next undo still knows the value as the dream's.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_unfinished_undo_does_not_need_a_pruned_dreams_journal() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let run_id = three_slots(&svc, &ready, &app).await;
    fail_slot(&ready, "office").await;
    let failed = undo(&svc, &ready).await.unwrap();
    assert_eq!(failed["finished"], false, "{failed}");
    mend_slot(&ready).await;
    let again = [said("Dana", "office", "new", 0.8, None)];
    let confirmed = pass_over(&svc, &ready, &[], &again, &[]).await;
    rollback(&app, Some(json!(confirmed))).await;
    let other = [said("Bob", "drink", "coffee", 0.8, None)];
    let last = pass_over(&svc, &ready, &[], &other, &[]).await;
    let pruned = crate::maintenance::prune_runs(ready.storage.client(), 1, now()).await;
    assert_eq!(pruned.unwrap(), 1);
    rollback(&app, Some(json!(last))).await;
    let rolled = rollback(&app, Some(json!(run_id))).await;
    left(&ready, "Dana", "office", &[("old", "current")], &rolled).await;
    assert_eq!(outcome(&rolled, "office"), "reverted", "{rolled}");
}

/// A dream replaced two facts and took a member; its note was then corrected.
/// What the undo puts back did not come from that note, so it carries no
/// `re_verify`; nor does the old value the user had set again before the undo.
/// The near miss is a value whose own note is corrected after the undo.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_puts_no_corrected_source_on_the_old_value() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let own = "Dana's team is billing.";
    note(&svc, &ready, own, "agent").await;
    let first = [said("Dana", "team", "billing", 0.8, Some(0))];
    pass_over(&svc, &ready, &[own], &first, &[]).await;
    fact(&app, "Dana", "office", "Sydney", None).await;
    member(&app, "Dana", "skills", "Rust").await;
    member(&app, "Dana", "skills", "Go").await;
    let text = "Dana went to payments in Perth and no longer writes Go.";
    note(&svc, &ready, text, "agent").await;
    let claims = [
        said("Dana", "team", "payments", 0.9, Some(0)),
        said("Dana", "office", "Perth", 0.9, Some(0)),
        op("Dana", "skills", "Go", "remove", 0),
    ];
    pass_over(&svc, &ready, &[text], &claims, &[]).await;
    fact(&app, "Dana", "office", "Sydney", Some("user")).await;
    let correct = |old: &'static str, new: &'static str| {
        let app = &app;
        async move {
            let args = json!({"old_text": old, "new_text": new});
            let out = tool(app, "memory_supersede", args).await;
            assert_eq!(out["error"], Value::Null, "{out}");
        }
    };
    let flagged = |attribute: &'static str| {
        let app = &app;
        async move {
            let args = json!({"entity": "Dana", "attribute": attribute});
            let out = tool(app, "memory_fact_get", args).await;
            (out["record"]["re_verify"] == true, out)
        }
    };
    correct(text, "Dana has not moved.").await;
    let (warned, out) = flagged("team").await;
    assert!(warned, "the dream's own value is not flagged: {out}");

    let rolled = rollback(&app, None).await;
    left(&ready, "Dana", "team", &[("billing", "current")], &rolled).await;
    left(&ready, "Dana", "office", &[("Sydney", "current")], &rolled).await;
    let both = [("Go", "current"), ("Rust", "current")];
    left(&ready, "Dana", "skills", &both, &rolled).await;
    for attribute in ["team", "office", "skills"] {
        let (warned, out) = flagged(attribute).await;
        assert!(!warned, "{attribute}: {out}");
    }
    correct(own, "Dana's team is ledger.").await;
    let (warned, out) = flagged("team").await;
    assert!(warned, "a correction of its own note is not seen: {out}");
}

/// An undo failed at the slot whose old value came from a note forgotten
/// since, a later dream failed, and compaction ran. Once that failed run is
/// off the record the undo is finished, and the forgotten value stays gone.
/// The near miss is a slot whose old value was not forgotten.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_unfinished_undo_keeps_its_history_behind_a_failed_dream() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let text = "Dana's office is in Sydney.";
    note(&svc, &ready, text, "agent").await;
    let first = [said("Dana", "office", "Sydney", 0.8, Some(0))];
    pass_over(&svc, &ready, &[text], &first, &[]).await;
    fact(&app, "Dana", "desk", "twelve", None).await;
    let later = "Dana moved to Perth and desk thirteen.";
    note(&svc, &ready, later, "agent").await;
    let claims = [
        said("Dana", "office", "Perth", 0.9, Some(0)),
        said("Dana", "desk", "thirteen", 0.9, Some(0)),
    ];
    let run_id = pass_over(&svc, &ready, &[later], &claims, &[]).await;
    sql(
        &ready,
        "CREATE FUNCTION undo_fails() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         RAISE EXCEPTION 'fixture failure'; END $$; \
         CREATE TRIGGER undo_fails BEFORE INSERT ON facts \
         FOR EACH ROW EXECUTE FUNCTION undo_fails()",
    )
    .await;
    let failed = undo(&svc, &ready).await.unwrap();
    assert_eq!(failed["finished"], false, "{failed}");
    mend_slot(&ready).await;
    let out = tool(
        &app,
        "memory_forget",
        json!({"scope": "memory", "text": text}),
    )
    .await;
    assert_eq!(out["error"], Value::Null, "{out}");

    assert_eq!(
        crate::store::gate_tests::count(
            &ready,
            "SELECT count(*) FROM dream_run_slots WHERE prev_value='Sydney' OR new_value='Sydney'"
        )
        .await,
        0
    );
    let broken = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    finish_run_row(&ready, broken, "failed", Some(0.0), 0, json!({}))
        .await
        .unwrap();

    {
        let _ws = ready.write.lock().await;
        let replayable = crate::dream::rollback::replayable_windows(&ready)
            .await
            .unwrap();
        let later = now() + 31.0 * 86400.0;
        ready
            .cortex
            .write(|s| s.compact(0, 30.0, later, &replayable, None));
        crate::fact_set::save_cortex(&svc, &ready).await.unwrap();
    }
    let other = [said("Bob", "drink", "coffee", 0.8, None)];
    let last = pass_over(&svc, &ready, &[], &other, &[]).await;
    crate::maintenance::prune_runs(ready.storage.client(), 1, now())
        .await
        .unwrap();
    rollback(&app, Some(json!(last))).await;
    let rolled = rollback(&app, Some(json!(run_id))).await;
    assert_eq!(outcome(&rolled, "office"), "partial:source_forgotten");
    left(&ready, "Dana", "office", &[], &rolled).await;
    left(&ready, "Dana", "desk", &[("twelve", "current")], &rolled).await;
}

/// A parked value one dream made current, a second replaced (and was undone)
/// and a third took out of the list it made of the slot. Undoing the third
/// and the first puts the slot back as it was: nobody said the value again.
/// The near miss is the slot where an agent did, before the third dream.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_value_put_back_and_then_made_a_list_entry_looks_no_newer() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for attribute in ["port", "host"] {
        fact(&app, "Cache", attribute, "first", None).await;
        let args = json!({"entity": "Cache", "attribute": attribute, "value": "second",
                          "confidence": 0.3});
        let out = tool(&app, "memory_fact_set", args).await;
        assert_eq!(out["action"], "contested", "{out}");
    }
    for (value, sure) in [("second", 0.9), ("third", 0.95)] {
        let claims = ["port", "host"].map(|a| said("Cache", a, value, sure, None));
        pass_over(&svc, &ready, &[], &claims, &[]).await;
    }
    let second = rollback(&app, None).await;
    for attribute in ["port", "host"] {
        left(
            &ready,
            "Cache",
            attribute,
            &[("second", "current")],
            &second,
        )
        .await;
    }
    fact(&app, "Cache", "host", "second", None).await;
    let text = "The cache has a fourth address and lost the second.";
    note(&svc, &ready, text, "agent").await;
    let claims = [
        op("Cache", "port", "fourth", "add", 0),
        op("Cache", "port", "second", "remove", 0),
        op("Cache", "host", "fourth", "add", 0),
        op("Cache", "host", "second", "remove", 0),
    ];
    pass_over(&svc, &ready, &[text], &claims, &[]).await;
    for attribute in ["port", "host"] {
        left(
            &ready,
            "Cache",
            attribute,
            &[("fourth", "current")],
            &second,
        )
        .await;
    }
    let third = rollback(&app, None).await;
    for attribute in ["port", "host"] {
        left(&ready, "Cache", attribute, &[("second", "current")], &third).await;
    }
    let first = rollback(&app, None).await;
    left(&ready, "Cache", "host", &[("second", "current")], &first).await;
    assert_eq!(outcome(&first, "host"), "skipped:also_written_elsewhere");
    let want = [("first", "current"), ("second", "contested")];
    left(&ready, "Cache", "port", &want, &first).await;
}

/// Entries under `Violin` that an action supports, written as the Python daemon
/// left them, and the store read again as the next start reads it.
async fn entries_beside(ready: &Ready, attribute: &str, entries: &[&str]) {
    for entry in entries {
        let row = format!(
            "INSERT INTO facts (entity, attribute, entity_norm, attribute_norm, value, \
             value_norm, kind, status, confidence, support, provenance, asserted_at, \
             last_confirmed) VALUES ('Violin', '{attribute}', 'violin', '{attribute}', \
             '{entry}', '{entry}', 'member', 'current', 0.7, '[\"action\"]', '[]', 5, 5)"
        );
        sql(ready, &row).await;
    }
    let dim = ready.embedder.embedding_dim();
    let read = crate::stores::cortex::hydrate(ready.storage.client(), dim).await;
    ready.cortex.write(|c| {
        c.records = read.unwrap().records;
        c.reindex();
    });
}

/// A single value beside a list entry equal to it, as a bank the Python
/// daemon wrote can hold: put back there by an undo, or left so. The next add
/// makes one entry of the two, and the save of every later fact goes on.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_add_beside_a_value_and_its_equal_entry_keeps_every_save() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for attribute in ["undone", "left"] {
        fact(&app, "Violin", attribute, "Granite", None).await;
    }
    let claims = [said("Violin", "undone", "harbor", 0.95, None)];
    pass_over(&svc, &ready, &[], &claims, &[]).await;
    for attribute in ["undone", "left"] {
        entries_beside(&ready, attribute, &["granite", "maple"]).await;
    }
    let rolled = rollback(&app, None).await;
    assert_eq!(outcome(&rolled, "undone"), "reverted");
    for attribute in ["undone", "left"] {
        let both = ["Granite", "granite", "maple"].map(|v| (v, "current"));
        left(&ready, "Violin", attribute, &both, &rolled).await;
        member(&app, "Violin", attribute, "spruce").await;
        fact(&app, "Another fact", attribute, "saved", None).await;
        let one = ["granite", "maple", "spruce"].map(|v| (v, "current"));
        left(&ready, "Violin", attribute, &one, &rolled).await;
        left(
            &ready,
            "Another fact",
            attribute,
            &[("saved", "current")],
            &rolled,
        )
        .await;
        // The entry keeps who said either.
        let entries = stored(&ready, "Violin", attribute).await;
        assert!(
            entries.contains(&set_member("granite", &["action", "agent"], &[])),
            "{entries:?}"
        );
    }
}

/// The same pair and no other entry. A dream adds one, and the undo makes the
/// slot a single value again, with the tier somebody gave the entry directly.
/// A tier the entry had only from a dream goes: the undo reads those from the
/// single value it puts back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn undoing_an_add_beside_such_a_pair_keeps_the_value_and_who_said_it() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Violin", "wood", "Granite", None).await;
    entries_beside(&ready, "wood", &["granite"]).await;
    let text = "The violin is made of spruce too.";
    note(&svc, &ready, text, "agent").await;
    let claims = [op("Violin", "wood", "spruce", "add", 0)];
    pass_over(&svc, &ready, &[text], &claims, &[]).await;
    let list = ["granite", "spruce"].map(|v| (v, "current"));
    left(&ready, "Violin", "wood", &list, &json!("the dream")).await;
    let rolled = rollback(&app, None).await;
    assert_eq!(outcome(&rolled, "wood"), "reverted");
    let one = vec![scalar("Granite", &["action", "agent"], &[])];
    holds(&ready, "Violin", "wood", one, &rolled).await;
}

/// An undo leaves out a value whose note was forgotten and fails at another
/// slot. An empty failure does not prevent the retry. Advise no edit: `memory_history` still shows the forgotten value,
/// and a change named as failed may be done already.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_that_stays_open_advises_no_edit() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let text = "Dana's office is in Sydney.";
    note(&svc, &ready, text, "agent").await;
    let first = [said("Dana", "office", "Sydney", 0.8, Some(0))];
    pass_over(&svc, &ready, &[text], &first, &[]).await;
    fact(&app, "Dana", "desk", "twelve", None).await;
    let later = "Dana moved to Perth and desk thirteen.";
    note(&svc, &ready, later, "agent").await;
    let claims = [
        said("Dana", "office", "Perth", 0.9, Some(0)),
        said("Dana", "desk", "thirteen", 0.9, Some(0)),
    ];
    let run_id = pass_over(&svc, &ready, &[later], &claims, &[]).await;
    let args = json!({"scope": "memory", "text": text});
    let out = tool(&app, "memory_forget", args).await;
    assert_eq!(out["error"], Value::Null, "{out}");
    fail_slot(&ready, "desk").await;
    let open = undo(&svc, &ready).await.unwrap();
    mend_slot(&ready).await;
    assert_eq!(open["finished"], false, "{open}");
    assert_eq!(outcome(&open, "office"), "partial:source_forgotten");
    let desk = outcome(&open, "desk");
    assert!(desk.starts_with("partial:error:"), "{open}");

    assert_eq!(
        crate::store::gate_tests::count(
            &ready,
            "SELECT count(*) FROM dream_run_slots WHERE prev_value='Sydney' OR new_value='Sydney'"
        )
        .await,
        0
    );
    let broken = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    finish_run_row(&ready, broken, "failed", Some(0.0), 0, json!({}))
        .await
        .unwrap();
    let retry = rollback(&app, Some(json!(run_id))).await;
    assert_eq!(retry["empty_runs"], json!([broken]), "{retry}");
    assert_eq!(retry["reverted"], 1, "{retry}");
    let slot = json!({"entity": "Dana", "attribute": "office"});
    let history = tool(&app, "memory_history", slot).await;
    assert!(history.to_string().contains("Sydney"), "{history}");
    let next = open["next"].as_str().unwrap();
    assert!(next.contains("undo the newer dream first"), "{next}");
    for edit in ["memory_fact_set", "history", "partial:"] {
        assert!(!next.contains(edit), "{edit}: {next}");
    }
}

/// The retention prune while an undo is under way, and between a failed one
/// and the next: the run and its journal stay until it is undone, and go
/// then.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_retention_prune_leaves_a_run_whose_undo_has_begun() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let run_id = three_slots(&svc, &ready, &app).await;
    let prune = || crate::maintenance::prune_runs(ready.storage.client(), 0, now());
    fail_slot(&ready, "office").await;
    let (reached, go) = gap::install("rollback-read");
    let (failed, ()) = tokio::join!(undo(&svc, &ready), async {
        reached.notified().await;
        assert_eq!(prune().await.unwrap(), 0);
        go.notify_one();
    });
    let failed = failed.unwrap();
    assert_eq!(failed["finished"], false, "{failed}");
    assert_eq!(prune().await.unwrap(), 0);
    mend_slot(&ready).await;
    let rolled = rollback(&app, Some(json!(run_id))).await;
    for attribute in ["team", "office", "desk"] {
        left(&ready, "Dana", attribute, &[("old", "current")], &rolled).await;
    }
    assert_eq!(
        run_status(&ready, run_id).await,
        ("rolled_back".into(), true)
    );
    assert_eq!(prune().await.unwrap(), 1);
}

/// The audit rows of a slot are saved with it: an undo that dies after a
/// slot leaves no slot undone without them.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_saves_a_slots_audit_rows_with_the_slot() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    three_slots(&svc, &ready, &app).await;
    fail_slot(&ready, "office").await;
    let failed = undo(&svc, &ready).await.unwrap();
    assert_eq!(outcome(&failed, "desk"), "reverted", "{failed}");
    let log: Value = ready
        .storage
        .client()
        .query_one(
            "SELECT value FROM meta WHERE key = 'cortex_supersession_log'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let undone = |attribute: &str| {
        let rows = log.as_array().unwrap().iter();
        rows.filter(|r| r["attribute"] == attribute && r["new_value"] == "old")
            .count()
    };
    assert_eq!((undone("desk"), undone("team")), (1, 1), "{log}");
    assert_eq!(undone("office"), 0, "{log}");
}

/// The COMMIT of a slot took effect and its answer was lost: the undo
/// decides nothing more on its copy, and the next one reads the bank, finds
/// that slot done and does the rest.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_whose_commit_answer_is_lost_does_nothing_twice() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let run_id = three_slots(&svc, &ready, &app).await;
    let (reached, go) = gap::install("rollback-read");
    let (lost, ()) = tokio::join!(undo(&svc, &ready), async {
        reached.notified().await;
        crate::txn::lost_answer::arm(1);
        go.notify_one();
    });
    let lost = lost.unwrap();
    assert!(crate::txn::commit_outcome_unknown(), "{lost}");
    assert!(
        outcome(&lost, "desk").starts_with("partial:error:"),
        "{lost}"
    );
    for attribute in ["office", "team"] {
        assert_eq!(outcome(&lost, attribute), "partial:not_reached", "{lost}");
    }
    assert_eq!(
        (
            values(&ready, "Dana", "desk"),
            saved(&ready, "Dana", "desk").await
        ),
        (
            vec![("new".to_string(), "current".to_string())],
            vec![("old".to_string(), "current".to_string())]
        ),
        "the lost answer was not staged: {lost}"
    );
    let rolled = rollback(&app, Some(json!(run_id))).await;
    assert_eq!(rolled["done_by_an_earlier_undo"], 1, "{rolled}");
    for attribute in ["team", "office", "desk"] {
        left(&ready, "Dana", attribute, &[("old", "current")], &rolled).await;
    }
    assert_eq!(
        run_status(&ready, run_id).await,
        ("rolled_back".into(), true)
    );
}

/// The same at the last step: the run is marked, the answer says that this
/// is not confirmed, and following it undoes no older dream and asks for no
/// newer one to be undone.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_whose_last_answer_is_lost_does_not_reach_the_dream_before() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let kept = [said("Bob", "drink", "coffee", 0.8, None)];
    pass_over(&svc, &ready, &[], &kept, &[]).await;
    let claims = [said("Dana", "team", "payments", 0.8, None)];
    let run_id = pass_over(&svc, &ready, &[], &claims, &[]).await;
    let (reached, go) = gap::install("rollback-read");
    let (lost, ()) = tokio::join!(undo(&svc, &ready), async {
        reached.notified().await;
        // The slot's COMMIT, then the run's.
        crate::txn::lost_answer::arm(2);
        go.notify_one();
    });
    let lost = lost.unwrap();
    assert_eq!(lost["finished"], false, "{lost}");
    let next = lost["next"].as_str().unwrap();
    assert!(next.contains(&format!("run_id={run_id}")), "{lost}");
    assert_eq!(
        run_status(&ready, run_id).await,
        ("rolled_back".into(), true),
        "the lost answer was not staged: {lost}"
    );
    for newer in [None, Some(said("Bob", "food", "cake", 0.8, None))] {
        if let Some(claim) = newer {
            pass_over(&svc, &ready, &[], &[claim], &[]).await;
            left(&ready, "Bob", "food", &[("cake", "current")], &lost).await;
        }
        let again = rollback(&app, Some(json!(run_id))).await;
        assert_eq!(again["error"], "already_undone", "{again}");
        assert_eq!(again["run_id"], json!(run_id), "{again}");
        left(&ready, "Bob", "drink", &[("coffee", "current")], &again).await;
        left(&ready, "Dana", "team", &[], &again).await;
    }
    let stale = rollback(&app, Some(json!(run_id - 1))).await;
    assert_eq!(stale["error"], "stale_run_id", "{stale}");

    // The retention prune takes the run before anybody asks again. Runs that
    // are on record, or never were, answer as before.
    let latest = stale["latest"].as_i64().unwrap();
    let pruned = crate::maintenance::prune_runs(ready.storage.client(), 1, now()).await;
    assert_eq!(pruned.unwrap(), 2);
    let gone = rollback(&app, Some(json!(run_id))).await;
    assert_eq!(gone["error"], "run_not_on_record", "{gone}");
    assert_eq!(gone["run_id"], json!(run_id), "{gone}");
    assert_eq!(gone["latest"], Value::Null, "{gone}");
    assert!(next.contains("run_not_on_record"), "{next}");
    left(&ready, "Bob", "food", &[("cake", "current")], &gone).await;
    let never = rollback(&app, Some(json!(latest + 98))).await;
    assert_eq!(never["error"], "stale_run_id", "{never}");
}

/// A dream that replaced `old` by `new` in Dana's team, office and desk; the
/// undo takes them newest first. Returns the run.
async fn three_slots(svc: &Arc<Service>, ready: &Arc<Ready>, app: &crate::http::App) -> i64 {
    let slots = ["team", "office", "desk"];
    for attribute in slots {
        fact(app, "Dana", attribute, "old", None).await;
    }
    let claims = slots.map(|a| said("Dana", a, "new", 0.8, None));
    pass_over(svc, ready, &[], &claims, &[]).await
}

/// Every save of the slot `attribute` fails until [`mend_slot`].
async fn fail_slot(ready: &Ready, attribute: &str) {
    let text = format!(
        "CREATE FUNCTION undo_fails() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF NEW.attribute = '{attribute}' THEN RAISE EXCEPTION 'fixture failure'; END IF; \
         RETURN NEW; END $$; \
         CREATE TRIGGER undo_fails BEFORE INSERT ON facts \
         FOR EACH ROW EXECUTE FUNCTION undo_fails()"
    );
    sql(ready, &text).await;
}

async fn mend_slot(ready: &Ready) {
    sql(
        ready,
        "DROP TRIGGER undo_fails ON facts; DROP FUNCTION undo_fails()",
    )
    .await;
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

/// A list the user emptied by hand stays empty, just as one that still
/// has a member stays a list. Forgetting a dream's source is different.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_leaves_a_list_the_user_emptied_alone() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for attr in ["role", "team", "desk"] {
        fact(&app, "Dana", attr, "harbor", None).await;
    }
    let text = "Dana lives in Sydney.";
    note(&svc, &ready, text, "agent").await;
    let first = [said("Dana", "city", "Sydney", 0.8, Some(0))];
    pass_over(&svc, &ready, &[text], &first, &[]).await;
    let later = "Dana plays violin.";
    note(&svc, &ready, later, "agent").await;
    let changes =
        ["role", "team", "desk", "city"].map(|attr| said("Dana", attr, "violin", 0.9, Some(0)));
    let id = pass_over(&svc, &ready, &[later], &changes, &[]).await;
    // The user can replace the dream's value before converting the
    // replacement to a list. The empty list is theirs in either case.
    fact(&app, "Dana", "desk", "ledger", Some("user")).await;
    left(&ready, "Dana", "desk", &[("ledger", "current")], &json!(id)).await;
    for attr in ["role", "team", "desk", "city"] {
        member(&app, "Dana", attr, "scroll").await;
        let first = if attr == "desk" { "ledger" } else { "violin" };
        for item in [first, "scroll"] {
            if item == "scroll" && attr == "team" {
                continue;
            }
            let args = json!({"entity": "Dana", "attribute": attr, "member": item});
            let out = tool(&app, "memory_set_remove", args).await;
            assert_eq!(out["action"], "member_removed", "{out}");
        }
    }
    // Keep the reason for the skip without naming a forgotten value.
    let out = tool(&app, "memory_forget", json!({"scope":"memory","text":text})).await;
    assert_eq!(out["deleted_count"], 1, "{out}");
    let rolled = rollback(&app, Some(json!(id))).await;
    left(&ready, "Dana", "city", &[], &rolled).await;
    assert_eq!(outcome(&rolled, "city"), "skipped:already_gone");
    assert!(!rolled.to_string().contains("Sydney"), "{rolled}");
    left(&ready, "Dana", "role", &[], &rolled).await;
    left(&ready, "Dana", "desk", &[], &rolled).await;
    left(&ready, "Dana", "team", &[("scroll", "current")], &rolled).await;
    assert_eq!(outcome(&rolled, "team"), "skipped:superseded_by_later");
    for attr in ["role", "desk"] {
        assert_eq!(outcome(&rolled, attr), "skipped:already_gone");
    }
}

/// A hand-emptied list stays empty. An empty slot left by undoing a
/// replacement whose source was forgotten still has an older value.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn undo_does_not_mistake_an_undone_replacement_for_a_later_edit() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    let middle = "Dana has joined the payments team.";
    note(&svc, &ready, middle, "agent").await;
    let first = [said("Dana", "team", "payments", 0.9, Some(0))];
    let older = pass_over(&svc, &ready, &[middle], &first, &[]).await;
    let latest = "Dana moved to the shipping team.";
    note(&svc, &ready, latest, "agent").await;
    let second = [said("Dana", "team", "shipping", 0.95, Some(0))];
    let id = pass_over(&svc, &ready, &[latest], &second, &[]).await;
    left(
        &ready,
        "Dana",
        "team",
        &[("shipping", "current")],
        &json!(id),
    )
    .await;
    let out = tool(
        &app,
        "memory_forget",
        json!({"scope":"memory", "text":middle}),
    )
    .await;
    assert_eq!(out["error"], Value::Null, "{out}");
    let undone = rollback(&app, Some(json!(id))).await;
    assert_eq!(
        outcome(&undone, "team"),
        "partial:source_forgotten",
        "{undone}"
    );
    left(&ready, "Dana", "team", &[], &undone).await;
    let rolled = rollback(&app, Some(json!(older))).await;
    assert_eq!(outcome(&rolled, "team"), "reverted", "{rolled}");
    left(&ready, "Dana", "team", &[("billing", "current")], &rolled).await;
}

/// A newer dream converted the scalar to a list. Undoing it removes
/// its addition and restores the scalar. A direct removal in a second
/// slot also leaves the replacement present when the older undo starts.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undone_list_conversion_does_not_block_an_older_undo() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let attrs = ["team", "role"];
    for attr in attrs {
        fact(&app, "Dana", attr, "billing", None).await;
    }
    let first = attrs.map(|a| said("Dana", a, "payments", 0.9, None));
    let older = pass_over(&svc, &ready, &[], &first, &[]).await;
    let second = attrs.map(|a| (claim("Dana", a, "shipping", Some("add")), None));
    let id = pass_over(&svc, &ready, &[], &second, &[]).await;
    for attr in attrs {
        assert_eq!(ready.cortex.snapshot().members("Dana", attr).len(), 2);
    }
    let args = json!({"entity":"Dana", "attribute":"role", "member":"shipping"});
    let out = tool(&app, "memory_set_remove", args).await;
    assert_eq!(out["action"], "member_removed", "{out}");
    let newest = rollback(&app, Some(json!(id))).await;
    for attr in attrs {
        left(&ready, "Dana", attr, &[("payments", "current")], &newest).await;
    }
    let rolled = rollback(&app, Some(json!(older))).await;
    for attr in attrs {
        left(&ready, "Dana", attr, &[("billing", "current")], &rolled).await;
    }
}

/// A later dream can remove a member whose note disappears before undo.
/// Undoing the conversion leaves nothing but no one cleared the list.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dream_removing_a_member_does_not_count_as_a_hand_clear() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    let middle = "Dana has joined the payments team.";
    note(&svc, &ready, middle, "agent").await;
    let first = [said("Dana", "team", "payments", 0.9, Some(0))];
    let older = pass_over(&svc, &ready, &[middle], &first, &[]).await;
    let later = "Dana left payments and joined shipping.";
    note(&svc, &ready, later, "agent").await;
    let second = [
        (claim("Dana", "team", "shipping", Some("add")), Some(0)),
        (claim("Dana", "team", "payments", Some("remove")), Some(0)),
    ];
    let newer = pass_over(&svc, &ready, &[later], &second, &[]).await;
    left(
        &ready,
        "Dana",
        "team",
        &[("shipping", "current")],
        &json!(newer),
    )
    .await;
    let out = tool(
        &app,
        "memory_forget",
        json!({"scope":"memory", "text":middle}),
    )
    .await;
    assert_eq!(out["deleted_count"], 1, "{out}");
    let undone = rollback(&app, Some(json!(newer))).await;
    left(&ready, "Dana", "team", &[], &undone).await;
    let rolled = rollback(&app, Some(json!(older))).await;
    left(&ready, "Dana", "team", &[("billing", "current")], &rolled).await;
}

/// Hide a manual clear behind an insertion undone more recently or
/// let maintenance compact the history while the first run is undoable.
async fn clear_then_undo(compact: bool) {
    let f = crate::store::gate_tests::open(
        "list-clear",
        "memory:\n  cortex:\n    dream_slot_match_threshold: 0.0\ndream:\n  quarantine_low_trust: false\n",
    ).await;
    let (svc, ready, app) = (&f.svc, &f.ready, &f.app);
    fact(app, "Dana", "team", "billing", None).await;
    let first = [said("Dana", "team", "payments", 0.9, None)];
    let older = pass_over(svc, ready, &[], &first, &[]).await;
    member(app, "Dana", "team", "shipping").await;
    for item in ["shipping", "payments"] {
        let args = json!({"entity": "Dana", "attribute": "team", "member": item});
        let out = tool(app, "memory_set_remove", args).await;
        assert_eq!(out["action"], "member_removed", "{out}");
    }
    if compact {
        let _ws = ready.write.lock().await;
        let replayable = crate::dream::rollback::replayable_windows(ready)
            .await
            .unwrap();
        let later = now() + 31.0 * 86400.0;
        let purged = ready
            .cortex
            .write(|s| s.compact(0, 30.0, later, &replayable, None));
        assert!(purged > 0);
        crate::fact_set::save_cortex(svc, ready).await.unwrap();
    } else {
        let newer = pass_over(svc, ready, &[], &first, &[]).await;
        left(
            ready,
            "Dana",
            "team",
            &[("payments", "current")],
            &json!(newer),
        )
        .await;
        let undone = rollback(app, Some(json!(newer))).await;
        left(ready, "Dana", "team", &[], &undone).await;
    }
    let f = Box::pin(f.reopen()).await;
    let rolled = rollback(&f.app, Some(json!(older))).await;
    left(&f.ready, "Dana", "team", &[], &rolled).await;
    assert_eq!(outcome(&rolled, "team"), "skipped:already_gone");
    assert!(rolled["details"][0].get("previous_value").is_none());
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_hand_clear_survives_an_undone_insert() {
    Box::pin(clear_then_undo(false)).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_hand_clear_survives_compaction() {
    Box::pin(clear_then_undo(true)).await;
}

/// Removing two items by hand can leave the list nonempty until the
/// newer dream that supplied its remaining item is undone.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_direct_removal_counts_even_when_undo_takes_the_last_member() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    let first = [said("Dana", "team", "payments", 0.9, None)];
    let older = pass_over(&svc, &ready, &[], &first, &[]).await;
    member(&app, "Dana", "team", "shipping").await;
    let add = [(claim("Dana", "team", "support", Some("add")), None)];
    let newer = pass_over(&svc, &ready, &[], &add, &[]).await;
    for item in ["payments", "shipping"] {
        let args = json!({"entity":"Dana", "attribute":"team", "member":item});
        let out = tool(&app, "memory_set_remove", args).await;
        assert_eq!(out["action"], "member_removed", "{out}");
    }
    left(
        &ready,
        "Dana",
        "team",
        &[("support", "current")],
        &json!(newer),
    )
    .await;
    let undone = rollback(&app, Some(json!(newer))).await;
    left(&ready, "Dana", "team", &[], &undone).await;
    let rolled = rollback(&app, Some(json!(older))).await;
    left(&ready, "Dana", "team", &[], &rolled).await;
    let detail = &rolled["details"][0];
    assert_eq!(detail["entity"], "Dana");
    assert_eq!(detail["attribute"], "team");
    assert!(detail.get("previous_value").is_none());
    assert_eq!(detail["outcome"], "skipped:already_gone");
    assert!(
        detail["why"].as_str().unwrap().contains("removed"),
        "{rolled}"
    );
}

/// A direct removal before the replacement or in another slot cannot
/// stop undo after a forget. An older bank with no mark on its removed
/// members keeps the old behaviour too.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn only_a_recorded_direct_removal_here_after_the_replacement_counts() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let remove = |attr: &'static str, value: &'static str| {
        tool(
            &app,
            "memory_set_remove",
            json!({"entity":"Dana", "attribute":attr, "member":value}),
        )
    };
    member(&app, "Dana", "team", "shipping").await;
    assert_eq!(remove("team", "shipping").await["action"], "member_removed");
    let attrs = ["team", "office", "desk"];
    for attr in attrs {
        fact(&app, "Dana", attr, "billing", None).await;
    }
    let text = "Dana moved to payments.";
    note(&svc, &ready, text, "agent").await;
    let first = attrs.map(|a| said("Dana", a, "payments", 0.9, Some(0)));
    let id = pass_over(&svc, &ready, &[text], &first, &[]).await;
    member(&app, "Dana", "role", "shipping").await;
    assert_eq!(remove("role", "shipping").await["action"], "member_removed");
    member(&app, "Dana", "desk", "shipping").await;
    for item in ["shipping", "payments"] {
        assert_eq!(remove("desk", item).await["action"], "member_removed");
    }
    {
        let _ws = ready.write.lock().await;
        ready.cortex.write(|s| {
            // Reproduce the history an older daemon wrote.
            let mut changed = 0;
            for r in &mut s.records {
                if r.attribute == "desk" && r.status == "removed" {
                    let len = r.provenance.len();
                    r.provenance
                        .retain(|t| t != crate::stores::sources::REMOVED_BY_HAND);
                    changed += len - r.provenance.len();
                    s.dirty_slots.insert(r.key().clone());
                }
            }
            assert_eq!(changed, 2);
        });
        crate::fact_set::save_cortex(&svc, &ready).await.unwrap();
    }
    let out = tool(
        &app,
        "memory_forget",
        json!({"scope":"memory", "text":text}),
    )
    .await;
    assert_eq!(out["deleted_count"], 1, "{out}");
    for attr in attrs {
        left(&ready, "Dana", attr, &[], &out).await;
    }
    let rolled = rollback(&app, Some(json!(id))).await;
    for attr in attrs {
        left(&ready, "Dana", attr, &[("billing", "current")], &rolled).await;
    }
}

/// An older copy of the same text survives when the note behind the
/// displaced copy is forgotten. No value belongs in the skip message.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_skip_never_quotes_a_forgotten_value_with_an_older_copy() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "team", "billing", None).await;
    fact(&app, "Dana", "team", "shipping", None).await;
    left(
        &ready,
        "Dana",
        "team",
        &[("shipping", "current")],
        &json!("second"),
    )
    .await;
    let text = "Dana returned to billing.";
    note(&svc, &ready, text, "agent").await;
    let first = [said("Dana", "team", "billing", 0.9, Some(0))];
    let first_id = pass_over(&svc, &ready, &[text], &first, &[]).await;
    left(
        &ready,
        "Dana",
        "team",
        &[("billing", "current")],
        &json!(first_id),
    )
    .await;
    let later = "Dana is in payments.";
    note(&svc, &ready, later, "agent").await;
    let second = [said("Dana", "team", "payments", 0.95, Some(0))];
    let id = pass_over(&svc, &ready, &[later], &second, &[]).await;
    member(&app, "Dana", "team", "support").await;
    for item in ["payments", "support"] {
        let args = json!({"entity":"Dana", "attribute":"team", "member":item});
        let out = tool(&app, "memory_set_remove", args).await;
        assert_eq!(out["action"], "member_removed", "{out}");
    }
    let out = tool(
        &app,
        "memory_forget",
        json!({"scope":"memory", "text":text}),
    )
    .await;
    assert_eq!(out["deleted_count"], 1, "{out}");
    let rolled = rollback(&app, Some(json!(id))).await;
    left(&ready, "Dana", "team", &[], &rolled).await;
    assert_eq!(outcome(&rolled, "team"), "skipped:already_gone");
    for value in ["billing", "payments"] {
        assert!(!rolled.to_string().contains(value), "{rolled}");
    }
    assert!(
        rolled["details"][0]["why"]
            .as_str()
            .unwrap()
            .contains("memory_history"),
        "{rolled}"
    );
}

/// Refusing a journal row must refuse the write too (#2552). Re-reading the
/// same note then replaces south, so the next undo knows what to put back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_refused_journal_row_leaves_the_next_dream_the_original_value() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    fact(&app, "Dana", "office", "south", None).await;
    let text = "Dana's office moved north.";
    note(&svc, &ready, text, "agent").await;
    let id = start_run(&ready, 0.0, 1, "fixture").await.unwrap();
    let caller = caller();
    let mut broken = pass(&svc, &ready, &caller, id);
    let office = claim("Dana", "office", "north", None);
    refuse_journal(&ready).await;
    let result = broken
        .claim(&office, None, None, &HashSet::new(), &mut Vec::new())
        .await;
    allow_journal(&ready).await;
    assert!(result.is_err(), "the trigger did not refuse the write");
    broken.finish_run("failed", None).await;
    assert!(journal_rows(&ready, id).await.is_empty());
    let resident_before = values(&ready, "Dana", "office");
    let saved_before = saved(&ready, "Dana", "office").await;

    let retry = pass_over(&svc, &ready, &[text], &[(office, Some(0))], &[]).await;
    let rolled = rollback(&app, Some(json!(retry))).await;
    left(&ready, "Dana", "office", &[("south", "current")], &rolled).await;
    assert_eq!(resident_before, [("south".into(), "current".into())]);
    assert_eq!(saved_before, resident_before);
    assert_eq!(outcome(&rolled, "office"), "reverted");
}

async fn refuse_journal(ready: &Ready) {
    sql(
        ready,
        "CREATE FUNCTION refuse_row() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         RAISE EXCEPTION 'fixture journal failure'; END $$; \
         CREATE TRIGGER refuse_row BEFORE INSERT ON dream_run_slots \
         FOR EACH ROW EXECUTE FUNCTION refuse_row()",
    )
    .await;
}

async fn allow_journal(ready: &Ready) {
    sql(
        ready,
        "DROP TRIGGER refuse_row ON dream_run_slots; DROP FUNCTION refuse_row()",
    )
    .await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_refused_journal_row_saves_neither_member_changes_nor_events() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    member(&app, "Dana", "skills", "Rust").await;
    let id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let caller = caller();
    let mut broken = pass(&svc, &ready, &caller, id);
    refuse_journal(&ready).await;
    for (value, op) in [("Go", "add"), ("Rust", "remove")] {
        let change = claim("Dana", "skills", value, Some(op));
        let result = broken
            .claim(&change, None, None, &HashSet::new(), &mut Vec::new())
            .await;
        assert!(result.is_err(), "{op} did not reach the journal");
    }
    let (ev, _) = event("Moved office", "Dana", 0);
    assert!(broken.write_event(&ev, None).await.is_err());
    allow_journal(&ready).await;
    broken.finish_run("failed", None).await;
    assert!(journal_rows(&ready, id).await.is_empty());
    assert_eq!(chronicle_rows(&ready).await, 0);
    left(
        &ready,
        "Dana",
        "skills",
        &[("Rust", "current")],
        &Value::Null,
    )
    .await;
}

/// The repeat of an undo says where an earlier dream's changes are seen.
/// It is all that a caller gets who lost the first answer with its hint.
fn names_the_run_list(answer: &Value) -> bool {
    let detail = answer["detail"].as_str().unwrap_or_default();
    detail.contains("memory_dream(action=\"runs\")")
}

/// A failed pass wrote the very slot an older undo could not save. A
/// later pass only confirmed it. Each must be undone in order, and the
/// older undo must leave a change made after its first attempt alone.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_failed_dream_can_be_undone_to_finish_an_older_undo() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let older = three_slots(&svc, &ready, &app).await;
    fail_slot(&ready, "office").await;
    let open = rollback(&app, Some(json!(older))).await;
    mend_slot(&ready).await;
    assert_eq!(open["finished"], false, "{open}");
    fact(&app, "Dana", "desk", "mine", Some("user")).await;

    let id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let caller = caller();
    let mut broken = pass(&svc, &ready, &caller, id);
    let change = claim("Dana", "office", "third", None);
    broken
        .claim(&change, None, None, &HashSet::new(), &mut Vec::new())
        .await
        .unwrap();
    broken.finish_run("failed", None).await;
    let confirmation = pass_over(&svc, &ready, &[], &[(change, None)], &[]).await;
    let later = pass_over(&svc, &ready, &[], &[], &[]).await;
    let first = rollback(&app, Some(json!(later))).await;
    assert_eq!(first["run_id"], later, "{first}");
    assert!(first.get("hint").is_none(), "{first}");
    let confirmed = rollback(&app, Some(json!(confirmation))).await;
    assert!(
        confirmed["hint"]
            .as_str()
            .unwrap()
            .contains("memory_dream(action=\"runs\")"),
        "{confirmed}"
    );
    let history = tool(&app, "memory_dream", json!({"action":"runs"})).await;
    assert!(
        history["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == id && r["status"] == "failed"),
        "{history}"
    );
    left(
        &ready,
        "Dana",
        "office",
        &[("third", "current")],
        &confirmed,
    )
    .await;
    // The intervening confirmation is gone now. Losing the reply
    // for the later run must not introduce a new recommendation.
    let again = rollback(&app, Some(json!(later))).await;
    assert_eq!(again["error"], "already_undone", "{again}");
    assert!(again.get("earlier_run").is_none(), "{again}");
    assert!(names_the_run_list(&again), "{again}");
    let repeat = rollback(&app, Some(json!(confirmation))).await;
    assert_eq!(repeat["error"], "already_undone", "{repeat}");
    assert!(repeat.get("earlier_run").is_none(), "{repeat}");
    assert!(names_the_run_list(&repeat), "{repeat}");
    let stale = rollback(&app, Some(json!(older))).await;
    assert_eq!(stale["error"], "stale_run_id", "{stale}");
    assert_eq!(stale["latest"], id, "{stale}");
    let undone = rollback(&app, None).await;
    assert_eq!(undone["run_id"], id, "{undone}");
    left(&ready, "Dana", "office", &[("new", "current")], &undone).await;
    let done = rollback(&app, Some(json!(older))).await;
    assert_eq!(done["done_by_an_earlier_undo"], 2, "{done}");
    left(&ready, "Dana", "office", &[("old", "current")], &done).await;
    left(&ready, "Dana", "desk", &[("mine", "current")], &done).await;
}

/// The writer has returned, but the dream has not yet counted the add.
/// The member already carries a hand mark from a parked alternative, so
/// the only way to tell the later hand add is by the time of the write.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_hand_add_just_after_the_dreams_add_is_later_than_its_journal_row() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    for attr in ["skills", "languages"] {
        fact(&app, "Dana", attr, "Go", None).await;
        let args = json!({"entity": "Dana", "attribute": attr, "value": "Rust", "confidence": 0.3});
        let out = tool(&app, "memory_fact_set", args).await;
        assert_eq!(out["action"], "contested", "{out}");
    }
    let changes =
        ["skills", "languages"].map(|attr| (claim("Dana", attr, "Rust", Some("add")), None));
    let (reached, go) = gap::install("member-written");
    let (id, ()) = tokio::join!(pass_over(&svc, &ready, &[], &changes, &[]), async {
        reached.notified().await;
        let before = ready.cortex.snapshot();
        let added = before
            .members("Dana", "skills")
            .into_iter()
            .find(|m| m.value == "Rust")
            .unwrap();
        assert!(added.provenance.iter().any(|p| p == "hand"));
        member(&app, "Dana", "skills", "Rust").await;
        let after = ready.cortex.snapshot();
        let confirmed = after
            .members("Dana", "skills")
            .into_iter()
            .find(|m| m.value == "Rust")
            .unwrap();
        assert!(confirmed.last_confirmed > added.last_confirmed);
        go.notify_one();
    });
    let rolled = rollback(&app, Some(json!(id))).await;
    left(
        &ready,
        "Dana",
        "languages",
        &[("Go", "current"), ("Rust", "contested")],
        &rolled,
    )
    .await;
    left(
        &ready,
        "Dana",
        "skills",
        &[("Go", "current"), ("Rust", "current")],
        &rolled,
    )
    .await;
    assert_eq!(outcome(&rolled, "skills"), "skipped:also_written_elsewhere");
}

/// A lost process after its first saved slot, a second one before its
/// first, and a failed run with nothing saved. Only the first has work.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_orphan_with_work_is_undoable_past_atomic_empty_runs() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let run = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let caller = caller();
    let change = claim("Dana", "team", "billing", None);
    pass(&svc, &ready, &caller, run)
        .claim(&change, None, None, &HashSet::new(), &mut Vec::new())
        .await
        .unwrap();
    let orphan = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let failed = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    pass(&svc, &ready, &caller, failed)
        .finish_run("failed", None)
        .await;

    fail_slot(&ready, "team").await;
    let open = rollback(&app, Some(json!(run))).await;
    mend_slot(&ready).await;
    assert_eq!(open["run_id"], run, "{open}");
    assert_eq!(open["finished"], false, "{open}");
    assert_eq!(open["empty_runs"], json!([failed, orphan]), "{open}");
    assert!(open.get("warning").is_none(), "{open}");
    for id in [orphan, failed] {
        assert_eq!(run_status(&ready, id).await, ("rolled_back".into(), true));
    }
    let pruned = crate::maintenance::prune_runs(ready.storage.client(), 0, now()).await;
    assert_eq!(pruned.unwrap(), 2);
    let done = rollback(&app, Some(json!(run))).await;
    assert_eq!(done["reverted"], 1, "{done}");
    left(&ready, "Dana", "team", &[], &done).await;
}

/// A process that never reached finish left no proof of the number of
/// writes on older banks. A bare undo must not silently reach an older run.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_empty_legacy_failure_warns_and_never_undoes_another_run() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let earlier = three_slots(&svc, &ready, &app).await;
    sql(
        &ready,
        "UPDATE dream_runs SET tallies = '{}'; \
         INSERT INTO dream_runs (started_at, cursor_before, status) \
         VALUES (1, 0, 'failed'), (2, 0, 'running')",
    )
    .await;
    for id in [earlier + 2, earlier + 1] {
        let out = rollback(&app, None).await;
        assert_eq!(out["run_id"], id, "{out}");
        assert_eq!(out["reverted"], 0, "{out}");
        assert!(out["warning"].as_str().unwrap().contains("memory_history"));
        left(&ready, "Dana", "team", &[("new", "current")], &out).await;
    }
    let done = rollback(&app, None).await;
    assert_eq!(done["run_id"], earlier, "{done}");
    assert!(done.get("warning").is_none(), "{done}");
    assert_eq!(done["reverted"], 3, "{done}");
}

/// Simulate history already compacted while a failed run blocked rollback
/// on an older bank. The displaced record was the only evidence of which
/// note supplied the value. The journal's text alone cannot bring it back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_legacy_undo_never_guesses_a_value_after_compaction() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let old = "Dana's office is in Sydney.";
    note(&svc, &ready, old, "agent").await;
    let first = [
        said("Dana", "office", "Sydney", 0.8, Some(0)),
        said("Dana", "team", "billing", 0.8, None),
    ];
    pass_over(&svc, &ready, &[old], &first, &[]).await;
    let second = [
        said("Dana", "office", "Perth", 0.9, None),
        said("Dana", "team", "payments", 0.9, None),
    ];
    let id = pass_over(&svc, &ready, &[], &second, &[]).await;
    sql(&ready, "UPDATE dream_runs SET tallies = '{}'").await;
    {
        let _ws = ready.write.lock().await;
        let removed = ready
            .cortex
            .write(|s| s.compact(0, 0.0, now() + 1.0, &[], None));
        assert_eq!(removed, 2);
        crate::fact_set::save_cortex(&svc, &ready).await.unwrap();
    }
    let out = tool(
        &app,
        "memory_forget",
        json!({"scope": "memory", "text": old}),
    )
    .await;
    assert_eq!(out["error"], Value::Null, "{out}");
    let rolled = rollback(&app, Some(json!(id))).await;
    assert_eq!(
        outcome(&rolled, "office"),
        "skipped:source_forgotten",
        "{rolled}"
    );
    // The untouched slot still has journal text but lost its evidence.
    assert_eq!(outcome(&rolled, "team"), "skipped:history_gone", "{rolled}");
    left(&ready, "Dana", "team", &[("payments", "current")], &rolled).await;
    left(&ready, "Dana", "office", &[("Perth", "current")], &rolled).await;
}

/// The separate events pass has no claim to open its run. A duplicate
/// adds no journal row. A forgotten event leaves nothing to remove.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_event_only_pass_never_undoes_the_previous_dream() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let older = three_slots(&svc, &ready, &app).await;
    let caller = caller();
    let mut events = pass(&svc, &ready, &caller, older);
    events.run_id = None;
    events.write_events(vec![], "fixture").await.unwrap();
    assert!(events.run_id.is_none());
    let items = ["Moved office", "Moved office", "Joined the team"]
        .map(|description| event(description, "Dana", 0).0);
    events.write_events(items.into(), "fixture").await.unwrap();
    events.finish_run("committed", Some(0.0)).await;
    let id = events.run_id.unwrap();
    assert_ne!(id, older);
    assert_eq!(journal_rows(&ready, id).await.len(), 2);
    assert_eq!(chronicle_rows(&ready).await, 2);
    sql(
        &ready,
        "DELETE FROM chronicle_events WHERE description = 'Moved office'",
    )
    .await;
    let rolled = rollback(&app, None).await;
    assert_eq!(rolled["run_id"], id, "{rolled}");
    assert_eq!(rolled["skipped"], 1, "{rolled}");
    assert_eq!(rolled["reverted"], 1, "{rolled}");
    assert_eq!(chronicle_rows(&ready).await, 0);
    left(&ready, "Dana", "desk", &[("new", "current")], &rolled).await;
}

/// No older work remains. Neither a stale ID nor an explicitly named
/// empty failure should silently choose a different dream.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_named_empty_failure_is_the_only_run_undone() {
    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    let id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let stale = rollback(&app, Some(json!(id + 1))).await;
    assert_eq!(stale["error"], "stale_run_id", "{stale}");
    assert_eq!(run_status(&ready, id).await, ("running".into(), false));
    let older = three_slots(&svc, &ready, &app).await;
    let newest = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let out = rollback(&app, Some(json!(newest))).await;
    assert_eq!(out["run_id"], newest, "{out}");
    assert_eq!(out["reverted"], 0, "{out}");
    assert_eq!(run_status(&ready, older).await, ("committed".into(), false));
    left(&ready, "Dana", "team", &[("new", "current")], &out).await;
}

/// An earlier hand edit is still dirty after a refused save. A dream
/// replacing an unrelated value must not save the edit's audit row alone.
/// Reopen without flushing so a later autosave cannot mask a mismatch.
async fn restart_after_a_refused_edit(recovered: bool) {
    use crate::store::gate_tests::{Who, open, try_call};

    let f = open(
        "dream-audit",
        "memory:\n  cortex:\n    dream_slot_match_threshold: 0.0\ndream:\n  quarantine_low_trust: false\n",
    )
    .await;
    fact(&f.app, "Dana", "desk", "one", None).await;
    fact(&f.app, "Dana", "office", "south", None).await;
    fail_slot(&f.ready, "desk").await;
    let args = json!({"entity":"Dana", "attribute":"desk", "value":"two", "origin":"user"});
    let hand = try_call(&f.app, "memory_fact_set", args, Who::default()).await;
    assert!(hand.is_err(), "{hand:?}");
    assert_eq!(
        values(&f.ready, "Dana", "desk"),
        [("two".into(), "current".into())]
    );
    assert_eq!(
        saved(&f.ready, "Dana", "desk").await,
        [("one".into(), "current".into())]
    );
    let count = |ready: &Ready, attr: &str, value: &str| {
        ready
            .cortex
            .snapshot()
            .supersession_log
            .iter()
            .filter(|e| e["attribute"] == attr && e["new_value"] == value)
            .count()
    };
    assert_eq!(count(&f.ready, "desk", "two"), 1);
    if recovered {
        mend_slot(&f.ready).await;
    }
    let id = start_run(&f.ready, 0.0, 1, "fixture").await.unwrap();
    let accepted = {
        let caller = caller();
        let mut dream = pass(&f.svc, &f.ready, &caller, id);
        let office = claim("Dana", "office", "north", None);
        dream
            .claim(&office, None, None, &HashSet::new(), &mut Vec::new())
            .await
            .is_ok()
    };
    let f = Box::pin(f.reopen()).await;
    let edit = count(&f.ready, "desk", "two");
    let change = count(&f.ready, "office", "north");
    let journal = journal_rows(&f.ready, id).await.len();
    let observed = (
        accepted,
        values(&f.ready, "Dana", "desk"),
        edit,
        values(&f.ready, "Dana", "office"),
        change,
        journal,
    );
    let (desk, office) = if recovered {
        ("two", "north")
    } else {
        ("one", "south")
    };
    let n = usize::from(recovered);
    assert_eq!(
        observed,
        (
            recovered,
            vec![(desk.into(), "current".into())],
            n,
            vec![(office.into(), "current".into())],
            n,
            n,
        ),
        "accepted, hand value and audit count, dream value and audit count, journal count"
    );
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dream_saves_a_pending_hand_edit_before_its_audit_survives_restart() {
    Box::pin(restart_after_a_refused_edit(true)).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dream_stops_if_a_pending_hand_edit_still_cannot_be_saved_at_restart() {
    Box::pin(restart_after_a_refused_edit(false)).await;
}

/// An undo saves the audit log whole too. While an earlier hand edit cannot
/// be saved it changes nothing, or a stop would leave that edit's audit row
/// without its value. Once the edit saves, a repeat undoes the dream.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_undo_waits_for_an_earlier_hand_edit_at_restart() {
    use crate::store::gate_tests::{Who, open, try_call};

    let f = open(
        "undo-audit",
        "memory:\n  cortex:\n    dream_slot_match_threshold: 0.0\ndream:\n  quarantine_low_trust: false\n",
    )
    .await;
    fact(&f.app, "Dana", "desk", "one", None).await;
    fact(&f.app, "Dana", "office", "south", None).await;
    let id = start_run(&f.ready, 0.0, 1, "fixture").await.unwrap();
    {
        let caller = caller();
        let mut dream = pass(&f.svc, &f.ready, &caller, id);
        let office = claim("Dana", "office", "north", None);
        dream
            .claim(&office, None, None, &HashSet::new(), &mut Vec::new())
            .await
            .unwrap();
        dream.finish_run("committed", Some(0.0)).await;
    }
    fail_slot(&f.ready, "desk").await;
    let args = json!({"entity":"Dana", "attribute":"desk", "value":"two", "origin":"user"});
    let hand = try_call(&f.app, "memory_fact_set", args, Who::default()).await;
    assert!(hand.is_err(), "{hand:?}");
    let out = rollback(&f.app, Some(json!(id))).await;
    let f = Box::pin(f.reopen()).await;
    let audits = |attr: &str, value: &str| {
        let snap = f.ready.cortex.snapshot();
        let log = &snap.supersession_log;
        log.iter()
            .filter(|e| e["attribute"] == attr && e["new_value"] == value)
            .count()
    };
    assert_eq!(
        (values(&f.ready, "Dana", "desk"), audits("desk", "two")),
        (vec![("one".into(), "current".into())], 0),
        "{out}"
    );
    assert_eq!(out["partial"], 1, "{out}");
    assert_eq!(
        values(&f.ready, "Dana", "office"),
        [("north".into(), "current".into())]
    );
    mend_slot(&f.ready).await;
    let out = rollback(&f.app, Some(json!(id))).await;
    assert_eq!(out["reverted"], 1, "{out}");
    left(&f.ready, "Dana", "office", &[("south", "current")], &out).await;
}

/// A save already refused when the pass starts is reported before a
/// note can be acknowledged. A retry first saves the pending edit.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dream_waits_for_an_earlier_hand_edit_before_reading_notes() {
    use crate::dream::flight::Trigger;
    use crate::store::gate_tests::{Who, try_call};

    let (svc, ready) = fixture_service().await;
    let app = app(&svc);
    note(&svc, &ready, "Dana moved to the north office.", "agent").await;
    fact(&app, "Dana", "desk", "one", None).await;
    fail_slot(&ready, "desk").await;
    let args = json!({"entity":"Dana", "attribute":"desk", "value":"two", "origin":"user"});
    let hand = try_call(&app, "memory_fact_set", args, Who::default()).await;
    assert!(hand.is_err(), "{hand:?}");
    let before = ready.cortex.snapshot().dream_cursor;
    let who = caller();
    let config = svc.runtime_config();
    let extractor = super::super::storable_claims::finds_nothing();
    let start = || {
        let flight = ready.dream_run.flight.begin(Trigger::Sweep, 1.0).unwrap();
        Box::pin(dream_run(
            &svc, &config, &ready, &who, "fixture", &extractor, None, flight,
        ))
    };
    let failed = start().await;
    assert!(
        matches!(&failed, Err(ToolError::Refused { code, detail: Some(detail), .. })
            if code == "pending_save_failed" && detail.contains("earlier")),
        "{failed:?}"
    );
    assert_eq!(ready.cortex.snapshot().dream_cursor, before);
    assert_eq!(
        saved(&ready, "Dana", "desk").await,
        [("one".into(), "current".into())]
    );
    mend_slot(&ready).await;
    let retried = start().await.unwrap();
    assert_eq!(retried["pulled"], 1, "{retried:?}");
    left(
        &ready,
        "Dana",
        "desk",
        &[("two", "current")],
        &json!(retried),
    )
    .await;
}

/// A change lands in the bank, but the call goes away before the COMMIT's
/// answer: memory still holds the older state, and a hand edit that was
/// refused before waits in it. A dream that starts now must not save that
/// edit and the history from memory over the change, or a stop makes it
/// lasting. The edit is staged after the change with the doubt hidden,
/// since a hand edit behind the change reads the bank again first.
async fn dream_after_an_unanswered_commit(edited: &str) {
    use crate::dream::flight::Trigger;
    use crate::fact_resolve::{ResolveArgs, cortex_resolve};
    use crate::fact_set::{CortexWriteArgs, cortex_write};
    use crate::store::gate_tests::open;

    let f = open(
        "unanswered",
        "memory:\n  cortex:\n    dream_slot_match_threshold: 0.0\n",
    )
    .await;
    fact(&f.app, "Dana", "desk", "one", Some("user")).await;
    fact(&f.app, "Dana", "desk", "two", None).await;
    fact(&f.app, "Dana", "office", "south", Some("user")).await;
    let (reached, _go) = gap::install("commit-reply");
    let accept = ResolveArgs::new("Dana", "desk", true);
    let mut call = Box::pin(cortex_resolve(&f.svc, &f.ready, accept));
    tokio::select! {
        _ = reached.notified() => {}
        out = &mut call => panic!("missed the COMMIT: {out:?}"),
    }
    drop(call);
    let accepted = [("two".to_string(), "current".to_string())];
    assert_eq!(saved(&f.ready, "Dana", "desk").await, accepted);
    assert_ne!(values(&f.ready, "Dana", "desk"), accepted);

    fail_slot(&f.ready, edited).await;
    let mut edit = CortexWriteArgs::new("Dana", edited, "three");
    edit.support = Some("user".into());
    assert!(crate::txn::commit_outcome_unknown());
    crate::txn::set_commit_outcome_unknown_for_test(false);
    let edit = cortex_write(&f.svc, &f.ready, &caller(), "hand".into(), edit).await;
    crate::txn::set_commit_outcome_unknown_for_test(true);
    assert!(edit.is_err(), "{edit:?}");
    mend_slot(&f.ready).await;

    let who = caller();
    let config = f.svc.runtime_config();
    let flight = f.ready.dream_run.flight.begin(Trigger::Sweep, 1.0).unwrap();
    let extractor = Extractor::NoOp;
    let dream = Box::pin(dream_run(
        &f.svc, &config, &f.ready, &who, "fixture", &extractor, None, flight,
    ))
    .await;
    // The reopened daemon starts without the doubt, as a new process does.
    crate::txn::set_commit_outcome_unknown_for_test(false);
    let f = Box::pin(f.reopen()).await;
    let snap = f.ready.cortex.snapshot();
    let lines = snap.supersession_log.iter();
    let lines = lines.filter(|e| e["attribute"] == "desk" && e["new_value"] == "two");
    assert_eq!(
        (values(&f.ready, "Dana", "desk"), lines.count()),
        (accepted.to_vec(), 2),
        "the accepted value, and its history: the dispute and the accept"
    );
    assert!(dream.is_err(), "{dream:?}");
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dream_never_saves_an_older_history_over_an_unanswered_commit() {
    Box::pin(dream_after_an_unanswered_commit("office")).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dream_never_saves_an_older_slot_over_an_unanswered_commit() {
    Box::pin(dream_after_an_unanswered_commit("desk")).await;
}

/// Somebody drops a parked value while a dream runs. That is saved, but the
/// COMMIT's answer is lost, so memory still holds the value as parked. The
/// dream must not promote it from there over what the bank holds. The lost
/// answer is staged: after a real one the connection is gone, and the dream,
/// which holds the same connection, can save nothing.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_promotion_never_brings_back_a_value_dropped_by_an_unanswered_commit() {
    use crate::fact_resolve::{ResolveArgs, cortex_resolve};

    let (svc, ready) = fixture_service_with(|c| c.dream.quarantine_low_trust = true).await;
    fact(&app(&svc), "Cache", "eviction", "FIFO", None).await;
    for (text, source) in GATE_NOTES {
        note(&svc, &ready, text, source).await;
    }
    let pulled = {
        let _ws = ready.write.lock().await;
        crate::dream::service::pull(&ready, &svc.runtime_config().dream, 50)
            .await
            .unwrap()
    };
    let who = caller();
    let run = start_run(&ready, 0.0, 3, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &who, run);
    pass.entries = parse_entries(&pulled);
    let sighting = |pass: &Pass<'_>, n: usize| {
        let at = pass.entries.iter().position(|e| e.text == GATE_NOTES[n].0);
        let (claim, src) = said("Cache", "eviction", "LRU", 0.7, at);
        (claim, pass.entries[src.unwrap()].db_id, src)
    };
    let (claim, id, src) = sighting(&pass, 0);
    pass.claim(&claim, id, src, &HashSet::new(), &mut vec![])
        .await
        .unwrap();
    let both = [("FIFO", "current"), ("LRU", "contested")];
    left(&ready, "Cache", "eviction", &both, &Value::Null).await;

    crate::txn::lost_answer::arm(1);
    let drop = ResolveArgs::new("Cache", "eviction", false);
    let dropped = cortex_resolve(&svc, &ready, drop).await;
    assert!(dropped.is_err(), "{dropped:?}");
    let kept = [("FIFO".to_string(), "current".to_string())];
    assert_eq!(saved(&ready, "Cache", "eviction").await, kept);
    assert_eq!(values(&ready, "Cache", "eviction").len(), 2);

    let (claim, id, src) = sighting(&pass, 2);
    let promoted = pass
        .claim(&claim, id, src, &HashSet::new(), &mut vec![])
        .await;
    assert_eq!(
        saved(&ready, "Cache", "eviction").await,
        kept,
        "{promoted:?}"
    );
    assert!(promoted.is_err(), "{promoted:?}");
    // The next call reads the bank again.
    svc.ensure_init().await.unwrap();
    let want = [("FIFO", "current")];
    left(&ready, "Cache", "eviction", &want, &Value::Null).await;
}

/// A Python list under the old spelling survived a forget. On upgrade
/// it stands beside the newer single value. Neither it nor its sources
/// may replace what the user wrote, even if the text happens to match.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn undoing_a_conversion_keeps_a_later_value_beside_the_list() {
    let f = crate::store::gate_tests::open(
        "later-scalar",
        "memory:\n  cortex:\n    dream_slot_match_threshold: 0.0\ndream:\n  quarantine_low_trust: false\n",
    ).await;
    let attrs = ["latency µs", "delay µs", "control"];
    for attr in attrs {
        fact(&f.app, "Sample", attr, "granite", None).await;
    }
    let changes = attrs.map(|a| (claim("Sample", a, "violin", Some("add")), None));
    let id = pass_over(&f.svc, &f.ready, &[], &changes, &[]).await;

    // Python folded U+00B5 to U+03BC. The old delete missed those rows.
    sql(
        &f.ready,
        "UPDATE facts SET attribute_norm = replace(attribute_norm, 'µ', 'μ') \
                   WHERE kind = 'member' AND attribute IN ('latency µs', 'delay µs')",
    )
    .await;
    // Up to 0.35.0 a forget left the dream's undo record of the fact.
    sql(
        &f.ready,
        "CREATE TABLE kept_slots AS SELECT * FROM dream_run_slots",
    )
    .await;
    for (attr, value) in [("latency µs", "harbor"), ("delay µs", "granite")] {
        let args = json!({"scope":"fact","entity":"Sample","attribute":attr});
        let out = tool(&f.app, "memory_forget", args).await;
        assert!(out["removed"].as_u64().unwrap() >= 2, "{out}");
        fact(&f.app, "Sample", attr, value, Some("user")).await;
    }
    sql(
        &f.ready,
        "INSERT INTO dream_run_slots SELECT * FROM kept_slots ON CONFLICT DO NOTHING",
    )
    .await;
    sql(&f.ready, "DROP TABLE kept_slots").await;
    let f = Box::pin(f.reopen()).await;
    let before = attrs.map(|a| resident(&f.ready, "Sample", a));
    for rows in &before[..2] {
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(
            rows.iter().any(|r| r.2 == "scalar" && r.3 == ["user"]),
            "{rows:?}"
        );
    }
    let rolled = rollback(&f.app, Some(json!(id))).await;
    for (attr, rows) in attrs.iter().zip(&before).take(2) {
        holds(&f.ready, "Sample", attr, rows.clone(), &rolled).await;
        assert_eq!(outcome(&rolled, attr), "skipped:superseded_by_later");
    }
    assert_eq!(outcome(&rolled, "control"), "reverted");
    let f = Box::pin(f.reopen()).await;
    for (attr, rows) in attrs.iter().zip(&before).take(2) {
        holds(&f.ready, "Sample", attr, rows.clone(), &rolled).await;
    }
    holds(
        &f.ready,
        "Sample",
        "control",
        vec![scalar("granite", &["agent"], &[])],
        &rolled,
    )
    .await;
}

/// A total is never turned into an entry. One that a Python bank kept under
/// its old name comes back beside the list a dream made of its replacement.
/// It is older than the dream, so the undo puts the replacement back, unless
/// somebody has confirmed the total since.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn undoing_a_conversion_is_not_held_up_by_an_older_value_that_came_back() {
    let f = crate::store::gate_tests::open(
        "older-scalar",
        "memory:\n  cortex:\n    dream_slot_match_threshold: 0.0\ndream:\n  quarantine_low_trust: false\n",
    )
    .await;
    let attrs = ["latency µs", "delay µs"];
    for attr in attrs {
        fact(&f.app, "Sample", attr, "27 species", Some("user")).await;
    }
    sql(
        &f.ready,
        "UPDATE facts SET attribute_norm = replace(attribute_norm, 'µ', 'μ')",
    )
    .await;
    for attr in attrs {
        let args = json!({"scope":"fact","entity":"Sample","attribute":attr});
        tool(&f.app, "memory_forget", args).await;
        fact(&f.app, "Sample", attr, "granite", None).await;
    }
    let changes = attrs.map(|a| (claim("Sample", a, "violin", Some("add")), None));
    let id = pass_over(&f.svc, &f.ready, &[], &changes, &[]).await;
    let f = Box::pin(f.reopen()).await;
    let confirm = json!({"entity":"Sample","attribute":"delay µs","member":"27 species"});
    let out = tool(&f.app, "memory_set_add", confirm).await;
    assert_eq!(out["action"], "confirmed", "{out}");
    let both = attrs.map(|a| resident(&f.ready, "Sample", a));
    for rows in &both {
        assert_eq!(rows.len(), 3, "the total beside the list: {rows:?}");
    }

    let rolled = rollback(&f.app, Some(json!(id))).await;
    assert_eq!(outcome(&rolled, attrs[0]), "reverted", "{rolled}");
    assert_eq!(outcome(&rolled, attrs[1]), "skipped:superseded_by_later");
    let want = [vec![scalar("granite", &["agent"], &[])], both[1].clone()];
    for (attr, rows) in attrs.iter().zip(&want) {
        holds(&f.ready, "Sample", attr, rows.clone(), &rolled).await;
    }
    let f = Box::pin(f.reopen()).await;
    for (attr, rows) in attrs.iter().zip(&want) {
        holds(&f.ready, "Sample", attr, rows.clone(), &rolled).await;
    }
}
