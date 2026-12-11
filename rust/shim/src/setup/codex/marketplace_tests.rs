//! The Codex marketplace pin (issue #2290): which sources are ours, which
//! refs move, and the write, refresh and rollback against a fake app-server
//! that keeps a versioned user configuration and an installed plugin copy.
use super::*;
use crate::setup::codex::{resolved_path, user_config};
use real_codex::NEWEST;
use std::path::PathBuf;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "pseudolife-marketplace-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const URL: &str = "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git";
const RETRY: &str = "rerun pseudolife-mcp update --clients-only";

#[test]
fn every_spelling_codex_records_for_this_repository_is_ours() {
    for source in [
        URL,
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP",
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP/",
        "https://github.com/pseudogiant-xr/pseudolife-mcp.git",
        "git@github.com:Pseudogiant-xr/Pseudolife-MCP.git",
        "ssh://git@github.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "Pseudogiant-xr/Pseudolife-MCP",
    ] {
        assert!(is_ours(source), "{source}");
    }
}

#[test]
fn a_fork_another_host_or_a_near_miss_is_never_ours() {
    for source in [
        "https://github.com/someone/Pseudolife-MCP.git",
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP-fork.git",
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git.git",
        "https://github.com.example.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "https://gitlab.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP/tree/master",
        "https://user@github.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "http://github.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "file:///srv/Pseudolife-MCP",
        "/home/user/src/Pseudolife-MCP",
        "C:\\src\\Pseudolife-MCP",
        "",
    ] {
        assert!(!is_ours(source), "{source}");
    }
}

#[test]
fn only_a_plain_release_tag_is_a_release_ref() {
    for reference in ["v0.29.0", "v1.0.0", "v10.20.30"] {
        assert!(is_release_ref(reference), "{reference}");
    }
    for reference in [
        "0.29.0",
        "v0.29",
        "v0.29.0-rc1",
        "v0.29.0.1",
        "refs/tags/v0.29.0",
        "master",
        "release",
        "50c2062df0003f6754d44b73f6750c40881ab9f5",
        "v",
        "v..",
    ] {
        assert!(!is_release_ref(reference), "{reference}");
    }
    assert_eq!(release_ref("0.29.0").as_deref(), Some("v0.29.0"));
    assert_eq!(release_ref("0.29.0-dev"), None);
    assert_eq!(release_ref(""), None);
}

fn table(source: &str, reference: Option<&str>) -> Value {
    let mut table = json!({"source_type": "git", "source": source});
    if let Some(reference) = reference {
        table["ref"] = json!(reference);
    }
    json!({"marketplaces": {MARKETPLACE: table}})
}

/// [`decide`] over what Codex `release` reports for the user's own
/// configuration `user`, with `extra` layers (strongest first) listed before
/// it, after `tweak` changes the answer (the user layer is read first).
fn decide_as(
    release: &str,
    user: &Value,
    extra: &[Value],
    tweak: impl FnOnce(&mut Value),
    target: &str,
) -> Decision {
    let home = std::env::temp_dir().join("pseudolife-decide-no-such-home");
    let file = resolved_path(&home.join("config.toml")).unwrap();
    let mut read = real_codex::read_with(release, file.to_str().unwrap(), user, "sha256:0", extra);
    // The user layer as `pin` read it, before `tweak` breaks the rest.
    let user = user_config(&read, &home).unwrap();
    tweak(&mut read);
    decide(&read, &user, target)
}

/// [`decide_as`] on the newest captured Codex, as it answers.
fn decide_on(user: &Value, extra: &[Value]) -> Decision {
    decide_as(real_codex::NEWEST, user, extra, |_| {}, "v0.29.0")
}

/// The reason of a [`Decision::Leave`], or a panic naming what was decided.
fn left_because(decision: Decision) -> String {
    match decision {
        Decision::Leave(reason) => reason,
        other => panic!("the marketplace was not left alone: {other:?}"),
    }
}

/// A layer of kind `kind` (with `name` added to its name) whose
/// configuration is `config`.
fn layer(kind: &str, name: Value, config: Value) -> Value {
    let mut layer_name = json!({"type": kind});
    for (key, value) in name.as_object().into_iter().flatten() {
        layer_name[key] = value.clone();
    }
    json!({"name": layer_name, "version": "sha256:1", "config": config})
}

/// A trusted project layer as a real Codex reports one
/// ([`real_codex::project_layer`]), with `config` as its values.
fn project(config: Value) -> Value {
    let mut layer = real_codex::project_layer(real_codex::NEWEST, true);
    layer["config"] = config;
    layer
}

/// The marketplace part of a layer's configuration.
fn sets(keys: Value) -> Value {
    json!({"marketplaces": {MARKETPLACE: keys}})
}

#[test]
fn the_decision_pins_only_what_is_ours() {
    assert_eq!(
        decide_on(&table(URL, None), &[]),
        Decision::Pin {
            from: None,
            to: "v0.29.0".into()
        }
    );
    assert_eq!(
        decide_on(&table(URL, Some("v0.28.1")), &[]),
        Decision::Pin {
            from: Some("v0.28.1".into()),
            to: "v0.29.0".into()
        }
    );
    // A downgrade the updater installed moves the pin back too.
    assert!(matches!(
        decide_on(&table(URL, Some("v0.30.0")), &[]),
        Decision::Pin { .. }
    ));
    assert_eq!(
        decide_on(&table(URL, Some("v0.29.0")), &[]),
        Decision::Current
    );
    assert_eq!(decide_on(&json!({}), &[]), Decision::Absent);
}

