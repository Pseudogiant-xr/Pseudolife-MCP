//! The Console routes (`ConsoleRoutes`, `web/routes.py`) once `http.rs`
//! has run every gate and parsed the body: the route-table check, then
//! each route family's handlers, and `501 not_implemented` for every
//! registered route no family serves yet (a declared divergence).

use super::{RouteTable, board, cli, episodes, graph, maintainer, read, writes};
use crate::http::{App, json_response, not_implemented};
use axum::http::HeaderMap;
use axum::response::Response;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// One Console request as a route family sees it.
pub(crate) struct Request<'a> {
    pub app: &'a App,
    pub method: &'a str,
    pub path: &'a str,
    pub headers: &'a HeaderMap,
    pub raw_query: Option<&'a str>,
    pub params: &'a HashMap<String, String>,
    /// A POST's JSON object, empty for an empty body or a GET. A handler
    /// that consumes it takes it (`std::mem::take`).
    pub body: Map<String, Value>,
    /// The principal of the Console session that signed this request in,
    /// when one did (schema v59). The gate already resolved it, so the
    /// handlers that name the caller use it, as Python binds the gate's
    /// principal for the route; `authenticated_principal` and the agent
    /// resolver would refuse a session bearer.
    pub session: Option<&'a str>,
}

impl Request<'_> {
    /// Missing names keep each route's existing default or missing-field error.
    /// Check every supplied name before resolving or changing any of them.
    pub(super) fn invalid_name(&self, names: &[&str]) -> Option<Response> {
        for &name in names {
            let Some(value) = self.body.get(name) else {
                continue;
            };
            let kind = match value {
                Value::String(_) => continue,
                Value::Null => "null",
                Value::Bool(_) => "a boolean",
                Value::Number(_) => "a number",
                Value::Array(_) => "an array",
                Value::Object(_) => "an object",
            };
            let code = crate::storable::CODE;
            let error = format!("{code}: {name} must be text, not {kind}");
            return Some(json_response(400, &json!({"error":error})));
        }
        None
    }
}

pub(crate) async fn route(mut req: Request<'_>, maintainer_path: bool) -> Response {
    let (method, path) = (req.method, req.path);
    let table = RouteTable::get();
    if !table.handles(method, path) {
        if maintainer_path && table.has(path) {
            return json_response(400, &json!({"error": "invalid_request"}));
        }
        return if table.has(path) && !crate::mutants::active("route-405-as-404") {
            json_response(405, &json!({"error": "method_not_allowed", "path": path}))
        } else {
            json_response(404, &json!({"error": "not_found", "path": path}))
        };
    }
    // Each family answers only its own (method, path) pairs, so the order
    // of these calls does not matter.
    if let Some(r) = read::route(&mut req).await {
        return r;
    }
    if let Some(r) = board::route(&mut req).await {
        return r;
    }
    if let Some(r) = writes::route(&mut req).await {
        return r;
    }
    if let Some(r) = graph::route(&mut req).await {
        return r;
    }
    if let Some(r) = maintainer::route(&mut req).await {
        return r;
    }
    if let Some(r) = episodes::route(&mut req).await {
        return r;
    }
    if let Some(r) = cli::route(&mut req).await {
        return r;
    }
    not_implemented(path)
}

