//! Console writes and search reads through the HTTP handler, including
//! the bank state a second request would observe.

use super::{LOOPBACK, TOKEN, app, get, send};
use crate::store::gate_tests::{Fixture, call, count, execute, open, place, query_row};
use serde_json::{Value, json};

async fn post(f: &Fixture, action: &str, args: Value) -> (u16, Value) {
    // Keep the HTTP handler off the test thread's small debug stack.
    Box::pin(send(
        &f.app,
        "POST",
        &format!("/api/{action}"),
        &LOOPBACK,
        &args.to_string(),
    ))
    .await
}

async fn read(f: &Fixture, path: &str) -> Value {
    let (status, body) = get(&f.app, path).await;
    assert_eq!(status, 200, "{path}: {body}");
    body
}

async fn note(f: &Fixture, text: &str) {
    let out = call(&f.app, "memory_store", json!({"text":text})).await;
    assert_eq!(out["stored"], true, "{out}");
}

async fn write(f: &Fixture, action: &str, args: Value) -> Value {
    let (status, body) = post(f, action, args).await;
    assert_eq!(status, 200, "{action}: {body}");
    body
}

const SET: &str = "facts/set";
const FORGET: &str = "facts/forget";

/// Value cases of console-facts-raw-fields
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn non_text_fact_values_keep_their_types() {
    let f = open("raw-facts", "{}").await;
    for raw in [json!(0), json!(false), json!(0.0), json!([]), json!({})] {
        let args = json!({"entity":"Server","attribute":"host","value":raw});
        let (status, body) = post(&f, SET, args.clone()).await;
        if raw.is_object() {
            assert_eq!(status, 400);
            assert!(body["error"].as_str().unwrap().contains("value"));
        } else {
            assert_eq!(status, 200, "{body}");
            let list = read(&f, "/api/facts").await;
            assert_eq!(list["entries"][0]["value"], raw, "{list}");
            assert_eq!(write(&f, FORGET, args).await["removed"], 1);
        }
        f.expect_count(0, "SELECT count(*) FROM facts").await;
    }
}

/// console-facts-null, console-facts-null-audit
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn a_null_fact_never_replaces_the_value_or_enters_its_history() {
    let f = open("null-facts", "{}").await;
    let valid = json!({"entity":"Server","attribute":"host","value":"alpha","origin":"user"});
    let mut bad = valid.clone();
    bad["value"] = Value::Null;
    assert_eq!(post(&f, SET, bad.clone()).await.0, 400);
    assert_eq!(read(&f, "/api/facts").await["count"], 0);
    assert_eq!(write(&f, FORGET, bad.clone()).await["removed"], 0);
    write(
        &f,
        SET,
        json!({"entity":"Server","attribute":"host","value":"prior","origin":"user"}),
    )
    .await;
    write(&f, SET, valid).await;
    assert_eq!(post(&f, SET, bad).await.0, 400);
    let h = read(&f, "/api/facts/history?entity=Server&attribute=host").await;
    assert_eq!(h["count"], 2, "{h}");
    assert_eq!(read(&f, "/api/facts").await["entries"][0]["value"], "alpha");
    f.expect_count(1, "SELECT count(*) FROM meta WHERE key='cortex_supersession_log' AND value->-1->>'old_value'='prior' AND value->-1->>'new_value'='alpha'").await;
    assert_eq!(
        write(&f, FORGET, json!({"entity":"Server"})).await["removed"],
        2
    );
    f.expect_count(
        1,
        "SELECT count(*) FROM meta WHERE key='cortex_supersession_log' AND value='[]'::jsonb",
    )
    .await;
}

