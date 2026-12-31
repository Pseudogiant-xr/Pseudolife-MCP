//! `memory_fact_get` read through another of an entity's names (#2267):
//! the contenders and the resolve hint follow the slot the alias retry
//! served, and a park under the typed name itself stays visible.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`) on a disposable bank
//! with the offline embedder, through the real tool bodies and binder.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::config::{Config, DaemonEnv};
use crate::embed::Embedder;
use crate::mcp::dispatch::{CallIdentity, ToolCall, registry};
use crate::service::Service;

fn fixture_dsn() -> String {
    let dsn = crate::bank_for_tests::SERVICE.dsn();
    let parsed = crate::storage::parse_dsn(&dsn).expect("parse fixture DSN");
    assert!(
        matches!(parsed.get_hosts(), [tokio_postgres::config::Host::Tcp(host)] if host == "127.0.0.1")
    );
    assert!(
        parsed
            .get_dbname()
            .is_some_and(|name| name.starts_with("pl_cf_pgs_identity_"))
    );
    dsn
}

pub(crate) async fn fixture_app() -> crate::http::App {
    let dsn = fixture_dsn();
    let model =
        PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
    let mut config = Config::default();
    config.embedding.model_name = "pseudolife-test/fact-get-alias-fixture".into();
    let service = Arc::new(Service::new(
        config,
        DaemonEnv::from_env(&|_| None).unwrap(),
        model.parent().unwrap().to_owned(),
        dsn.clone(),
        false,
    ));
    service
        .use_embedder(Arc::new(
            Embedder::load_config(&service.config.embedding, Some(&model), 1).unwrap(),
        ))
        .await;
    let principals = Arc::new(crate::auth::PrincipalStore::new());
    let board = Arc::new(crate::board::Board::new(
        service.config.coordination.clone(),
        dsn,
        service.clone(),
        principals.clone(),
    ));
    service.install(&board);
    service.ensure_init().await.unwrap();
    crate::http::App::new(
        service,
        crate::auth::EnvTokens::from_lookup(&|_| None),
        principals,
        None,
        board,
    )
}

/// One tool call through the binder (defaults filled, as on the wire) and
/// the registered body.
pub(crate) async fn call(app: &crate::http::App, tool: &str, args: Value) -> Value {
    try_call(app, tool, args)
        .await
        .unwrap_or_else(|e| panic!("{tool} failed: {e:?}"))
}

/// [`call`], with the body's error as its answer.
pub(crate) async fn try_call(
    app: &crate::http::App,
    tool: &str,
    args: Value,
) -> Result<Value, crate::mcp::dispatch::ToolError> {
    let ident = CallIdentity {
        principal: "default".into(),
        writer: "fixture".into(),
        header_session: None,
        transport_session: None,
        headers: Default::default(),
    };
    let raw: Map<String, Value> = args.as_object().unwrap().clone();
    let bound = crate::mcp::binding::tool(tool)
        .unwrap_or_else(|| panic!("{tool} has no binding"))
        .bind(tool, &raw)
        .unwrap_or_else(|e| panic!("{tool} refused {raw:?}: {e}"));
    registry()[tool](
        app,
        ToolCall {
            args: &bound,
            ident: &ident,
        },
    )
    .await
}

/// A slot held by a user-stated incumbent and one agent contender.
async fn contested(app: &crate::http::App, entity: &str, attribute: &str, user: &str, agent: &str) {
    let first = call(
        app,
        "memory_fact_set",
        json!({"entity": entity, "attribute": attribute, "value": user, "origin": "user"}),
    )
    .await;
    assert_ne!(
        first["action"], "contested",
        "{entity}.{attribute}: {first}"
    );
    let second = call(
        app,
        "memory_fact_set",
        json!({"entity": entity, "attribute": attribute, "value": agent, "origin": "agent"}),
    )
    .await;
    assert_eq!(
        second["action"], "contested",
        "fixture: {entity}.{attribute} was not parked: {second}"
    );
}

