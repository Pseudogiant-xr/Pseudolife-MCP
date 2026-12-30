//! Service calls on the same isolated banks as the admission tests.

use super::{
    Fixture, Who, call, call_from, count, execute, open, place, query_row, resident_texts, root_of,
};
use crate::background::Duties;
use serde_json::{Value, json};

async fn remember(f: &Fixture, text: &str) {
    let result = call(&f.app, "memory_store", json!({"text": text})).await;
    assert_eq!(result["stored"], true, "{result}");
}

/// outcome-lessons-off
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn disabled_lessons_refuse_the_signal_even_with_usable_ids() {
    let f = open("no-lessons", "memory:\n  lessons:\n    enabled: false").await;
    remember(&f, "The backup ran at noon.").await;
    for ids in [json!("abc"), json!([1])] {
        let out = call(
            &f.app,
            "memory_outcome",
            json!({"task":"backup","outcome":"success","used_ids":ids}),
        )
        .await;
        assert_eq!(out["recorded"], false);
        assert_eq!(out["reason"], "lessons disabled");
    }
    f.expect_count(0, "SELECT count(*) FROM outcome_signals")
        .await;
}

/// outcome-log-off
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn disabling_the_log_keeps_signals_and_explicit_reinforcement() {
    let f = open("log-off", "memory:\n  retrieval_log:\n    enabled: false").await;
    remember(&f, "Backups run on the second node.").await;
    let id = count(&f.ready, "SELECT id FROM entries").await;
    let out = call(
        &f.app,
        "memory_outcome",
        json!({"task":"backup","outcome":"success","used_ids":[id]}),
    )
    .await;
    assert_eq!(out["recorded"], true);
    assert_eq!(out["used_ids_recorded"], 0);
    assert_eq!(out["used_ids_reason"], "retrieval log disabled");
    let result = call(&f.app, "memory_reinforce", json!({"entry_id":id})).await;
    assert_eq!(result["reinforced"], true);
    f.expect_count(
        1,
        "SELECT count(*) FROM outcome_signals WHERE task='backup' AND outcome='success'",
    )
    .await;
    f.expect_count(
        1,
        "SELECT count(*) FROM entries WHERE explicit_reinforcements=1 AND reinforcements=1",
    )
    .await;
    f.expect_count(0, "SELECT count(*) FROM retrieval_uses")
        .await;
}

/// supersede-gate
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn a_correction_bypasses_the_novelty_gate() {
    let f = open("correction-gate", "memory:\n  surprise_threshold: 0.35").await;
    let earlier = "the tea kettle whistles loudly when the water boils";
    let old = "the garden hose is coiled behind the shed";
    let new = "the kettle whistles loudly when water boils";
    remember(&f, earlier).await;
    place(&f.ready, &query_row(&f.ready, old), None);
    remember(&f, old).await;
    place(&f.ready, &query_row(&f.ready, new), Some((earlier, 0.9)));
    let ordinary = call(&f.app, "memory_store", json!({"text":new})).await;
    assert_eq!(ordinary["reason"], "below_surprise_threshold");
    let fixed = call(
        &f.app,
        "memory_supersede",
        json!({"old_text":old,"new_text":new}),
    )
    .await;
    assert_eq!(fixed["new_memory_stored"], true);
    assert_eq!(fixed["superseded_texts"], json!([old]));
    f.expect_count(1, "SELECT count(*) FROM entries WHERE text='the kettle whistles loudly when water boils' AND superseded_at IS NULL").await;
}

async fn trace_sources(f: &Fixture) {
    execute(&f.ready, "INSERT INTO memory_traces(entity_norm,attribute_norm,entry_id,created_at) SELECT 'pager','rotation',id,1000 FROM entries").await;
}