/// console-facts-forget
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn forgetting_a_slot_clears_only_its_own_read_count() {
    let f = open("forget-facts", "{}").await;
    for (entity, attribute) in [
        ("Console DB", "host"),
        ("Console DB", "port"),
        ("Peer", "host"),
    ] {
        write(
            &f,
            SET,
            json!({"entity":entity,"attribute":attribute,"value":"one"}),
        )
        .await;
    }
    execute(&f.ready, "INSERT INTO slot_reads (entity_norm,attribute_norm,read_count) VALUES ('console-db','host',3),('console-db','port',2)").await;
    for args in [
        json!({}),
        json!({"attribute":"host"}),
        json!({"entity":7}),
        json!({"entity":"Console DB","attribute":["host"]}),
    ] {
        assert!(post(&f, FORGET, args).await.0 >= 400);
    }
    let out = write(
        &f,
        FORGET,
        json!({"entity":"console_db","attribute":"Host"}),
    )
    .await;
    assert_eq!(out["removed"], 1);
    assert_eq!(
        count(&f.ready, "SELECT sum(read_count)::bigint FROM slot_reads").await,
        2
    );
    assert_eq!(
        write(&f, FORGET, json!({"entity":"Console DB"})).await["removed"],
        1
    );
    f.expect_count(0, "SELECT count(*) FROM slot_reads").await;
    assert_eq!(read(&f, "/api/facts").await["entries"][0]["entity"], "Peer");
}

async fn refused(f: &Fixture, action: &str, args: Value, reason: &str) {
    let out = write(f, action, args).await;
    assert_eq!(out["reason"], reason, "{out}");
    assert_eq!(out["superseded_count"], 0);
    assert!(out["error"].is_string());
}

/// console-supersede, console-consolidate
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn corrections_and_merges_validate_every_selector_before_retirement() {
    let f = open("web-corrections", "{}").await;
    let fix = "supersede";
    let merge = "consolidate";
    let a = "The first node.";
    let b = "The second node.";
    note(&f, a).await;
    note(&f, b).await;
    let id = count(&f.ready, "SELECT min(id) FROM entries").await;
    let id2 = count(&f.ready, "SELECT max(id) FROM entries").await;
    for action in [fix, merge] {
        assert_eq!(post(&f, action, json!({})).await.0, 405);
        refused(
            &f,
            action,
            json!({"new_text":"no target"}),
            "invalid_selector",
        )
        .await;
        for text in [Value::Null, json!(7), json!([]), json!(" ")] {
            refused(&f, action, json!({"new_text":text}), "empty_input").await;
        }
    }
    let invalid = "invalid_selector";
    for bad in [
        json!("7"),
        json!(true),
        json!(1.5),
        json!(0),
        json!(-1),
        json!([]),
    ] {
        refused(&f, fix, json!({"entry_id":bad,"new_text":"x"}), invalid).await;
        refused(
            &f,
            merge,
            json!({"entry_ids":[bad],"new_text":"x"}),
            invalid,
        )
        .await;
    }
    for (action, args, reason) in [
        (
            fix,
            json!({"entry_id":id,"old_text":a,"new_text":"x"}),
            invalid,
        ),
        (fix, json!({"old_text":7,"new_text":"x"}), invalid),
        (
            fix,
            json!({"old_text":"absent","new_text":"x"}),
            "target_not_found",
        ),
        (
            merge,
            json!({"entry_ids":[id],"replaces":[b],"new_text":"x"}),
            invalid,
        ),
        (merge, json!({"replaces":[],"new_text":"x"}), "empty_input"),
        (merge, json!({"replaces":[7],"new_text":"x"}), invalid),
        (
            merge,
            json!({"entry_ids":[id,999999],"new_text":"x"}),
            "target_not_found",
        ),
    ] {
        refused(&f, action, args, reason).await;
    }
    f.expect_count(
        2,
        "SELECT count(*) FROM entries WHERE superseded_at IS NULL",
    )
    .await;
    let merged = write(
        &f,
        merge,
        json!({"entry_ids":[id,id2,id],"new_text":"  Both nodes. ","tags":[" Ops ","ops"]}),
    )
    .await;
    assert_eq!(merged["superseded_count"], 2);
    f.expect_count(1, "SELECT count(*) FROM entries WHERE text='Both nodes.' AND source='consolidation' AND tags='[\"ops\"]'::jsonb").await;
    refused(
        &f,
        fix,
        json!({"entry_id":id,"new_text":"x"}),
        "target_superseded",
    )
    .await;
    refused(
        &f,
        merge,
        json!({"entry_ids":[id],"new_text":"x"}),
        "target_superseded",
    )
    .await;
    let merged_id = count(
        &f.ready,
        "SELECT id FROM entries WHERE superseded_at IS NULL",
    )
    .await;
    for request in [
        json!({"entry_id":merged_id,"new_text":" The two nodes. "}),
        json!({"old_text":"The two nodes.","new_text":"Three nodes."}),
    ] {
        assert_eq!(write(&f, fix, request).await["superseded_count"], 1);
    }
    f.expect_count(1, "SELECT count(*) FROM entries WHERE text='Three nodes.' AND source='correction' AND superseded_at IS NULL").await;
}

