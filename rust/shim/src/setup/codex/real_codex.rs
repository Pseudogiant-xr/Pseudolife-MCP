//! What a real Codex's `config/read` (with `includeLayers`) returns, for the
//! stand-in app-servers of the marketplace pin's tests (issue #2322).
//!
//! The fixtures under `fixtures/` were captured on a Linux dev box on
//! 12 December 2026 from the Codex CLI installed from npm into a scratch
//! prefix, with a throwaway `HOME` and `CODEX_HOME`, never signed in, after
//! `codex plugin marketplace add Pseudogiant-xr/Pseudolife-MCP` and `codex
//! plugin add pseudolife-memory@pseudolife-mcp`, in an app-server started
//! with the pin's own `-c features.plugins=false`. The Codex home is
//! scrubbed to `<codex-home>`; nothing else was changed.
//!
//! What they show, and what a stand-in that echoes the user's table back as
//! the effective one hid:
//! - Codex fills the effective marketplace table with defaults the user
//!   layer does not carry: `last_updated`, `last_revision`, `ref` and
//!   `sparse_paths` as null on both versions, and `auto_update = false` on
//!   0.177.1 only (0.164.0 has no such key).
//! - The layers are `sessionFlags` (the `-c` overrides, present on every
//!   start of the pin), `user` and `system` (`/etc/codex/config.toml`;
//!   `C:\ProgramData\OpenAI\Codex\config.toml` on Windows, same shape),
//!   strongest first, each with a content-hash `version`.
//! - Codex also reports `origins`, which the pin does not read.
//!
//! The `project-layer` fixtures are the `project` layer the same app-server
//! reported when its folder (a stand-in for the pin's scratch folder under
//! the temporary folder) sat below a git repository whose root holds
//! `.codex/config.toml` setting the marketplace's `ref` (same box and day;
//! identical on both versions, and in shape on Windows 0.177.1). The project
//! folder is scrubbed to `<project>`. What the probes showed:
//! - Codex reports every `.codex` folder from the app-server's folder up to
//!   the root of the git repository holding it, untrusted ones too, each
//!   with its `config`; an untrusted one carries a `disabledReason` and
//!   changes nothing effective, a trusted one has no `disabledReason` and
//!   wins its keys. With no git repository above the folder, an ancestor's
//!   `.codex` is not reported, and the Codex home's own folder is never a
//!   project layer, even when the home folder is a repository.
//! - No profile reaches the pin's app-server: `codex app-server` refuses
//!   `--profile` ("only applies to runtime commands"), and a `profile` key
//!   in `config.toml` makes `config/read` fail ("legacy `profile` config is
//!   no longer supported").
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// The Codex releases captured.
pub const VERSIONS: [&str; 2] = ["0.164.0", "0.177.1"];
/// The newest Codex captured, which stand-ins answer as by default.
pub const NEWEST: &str = "0.177.1";

/// `config/read` as Codex `version` answered it.
pub fn config_read(version: &str) -> Value {
    let text = match version {
        "0.164.0" => include_str!("fixtures/codex-0.164.0-config-read.json"),
        "0.177.1" => include_str!("fixtures/codex-0.177.1-config-read.json"),
        other => panic!("no capture of Codex {other}"),
    };
    serde_json::from_str(text).expect("fixture JSON")
}

/// The `project` layer Codex `version` reported for a `.codex/config.toml`
/// setting `ref = "main"` for the marketplace: `trusted` or not.
pub fn project_layer(version: &str, trusted: bool) -> Value {
    let text = match version {
        "0.164.0" => include_str!("fixtures/codex-0.164.0-project-layer.json"),
        "0.177.1" => include_str!("fixtures/codex-0.177.1-project-layer.json"),
        other => panic!("no capture of Codex {other}"),
    };
    let mut layers: Value = serde_json::from_str(text).expect("fixture JSON");
    layers[if trusted { "trusted" } else { "untrusted" }].take()
}