/// What the user pointed somewhere on purpose is never moved (N2), and
/// says why in its own words.
#[test]
fn a_marketplace_the_user_pointed_elsewhere_is_left_with_its_reason() {
    for (user, why) in [
        (table(URL, Some("master")), "it follows master"),
        (
            table(URL, Some("50c2062df0003f6754d44b73f6750c40881ab9f5")),
            "it follows 50c2062",
        ),
        (table(URL, Some("v0.29.0-rc1")), "it follows v0.29.0-rc1"),
        (table(URL, Some("")), "its ref is empty"),
        (
            json!({"marketplaces": {MARKETPLACE: {"source_type": "git", "source": URL, "ref": 5}}}),
            "its ref is not text",
        ),
        (
            table("https://github.com/someone/Pseudolife-MCP.git", None),
            "another source",
        ),
        (
            json!({"marketplaces": {MARKETPLACE: {"source_type": "local", "source": "/src/Pseudolife-MCP"}}}),
            "local folder",
        ),
    ] {
        let reason = left_because(decide_on(&user, &[]));
        assert!(reason.contains(why), "{user}: {reason}");
        assert!(
            !reason.contains("outside your user configuration"),
            "{reason}"
        );
    }
}

/// Recognition is positive: a near miss of the table Codex writes for this
/// repository is left alone and says why; Codex's own keys do not stop it.
#[test]
fn only_the_table_codex_writes_for_this_repository_is_pinned() {
    let with = |extra: Value| {
        let mut entry = json!({"source_type": "git", "source": URL});
        for (key, value) in extra.as_object().unwrap() {
            entry[key] = value.clone();
        }
        json!({"marketplaces": {MARKETPLACE: entry}})
    };
    for (near_miss, why) in [
        (
            json!({"marketplaces": {MARKETPLACE: {"source": URL}}}),
            "no source_type",
        ),
        (
            json!({"marketplaces": {MARKETPLACE: {"source_type": "git"}}}),
            "names no source",
        ),
        (
            with(json!({"source_type": "svn"})),
            "source_type is not git",
        ),
        (with(json!({"source_type": 1})), "source_type is not git"),
        (
            with(json!({"mirror": "https://example.com/x.git"})),
            "carries mirror",
        ),
        (with(json!({"sparse_paths": ["plugin"]})), "sparse checkout"),
    ] {
        let reason = left_because(decide_on(&near_miss, &[]));
        assert!(reason.contains(why), "{near_miss}: {reason}");
    }
    for codexs_own in [
        json!({"auto_update": true}),
        json!({"last_updated": "2026-12-11T08:00:00Z", "last_revision": "50c2062df0003f6754d44b73f6750c40881ab9f5"}),
        json!({"sparse_paths": []}),
    ] {
        let user = with(codexs_own);
        assert!(
            matches!(decide_on(&user, &[]), Decision::Pin { .. }),
            "{user}"
        );
    }
}