/// console-consolidate-source, console-consolidate-source-filtered
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn a_merge_checks_content_before_converting_its_source() {
    let f = open(
        "source-filter",
        "memory:\n  meta_filter:\n    enabled: true",
    )
    .await;
    let mut old = "The service starts at noon.".to_string();
    note(&f, &old).await;
    let bad =
        json!({"replaces":[old],"new_text":"I don't have any saved memories.","source":{"x":"y"}});
    refused(&f, "consolidate", bad, "replacement_rejected").await;
    for (raw, expected) in [
        (json!(7), "7"),
        (json!(true), "true"),
        (json!(3.5), "3.5"),
        (json!(["user"]), "{user}"),
        (json!([1, 2]), "{1,2}"),
        (json!(false), "consolidation"),
        (json!(0), "consolidation"),
        (json!([]), "consolidation"),
    ] {
        let next = format!("{old} Updated.");
        let args = json!({"replaces":[old],"new_text":next,"source":raw});
        assert_eq!(write(&f, "consolidate", args).await["superseded_count"], 1);
        let row = f
            .ready
            .storage
            .client()
            .query_one(
                "SELECT source FROM entries WHERE superseded_at IS NULL",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, String>(0), expected);
        old = next;
    }
}

/// console-graph-actions
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn malformed_graph_edits_do_not_reach_the_graph() {
    let f = open("graph-edits", "{}").await;
    for action in [
        "assign-scope",
        "unrelate",
        "relate",
        "bless-edge",
        "dismiss-duplicate",
        "delete-entity",
        "merge",
        "accept-proposal",
        "reject-proposal",
        "accept-entity-merge",
        "accept-entity-junk",
        "reject-entity-proposal",
    ] {
        let path = format!("graph/{action}");
        let (code, body) = post(&f, &path, json!({})).await;
        assert_eq!(code, 405, "{path}");
        assert_eq!(body["path"], format!("/api/{path}"));
    }
    for (name, args) in [
        ("assign-scope", json!({"entity":7,"source":"cli"})),
        (
            "relate",
            json!({"src":"Alpha","relation":true,"dst":"Beta"}),
        ),
        ("merge", json!({"from":["Alpha"],"into":"Beta"})),
    ] {
        let (code, body) = post(&f, &format!("graph/{name}"), args).await;
        assert!(code >= 400 || body.get("error").is_some(), "{name}: {body}");
    }
    f.expect_count(0, "SELECT count(*) FROM entities").await;
    f.expect_count(0, "SELECT count(*) FROM edges").await;
}

/// cli-briefing-no-coordination, console-agents-off, console-maintainer-board-off
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn a_disabled_board_shows_neither_peers_nor_maintainer_mail() {
    let f = open("no-board", "coordination:\n  enabled: false").await;
    let caller = crate::store::gate_tests::Who {
        session: Some("peer"),
        ..Default::default()
    };
    crate::store::gate_tests::call_from(
        &f.app,
        "memory_store",
        json!({"text":"Peer is working."}),
        caller,
    )
    .await;
    for path in ["/api/agents", "/api/agents?limit=0"] {
        let out = read(&f, path).await;
        assert_eq!(out["enabled"], false);
        assert_eq!(out["available"], false);
        assert_eq!(out["peers"], json!([]));
    }
    assert_eq!(read(&f, "/api/overview").await["counts"]["entries"], 1);
    let briefing = read(&f, "/api/briefing").await;
    assert!(briefing.get("coordination").is_none());
    assert!(
        !briefing["markdown"]
            .as_str()
            .unwrap()
            .contains("Other open sessions")
    );
    let (status, out) = maintainer(&f, "/api/maintainer").await;
    assert_eq!(status, 503, "{out}");
    assert_eq!(out["error"], "coordination_unavailable");
}

