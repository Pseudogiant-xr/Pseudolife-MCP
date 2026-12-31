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

/// The user deletes what this names, so a line of their own is never in it.
#[test]
fn only_the_servers_own_lines_are_named_for_deletion() {
    let text = "model = \"x\"\n\n[mcp_servers.pseudolife-memory.env]\nA = \"1\"\nB = \"2\"\n\n[mcp_servers.other]\ncommand = \"o\"\n[mcp_servers.\"pseudolife-memory\"]\nenabled = false\n";
    assert_eq!(theirs(text), "line(s) 3-5, 9-10");
    assert_eq!(
        theirs(
            "# pseudolife-memory helps\ndeveloper_instructions = \"\"\"\nAsk\npseudolife-memory = first\n\"\"\"\nmcp_servers.pseudolife-memory.required = true\n[mcp_servers.other]\nargs = [\"pseudolife-memory\"]\n"
        ),
        "line(s) 6"
    );
    assert_eq!(
        theirs(
            "[mcp_servers.pseudolife-memory]\n# my note\nrequired = true\nenv = { A = \"1\" }\n\n# next\n[mcp_servers.pseudolife-memory-2]\ncommand = \"o\"\n"
        ),
        "line(s) 1, 3-4"
    );
    for whole in [
        "mcp_servers = { pseudolife-memory = { required = true } }\n",
        "[mcp_servers.other]\ncommand = \"o\"\n",
    ] {
        assert_eq!(theirs(whole), "the setting mcp_servers.pseudolife-memory");
    }
}

#[test]
fn an_events_name_in_codexs_approvals() {
    assert_eq!(state_event("SessionStart"), "session_start");
    assert_eq!(state_event("UserPromptSubmit"), "user_prompt_submit");
}
