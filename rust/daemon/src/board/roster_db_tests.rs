//! The project argument of the board list (#1724), through `dispatch` on a
//! disposable bank. Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`).

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::store::gate_tests::{Fixture, open};

fn params(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

async fn call(f: &Fixture, action: &str, p: Value, h: &HashMap<String, String>) -> Value {
    f.app
        .board
        .dispatch(action, params(p), h, "default")
        .await
        .unwrap_or_else(|e| panic!("{action}: {e:?}"))
}

async fn register(f: &Fixture, project: &str, status: &str) -> (String, HashMap<String, String>) {
    let row = json!({"label": "agent", "project": project, "status": status});
    let r = call(f, "register", row, &HashMap::new()).await;
    let id = r["agent_id"].as_str().unwrap().to_string();
    let key = r["credential"].as_str().unwrap().to_string();
    let headers = HashMap::from([
        ("x-pl-agent".to_string(), id.clone()),
        ("x-pl-agent-key".to_string(), key),
    ]);
    (id, headers)
}

/// `(agent_id, project)` of every peer listed for `project`, by id.
async fn listed(f: &Fixture, h: &HashMap<String, String>, args: Value) -> Vec<(String, String)> {
    let out = call(f, "agents", args, h).await;
    let mut rows: Vec<(String, String)> = out["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            let text = |k: &str| a[k].as_str().unwrap().to_string();
            (text("agent_id"), text("project"))
        })
        .collect();
    rows.sort();
    rows
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_list_by_project_shows_every_spelling_of_its_name() {
    let f = open("board-project-case", "").await;
    let (_viewer, h) = register(&f, "PseudoLife-MCP", "").await;
    let (holder, _) = register(&f, "Pseudolife-MCP", "holds the dev box").await;
    let (same, _) = register(&f, "PseudoLife-MCP", "").await;
    let (accented, _) = register(&f, "Café", "").await;
    // Names that only resemble it: another project, a longer name, and one
    // a pattern match would take for it.
    for other in ["Pseudolife", "Pseudolife-MCP-docs", "Pseudolife_MCP", ""] {
        register(&f, other, "").await;
    }
    let mut want = vec![
        (holder.clone(), "Pseudolife-MCP".to_string()),
        (same, "PseudoLife-MCP".to_string()),
    ];
    want.sort();
    for spelling in ["PseudoLife-MCP", "Pseudolife-MCP", "pseudolife-mcp"] {
        let got = listed(&f, &h, json!({"project": spelling})).await;
        assert_eq!(
            got, want,
            "listed as {spelling}: names as they were written"
        );
    }
    // Letters outside ASCII too, whatever the locale of the bank: a server
    // under the C locale folds only ASCII, and none folds the sharp s.
    let (street, _) = register(&f, "Straße", "").await;
    for (spelling, id, written) in [
        ("Café", &accented, "Café"),
        ("CAFÉ", &accented, "Café"),
        ("STRASSE", &street, "Straße"),
    ] {
        let got = listed(&f, &h, json!({"project": spelling})).await;
        assert_eq!(got, [(id.clone(), written.to_string())], "{spelling}");
    }

    // An idle peer of the other spelling is counted as left out.
    crate::txn::with_client(f.ready.storage.client(), |c| {
        let holder = &holder;
        async move {
            c.execute(
                "UPDATE coordination_agents SET last_activity=last_activity-100000 \
                 WHERE agent_id=$1",
                &[holder],
            )
            .await
        }
    })
    .await
    .unwrap();
    let out = call(&f, "agents", json!({"project": "PSEUDOLIFE-MCP"}), &h).await;
    assert_eq!(out["agents"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(out["idle_omitted"], 1, "{out}");
}