/// supersede-meta-filter, consolidate-meta-filter
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn rejected_replacements_leave_all_sources_and_traces_live() {
    let f = open(
        "filter-corrections",
        "memory:\n  meta_filter:\n    enabled: true",
    )
    .await;
    let sources = [
        "The on-call rotation changes on Mondays.",
        "On-call rotation switches every Monday.",
    ];
    for text in sources {
        remember(&f, text).await;
    }
    trace_sources(&f).await;
    let bad = "No relevant memories about the rotation.";
    for (tool, args) in [
        (
            "memory_supersede",
            json!({"old_text":sources[0],"new_text":bad}),
        ),
        (
            "memory_consolidate",
            json!({"replaces":sources,"new_text":bad}),
        ),
    ] {
        let out = call(&f.app, tool, args).await;
        assert_eq!(out["reason"], "replacement_rejected", "{out}");
        assert_eq!(out["superseded_count"], 0);
        f.expect_count(
            2,
            "SELECT count(*) FROM entries WHERE superseded_at IS NULL",
        )
        .await;
        f.expect_count(0, "SELECT count(*) FROM memory_trace_invalidations")
            .await;
        assert!(
            f.ready
                .bank
                .read()
                .unwrap()
                .entries
                .iter()
                .all(|e| e.superseded_at.is_none())
        );
    }
    let out = call(
        &f.app,
        "memory_consolidate",
        json!({"replaces":sources,"new_text":"The pager rotates every Monday."}),
    )
    .await;
    assert_eq!(out["superseded_count"], 2);
    f.expect_count(2, "SELECT count(*) FROM memory_trace_invalidations")
        .await;
}

/// supersede-traces-off
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn hiding_traces_still_invalidates_the_replaced_source() {
    let f = open("hidden-traces", "memory:\n  traces:\n    enabled: false").await;
    let old = "The pager rotates on Friday.";
    remember(&f, old).await;
    trace_sources(&f).await;
    let out = call(
        &f.app,
        "memory_supersede",
        json!({"old_text":old,"new_text":"The pager rotates on Thursday."}),
    )
    .await;
    assert_eq!(out["superseded_count"], 1);
    assert_eq!(out["derived_flagged"], json!([]));
    f.expect_count(1, "SELECT count(*) FROM memory_trace_invalidations i JOIN entries e ON e.id=i.source_entry_id WHERE e.superseded_at IS NOT NULL AND i.cause='source_superseded'").await;
}

/// forget-unbounded
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn a_zero_confirmation_limit_forgets_every_match_only() {
    let f = open("forget-matches", "memory:\n  delete_confirm_threshold: 0").await;
    remember(&f, "Keep the release notes.").await;
    // One more match than the default confirmation threshold.
    for i in 0..21 {
        let args = json!({"text":format!("Status probe {i}."),"source":"status"});
        assert_eq!(call(&f.app, "memory_store", args).await["stored"], true);
    }
    let out = call(
        &f.app,
        "memory_forget",
        json!({"scope":"memory","source":"status"}),
    )
    .await;
    assert_eq!(out["deleted_count"], 21);
    assert_eq!(resident_texts(&f.ready), ["Keep the release notes."]);
    assert_eq!(
        super::stored_texts(&f.ready).await,
        ["Keep the release notes."]
    );
}

/// consolidation-candidates
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn candidate_groups_respect_the_anchor_and_filters() {
    let f = open("candidate-groups", "{}").await;
    let notes = [
        "Staging database host alpha.",
        "Staging database host beta.",
        "Staging database host gamma.",
    ];
    for (i, text) in notes.iter().enumerate() {
        let from = Who {
            session: Some(if i < 2 { "first" } else { "other" }),
            ..Who::default()
        };
        let out = call_from(
            &f.app,
            "memory_store",
            json!({"text":text,"tags":["ops"]}),
            from,
        )
        .await;
        assert_eq!(out["stored"], true);
    }
    let episode = root_of(&f.ready, "first").await;
    for (args, n) in [
        (json!({}), 0),
        (json!({"query":"Staging database host","tags":["ops"]}), 3),
        (json!({"episode":episode}), 2),
        (json!({"episode":episode,"sources":["absent"]}), 0),
        (
            json!({"query":"Staging database host","tags":["elsewhere"]}),
            0,
        ),
    ] {
        let out = call(&f.app, "memory_consolidation_candidates", args).await;
        assert_eq!(out["count"], usize::from(n > 0), "{out}");
        if n > 0 {
            let members = out["clusters"][0]["members"].as_array().unwrap();
            assert_eq!(members.len(), n);
            for text in &notes[..n] {
                assert!(members.iter().any(|m| m["text"] == *text));
            }
        }
    }
}