pub(crate) async fn alias(app: &crate::http::App, entity: &str, name: &str) -> Value {
    let out = call(
        app,
        "memory_alias",
        json!({"entity": entity, "alias": name}),
    )
    .await;
    assert!(
        out.get("error").is_none(),
        "fixture: alias {name} -> {entity}: {out}"
    );
    out
}

/// A member add from the assistant tier, through the service's own
/// `set_add` (the MCP tool has no origin): joining a set another tier built
/// parks it, currentless, at the slot it names.
pub(crate) async fn assistant_join(
    app: &crate::http::App,
    entity: &str,
    attribute: &str,
    member: &str,
) {
    let ready = app.service.ensure_init().await.unwrap();
    let mut args = crate::set_members::SetAddArgs::new(entity, attribute, member);
    args.origin = Some("assistant".into());
    let caller = crate::episodes::Caller {
        header_session: None,
        transport_session: None,
    };
    let out = crate::set_members::set_add(&app.service, &ready, &caller, "fixture".into(), args)
        .await
        .unwrap();
    assert_eq!(
        out["action"], "contested",
        "fixture: the assistant join at {entity}.{attribute} was not parked: {out}"
    );
}

/// What one read must show: the slot it is served from (a scalar's stored
/// spelling, or the name a set slot was found under), the incumbent, each
/// contender as (its own entity, value) in order, and the slot the resolve
/// hint must name.
struct Expect<'a> {
    entity: &'a str,
    attribute: &'a str,
    stored: (&'a str, &'a str),
    value: Option<&'a str>,
    contenders: &'a [(&'a str, &'a str)],
    resolve: Option<(&'a str, &'a str)>,
}

