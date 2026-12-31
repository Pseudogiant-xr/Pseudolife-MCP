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
    assert_eq!(said(warning, None), ("fallback serving".into(), None));
}

#[test]
fn missing_parts_fail_the_report_and_an_earlier_recovery_stays() {
    let start = || json!({"ok": true}).as_object().unwrap().clone();
    let mut fine = start();
    finalize(&mut fine, None, &Hooks::Present, &Hooks::Chosen("x"));
    finalize(&mut fine, None, &Hooks::Unrecorded, &Hooks::Unrecorded);
    assert_eq!(fine, start());

    let mut broken = start();
    finalize(
        &mut broken,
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
    finalize(&mut earlier, None, &Hooks::Missing, &Hooks::Missing);
    assert_eq!(earlier["recovery"], json!("update first"));
    assert!(!earlier.contains_key("error"));
}