/// counters-autosave
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn a_search_alone_does_not_checkpoint_counters() {
    let f = open("counter-checkpoint", "{}").await;
    remember(&f, "The deploy window is on Tuesday.").await;
    f.svc.autosave().await.unwrap();
    f.expect_count(
        1,
        "SELECT count(*) FROM cms_counters WHERE interaction_count>0",
    )
    .await;
    // A sentinel makes an unnecessary write visible without waiting for a tick.
    execute(&f.ready, "UPDATE cms_counters SET updated_at=1").await;
    let out = call(&f.app, "memory_search", json!({"query":"deploy window"})).await;
    assert_eq!(out["count"], 1, "{out}");
    f.svc.autosave().await.unwrap();
    f.expect_count(1, "SELECT count(*) FROM cms_counters WHERE updated_at=1")
        .await;
}

/// documents-reingest, documents-zero-clock
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn reingest_updates_the_first_chunk_and_removes_the_old_tail() {
    let root = std::env::temp_dir();
    let config = format!(
        "memory:\n  reference:\n    chunk_size: 50\n    chunk_overlap: 0\n    ingest_roots: [{}]",
        json!(root)
    );
    let f = open("reference-update", &config).await;
    let path = f.svc.data_dir.join("guide.txt");
    // Keep the header and change the end of the first chunk.
    let prefix = "Guide to restoring the bank. ".repeat(4);
    std::fs::write(
        &path,
        format!("{prefix}obsolete. {}", "Read the backup notes. ".repeat(12)),
    )
    .unwrap();
    let first = call(&f.app, "document_ingest", json!({"path":path})).await;
    let chunks = first["chunks_stored"].as_i64().unwrap();
    assert!(chunks > 1);
    execute(
        &f.ready,
        "UPDATE reference_chunks SET created_at=1, ingested_at=2",
    )
    .await;
    let revised = format!("{prefix}revised.");
    std::fs::write(&path, &revised).unwrap();
    let next = call(&f.app, "document_ingest", json!({"path":path})).await;
    assert_eq!(next["chunks_stored"], 1);
    f.expect_count(1, "SELECT count(*) FROM reference_chunks WHERE created_at=1 AND ingested_at>2 AND text LIKE '%revised.'").await;
    f.expect_count(
        0,
        "SELECT count(*) FROM reference_chunks WHERE ingested_at=2",
    )
    .await;
    execute(&f.ready, "UPDATE reference_chunks SET ingested_at=0").await;
    let now = || std::time::UNIX_EPOCH.elapsed().unwrap().as_secs_f64();
    let start = now();
    let out = call(
        &f.app,
        "document_search",
        json!({"query":"backup","top_k":10}),
    )
    .await;
    let end = now();
    assert_eq!(out["count"], 1);
    assert_eq!(next["chunks_replaced"], chunks);
    for hit in out["entries"].as_array().unwrap() {
        assert!((start..=end).contains(&hit["timestamp"].as_f64().unwrap()));
    }
}

async fn fact(f: &Fixture, entity: &str, key: &str, value: &str) {
    call(
        &f.app,
        "memory_fact_set",
        json!({"entity":entity,"attribute":key,"value":value,"origin":"user"}),
    )
    .await;
}

async fn link(f: &Fixture, src: &str, dst: &str) {
    call(
        &f.app,
        "memory_graph_relate",
        json!({"src":src,"relation":"uses","dst":dst}),
    )
    .await;
}

/// lessons, lessons-config
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn a_lesson_joins_history_even_when_search_does_not_log() {
    let f = open(
        "lesson-history",
        "memory:\n  lessons:\n    min_confidence: 0.55\n  retrieval_log:\n    enabled: false",
    )
    .await;
    fact(&f, "Pipeline", "status", "active").await;
    link(&f, "Pipeline", "Builder").await;
    // The fixture encoder uses the first two coordinates. Give the
    // unrelated lesson an orthogonal embedding, below the score gate.
    let q = query_row(&f.ready, "deploy");
    let mut other = vec![0.0f32; q.len()];
    other[8] = 1.0;
    let db = f.ready.storage.client();
    for (task, vector) in [("deploy", q), ("restart", other)] {
        db.execute(
            "INSERT INTO lessons(entity,attribute,entity_norm,attribute_norm,value,about,
                 status,confidence,origin,asserted_at,last_confirmed,embedding)
             VALUES ($1,'method',$1,'method',$1,'Pipeline','current',0.8,'agent',1,1,$2::real[]::vector)",
            &[&task, &vector],
        ).await.unwrap();
    }
    let lessons = crate::stores::lessons::hydrate(db).await.unwrap();
    f.ready.lessons.write(|s| *s = lessons);
    let out = call(&f.app, "memory_lesson_search", json!({"query":"deploy"})).await;
    assert_eq!(out["count"], 1, "{out}");
    assert_eq!(out["entries"][0]["lesson"], "deploy");
    f.expect_count(0, "SELECT count(*) FROM lesson_search_events")
        .await;
    let h = call(&f.app, "memory_history", json!({"entity":"Pipeline"})).await;
    let events = h["events"].as_array().unwrap();
    for kind in ["fact_set", "edge", "lesson"] {
        assert!(
            events.iter().any(|e| e["kind"] == kind),
            "missing {kind} in history"
        );
    }
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "lesson" && e["summary"] == "restart")
    );
}

