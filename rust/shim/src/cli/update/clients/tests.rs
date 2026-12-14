use super::*;
use command::{Output, Runner};
use std::{cell::RefCell, collections::BTreeMap};

struct Fixture {
    path: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("native-client-test-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&path).unwrap();
        Self { path }
    }
    fn write(&self, path: &Path, value: &Value) {
        crate::board::state::private_dir(path.parent().unwrap()).unwrap();
        let bytes = serde_json::to_vec_pretty(value).unwrap();
        if path.exists() {
            crate::board::state::atomic_write(path, &bytes, None).unwrap();
        } else {
            crate::board::state::atomic_create(path, &bytes).unwrap();
        }
    }
    fn hooks(&self, root: &Path, body: &str) {
        crate::board::state::private_dir(root).unwrap();
        for name in codex::SCRIPTS {
            fs::write(root.join(name), body).unwrap();
        }
        self.write(&root.join("hooks.json"),&json!({"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"fixture-command","timeout":3}]}]}}));
    }
    fn plugin(&self) -> (PathBuf, PathBuf, PathBuf) {
        let root = self.path.join("plugins");
        let clone = root.join("marketplaces/pseudolife-mcp/plugin");
        let cache = root.join("cache/old");
        self.write(
            &clone.join(".claude-plugin/plugin.json"),
            &json!({"name":"pseudolife-memory"}),
        );
        self.write(
            &cache.join(".claude-plugin/plugin.json"),
            &json!({"name":"pseudolife-memory"}),
        );
        self.write(&root.join("installed_plugins.json"),&json!({"plugins":{(plugin::PLUGIN):[{"version":"fixture-old","installPath":cache,"scope":"user"}]}}));
        self.write(&root.join("known_marketplaces.json"),&json!({"pseudolife-mcp":{"source":{"source":"git","url":"https://fixture.invalid/plugin.git"},"installLocation":clone.parent().unwrap()}}));
        (root, clone, cache)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
struct Fake<F> {
    calls: RefCell<Vec<Vec<String>>>,
    f: F,
}
impl<F> Fake<F> {
    fn new(f: F) -> Self {
        Self {
            calls: RefCell::new(vec![]),
            f,
        }
    }
}
impl<F: Fn(&[&str], Option<&Path>) -> Output> Runner for Fake<F> {
    fn run(
        &self,
        _executable: &Path,
        args: &[&str],
        cwd: Option<&Path>,
        _timeout: Duration,
        _env: &[(&str, &str)],
    ) -> Output {
        assert!(!args.contains(&"uninstall"));
        assert!(!args.contains(&"remove"));
        self.calls
            .borrow_mut()
            .push(args.iter().map(|s| s.to_string()).collect());
        (self.f)(args, cwd)
    }
}
fn output(code: i32, text: &str) -> Output {
    Output {
        code,
        bytes: text.as_bytes().to_vec(),
    }
}

#[test]
fn shared_consent_cases_match_oracle() {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../../cli_harness/fixtures/native_codex_consent.json"
    ))
    .unwrap();
    for case in cases.as_array().unwrap() {
        assert_eq!(
            codex::manifest(case["input"].as_str().unwrap().as_bytes()),
            case.get("normalized").filter(|v| !v.is_null()).cloned(),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn codex_consent_normalizes_only_clamped_timeout_and_preserves_types() {
    let base=br#"{"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"fixture","timeout":99}]}]}}"#;
    let same=br#"{"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"fixture","timeout":3}]}]}}"#;
    assert_eq!(codex::manifest(base), codex::manifest(same));
    for changed in [
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"fixture","timeout":3}]}]}}"#,
        r#"{"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"changed","timeout":3}]}]}}"#,
        r#"{"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"fixture","timeout":3,"custom":true}]}]}}"#,
    ] {
        assert_ne!(codex::manifest(base), codex::manifest(changed.as_bytes()));
    }
    assert_ne!(
        codex::manifest(br#"{"hooks":{},"description":null}"#),
        codex::manifest(br#"{"hooks":{}}"#)
    );
    assert_ne!(
        codex::manifest(
            br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"fixture","x":true}]}]}}"#
        ),
        codex::manifest(
            br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"fixture","x":1}]}]}}"#
        )
    );
}
#[test]
fn malformed_or_ambiguous_codex_definitions_fail_closed() {
    for bytes in [
        br#"{"hooks":{},"hooks":{}}"#.as_slice(),
        br#"{"hooks":{"Stop":[],"\u0053top":[]}}"#,
        br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"fixture","timeout":true}]}]}}"#,
        br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"fixture","timeout":-0}]}]}}"#,
        br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"fixture","timeout":18446744073709551616}]}]}}"#,
        br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"fixture","timeout":1.0}]}]}}"#,
        br#"{"hooks":{},"description":"\ud800"}"#,
        br#"{"hooks":{"Stop":[{"hooks":[{"type":"prompt","command":"fixture"}]}]}}"#,
        br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"fixture","commandWindows":"a","command_windows":"b"}]}]}}"#,
        br#"{"hooks":{},"extra":true}"#,
    ] {assert!(codex::manifest(bytes).is_none(),"{}",String::from_utf8_lossy(bytes));}
}

