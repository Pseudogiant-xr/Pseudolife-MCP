use super::*;

const BANK: &str = "https://bank.example.com:8765";

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("codex-entries-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(codex::resolved_path(&path).unwrap())
    }
    fn write(&self, text: &str) {
        std::fs::write(self.0.join("config.toml"), text).unwrap();
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Codex's versioned interface over one user layer, and one of a project.
struct FakeCodex {
    file: PathBuf,
    user: Value,
    project: Value,
    version: u64,
    writes: Vec<Value>,
}
impl FakeCodex {
    fn new(home: &Path, user: Value) -> Self {
        Self {
            file: home.join("config.toml"),
            user,
            project: json!({}),
            version: 1,
            writes: vec![],
        }
    }
}
impl Rpc for FakeCodex {
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, SetupError> {
        if method == "config/batchWrite" {
            assert_eq!(params["expectedVersion"], self.version.to_string());
            for edit in params["edits"].as_array().unwrap() {
                self.user["mcp_servers"][SERVER]["env"] = edit["value"].clone();
            }
            self.version += 1;
            self.writes.push(params);
            return Ok(json!({"version": self.version.to_string()}));
        }
        let mut effective = self.user.clone();
        for (key, value) in self.project.as_object().unwrap() {
            effective["mcp_servers"][SERVER]["env"][key] = value.clone();
        }
        Ok(json!({"config": effective, "layers": [{
            "name": {"type": "user", "file": self.file},
            "version": self.version.to_string(), "config": self.user}]}))
    }
}

const CONFIG: &str = r#"
model = "gpt"
[mcp_servers.pseudolife-memory]
command = "pseudolife-mcp"
startup_timeout_sec = 10
[mcp_servers.pseudolife-memory.env]
PSEUDOLIFE_WRITER_ID = "codex"
PSEUDOLIFE_MCP_DAEMON_URL = "https://bank.example.com:8765"
PSEUDOLIFE_MCP_TOKEN_FILE = "/old.token"
"#;

fn found(home: &Home) -> Entry {
    match registration(&home.0) {
        Ok(Found::Entry(entry)) => entry,
        other => panic!("{other:?}"),
    }
}

fn user(text: &str) -> Value {
    serde_json::to_value(toml::from_str::<toml::Value>(text).unwrap()).unwrap()
}

fn new_pair() -> Pair {
    Pair {
        url: BANK.into(),
        file: "/banks/new.token".into(),
    }
}

#[tokio::test]
async fn the_registration_changes_alone_through_codexs_own_interface() {
    let home = Home::new();
    home.write(CONFIG);
    let entry = found(&home);
    assert_eq!(entry.pair().unwrap().file, "/old.token");
    // An app-server shows whole seconds as decimal ones (Codex 0.180.0).
    let mut shown = user(CONFIG);
    shown["mcp_servers"][SERVER]["startup_timeout_sec"] = json!(10.0);
    shown["mcp_servers"][SERVER]["args"] = Value::Null;
    let mut fake = FakeCodex::new(&home.0, shown);
    let done = replace_through(&mut fake, &home.0, &home.0, &entry, &new_pair())
        .await
        .unwrap();
    assert!(
        matches!(done, Replaced::Done { backup: Some(_) }),
        "{done:?}"
    );
    let [write] = &fake.writes[..] else {
        panic!("one write")
    };
    let [edit] = &write["edits"].as_array().unwrap()[..] else {
        panic!("one edit")
    };
    assert_eq!(
        edit["keyPath"],
        "\"mcp_servers\".\"pseudolife-memory\".\"env\""
    );
    assert_eq!(
        edit["value"],
        json!({"PSEUDOLIFE_WRITER_ID": "codex", URL_KEY: BANK, FILE_KEY: "/banks/new.token"})
    );
    // The hooks' saved connection is another place.
    assert!(!codex::connection_path(&home.0).exists());
    // Once it is done there is nothing to write.
    let again = replace_through(&mut fake, &home.0, &home.0, &entry, &new_pair()).await;
    assert_eq!(again, Ok(Replaced::Done { backup: None }));
    assert_eq!(fake.writes.len(), 1);
}

#[tokio::test]
async fn a_registration_that_changed_or_is_not_the_users_is_not_written() {
    let home = Home::new();
    home.write(CONFIG);
    let entry = found(&home);
    let mut changed = user(CONFIG);
    changed["mcp_servers"][SERVER]["env"][FILE_KEY] = json!("/other.token");
    let other = |key: &str, value: Value| {
        let mut held = user(CONFIG);
        held["mcp_servers"][SERVER][key] = value;
        held
    };
    for held in [
        changed,
        other("args", json!(["--other"])),
        other("env_vars", json!(["HOME"])),
        other("enabled", json!(false)),
        other("startup_timeout_sec", json!(11)),
        json!({"model": "gpt"}),
    ] {
        let mut fake = FakeCodex::new(&home.0, held);
        let done = replace_through(&mut fake, &home.0, &home.0, &entry, &new_pair()).await;
        assert_eq!(done, Ok(Replaced::Changed));
        assert!(fake.writes.is_empty());
    }
    // A token of the entry's own would stay beside the new address.
    let literal = CONFIG.replace("TOKEN_FILE = \"/old.token\"", "TOKEN = \"fixture-bearer\"");
    home.write(&literal);
    let mut fake = FakeCodex::new(&home.0, user(&literal));
    let error = replace_through(&mut fake, &home.0, &home.0, &found(&home), &new_pair())
        .await
        .unwrap_err();
    assert!(error.contains("holds a token itself"), "{error}");
    assert!(fake.writes.is_empty());
    let mut fake = FakeCodex::new(&home.0, user(CONFIG));
    fake.project = json!({URL_KEY: "https://project.example:1"});
    let error = replace_through(&mut fake, &home.0, &home.0, &entry, &new_pair())
        .await
        .unwrap_err();
    assert!(error.contains("project or managed"), "{error}");
    assert!(fake.writes.is_empty());
}

#[test]
fn every_form_of_the_registration_is_told_apart() {
    let home = Home::new();
    assert_eq!(registration(&home.0), Ok(Found::Nothing));
    home.write("model = \"gpt\"");
    assert_eq!(registration(&home.0), Ok(Found::Nothing));
    home.write("model = ");
    assert!(registration(&home.0).is_err());
    home.write("[mcp_servers.pseudolife-memory]\nurl = \"https://b.example/mcp\"\nbearer_token_env_var = \"T\"\n");
    let entry = found(&home);
    assert_eq!((entry.kind, entry.literal), (Kind::Http, true));
    home.write("[mcp_servers.pseudolife-memory]\ncommand = \"x\"\n[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_MCP_TOKEN = \"t\"\n");
    let entry = found(&home);
    assert_eq!(
        (entry.kind, entry.url.clone(), entry.literal),
        (
            Kind::Program,
            Setting::Text(crate::daemon_url::DEFAULT_URL.into()),
            true
        )
    );
    assert_eq!(entry.pair(), None);
}

/// Codex starts its server without the shell's variables, so an entry without
/// an address is for the default one, unless it forwards the shell's.
#[tokio::test]
async fn a_registration_without_an_address_is_for_the_default_one() {
    let home = Home::new();
    let text = |more: &str| {
        format!(
            "[mcp_servers.pseudolife-memory]\ncommand = \"x\"\n{more}[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_MCP_TOKEN_FILE = \"/old.token\"\n"
        )
    };
    for more in [
        "env_vars = [\"PSEUDOLIFE_MCP_DAEMON_URL\"]\n",
        "env_vars = [\"HOME\", { name = \"PSEUDOLIFE_MCP_DAEMON_URL\" }]\n",
    ] {
        home.write(&text(more));
        assert_eq!(found(&home).url, Setting::Unset, "{more}");
    }
    for more in ["", "env_vars = [\"HOME\"]\n"] {
        home.write(&text(more));
        let entry = found(&home);
        let url = crate::daemon_url::DEFAULT_URL;
        assert_eq!(entry.pair().unwrap().url, url, "{more}");
        // Both are written together, so the entry names its bank from then on.
        let mut fake = FakeCodex::new(&home.0, user(&text(more)));
        let new = Pair {
            url: url.into(),
            file: "/banks/new.token".into(),
        };
        replace_through(&mut fake, &home.0, &home.0, &entry, &new)
            .await
            .unwrap();
        assert_eq!(
            fake.writes[0]["edits"][0]["value"],
            json!({URL_KEY: url, FILE_KEY: "/banks/new.token"})
        );
    }
}

/// The lock of the other writers lies beside the file that a linked
/// `config.toml` leads to.
#[cfg(unix)]
#[test]
fn the_saved_connection_waits_for_the_lock_of_a_linked_config() {
    let home = Home::new();
    let dotfiles = home.0.join("dotfiles");
    std::fs::create_dir(&dotfiles).unwrap();
    std::fs::write(dotfiles.join("config.toml"), CONFIG).unwrap();
    std::os::unix::fs::symlink(dotfiles.join("config.toml"), home.0.join("config.toml")).unwrap();
    let path = codex::connection_path(&home.0);
    crate::board::state::private_dir(path.parent().unwrap()).unwrap();
    crate::board::state::atomic_create(&path, &codex::connection_bytes(BANK, "/old.token"))
        .unwrap();
    let Found::Entry(entry) = read_connection(&home.0) else {
        panic!()
    };
    let other = files::TransactionLock::acquire(&dotfiles.join("config.toml")).unwrap();
    replace_connection(&home.0, &entry, &new_pair()).unwrap_err();
    assert_eq!(read_connection(&home.0), Found::Entry(entry.clone()));
    drop(other);
    assert!(matches!(
        replace_connection(&home.0, &entry, &new_pair()),
        Ok(Replaced::Done { .. })
    ));
}

#[test]
fn the_saved_connection_changes_only_while_it_is_the_expected_one() {
    let home = Home::new();
    let path = codex::connection_path(&home.0);
    assert_eq!(read_connection(&home.0), Found::Nothing);
    crate::board::state::private_dir(path.parent().unwrap()).unwrap();
    crate::board::state::atomic_create(&path, &codex::connection_bytes(BANK, "/old.token"))
        .unwrap();
    let Found::Entry(entry) = read_connection(&home.0) else {
        panic!()
    };
    assert_eq!(entry.pair().unwrap().file, "/old.token");
    let Ok(Replaced::Done { backup: Some(kept) }) =
        replace_connection(&home.0, &entry, &new_pair())
    else {
        panic!()
    };
    assert_eq!(
        std::fs::read(kept).unwrap(),
        codex::connection_bytes(BANK, "/old.token")
    );
    assert_eq!(
        codex::read_connection(&path).unwrap(),
        Some((BANK.into(), "/banks/new.token".into()))
    );
    assert_eq!(
        replace_connection(&home.0, &entry, &new_pair()),
        Ok(Replaced::Done { backup: None })
    );
    let other = Pair {
        url: BANK.into(),
        file: "/third.token".into(),
    };
    assert_eq!(
        replace_connection(&home.0, &entry, &other),
        Ok(Replaced::Changed)
    );
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        replace_connection(&home.0, &entry, &new_pair()),
        Ok(Replaced::Changed)
    );
}

