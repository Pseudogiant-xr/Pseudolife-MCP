use super::*;

fn whose(text: &str) -> Entry {
    let machine = crate::cli::uninstall::background::tests::machine();
    let program = serde_json::json!(machine.layout.launcher).to_string();
    let text = text.replace("\"/p\"", &program);
    entry(&machine, &cut::toml(&text).unwrap())
}

#[test]
fn an_entry_with_one_added_setting_is_the_users() {
    const OURS: &str = "command = \"/p\"\nrequired = true\nstartup_timeout_sec = 240.0\n[env]\nPSEUDOLIFE_MCP_DAEMON_URL = \"u\"\n[tools.memory_message]\napproval_mode = \"approve\"\n";
    assert_eq!(whose(OURS), Entry::Ours);
    assert_eq!(whose("url = \"http://b/mcp\"\n"), Entry::Ours);
    for (added, named) in [
        ("cwd = \"/w\"\n", "cwd"),
        ("args = [\"-v\"]\n", "arguments"),
        ("disabled_tools = [\"memory_forget\"]\n", "disabled_tools"),
        ("tool_timeout_sec = 60\n", "tool_timeout_sec"),
        ("enabled = false\n", "enabled"),
    ] {
        match whose(&format!("{added}{OURS}")) {
            Entry::Changed(why) => assert!(why.contains(named), "{why}"),
            other => panic!("{added}: {other:?}"),
        }
    }
    // Setup keeps a number that it finds, and Codex can write ours without
    // its decimals.
    assert_eq!(whose(&OURS.replace("240.0", "240")), Entry::Ours);
    for (from, to) in [("240.0", "20"), ("required = true", "required = false")] {
        let chosen = whose(&OURS.replace(from, to));
        assert!(matches!(chosen, Entry::Changed(_)), "{to}");
    }
    for variable in [
        "HTTP_PROXY",
        "PSEUDOLIFE_MCP_SERVE_COMMAND",
        "PSEUDOLIFE_AGENT_STATE_DIR",
    ] {
        let more = OURS.replace("[env]\n", &format!("[env]\n{variable} = \"p\"\n"));
        assert!(matches!(whose(&more), Entry::Changed(_)), "{variable}");
    }
    assert_eq!(whose("command = \"/other\"\n"), Entry::Other);
}

#[test]
fn a_projects_lines_are_named_as_the_file_has_them() {
    let text = "model = \"x\"\n\n[mcp_servers.pseudolife-memory.env]\nA = \"1\"\nB = \"2\"\n\n[mcp_servers.other]\ncommand = \"o\"\n[mcp_servers.\"pseudolife-memory\"]\nenabled = false\n";
    assert_eq!(ranges(&lines(text)), "3-5, 9-10");
    // A server with a similar name is another one.
    assert!(lines("[mcp_servers.pseudolife-memory-2]\ncommand = \"o\"\n").len() <= 1);
}

#[test]
fn an_events_name_in_codexs_approvals() {
    assert_eq!(state_event("SessionStart"), "session_start");
    assert_eq!(state_event("UserPromptSubmit"), "user_prompt_submit");
}