#[test]
fn negative_zero_numeric_tokens_are_distinct_from_strings_and_integer_zero() {
    let text=br#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"fixture -0 and \\\"quoted\\\"","custom":-0}]}]}}"#;
    let manifest = codex::manifest(text).unwrap();
    let handler = &manifest["hooks"]["Stop"][0]["hooks"][0];
    assert!(handler["command"].as_str().unwrap().contains("-0"));
    assert_eq!(handler["custom"].to_string(), "-0.0");
    assert_ne!(handler["custom"], json!(0));
}
#[test]
fn codex_reports_missing_approval_and_preserves_disabled_handler() {
    let f = Fixture::new();
    let home = f.path.join("codex");
    let repo = f.path.join("repo");
    f.hooks(&repo.join("plugin/hooks"), "same scripts\n");
    f.hooks(
        &home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks"),
        "same scripts\n",
    );
    let path = home.join("config.toml");
    fs::write(
        &path,
        "[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n",
    )
    .unwrap();
    let runner =
        Fake::new(|_: &[&str], _: Option<&Path>| panic!("approval checks must not spawn a client"));
    let report = codex::check_with(&home, Some(&repo), None, false, &runner);
    assert_eq!(report["state"], "needs-approval");
    fs::write(&path,"[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n[hooks.state.\"pseudolife-memory@pseudolife-mcp:hooks/hooks.json:session_end:0:0\"]\nenabled = false\n").unwrap();
    let before = fs::read(&path).unwrap();
    assert_eq!(
        codex::check_with(&home, Some(&repo), None, false, &runner)["state"],
        "current"
    );
    assert_eq!(fs::read(&path).unwrap(), before);
}
/// Codex 0.164.0 and later bind a plugin hook's approval to the plugin
/// bundle it approved (issue #1875): an approval for an earlier copy is
/// never "current", and a form this check cannot read is never "current".
#[test]
fn codex_never_calls_an_approval_for_an_earlier_plugin_copy_current() {
    use crate::setup::codex_hook_trust::{bundle_hash, legacy_baseline};
    let f = Fixture::new();
    let home = f.path.join("codex");
    let repo = f.path.join("repo");
    let root = home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local");
    f.hooks(&repo.join("plugin/hooks"), "same scripts\n");
    f.hooks(&root.join("hooks"), "same scripts\n");
    let path = home.join("config.toml");
    let key = "pseudolife-memory@pseudolife-mcp:hooks/hooks.json:session_end:0:0";
    let declaration = format!("sha256:{}", "a".repeat(64));
    let approve = |content: Option<&str>| {
        let content = content
            .map(|c| format!("trusted_content_hash = \"{c}\"\n"))
            .unwrap_or_default();
        fs::write(&path, format!("[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n[hooks.state.\"{key}\"]\ntrusted_hash = \"{declaration}\"\n{content}")).unwrap();
    };
    let runner =
        Fake::new(|_: &[&str], _: Option<&Path>| panic!("approval checks must not spawn a client"));
    let check = || codex::check_with(&home, Some(&repo), None, false, &runner);
    let approved = bundle_hash(&root).unwrap();
    approve(Some(&approved));
    assert_eq!(check()["state"], "current");
    // A file outside hooks/ changes the bundle, as a marketplace refresh does.
    fs::write(root.join("release.json"), "{}").unwrap();
    let report = check();
    assert_eq!(report["state"], "needs-approval", "{report}");
    assert_eq!(report["cause"], "plugin-contents");
    let text = codex_reapproval_text(Some(&report));
    assert_eq!(report["stale_events"], json!(["SessionEnd"]));
    // The port infers; the detail names the step that asks Codex itself.
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("doctor asks Codex and confirms"),
        "{report}"
    );
    assert!(
        text.contains("SessionEnd hooks") && text.contains("disabled if you switched"),
        "{text}"
    );
    assert!(
        text.contains("earlier copy")
            && text.contains("new Codex session")
            && text.contains("doctor asks Codex and confirms"),
        "{text}"
    );
    // An approval from before content binding follows Codex's baseline: none
    // pinned yet means Codex pins this copy; another copy's is stale.
    approve(None);
    assert_eq!(check()["state"], "current");
    let baseline = legacy_baseline(&path, "pseudolife-memory@pseudolife-mcp").unwrap();
    fs::create_dir_all(baseline.parent().unwrap()).unwrap();
    fs::write(&baseline, &approved).unwrap();
    assert_eq!(check()["cause"], "plugin-contents");
    fs::write(&baseline, bundle_hash(&root).unwrap()).unwrap();
    assert_eq!(check()["state"], "current");
    // What this check cannot read is never reported current.
    approve(Some("not-a-hash"));
    assert_eq!(check()["state"], "unknown");
    fs::write(&baseline, "garbage").unwrap();
    approve(None);
    assert_eq!(check()["state"], "unknown");
}
/// The served-instructions notice speaks only on a positively recognised
/// stale approval and is silent on everything it cannot read.
#[test]
fn the_codex_session_notice_speaks_only_on_a_recognised_stale_approval() {
    use crate::setup::codex_hook_trust::bundle_hash;
    let f = Fixture::new();
    let home = f.path.join("codex");
    let root = home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local");
    // No Codex home at all.
    assert_eq!(stale_hook_approval_notice(&home), None);
    f.hooks(&root.join("hooks"), "same scripts\n");
    let key = "pseudolife-memory@pseudolife-mcp:hooks/hooks.json:session_end:0:0";
    let approved = bundle_hash(&root).unwrap();
    let write = |head: &str, content: &str| {
        fs::write(home.join("config.toml"), format!("{head}[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n[hooks.state.\"{key}\"]\ntrusted_hash = \"sha256:{}\"\ntrusted_content_hash = \"{content}\"\n", "a".repeat(64))).unwrap();
    };
    write("", &approved);
    assert_eq!(stale_hook_approval_notice(&home), None, "current approval");
    fs::write(root.join("release.json"), "{}").unwrap();
    let notice = stale_hook_approval_notice(&home).expect("stale approval");
    // Only the stale handlers' events are named; no consequence of a
    // SessionStart handler that is not among them is claimed.
    assert!(
        notice.contains("SessionEnd hooks")
            && !notice.contains("briefing")
            && notice.contains("`pseudolife-mcp doctor` asks Codex and confirms"),
        "{notice}"
    );
    assert!(
        notice.contains("/hooks") && notice.contains("new session"),
        "{notice}"
    );
    write("[features]\nhooks = false\n", &approved);
    assert_eq!(
        stale_hook_approval_notice(&home),
        None,
        "hooks switched off"
    );
    write("", "sha256:short");
    assert_eq!(stale_hook_approval_notice(&home), None, "unknown hash form");
    fs::write(home.join("config.toml"), format!("[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = false\n[hooks.state.\"{key}\"]\ntrusted_hash = \"sha256:{}\"\ntrusted_content_hash = \"{approved}\"\n", "a".repeat(64))).unwrap();
    assert_eq!(stale_hook_approval_notice(&home), None, "plugin disabled");
    fs::write(
        home.join("config.toml"),
        "[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n",
    )
    .unwrap();
    assert_eq!(stale_hook_approval_notice(&home), None, "no approval keys");
    fs::write(home.join("config.toml"), "not toml [").unwrap();
    assert_eq!(stale_hook_approval_notice(&home), None, "unreadable config");
}
/// Doctor asks Codex about every approval verdict, the content ones
/// included, and prints the file verdict only when Codex cannot answer; an
/// `unknown` that is not about approval keeps its own next step.
#[test]
fn doctor_asks_codex_about_content_approvals_and_keeps_other_details() {
    let stale = json!({"state":"needs-approval","cause":"plugin-contents","detail":"approved for an earlier copy"});
    let fallback = codex_hooks_doctor_fallback(&stale).unwrap();
    assert_eq!(fallback, "needs-approval: approved for an earlier copy");
    // Codex says the hooks run: that wins over the port.
    assert_eq!(runtime_hook_line("current", &fallback), "current");
    // Codex cannot be asked: the file verdict, with its steps.
    assert_eq!(runtime_hook_line("unknown", &fallback), fallback);
    let unreadable =
        json!({"state":"unknown","cause":"approval-unreadable","detail":"could not be checked"});
    assert_eq!(
        codex_hooks_doctor_fallback(&unreadable).as_deref(),
        Some("unknown: could not be checked")
    );
    assert_eq!(
        codex_hooks_doctor_fallback(&json!({"state":"current"})).as_deref(),
        Some("current")
    );
    assert_eq!(
        codex_hooks_doctor_fallback(&json!({"state":"needs-approval","detail":"x"})).as_deref(),
        Some("needs-approval")
    );
    // Script currency never compared, or a missing copy: not asked.
    for other in ["unknown", "behind", "stale", "plugin-managed"] {
        assert_eq!(
            codex_hooks_doctor_fallback(&json!({"state":other,"detail":"d"})),
            None,
            "{other}"
        );
    }
}
#[test]
fn codex_ignores_the_claude_only_stop_failure_handler_codex_never_loads() {
    // Codex skips StopFailure (CODEX_SKIPPED_HOOK_EVENTS in the Python
    // updater): it is no approval to ask for and no definition change.
    let f = Fixture::new();
    let home = f.path.join("codex");
    let repo = f.path.join("repo");
    let installed = home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks");
    f.hooks(&repo.join("plugin/hooks"), "same scripts\n");
    f.hooks(&installed, "same scripts\n");
    let handler = json!({"hooks":[{"type":"command","command":"fixture-command"}]});
    let with_stop_failure = json!({"hooks":{
        "SessionEnd":[{"hooks":[{"type":"command","command":"fixture-command","timeout":3}]}],
        "StopFailure":[handler]}});
    f.write(&repo.join("plugin/hooks/hooks.json"), &with_stop_failure);
    fs::write(home.join("config.toml"),"[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n[hooks.state.\"pseudolife-memory@pseudolife-mcp:hooks/hooks.json:session_end:0:0\"]\ntrusted_hash = \"sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff\"\n").unwrap();
    let runner =
        Fake::new(|_: &[&str], _: Option<&Path>| panic!("approval checks must not spawn a client"));
    // The installed copy lacks StopFailure, the reference has it: the same
    // Codex definition, so neither stale nor a change to re-approve.
    assert_eq!(
        codex::check_with(&home, Some(&repo), None, false, &runner)["state"],
        "current"
    );
    // Both carry it and only the handlers Codex loads are approved.
    f.write(&installed.join("hooks.json"), &with_stop_failure);
    assert_eq!(
        codex::check_with(&home, Some(&repo), None, false, &runner)["state"],
        "current"
    );
}
#[test]
fn codex_distinguishes_script_drift_from_definition_drift() {
    let f = Fixture::new();
    let home = f.path.join("codex");
    let repo = f.path.join("repo");
    let installed = home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks");
    f.hooks(&repo.join("plugin/hooks"), "new\n");
    f.hooks(&installed, "old\n");
    fs::write(
        home.join("config.toml"),
        "[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n",
    )
    .unwrap();
    let runner =
        Fake::new(|_: &[&str], _: Option<&Path>| panic!("read-only hook checks must not spawn"));
    assert_eq!(
        codex::check_with(&home, Some(&repo), None, false, &runner)["state"],
        "behind"
    );
    f.write(&installed.join("hooks.json"),&json!({"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"changed","timeout":3}]}]}}));
    let report = codex::check_with(&home, Some(&repo), None, false, &runner);
    assert_eq!(report["state"], "stale");
    assert!(codex_reapproval_text(Some(&report)).contains("/hooks"));
    assert!(codex_reapproval_text(Some(&result("behind", "scripts only"))).is_empty());
}
#[test]
fn plugin_tree_ignores_crlf_and_client_bookkeeping() {
    let f = Fixture::new();
    let a = f.path.join("a");
    let b = f.path.join("b");
    f.hooks(&a, "same\r\n");
    f.hooks(&b, "same\n");
    fs::create_dir(a.join(".in_use")).unwrap();
    fs::write(a.join(".in_use/session"), "bookkeeping").unwrap();
    fs::create_dir(a.join(".git")).unwrap();
    fs::write(a.join(".git/HEAD"), "metadata").unwrap();
    assert_eq!(
        plugin::tree_files(&a).unwrap(),
        plugin::tree_files(&b).unwrap()
    );
    fs::write(b.join("session-end.sh"), "changed").unwrap();
    assert_ne!(
        plugin::tree_files(&a).unwrap(),
        plugin::tree_files(&b).unwrap()
    );
}
#[test]
fn failed_marketplace_refresh_cannot_claim_matching_cache_current_in_any_locale() {
    let f = Fixture::new();
    let (root, _, _) = f.plugin();
    for message in [
        "Failed to refresh marketplace fixture",
        "✘ Failed to update marketplace(s)",
        "âœ˜ Failed to update marketplace(s)",
    ] {
        let runner = Fake::new(|_: &[&str], _: Option<&Path>| output(0, message));
        let report = plugin::update_with(
            None,
            &root,
            &f.path.join("settings.json"),
            &f.path.join("fixture-claude"),
            &runner,
        );
        assert_eq!(report["state"], "failed");
        assert_eq!(report["marketplace_update"], "failed");
        assert!(
            !runner
                .calls
                .borrow()
                .iter()
                .any(|c| c.len() > 1 && c[0] == "plugin" && c[1] == "update")
        );
    }
}
#[test]
fn refused_marketplace_migration_restores_only_its_entry() {
    let f = Fixture::new();
    let (root, _, _) = f.plugin();
    let settings = f.path.join("settings.json");
    let original = json!({"source":{"source":"github","repo":"Pseudogiant-xr/Pseudolife-MCP"},"autoUpdate":true});
    f.write(&settings,&json!({"theme":"original","extraKnownMarketplaces":{"pseudolife-mcp":original,"other":{"source":{"source":"directory","path":"fixture"}}}}));
    f.write(&root.join("known_marketplaces.json"),&json!({"pseudolife-mcp":{"source":{"source":"github","repo":"Pseudogiant-xr/Pseudolife-MCP"}}}));
    let runner = Fake::new(|_: &[&str], _: Option<&Path>| {
        let mut data = read_json(&settings).unwrap();
        data["theme"] = json!("concurrent-writer");
        f.write(&settings, &data);
        output(1, "refused")
    });
    let report = plugin::migrate_with(&root, &settings, &f.path.join("fixture-claude"), &runner);
    assert_eq!(report["state"], "failed");
    let after = read_json(&settings).unwrap();
    assert_eq!(after["theme"], "concurrent-writer");
    assert_eq!(after["extraKnownMarketplaces"]["pseudolife-mcp"], original);
    assert!(after["extraKnownMarketplaces"].get("other").is_some());
}

#[test]
fn migration_failure_preserves_absent_settings_and_reports_its_cause() {
    let f = Fixture::new();
    let (root, clone, _) = f.plugin();
    let settings = f.path.join("settings.json");
    f.write(
        &root.join("known_marketplaces.json"),
        &json!({"pseudolife-mcp":{
            "source":{"source":"github","repo":"Pseudogiant-xr/Pseudolife-MCP"},
            "installLocation":clone.parent().unwrap()
        }}),
    );
    let runner = Fake::new(|args: &[&str], _: Option<&Path>| {
        output(if args.contains(&"add") { 23 } else { 0 }, "fixture")
    });
    let report = plugin::update_with(
        None,
        &root,
        &settings,
        &f.path.join("fixture-claude"),
        &runner,
    );
    assert_eq!(report["state"], "failed");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("marketplace add did not verify (exit 23)")
    );
    assert!(
        !settings.exists(),
        "rollback must not create settings that never existed"
    );
}

#[test]
fn ordinary_client_children_keep_the_callers_ssh_configuration() {
    let expected = std::env::var("GIT_SSH_COMMAND").unwrap_or_default();
    let output = command::NativeRunner.run(
        &std::env::current_exe().unwrap(),
        &[
            "--exact",
            "cli::update::clients::tests::ssh_configuration_child",
            "--ignored",
        ],
        None,
        Duration::from_secs(30),
        &[("PSEUDOLIFE_FIXTURE_EXPECTED_SSH", &expected)],
    );
    assert_eq!(output.code, 0, "{}", output.text());
}

#[test]
fn refused_migration_does_not_create_previously_absent_settings() {
    let f = Fixture::new();
    let (root, _, _) = f.plugin();
    let settings = f.path.join("settings.json");
    f.write(
        &root.join("known_marketplaces.json"),
        &json!({"pseudolife-mcp":{
            "source":{"source":"github","repo":"Pseudogiant-xr/Pseudolife-MCP"}
        }}),
    );
    let runner = Fake::new(|_: &[&str], _: Option<&Path>| output(23, "refused"));
    let report = plugin::migrate_with(&root, &settings, &f.path.join("fixture-claude"), &runner);
    assert_eq!(report["state"], "failed");
    assert!(!settings.exists());
}

#[test]
#[ignore = "subprocess fixture"]
fn ssh_configuration_child() {
    let expected = std::env::var("PSEUDOLIFE_FIXTURE_EXPECTED_SSH").unwrap();
    assert!(std::env::var("GIT_SSH_COMMAND").unwrap_or_default() == expected);
}
#[test]
fn add_failure_after_record_moves_keeps_settings_consistent_and_fails() {
    let f = Fixture::new();
    let (root, _, _) = f.plugin();
    let settings = f.path.join("settings.json");
    let github = json!({"source":"github","repo":"Pseudogiant-xr/Pseudolife-MCP"});
    f.write(
        &settings,
        &json!({"extraKnownMarketplaces":{"pseudolife-mcp":{"source":github}}}),
    );
    f.write(
        &root.join("known_marketplaces.json"),
        &json!({"pseudolife-mcp":{"source":github}}),
    );
    let runner = Fake::new(|_: &[&str], _: Option<&Path>| {
        f.write(&root.join("known_marketplaces.json"),&json!({"pseudolife-mcp":{"source":{"source":"git","url":"https://fixture.invalid/plugin.git"}}}));
        output(124, "")
    });
    assert_eq!(
        plugin::migrate_with(&root, &settings, &f.path.join("fixture-claude"), &runner)["state"],
        "failed"
    );
    assert_eq!(
        read_json(&settings).unwrap()["extraKnownMarketplaces"]["pseudolife-mcp"]["source"]["source"],
        "git"
    );
}
#[test]
fn user_selected_marketplace_source_is_never_rewritten() {
    let f = Fixture::new();
    let (root, _, _) = f.plugin();
    let settings = f.path.join("settings.json");
    f.write(&settings,&json!({"extraKnownMarketplaces":{"pseudolife-mcp":{"source":{"source":"directory","path":"fixture-custom"}}}}));
    let before = fs::read(&settings).unwrap();
    let runner =
        Fake::new(|_: &[&str], _: Option<&Path>| panic!("user source must not trigger migration"));
    assert_eq!(
        plugin::migrate_with(&root, &settings, &f.path.join("fixture-claude"), &runner)["state"],
        "kept"
    );
    assert_eq!(fs::read(&settings).unwrap(), before);
}
#[test]
fn plugin_update_keeps_old_in_use_tree_and_verifies_new_record() {
    let f = Fixture::new();
    let (root, clone, cache) = f.plugin();
    fs::write(clone.join("new-file"), "new").unwrap();
    fs::write(cache.join("old-file"), "running").unwrap();
    let new_cache = root.join("cache/new");
    let runner = Fake::new(|args: &[&str], _: Option<&Path>| {
        if args.get(1) == Some(&"update") {
            f.write(
                &new_cache.join(".claude-plugin/plugin.json"),
                &json!({"name":"pseudolife-memory"}),
            );
            fs::write(new_cache.join("new-file"), "new").unwrap();
            f.write(&root.join("installed_plugins.json"),&json!({"plugins":{(plugin::PLUGIN):[{"version":"fixture-new","installPath":new_cache,"scope":"user"}]}}));
        }
        output(0, "okay")
    });
    assert_eq!(
        plugin::update_with(
            None,
            &root,
            &f.path.join("settings.json"),
            &f.path.join("fixture-claude"),
            &runner
        )["state"],
        "refreshed:fixture-new"
    );
    assert_eq!(fs::read(cache.join("old-file")).unwrap(), b"running");
}
#[test]
fn plugin_project_scope_needs_its_recorded_working_directory() {
    let f = Fixture::new();
    let (root, clone, cache) = f.plugin();
    fs::write(clone.join("new-file"), "new").unwrap();
    let project = f.path.join("project");
    f.write(&root.join("installed_plugins.json"),&json!({"plugins":{(plugin::PLUGIN):[{"version":"fixture-old","installPath":cache,"scope":"project","projectPath":project}]}}));
    let seen = RefCell::new(false);
    let runner = Fake::new(|args: &[&str], cwd: Option<&Path>| {
        if args.get(1) == Some(&"update") {
            assert_eq!(cwd, Some(project.as_path()));
            *seen.borrow_mut() = true;
        }
        output(1, "failure")
    });
    plugin::update_with(
        None,
        &root,
        &f.path.join("settings.json"),
        &f.path.join("fixture-claude"),
        &runner,
    );
    assert!(*seen.borrow());
}

#[test]
fn script_digest_matches_name_nul_bytes_nul_protocol() {
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    let root = f.path.join("hooks");
    f.hooks(&root, "fixture\r\n");
    let mut expected = Sha256::new();
    for name in codex::SCRIPTS {
        expected.update(name.as_bytes());
        expected.update(b"\0fixture\n\0");
    }
    assert_eq!(
        codex::digest(&root, codex::SCRIPTS).unwrap(),
        format!("{:x}", expected.finalize())
    );
    let _ = BTreeMap::<String, String>::new();
}

// Run NativeRunner in a separate process: signal tests must never signal the
// test harness, and the runner must own the complete primary/helper tree.
struct ClientProcess {
    fixture: Fixture,
    child: std::process::Child,
}
impl ClientProcess {
    fn start(mode: &str) -> Self {
        let fixture = Fixture::new();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::update::clients::tests::client_runner_child",
                "--ignored",
            ])
            .env("PSEUDOLIFE_CLIENT_FIXTURE", &fixture.path)
            .env("PSEUDOLIFE_CLIENT_MODE", mode)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        Self { fixture, child }
    }
    fn wait_file(&self, name: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !self.fixture.path.join(name).exists() {
            assert!(std::time::Instant::now() < deadline, "missing {name}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn wait(&mut self) -> std::process::ExitStatus {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "client runner did not finish"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn heartbeat(&self) -> Vec<u8> {
        fs::read(self.fixture.path.join("heartbeat")).unwrap()
    }
    fn wait_helper_stopped(&self) -> std::io::Result<()> {
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.fixture.path.join("helper.lock"))?;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(()),
                Err(fs::TryLockError::WouldBlock) => {
                    if std::time::Instant::now() >= deadline {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "client helper still holds its lifetime lock",
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => return Err(std::io::Error::other(error)),
            }
        }
    }
}
impl Drop for ClientProcess {
    fn drop(&mut self) {
        let _ = fs::write(self.fixture.path.join("stop"), b"stop");
        let _ = self.child.kill();
        let _ = self.child.wait();
        // The OS releases this lock even when the helper was killed. A helper
        // that survived a failed assertion also exits on the stop marker.
        let _ = self.wait_helper_stopped();
    }
}

#[test]
fn native_client_runner_preserves_completed_background_helpers() {
    let mut process = ClientProcess::start("complete");
    process.wait_file("heartbeat");
    assert_eq!(process.wait().code(), Some(23));
    let first = process.heartbeat();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while process.heartbeat() == first {
        assert!(
            std::time::Instant::now() < deadline,
            "completed client helper was killed"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn native_client_runner_timeout_stops_descendants() {
    let mut process = ClientProcess::start("timeout");
    process.wait_file("heartbeat");
    assert_eq!(process.wait().code(), Some(124));
    process
        .wait_helper_stopped()
        .expect("timed-out client helper survived");
}

#[cfg(unix)]
#[test]
#[allow(unsafe_code)]
fn native_client_runner_forwards_cancellation_to_descendants() {
    use std::os::unix::process::ExitStatusExt;
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
        for mode in ["cooperative", "resistant"] {
            let mut process = ClientProcess::start(mode);
            process.wait_file("heartbeat");
            // SAFETY: this is the still-running child created above, never the
            // shared test harness or its process group.
            assert_eq!(unsafe { libc::kill(process.child.id() as i32, signal) }, 0);
            let status = process.wait();
            assert!(status.signal() == Some(signal) || status.code() == Some(128 + signal));
            assert_eq!(
                fs::read_to_string(process.fixture.path.join("signal")).ok(),
                Some(signal.to_string()),
                "client helper missed {signal} ({mode})"
            );
            process
                .wait_helper_stopped()
                .expect("cancelled client helper survived");
        }
    }
}

#[test]
#[ignore = "subprocess fixture"]
#[allow(unsafe_code)]
fn client_runner_child() {
    #[cfg(unix)]
    for signal in [
        libc::SIGINT,
        libc::SIGTERM,
        libc::SIGHUP,
        libc::SIGQUIT,
        libc::SIGTSTP,
    ] {
        // SAFETY: this isolated fixture, not the outer test process, owns its
        // initial dispositions even when a background shell ignored INT/HUP.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
        }
    }
    let root = std::env::var("PSEUDOLIFE_CLIENT_FIXTURE").unwrap();
    let mode = std::env::var("PSEUDOLIFE_CLIENT_MODE").unwrap();
    let result = command::NativeRunner.run(
        &std::env::current_exe().unwrap(),
        &[
            "--exact",
            "cli::update::clients::tests::client_primary_child",
            "--ignored",
        ],
        Some(Path::new(&root)),
        Duration::from_secs(if mode == "timeout" { 10 } else { 60 }),
        &[],
    );
    std::process::exit(result.code);
}

#[test]
#[ignore = "subprocess fixture"]
#[allow(unsafe_code)]
fn client_primary_child() {
    // A cooperative primary waits for its helper to finish signal cleanup.
    // Without this, the default disposition exits the primary immediately and
    // the runner correctly kills the helper before its polling loop can record
    // receipt; that cannot distinguish forwarding from forced cleanup.
    #[cfg(unix)]
    let _signals = super::super::signals::Guard::new().unwrap();
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
            System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE},
        };
        // Rust's Windows spawn can inherit other inheritable handles even
        // with null stdio. This fixture models a detached helper that closes
        // the primary's captured pipes, not one that keeps them open.
        for stream in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: change only this isolated fixture's standard handles.
            assert_ne!(
                unsafe { SetHandleInformation(GetStdHandle(stream), HANDLE_FLAG_INHERIT, 0) },
                0
            );
        }
    }
    let root = PathBuf::from(std::env::var_os("PSEUDOLIFE_CLIENT_FIXTURE").unwrap());
    let mut helper = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "cli::update::clients::tests::client_helper_child",
            "--ignored",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !root.join("heartbeat").exists() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    if std::env::var("PSEUDOLIFE_CLIENT_MODE").unwrap() == "complete" {
        std::process::exit(23);
    }
    let _ = helper.wait();
}