/// Every mismatch of one read, compact and verbose, so a red run names
/// each failing read and shows the controls passing.
async fn check(app: &crate::http::App, e: &Expect<'_>, fails: &mut Vec<String>) {
    for verbose in [false, true] {
        let got = call(
            app,
            "memory_fact_get",
            json!({"entity": e.entity, "attribute": e.attribute, "verbose": verbose}),
        )
        .await;
        let at = format!("read ({:?}, {:?}) verbose={verbose}", e.entity, e.attribute);
        let record = &got["record"];
        let slot = (record["entity"].as_str(), record["attribute"].as_str());
        if slot != (Some(e.stored.0), Some(e.stored.1)) {
            fails.push(format!("{at}: record slot {slot:?}, want {:?}", e.stored));
        }
        if let Some(want) = e.value
            && record["value"].as_str() != Some(want)
        {
            fails.push(format!("{at}: value {}, want {want:?}", record["value"]));
        }
        let listed: Vec<(&str, &str)> = got["contenders"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|c| {
                        (
                            c["entity"].as_str().unwrap_or_default(),
                            c["value"].as_str().unwrap_or_default(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if listed != e.contenders {
            fails.push(format!(
                "{at}: contenders {listed:?}, want {:?}",
                e.contenders
            ));
        }
        for c in got["contenders"].as_array().into_iter().flatten() {
            if c["status"] != "contested" {
                fails.push(format!("{at}: a contender that is not contested: {c}"));
            }
        }
        let hint = record["correct_with"].as_str().unwrap_or_default();
        match e.resolve {
            None => {
                if hint.contains("memory_fact_resolve") {
                    fails.push(format!("{at}: resolve hint on a settled slot: {hint}"));
                }
            }
            Some((entity, attribute)) => {
                let slot = format!(
                    "entity={}, attribute={}",
                    crate::labels::py_repr(entity),
                    crate::labels::py_repr(attribute)
                );
                if !(hint.contains("memory_fact_resolve") && hint.contains(&slot)) {
                    fails.push(format!(
                        "{at}: correct_with {hint:?} does not resolve {slot}"
                    ));
                }
                if got.get("correction_note").is_none() {
                    fails.push(format!("{at}: no correction_note"));
                }
            }
        }
    }
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn contenders_follow_the_slot_an_alias_read_returns() {
    let app = fixture_app().await;

    // 1. A contested slot under the canonical name, read by an alias.
    contested(&app, "Atlas Cluster", "region", "eu-west", "us-east").await;
    alias(&app, "Atlas Cluster", "atlas prod").await;

    // 2. A contested slot stored under an alias, read by the canonical
    //    name and by a sibling alias. The node exists first, so the write
    //    under the alias keeps the alias's spelling.
    call(
        &app,
        "memory_fact_set",
        json!({"entity": "Orion Gateway", "attribute": "owner", "value": "netops"}),
    )
    .await;
    alias(&app, "Orion Gateway", "orion-gw").await;
    alias(&app, "Orion Gateway", "gateway two").await;
    contested(&app, "orion-gw", "port", "8443", "9443").await;

    // 3. Two entities contested at the same attribute under their own
    //    names; one's canonical is also registered as the other's alias,
    //    so the real canonical must win over the colliding alias.
    contested(&app, "Vega Store", "tier", "gold", "silver").await;
    contested(&app, "Lyra Store", "tier", "bronze", "copper").await;
    alias(&app, "Vega Store", "Lyra Store").await;

    // 4. A settled entity whose name is also a contested entity's alias.
    call(
        &app,
        "memory_fact_set",
        json!({"entity": "Ledger", "attribute": "tier", "value": "platinum", "origin": "user"}),
    )
    .await;
    alias(&app, "Vega Store", "Ledger").await;

    // 5. A set slot under the canonical name with a parked assistant
    //    join, read by an alias. The offline fixture embedder scores two
    //    texts of unknown words as one, so the parked member uses words it
    //    knows, or the add would only confirm the first member.
    let added = call(
        &app,
        "memory_set_add",
        json!({"entity": "Atlas Cluster", "attribute": "operators", "member": "alice"}),
    )
    .await;
    assert_eq!(added["action"], "member_added", "fixture: {added}");
    let parked_member = "memory cache document partition";
    assistant_join(&app, "Atlas Cluster", "operators", parked_member).await;

    // 6. A park under the typed name itself while the alias retry serves
    //    the canonical's settled scalar: the park stays visible. Through
    //    the tools the park comes from an assistant join of a set under the
    //    alias (FG1 serves the canonical's scalar before that set, so the
    //    set's own member never shows); the dream's currentless quarantine
    //    park of a scalar is covered by the unit test of
    //    `answer_contenders`, since building one needs a dream.
    call(
        &app,
        "memory_fact_set",
        json!({"entity": "Nova Host", "attribute": "owner", "value": "infra", "origin": "user"}),
    )
    .await;
    alias(&app, "Nova Host", "nova-h").await;
    let added = call(
        &app,
        "memory_set_add",
        json!({"entity": "nova-h", "attribute": "owner", "member": "dana"}),
    )
    .await;
    assert_eq!(added["action"], "member_added", "fixture: {added}");
    assistant_join(&app, "nova-h", "owner", parked_member).await;

    let mut fails = Vec::new();
    let reads = [
        // Direct reads: the fixtures hold what the alias reads assume.
        Expect {
            entity: "Atlas Cluster",
            attribute: "region",
            stored: ("Atlas Cluster", "region"),
            value: Some("eu-west"),
            contenders: &[("Atlas Cluster", "us-east")],
            resolve: Some(("Atlas Cluster", "region")),
        },
        Expect {
            entity: "orion-gw",
            attribute: "port",
            stored: ("orion-gw", "port"),
            value: Some("8443"),
            contenders: &[("orion-gw", "9443")],
            resolve: Some(("orion-gw", "port")),
        },
        // The alias reads (#2267).
        Expect {
            entity: "atlas prod",
            attribute: "region",
            stored: ("Atlas Cluster", "region"),
            value: Some("eu-west"),
            contenders: &[("Atlas Cluster", "us-east")],
            resolve: Some(("Atlas Cluster", "region")),
        },
        Expect {
            entity: "ATLAS_PROD",
            attribute: "Region",
            stored: ("Atlas Cluster", "region"),
            value: Some("eu-west"),
            contenders: &[("Atlas Cluster", "us-east")],
            resolve: Some(("Atlas Cluster", "region")),
        },
        Expect {
            entity: "Orion Gateway",
            attribute: "port",
            stored: ("orion-gw", "port"),
            value: Some("8443"),
            contenders: &[("orion-gw", "9443")],
            resolve: Some(("orion-gw", "port")),
        },
        Expect {
            entity: "gateway two",
            attribute: "port",
            stored: ("orion-gw", "port"),
            value: Some("8443"),
            contenders: &[("orion-gw", "9443")],
            resolve: Some(("orion-gw", "port")),
        },
        // Each entity keeps its own contenders, the colliding alias
        // included.
        Expect {
            entity: "Vega Store",
            attribute: "tier",
            stored: ("Vega Store", "tier"),
            value: Some("gold"),
            contenders: &[("Vega Store", "silver")],
            resolve: Some(("Vega Store", "tier")),
        },
        Expect {
            entity: "Lyra Store",
            attribute: "tier",
            stored: ("Lyra Store", "tier"),
            value: Some("bronze"),
            contenders: &[("Lyra Store", "copper")],
            resolve: Some(("Lyra Store", "tier")),
        },
        Expect {
            entity: "Ledger",
            attribute: "tier",
            stored: ("Ledger", "tier"),
            value: Some("platinum"),
            contenders: &[],
            resolve: None,
        },
        // A settled slot reached through an alias stays settled.
        Expect {
            entity: "orion-gw",
            attribute: "owner",
            stored: ("Orion Gateway", "owner"),
            value: Some("netops"),
            contenders: &[],
            resolve: None,
        },
        // The contested set slot through an alias: served under the retry
        // name, with the parked join.
        Expect {
            entity: "atlas prod",
            attribute: "operators",
            stored: ("atlas-cluster", "operators"),
            value: None,
            contenders: &[("Atlas Cluster", parked_member)],
            resolve: Some(("Atlas Cluster", "operators")),
        },
        // The canonical's settled scalar served through the alias, with
        // the park under the typed name.
        Expect {
            entity: "nova-h",
            attribute: "owner",
            stored: ("Nova Host", "owner"),
            value: Some("infra"),
            contenders: &[("nova-h", parked_member)],
            resolve: Some(("nova-h", "owner")),
        },
    ];
    for e in &reads {
        check(&app, e, &mut fails).await;
    }

    // The set slot's members.
    let set = call(
        &app,
        "memory_fact_get",
        json!({"entity": "atlas prod", "attribute": "operators"}),
    )
    .await;
    let members: Vec<&str> = set["record"]["members"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m["value"].as_str()).collect())
        .unwrap_or_default();
    if set["record"]["kind"] != "set" || members != ["alice"] {
        fails.push(format!("set through an alias: {}", set["record"]));
    }

    // A missing slot through an alias: no record, no contenders, and the
    // candidates the empty slot offers.
    for name in ["atlas prod", "gateway two"] {
        let miss = call(
            &app,
            "memory_fact_get",
            json!({"entity": name, "attribute": "kernel"}),
        )
        .await;
        if !miss["record"].is_null()
            || miss["contenders"] != json!([])
            || !miss["candidates"].is_array()
        {
            fails.push(format!("missing slot through {name:?}: {miss}"));
        }
    }

    assert!(
        fails.is_empty(),
        "{} mismatches:\n{}",
        fails.len(),
        fails.join("\n")
    );
}