async fn walk(yaml: &str, width: usize) -> Value {
    let f = open("graph-walk", yaml).await;
    remember(&f, "The switch hub links the racks.").await;
    for i in 0..width {
        link(&f, "Switch Hub", &format!("Leaf {i:02}")).await;
    }
    link(&f, "Leaf 00", "Deep Store").await;
    fact(&f, "Deep Store", "tier", "cold").await;
    recall(&f, "switch hub").await
}

fn reaches_store(out: &Value) -> bool {
    out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["entity"] == "Deep Store" && e["facts"][0]["value"] == "cold")
}

/// recall-wide
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn the_last_hop_survives_a_wide_first_hop() {
    let out = walk("{}", 12).await;
    assert!(reaches_store(&out), "missing Deep Store and its tier");
}

async fn recall(f: &Fixture, query: &str) -> Value {
    call(
        &f.app,
        "memory_recall",
        json!({"query":query,"hops":3,"verbose":true}),
    )
    .await
}

// Gateway is the seed. Switch Hub is the only way to reach the seven racks.
async fn gateway(f: &Fixture, annotated: bool) -> Value {
    remember(f, "The gateway links the switch hub.").await;
    link(f, "Gateway", "Switch Hub").await;
    for i in 0..7 {
        link(f, "Switch Hub", &format!("Rack {i}")).await;
    }
    let args = json!({"entity":"Gateway","attribute":"policy","value":"deny","distortion_tolerance":"constraint"});
    call(&f.app, "memory_fact_set", args).await;
    execute(
        &f.ready,
        "INSERT INTO memory_trace_invalidations
        SELECT 'gateway','policy',id,1e12,'source_superseded' FROM entries",
    )
    .await;
    let out = recall(f, "gateway").await;
    assert_eq!(out["seeds"], json!(["Gateway"]));
    let policy = &out["entities"][0]["facts"][0];
    assert_eq!(policy["value"], "deny", "{out}");
    for mark in ["pinned", "re_verify"] {
        assert_eq!(policy[mark] == true, annotated, "{mark}: {policy}");
    }
    out
}

/// recall-caps
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn small_expansion_and_entity_budgets_bound_the_walk() {
    let f = open("caps", "memory:\n  recall:\n    hub_floor: 3\n    hub_percentile: 50\n    expand_budget: 1\n    max_searches_per_hop: 1\n    max_total_searches: 2\n    max_entities: 9").await;
    let out = gateway(&f, true).await;
    assert_eq!(out["entities"].as_array().unwrap().len(), 2, "{out}");
    // As the seed, the hub expands. The entity cap ends this walk after one hop.
    let out = recall(&f, "switch hub").await;
    assert_eq!(out["iterations"], 1);
    assert_eq!(out["entities"].as_array().unwrap().len(), 9);
    // Both branches are below the hub threshold. The budget picks just East.
    for (branch, end) in [("East", "Primary"), ("West", "Standby")] {
        link(&f, "Router", branch).await;
        link(&f, branch, end).await;
    }
    let out = recall(&f, "router").await;
    let entities = out["entities"].as_array().unwrap();
    assert_eq!(entities.len(), 4, "{out}");
    assert!(entities.iter().any(|e| e["entity"] == "Primary"));
    assert_eq!(out["searches_issued"], 2);
    assert_eq!(out["truncated"], true);
    f.expect_count(
        1,
        "SELECT count(*) FROM retrieval_events WHERE query_text='router East'",
    )
    .await;
}

/// recall-ceiling
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn a_total_search_ceiling_reports_the_cutoff() {
    let out = walk("memory:\n  recall:\n    max_total_searches: 2", 4).await;
    assert_eq!(out["truncated"], true, "{out}");
    assert_eq!(out["searches_issued"], 2);
}