#[test]
#[ignore = "subprocess fixture"]
fn client_helper_child() {
    let root = PathBuf::from(std::env::var_os("PSEUDOLIFE_CLIENT_FIXTURE").unwrap());
    #[cfg(unix)]
    let _signals = super::super::signals::Guard::new().unwrap();
    // Keep this handle alive until after the heartbeat closes. The parent
    // waits on lock release rather than guessing when a killed helper exited.
    let active = fs::OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(root.join("helper.lock"))
        .unwrap();
    active.try_lock().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    use std::io::Write;
    let mut heartbeat = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("heartbeat"))
        .unwrap();
    #[cfg(unix)]
    let mut recorded_signal = false;
    while std::time::Instant::now() < deadline && root.exists() && !root.join("stop").exists() {
        #[cfg(unix)]
        if !recorded_signal && super::super::signals::received() != 0 {
            fs::write(
                root.join("signal"),
                super::super::signals::received().to_string(),
            )
            .unwrap();
            recorded_signal = true;
            if std::env::var("PSEUDOLIFE_CLIENT_MODE").unwrap() == "cooperative" {
                std::process::exit(0);
            }
        }
        heartbeat.write_all(b"x").unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
}
#[cfg(unix)]
#[test]
fn native_client_suspend_preserves_command_budget() {
    super::super::tests::assert_suspend_preserves_budget(
        "cli::update::clients::tests::native_client_suspend_driver",
    );
}

