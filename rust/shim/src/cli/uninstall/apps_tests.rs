use super::*;

fn entry(text: &str) -> Whose {
    whose(&cut::json(text).unwrap(), |command| {
        command == "/p/pseudolife-mcp"
    })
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
    let known = hook_commands();
    let ours = known[0].clone();
    assert!(known.iter().any(|command| command.starts_with("echo '")));
    let file = format!(
        "{{\"hooks\":{{\"SessionStart\":[{{\"hooks\":[{}]}},{{\"hooks\":[{},{}]}}],\"SessionEnd\":[{{\"hooks\":[{}]}}],\"Stop\":[{{\"hooks\":[{}]}}]}}}}",
        hook(&ours),
        hook("mine"),
        hook(&ours),
        hook("pseudolife-mcp episode-end"),
        hook("pseudolife-mcp briefing | tee log"),
    );
    let data = cut::json(&file).unwrap();
    let found = hooks(&data, &known);
    assert_eq!(
        found.places,
        [
            ("SessionStart".to_owned(), 0, 0),
            ("SessionStart".to_owned(), 1, 1),
            ("SessionEnd".to_owned(), 0, 0)
        ]
    );
    assert_eq!(found.moved, [("SessionStart".to_owned(), 1, 0)]);
    assert_eq!(changed_hooks(&data, &found), 1);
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