/// Issue #2322: each captured Codex fills defaults into the effective
/// table, and the user's own table is still pinned; the `sessionFlags`
/// layer of the pin's own `-c features.plugins=false` is no reason to leave.
#[test]
fn codex_s_defaults_and_the_pin_s_own_override_do_not_stop_it() {
    for release in real_codex::VERSIONS {
        let read_kinds = real_codex::config_read(release)["layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|layer| layer["name"]["type"].clone())
            .collect::<Vec<_>>();
        assert_eq!(read_kinds[0], json!("sessionFlags"));
        assert_eq!(
            decide_as(
                release,
                &table(URL, Some("v0.28.1")),
                &[],
                |_| {},
                "v0.29.0"
            ),
            Decision::Pin {
                from: Some("v0.28.1".into()),
                to: "v0.29.0".into()
            },
            "Codex {release}"
        );
    }
}

/// A default a later Codex adds to the effective table is Codex's own and
/// does not stop the pin; the same key written by the user is judged as
/// the user's and leaves it.
#[test]
fn a_default_a_later_codex_adds_does_not_stop_the_pin() {
    let user = table(URL, None);
    let decision = decide_as(
        real_codex::NEWEST,
        &user,
        &[],
        |read| read["config"]["marketplaces"][MARKETPLACE]["mirror"] = Value::Null,
        "v0.29.0",
    );
    assert!(matches!(decision, Decision::Pin { .. }), "{decision:?}");
    let mut written = user.clone();
    written["marketplaces"][MARKETPLACE]["mirror"] = Value::Null;
    let reason = left_because(decide_as(
        real_codex::NEWEST,
        &written,
        &[],
        |read| read["config"]["marketplaces"][MARKETPLACE]["mirror"] = Value::Null,
        "v0.29.0",
    ));
    assert!(reason.contains("carries mirror"), "{reason}");
}

/// N1: another layer that sets the whole table leaves it, with or without
/// one in the user's own configuration, and the cause names that layer.
#[test]
fn another_layer_setting_the_whole_table_leaves_it() {
    let whole = sets(json!({"source_type": "git", "source": URL}));
    for user in [json!({}), table(URL, None)] {
        let reason = left_because(decide_on(&user, &[project(whole.clone())]));
        assert!(
            reason.contains("set in the project configuration in <project>/.codex"),
            "{reason}"
        );
        assert!(
            reason.contains("outside your user configuration"),
            "{reason}"
        );
    }
    // The system layer, weaker than the user's, sets it too.
    let reason = left_because(decide_as(
        real_codex::NEWEST,
        &table(URL, None),
        &[],
        |read| {
            let layers = read["layers"].as_array_mut().unwrap();
            let system = layers.len() - 1;
            layers[system]["config"] = sets(json!({"source_type": "git", "source": URL}));
        },
        "v0.29.0",
    ));
    assert!(
        reason.contains("set in the system configuration"),
        "{reason}"
    );
}

/// N1: another layer that overrides only the ref leaves the marketplace.
#[test]
fn another_layer_overriding_only_the_ref_leaves_it() {
    let reason = left_because(decide_on(
        &table(URL, Some("v0.28.1")),
        &[project(sets(json!({"ref": "v0.29.0"})))],
    ));
    assert!(reason.contains("project configuration"), "{reason}");
}

/// N1: another layer that overrides only the source leaves the marketplace.
#[test]
fn another_layer_overriding_only_the_source_leaves_it() {
    let reason = left_because(decide_on(
        &table(URL, None),
        &[project(sets(json!({"source": URL})))],
    ));
    assert!(reason.contains("project configuration"), "{reason}");
}

/// A `-c` override of any key of the marketplace is a command-line
/// override, and the cause says so. The pin passes none ([`overrides`]); a
/// real Codex reports one in its `sessionFlags` layer (seen on 0.164.0 and
/// 0.177.1), so this guards the code path, not a case the pin can meet.
#[test]
fn a_command_line_override_leaves_it() {
    let reason = left_because(decide_as(
        real_codex::NEWEST,
        &table(URL, Some("v0.28.1")),
        &[],
        |read| {
            read["layers"][0]["config"]["marketplaces"] = json!({MARKETPLACE: {"ref": "v0.27.0"}});
            read["config"]["marketplaces"][MARKETPLACE]["ref"] = json!("v0.27.0");
        },
        "v0.29.0",
    ));
    assert!(reason.contains("command-line override"), "{reason}");
}

/// A project layer Codex lists but does not load (an untrusted project, as
/// a real Codex reported one above the pin's folder) still leaves a
/// marketplace it names, and the cause does not claim it is in effect.
#[test]
fn an_untrusted_project_naming_the_marketplace_leaves_it() {
    for release in real_codex::VERSIONS {
        let untrusted = real_codex::project_layer(release, false);
        for user in [table(URL, None), table(URL, Some("v0.28.1"))] {
            let reason = left_because(decide_as(
                release,
                &user,
                std::slice::from_ref(&untrusted),
                |_| {},
                "v0.29.0",
            ));
            assert_eq!(
                reason,
                "it is set in the project configuration in <project>/.codex, which Codex \
                 does not load at the moment, outside your user configuration (config.toml), \
                 so it is left as it is",
                "{release}"
            );
        }
    }
}

/// A trusted project above the pin's folder, as a real Codex reported one,
/// wins its keys; the marketplace is left and the cause names the project.
#[test]
fn a_trusted_project_naming_the_marketplace_leaves_it() {
    for release in real_codex::VERSIONS {
        let trusted = real_codex::project_layer(release, true);
        let reason = left_because(decide_as(
            release,
            &table(URL, None),
            std::slice::from_ref(&trusted),
            |read| assert_eq!(read["config"]["marketplaces"][MARKETPLACE]["ref"], "main"),
            "v0.29.0",
        ));
        assert_eq!(
            reason,
            "it is set in the project configuration in <project>/.codex, outside your user \
             configuration (config.toml), so it is left as it is",
            "{release}"
        );
    }
}

/// A Codex profile is another layer, not the user's own configuration.
#[test]
fn a_profile_naming_the_marketplace_leaves_it() {
    // Hand-made: no profile reaches the pin's app-server on a real Codex
    // (0.164.0 and 0.177.1 refuse `--profile` there and fail `config/read`
    // on a `profile` key), but the protocol lets a user layer name one. A
    // profile is its own file beside config.toml (`<name>.config.toml`).
    let reason = left_because(decide_as(
        real_codex::NEWEST,
        &table(URL, None),
        &[],
        |read| {
            let layers = read["layers"].as_array_mut().unwrap();
            let user = layers
                .iter()
                .position(|layer| layer["name"]["type"] == "user")
                .unwrap();
            let profile = layer(
                "user",
                json!({"file": "<codex-home>/work.config.toml", "profile": "work"}),
                sets(json!({"ref": "main"})),
            );
            layers.insert(user, profile);
        },
        "v0.29.0",
    ));
    assert!(
        reason.contains("set in the Codex profile work (<codex-home>/work.config.toml)"),
        "{reason}"
    );
    assert!(
        reason.contains("outside your user configuration"),
        "{reason}"
    );
}

/// N1: a key the user wrote that Codex reads differently leaves the
/// marketplace, whatever set it.
#[test]
fn a_key_codex_reads_differently_leaves_it() {
    let reason = left_because(decide_as(
        real_codex::NEWEST,
        &table(URL, Some("v0.28.1")),
        &[],
        |read| read["config"]["marketplaces"][MARKETPLACE]["ref"] = json!("v0.27.0"),
        "v0.29.0",
    ));
    assert!(reason.contains("reads its ref differently"), "{reason}");
    assert!(
        !reason.contains("outside your user configuration"),
        "{reason}"
    );
}

/// A key the pin acts on that the user did not write must read as unset;
/// Codex's own null (or no sparse paths) does.
#[test]
fn a_ref_or_sparse_checkout_the_user_did_not_write_leaves_it() {
    for (key, value, pins) in [
        ("ref", json!("main"), false),
        ("ref", json!("v0.29.0"), false),
        ("sparse_paths", json!(["plugin"]), false),
        ("sparse_paths", json!([]), true),
        ("ref", Value::Null, true),
    ] {
        let decision = decide_as(
            real_codex::NEWEST,
            &table(URL, None),
            &[],
            |read| read["config"]["marketplaces"][MARKETPLACE][key] = value.clone(),
            "v0.29.0",
        );
        if pins {
            assert!(
                matches!(decision, Decision::Pin { .. }),
                "{key}={value}: {decision:?}"
            );
        } else {
            let reason = left_because(decision);
            assert!(
                reason.contains(&format!("reads a {key} that your config.toml does not set")),
                "{key}={value}: {reason}"
            );
        }
    }
}

/// N5: a layer of a kind the pin did not see on a real Codex leaves the
/// marketplace even when it sets nothing, and the cause names the kind.
#[test]
fn a_layer_of_an_unrecognised_kind_leaves_it() {
    for kind in [
        "mdm",
        "enterpriseManaged",
        "packagedDefaults",
        "legacyManagedConfigTomlFromFile",
        "legacyManagedConfigTomlFromMdm",
        "somethingNew",
    ] {
        let reason = left_because(decide_on(
            &table(URL, None),
            &[layer(kind, json!({}), json!({}))],
        ));
        assert!(
            reason.contains(&format!("does not recognise ({kind})")),
            "{kind}: {reason}"
        );
    }
    let nameless = json!({"name": {}, "version": "sha256:1", "config": {}});
    let reason = left_because(decide_on(&table(URL, None), &[nameless]));
    assert!(reason.contains("does not recognise (no kind)"), "{reason}");
}

/// N4, N5: an answer the pin cannot read leaves the marketplace and says
/// it could not be read, not that someone else set it.
#[test]
fn an_unreadable_answer_leaves_it_and_says_so() {
    let mut without_values = project(json!({}));
    without_values.as_object_mut().unwrap().remove("config");
    for broken in [
        project(json!("not a table")),
        project(json!({"marketplaces": ["not", "a", "table"]})),
        project(Value::Null),
        without_values,
    ] {
        let reason = left_because(decide_on(&table(URL, None), &[broken]));
        assert!(reason.contains("could not be read"), "{reason}");
        assert!(
            !reason.contains("outside your user configuration"),
            "{reason}"
        );
    }
    let reason = left_because(decide_as(
        real_codex::NEWEST,
        &table(URL, None),
        &[],
        |read| {
            read.as_object_mut().unwrap().remove("layers");
        },
        "v0.29.0",
    ));
    assert!(
        reason.contains("did not report its configuration layers"),
        "{reason}"
    );
}

/// A table Codex reports that no layer sets, or one the user wrote that
/// Codex does not report, is not recognised and is left.
#[test]
fn a_table_only_one_side_reports_is_left() {
    let reason = left_because(decide_as(
        real_codex::NEWEST,
        &json!({}),
        &[],
        |read| {
            read["config"]["marketplaces"] =
                json!({MARKETPLACE: {"source_type": "git", "source": URL}});
        },
        "v0.29.0",
    ));
    assert!(
        reason.contains("no configuration layer sets it"),
        "{reason}"
    );
    let reason = left_because(decide_as(
        real_codex::NEWEST,
        &table(URL, None),
        &[],
        |read| read["config"]["marketplaces"] = json!({}),
        "v0.29.0",
    ));
    assert!(
        reason.contains("does not report the one in your config.toml"),
        "{reason}"
    );
}

/// A fake app-server: a versioned user configuration, Codex's upgrade
/// writing the installed copy's release.json from the configured ref, and a
/// record of the calls. `config/read` answers as the captured real Codex
/// does ([`real_codex`]): defaults filled into the effective marketplace
/// table, the `sessionFlags` and `system` layers beside the user's, and
/// content-hash versions.
struct FakeCodex {
    home: PathBuf,
    file: PathBuf,
    user: Value,
    /// Changes someone else made elsewhere in config.toml, which change its
    /// version without changing the user's table.
    version: u64,
    /// The captured Codex release `config/read` answers as.
    codex: &'static str,
    /// Layers (strongest first) listed before the user's own.
    extra_layers: Vec<Value>,
    /// The effective marketplace table, when it differs from what the
    /// layers make of it.
    effective: Option<Value>,
    calls: Vec<String>,
    upgrade_error: bool,
    /// The release the upgrade installs instead of the ref's.
    upgrade_installs: Option<String>,
    /// The ref the upgrade's install record names instead of the
    /// configured one (`Some(None)`: the default branch).
    upgrade_records: Option<Option<String>>,
    /// The upgrade leaves the installed copy unreplaced (a file in use).
    stale_cache: bool,
    /// While the upgrade runs, the user points the marketplace at this source.
    user_moves_source: Option<String>,
    /// The writes (1-based) that land but whose reply is lost.
    lose_replies: Vec<usize>,
    /// Writes time out without landing (no answer, no refusal).
    drop_writes: bool,
    /// The write (1-based) that Codex refuses without landing.
    refuse_at: Option<usize>,
    /// The write (1-based) during which someone removes the marketplace
    /// table; the write then gets no answer and does not land.
    vanish_at: Option<usize>,
    /// Someone else writes config.toml just before each write.
    conflict_on_write: bool,
    reject_writes: bool,
    /// The bound each `rpc_within` call asked for, by method.
    bounds: Vec<(String, std::time::Duration)>,
}

impl FakeCodex {
    fn new(scratch: &Scratch, user: Value) -> Self {
        let home = scratch.0.clone();
        std::fs::write(home.join("config.toml"), "# the user's own config\n").unwrap();
        let file = resolved_path(&home.join("config.toml")).unwrap();
        Self {
            home,
            file,
            user,
            version: 1,
            codex: real_codex::NEWEST,
            extra_layers: Vec::new(),
            effective: None,
            calls: Vec::new(),
            upgrade_error: false,
            upgrade_installs: None,
            upgrade_records: None,
            stale_cache: false,
            user_moves_source: None,
            lose_replies: Vec::new(),
            drop_writes: false,
            refuse_at: None,
            vanish_at: None,
            conflict_on_write: false,
            reject_writes: false,
            bounds: Vec::new(),
        }
    }
    fn reference(&self) -> Option<&str> {
        self.user["marketplaces"][MARKETPLACE]["ref"].as_str()
    }
    /// The user layer's version as Codex reports it: a hash of its content.
    fn reported_version(&self) -> String {
        real_codex::content_version(&format!("{}#{}", self.user, self.version))
    }
    /// Codex's files after a refresh at `reference` that installed `version`.
    fn install_at(&self, reference: Option<&str>, version: &str) {
        fake_install(&self.home, reference, version);
    }
    fn install(&self, version: &str) {
        self.install_at(self.reference(), version);
    }
    fn writes(&self) -> usize {
        self.calls
            .iter()
            .filter(|c| *c == "config/batchWrite")
            .count()
    }
    fn upgrades(&self) -> usize {
        self.calls
            .iter()
            .filter(|c| *c == "marketplace/upgrade")
            .count()
    }
}

impl Rpc for FakeCodex {
    async fn rpc_within(
        &mut self,
        method: &str,
        params: Value,
        timeout: std::time::Duration,
    ) -> Result<Value, SetupError> {
        self.bounds.push((method.to_owned(), timeout));
        self.rpc(method, params).await
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, SetupError> {
        self.calls.push(method.to_owned());
        match method {
            "config/read" => {
                let mut read = real_codex::read_with(
                    self.codex,
                    self.file.to_str().unwrap(),
                    &self.user,
                    &self.reported_version(),
                    &self.extra_layers,
                );
                if let Some(table) = &self.effective {
                    read["config"]["marketplaces"][MARKETPLACE] = table.clone();
                }
                Ok(read)
            }
            "config/batchWrite" => {
                if self.conflict_on_write {
                    self.version += 1;
                }
                if self.drop_writes {
                    return Err(SetupError("Codex did not answer within 60 s."));
                }
                if self.refuse_at == Some(self.writes()) {
                    return Err(SetupError::rejected("Codex refused the write."));
                }
                if self.vanish_at == Some(self.writes()) {
                    self.user["marketplaces"]
                        .as_object_mut()
                        .unwrap()
                        .remove(MARKETPLACE);
                    self.version += 1;
                    return Err(SetupError("Codex did not answer within 60 s."));
                }
                if self.reject_writes || params["expectedVersion"] != json!(self.reported_version())
                {
                    return Err(SetupError::rejected(
                        "Configuration was modified since last read.",
                    ));
                }
                assert_eq!(params["edits"][0]["keyPath"], json!(ref_key()));
                let table = self.user["marketplaces"][MARKETPLACE]
                    .as_object_mut()
                    .unwrap();
                match params["edits"][0]["value"].as_str() {
                    Some(value) => {
                        table.insert("ref".into(), json!(value));
                    }
                    None => {
                        table.remove("ref");
                    }
                }
                if self.lose_replies.contains(&self.writes()) {
                    return Err(SetupError("Codex did not answer within 60 s."));
                }
                Ok(json!({"status": "ok", "version": self.reported_version()}))
            }
            "marketplace/upgrade" => {
                assert_eq!(params["marketplaceName"], json!(MARKETPLACE));
                if let Some(source) = self.user_moves_source.take() {
                    self.user["marketplaces"][MARKETPLACE]["source"] = json!(source);
                    self.version += 1;
                }
                if self.upgrade_error {
                    return Ok(
                        json!({"selectedMarketplaces": [MARKETPLACE], "upgradedRoots": [],
                        "errors": [{"marketplaceName": MARKETPLACE, "message": "git ls-remote timed out"}]}),
                    );
                }
                let installs = self
                    .upgrade_installs
                    .clone()
                    .or_else(|| {
                        self.reference()
                            .and_then(|r| r.strip_prefix('v'))
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "0.30.0-master".into());
                let recorded = self
                    .upgrade_records
                    .clone()
                    .unwrap_or_else(|| self.reference().map(str::to_owned));
                let installed = self.home.join(INSTALLED);
                let kept = self.stale_cache.then(|| {
                    std::fs::read(installed.join("hooks/session-start.sh")).unwrap_or_default()
                });
                self.install_at(recorded.as_deref(), &installs);
                if let Some(kept) = kept {
                    std::fs::write(installed.join("hooks/session-start.sh"), kept).unwrap();
                }
                Ok(
                    json!({"selectedMarketplaces": [MARKETPLACE], "upgradedRoots": ["root"], "errors": []}),
                )
            }
            other => panic!("unexpected call {other}"),
        }
    }
}

fn backups(home: &Path) -> usize {
    std::fs::read_dir(home)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("config.toml.bak-pseudolife-")
        })
        .count()
}

/// Issue #2322: a real Codex fills defaults into the effective table that
/// the user layer does not carry (`auto_update`, `last_updated`,
/// `last_revision`, `ref`, `sparse_paths`), and the pin still moves the
/// user's own table, on every captured Codex and from either kind of ref.
#[tokio::test]
async fn a_table_codex_fills_with_its_defaults_is_still_pinned() {
    for release in real_codex::VERSIONS {
        for reference in [None, Some("v0.28.1")] {
            let scratch = Scratch::new();
            let mut codex = FakeCodex::new(&scratch, table(URL, reference));
            codex.codex = release;
            let home = codex.home.clone();
            let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
            assert_eq!(
                result["state"], PINNED,
                "Codex {release}, ref {reference:?}: {result}"
            );
            assert_eq!(codex.reference(), Some("v0.29.0"));
            let again = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
            assert_eq!(again["state"], CURRENT, "Codex {release}: {again}");
        }
    }
}

/// N1, N3: a marketplace another layer overrides is left through the whole
/// pin: no backup, no write, no refresh, one line naming the layer.
#[tokio::test]
async fn a_marketplace_another_layer_overrides_is_never_written() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.28.1")));
    codex.extra_layers = vec![project(sets(json!({"ref": "main"})))];
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], LEFT, "{result}");
    let detail = result["detail"].as_str().unwrap();
    assert!(
        detail.contains("project configuration in <project>/.codex"),
        "{detail}"
    );
    assert_eq!(codex.writes(), 0);
    assert_eq!(codex.upgrades(), 0);
    assert_eq!(backups(&home), 0);
    assert_eq!(codex.reference(), Some("v0.28.1"));
}