#[cfg(unix)]
#[test]
#[ignore = "subprocess fixture"]
fn native_client_suspend_driver() {
    use super::command::{NativeRunner, Runner};
    let root = std::env::var("UPDATE_SUSPEND_ROOT").unwrap();
    let result = NativeRunner.run(
        &std::env::current_exe().unwrap(),
        &[
            "--exact",
            "cli::update::tests::native_update_suspend_command",
            "--ignored",
        ],
        None,
        std::time::Duration::from_secs(5),
        &[("UPDATE_SUSPEND_ROOT", &root)],
    );
    assert_eq!(result.code, 0, "resumed client command timed out");
}

#[test]
fn marketplace_migration_without_claude_says_no_cli() {
    // The installers map this state (they run the step only for a Claude client).
    let report = plugin::marketplace_with_cli(None);
    assert_eq!(report["state"], "no-cli");
    assert_eq!(report["detail"], "the claude CLI is not on PATH");
}

/// A store the retired tunnel command left is one pointer at its cleanup,
/// which the ladder never counts as a failure; nothing in it is read.
#[test]
fn a_leftover_tunnel_store_is_a_retired_pointer_that_passes_the_ladder() {
    let fixture = Fixture::new();
    assert!(retired_tunnel(&fixture.path).is_none());
    let root = fixture.path.join(".pseudolife-mcp/tunnel");
    fs::create_dir_all(&root).unwrap();
    assert!(retired_tunnel(&fixture.path).is_none(), "an empty store");
    fs::write(root.join("dot.process.json"), b"{not json").unwrap();
    let step = retired_tunnel(&fixture.path).unwrap();
    assert_eq!(step["state"], "retired");
    assert!(
        step["detail"]
            .as_str()
            .unwrap()
            .ends_with("run pseudolife-mcp tunnel to see how to remove that setup"),
        "{step}"
    );
    assert!(ladder_ok(
        &json!({"shim": {"state": "current"}, "tunnel": step})
    ));
}

// -- the Codex marketplace pin (#2290) ---------------------------------------

/// A Codex home whose user configuration names the PseudoLife plugin and an
/// unpinned PseudoLife marketplace, with an installed plugin copy whose
/// scripts say `body`.
fn pinnable(f: &Fixture, body: &str) -> PathBuf {
    let home = f.path.join("codex");
    f.hooks(
        &home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks"),
        body,
    );
    fs::write(
        home.join("config.toml"),
        "[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n\n[marketplaces.pseudolife-mcp]\nsource_type = \"git\"\nsource = \"https://github.com/Pseudogiant-xr/Pseudolife-MCP.git\"\n",
    )
    .unwrap();
    home
}

/// A Claude Code plugin root whose installed PseudoLife plugin holds the
/// hooks in `released`, as after the update's plugin step: where a release
/// update finds the daemon's scripts to compare Codex's copy with.
fn claude_plugins(f: &Fixture, released: &Path) -> PathBuf {
    let root = f.path.join("claude-plugins");
    let install = f.path.join("claude-plugin-copy");
    copy_tree(released, &install.join("hooks"));
    f.write(
        &root.join("installed_plugins.json"),
        &json!({"plugins":{(plugin::PLUGIN):[{"version":"0.29.0","installPath":install,"scope":"user"}]}}),
    );
    root
}