async fn maintainer(f: &Fixture, path: &str) -> (u16, Value) {
    let authed = app(&f.svc, Some(TOKEN));
    send(
        &authed,
        "GET",
        path,
        &[LOOPBACK[0], ("authorization", &format!("Bearer {TOKEN}"))],
        "",
    )
    .await
}

/// console-maintainer-not-admitted
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn maintainer_reads_require_board_admission() {
    let f = open(
        "board-admission",
        "coordination:\n  allowed_principals: [someone-else]",
    )
    .await;
    for path in ["/api/maintainer", "/api/maintainer/inbox"] {
        let (status, out) = maintainer(&f, path).await;
        assert_eq!(status, 403, "{out}");
        assert_eq!(out["error"], "principal_not_allowed");
    }
}

/// log-off
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn searches_still_answer_with_logging_and_facts_disabled() {
    let f = open(
        "no-log",
        "memory:\n  retrieval_log:\n    enabled: false\n  cortex:\n    enabled: false",
    )
    .await;
    note(&f, "The server runs backups.").await;
    for path in ["/api/search?q=backups", "/api/search?q=server"] {
        assert_eq!(
            read(&f, path).await["entries"][0]["text"],
            "The server runs backups."
        );
    }
    for sql in [
        "SELECT count(*) FROM retrieval_events",
        "SELECT count(*) FROM facts",
        "SELECT count(*) FROM slot_reads",
    ] {
        assert_eq!(count(&f.ready, sql).await, 0);
    }
}

/// log-off-control, confidence-floor
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn each_search_logs_one_event_on_either_side_of_the_confidence_floor() {
    let f = open("confidence", "memory:\n  search_confidence_floor: 0.6").await;
    let text = "The server runs backups.";
    note(&f, text).await;
    let q = query_row(&f.ready, "catalogue");
    for (i, similarity) in [0.45, 0.85].into_iter().enumerate() {
        place(&f.ready, &q, Some((text, similarity)));
        let out = read(&f, "/api/search?q=catalogue").await;
        assert_eq!(out["low_confidence"], i == 0, "{out}");
        assert_eq!(out["count"], 1);
        f.expect_count(
            i as i64 + 1,
            "SELECT count(*) FROM retrieval_events WHERE query_text='catalogue'",
        )
        .await;
    }
}