/// N1: a ref Codex reads differently from the one the user wrote is left
/// through the whole pin, and nothing is written.
#[tokio::test]
async fn a_ref_codex_reads_differently_is_never_written() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.28.1")));
    let mut effective = json!(real_codex::marketplace_defaults(NEWEST));
    effective["source_type"] = json!("git");
    effective["source"] = json!(URL);
    effective["ref"] = json!("main");
    codex.effective = Some(effective);
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], LEFT, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("reads its ref differently"),
        "{result}"
    );
    assert_eq!(codex.writes(), 0);
    assert_eq!(backups(&home), 0);
}

#[tokio::test]
async fn a_default_branch_marketplace_is_pinned_to_the_installed_release() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], PINNED, "{result}");
    assert_eq!(result["ref"], "v0.29.0");
    assert_eq!(codex.reference(), Some("v0.29.0"));
    assert_eq!(installed_version(&home).as_deref(), Some("0.29.0"));
    assert_eq!(
        backups(&home),
        1,
        "config.toml is backed up before the write"
    );
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("now follows release v0.29.0"), "{detail}");
    assert!(detail.contains("default branch"), "{detail}");
    assert!(
        detail.contains("to follow a branch instead, set ref"),
        "{detail}"
    );
}

#[tokio::test]
async fn an_older_release_pin_moves_to_the_installed_release() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.27.0")));
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], PINNED, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("release v0.27.0")
    );
    assert_eq!(codex.reference(), Some("v0.29.0"));
}

