use super::super::clients::test_home::Home;
use super::*;
use crate::setup::codex_hook_consent::{self as consent, Consent};

const CODEX_ENTRY: &str = "[mcp_servers.pseudolife-memory]\ncommand = \"x\"\n";

fn codex(home: &Home) -> Hooks {
    let env = home.env();
    codex_hooks(&env, &clients::codex_hooks(&env).unwrap())
}

fn codex_home(label: &str, config: &str) -> Home {
    let home = Home::new(label);
    home.write_raw(".codex/config.toml", config);
    home
}

fn claude_home(label: &str) -> Home {
    let home = Home::new(label);
    home.write(
        ".claude.json",
        &json!({"mcpServers": {"pseudolife-memory": {"command": "x"}}}),
    );
    home
}

#[test]
fn codex_hooks_are_missing_only_where_they_were_allowed() {
    // A skip was not always recorded, so without an answer this is a note.
    let home = codex_home("codex-missing", CODEX_ENTRY);
    assert_eq!(codex(&home), Hooks::Unrecorded);
    let root = std::path::PathBuf::from(home.path()).join(".codex");
    consent::write(&root, Consent::Yes).unwrap();
    assert_eq!(codex(&home), Hooks::Missing);
}

#[test]
fn a_codex_user_who_chose_no_hooks_is_fine() {
    let home = codex_home("codex-no", CODEX_ENTRY);
    let root = std::path::PathBuf::from(home.path()).join(".codex");
    consent::write(&root, Consent::No).unwrap();
    assert!(matches!(codex(&home), Hooks::Chosen(_)));

    // A setup without hooks is no answer, and still a choice.
    let home = codex_home("codex-skip", CODEX_ENTRY);
    let root = std::path::PathBuf::from(home.path()).join(".codex");
    consent::note_skip(&root, true).unwrap();
    assert!(matches!(codex(&home), Hooks::Chosen(_)));
    consent::write(&root, Consent::Yes).unwrap();
    assert_eq!(codex(&home), Hooks::Missing);

    let home = codex_home("codex-agents", CODEX_ENTRY);
    home.write_raw(".codex/AGENTS.md", "Search Pseudolife first.\n");
    assert!(matches!(codex(&home), Hooks::Chosen(_)));

    for key in ["hooks", "codex_hooks"] {
        let config = format!("{CODEX_ENTRY}\n[features]\n{key} = false\n");
        assert!(matches!(
            codex(&codex_home("codex-off", &config)),
            Hooks::Chosen(_)
        ));
    }
}

#[test]
fn installed_codex_hooks_whose_folder_is_gone_are_missing() {
    let home = codex_home("codex-files-gone", CODEX_ENTRY);
    let root = std::path::PathBuf::from(home.path()).join(".codex");
    let folder = root.join("pseudolife").join("hooks");
    // As the installer writes them.
    let hooks = json!({"hooks": {"SessionStart": [{"hooks": [{
        "command": format!("env PSEUDOLIFE_CODEX_HOOK=1 bash '{}' session-start.sh",
            folder.join("run.sh").display()),
        "commandWindows": format!("pwsh -NoProfile -File '{}' -Event SessionStart",
            folder.join("run.ps1").display())}]}]}});
    home.write_raw(".codex/hooks.json", &hooks.to_string());
    assert_eq!(codex(&home), Hooks::Missing);
    home.write_raw(".codex/pseudolife/hooks/run.sh", "");
    assert_eq!(codex(&home), Hooks::Present);
    std::fs::remove_dir_all(&folder).unwrap();
    // One of the user's own that still works is enough.
    let mut both = hooks.clone();
    both["hooks"]["SessionStart"][0]["hooks"]
        .as_array_mut()
        .unwrap()
        .push(json!({"command": "pseudolife-mcp briefing"}));
    home.write_raw(".codex/hooks.json", &both.to_string());
    assert_eq!(codex(&home), Hooks::Present);
    // Who said no, or switched hooks off, is told nothing is wrong.
    home.write_raw(".codex/hooks.json", &hooks.to_string());
    consent::write(&root, Consent::No).unwrap();
    assert!(matches!(codex(&home), Hooks::Chosen(_)));
}

#[test]
fn the_way_to_codex_hooks_overrides_a_saved_skip() {
    for text in [CODEX_UNRECORDED, CODEX_MISSING] {
        assert!(text.contains("--codex-hooks auto --codex-hook-trust yes"));
        assert!(text.contains("-CodexHooks auto -CodexHookTrust yes"));
    }
}