/// pointer-expired, mcp-transport-session
#[tokio::test]
#[ignore = "startup_ci.py with the legacy switch set in this test's child process"]
async fn an_expired_pointer_yields_to_request_session_headers() {
    let f = open("expired-pointer", "{}").await;
    note(&f, "The server runs backups.").await;
    execute(&f.ready,r#"INSERT INTO meta(key,value) VALUES ('active_session_pointer','{"session_id":"expired","ts":1}')
        ON CONFLICT(key) DO UPDATE SET value=EXCLUDED.value"#).await;
    for (transport, header, expected) in [
        (None, None, None),
        (Some("wire"), None, Some("wire")),
        (Some(""), None, Some("")),
        (Some("wire"), Some("chosen"), Some("chosen")),
    ] {
        let mut headers = LOOPBACK[..2].to_vec();
        if let Some(t) = transport {
            headers.push(("mcp-session-id", t));
        }
        if let Some(h) = header {
            headers.push(("x-pl-session", h));
        }
        let (code, _) = send(&f.app, "GET", "/api/search?q=server", &headers, "").await;
        assert_eq!(code, 200);
        let h = headers
            .into_iter()
            .fold(axum::http::HeaderMap::new(), |mut h, (name, v)| {
                h.insert(name, v.parse().unwrap());
                h
            });
        let ident = crate::mcp::identity::call_identity("default", &h);
        let tool = "memory_search";
        let args = crate::mcp::binding::tool(tool)
            .unwrap()
            .bind(tool, json!({"query":"server"}).as_object().unwrap())
            .unwrap();
        let call = crate::mcp::dispatch::ToolCall {
            ident: &ident,
            args: &args,
        };
        crate::mcp::dispatch::registry()[tool](&f.app, call)
            .await
            .unwrap();
        let rows = f
            .ready
            .storage
            .client()
            .query(
                "SELECT session_id FROM retrieval_events ORDER BY id DESC LIMIT 2",
                &[],
            )
            .await
            .unwrap();
        for row in rows {
            assert_eq!(row.get::<_, Option<String>>(0).as_deref(), expected);
        }
    }
    f.expect_count(8, "SELECT count(*) FROM retrieval_events")
        .await;
}

/// Times and numbers another program stored leave a search exactly as Python
/// wrote them: shortest floats, and no spelling that only jsonb keeps.
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn stored_numbers_leave_a_search_as_python_wrote_them() {
    let yaml = "memory:\n  search_confidence_floor: 0.0\n  search:\n    min_score: 0.0\n";
    let f = open("stored-numbers", yaml).await;
    for text in ["The server runs.", "The backup runs.", "The mail runs."] {
        note(&f, text).await;
    }
    execute(
        &f.ready,
        r#"UPDATE entries SET ts = CASE text WHEN 'The server runs.' THEN -847044394961070.2
             WHEN 'The backup runs.' THEN 93026504287663.12 ELSE 1000000000000000.2 END;
           UPDATE entries SET slots = '[["daemon", "port", 1.10, true],
             ["daemon", "ratio", 2.50, true], ["daemon", "hundred", 1E2, true],
             ["daemon", "tiny", 1e-7, true], ["daemon", "huge", 12345678901234567890, true]]'
             WHERE text = 'The server runs.'"#,
    )
    .await;
    let f = Box::pin(f.reopen()).await;
    let path = "/api/search?q=runs&top_k=3&disable_recency_boost=true";
    let found = read(&f, path).await;
    let mut times = Vec::new();
    for entry in found["entries"].as_array().unwrap() {
        // The numbers of a parsed answer keep the spelling they came with.
        times.push(entry["timestamp"].to_string());
        if entry["text"] == "The server runs." {
            let values = entry["slots"].as_array().unwrap().iter();
            let values: Vec<_> = values.map(|slot| slot["value"].to_string()).collect();
            assert_eq!(
                values,
                ["1.1", "2.5", "100", "1e-07", "12345678901234567890"]
            );
        }
    }
    times.sort();
    let stored = [
        "-847044394961070.2",
        "1000000000000000.2",
        "93026504287663.12",
    ];
    assert_eq!(times, stored, "{found}");
}

/// A search takes only the bands of the settings and their number of hits
/// when it asks for none; the board takes no call without a board address.
#[tokio::test]
#[ignore = "startup_ci.py with an isolated bank"]
async fn a_search_keeps_to_the_settings_and_the_board_wants_an_address() {
    let f = open(
        "custom-bands",
        "memory:\n  top_k: 2\n  search_confidence_floor: 0.0\n  search:\n    min_score: 0.0\n  \
         miras:\n    preset: custom\n    bands:\n      - name: hot\n",
    )
    .await;
    let none =
        |query: &str| json!({"entries": [], "query": query, "count": 0, "low_confidence": true});
    assert_eq!(read(&f, "/api/search?q=runs").await, none("runs"));
    for text in ["The server runs.", "The backup runs.", "The mail runs."] {
        note(&f, text).await;
    }
    let runs = "/api/search?q=runs";
    assert_eq!(read(&f, runs).await["count"], 3);
    assert_eq!(read(&f, &format!("{runs}&band=hot")).await["count"], 3);
    assert_eq!(read(&f, &format!("{runs}&top_k=1")).await["count"], 1);
    assert_eq!(read(&f, &format!("{runs}&top_k=0")).await["count"], 2);
    assert_eq!(read(&f, "/api/search?q=").await, none(""));
    for path in [&format!("{runs}&band=flat"), "/api/search?band=flat"] {
        let (status, body) = get(&f.app, path).await;
        let error = "unknown band name(s) ['flat'] \u{2014} this preset has ['hot']";
        assert_eq!((status, body), (400, json!({"error": error})), "{path}");
    }

    let app = app(&f.svc, Some(TOKEN));
    let bearer = format!("Bearer {TOKEN}");
    let headers = [
        ("authorization", bearer.as_str()),
        ("content-type", "application/json"),
    ];
    let receive = "/api/coordination/receive";
    let answer = Box::pin(send(&app, "POST", receive, &headers, "{}")).await;
    let error = json!({"error": "instance_authentication_required"});
    assert_eq!(answer, (401, error));
}