#[tokio::test]
async fn a_rerun_on_a_pinned_host_writes_nothing() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.29.0")));
    codex.install("0.29.0");
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], CURRENT, "{result}");
    assert_eq!(codex.writes(), 0);
    assert_eq!(backups(&home), 0);
    assert_eq!(codex.version, 1);
}

#[tokio::test]
async fn a_failed_refresh_puts_the_default_branch_back() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert_eq!(codex.reference(), None, "the absent ref is restored");
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("the previous ref was put back"), "{detail}");
    assert!(detail.contains(RETRY), "{detail}");
    assert_eq!(backups(&home), 1);
    // The next update tries again over the same config.toml: the backup
    // already holding those bytes serves, so a pin that keeps failing does
    // not add one backup per update.
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert_eq!(backups(&home), 1);
    std::fs::write(
        home.join("config.toml"),
        "# the user's own config, edited\n",
    )
    .unwrap();
    pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(backups(&home), 2, "changed bytes get a backup of their own");
}

#[tokio::test]
async fn a_refresh_that_installs_another_release_puts_the_old_pin_back() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.28.1")));
    codex.upgrade_installs = Some("0.28.1".into());
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert_eq!(codex.reference(), Some("v0.28.1"));
}

#[tokio::test]
async fn a_refused_write_changes_nothing_and_refreshes_nothing() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.reject_writes = true;
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("nothing changed")
    );
    assert_eq!(codex.reference(), None);
    assert_eq!(codex.upgrades(), 0);
}