fn copy_tree(from: &Path, to: &Path) {
    crate::board::state::private_dir(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
}

/// Some Codex CLI the update can find, so a refresh would reach git.
fn some_codex(home: &Path) {
    let bin = home.join("packages/standalone/current/bin");
    crate::board::state::private_dir(&bin).unwrap();
    fs::write(
        bin.join(if cfg!(windows) { "codex.exe" } else { "codex" }),
        b"",
    )
    .unwrap();
}

fn never_spawns() -> Fake<impl Fn(&[&str], Option<&Path>) -> Output> {
    Fake::new(|args: &[&str], _: Option<&Path>| panic!("unexpected spawn: {args:?}"))
}

fn installed_release() -> Value {
    json!({"state": "installed:0.29.0"})
}

#[test]
fn the_codex_step_pins_to_the_release_the_shim_step_reported() {
    for (state, release) in [
        ("installed:0.29.0", Some("0.29.0")),
        ("current:0.30.1", Some("0.30.1")),
        ("current:v0.30.1", Some("0.30.1")),
        ("failed", None),
        ("not-registered", None),
    ] {
        assert_eq!(
            codex::shim_release(&json!({"state": state})).as_deref(),
            release,
            "{state}"
        );
    }
    assert_eq!(codex::shim_release(&Value::Null), None);
}

/// R2: the pin moves Codex's copy to the release even when the release
/// changed a hook definition, and the step then reports the approval Codex
/// needs. The old refusal ("the marketplace changes the approved hook
/// definition; automatic refresh skipped") is never reached, and neither git
/// nor the Codex CLI runs.
#[test]
fn a_release_update_moves_the_copy_even_when_a_definition_changed() {
    let f = Fixture::new();
    let home = pinnable(&f, "old\n");
    some_codex(&home);
    let released = f.path.join("released");
    f.hooks(&released, "new\n");
    f.write(&released.join("hooks.json"), &json!({"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"changed","timeout":3}]}]}}));
    let plugins = claude_plugins(&f, &released);
    let daemon = codex::digest(&released, codex::SCRIPTS).unwrap();
    let installed = home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks");
    let pin = |home: &Path, version: &str| {
        assert_eq!(version, "0.29.0");
        assert!(home.join("config.toml").is_file());
        // What Codex's refresh does: the release's copy replaces the old one.
        copy_tree(&released, &installed);
        json!({"state": "pinned", "ref": "v0.29.0", "detail": "pinned to v0.29.0"})
    };
    let report = codex::step_with(
        &home,
        None,
        Some(&daemon),
        &installed_release(),
        &plugins,
        &never_spawns(),
        &pin,
    );
    assert_eq!(report["marketplace"]["state"], "pinned");
    assert_eq!(report["state"], "needs-approval", "{report}");
    assert!(
        !report["detail"]
            .as_str()
            .unwrap()
            .contains("automatic refresh skipped")
    );
    let text = codex_reapproval_text(Some(&report));
    assert!(text.contains("\n  1. In Codex run /hooks"), "{text}");
    assert!(!text.contains("marketplace upgrade"), "{text}");
    assert!(!text.contains("plugin manager"), "{text}");
}

/// A failed pin put the old ref back; the step must not then run Codex's
/// CLI upgrade, which would follow that ref, the default branch included.
/// Here only the scripts are behind, so before the pin existed the check
/// went straight to that upgrade (a git clone of the marketplace first).
#[test]
fn a_failed_pin_never_falls_back_to_codexs_branch_upgrade() {
    let f = Fixture::new();
    let home = pinnable(&f, "old\n");
    some_codex(&home);
    let released = f.path.join("released");
    f.hooks(&released, "new\n");
    let plugins = claude_plugins(&f, &released);
    let daemon = codex::digest(&released, codex::SCRIPTS).unwrap();
    let pin =
        |_: &Path, _: &str| json!({"state": "failed", "detail": "the previous ref was put back"});
    let report = codex::step_with(
        &home,
        None,
        Some(&daemon),
        &installed_release(),
        &plugins,
        &never_spawns(),
        &pin,
    );
    assert_eq!(report["marketplace"]["state"], "failed");
    assert_eq!(report["state"], "behind", "{report}");
    let detail = report["detail"].as_str().unwrap();
    assert!(
        detail.contains("rerun the clients' update (pseudolife-mcp update --clients-only)"),
        "{detail}"
    );
    assert!(!detail.contains("marketplace upgrade"), "{detail}");
    assert!(
        ladder_ok(&json!({"codex": report})),
        "a failed pin never fails the update"
    );

    // A changed definition (stale) and a missing copy (plugin-managed) after
    // a failed pin name the pin again, never Codex's marketplace refresh.
    f.write(
        &home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks/hooks.json"),
        &json!({"hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":"changed","timeout":3}]}]}}),
    );
    let step = || {
        codex::step_with(
            &home,
            None,
            Some(&daemon),
            &installed_release(),
            &plugins,
            &never_spawns(),
            &pin,
        )
    };
    let report = step();
    assert_eq!(report["state"], "stale", "{report}");
    let detail = report["detail"].as_str().unwrap();
    assert!(
        detail.contains("rerun the clients' update (pseudolife-mcp update --clients-only)"),
        "{detail}"
    );
    assert!(!detail.contains("plugin manager"), "{detail}");
    let text = codex_reapproval_text(Some(&report));
    assert!(
        text.contains("\n  1. Rerun the clients' update (pseudolife-mcp update --clients-only)"),
        "{text}"
    );
    assert!(!text.contains("marketplace upgrade"), "{text}");
    fs::remove_dir_all(home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks"))
        .unwrap();
    let report = step();
    assert_eq!(report["state"], "plugin-managed", "{report}");
    let detail = report["detail"].as_str().unwrap();
    assert!(
        detail.contains("rerun the clients' update (pseudolife-mcp update --clients-only)"),
        "{detail}"
    );
    assert!(detail.contains("codex plugin add"), "{detail}");
    assert!(!detail.contains("plugin manager"), "{detail}");
}

/// The printed steps name the refresh that fits the pin's outcome: none when
/// the copy is the release, the update again after a failed pin, and Codex's
/// own refresh for a marketplace left as the user set it or never pinned.
#[test]
fn the_printed_steps_follow_the_pin_outcome() {
    let steps = |marketplace: Option<&str>| {
        let mut report = json!({"state": "needs-approval", "source": "plugin",
                                "changed_files": ["hooks/session-start.sh"], "detail": "x"});
        if let Some(state) = marketplace {
            report["marketplace"] = json!({"state": state, "detail": "y"});
        }
        codex_reapproval_text(Some(&report))
    };
    for at_release in ["pinned", "current"] {
        let text = steps(Some(at_release));
        assert!(
            text.contains("\n  1. In Codex run /hooks"),
            "{at_release}: {text}"
        );
        assert!(text.contains("\n  2. Verify"), "{at_release}: {text}");
        assert!(
            !text.contains("marketplace upgrade"),
            "{at_release}: {text}"
        );
        assert!(!text.contains("plugin manager"), "{at_release}: {text}");
    }
    let text = steps(Some("failed"));
    assert!(
        text.contains("\n  1. Rerun the clients' update (pseudolife-mcp update --clients-only)"),
        "{text}"
    );
    assert!(text.contains("\n  2. In Codex run /hooks"), "{text}");
    assert!(!text.contains("marketplace upgrade"), "{text}");
    for followed in [Some("left"), Some("absent"), None] {
        let text = steps(followed);
        assert!(
            text.contains("\n  1. Update the plugin in Codex's plugin manager, or run codex plugin marketplace upgrade pseudolife-mcp."),
            "{followed:?}: {text}"
        );
        assert!(text.contains("\n  3. Verify"), "{followed:?}: {text}");
    }
}

/// A marketplace the pin left as the user set it keeps the guarded upgrade,
/// which reads the branch's definition (a git clone) before anything moves.
#[test]
fn a_marketplace_left_alone_keeps_the_guarded_upgrade() {
    let f = Fixture::new();
    let home = pinnable(&f, "old\n");
    some_codex(&home);
    let released = f.path.join("released");
    f.hooks(&released, "new\n");
    let plugins = claude_plugins(&f, &released);
    let daemon = codex::digest(&released, codex::SCRIPTS).unwrap();
    let runner = Fake::new(|_: &[&str], _: Option<&Path>| output(1, "fixture: no network"));
    let pin =
        |_: &Path, _: &str| json!({"state": "left", "detail": "it follows main, which you chose"});
    let report = codex::step_with(
        &home,
        None,
        Some(&daemon),
        &installed_release(),
        &plugins,
        &runner,
        &pin,
    );
    assert_eq!(report["marketplace"]["state"], "left");
    assert_eq!(report["state"], "behind", "{report}");
    assert!(
        runner
            .calls
            .borrow()
            .iter()
            .any(|c| c.first().map(String::as_str) == Some("clone")),
        "{:?}",
        runner.calls.borrow()
    );
}

/// Only a marketplace left alone, or none, keeps the guarded upgrade; one
/// the pin moved, verified or put back does not.
#[test]
fn only_a_marketplace_left_alone_keeps_the_guarded_upgrade() {
    for (pinned, refresh) in [
        (None, true),
        (Some(json!({"state": "left"})), true),
        (Some(json!({"state": "absent"})), true),
        (Some(json!({"state": "pinned"})), false),
        (Some(json!({"state": "current"})), false),
        (Some(json!({"state": "failed"})), false),
    ] {
        assert_eq!(
            codex::refreshes_after(pinned.as_ref()),
            refresh,
            "{pinned:?}"
        );
    }
}

/// The pin is never tried in checkout mode, over manual hook copies, or
/// without the plugin and marketplace in the user's configuration; without
/// a release from the shim step it says so; and Codex is not started when
/// the files decide (a pinned host with the release installed, a branch the
/// user chose).
#[test]
fn the_pin_runs_only_where_it_has_a_release_marketplace_to_move() {
    let f = Fixture::new();
    let home = pinnable(&f, "same\n");
    let plugins = f.path.join("no-claude-plugins");
    let daemon = codex::digest(
        &home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks"),
        codex::SCRIPTS,
    )
    .unwrap();
    let refuses = |_: &Path, _: &str| -> Value { panic!("the pin must not run") };
    let step = |shim: &Value| {
        codex::step_with(
            &home,
            None,
            Some(&daemon),
            shim,
            &plugins,
            &never_spawns(),
            &refuses,
        )
    };
    let repo = f.path.join("repo");
    f.hooks(&repo.join("plugin/hooks"), "same\n");
    let report = codex::step_with(
        &home,
        Some(&repo),
        Some(&daemon),
        &installed_release(),
        &plugins,
        &never_spawns(),
        &refuses,
    );
    assert!(
        report.get("marketplace").is_none(),
        "checkout mode: {report}"
    );
    let report = step(&json!({"state": "not-registered"}));
    assert_eq!(report["marketplace"]["state"], "left", "{report}");
    assert!(
        report["marketplace"]["detail"]
            .as_str()
            .unwrap()
            .contains("no installed release (not-registered)")
    );

    let config = home.join("config.toml");
    let text = fs::read_to_string(&config).unwrap();
    crate::setup::codex::marketplace::fake_install(&home, Some("v0.29.0"), "0.29.0");
    fs::write(
        &config,
        text.replace(".git\"\n", ".git\"\nref = \"v0.29.0\"\n"),
    )
    .unwrap();
    assert_eq!(
        step(&installed_release())["marketplace"]["state"],
        "current"
    );
    fs::write(
        &config,
        text.replace(".git\"\n", ".git\"\nref = \"main\"\n"),
    )
    .unwrap();
    let report = step(&installed_release());
    assert_eq!(report["marketplace"]["state"], "left", "{report}");
    assert!(
        report["marketplace"]["detail"]
            .as_str()
            .unwrap()
            .contains("follows main, which you chose")
    );
    fs::write(
        &config,
        "[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n",
    )
    .unwrap();
    assert!(step(&installed_release()).get("marketplace").is_none());
    fs::write(&config, &text).unwrap();
    crate::board::state::private_dir(&home.join("pseudolife/hooks")).unwrap();
    let report = codex::step_with(
        &home,
        None,
        Some(&daemon),
        &installed_release(),
        &plugins,
        &Fake::new(|_: &[&str], _: Option<&Path>| output(1, "")),
        &refuses,
    );
    assert!(
        report.get("marketplace").is_none(),
        "manual hooks: {report}"
    );
}