#[cfg(test)]
#[path = "console_bank_tests.rs"]
pub(crate) mod bank_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::{assert_declared_501, authed_request, mcp_refusal_app};

    // The app has no bank. A malformed name must be refused before any work,
    // including creation of the first endpoint of an otherwise invalid edge.
    async fn check_names(path: &str, valid: Value, fields: &[&str]) {
        let app = mcp_refusal_app();
        for &field in fields {
            for bad in [
                json!(0),
                json!(7),
                json!(0.0),
                json!(1.5),
                json!(false),
                json!(true),
                json!([]),
                json!(["x"]),
                json!({}),
                json!({"name":"x"}),
                Value::Null,
            ] {
                let mut body = valid.clone();
                body[field] = bad;
                let request = authed_request("POST", path, Some(&body.to_string()));
                let response =
                    crate::http::handle(axum::extract::State(app.clone()), request).await;
                assert_eq!(response.status(), 400, "{path} {body}");
                let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                let reply: Value = serde_json::from_slice(&bytes).unwrap();
                let error = reply["error"].as_str().unwrap();
                assert!(
                    error.contains(&format!("{field} must be text"))
                        || error.contains(&format!("{field} must be a string")),
                    "{path} {body}: {error}"
                );
            }
        }
    }

    #[tokio::test]
    async fn fact_writes_require_text_names() {
        for path in ["/api/facts/set", "/api/facts/forget", "/api/facts/resolve"] {
            let fact = json!({"entity":"Server","attribute":"host","value":"alpha"});
            check_names(path, fact, &["entity", "attribute"]).await;
        }
    }

    #[tokio::test]
    async fn graph_and_curation_writes_require_text_names() {
        for action in ["relate", "unrelate", "bless-edge"] {
            let edge = json!({"src":"Server","relation":"uses","dst":"Storage"});
            check_names(
                &format!("/api/graph/{action}"),
                edge,
                &["src", "relation", "dst"],
            )
            .await;
        }
        for (path, body) in [
            (
                "/api/graph/assign-scope",
                json!({"entity":"Server","source":"ops"}),
            ),
            ("/api/graph/delete-entity", json!({"entity":"Server"})),
            ("/api/graph/merge", json!({"from":"Old","into":"New"})),
            ("/api/graph/dismiss-duplicate", json!({"a":"One","b":"Two"})),
            (
                "/api/curation/dismiss-duplicate",
                json!({"store":"lesson","a_entity":"Server",
                "a_attribute":"host","b_entity":"Storage","b_attribute":"host"}),
            ),
        ] {
            let names: Vec<_> = body
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            check_names(path, body.clone(), &names).await;
        }
    }

    #[tokio::test]
    async fn episode_writes_require_text_titles() {
        check_names("/api/episode/start", json!({}), &["title"]).await;
        check_names("/api/episodes/rename", json!({"id":"old"}), &["title"]).await;
        check_names(
            "/api/episodes/merge",
            json!({"sources":["one","two"]}),
            &["title"],
        )
        .await;
    }

    /// Every family's fully served registrations.
    const SERVED: [&[(&str, &str)]; 7] = [
        read::SERVED,
        board::SERVED,
        writes::SERVED,
        graph::SERVED,
        maintainer::SERVED,
        episodes::SERVED,
        cli::SERVED,
    ];

    /// The routes the maintainer retired under D9 (rust/CUTOVER.md,
    /// 2026-10-23; deprecated in 0.21.0): Python keeps serving them until a
    /// later release removes them, and the Rust daemon answers each with its
    /// declared 501. They are the only `ConsoleRoutes` registrations Rust
    /// leaves unserved.
    const D9_RETIRED: [(&str, &str); 5] = [
        ("GET", "/api/curation/retired"),
        ("GET", "/api/graph/communities"),
        ("GET", "/api/graph/proposal-evidence"),
        ("POST", "/api/lessons/restore"),
        ("POST", "/api/world/restore"),
    ];

    /// The declared 501s: every `routes.json` registration that no family
    /// declares served, each probed with no query and no body. Serving a
    /// route means adding it to its family's `SERVED`; only D9's
    /// retirements may stay unserved.
    #[tokio::test]
    async fn unserved_routes_answer_the_declared_501() {
        let table = RouteTable::get();
        let served: Vec<(&str, &str)> = SERVED.iter().flat_map(|f| f.iter().copied()).collect();
        for (i, pair) in served.iter().enumerate() {
            assert!(table.handles(pair.0, pair.1), "{pair:?} is not registered");
            assert!(!served[..i].contains(pair), "{pair:?} is served twice");
        }
        let registered: Value = serde_json::from_str(include_str!("routes.json")).unwrap();
        let app = mcp_refusal_app();
        let mut unserved: Vec<(&str, &str)> = Vec::new();
        for method in ["GET", "POST"] {
            for path in registered[method].as_array().unwrap() {
                let path = path.as_str().unwrap();
                if served.contains(&(method, path)) {
                    continue;
                }
                unserved.push((method, path));
                assert_declared_501(&app, authed_request(method, path, None)).await;
            }
        }
        assert_eq!(unserved.len() + served.len(), 72);
        // Every retained route is served; only D9's retirements stay 501.
        assert_eq!(unserved, D9_RETIRED);
        assert!(served.contains(&("POST", "/api/dream/run")));
        // A declared route is answered by its family, not the fall-through.
        for &(method, path) in &served {
            let response = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                crate::http::handle(
                    axum::extract::State(app.clone()),
                    authed_request(method, path, None),
                ),
            )
            .await
            .unwrap();
            assert_ne!(response.status().as_u16(), 501, "{method} {path}");
        }
    }
}