/// recall-ungated
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn zero_search_limits_allow_the_walk_to_finish() {
    let f = open("ungated", "memory:\n  recall:\n    hub_gate: false\n    hub_floor: 3\n    hub_percentile: 50\n    max_searches_per_hop: 0\n    max_total_searches: 0\n    time_budget_seconds: 0\n  cortex:\n    pin_constraints: false\n  traces:\n    enabled: false").await;
    let out = gateway(&f, false).await;
    assert_eq!(out["entities"].as_array().unwrap().len(), 9, "{out}");
    assert_ne!(out["truncated"], true);
    f.expect_count(
        1,
        "SELECT count(*) FROM retrieval_events WHERE query_text='gateway Switch Hub'",
    )
    .await;
    f.expect_count(7, "SELECT count(DISTINCT query_text) FROM retrieval_events WHERE query_text LIKE 'gateway Rack %'").await;
}

/// mcp-get
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn fetching_a_note_shows_its_facts_and_credits_one_search_once() {
    let f = open("get-and-credit", "{}").await;
    let old = "The pager rotates on Friday.";
    let new = "The pager rotates on Thursday.";
    remember(&f, old).await;
    let old_id = count(&f.ready, "SELECT id FROM entries").await;
    call(
        &f.app,
        "memory_supersede",
        json!({"old_text":old,"new_text":new}),
    )
    .await;
    let prior = call(&f.app, "memory_get", json!({"entry_id":old_id})).await;
    assert_eq!(prior["replaced_by"]["preview"], new);
    fact(&f, "Pager", "rotation", "Thursday").await;
    trace_sources(&f).await;
    let id = count(
        &f.ready,
        "SELECT id FROM entries WHERE superseded_at IS NULL",
    )
    .await;
    let from = Who {
        session: Some("caller"),
        ..Who::default()
    };
    call_from(&f.app, "memory_search", json!({"query":new}), from).await;
    for n in 1..=2 {
        let out = call_from(&f.app, "memory_get", json!({"entry_id":id}), from).await;
        assert_eq!(out["text"], new);
        assert_eq!(out["access_count"], n);
        assert_eq!(out["consolidated_into"][0]["value"], "Thursday");
    }
    f.expect_count(
        1,
        "SELECT count(*) FROM retrieval_uses WHERE used_via='get'",
    )
    .await;
    let miss = call(&f.app, "memory_get", json!({"entry_id":id+1})).await;
    assert_eq!(miss["found"], false);
    assert_eq!(miss["faded"], true);
}

/// mcp-stats
#[tokio::test]
#[ignore = "startup_ci.py gives each test a disposable bank and offline embedder"]
async fn stats_count_queries_reads_interactions_and_frequently_served_notes() {
    let f = open("read-stats", "{}").await;
    let before = call(&f.app, "memory_stats", json!({})).await;
    assert_eq!(before["retrieval_queries"], 0);
    assert_eq!(before["read_audit"]["entries"]["reads_total"], 0);
    let note = "The backup runs at noon.";
    remember(&f, note).await;
    let id = count(&f.ready, "SELECT id FROM entries").await;
    for n in 0..8 {
        let from = Who {
            session: Some(&format!("reader-{n}")),
            ..Who::default()
        };
        call_from(&f.app, "memory_search", json!({"query":note}), from).await;
    }
    call(&f.app, "memory_get", json!({"entry_id":id})).await;
    execute(&f.ready, "INSERT INTO communities (id,label,size,cohesion,computed_at) VALUES (1,'servers',2,1,10);
    INSERT INTO meta(key,value) VALUES ('graph_digest','{\"computed_at\":10}') ON CONFLICT (key) DO UPDATE SET value=EXCLUDED.value").await;
    let out = call(&f.app, "memory_stats", json!({})).await;
    assert_eq!(out["retrieval_queries"], 8);
    assert_eq!(out["interaction_count"], 1);
    assert_eq!(out["communities"], 1);
    assert_eq!(out["graph_digest_at"], 10);
    assert!(
        out["bands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["hit_count"] == 8)
    );
    let audit = &out["read_audit"];
    assert_eq!(audit["entries"]["reads_total"], 1);
    assert_eq!(audit["graduation_candidates"][0]["entry_id"], id);
    assert_eq!(audit["graduation_candidates"][0]["sessions_served"], 8);
}