#[tokio::test]
async fn a_branch_the_user_chose_is_left_alone_with_one_line() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("master")));
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], LEFT, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("follows master, which you chose")
    );
    assert_eq!(codex.writes() + codex.upgrades(), 0);
    assert_eq!(codex.reference(), Some("master"));
}

#[tokio::test]
async fn no_marketplace_and_a_non_release_version_change_nothing() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, json!({}));
    let home = codex.home.clone();
    assert_eq!(
        pin(&mut codex, &home, &home, "0.29.0", RETRY).await["state"],
        ABSENT
    );
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    assert_eq!(
        pin(&mut codex, &home, &home, "0.29.0-dev", RETRY).await["state"],
        LEFT
    );
    assert_eq!(codex.writes() + codex.upgrades(), 0);
    assert_eq!(codex.reference(), None);
}

/// A marketplace refresh clones the repository inside Codex, so it gets the
/// long bound, not the client's 20 s: a timeout mid-refresh would put the old
/// ref back while Codex still installs the new release.
#[tokio::test]
async fn the_refresh_is_allowed_the_long_bound() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    let home = codex.home.clone();
    assert_eq!(
        pin(&mut codex, &home, &home, "0.29.0", RETRY).await["state"],
        PINNED
    );
    assert_eq!(
        codex.bounds,
        vec![("marketplace/upgrade".to_owned(), REFRESH_TIMEOUT)]
    );
    assert!(REFRESH_TIMEOUT >= std::time::Duration::from_secs(300));
}

