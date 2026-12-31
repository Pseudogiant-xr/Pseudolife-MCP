use super::*;

fn entry(text: &str) -> Whose {
    let machine = crate::cli::uninstall::background::tests::machine();
    let program = serde_json::json!(machine.layout.launcher).to_string();
    let text = text.replace("\"/p/pseudolife-mcp\"", &program);
    whose(&machine, &cut::json(&text).unwrap())
}

/// The installers keep a state folder that the user chose.
#[test]
fn a_state_folder_of_the_users_own_keeps_the_entry() {
    let machine = crate::cli::uninstall::background::tests::machine();
    let with = |folder: &Path| {
        let folder = serde_json::json!(folder);
        entry(&format!(
            "{{\"command\":\"/p/pseudolife-mcp\",\"env\":{{\"PSEUDOLIFE_AGENT_STATE_DIR\":{folder}}}}}"
        ))
    };
    for ours in [
        machine
            .home
            .join(".pseudolife-mcp")
            .join("claude-code-agents"),
        machine.data.join("claude-code-agents"),
        registrations::codex_home()
            .join("pseudolife")
            .join("agents"),
    ] {
        assert_eq!(with(&ours), Whose::Ours, "{}", ours.display());
    }
    for theirs in ["mine", "claude-code-agents"] {
        let why = "it sets the variable PSEUDOLIFE_AGENT_STATE_DIR";
        assert_eq!(
            with(&machine.home.join(theirs)),
            Whose::Changed(why.into()),
            "{theirs}"
        );
    }
}