/// A saved connection to a bank without a token is an arrangement of its own.
#[test]
fn a_saved_connection_without_a_token_is_not_given_one() {
    let home = Home::new();
    let path = codex::connection_path(&home.0);
    crate::board::state::private_dir(path.parent().unwrap()).unwrap();
    crate::board::state::atomic_create(&path, &codex::connection_bytes(BANK, "")).unwrap();
    let Found::Entry(entry) = read_connection(&home.0) else {
        panic!()
    };
    assert_eq!(entry.file, Setting::Unset);
    let error = replace_connection(&home.0, &entry, &new_pair()).unwrap_err();
    assert!(error.contains("takes no token"), "{error}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        codex::connection_bytes(BANK, "")
    );
}

/// The token that a registration holds itself, for a comparison only.
#[test]
fn a_registration_can_hold_a_token_itself() {
    for (server, held) in [
        (
            json!({"command": "x", "env": {TOKEN_KEY: "t-env"}}),
            Some("t-env"),
        ),
        (
            json!({"url": BANK, "http_headers": {"authorization": "Bearer t-header"}}),
            Some("t-header"),
        ),
        (
            json!({"url": BANK, "http_headers": {"Authorization": "Basic x"}}),
            None,
        ),
        (json!({"url": BANK, "bearer_token_env_var": "TOKEN"}), None),
        (json!({"command": "x", "env": {FILE_KEY: "/x.token"}}), None),
    ] {
        let entry = entry(&server);
        assert_eq!(entry.token().as_deref(), held, "{server}");
        assert!(!format!("{entry:?}").contains("t-"), "{server}");
    }
}

