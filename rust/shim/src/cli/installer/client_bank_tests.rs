use super::*;

const HERE: &str = "http://127.0.0.1:8765";
const OTHER: &str = "http://bank.example.com:8765";

struct Home(Machine);
impl Home {
    fn new() -> Self {
        let home = std::env::temp_dir().join(format!("client-bank-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&home).unwrap();
        let home = codex::resolved_path(&home).unwrap();
        Self(Machine {
            profile: None,
            desktop: Ok(vec![home.join("Claude/claude_desktop_config.json")]),
            codex: home.join(".codex"),
            outer: Map::new(),
            home,
        })
    }
    fn write(&self, name: &str, body: &str) {
        let path = self.0.home.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    /// The file `client` keeps its registration in, holding `entry`.
    fn register(&self, client: &str, entry: &Value) {
        if client == "codex" {
            let mut table = format!("[mcp_servers.{SERVER}]\n");
            for (key, value) in entry.as_object().unwrap() {
                let value = match value.as_object() {
                    None => value.to_string(),
                    Some(env) => {
                        let pairs: Vec<_> = env.iter().map(|(k, v)| format!("{k} = {v}")).collect();
                        format!("{{ {} }}", pairs.join(", "))
                    }
                };
                table.push_str(&format!("{key} = {value}\n"));
            }
            return self.write(".codex/config.toml", &table);
        }
        let (file, key) = match client {
            "claude-code" => (".claude.json", SERVER),
            "claude-desktop" => ("Claude/claude_desktop_config.json", DESKTOP_SERVER),
            "gemini" => (".gemini/settings.json", SERVER),
            _ => (".gemini/config/mcp_config.json", SERVER),
        };
        self.write(file, &json!({"mcpServers": {key: entry}}).to_string());
    }
    fn token(&self, name: &str) -> String {
        let file = self.0.home.join(".pseudolife-mcp").join(name);
        file.to_str().unwrap().to_owned()
    }
    fn decide(&self, client: &str) -> Decision {
        self.decide_at(client, None)
    }
    fn decide_at(&self, client: &str, ports: Option<Value>) -> Decision {
        self.0.decide(client, &Bank { url: HERE, ports }, None)
    }
    #[track_caller]
    fn here(&self, client: &str) {
        assert_eq!(self.decide(client), Decision::Here, "{client}");
    }
    #[track_caller]
    fn elsewhere(&self, client: &str) -> String {
        match self.decide(client) {
            Decision::Elsewhere(message) => message,
            other => panic!("{client}: {other:?}"),
        }
    }
    #[track_caller]
    fn unreadable(&self, client: &str) -> String {
        match self.decide(client) {
            Decision::Unreadable(reason) => reason,
            other => panic!("{client}: {other:?}"),
        }
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0.home);
    }
}

fn shim(url: Option<&str>, file: Option<&str>) -> Value {
    let mut env = Map::new();
    for (key, value) in [(URL_KEY, url), (FILE_KEY, file)] {
        if let Some(value) = value {
            env.insert(key.into(), json!(value));
        }
    }
    json!({"command": "pseudolife-mcp", "env": env})
}

#[test]
fn a_client_without_a_registration_is_free() {
    let home = Home::new();
    for client in CLIENTS {
        home.here(client);
    }
    // What other programs keep in these files says nothing about a bank, and
    // neither does a file that cannot be parsed and never names Pseudolife.
    home.write(
        ".claude.json",
        r#"{"mcpServers": {"other": {"command": "x"}}}"#,
    );
    home.write(
        ".gemini/settings.json",
        "// my settings\n{\"theme\": \"dark\"}",
    );
    home.write(".codex/config.toml", "model = 'x");
    home.write("Claude/claude_desktop_config.json", "");
    for client in CLIENTS {
        home.here(client);
    }
}

#[test]
fn a_registration_for_this_bank_is_here_in_every_spelling_of_this_machine() {
    let home = Home::new();
    for client in CLIENTS {
        let file = home.token(&format!("{client}.token"));
        for url in [
            None,
            Some("http://127.0.0.1:8765"),
            Some("http://localhost:8765"),
            Some("http://LOCALHOST:8765/"),
        ] {
            home.register(client, &shim(url, Some(&file)));
            home.here(client);
        }
        home.register(client, &json!({"url": "http://localhost:8765/mcp"}));
        home.here(client);
    }
}

#[test]
fn a_client_of_another_bank_is_left_with_the_command_that_moves_it() {
    let home = Home::new();
    for client in CLIENTS {
        for url in [
            OTHER,
            "https://127.0.0.1:8765",
            "http://127.0.0.1:8766",
            "http://127.0.0.2:8765",
            // The bank does not listen there; an SSH tunnel can.
            "http://[::1]:8765",
            "http://localhost.example.com:8765",
        ] {
            // With its default file, with one of the user's own, with none.
            let default = home.token(&format!("{client}.token"));
            for file in [Some(default.as_str()), Some("/etc/bank.token"), None] {
                home.register(client, &shim(Some(url), file));
                let message = home.elsewhere(client);
                assert!(message.contains(url), "{message}");
                let command =
                    format!("pseudolife-mcp connect {HERE} --read-code --client {client} ");
                assert!(message.contains(&command), "{message}");
                assert!(!message.contains('\n'), "{message}");
            }
        }
        home.register(client, &json!({"url": format!("{OTHER}/mcp")}));
        let message = home.elsewhere(client);
        // `connect` cannot write an HTTP entry.
        assert!(!message.contains("--read-code"), "{message}");
        assert!(message.contains("rerun the installer"), "{message}");
        if client != "claude-desktop" {
            assert!(message.contains("To take it off that bank"), "{message}");
            assert!(message.contains(" mcp remove "), "{message}");
        }
        home.register(client, &shim(None, None));
        home.here(client);
    }
}

/// zsh expands the brackets of an unquoted `[::1]` and runs nothing.
#[test]
fn a_bank_address_with_brackets_is_quoted_in_the_command() {
    let home = Home::new();
    home.register("codex", &shim(Some(OTHER), None));
    let bank = Bank::new("http://[::1]:8765");
    let Decision::Elsewhere(message) = home.0.decide("codex", &bank, None) else {
        panic!("another bank's entry");
    };
    let command = "pseudolife-mcp connect \"http://[::1]:8765\" --read-code";
    assert!(message.contains(command), "{message}");
}

#[test]
fn the_address_a_client_starts_its_servers_with_counts() {
    let mut home = Home::new();
    home.register("claude-code", &shim(None, None));
    home.write(
        ".claude/settings.json",
        &json!({"env": {URL_KEY: OTHER}}).to_string(),
    );
    assert!(home.elsewhere("claude-code").contains("--read-code"));
    // `connect` moves no HTTP entry, and the hint is about the registration.
    home.register("claude-code", &json!({"url": format!("{OTHER}/mcp")}));
    let message = home.elsewhere("claude-code");
    assert!(
        message.contains("claude mcp remove --scope user"),
        "{message}"
    );
    // Without a registration `connect` has nothing to move.
    std::fs::remove_file(home.0.home.join(".claude.json")).unwrap();
    assert!(
        !home
            .elsewhere("claude-code")
            .contains("pseudolife-mcp connect")
    );
    home.register("claude-code", &shim(None, None));
    std::fs::remove_file(home.0.home.join(".claude/settings.json")).unwrap();
    home.here("claude-code");
    home.register("gemini", &shim(None, None));
    home.0.outer = Map::from_iter([(URL_KEY.to_owned(), json!(OTHER))]);
    home.elsewhere("gemini");
    // The entry's own address wins over the environment's.
    home.register("gemini", &shim(Some(HERE), None));
    home.here("gemini");
    // Codex passes on only what its entry lists.
    home.register("codex", &shim(None, None));
    home.here("codex");
    let mut listed = shim(None, None);
    listed["env_vars"] = json!([URL_KEY]);
    home.register("codex", &listed);
    home.elsewhere("codex");
    // Under another name it counts by the variables it takes from there.
    let mut home = Home::new();
    let shared = home.token("claude-code.token");
    home.0.outer = Map::from_iter([
        (URL_KEY.to_owned(), json!(OTHER)),
        (FILE_KEY.to_owned(), json!(shared)),
    ]);
    let listed = json!([URL_KEY, FILE_KEY]);
    for (listed, elsewhere) in [(json!([]), false), (listed, true)] {
        let table = format!("[mcp_servers.work]\ncommand = \"sh\"\nenv_vars = {listed}\n");
        home.write(".codex/config.toml", &table);
        let decision = home.decide("claude-code");
        let found = matches!(decision, Decision::Elsewhere(_));
        assert_eq!(found, elsewhere, "{listed}: {decision:?}");
    }
}

#[test]
fn what_an_earlier_setup_left_without_a_registration_is_cleared_first() {
    let home = Home::new();
    let bank = Bank {
        url: HERE,
        ports: None,
    };
    let settings = home.0.home.join(".claude/settings.json");
    let shared = home.token("claude-code.token");
    let held = json!({"theme": "dark", "env": {"KEEP": "1", URL_KEY: OTHER, FILE_KEY: shared, TOKEN_KEY: "synthetic"}});
    home.write(".claude/settings.json", &held.to_string());
    let read =
        |path: &Path| -> Value { serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap() };
    // A project that shares either half keeps it, and so does a registration.
    let project = |entry: Value| json!({"projects": {"/work": {"mcpServers": {SERVER: entry}}}});
    for config in [
        project(shim(None, None)),
        project(shim(Some(OTHER), None)),
        project(shim(None, Some("/etc/bank.token"))),
        project(shim(
            Some("${PSEUDOLIFE_MCP_DAEMON_URL}"),
            Some("${PSEUDOLIFE_MCP_TOKEN_FILE}"),
        )),
        project(json!({"type": "http", "url": "${PSEUDOLIFE_MCP_DAEMON_URL}/mcp"})),
        json!({"projects": {"/work": {"mcpServers": {"memory": {"command": "/bin/pseudolife-mcp"}}}}}),
        json!({"mcpServers": {SERVER: shim(Some(OTHER), None)}}),
    ] {
        home.write(".claude.json", &config.to_string());
        assert_eq!(
            home.0.clear_leftover("claude-code", &bank, || true),
            Ok(None)
        );
        assert_eq!(read(&settings), held);
        home.elsewhere("claude-code");
    }
    home.write(".claude.json", "{}");
    // The new bank is asked about its token only with something to clear.
    let refused = home.0.clear_leftover("claude-code", &bank, || false);
    assert_eq!((refused, read(&settings)), (Ok(None), held.clone()));
    // What is taken into use while the bank answers stays.
    let meanwhile = home.0.clear_leftover("claude-code", &bank, || {
        home.register("claude-code", &shim(Some(OTHER), None));
        true
    });
    assert_eq!((meanwhile, read(&settings)), (Ok(None), held.clone()));
    home.write(".claude.json", "{}");
    home.write(".claude/settings.json", "{}");
    let unasked = home
        .0
        .clear_leftover("claude-code", &bank, || panic!("asked"));
    assert_eq!(unasked, Ok(None));
    home.write(".claude/settings.json", &held.to_string());
    // Nothing is cleared either for an app that is then left as it is.
    let commented = format!(
        "// mine\n{{\"file\": \"{}\"}}",
        "pseudolife/claude-code.token"
    );
    for gemini in [
        json!({"mcpServers": {SERVER: shim(Some(OTHER), Some(&shared))}}).to_string(),
        commented,
    ] {
        home.write(".gemini/settings.json", &gemini);
        assert_eq!(
            home.0.clear_leftover("claude-code", &bank, || true),
            Ok(None)
        );
        assert_eq!(read(&settings), held);
        assert_ne!(home.decide("claude-code"), Decision::Here);
    }
    home.write(".gemini/settings.json", "{}");
    let line = home
        .0
        .clear_leftover("claude-code", &bank, || true)
        .unwrap()
        .unwrap();
    assert!(line.contains(OTHER) && line.contains("backup"), "{line}");
    assert_eq!(
        read(&settings),
        json!({"theme": "dark", "env": {"KEEP": "1"}})
    );
    home.here("claude-code");
    // Another server is not one that takes them.
    home.write(".claude/settings.json", &held.to_string());
    let folder = json!({"command": "npx", "args": ["server-filesystem", "/src/pseudolife-mcp"]});
    home.write(
        ".claude.json",
        &json!({"mcpServers": {"files": folder}}).to_string(),
    );
    assert!(
        home.0
            .clear_leftover("claude-code", &bank, || true)
            .unwrap()
            .is_some()
    );
    // The client's own binary is one that does, whatever its entry is called.
    home.write(".claude/settings.json", &held.to_string());
    let run = json!({"command": "/opt/pseudolife-stdio"});
    home.write(
        ".claude.json",
        &json!({"projects": {"/work": {"mcpServers": {"memory": run}}}}).to_string(),
    );
    assert_eq!(
        home.0.clear_leftover("claude-code", &bank, || true),
        Ok(None)
    );
    home.write(".claude/settings.json", "{}");
    // Another profile's entries do not take this profile's settings.
    let mut home = home;
    home.0.profile = Some(home.0.home.join("work-profile"));
    home.write("work-profile/settings.json", &held.to_string());
    home.register("claude-code", &shim(Some(HERE), None));
    let cleared = home
        .0
        .clear_leftover("claude-code", &bank, || true)
        .unwrap();
    assert!(cleared.is_some());
    home.0.profile = None;
    home.write(".claude.json", "{}");
    // This bank's own settings are never leftovers.
    assert_eq!(
        home.0.clear_leftover("claude-code", &bank, || true),
        Ok(None)
    );
    home.write(
        ".claude/settings.json",
        &json!({"env": {URL_KEY: HERE, FILE_KEY: shared}}).to_string(),
    );
    assert_eq!(
        home.0.clear_leftover("claude-code", &bank, || true),
        Ok(None)
    );
}

#[test]
fn projects_opened_in_claude_code_count_with_their_shared_entries() {
    let home = Home::new();
    let work = home.0.home.join("work");
    let folder = work.to_str().unwrap();
    home.write(
        ".claude.json",
        &json!({"projects": {folder: {}}}).to_string(),
    );
    let shared = |entry: Value| {
        home.write(
            "work/.mcp.json",
            &json!({"mcpServers": {SERVER: entry}}).to_string(),
        );
    };
    home.here("claude-code");
    shared(shim(Some(OTHER), Some("~/elsewhere.token")));
    home.here("claude-code");
    shared(shim(Some(OTHER), None));
    home.elsewhere("claude-code");
    home.here("gemini");
    // The variables Claude Code fills in.
    shared(shim(
        Some(&format!("${{UNSET_BANK_FIXTURE:-{HERE}}}")),
        None,
    ));
    home.here("claude-code");
    shared(shim(
        Some(&format!("${{UNSET_BANK_FIXTURE:-{OTHER}}}")),
        None,
    ));
    home.elsewhere("claude-code");
    shared(shim(Some("${UNSET_BANK_FIXTURE}"), None));
    home.unreadable("claude-code");
    // It may refer to what this run is about to name in settings.json.
    let own = "${PSEUDOLIFE_MCP_TOKEN_FILE}";
    for file in [own, "${PSEUDOLIFE_MCP_TOKEN_FILE:-/etc/bank.token}"] {
        shared(shim(Some(OTHER), Some(file)));
        let message = home.elsewhere("claude-code");
        assert!(message.contains("would use the token file"), "{message}");
    }
    shared(shim(Some("${PSEUDOLIFE_MCP_DAEMON_URL}"), Some(own)));
    home.here("claude-code");
    // Settings that hold a credential already are not added to.
    let settings = json!({"env": {URL_KEY: HERE, FILE_KEY: "/etc/this-bank.token"}});
    home.write(".claude/settings.json", &settings.to_string());
    shared(shim(Some(OTHER), Some(own)));
    home.here("claude-code");
    home.write(".claude/settings.json", "{}");
    // The settings of the project itself.
    shared(json!({"command": "other"}));
    home.here("claude-code");
    let local = json!({"env": {URL_KEY: OTHER}}).to_string();
    for name in ["settings.json", "settings.local.json"] {
        home.write(&format!("work/.claude/{name}"), &local);
        home.elsewhere("claude-code");
        home.here("gemini");
        home.write(&format!("work/.claude/{name}"), "{}");
    }
    home.here("claude-code");
    // Both files count together, the local one last.
    home.write("work/.claude/settings.json", &local);
    let own = json!({"env": {FILE_KEY: "/etc/bank.token"}}).to_string();
    home.write("work/.claude/settings.local.json", &own);
    home.here("claude-code");
    let here = json!({"env": {URL_KEY: HERE}}).to_string();
    home.write("work/.claude/settings.local.json", &here);
    home.here("claude-code");
    // A session in a subfolder does without the project's settings.json.
    home.write("work/.claude/settings.json", &own);
    home.write("work/.claude/settings.local.json", &local);
    home.elsewhere("claude-code");
    home.write("work/.claude/settings.local.json", "{}");
    home.here("claude-code");
    shared(shim(Some(OTHER), None));
    home.elsewhere("claude-code");
    home.write("work/.claude/settings.local.json", &own);
    home.here("claude-code");
}

#[test]
fn entries_shared_from_a_folder_above_count() {
    let home = Home::new();
    let app = home.0.home.join("work/team/app");
    home.write(
        ".claude.json",
        &json!({"projects": {app.to_str().unwrap(): {}}}).to_string(),
    );
    let shared = |name: &str, entry: Value| {
        home.write(name, &json!({"mcpServers": {SERVER: entry}}).to_string());
    };
    for name in ["work/.mcp.json", ".mcp.json", "work/team/app/.mcp.json"] {
        shared(name, shim(Some(OTHER), None));
        home.elsewhere("claude-code");
        // Its settings are in use, so they stay.
        let held = json!({"env": {URL_KEY: OTHER, FILE_KEY: "/etc/bank.token"}}).to_string();
        home.write(".claude/settings.json", &held);
        let bank = Bank {
            url: HERE,
            ports: None,
        };
        assert_eq!(
            home.0.clear_leftover("claude-code", &bank, || true),
            Ok(None)
        );
        home.write(".claude/settings.json", "{}");
        shared(name, shim(Some(OTHER), Some("/etc/bank.token")));
        home.here("claude-code");
        std::fs::remove_file(home.0.home.join(name)).unwrap();
    }
    // Beside the way up there is nothing to read.
    shared("work/other/.mcp.json", shim(Some(OTHER), None));
    home.here("claude-code");
}

#[test]
fn two_profiles_with_one_settings_file_are_judged_together() {
    let mut home = Home::new();
    // `CLAUDE_CONFIG_DIR=~/.claude`: another registration, the same settings.
    home.0.profile = Some(home.0.home.join(".claude"));
    home.register("claude-code", &shim(Some(OTHER), None));
    home.elsewhere("claude-code");
    let held = json!({"env": {URL_KEY: OTHER, FILE_KEY: "/etc/bank.token"}}).to_string();
    home.write(".claude/settings.json", &held);
    let bank = Bank {
        url: HERE,
        ports: None,
    };
    assert_eq!(
        home.0.clear_leftover("claude-code", &bank, || true),
        Ok(None)
    );
    home.elsewhere("claude-code");
    // Its hooks use them, too, when its tools have a file of their own.
    home.register("claude-code", &shim(Some(OTHER), Some("/etc/bank.token")));
    assert_eq!(
        home.0.clear_leftover("claude-code", &bank, || true),
        Ok(None)
    );
    home.elsewhere("claude-code");
    // Nothing uses them any more: cleared, and free.
    home.write(".claude.json", "{}");
    assert!(
        home.0
            .clear_leftover("claude-code", &bank, || true)
            .unwrap()
            .is_some()
    );
    home.here("claude-code");
    // With settings of its own the other profile decides for itself.
    home.0.profile = Some(home.0.home.join("work-profile"));
    home.register("claude-code", &shim(Some(OTHER), None));
    home.here("claude-code");
    #[cfg(unix)]
    {
        home.write("work-profile/.claude.json", "{}");
        let link = home.0.home.join("work-profile/settings.json");
        std::os::unix::fs::symlink(home.0.home.join(".claude/settings.json"), link).unwrap();
        home.elsewhere("claude-code");
    }
}

#[test]
fn a_new_token_file_is_never_one_another_bank_uses() {
    let home = Home::new();
    let bank = Bank {
        url: OTHER,
        ports: None,
    };
    let file = home.token("claude-code.token");
    assert_eq!(home.0.decide_file(&bank, Path::new(&file)), Decision::Here);
    home.register("claude-code", &shim(Some(HERE), Some(&file)));
    let Decision::Elsewhere(why) = home.0.decide_file(&bank, Path::new(&file)) else {
        panic!("the registration names the file for another bank");
    };
    assert!(why.contains("Pass another path"), "{why}");
    // Before it exists its spelling still names the same file.
    let long = home.0.home.join("x/../.pseudolife-mcp/claude-code.token");
    let decision = home.0.decide_file(&bank, &long);
    assert!(matches!(decision, Decision::Elsewhere(_)), "{decision:?}");
    let other = home.token("shared.token");
    assert_eq!(home.0.decide_file(&bank, Path::new(&other)), Decision::Here);
}

#[test]
fn codexs_saved_connection_counts_without_a_registration() {
    let home = Home::new();
    let copy = home.0.codex.join("pseudolife/token");
    for (url, elsewhere) in [(HERE, false), (OTHER, true)] {
        let path = codex::connection_path(&home.0.codex);
        let _ = std::fs::remove_file(&path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let bytes = codex::connection_bytes(url, copy.to_str().unwrap());
        crate::board::state::atomic_create(&path, &bytes).unwrap();
        if elsewhere {
            home.elsewhere("codex");
            let bank = Bank {
                url: HERE,
                ports: None,
            };
            assert!(
                home.0
                    .clear_leftover("codex", &bank, || true)
                    .unwrap()
                    .is_some()
            );
            home.here("codex");
        } else {
            home.here("codex");
        }
    }
}

#[test]
fn a_file_another_entry_uses_for_another_bank_is_not_filled() {
    let home = Home::new();
    let shared = home.token("claude-code.token");
    for other in ["gemini", "claude-desktop", "codex", "antigravity"] {
        home.register(other, &shim(Some(OTHER), Some(&shared)));
        let message = home.elsewhere("claude-code");
        assert!(message.contains(label(other)), "{message}");
        // `connect` cannot write every entry of Antigravity, and this run is
        // about another app: that entry stays with its bank.
        if other == "antigravity" {
            assert!(message.contains("a token file of its own"), "{message}");
            assert!(!message.contains("connect "), "{message}");
        } else {
            assert!(message.contains(&format!("--client {other} ")), "{message}");
        }
        // The near misses: the same file for this bank, another file there.
        home.register(other, &shim(Some(HERE), Some(&shared)));
        home.here("claude-code");
        home.register(other, &shim(Some(OTHER), Some("/etc/bank.token")));
        home.here("claude-code");
    }
    // Whatever the entry is called.
    let named_otherwise = json!({"mcpServers": {"work-memory": shim(Some(OTHER), Some(&shared))}});
    home.write(".gemini/settings.json", &named_otherwise.to_string());
    home.elsewhere("claude-code");
    home.here("gemini");
    home.register("gemini", &shim(None, None));
    // A project's own entry, and the default profile beside a chosen one.
    home.write(
        ".claude.json",
        &json!({"projects": {"/work": {"mcpServers": {SERVER: shim(Some(OTHER), Some(&shared))}}}})
            .to_string(),
    );
    home.elsewhere("claude-code");
    // Without a file of its own it takes the one settings.json names.
    home.write(
        ".claude.json",
        &json!({"projects": {"/work": {"mcpServers": {SERVER: shim(Some(OTHER), None)}}}})
            .to_string(),
    );
    home.elsewhere("claude-code");
    home.here("gemini");
    let mut home = home;
    home.0.profile = Some(home.0.home.join("work-profile"));
    home.register("claude-code", &shim(Some(OTHER), Some(&shared)));
    home.elsewhere("claude-code");
    home.register("claude-code", &shim(Some(OTHER), Some("/etc/bank.token")));
    home.here("claude-code");
}

#[test]
fn a_file_is_recognised_in_other_spellings() {
    let home = Home::new();
    home.write(".pseudolife-mcp/gemini.token", "synthetic");
    let long = home
        .0
        .home
        .join(".pseudolife-mcp/../.pseudolife-mcp/gemini.token");
    let mut spellings = vec![
        long.to_str().unwrap().to_owned(),
        "${HOME}/.pseudolife-mcp/gemini.token".to_owned(),
        r"%USERPROFILE%\.pseudolife-mcp\gemini.token".to_owned(),
        ".pseudolife-mcp/gemini.token".to_owned(),
    ];
    #[cfg(unix)]
    {
        let link = home.0.home.join("link.token");
        std::os::unix::fs::symlink(home.token("gemini.token"), &link).unwrap();
        spellings.push(link.to_str().unwrap().to_owned());
    }
    #[cfg(windows)]
    spellings.push(home.token("gemini.token").to_uppercase());
    for file in spellings {
        home.register("antigravity", &shim(Some(OTHER), Some(&file)));
        home.elsewhere("gemini");
        home.here("claude-code");
    }
}

#[test]
fn what_cannot_be_read_stops_the_client_and_names_the_file() {
    let home = Home::new();
    let commented = format!("// mine\n{{\"mcpServers\": {{\"{SERVER}\": {{}}}}}}");
    home.write(".gemini/settings.json", &commented);
    let reason = home.unreadable("gemini");
    assert!(reason.contains("settings.json"), "{reason}");
    // It never mentions the other clients' files, so they go on.
    home.here("claude-code");
    home.write(
        ".gemini/settings.json",
        &commented.replace("{}", "{\"env\": {\"X\": \"/a/claude-code.token\"}}"),
    );
    home.unreadable("claude-code");
    home.here("claude-desktop");

    let home = Home::new();
    for client in CLIENTS {
        for entry in [
            shim(Some("bank.example.com"), None),
            shim(Some("${BANK_URL}"), None),
            json!({"command": "pseudolife-mcp", "env": "x"}),
            json!({"type": "http"}),
        ] {
            home.register(client, &entry);
            home.unreadable(client);
        }
        home.register(client, &shim(None, None));
    }
    home.write(".claude/settings.json", r#"{"env": ["x"]}"#);
    let reason = home.unreadable("claude-code");
    assert!(reason.contains("env is not an object"), "{reason}");
    home.write(".codex/pseudolife/connection.json", "{}");
    home.unreadable("codex");
    home.here("gemini");
}

#[test]
fn two_clients_of_two_banks_are_told_apart() {
    let home = Home::new();
    let (claude, gemini) = (home.token("claude-code.token"), home.token("gemini.token"));
    home.register("claude-code", &shim(Some(HERE), Some(&claude)));
    home.register("gemini", &shim(Some(OTHER), Some(&gemini)));
    home.here("claude-code");
    home.elsewhere("gemini");
    home.here("codex");
}

#[test]
fn a_bank_installed_here_answers_only_where_it_is_published() {
    let at = |port: &str| json!([{"HostIp": "127.0.0.1", "HostPort": port}]);
    for (url, ports, answers) in [
        (HERE, None, true),
        ("http://localhost:8765", None, true),
        ("http://127.0.0.1:9000", None, false),
        ("http://[::1]:8765", None, false),
        (HERE, Some(at("8765")), true),
        ("http://127.0.0.1:9000", Some(at("8765")), false),
        ("http://[::1]:8765", Some(at("8765")), false),
        ("http://127.0.0.1:9000", Some(at("9000")), true),
        (HERE, Some(at("9000")), false),
        // Published nowhere, which is not the same as no answer.
        (HERE, Some(Value::Null), false),
        (HERE, Some(json!([])), false),
        // A proxy's address is the user's own word for it.
        ("https://memory.example.com", Some(at("8765")), true),
    ] {
        let bank = Bank { url, ports };
        assert_eq!(bank.answers(), answers, "{url} at {:?}", bank.ports);
        // An app at an address this bank does not publish is not this bank's.
        assert_eq!(bank.is(url), answers || bank.ports.is_none(), "{url}");
    }
}

#[test]
fn the_addresses_docker_publishes_decide_when_it_says_so() {
    let home = Home::new();
    let bound = |on: &str, port: &str| json!({"HostIp": on, "HostPort": port});
    let usual = json!([bound("127.0.0.1", "8765")]);
    let named = json!([bound("127.0.0.1", "8765"), bound("10.0.0.7", "8765")]);
    let moved = json!([bound("127.0.0.1", "9000")]);
    let all = json!([bound("0.0.0.0", "8765"), bound("::", "8765")]);
    for (url, ports, here) in [
        (HERE, &usual, true),
        ("http://localhost:8765", &usual, true),
        ("http://[::1]:8765", &usual, false),
        ("https://127.0.0.1:8765", &usual, false),
        ("http://10.0.0.7:8765", &usual, false),
        ("http://10.0.0.7:8765", &named, true),
        ("http://10.0.0.8:8765", &named, false),
        ("http://bank.example.com:8765", &all, false),
        // Another machine's address, whatever this one listens on.
        ("http://192.0.2.1:8765", &all, false),
        (HERE, &all, true),
        (HERE, &moved, false),
        ("http://localhost:9000", &moved, true),
    ] {
        home.register("gemini", &shim(Some(url), None));
        let decision = home.decide_at("gemini", Some(ports.clone()));
        assert_eq!(
            decision == Decision::Here,
            here,
            "{url} at {ports}: {decision:?}"
        );
    }
    // The address ops/.env names for this bank counts beside them.
    let bank = Bank {
        url: "https://memory.example.com",
        ports: Some(usual.clone()),
    };
    for (url, here) in [
        ("https://memory.example.com", true),
        (HERE, true),
        (OTHER, false),
    ] {
        home.register("gemini", &shim(Some(url), None));
        let decision = home.0.decide("gemini", &bank, None);
        assert_eq!(decision == Decision::Here, here, "{url}: {decision:?}");
    }
}
