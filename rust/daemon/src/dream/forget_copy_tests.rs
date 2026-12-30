//! Check what a second reader can still see after a correction or deletion.
use super::*;
use crate::store::gate_tests::{Who, call, count, execute, try_call};

const NOTE: &str = "The club adopted a greyhound on 2026-10-04.";
const REPLACEMENT: &str = "The club adopted a spaniel on 2026-11-20.";

async fn dated(svc: &Arc<Service>, ready: &Arc<Ready>, id: i64) {
    let run = start_run(ready, 0.0, 1, "fixture").await.unwrap();
    let who = caller();
    let mut pass = pass(svc, ready, &who, run);
    pass.batch_has_date = true;
    pass.batch_text = NOTE.into();
    let event = Event {
        actor: "Dog club".into(),
        description: "adopted a greyhound".into(),
        date: Some("2026-10-04".into()),
        date_phrase: None,
        source: Some(0),
    };
    pass.write_event(&event, Some(id)).await.unwrap();
    finish_run_row(ready, run, "committed", Some(0.0), 1, json!({}))
        .await
        .unwrap();
}

async fn shows_event(app: &crate::http::App) -> bool {
    let out = call(
        app,
        "memory_search",
        json!({"query":"When was the greyhound adopted?"}),
    )
    .await;
    out["events"].to_string().contains("greyhound")
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forget_removes_the_event_and_undo_tolerates_its_absence() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    let id = store_note(&svc, &ready, &caller(), NOTE).await;
    dated(&svc, &ready, id).await;
    assert!(shows_event(&app).await);
    let out = call(
        &app,
        "memory_forget",
        json!({"scope":"memory", "text":NOTE}),
    )
    .await;
    assert_eq!(out["deleted_count"], 1);
    assert_eq!(
        count(&ready, "SELECT count(*) FROM chronicle_events").await,
        0
    );
    assert_eq!(out["events_deleted_count"], 1);
    assert!(!shows_event(&app).await);
    assert_eq!(count(&ready, "SELECT count(*) FROM dream_run_slots WHERE kind='event' AND chronicle_event_id IS NOT NULL AND entity='' AND entity_norm='' AND new_value=''").await, 1);
    let rolled = roll_back(&svc, &ready).await;
    assert_eq!(outcomes(&rolled), ["skipped:already_gone"], "{rolled}");
    // A different extraction started while the source was still present.
    dated(&svc, &ready, id).await;
    assert_eq!(
        count(&ready, "SELECT count(*) FROM chronicle_events").await,
        0
    );
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn correction_invalidates_the_date_and_blocks_late_events() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    let id = store_note(&svc, &ready, &caller(), NOTE).await;
    dated(&svc, &ready, id).await;
    assert!(shows_event(&app).await);
    let out = post(
        &svc,
        "/api/supersede",
        json!({"entry_id":id,"new_text":REPLACEMENT}),
    )
    .await;
    assert_eq!(out["superseded_count"], 1);
    assert!(!shows_event(&app).await);
    assert_eq!(out["events_invalidated_count"], 1);
    dated(&svc, &ready, id).await;
    assert_eq!(
        count(
            &ready,
            "SELECT count(*) FROM chronicle_events WHERE invalidated_at IS NOT NULL"
        )
        .await,
        1
    );
    assert!(!shows_event(&app).await);
    let out = post(&svc, "/api/delete", json!({"text":NOTE})).await;
    assert_eq!(out["events_deleted_count"], 1);
    assert_eq!(
        count(&ready, "SELECT count(*) FROM chronicle_events").await,
        0
    );
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn forgetting_a_replacement_keeps_its_predecessor_retired_without_a_preview() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    let id = store_note(&svc, &ready, &caller(), NOTE).await;
    let args = json!({"entry_id":id,"new_text":REPLACEMENT});
    assert_eq!(
        call(&app, "memory_supersede", args).await["superseded_count"],
        1
    );
    let get = || call(&app, "memory_get", json!({"entry_id":id}));
    assert_eq!(get().await["replaced_by"]["preview"], REPLACEMENT);
    let out = post(&svc, "/api/delete", json!({"text":REPLACEMENT})).await;
    assert_eq!(out["deleted_count"], 1);
    let old = get().await;
    assert_eq!(old["superseded"], true);
    assert!(!old.to_string().contains("spaniel"), "{old}");
    assert_eq!(out["previews_cleared_count"], 1);
    let found = call(&app, "memory_search", json!({"query":"greyhound"})).await;
    assert_eq!(found["entries"][0]["superseded"], true, "{found}");
    assert!(!found.to_string().contains("spaniel"), "{found}");
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and offline embedder"]
async fn a_refused_event_delete_leaves_the_note_and_event_together() {
    let (svc, ready) = fixture_service().await;
    let app = test_app(&svc);
    let id = store_note(&svc, &ready, &caller(), NOTE).await;
    dated(&svc, &ready, id).await;
    execute(&ready, "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'blocked'; END $$; CREATE TRIGGER refuse BEFORE DELETE ON chronicle_events FOR EACH ROW EXECUTE FUNCTION refuse()").await;
    let args = json!({"scope":"memory","text":NOTE});
    assert!(
        try_call(&app, "memory_forget", args, Who::default())
            .await
            .is_err()
    );
    assert_eq!(
        call(&app, "memory_get", json!({"entry_id":id})).await["text"],
        NOTE
    );
    assert!(shows_event(&app).await);
    assert_eq!(
        count(
            &ready,
            "SELECT count(*) FROM dream_run_slots WHERE new_value='adopted a greyhound'"
        )
        .await,
        1
    );
}