/// The hook re-approval runs in place of the pin: its checks before the
/// pin, its write after it, both before the hook check, whose report then
/// carries its outcome; it gets the pin's own decision from the files.
#[test]
fn the_reapproval_wraps_the_pin_and_comes_before_the_hook_check() {
    let f = Fixture::new();
    let home = pinnable(&f, "same\n");
    let plugins = f.path.join("no-claude-plugins");
    let daemon = codex::digest(
        &home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks"),
        codex::SCRIPTS,
    )
    .unwrap();
    let log = RefCell::new(Vec::<String>::new());
    let pin = |_: &Path, version: &str| {
        log.borrow_mut().push(format!("pin {version}"));
        json!({"state": "pinned", "ref": "v0.29.0", "detail": "pinned"})
    };
    let around =
        |home: &Path, version: &str, settled: Option<Value>, pin: &dyn Fn(&Path, &str) -> Value| {
            assert!(settled.is_none(), "an unpinned marketplace is not settled");
            log.borrow_mut().push("before".into());
            let pinned = pin(home, version);
            log.borrow_mut().push("after".into());
            (
                pinned,
                Some(json!({"state": "reapproved", "detail": "re-approved 2 handlers"})),
            )
        };
    let report = codex::step_around(
        &home,
        None,
        Some(&daemon),
        &installed_release(),
        &plugins,
        &never_spawns(),
        &pin,
        &around,
    );
    assert_eq!(*log.borrow(), ["before", "pin 0.29.0", "after"]);
    assert_eq!(report["marketplace"]["state"], "pinned");
    assert_eq!(report["reapproval"]["state"], "reapproved", "{report}");
    assert!(report.get("state").is_some(), "the hook check still ran");
}

/// Wherever the pin does not run (checkout mode, no release from the shim
/// step, manual hook copies), the re-approval does not either.
#[test]
fn the_reapproval_runs_only_where_the_pin_does() {
    let f = Fixture::new();
    let home = pinnable(&f, "same\n");
    let plugins = f.path.join("no-claude-plugins");
    let daemon = codex::digest(
        &home.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks"),
        codex::SCRIPTS,
    )
    .unwrap();
    let refuses = |_: &Path, _: &str| -> Value { panic!("the pin must not run") };
    let never = |_: &Path,
                 _: &str,
                 _: Option<Value>,
                 _: &dyn Fn(&Path, &str) -> Value|
     -> (Value, Option<Value>) { panic!("the re-approval must not run") };
    let repo = f.path.join("repo");
    f.hooks(&repo.join("plugin/hooks"), "same\n");
    for (repo, shim) in [
        (Some(repo.as_path()), installed_release()),
        (None, json!({"state": "not-registered"})),
    ] {
        let report = codex::step_around(
            &home,
            repo,
            Some(&daemon),
            &shim,
            &plugins,
            &never_spawns(),
            &refuses,
            &never,
        );
        assert!(report.get("reapproval").is_none(), "{report}");
    }
}

/// Without a recorded yes, or for a marketplace the user set to a branch or
/// fork, the real re-approval starts no Codex and fetches nothing; the pin
/// still runs as before.
#[test]
fn without_a_yes_the_reapproval_starts_nothing() {
    use crate::setup::codex::reapproval::{NO_CONSENT, OFF};
    use crate::setup::codex_hook_consent::{self as consent, Consent};
    let f = Fixture::new();
    let home = pinnable(&f, "same\n");
    // No Codex CLI under this home either: reaching for one would refuse
    // with "not found", which these cases must never print.
    let pinned = RefCell::new(0);
    let pin = |_: &Path, _: &str| {
        *pinned.borrow_mut() += 1;
        json!({"state": "pinned", "ref": "v0.29.0"})
    };
    let (pin_report, again) = codex::reapprove_around_pin(&home, "0.29.0", None, &pin, &|| {
        panic!("unexpected question")
    });
    assert_eq!(pin_report["state"], "pinned");
    assert_eq!(again.unwrap()["state"], NO_CONSENT);
    consent::write(&home, Consent::No).unwrap();
    let (_, again) = codex::reapprove_around_pin(&home, "0.29.0", None, &pin, &|| {
        panic!("unexpected question")
    });
    assert_eq!(again.unwrap()["state"], OFF);
    assert_eq!(*pinned.borrow(), 2);
    // A marketplace the pin leaves alone: no re-approval report at all, even
    // with a yes recorded.
    consent::write(&home, Consent::Yes).unwrap();
    let left = json!({"state": "left", "detail": "it follows main, which you chose"});
    let (pin_report, again) =
        codex::reapprove_around_pin(&home, "0.29.0", Some(left.clone()), &pin, &|| {
            panic!("unexpected question")
        });
    assert_eq!(pin_report, left);
    assert!(again.is_none());
    assert_eq!(*pinned.borrow(), 2, "a settled outcome is not pinned again");
}

/// Stands in for the user's Codex in [`codex::reapprove_with`]: `before`
/// always has a run ready, and every start is logged.
struct Sessions {
    log: RefCell<Vec<&'static str>>,
}

impl codex::ReapprovalCodex for Sessions {
    fn found(&self) -> bool {
        true
    }
    fn before(
        &self,
        _: &Path,
        scratch: &Path,
        version: &str,
        _: bool,
    ) -> crate::setup::codex::reapproval::Before {
        use crate::setup::codex::reapproval::{Before, Prepared};
        self.log.borrow_mut().push("plugins-off Codex");
        Before::Ready(Prepared::stand_in(version, scratch))
    }
    fn after(
        &self,
        _: &Path,
        _: &Path,
        _: crate::setup::codex::reapproval::Prepared,
        _: &Value,
    ) -> Value {
        self.log.borrow_mut().push("plugins-on Codex");
        json!({"state": "reapproved"})
    }
}

/// The second Codex, the one with plugins on, starts only when the pin
/// left the marketplace on this release's tag: a marketplace left as the
/// user set it, absent, a failed pin or another tag start none.
#[test]
fn the_second_codex_starts_only_when_the_pin_left_something_to_approve() {
    use crate::setup::codex::reapproval::{NOT_PINNED, REFUSED};
    use crate::setup::codex_hook_consent::{self as consent, Consent};
    let f = Fixture::new();
    let home = pinnable(&f, "same\n");
    consent::write(&home, Consent::Yes).unwrap();
    for (outcome, state, second) in [
        (json!({"state": "left", "detail": "x"}), NOT_PINNED, false),
        (json!({"state": "absent", "detail": "x"}), NOT_PINNED, false),
        (json!({"state": "failed", "detail": "x"}), REFUSED, false),
        (json!({"state": "pinned", "ref": "v0.28.1"}), REFUSED, false),
        (
            json!({"state": "pinned", "ref": "v0.29.0"}),
            "reapproved",
            true,
        ),
        (
            json!({"state": "current", "ref": "v0.29.0"}),
            "reapproved",
            true,
        ),
    ] {
        let sessions = Sessions {
            log: RefCell::new(Vec::new()),
        };
        let pin = |_: &Path, _: &str| outcome.clone();
        let (pinned, again) = codex::reapprove_with(&home, "0.29.0", None, &pin, &sessions);
        assert_eq!(pinned, outcome);
        assert_eq!(again.unwrap()["state"], state, "{outcome}");
        let mut expected = vec!["plugins-off Codex"];
        if second {
            expected.push("plugins-on Codex");
        }
        assert_eq!(*sessions.log.borrow(), expected, "{outcome}");
    }
}

/// Stands in for the user's Codex when the re-approval ends before the
/// pin: not found at all, or found with `before` already done.
struct EndsBeforePin {
    found: bool,
}

impl codex::ReapprovalCodex for EndsBeforePin {
    fn found(&self) -> bool {
        self.found
    }
    fn before(
        &self,
        _: &Path,
        _: &Path,
        _: &str,
        _: bool,
    ) -> crate::setup::codex::reapproval::Before {
        use crate::setup::codex::reapproval::{Before, NOTHING_APPROVED, report};
        Before::Done(report(
            NOTHING_APPROVED,
            "none approved; later updates then carry the approval",
        ))
    }
    fn after(
        &self,
        _: &Path,
        _: &Path,
        _: crate::setup::codex::reapproval::Prepared,
        _: &Value,
    ) -> Value {
        unreachable!("no Codex starts after a report made before the pin")
    }
}