/// Such an entry is not changed, and the token file it names still counts.
#[test]
fn an_entry_with_another_spelling_still_names_its_token_file() {
    let lower = FILE_KEY.to_lowercase();
    let named = |env: Value| {
        let entry = entry_on(&json!({"command": "x", "env": env}), true);
        assert_eq!(entry.kind, Kind::Other);
        entry.file
    };
    let text = |text: &str| Setting::Text(text.to_owned());
    assert_eq!(named(json!({&lower: "/x"})), text("/x"));
    assert_eq!(named(json!({&lower: "/x", FILE_KEY: "/x"})), text("/x"));
    assert_eq!(named(json!({&lower: "/x", FILE_KEY: "/y"})), Setting::Other);
    assert_eq!(named(json!({URL_KEY.to_lowercase(): BANK})), Setting::Unset);
}

/// Windows reads a variable's name without regard to its case. An entry with
/// another spelling of ours names a bank that this client would not see.
#[test]
fn another_spelling_of_a_variable_is_not_read_as_a_missing_one() {
    let lower = URL_KEY.to_lowercase();
    for (names, on_windows) in [
        (vec![URL_KEY, FILE_KEY, "Path"], false),
        (vec![lower.as_str(), FILE_KEY], true),
        (vec![URL_KEY, lower.as_str()], true),
        (vec!["Pseudolife_Mcp_Token"], true),
    ] {
        assert_eq!(
            super::super::other_spelling(names.clone(), true),
            on_windows
        );
        assert!(!super::super::other_spelling(names, false));
    }
    let found = entry(&json!({"command": "x", "env": {lower: BANK, FILE_KEY: "/x"}}));
    let kind = if cfg!(windows) {
        Kind::Other
    } else {
        Kind::Program
    };
    assert_eq!(found.kind, kind);
}

/// Codex is asked outside of every project first, and about the projects only
/// when it matters.
#[tokio::test]
async fn codex_is_asked_what_else_sets_the_connection() {
    let home = Home::new();
    home.write(CONFIG);
    let work = home.0.join("work");
    std::fs::create_dir_all(work.join(".codex")).unwrap();
    std::fs::write(work.join(".codex/config.toml"), "").unwrap();
    let mut held = user(CONFIG);
    held["projects"][work.to_str().unwrap()] = json!({"trust_level": "trusted"});
    let mut fake = FakeCodex::new(&home.0, held);
    let entry = found(&home);
    let starts = Starts::default();
    for everywhere in [false, true] {
        let told = told_through(&mut fake, &home.0, everywhere, &starts);
        let told = told.await.unwrap();
        assert_eq!(told.undecided(&entry), None);
        assert_eq!(told.projects.found.len(), usize::from(everywhere));
    }
    fake.project = json!({URL_KEY: "https://other.example.com"});
    let told = told_through(&mut fake, &home.0, false, &starts);
    let why = told.await.unwrap().undecided(&entry).unwrap();
    assert!(why.starts_with("another configuration of Codex"), "{why}");
}