#[test]
fn an_entry_with_one_added_key_is_the_users() {
    const OURS: &str = r#""type":"stdio","command":"/p/pseudolife-mcp","args":[],"env":{"PSEUDOLIFE_MCP_DAEMON_URL":"http://b"}"#;
    assert_eq!(entry(&format!("{{{OURS}}}")), Whose::Ours);
    assert_eq!(
        entry(r#"{"command":"/p/pseudolife-mcp","args":["shim"]}"#),
        Whose::Ours
    );
    assert_eq!(
        entry(r#"{"type":"http","url":"http://b/mcp"}"#),
        Whose::Ours
    );
    for (changed, named) in [
        (format!("{{{OURS},\"timeout\":5}}"), "timeout"),
        (
            format!("{{{}}}", OURS.replace("[]", "[\"-v\"]")),
            "arguments",
        ),
        (
            format!(
                "{{{}}}",
                OURS.replace("{\"PSEUDO", "{\"HTTP_PROXY\":\"p\",\"PSEUDO")
            ),
            "HTTP_PROXY",
        ),
        // The program reads it, and no installer writes it.
        (
            format!(
                "{{{}}}",
                OURS.replace(
                    "{\"PSEUDO",
                    "{\"PSEUDOLIFE_MCP_SERVE_COMMAND\":\"[]\",\"PSEUDO"
                )
            ),
            "PSEUDOLIFE_MCP_SERVE_COMMAND",
        ),
    ] {
        match entry(&changed) {
            Whose::Changed(why) => assert!(why.contains(named), "{why}"),
            other => panic!("{changed}: {other:?}"),
        }
    }
    assert!(matches!(
        entry(r#"{"command":"/other/pseudolife-mcp"}"#),
        Whose::Other(_)
    ));
}

fn hook(command: &str) -> String {
    format!(
        "{{\"type\":\"command\",\"command\":{}}}",
        serde_json::json!(command)
    )
}

#[test]
fn only_the_hooks_that_an_installer_wrote_go() {
    let machine = crate::cli::uninstall::background::tests::machine();
    let shipped = Shipped::new(&machine, false);
    let ours = "pseudolife-mcp briefing --hook-json";
    assert!(
        shipped
            .commands
            .iter()
            .any(|(command, _)| command.starts_with("echo 'Pseudolife coordination:"))
    );
    let file = format!(
        "{{\"hooks\":{{\"SessionStart\":[{{\"hooks\":[{}]}},{{\"hooks\":[{},{}]}}],\"SessionEnd\":[{{\"hooks\":[{}]}}],\"Stop\":[{{\"hooks\":[{}]}}]}}}}",
        hook(ours),
        hook("mine"),
        hook(ours),
        hook("pseudolife-mcp episode-end"),
        hook("pseudolife-mcp briefing | tee log"),
    );
    let data = cut::json(&file).unwrap();
    let found = hooks(&data, &shipped);
    assert_eq!(
        found.places,
        [
            ("SessionStart".to_owned(), 0, 0),
            ("SessionStart".to_owned(), 1, 1),
            ("SessionEnd".to_owned(), 0, 0)
        ]
    );
    assert_eq!(found.moved, [("SessionStart".to_owned(), 1, 0)]);
    assert_eq!(found.changed, 1);
    let left = cut::json_without(&file, &found.ways).unwrap().unwrap();
    assert_eq!(
        left,
        format!(
            "{{\"hooks\":{{\"SessionStart\":[{{\"hooks\":[{}]}}],\"Stop\":[{{\"hooks\":[{}]}}]}}}}",
            hook("mine"),
            hook("pseudolife-mcp briefing | tee log")
        )
    );
}

/// The same command, by name, by the program's path as a client without the
/// plugin gets it, and with one thing changed.
#[test]
fn a_hook_with_one_changed_setting_is_the_users() {
    let machine = crate::cli::uninstall::background::tests::machine();
    let mut shipped = Shipped::new(&machine, false);
    shipped.add("bash /c/run.sh session-start.sh".into(), &[Some(15)]);
    let path = machine.layout.launcher.with_extension("");
    let path = path.display().to_string().replace('\\', "/");
    let of = |group: &str| {
        let text = format!("{{\"hooks\":{{\"SessionStart\":[{group}]}}}}");
        let found = hooks(&cut::json(&text).unwrap(), &shipped);
        (found.places.len(), found.changed)
    };
    let group = |hook: &str| format!("{{\"hooks\":[{hook}]}}");
    for command in [
        "pseudolife-mcp briefing --hook-json".to_owned(),
        format!("{path} briefing --hook-json"),
        format!("{path} briefing --hook-json --coordination"),
        format!("{path} prompt-hook"),
        "docker exec -i pseudolife-mcp-daemon pseudolife-mcp prompt-hook".to_owned(),
    ] {
        assert_eq!(of(&group(&hook(&command))), (1, 0), "{command}");
    }
    let codex = |timeout: &str| {
        format!("{{\"type\":\"command\",\"command\":\"bash /c/run.sh session-start.sh\"{timeout}}}")
    };
    assert_eq!(of(&group(&codex(",\"timeout\":15"))), (1, 0));
    let timed = |command: &str| hook(command).replace('}', ",\"timeout\":15}");
    let plain = hook("pseudolife-mcp briefing --hook-json");
    for changed in [
        group(&codex(",\"timeout\":60")),
        group(&codex("")),
        group(&timed("pseudolife-mcp briefing --hook-json")),
        group(&timed(&format!("{path} briefing --hook-json"))),
        group(&codex(",\"timeout\":15,\"async\":true")),
        format!("{{\"matcher\":\"startup\",\"hooks\":[{plain}]}}"),
        group(&hook(&format!("{path} briefing --hook-json --max-world 1"))),
    ] {
        assert_eq!(of(&changed), (0, 1), "{changed}");
    }
    // The installer wrote a limit for Codex, but never with the path.
    let shipped = Shipped::new(&machine, true);
    let codex = |hook: &str| {
        let text = format!("{{\"hooks\":{{\"SessionStart\":[{}]}}}}", group(hook));
        let found = hooks(&cut::json(&text).unwrap(), &shipped);
        (found.places.len(), found.changed)
    };
    let command = "pseudolife-mcp briefing --hook-json";
    assert_eq!(codex(&timed(command)), (1, 0));
    assert_eq!(
        codex(&timed(&format!("{path} briefing --hook-json"))),
        (0, 1)
    );
    // Another program that has the same words after its name.
    assert_eq!(of(&group(&hook("/other/tool prompt-hook"))), (0, 0));
}