/// A report made before the pin (nothing to carry, Codex not found) stands
/// only when the pin then followed the release or failed: when the pin left
/// the marketplace as the user set it, or found none, the run is quiet and
/// its retry entry goes, since no update approves anything while that
/// marketplace is not pinned.
#[test]
fn a_report_made_before_the_pin_gives_way_to_a_pin_that_left_the_marketplace() {
    use crate::setup::codex::reapproval::{NOT_PINNED, NOTHING_APPROVED, REFUSED};
    use crate::setup::codex_hook_consent::{self as consent, Consent, Pending};
    let f = Fixture::new();
    let home = pinnable(&f, "same\n");
    consent::write(&home, Consent::Yes).unwrap();
    for found in [true, false] {
        let before = if found { NOTHING_APPROVED } else { REFUSED };
        for (outcome, state, entry_kept) in [
            (json!({"state": "left", "detail": "x"}), NOT_PINNED, false),
            (json!({"state": "absent", "detail": "x"}), NOT_PINNED, false),
            (json!({"state": "failed", "detail": "x"}), before, true),
            (json!({"state": "pinned", "ref": "v0.29.0"}), before, true),
        ] {
            let entry = consent::write_pending(
                &home,
                &Pending {
                    release: "0.29.0".into(),
                    old_bundle: format!("sha256:{}", "a".repeat(64)),
                    keys: vec![("k".into(), format!("sha256:{}", "b".repeat(64)))],
                },
            )
            .unwrap();
            let pin = |_: &Path, _: &str| outcome.clone();
            let (pinned, again) =
                codex::reapprove_with(&home, "0.29.0", None, &pin, &EndsBeforePin { found });
            assert_eq!(pinned, outcome);
            assert_eq!(again.unwrap()["state"], state, "found {found}, {outcome}");
            assert_eq!(entry.exists(), entry_kept, "found {found}, {outcome}");
        }
    }
}

/// Against a real Codex (0.164.0 or later) in a throwaway home: the plugin
/// installed from release 0.28.1 with its handlers approved as a yes at
/// install approves them, then the update's re-approval around the real pin
/// to 0.29.0 (whose hooks.json is unchanged and whose other files differ),
/// then a quiet rerun. Nothing is staged: the update's own pin moves the
/// copy. Run explicitly, with `HOME` a throwaway folder too:
/// `PSEUDOLIFE_TEST_REAL_CODEX=1 PSEUDOLIFE_CODEX_BIN=<codex> cargo test -p
/// pseudolife-stdio --lib -- --ignored a_real_codex`. Needs GitHub.
#[test]
#[ignore = "needs a real Codex CLI, GitHub and a throwaway HOME; run explicitly"]
fn a_real_codex_reapproves_the_hooks_a_release_update_moved() {
    use crate::setup::codex::reapproval::{self, CURRENT, REAPPROVED};
    use crate::setup::codex::{Client, Edit, Rpc, WritePlan, marketplace};
    use crate::setup::codex_hook_consent::{self as consent, Consent, PLUGIN};
    use crate::setup::codex_hook_trust::{bundle_hash, split_current_hash};
    assert_eq!(
        std::env::var("PSEUDOLIFE_TEST_REAL_CODEX").as_deref(),
        Ok("1"),
        "set PSEUDOLIFE_TEST_REAL_CODEX=1, with HOME a throwaway folder"
    );
    let codex_bin = PathBuf::from(std::env::var("PSEUDOLIFE_CODEX_BIN").unwrap());
    let f = Fixture::new();
    let home = f.path.join("codex-home");
    std::fs::create_dir_all(&home).unwrap();
    let cli = |args: &[&str]| {
        let out = std::process::Command::new(&codex_bin)
            .args(args)
            .env("CODEX_HOME", &home)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "codex {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    cli(&[
        "plugin",
        "marketplace",
        "add",
        "Pseudogiant-xr/Pseudolife-MCP",
        "--ref",
        "v0.28.1",
    ]);
    cli(&["plugin", "add", "pseudolife-memory@pseudolife-mcp"]);
    let installed = reapproval::installed_root(&home);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let list = |label: &str| -> Vec<Value> {
        runtime.block_on(async {
            let mut client = Client::open(&codex_bin, &home, &home).await.unwrap();
            let listed = client
                .rpc("hooks/list", json!({"cwds": [&home]}))
                .await
                .unwrap();
            client.close().await;
            let ours: Vec<Value> = listed["data"][0]["hooks"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|h| {
                    h["key"]
                        .as_str()
                        .unwrap()
                        .starts_with(&format!("{PLUGIN}:"))
                })
                .cloned()
                .collect();
            println!("{label}: {}", serde_json::to_string_pretty(&ours).unwrap());
            ours
        })
    };
    // A yes at install: each handler approved at the hashes Codex reports.
    let before = list("hooks/list after installing 0.28.1");
    assert!(!before.is_empty());
    let old_bundle = bundle_hash(&installed).unwrap();
    let mut edits = Vec::new();
    for hook in &before {
        let current = hook["currentHash"].as_str().unwrap();
        let (declaration, content) = split_current_hash(current).unwrap();
        assert_eq!(
            content,
            Some(old_bundle.as_str()),
            "Codex's hash is our bundle_hash"
        );
        let key = hook["key"].as_str().unwrap();
        edits.push(Edit::new(
            &["hooks", "state", key, "trusted_hash"],
            json!(declaration),
        ));
        edits.push(Edit::new(
            &["hooks", "state", key, "trusted_content_hash"],
            json!(old_bundle),
        ));
    }
    runtime.block_on(async {
        let mut client = Client::open(&codex_bin, &home, &home).await.unwrap();
        let read = client
            .rpc("config/read", json!({"includeLayers": true, "cwd": &home}))
            .await
            .unwrap();
        WritePlan::new(&read, &home, edits)
            .unwrap()
            .apply(&mut client, &home)
            .await
            .unwrap();
        client.close().await;
    });
    let approved = list("hooks/list after approving");
    assert!(approved.iter().all(|h| h["trustStatus"] == "trusted"));
    assert_eq!(consent::read(&home), consent::Recorded::Absent);

    // The update's own pin, nothing staged: it must move the copy itself.
    let pin = |home: &Path, version: &str| codex::pin_in_codex(home, version);
    let settled = marketplace::settled(&home, "0.29.0");
    let (pinned, again) = codex::reapprove_around_pin(&home, "0.29.0", settled, &pin, &|| {
        Some(codex::Choice::Answer(Consent::Yes))
    });
    println!("pin: {pinned}\nre-approval: {}", again.as_ref().unwrap());
    let again = again.unwrap();
    assert_eq!(pinned["state"], marketplace::PINNED, "{pinned}");
    assert_eq!(pinned["ref"], "v0.29.0", "{pinned}");
    assert_eq!(again["state"], REAPPROVED, "{again}");
    assert_eq!(again["count"], json!(before.len()), "{again}");
    let release: Value =
        serde_json::from_slice(&std::fs::read(installed.join("release.json")).unwrap()).unwrap();
    assert_eq!(release["version"], "0.29.0");
    let new_bundle = bundle_hash(&installed).unwrap();
    assert_ne!(new_bundle, old_bundle);
    let after = list("hooks/list after the update");
    for hook in &after {
        assert_eq!(hook["trustStatus"], "trusted", "{hook}");
        let (_, content) = split_current_hash(hook["currentHash"].as_str().unwrap()).unwrap();
        assert_eq!(content, Some(new_bundle.as_str()));
    }
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    println!("config.toml after the update:\n{config}");

    let settled = marketplace::settled(&home, "0.29.0");
    assert!(settled.is_some(), "the copy follows 0.29.0 now");
    let (_, rerun) = codex::reapprove_around_pin(&home, "0.29.0", settled, &pin, &|| {
        panic!("unexpected question")
    });
    let rerun = rerun.unwrap();
    println!("rerun: {rerun}");
    assert_eq!(rerun["state"], CURRENT, "{rerun}");
}

/// The release clone: the tag only, shallow, `plugin/` alone checked out,
/// never prompting; a failed step is the reason, not a panic.
#[test]
fn the_release_fetch_clones_only_the_tags_plugin_folder() {
    let runner = Fake::new(|_: &[&str], _: Option<&Path>| output(0, ""));
    let dest = Path::new("scratch-dest");
    codex::fetch_release(
        &runner,
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "v0.30.0",
        dest,
    )
    .unwrap();
    let calls = runner.calls.borrow();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let clone = &calls[0];
    assert_eq!(clone[0], "clone");
    let at = |flag: &str| clone.iter().position(|a| a == flag);
    assert_eq!(clone[at("--branch").unwrap() + 1], "v0.30.0");
    for flag in [
        "--depth",
        "--sparse",
        "--no-tags",
        "--filter=blob:none",
        "--",
    ] {
        assert!(at(flag).is_some(), "{flag}: {clone:?}");
    }
    assert_eq!(clone[clone.len() - 1], "scratch-dest");
    assert_eq!(
        calls[1],
        ["-C", "scratch-dest", "sparse-checkout", "set", "plugin"]
    );
    let failing = Fake::new(|_: &[&str], _: Option<&Path>| output(128, "fatal"));
    let error =
        codex::fetch_release(&failing, "https://x.invalid/r.git", "v0.30.0", dest).unwrap_err();
    assert!(error.contains("git clone exited with 128"), "{error}");
    assert_eq!(failing.calls.borrow().len(), 1);
}

/// A refused-hooks notice on a host with no answer recorded names both
/// ways to say yes and what yes means; with any other outcome it does not.
#[test]
fn the_refused_hooks_notice_says_how_to_say_yes_only_without_an_answer() {
    use crate::setup::codex::reapproval::HOW_TO_SAY_YES;
    let mut report = json!({"state": "needs-approval", "source": "plugin", "changed_files": []});
    assert!(!codex_reapproval_text(Some(&report)).contains(HOW_TO_SAY_YES));
    for (state, says) in [
        ("no-consent", true),
        ("off", false),
        ("refused", false),
        ("nothing-approved", false),
    ] {
        report["reapproval"] = json!({"state": state, "detail": "x"});
        let text = codex_reapproval_text(Some(&report));
        assert!(text.contains("/hooks"), "{state}");
        assert_eq!(text.contains(HOW_TO_SAY_YES), says, "{state}");
    }
    // Hooks that run need no notice, answer or not.
    let current = json!({"state": "current", "reapproval": {"state": "no-consent"}});
    assert!(codex_reapproval_text(Some(&current)).is_empty());
}