/// The files alone decide the pin when the user's table is not ours
/// (left) or when it follows the target and Codex's copy verifies as that
/// release (current); anything else starts Codex to decide.
#[test]
fn the_files_decide_the_pin_only_when_they_can() {
    let scratch = Scratch::new();
    let home = &scratch.0;
    let config = |source: &str, reference: &str| {
        std::fs::write(
            home.join("config.toml"),
            format!("[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n\n[marketplaces.pseudolife-mcp]\nsource_type = \"git\"\nsource = \"{source}\"\nref = \"{reference}\"\n"),
        )
        .unwrap();
    };
    assert!(!wanted(home), "no config.toml");
    config(URL, "v0.29.0");
    assert!(wanted(home));
    assert_eq!(settled(home, "0.29.0"), None, "no copy yet");
    fake_install(home, Some("v0.29.0"), "0.29.0");
    assert_eq!(settled(home, "0.29.0").unwrap()["state"], CURRENT);
    // A copy of the default branch carries the last release's version.
    fake_install(home, None, "0.29.0");
    assert_eq!(
        settled(home, "0.29.0"),
        None,
        "a default-branch copy is not the release"
    );
    fake_install(home, Some("v0.29.0"), "0.28.1");
    assert_eq!(settled(home, "0.29.0"), None, "another release's copy");
    fake_install(home, Some("v0.29.0"), "0.29.0");
    config(URL, "v0.28.1");
    assert_eq!(settled(home, "0.29.0"), None, "an older pin moves");
    for (source, reference) in [
        ("https://github.com/someone/Pseudolife-MCP.git", "v0.29.0"),
        (URL, "main"),
        (URL, ""),
    ] {
        config(source, reference);
        assert_eq!(
            settled(home, "0.29.0").unwrap()["state"],
            LEFT,
            "{source} {reference}"
        );
    }
    config(URL, "v0.29.0");
    assert_eq!(settled(home, "0.29.0-dev").unwrap()["state"], LEFT);
    std::fs::write(
        home.join("config.toml"),
        "[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n",
    )
    .unwrap();
    assert!(!wanted(home), "no marketplace table");
}

/// A refresh that reports success with a default-branch copy in place does
/// not pass as the release, even with the same release.json version.
#[tokio::test]
async fn a_default_branch_copy_with_the_release_version_is_not_the_release() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_records = Some(None);
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("names the default branch"),
        "{result}"
    );
    assert_eq!(codex.reference(), None, "the absent ref is restored");
}

/// A copy Codex did not replace (a file in use) fails, and a pinned host
/// whose copy is stale is told how to reinstall it.
#[tokio::test]
async fn a_copy_codex_did_not_replace_is_reported_with_the_reinstall() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.install_at(None, "0.29.0");
    codex.stale_cache = true;
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("was not replaced"),
        "{result}"
    );
    assert_eq!(codex.reference(), None);

    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.29.0")));
    codex.install_at(None, "0.29.0");
    codex.stale_cache = true;
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    let detail = result["detail"].as_str().unwrap();
    assert!(
        detail.contains("codex plugin add pseudolife-memory@pseudolife-mcp"),
        "{detail}"
    );
    assert!(detail.contains(RETRY), "{detail}");
}

/// The restore puts back only what the pin made: a marketplace the user
/// pointed elsewhere during the refresh keeps their change.
#[tokio::test]
async fn a_restore_leaves_a_marketplace_the_user_changed_meanwhile() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    codex.user_moves_source = Some("https://github.com/someone/Pseudolife-MCP.git".into());
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("changed by someone else meanwhile"),
        "{result}"
    );
    assert_eq!(
        codex.reference(),
        Some("v0.29.0"),
        "the user's table is not rewritten"
    );
}

/// A write whose reply was lost but which landed goes on to the refresh; a
/// write refused because config.toml changed meanwhile says so.
#[tokio::test]
async fn a_lost_write_reply_is_checked_before_anything_is_claimed() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.lose_replies = vec![1];
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], PINNED, "{result}");
    assert_eq!(codex.upgrades(), 1);

    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.conflict_on_write = true;
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("config.toml changed while"), "{detail}");
    assert!(detail.contains("nothing changed"), "{detail}");
    assert_eq!(codex.upgrades(), 0);

    // No answer and no refusal: an unchanged read is no proof the write
    // will not land later, so nothing is claimed either way.
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.drop_writes = true;
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("could not be confirmed"), "{detail}");
    assert!(!detail.contains("nothing changed"), "{detail}");
    assert_eq!(codex.upgrades(), 0);
}

/// A restore whose reply was lost but which landed says the ref was put
/// back; one that did not land says so.
#[tokio::test]
async fn a_restore_is_read_back_when_its_reply_is_lost() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    codex.lose_replies = vec![2];
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("the previous ref was put back"), "{detail}");
    assert_eq!(codex.reference(), None);
}

