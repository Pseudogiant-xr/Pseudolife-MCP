//! The session handle on every memory tool (#2437): the session start tells
//! an agent to pass `episode="<handle>"`, so each tool takes it. A call that
//! records an episode is attributed to the handle's; anywhere else the
//! handle changes nothing. The two exact episode filters are exceptions
//! to the instruction to pass the handle (#2562).
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`) on a disposable bank with
//! the offline embedder, through the real binder and tool bodies.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::dispatch::{CallIdentity, ToolCall, registry};
use crate::service::Ready;
use crate::session_hook::{SessionStartQuery, hook_session_start};
use crate::store::gate_tests::{Fixture, Who, call_from, count, execute, open, try_call};

const A: Who<'static> = Who {
    writer: None,
    session: Some("session-a"),
};
const B: Who<'static> = Who {
    writer: None,
    session: Some("session-b"),
};
const UNKNOWN: &str = "ffffffffffff";
const WARNING: &str = "unknown or closed episode handle";

/// A bank with a note of session A and one of session B, and both sessions'
/// root episodes.
async fn two_sessions(label: &str) -> (Fixture, String, String) {
    let f = open(label, "").await;
    for (text, who) in [
        ("The heron nests by the north pond", A),
        ("A lighthouse keeper logs every storm", B),
    ] {
        let out = call_from(&f.app, "memory_store", json!({"text": text}), who).await;
        assert_eq!(out["stored"], true, "fixture: {out}");
    }
    let root = |key: &'static str| {
        let ready = f.ready.clone();
        async move {
            text(
                &ready,
                "SELECT id FROM episodes WHERE parent_id IS NULL AND session_key = $1",
                key,
            )
            .await
            .expect("fixture: a store opens its session's root")
        }
    };
    let (a, b) = (root("session-a").await, root("session-b").await);
    (f, a, b)
}

/// The one text value `sql` finds for `arg`.
async fn text(ready: &Ready, sql: &'static str, arg: &str) -> Option<String> {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one(sql, &[&arg]).await.map(|r| r.get(0))
    })
    .await
    .unwrap()
}

/// `(session_id, episode_id)` of the newest event of `sql`.
async fn event(ready: &Ready, sql: &'static str) -> (Option<String>, Option<String>) {
    crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query_one(sql, &[]).await.map(|r| (r.get(0), r.get(1)))
    })
    .await
    .unwrap()
}

const SEARCH_EVENT: &str =
    "SELECT session_id, episode_id FROM retrieval_events ORDER BY id DESC LIMIT 1";
const LESSON_EVENT: &str =
    "SELECT session_id, episode_id FROM lesson_search_events ORDER BY id DESC LIMIT 1";

fn with(mut args: Value, episode: &str) -> Value {
    args["episode"] = json!(episode);
    args
}

fn ids(out: &Value) -> Vec<i64> {
    out["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("no entries: {out}"))
        .iter()
        .filter_map(|e| e["id"].as_i64())
        .collect()
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_read_takes_the_handle_and_records_the_episode_it_names() {
    let (f, root_a, root_b) = two_sessions("handle-reads").await;
    let handle = &root_b[..12];
    let search = json!({"query": "heron north pond"});
    for (tool, args, newest) in [
        ("memory_search", search.clone(), SEARCH_EVENT),
        ("memory_recall", search.clone(), SEARCH_EVENT),
        ("memory_lesson_search", search.clone(), LESSON_EVENT),
    ] {
        let plain = call_from(&f.app, tool, args.clone(), A).await;
        let session = Some("session-a".to_string());
        assert_eq!(
            event(&f.ready, newest).await,
            (session.clone(), Some(root_a.clone())),
            "{tool} without a handle"
        );
        // The handle never changes what a read answers.
        let handled = call_from(&f.app, tool, with(args.clone(), handle), A).await;
        assert_eq!(handled["count"], plain["count"], "{tool}: {handled}");
        assert!(
            handled.get("episode_warning").is_none(),
            "{tool}: {handled}"
        );
        assert_eq!(
            event(&f.ready, newest).await,
            (session.clone(), Some(root_b.clone())),
            "{tool} with session B's handle"
        );
        // One that names no open episode is ignored without a word.
        let unknown = call_from(&f.app, tool, with(args, UNKNOWN), A).await;
        assert!(
            unknown.get("episode_warning").is_none(),
            "{tool}: {unknown}"
        );
        assert_eq!(
            event(&f.ready, newest).await,
            (session, Some(root_a.clone())),
            "{tool} with an unknown handle"
        );
    }

    // `episodes` is the result filter it was, with and without a handle.
    let all = ids(&call_from(&f.app, "memory_search", search.clone(), A).await);
    assert_eq!(all.len(), 2, "fixture: both notes are found: {all:?}");
    let mut filtered = search.clone();
    filtered["episodes"] = json!([root_b]);
    let of_b = ids(&call_from(&f.app, "memory_search", filtered.clone(), A).await);
    assert_eq!(of_b.len(), 1, "episodes filters to session B's note");
    let handled = with(filtered, &root_a[..12]);
    assert_eq!(
        ids(&call_from(&f.app, "memory_search", handled, A).await),
        of_b,
        "a handle beside episodes changes no result"
    );

    // The search still belongs to the caller's session, so `used_ids` is
    // credited whether or not the outcome carries the handle too.
    let served = ids(&call_from(&f.app, "memory_search", with(search.clone(), handle), A).await);
    for args in [
        json!({"task": "t", "outcome": "success", "used_ids": [served[0]]}),
        json!({"task": "t", "outcome": "success", "used_ids": [served[0]], "episode": handle}),
    ] {
        let out = call_from(&f.app, "memory_outcome", args, A).await;
        assert_eq!(out["used_ids_recorded"], 1, "{out}");
    }

    // A read never reopens a closed episode: the caller's own stands.
    execute(
        &f.ready,
        "UPDATE episodes SET ended_at = started_at + 1 WHERE session_key = 'session-b'",
    )
    .await;
    call_from(&f.app, "memory_search", with(search, handle), A).await;
    assert_eq!(event(&f.ready, SEARCH_EVENT).await.1, Some(root_a));
    assert_eq!(
        count(
            &f.ready,
            "SELECT count(*) FROM episodes WHERE session_key = 'session-b' AND ended_at IS NOT NULL"
        )
        .await,
        1,
        "the closed episode stays closed"
    );
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_write_takes_the_handle_as_memory_store_does() {
    let (f, root_a, root_b) = two_sessions("handle-writes").await;
    let handle = &root_b[..12];
    // No session has registered itself, so a call with neither header nor
    // handle belongs to none.
    let none = Who::default();
    let replacement = |tool: &str, old: &str, new: &str| match tool {
        "memory_supersede" => json!({"old_text": old, "new_text": new}),
        _ => json!({"replaces": [old], "new_text": new}),
    };
    for tool in ["memory_supersede", "memory_consolidate"] {
        for (who, from) in [("a header", A), ("no header", none)] {
            let old = format!("Old {tool} note under {who}");
            let new = format!("New {tool} note under {who}");
            call_from(&f.app, "memory_store", json!({"text": old}), A).await;
            let args = with(replacement(tool, &old, &new), handle);
            let out = call_from(&f.app, tool, args, from).await;
            assert_eq!(out["new_memory_stored"], true, "{tool}: {out}");
            assert!(out.get("episode_warning").is_none(), "{tool}: {out}");
            assert_eq!(
                text(
                    &f.ready,
                    "SELECT episode_id FROM entries WHERE text = $1",
                    &new
                )
                .await,
                Some(root_b.clone()),
                "{tool} under {who}: the replacement belongs to the handle's episode"
            );
        }
        let (old, new) = (format!("Old {tool} control"), format!("New {tool} control"));
        call_from(&f.app, "memory_store", json!({"text": old}), A).await;
        let out = call_from(
            &f.app,
            tool,
            with(replacement(tool, &old, &new), UNKNOWN),
            A,
        )
        .await;
        assert_eq!(out["episode_warning"], WARNING, "{tool}: {out}");
        assert_eq!(
            text(
                &f.ready,
                "SELECT episode_id FROM entries WHERE text = $1",
                &new
            )
            .await,
            Some(root_a.clone()),
            "{tool}: an unknown handle leaves the caller's own episode"
        );
    }

    let fact = |tool: &str, slot: &str| match tool {
        "memory_set_add" => json!({"entity": "Atlas", "attribute": slot, "member": "alice"}),
        _ => json!({"entity": "Atlas", "attribute": slot, "value": "blue",
                    "source_url": "https://example.com/atlas", "source_quote": "blue"}),
    };
    for (tool, stamped) in [
        (
            "memory_set_add",
            "SELECT session_id FROM facts WHERE attribute = $1",
        ),
        (
            "memory_world_set",
            "SELECT session_id FROM world_facts WHERE attribute = $1",
        ),
    ] {
        // The handle's session, unless a session header outranks it.
        for (slot, from, want) in [("bare", none, "session-b"), ("headed", A, "session-a")] {
            let out = call_from(&f.app, tool, with(fact(tool, slot), handle), from).await;
            assert!(out.get("episode_warning").is_none(), "{tool}: {out}");
            assert_eq!(
                text(&f.ready, stamped, slot).await.as_deref(),
                Some(want),
                "{tool} at {slot}: {out}"
            );
        }
        let out = call_from(&f.app, tool, with(fact(tool, "unknown"), UNKNOWN), A).await;
        assert_eq!(out["episode_warning"], WARNING, "{tool}: {out}");
        let out = call_from(&f.app, tool, fact(tool, "plain"), A).await;
        assert!(out.get("episode_warning").is_none(), "{tool}: {out}");
    }

    // A handle names a closed session too and reopens it, but only for a
    // call that is not refused before the write.
    let closed = || async {
        let ws = f.ready.write.lock().await;
        let root = ws.log.episodes.iter().find(|e| e.id == root_b).unwrap();
        root.ended_at.is_some()
    };
    {
        let mut ws = f.ready.write.lock().await;
        let root = ws.log.episodes.iter_mut().find(|e| e.id == root_b).unwrap();
        root.ended_at = Some(crate::episodes::now());
    }
    let session = format!("session:{}", "0a".repeat(16));
    // Words no compressor shortens: too long for a list item.
    let long: String = (0..900_u64)
        .map(|i| format!("w{:x} ", i.wrapping_mul(0x9e37_79b9_7f4a_7c15)))
        .collect();
    let single = json!({"entity": "one value", "attribute": "uses", "value": long});
    call_from(&f.app, "memory_fact_set", single, A).await;
    for (tool, refused) in [
        (
            "memory_set_add",
            json!({"entity": session, "attribute": "handoff", "member": "alice"}),
        ),
        (
            "memory_set_add",
            json!({"entity": "a", "attribute": "uses", "member": "b\0c"}),
        ),
        (
            "memory_set_add",
            json!({"entity": "one value", "attribute": "uses", "member": "x"}),
        ),
        (
            "memory_fact_set",
            json!({"entity": "a", "attribute": "is", "value": "b\0c"}),
        ),
        (
            "memory_world_set",
            json!({"entity": "a", "attribute": "is", "value": "b\0c"}),
        ),
        ("memory_store", json!({"text": "b\0c"})),
        (
            "memory_supersede",
            json!({"old_text": "New memory_supersede control", "new_text": "b\0c"}),
        ),
    ] {
        try_call(&f.app, tool, with(refused, handle), none)
            .await
            .expect_err("refused before the write");
        assert!(closed().await, "a refused {tool} leaves the session closed");
    }
    let out = call_from(
        &f.app,
        "memory_set_add",
        with(fact("memory_set_add", "resumed"), handle),
        none,
    )
    .await;
    assert!(out.get("episode_warning").is_none(), "{out}");
    assert!(!closed().await, "an admitted call resumes the session");
}

/// The handle in a session-start answer.
fn advertised(answer: &str) -> &str {
    let (_, rest) = answer
        .split_once("pass episode=\"")
        .unwrap_or_else(|| panic!("no handle in: {answer}"));
    rest.split_once('"').unwrap().0
}

async fn start_session(f: &Fixture, session: &str, source: &str) -> String {
    let q = SessionStartQuery {
        principal: Some("default"),
        session_id: Some(session),
        source: Some(source),
        plugin_version: None,
        plugin_hooks_digest: None,
        launcher: None,
        project: None,
        token_rejected: false,
    };
    hook_session_start(&f.app, q).await
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_hook_names_both_exact_episode_filters() {
    let (f, root_a, _) = two_sessions("handle-exceptions").await;
    for source in ["startup", "resume", "compact"] {
        let answer = start_session(&f, "session-a", source).await;
        assert_eq!(advertised(&answer), &root_a[..12]);
        assert!(answer.contains("except memory_forget and memory_consolidation_candidates"));
        assert!(!answer.contains("every memory tool that accepts it."));
        assert!(!answer.contains("every tool that accepts it."));
    }
}

/// These selectors are exact episode ids. Expanding or ignoring the
/// advertised handle could turn an empty match into a bulk delete.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_session_handle_is_never_a_delete_selector() {
    let (f, root_a, root_b) = two_sessions("handle-filter").await;
    let answer = start_session(&f, "session-a", "startup").await;
    let handle = advertised(&answer);
    let note = "The heron nests by the north pond";
    let filter = json!({"scope": "memory", "text": note});
    for episode in [handle, &root_b] {
        let out = call_from(&f.app, "memory_forget", with(filter.clone(), episode), A).await;
        assert_eq!(out["deleted_count"], 0, "{out}");
        assert!(out["note"].as_str().unwrap().contains("episode"), "{out}");
    }
    let out = call_from(
        &f.app,
        "memory_consolidation_candidates",
        json!({"query": "heron", "episode": handle, "min_cluster_size": 1}),
        A,
    )
    .await;
    assert_eq!(out["count"], 0, "{out}");
    assert!(out["note"].as_str().unwrap().contains("episode"), "{out}");

    let out = call_from(&f.app, "memory_forget", with(filter, &root_a), A).await;
    assert_eq!(out["deleted_count"], 1, "{out}");
    let out = call_from(
        &f.app,
        "memory_forget",
        json!({"scope": "memory", "episode": root_b}),
        A,
    )
    .await;
    assert_eq!(out["deleted_count"], 1, "the other session's note survived");
}

/// A compaction inside a sub-task: the handle it hands out still names the
/// session, for a read and for a write, while another session is active.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_handle_of_a_session_start_inside_a_sub_task_names_the_session() {
    let (f, root_a, _) = two_sessions("handle-sub-task").await;

    let first = start_session(&f, "session-a", "startup").await;
    assert_eq!(advertised(&first), &root_a[..12]);
    let sub = call_from(
        &f.app,
        "memory_episode_start",
        json!({"title": "Sub-task"}),
        A,
    )
    .await;
    assert_eq!(sub["parent_id"], json!(root_a), "fixture: {sub}");
    let compacted = start_session(&f, "session-a", "compact").await;
    let handle = advertised(&compacted);
    assert_eq!(handle, &root_a[..12]);

    // Another session takes the pointer, and the client sends no header.
    start_session(&f, "session-b", "startup").await;
    let none = Who::default();
    let search = json!({"query": "heron north pond"});
    call_from(&f.app, "memory_search", with(search, handle), none).await;
    assert_eq!(
        event(&f.ready, SEARCH_EVENT).await,
        (Some("session-b".into()), Some(root_a.clone())),
        "the event has the caller's session and the handle's episode"
    );
    let note = "The boathouse key hangs behind the clock";
    let out = call_from(
        &f.app,
        "memory_store",
        with(json!({"text": note}), handle),
        none,
    )
    .await;
    assert!(out.get("episode_warning").is_none(), "{out}");
    assert_eq!(
        text(
            &f.ready,
            "SELECT episode_id FROM entries WHERE text = $1",
            note
        )
        .await,
        Some(root_a)
    );
}

/// The board's own `agents` action takes an `episode` that counts its rows
/// (`episode_rows`); the handle on `memory_agents` must never reach it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_board_list_ignores_the_handle() {
    let (f, root_a, _) = two_sessions("handle-board").await;
    let token = "handle-board-token";
    let app = crate::http::App::new(
        f.svc.clone(),
        crate::auth::EnvTokens::from_lookup(&|k| {
            (k == "PSEUDOLIFE_MCP_TOKEN").then(|| token.to_string())
        }),
        Arc::new(crate::auth::PrincipalStore::new()),
        None,
        f.app.board.clone(),
    );
    let mut agents = Vec::new();
    for (label, episode) in [("viewer", "session-a"), ("peer", "session-b")] {
        let params: Map<String, Value> =
            json!({"label": label, "project": "p", "episode": episode})
                .as_object()
                .unwrap()
                .clone();
        agents.push(
            app.board
                .dispatch("register", params, &HashMap::new(), "default")
                .await
                .unwrap_or_else(|e| panic!("fixture: register {label}: {e:?}")),
        );
    }
    let mut ident = CallIdentity {
        principal: "default".into(),
        writer: "fixture".into(),
        header_session: Some("session-a".into()),
        transport_session: None,
        headers: Default::default(),
    };
    for (name, value) in [
        ("authorization", format!("Bearer {token}")),
        ("x-pl-agent", agents[0]["agent_id"].as_str().unwrap().into()),
        (
            "x-pl-agent-key",
            agents[0]["credential"].as_str().unwrap().into(),
        ),
    ] {
        ident.headers.insert(name, value.parse().unwrap());
    }
    for args in [
        json!({"action": "list"}),
        json!({"action": "list", "episode": &root_a[..12]}),
        json!({"action": "list", "episode": "session-a"}),
    ] {
        let bound = super::binding::tool("memory_agents")
            .unwrap()
            .bind("memory_agents", args.as_object().unwrap())
            .unwrap_or_else(|e| panic!("{args} refused: {e}"));
        let out = registry()["memory_agents"](
            &app,
            ToolCall {
                args: &bound,
                ident: &ident,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{args} failed: {e:?}"));
        let listed: Vec<&str> = out["agents"]
            .as_array()
            .unwrap_or_else(|| panic!("{args}: {out}"))
            .iter()
            .filter_map(|a| a["agent_id"].as_str())
            .collect();
        assert_eq!(
            listed,
            [agents[1]["agent_id"].as_str().unwrap()],
            "{args}: the peer of another session stays listed"
        );
        assert!(out.get("episode_rows").is_none(), "{args}: {out}");
    }
}