/// The keys Codex `version` adds to a marketplace table the user layer
/// sets, with the values it gives them: the captured effective table less
/// the keys the captured user layer holds.
pub fn marketplace_defaults(version: &str) -> Map<String, Value> {
    let read = config_read(version);
    let user = read["layers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|layer| layer["name"]["type"] == "user")
        .unwrap()["config"]["marketplaces"]["pseudolife-mcp"]
        .clone();
    let mut defaults = read["config"]["marketplaces"]["pseudolife-mcp"]
        .as_object()
        .unwrap()
        .clone();
    defaults.retain(|key, _| user.get(key).is_none());
    defaults
}

/// Codex `version`'s effective `marketplaces` for the user's own
/// `marketplaces`, with each table that `stronger` (layers' `marketplaces`,
/// weakest first) sets merged over it key by key, and the defaults filled
/// in under every table.
pub fn effective_marketplaces(version: &str, user: &Value, stronger: &[&Value]) -> Value {
    let defaults = marketplace_defaults(version);
    let mut merged = Map::new();
    for layer in std::iter::once(user).chain(stronger.iter().copied()) {
        for (name, table) in layer.as_object().into_iter().flatten() {
            let entry = merged
                .entry(name.clone())
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap();
            for (key, value) in table.as_object().into_iter().flatten() {
                entry.insert(key.clone(), value.clone());
            }
        }
    }
    for table in merged.values_mut() {
        let table = table.as_object_mut().unwrap();
        for (key, value) in &defaults {
            table.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    Value::Object(merged)
}

/// A layer version the way Codex spells one: a SHA-256 of the content, so
/// a table written back as it was reads at its old version again.
pub fn content_version(content: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(content.as_bytes()))
}

/// Codex `version`'s `config/read` for the user layer `user` at `file`
/// (its version `user_version`), with `extra` layers (strongest first)
/// inserted before it; disabled ones carry a `disabledReason` and add
/// nothing to the effective configuration, as Codex reports an untrusted
/// project.
pub fn read_with(
    version: &str,
    file: &str,
    user: &Value,
    user_version: &str,
    extra: &[Value],
) -> Value {
    let mut read = config_read(version);
    let layers = read["layers"].as_array_mut().unwrap();
    let at = layers
        .iter()
        .position(|layer| layer["name"]["type"] == "user")
        .unwrap();
    layers[at]["name"]["file"] = json!(file);
    layers[at]["version"] = json!(user_version);
    layers[at]["config"] = user.clone();
    for (offset, layer) in extra.iter().enumerate() {
        layers.insert(at + offset, layer.clone());
    }
    let stronger: Vec<&Value> = extra
        .iter()
        .rev()
        .filter(|layer| layer.get("disabledReason").is_none_or(Value::is_null))
        .map(|layer| &layer["config"]["marketplaces"])
        .collect();
    read["config"]["marketplaces"] =
        effective_marketplaces(version, &user["marketplaces"], &stronger);
    if let Some(origins) = read.as_object_mut() {
        // The pin does not read `origins`; a stale copy would only mislead.
        origins.remove("origins");
    }
    read
}

#[test]
fn the_captures_show_codex_s_defaults() {
    for version in VERSIONS {
        let defaults = marketplace_defaults(version);
        for key in ["last_updated", "last_revision", "ref", "sparse_paths"] {
            assert_eq!(defaults.get(key), Some(&Value::Null), "{version} {key}");
        }
        let kinds: Vec<_> = config_read(version)["layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|layer| layer["name"]["type"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(kinds, ["sessionFlags", "user", "system"], "{version}");
    }
    assert_eq!(
        marketplace_defaults("0.177.1").get("auto_update"),
        Some(&json!(false))
    );
    assert_eq!(marketplace_defaults("0.164.0").get("auto_update"), None);
}

#[test]
fn the_captures_show_how_codex_reports_a_project() {
    for version in VERSIONS {
        for trusted in [false, true] {
            let layer = project_layer(version, trusted);
            assert_eq!(layer["name"]["type"], "project", "{version}");
            assert_eq!(layer["name"]["dotCodexFolder"], "<project>/.codex");
            // An untrusted project still carries its values.
            assert_eq!(
                layer["config"]["marketplaces"]["pseudolife-mcp"]["ref"],
                "main"
            );
            assert_eq!(layer.get("disabledReason").is_some(), !trusted);
        }
    }
}