/// A restore says "put back" only when the table read back equals the one
/// from before the pin: not when Codex refused the write, and not when the
/// table was removed meanwhile, even though no ref then reads as no ref.
#[tokio::test]
async fn a_restore_is_confirmed_against_the_whole_table() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    codex.refuse_at = Some(2);
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("could not be put back"), "{detail}");
    assert_eq!(codex.reference(), Some("v0.29.0"));

    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    codex.vanish_at = Some(2);
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    let detail = result["detail"].as_str().unwrap();
    assert!(!detail.contains("was put back"), "{detail}");
    assert!(detail.contains("could not be put back"), "{detail}");
}

/// A copy that still holds a file the release does not (a hook script left
/// from the default branch) is not the release.
#[test]
fn an_installed_copy_with_a_file_the_release_lacks_is_not_the_release() {
    let scratch = Scratch::new();
    let home = &scratch.0;
    std::fs::write(
        home.join("config.toml"),
        format!("[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n\n[marketplaces.pseudolife-mcp]\nsource_type = \"git\"\nsource = \"{URL}\"\nref = \"v0.29.0\"\n"),
    )
    .unwrap();
    fake_install(home, Some("v0.29.0"), "0.29.0");
    assert_eq!(settled(home, "0.29.0").unwrap()["state"], CURRENT);
    let extra = home.join(INSTALLED).join("hooks/from-master.sh");
    std::fs::write(&extra, "#!/bin/sh\n").unwrap();
    assert_eq!(settled(home, "0.29.0"), None, "an extra hook script");
    let error = verify(home, "v0.29.0", "0.29.0").unwrap_err();
    assert!(error.contains("from-master.sh"), "{error}");
}

/// Codex's own refresh error reaches the user.
#[tokio::test]
async fn codexs_refresh_error_is_kept() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("git ls-remote timed out"),
        "{result}"
    );
}

/// The whole pin against a real Codex CLI, in a throwaway home that is
/// never signed in: install the plugin from one release tag (and, in a
/// second home, from the default branch), pin to another, and check that
/// Codex's marketplace follows the new tag and its installed copy moved.
/// Ignored by default and never run in CI: it needs network access and a
/// Codex CLI. Run it with `PSEUDOLIFE_TEST_REAL_CODEX=1` and
/// `PSEUDOLIFE_CODEX_BIN=<absolute path to the codex launcher>`.
#[tokio::test]
#[ignore = "needs a real Codex CLI and network access"]
async fn a_real_codex_pins_its_marketplace_to_the_release() {
    if std::env::var("PSEUDOLIFE_TEST_REAL_CODEX").as_deref() != Ok("1") {
        eprintln!("PSEUDOLIFE_TEST_REAL_CODEX is not 1; skipped");
        return;
    }
    let codex = PathBuf::from(std::env::var("PSEUDOLIFE_CODEX_BIN").expect("PSEUDOLIFE_CODEX_BIN"));
    let version = std::process::Command::new(&codex)
        .arg("--version")
        .output()
        .unwrap();
    eprintln!("codex: {}", String::from_utf8_lossy(&version.stdout).trim());
    for (from, was) in [
        (Some("v0.28.1"), "release v0.28.1"),
        (None, "default branch"),
    ] {
        let scratch = Scratch::new();
        let home = scratch.0.join("home");
        let codex_home = home.join(".codex");
        let cwd = scratch.0.join("cwd");
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let environment: Vec<(String, Option<String>)> = vec![
            ("HOME".into(), Some(home.to_string_lossy().into_owned())),
            (
                "USERPROFILE".into(),
                Some(home.to_string_lossy().into_owned()),
            ),
            ("OPENAI_API_KEY".into(), None),
            ("CODEX_API_KEY".into(), None),
        ];
        let cli = |args: &[&str]| {
            let mut command = std::process::Command::new(&codex);
            command
                .args(args)
                .current_dir(&cwd)
                .env("CODEX_HOME", &codex_home);
            for (key, value) in &environment {
                match value {
                    Some(value) => command.env(key, value),
                    None => command.env_remove(key),
                };
            }
            let output = command.output().unwrap();
            assert!(output.status.success(), "codex {args:?}: {output:?}");
        };
        let mut add = vec![
            "plugin",
            "marketplace",
            "add",
            "Pseudogiant-xr/Pseudolife-MCP",
        ];
        if let Some(from) = from {
            add.extend(["--ref", from]);
        }
        cli(&add);
        cli(&["plugin", "add", PLUGIN]);
        let switches = overrides();
        let open = || {
            crate::setup::codex::Client::open_with_environment(
                &codex,
                &codex_home,
                &cwd,
                &switches,
                &environment,
            )
        };
        let mut client = open().await.unwrap();
        let result = pin(&mut client, &codex_home, &cwd, "0.29.0", RETRY).await;
        client.close().await;
        eprintln!("pin from {was}: {result}");
        assert_eq!(result["state"], PINNED, "{result}");
        assert!(result["detail"].as_str().unwrap().contains(was), "{result}");
        let config = std::fs::read_to_string(codex_home.join("config.toml")).unwrap();
        assert!(config.contains("ref = \"v0.29.0\""), "{config}");
        assert_eq!(installed_version(&codex_home).as_deref(), Some("0.29.0"));
        verify(&codex_home, "v0.29.0", "0.29.0").unwrap();
        // The files alone now settle a rerun, and Codex agrees.
        let settled = settled(&codex_home, "0.29.0").expect("settled from the files");
        assert_eq!(settled["state"], CURRENT, "{settled}");
        let mut client = open().await.unwrap();
        let again = pin(&mut client, &codex_home, &cwd, "0.29.0", RETRY).await;
        client.close().await;
        eprintln!("rerun: {again}");
        assert_eq!(again["state"], CURRENT, "{again}");
    }
}