#[test]
fn codex_hooks_in_any_place_and_codex_without_pseudolife_are_no_finding() {
    let home = Home::new("codex-installed");
    home.codex();
    assert_eq!(codex(&home), Hooks::Present);

    let home = codex_home("codex-by-hand", CODEX_ENTRY);
    home.write_raw(
        ".codex/hooks.json",
        r#"{"hooks":{"SessionStart":[{"hooks":[{"command":"pseudolife-mcp briefing --hook-json"}]}]}}"#,
    );
    assert_eq!(codex(&home), Hooks::Present);

    // So do hooks of the user's own in a folder of a similar name.
    let home = codex_home("codex-own-folder", CODEX_ENTRY);
    home.write_raw(
        ".codex/hooks.json",
        r#"{"hooks":{"SessionStart":[{"hooks":[{"command":"bash /opt/pseudolife/hooks/run.sh start"}]}]}}"#,
    );
    assert_eq!(codex(&home), Hooks::Present);

    // Another program's hooks do not stand in for Pseudolife's.
    let home = codex_home("codex-other-hooks", CODEX_ENTRY);
    home.write_raw(".codex/hooks.json", r#"{"hooks":{}}"#);
    home.write_raw(".codex/AGENTS.md", "Use tabs.\n");
    assert_eq!(codex(&home), Hooks::Unrecorded);

    for config in [
        "model = \"x\"\n".to_owned(),
        format!("{CODEX_ENTRY}enabled = false\n"),
        "not toml".to_owned(),
    ] {
        assert_eq!(
            codex(&codex_home("codex-unconnected", &config)),
            Hooks::NotApplicable,
            "{config}"
        );
    }
    assert_eq!(codex(&Home::new("no-codex")), Hooks::NotApplicable);
}

#[test]
fn claude_codes_hooks_are_missing_only_where_the_plugin_was_installed() {
    let home = claude_home("claude-missing");
    assert_eq!(claude_hooks(&home.env()), Hooks::Unrecorded);
    home.write(
        ".claude/settings.json",
        &json!({"hooks": {"Stop": [{"hooks": [{"command": "say done"}]}]}}),
    );
    assert_eq!(claude_hooks(&home.env()), Hooks::Unrecorded);
    let copy = std::path::PathBuf::from(home.path()).join("plugin-copy");
    let listed = |paths: &[Value]| {
        let entries: Vec<Value> = paths.iter().map(|p| json!({"installPath": p})).collect();
        home.write(
            ".claude/plugins/installed_plugins.json",
            &json!({"version": 2, "plugins": {"pseudolife-memory@pseudolife-mcp": entries}}),
        );
        claude_hooks(&home.env())
    };
    let gone = json!(copy.to_string_lossy());
    assert_eq!(listed(std::slice::from_ref(&gone)), Hooks::Missing);
    // An entry without a folder, or one copy that is there, is an install.
    assert_eq!(listed(&[gone.clone(), Value::Null]), Hooks::Present);
    std::fs::create_dir_all(&copy).unwrap();
    assert_eq!(listed(&[gone]), Hooks::Present);
}

#[test]
fn claude_codes_plugin_or_settings_hooks_are_present() {
    let home = claude_home("claude-plugin");
    home.claude_plugin();
    assert_eq!(claude_hooks(&home.env()), Hooks::Present);

    // `--claude-plugin skip`: the installer writes the hooks to settings.
    let home = claude_home("claude-settings");
    home.write(
        ".claude/settings.json",
        &json!({"hooks": {"SessionStart": [{"hooks": [{"type": "command",
            "command": "docker exec pseudolife-mcp-daemon pseudolife-mcp briefing --hook-json"}]}]}}),
    );
    assert_eq!(claude_hooks(&home.env()), Hooks::Present);

    // A plugins folder moved elsewhere leaves only the switch.
    let home = claude_home("claude-moved-plugins");
    home.write(
        ".claude/settings.json",
        &json!({"enabledPlugins": {"pseudolife-memory@pseudolife-mcp": true}}),
    );
    assert_eq!(claude_hooks(&home.env()), Hooks::Present);
}

#[test]
fn a_claude_code_user_who_chose_no_hooks_is_fine() {
    let home = claude_home("claude-off");
    home.claude_plugin();
    home.write(
        ".claude/settings.json",
        &json!({"enabledPlugins": {"pseudolife-memory@pseudolife-mcp": false}}),
    );
    assert!(matches!(claude_hooks(&home.env()), Hooks::Chosen(_)));

    let home = claude_home("claude-no-hooks-at-all");
    home.write(".claude/settings.json", &json!({"disableAllHooks": true}));
    assert!(matches!(claude_hooks(&home.env()), Hooks::Chosen(_)));

    let home = claude_home("claude-instructions");
    home.write_raw(".claude/CLAUDE.md", "Search Pseudolife first.\n");
    assert!(matches!(claude_hooks(&home.env()), Hooks::Chosen(_)));
}

#[test]
fn a_claude_code_without_pseudolife_or_with_an_unread_file_is_no_finding() {
    assert_eq!(
        claude_hooks(&Home::new("no-claude").env()),
        Hooks::NotApplicable
    );
    let home = Home::new("claude-other-server");
    home.write(
        ".claude.json",
        &json!({"mcpServers": {"other": {}}, "projects": {"/x/pseudolife-memory": {}}}),
    );
    assert_eq!(claude_hooks(&home.env()), Hooks::NotApplicable);
    let home = claude_home("claude-bad-settings");
    home.write_raw(".claude/settings.json", "{");
    assert_ne!(claude_hooks(&home.env()), Hooks::Missing);
}

fn check(state: &str) -> Extractor {
    Extractor {
        state: state.into(),
        line: Some("the extractor refused the connection; start it".into()),
    }
}

fn said(health: Value, check: Option<&Extractor>) -> (String, Option<String>) {
    let health = health.as_object().unwrap().clone();
    let stall = super::super::dreams(Some(&health));
    let (line, broken) = dreams(&health, stall, check);
    (line.as_str().unwrap().to_owned(), broken)
}

#[test]
fn an_extractor_no_dream_can_reach_is_named_with_its_fix() {
    let (line, broken) = said(
        json!({"extractor": "configured"}),
        Some(&check("unreachable")),
    );
    assert!(line.starts_with("no extractor can be reached: "), "{line}");
    let recovery = broken.unwrap();
    assert!(
        recovery.contains("The extractor refused the connection; start it."),
        "{recovery}"
    );
    assert!(recovery.contains("rerun it on the bank's computer"));
    // A stall that stopped dreams says the same without the check.
    let stalled = json!({"extractor": "stalled", "stall": {"reason": "extractor_error",
        "line": "Pseudolife-MCP: dreams stalled."}});
    let (line, broken) = said(stalled, None);
    assert_eq!(line, "Pseudolife-MCP: dreams stalled.");
    assert!(broken.unwrap().contains("dreams stalled"));
}

#[test]
fn a_stall_whose_cause_is_gone_does_not_fail_the_report() {
    let stalled = |cause: Value| {
        json!({"extractor": "stalled", "stall": {"reason": "extractor_error", "cause": cause,
            "line": "Pseudolife-MCP: dreams stalled."}})
    };
    for cause in DISPROVED_BY_AN_ANSWER {
        let (line, broken) = said(stalled(json!(cause)), Some(&check("answers")));
        assert!(line.starts_with("the extractor answers now, "), "{line}");
        assert!(line.ends_with("dreams stalled."), "{line}");
        assert_eq!(broken, None, "{cause}");
        // A fallback that answers its check may still refuse the work.
        for state in ["fallback", "unreachable", "unclear", UNANSWERED] {
            let found = check(state);
            assert!(said(stalled(json!(cause)), Some(&found)).1.is_some());
        }
        assert!(said(stalled(json!(cause)), None).1.is_some(), "{cause}");
    }
    // A health check says nothing about these.
    for cause in [
        json!("timeout"),
        json!("bad_output"),
        json!("model_not_served"),
        json!(null),
    ] {
        let (line, broken) = said(stalled(cause.clone()), Some(&check("answers")));
        assert_eq!(line, "Pseudolife-MCP: dreams stalled.", "{cause}");
        assert!(broken.is_some(), "{cause}");
    }
}

#[test]
fn a_mode_that_leaves_no_extractor_is_named() {
    let mut found = check("none");
    let (line, broken) = said(json!({"extractor": "configured"}), Some(&found));
    // The daemon's own line names the missing setting.
    for text in [&line, &broken.unwrap()] {
        assert!(text.contains("start it"), "{text}");
    }
    // A daemon before #2503 sends none.
    found.line = None;
    let (line, broken) = said(json!({"extractor": "configured"}), Some(&found));
    assert!(line.contains("the extractor mode allows only"), "{line}");
    // The Docker files always pass the variable, which wins over the setting.
    let recovery = broken.unwrap();
    assert!(recovery.contains("Set PSEUDOLIFE_DREAM_EXTRACTOR_MODE to auto"));
    assert!(recovery.contains("recreate the daemon"));
    assert!(recovery.contains("config.yaml and restart the daemon"));
}

#[test]
fn a_serving_fallback_an_unclear_check_and_no_dreamer_leave_the_report_ok() {
    for (health, found, start) in [
        ("configured", Some(check("answers")), "no stall reported"),
        (
            "configured",
            Some(check("fallback")),
            "running on the fallback: ",
        ),
        (
            "configured",
            Some(check("unclear")),
            "no stall reported, but ",
        ),
        (
            "configured",
            Some(check(UNANSWERED)),
            "no stall reported, but the daemon did not say in time",
        ),
        // An older daemon answers no check.
        ("configured", None, "no stall reported"),
        ("disabled", None, "off - "),
        ("none", None, "off - "),
    ] {
        let (line, broken) = said(json!({"extractor": health}), found.as_ref());
        assert!(line.starts_with(start), "{health}: {line}");
        assert_eq!(broken, None, "{health}: {line}");
    }
    let warning = json!({"extractor": "configured",
        "stall": {"reason": "served_by_fallback", "line": "fallback serving"}});
    for state in ["", "fallback", "unclear", UNANSWERED] {
        let found = check(state);
        let found = (!state.is_empty()).then_some(&found);
        assert_eq!(
            said(warning.clone(), found),
            ("fallback serving".into(), None)
        );
    }
    let (line, broken) = said(warning.clone(), Some(&check("answers")));
    assert!(line.starts_with("the extractor answers now, "), "{line}");
    assert_eq!(broken, None);
    // The warning outlives the fallback: what fails now decides.
    let (line, broken) = said(warning, Some(&check("unreachable")));
    assert!(line.starts_with("no extractor can be reached: "), "{line}");
    assert!(broken.is_some());
}

#[test]
fn missing_parts_fail_the_report_and_an_earlier_recovery_stays() {
    let start = || json!({"ok": true}).as_object().unwrap().clone();
    let mut fine = start();
    finalize(&mut fine, None, None, &Hooks::Present, &Hooks::Chosen("x"));
    finalize(
        &mut fine,
        None,
        None,
        &Hooks::Unrecorded,
        &Hooks::Unrecorded,
    );
    assert_eq!(fine, start());

    let mut broken = start();
    finalize(
        &mut broken,
        None,
        Some("Dreams cannot run.".into()),
        &Hooks::NotApplicable,
        &Hooks::Missing,
    );
    assert_eq!(broken["ok"], json!(false));
    assert_eq!(broken["error"], json!("SetupIncomplete"));
    let recovery = broken["recovery"].as_str().unwrap();
    assert!(recovery.starts_with("Dreams cannot run. Codex's hooks are missing: "));
    // The note says what the approval grants, and that the user decides it.
    let note = codex_line(&Hooks::Unrecorded, String::new());
    assert!(note.contains("The user decides"), "{note}");
    assert!(note.contains("outside Codex's sandbox"), "{note}");

    let mut earlier = json!({"ok": false, "recovery": "update first"})
        .as_object()
        .unwrap()
        .clone();
    finalize(&mut earlier, None, None, &Hooks::Missing, &Hooks::Missing);
    assert_eq!(earlier["recovery"], json!("update first"));
    assert!(!earlier.contains_key("error"));
}

/// Missing hooks or an extractor that is down can be that update's doing.
#[test]
fn an_unfinished_update_is_the_error_before_any_missing_part() {
    let mut report = json!({"ok": true}).as_object().unwrap().clone();
    finalize(
        &mut report,
        Some("9.9.9".into()),
        Some("Dreams cannot run.".into()),
        &Hooks::Missing,
        &Hooks::Missing,
    );
    assert_eq!(report["ok"], json!(false));
    assert_eq!(report["error"], json!("UpdateUnfinished"));
    assert_eq!(report["unfinished_update"], json!("9.9.9"));
    let recovery = report["recovery"].as_str().unwrap();
    assert!(
        recovery.starts_with("An update to 9.9.9 did not finish."),
        "{recovery}"
    );

    let mut failed = json!({"ok": false, "error": "DaemonUnreachable", "recovery": "start it"})
        .as_object()
        .unwrap()
        .clone();
    finalize(
        &mut failed,
        Some("9.9.9".into()),
        None,
        &Hooks::Present,
        &Hooks::Present,
    );
    assert_eq!(failed["error"], json!("DaemonUnreachable"));
    assert!(
        failed["recovery"]
            .as_str()
            .unwrap()
            .contains("did not finish")
    );
}