fn prior_approval(home: &Path) {
    use crate::setup::codex::reapproval::installed_root;
    use crate::setup::codex_hook_trust::bundle_hash;
    let file = home.join("config.toml");
    let config = fs::read_to_string(&file).unwrap();
    let hash = bundle_hash(&installed_root(home)).unwrap();
    fs::write(file, format!("{config}\n[hooks.state.\"pseudolife-memory@pseudolife-mcp:hooks/hooks.json:session_end:0:0\"]\ntrusted_hash = \"sha256:{}\"\ntrusted_content_hash = \"{hash}\"\n", "a".repeat(64))).unwrap();
}

#[test]
fn first_upgrade_without_input_preserves_the_approved_copy() {
    let f = Fixture::new();
    let home = pinnable(&f, "old\n");
    prior_approval(&home);
    let left = json!({"state":"left","detail":"set outside your user configuration"});
    let (result, _) =
        codex::reapprove_around_pin(&home, "0.30.0", None, &|_, _| left.clone(), &|| {
            Some(codex::Choice::Ineligible)
        });
    assert_eq!(result, left);
    let runner = Fake::new(|_: &[&str], _: Option<&Path>| panic!("unexpected refresh"));
    let report = codex::step_around(
        &home,
        None,
        Some("new"),
        &json!({"state":"installed:0.30.0"}),
        &f.path,
        &runner,
        &|_, _| panic!("pin before consent"),
        &|h, v, s, p| codex::reapprove_around_pin(h, v, s, p, &|| None),
    );
    assert_eq!(report["state"], "deferred");
    assert_eq!(report["reapproval"]["reason"], "no answer recorded");
    let failed =
        codex::first_upgrade(&home, &|| Some(codex::Choice::Unavailable("check the CLI"))).unwrap();
    assert_eq!(failed["reapproval"]["reason"], "check the CLI");
    assert_eq!(
        crate::setup::codex_hook_consent::read(&home),
        crate::setup::codex_hook_consent::Recorded::Absent
    );
}

#[test]
fn first_upgrade_records_once_before_pinning_and_respects_a_concurrent_no() {
    use crate::setup::codex_hook_consent::{self as consent, Consent, Recorded};
    for answer in [Consent::Yes, Consent::No] {
        let f = Fixture::new();
        let home = pinnable(&f, "old\n");
        prior_approval(&home);
        let pin = |h: &Path, _: &str| {
            assert_eq!(consent::read(h), Recorded::Answer(answer));
            json!({"state":"pinned","ref":"v0.30.0"})
        };
        let ask = || Some(codex::Choice::Answer(answer));
        assert!(codex::first_upgrade(&home, &ask).is_none());
        assert!(codex::first_upgrade(&home, &|| panic!("asked twice")).is_none());
        let (_, report) = codex::reapprove_with(
            &home,
            "0.30.0",
            None,
            &pin,
            &Sessions {
                log: RefCell::default(),
            },
        );
        assert_eq!(
            report.unwrap()["state"],
            if answer == Consent::Yes {
                "reapproved"
            } else {
                "off"
            }
        );
    }
    let f = Fixture::new();
    let home = pinnable(&f, "old\n");
    prior_approval(&home);
    let deferred = codex::first_upgrade(&home, &|| {
        consent::write(&home, Consent::No).unwrap();
        Some(codex::Choice::Answer(Consent::Yes))
    });
    assert_eq!(deferred.unwrap()["state"], "deferred");
    assert_eq!(consent::read(&home), Recorded::Answer(Consent::No));
}

#[test]
fn first_upgrade_skips_disabled_stale_and_unrecognised_choices() {
    use crate::setup::codex_hook_consent as consent;
    for case in [
        "disabled",
        "stale",
        "unrecognised",
        "hooks-off",
        "plugin-off",
    ] {
        let f = Fixture::new();
        let home = pinnable(&f, "old\n");
        prior_approval(&home);
        let file = home.join("config.toml");
        let config = fs::read_to_string(&file).unwrap();
        match case {
            "disabled" => fs::write(file, format!("{config}enabled = false\n")).unwrap(),
            "stale" => fs::write(
                crate::setup::codex::reapproval::installed_root(&home).join("release.json"),
                "{}",
            )
            .unwrap(),
            "unrecognised" => f.write(&consent::record_path(&home), &json!({"consent":"yes"})),
            "hooks-off" => {
                fs::write(file, format!("{config}\n[features]\nhooks = false\n")).unwrap()
            }
            _ => fs::write(file, config.replace("enabled = true", "enabled = false")).unwrap(),
        }
        assert!(codex::first_upgrade(&home, &|| panic!("{case}")).is_none());
    }
}

#[test]
fn losing_the_last_eligible_handler_while_answering_saves_nothing() {
    use crate::setup::codex_hook_consent::{self as consent, Consent, Recorded};
    let f = Fixture::new();
    let home = pinnable(&f, "old\n");
    prior_approval(&home);
    let deferred = codex::first_upgrade(&home, &|| {
        let file = home.join("config.toml");
        let config = fs::read_to_string(&file).unwrap();
        fs::write(file, format!("{config}enabled = false\n")).unwrap();
        Some(codex::Choice::Answer(Consent::Yes))
    });
    assert_eq!(consent::read(&home), Recorded::Absent);
    assert_eq!(deferred.unwrap()["state"], "deferred");
}

#[test]
fn consent_needs_a_complete_answer_and_a_user_owned_pin() {
    use crate::setup::codex::marketplace::real_codex::{NEWEST, project_layer, read_with};
    use crate::setup::codex_hook_consent::Consent;
    for (line, expected) in [
        ("yes\n", Some(Consent::Yes)),
        ("Y\r\n", Some(Consent::Yes)),
        ("n\n", Some(Consent::No)),
        ("no\r\n", Some(Consent::No)),
        ("\r\n", Some(Consent::No)),
        ("", None),
        ("y", None),
        ("maybe\n", None),
    ] {
        assert_eq!(codex::parse_answer(line), expected);
    }
    let f = Fixture::new();
    let home = pinnable(&f, "old\n");
    let file = crate::setup::codex::resolved_path(&home.join("config.toml")).unwrap();
    let config: toml::Value = toml::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let user = serde_json::to_value(config).unwrap();
    let candidate = |layers: &[Value]| {
        let read = read_with(NEWEST, file.to_str().unwrap(), &user, "sha256:0", layers);
        codex::candidate_version(&read, &home, "v0.30.0")
    };
    assert!(candidate(&[]).is_some());
    let mut layer = project_layer(NEWEST, true);
    layer["config"] = json!({"features":{"plugins":false}});
    assert!(candidate(std::slice::from_ref(&layer)).is_none());
    layer["disabledReason"] = json!("untrusted");
    assert!(candidate(std::slice::from_ref(&layer)).is_some());
    layer["disabledReason"] = Value::Null;
    layer["config"] = user.clone();
    assert!(candidate(&[layer]).is_none());
}

#[test]
fn deferred_retry_matches_the_command_in_the_notice() {
    let launcher = if cfg!(windows) {
        r"C:\user's tools\client.exe"
    } else {
        "/user's tools/client"
    };
    let shim = json!({"launcher":launcher, "state":"installed:0.30.0"});
    let mut report = json!({"reason":"no answer recorded"});
    codex::finish_retry(&mut report, &shim, "https://example.com:8443/", true);
    let retry = report["retry"].as_str().unwrap();
    #[cfg(windows)]
    assert_eq!(
        retry,
        r"& 'C:\user''s tools\client.exe' 'update' '--clients-only' '--tag' '0.30.0' '--daemon-url' 'https://example.com:8443' '--allow-downgrade'"
    );
    #[cfg(unix)]
    assert_eq!(
        retry,
        r"'/user'\''s tools/client' update --clients-only --tag 0.30.0 --daemon-url https://example.com:8443 --allow-downgrade"
    );
    let detail = report["detail"].as_str().unwrap();
    assert!(detail.ends_with(retry));
    assert_eq!(detail.contains("PowerShell"), cfg!(windows));
    codex::finish_retry(&mut report, &shim, "http://127.0.0.1:8765", false);
    assert!(report["retry"].as_str().unwrap().contains("127.0.0.1:8765"));
    assert!(!report["retry"].as_str().unwrap().contains("downgrade"));
    for url in [
        "https://example.com/?private",
        "https://private@example.com",
        "https://example.com/private",
    ] {
        codex::finish_retry(&mut report, &shim, url, false);
        assert!(!report.to_string().contains("private"));
        assert!(
            report["retry"]
                .as_str()
                .unwrap()
                .contains("<your-daemon-url>")
        );
    }
}

#[test]
fn consent_needs_a_readable_policy_that_allows_plugin_hooks() {
    for (requirements, expected) in [
        (Value::Null, Some(false)),
        (json!({}), Some(false)),
        (json!({"allowManagedHooksOnly":false}), Some(false)),
        (json!({"allowManagedHooksOnly":true}), Some(true)),
        (json!({"allowManagedHooksOnly":"true"}), None),
    ] {
        assert_eq!(
            codex::managed_only(&json!({"requirements":requirements})),
            expected
        );
    }
    assert_eq!(codex::managed_only(&json!({})), None);
}
