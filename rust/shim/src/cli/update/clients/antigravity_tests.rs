use super::*;
use crate::setup::files;
use std::cell::RefCell;

const BANK: &str = "http://127.0.0.1:8765";
const REMOTE: &str = "https://bank.example.com";
const OTHER: &str = "https://other.example.com";

const AGAIN: &str = "pseudolife-mcp update --clients-only --daemon-url https://used.example.com";

/// `step` in a run that was given an address.
fn step(
    config: &Path,
    layout: &runtime::Layout,
    local: impl Fn() -> Option<Local>,
    voices: impl Fn() -> Result<Vec<Voice>, String>,
    probe: &dyn Probe,
) -> Option<Value> {
    super::step(config, layout, local, voices, probe, AGAIN)
}

/// Banks that answer, with the token each accepts (`None`: no token needed),
/// and every credential sent to them. One in `down` fails after its health check.
#[derive(Default)]
struct Banks {
    down: bool,
    known: Vec<(&'static str, Option<&'static str>)>,
    sent: RefCell<Vec<(String, String)>>,
}
impl Banks {
    fn new(known: &[(&'static str, Option<&'static str>)]) -> Self {
        Self {
            known: known.to_vec(),
            ..Self::default()
        }
    }
}
impl Probe for Banks {
    fn needs_token(&self, url: &str) -> Option<bool> {
        let (_, token) = self.known.iter().find(|(known, _)| *known == url)?;
        Some(token.is_some())
    }
    fn accepts(&self, url: &str, token: &str) -> Answer {
        self.sent.borrow_mut().push((url.into(), token.into()));
        let accepted = |(known, held): &(&str, Option<&str>)| *known == url && *held == Some(token);
        match self.down {
            true => Answer::Unclear,
            false if self.known.iter().any(accepted) => Answer::Accepted,
            false => Answer::Refused,
        }
    }
}

struct Home {
    path: PathBuf,
    layout: runtime::Layout,
}
impl Home {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("antigravity-step-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&path).unwrap();
        let path = std::fs::canonicalize(path).unwrap();
        #[cfg(windows)]
        let path = PathBuf::from(path.to_str().unwrap().trim_start_matches(r"\\?\"));
        std::fs::create_dir_all(path.join(".gemini/config")).unwrap();
        let layout = runtime::Layout {
            root: path.join("runtimes"),
            launcher: path.join("bin/pseudolife-mcp"),
            user_bin: None,
            user_path: false,
        };
        Self { path, layout }
    }
    fn config(&self) -> PathBuf {
        self.path.join(".gemini/config/mcp_config.json")
    }
    fn write(&self, env: Value) {
        let entry = json!({"command": self.layout.launcher, "args": [], "env": env});
        self.write_entry(entry);
    }
    fn write_entry(&self, entry: Value) {
        let data = json!({"mcpServers": {"other": {"command": "other"}, "pseudolife-memory": entry}, "keep": 1});
        std::fs::write(self.config(), data.to_string()).unwrap();
    }
    fn guide(&self) {
        self.write(json!({"PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1"}));
    }
    fn env(&self) -> Value {
        let data: Value = serde_json::from_slice(&self.bytes()).unwrap();
        assert_eq!(data["keep"], 1);
        assert_eq!(data["mcpServers"]["other"]["command"], "other");
        data["mcpServers"]["pseudolife-memory"]["env"].clone()
    }
    fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.config()).unwrap()
    }
    fn token(&self, name: &str, token: &str) -> PathBuf {
        let path = self.path.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        files::create_exclusive(&path, token.as_bytes()).unwrap();
        path
    }
    fn step(
        &self,
        local: Option<(&str, Option<&str>)>,
        voices: &[(&str, &str, Option<&Path>)],
        banks: &Banks,
    ) -> (String, String) {
        let local = || {
            local.map(|(url, token)| Local {
                url: url.into(),
                token: Ok(token.map(str::to_owned)),
            })
        };
        let voices = || {
            Ok(voices
                .iter()
                .map(|(who, url, file)| {
                    let mut env = json!({"PSEUDOLIFE_MCP_DAEMON_URL": url});
                    if let Some(file) = file {
                        env["PSEUDOLIFE_MCP_TOKEN_FILE"] = json!(file);
                    }
                    voice(
                        &self.config(),
                        who,
                        &json!({"command": "x", "env": env}),
                        None,
                    )
                    .unwrap()
                })
                .collect())
        };
        let row = step(&self.config(), &self.layout, local, voices, banks).unwrap();
        let text = |key: &str| row[key].as_str().unwrap().to_owned();
        (text("state"), text("detail"))
    }
    /// The step leaves the entry byte for byte and sends no credential.
    fn untouched(
        &self,
        local: Option<(&str, Option<&str>)>,
        voices: &[(&str, &str, Option<&Path>)],
        banks: &Banks,
    ) -> String {
        let before = self.bytes();
        let (state, detail) = self.step(local, voices, banks);
        assert_eq!(state, "left", "{detail}");
        assert_eq!(self.bytes(), before);
        assert!(banks.sent.borrow().is_empty());
        assert!(!self.path.join(".pseudolife-mcp").exists());
        detail
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn the_guides_entry_is_finished_from_the_bank_on_this_machine() {
    let home = Home::new();
    home.guide();
    let banks = Banks::new(&[(BANK, Some("token-one"))]);
    let local = Some((BANK, Some("token-one")));
    // Another client's own token for the same bank is no contradiction.
    let gemini = home.token("gemini.token", "token-gemini");
    let voices = [(
        "Gemini CLI",
        "http://localhost:8765",
        Some(gemini.as_path()),
    )];
    let (state, detail) = home.step(local, &voices, &banks);
    assert_eq!(state, "completed", "{detail}");
    let env = home.env();
    assert_eq!(env["PSEUDOLIFE_MCP_DAEMON_URL"], BANK);
    let file = PathBuf::from(env["PSEUDOLIFE_MCP_TOKEN_FILE"].as_str().unwrap());
    assert_eq!(read_token(&file).as_deref(), Some("token-one"));
    let settled = home.bytes();
    assert_eq!(home.step(local, &voices, &banks).0, "current");
    assert_eq!(home.bytes(), settled);
}

#[test]
fn a_new_token_of_the_bank_on_this_machine_reaches_our_entry() {
    let home = Home::new();
    home.guide();
    home.step(
        Some((BANK, Some("token-one"))),
        &[],
        &Banks::new(&[(BANK, Some("token-one"))]),
    );
    let banks = Banks::new(&[(BANK, Some("token-two"))]);
    let local = Some((BANK, Some("token-two")));
    assert_eq!(home.step(local, &[], &banks).0, "repaired");
    let file = home.env()["PSEUDOLIFE_MCP_TOKEN_FILE"].clone();
    assert_eq!(
        read_token(Path::new(file.as_str().unwrap())).as_deref(),
        Some("token-two")
    );
    // Lost, then found again: a new file each time, never a refilled one.
    std::fs::remove_file(file.as_str().unwrap()).unwrap();
    assert_eq!(home.step(local, &[], &banks).0, "repaired");
    assert_ne!(home.env()["PSEUDOLIFE_MCP_TOKEN_FILE"], file);
}

/// `localhost` can reach another bank than 127.0.0.1 on the same port: through
/// a tunnel on the other address family, or this bank while that tunnel is down.
#[test]
fn our_entry_is_never_repaired_with_the_bank_at_another_spelling() {
    const NAMED: &str = "http://localhost:8765";
    let home = Home::new();
    let docker = home.token("bank.token", "token-docker");
    let others = [("Codex", BANK, Some(docker.as_path()))];
    let local = Some((BANK, Some("token-docker")));
    let own = home.token("own.token", "token-tunnel");
    let gone = home.path.join("gone.token");
    // The tunnel's bank has a new token, the tunnel is down, the file is lost.
    for (at_name, file) in [
        ("token-new", &own),
        ("token-docker", &own),
        ("token-tunnel", &gone),
    ] {
        let pair = Pair {
            url: NAMED.into(),
            file: Some(file.clone()),
        };
        entry::record(&home.config(), &pair).unwrap();
        home.write(entry::settings(&pair));
        let before = home.bytes();
        for (local, voices) in [(local, &others[..]), (local, &[][..]), (None, &others[..])] {
            let banks = Banks::new(&[(BANK, Some("token-docker")), (NAMED, Some(at_name))]);
            let (state, detail) = home.step(local, voices, &banks);
            assert_eq!(state, "left", "{detail}");
            let command = format!("pseudolife-mcp connect {NAMED} --read-code ");
            assert!(detail.contains(&command), "{detail}");
            assert_eq!(home.bytes(), before);
            // Only its own token, and only to its own address.
            let sent = banks.sent.borrow();
            let own = (NAMED.to_owned(), "token-tunnel".to_owned());
            assert!(sent.iter().all(|sent| *sent == own), "{sent:?}");
        }
    }
    // This bank gives each client its own token, and none to Antigravity.
    // Another client's token at the entry's address is not taken for it.
    let gemini = home.token("gemini-own.token", "token-gemini");
    let item = json!({"command": "x", "env": {
        "PSEUDOLIFE_MCP_DAEMON_URL": NAMED, "PSEUDOLIFE_MCP_TOKEN_FILE": gemini}});
    let before = home.bytes();
    for token in [
        Err("none for antigravity".to_owned()),
        Ok(Some("token-docker".into())),
        Ok(None),
    ] {
        let banks = Banks::new(&[(NAMED, Some("token-gemini")), (BANK, Some("token-gemini"))]);
        let local = || {
            Some(Local {
                url: BANK.into(),
                token: token.clone(),
            })
        };
        let voices = || Ok(vec![voice(&home.config(), "gemini", &item, None).unwrap()]);
        let row = step(&home.config(), &home.layout, local, voices, &banks).unwrap();
        assert_eq!(row["state"], "left", "{row}");
        assert!(row["detail"].as_str().unwrap().contains(BANK), "{row}");
        assert_eq!(home.bytes(), before);
    }
    // Another client's token for exactly that address still repairs it, and
    // the guide's entry is still finished at the address that was checked.
    let same = home.token("same.token", "token-new");
    let banks = Banks::new(&[(NAMED, Some("token-new")), (BANK, Some("token-docker"))]);
    let voices = [("Codex", NAMED, Some(same.as_path()))];
    assert_eq!(home.step(None, &voices, &banks).0, "repaired");
    assert_eq!(home.env()["PSEUDOLIFE_MCP_DAEMON_URL"], NAMED);
    home.guide();
    assert_eq!(home.step(local, &voices, &banks).0, "completed");
    assert_eq!(home.env()["PSEUDOLIFE_MCP_DAEMON_URL"], BANK);
}

#[test]
fn a_bank_with_a_token_for_each_client_never_lends_another_clients() {
    let home = Home::new();
    home.guide();
    let before = home.bytes();
    let gemini = home.token("gemini.token", "token-gemini");
    let banks = Banks::new(&[(BANK, Some("token-gemini"))]);
    let running = json!({
        "NetworkSettings": {"Ports": {"8765/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8765"}]}},
        "Config": {"Env": ["PSEUDOLIFE_MCP_TOKENS=token-gemini:gemini"]},
    });
    let item = json!({"command": "x", "env": {
        "PSEUDOLIFE_MCP_DAEMON_URL": BANK, "PSEUDOLIFE_MCP_TOKEN_FILE": gemini}});
    let voices = || Ok(vec![voice(&home.config(), "gemini", &item, None).unwrap()]);
    let row = step(
        &home.config(),
        &home.layout,
        || local(&running, BANK),
        voices,
        &banks,
    )
    .unwrap();
    assert_eq!(row["state"], "left", "{row}");
    assert!(
        row["detail"]
            .as_str()
            .unwrap()
            .contains("none for antigravity"),
        "{row}"
    );
    assert_eq!(home.bytes(), before);
    assert!(banks.sent.borrow().is_empty());
}

#[test]
fn a_token_file_the_user_chose_stays_while_the_bank_accepts_it() {
    let home = Home::new();
    let chosen = home.token("chosen.token", "token-mine");
    let pair = Pair {
        url: REMOTE.into(),
        file: Some(chosen.clone()),
    };
    entry::record(&home.config(), &pair).unwrap();
    home.write(entry::settings(&pair));
    let before = home.bytes();
    let other = home.token("other.token", "token-other");
    let voices = [("Codex", REMOTE, Some(other.as_path()))];
    let accepts = |token| Banks::new(&[(REMOTE, Some(token))]);
    let state = |banks: &Banks| home.step(None, &voices, banks);
    assert_eq!(state(&accepts("token-mine")).0, "current");
    // No answer is no refusal, and says to try again.
    let down = Banks {
        down: true,
        ..accepts("token-other")
    };
    assert_eq!(state(&down).0, "failed");
    assert_eq!(home.bytes(), before);
    // Refused, it is as good as lost.
    assert_eq!(state(&accepts("token-other")).0, "repaired");
    assert_ne!(home.bytes(), before);
    assert_eq!(read_token(&chosen).as_deref(), Some("token-mine"));
}

#[test]
fn an_entry_the_bank_refuses_is_never_called_current() {
    let home = Home::new();
    let file = home.token("chosen.token", "token-old");
    let pair = Pair {
        url: REMOTE.into(),
        file: Some(file.clone()),
    };
    entry::record(&home.config(), &pair).unwrap();
    home.write(entry::settings(&pair));
    let before = home.bytes();
    let new = home.token("new.token", "token-new");
    let elsewhere = ("Gemini CLI", OTHER, Some(new.as_path()));
    let stale = ("Gemini CLI", REMOTE, Some(file.as_path()));
    let fresh = ("Codex", REMOTE, Some(new.as_path()));
    for voices in [vec![], vec![elsewhere], vec![stale, fresh], vec![stale]] {
        let banks = Banks::new(&[(REMOTE, Some("token-new")), (OTHER, Some("token-new"))]);
        let (state, detail) = home.step(None, &voices, &banks);
        assert_eq!(state, "left", "{detail}");
        assert!(
            detail.contains("does not accept Antigravity's token"),
            "{detail}"
        );
        assert!(detail.contains("pseudolife-mcp connect "), "{detail}");
        assert_eq!(home.bytes(), before);
        assert!(banks.sent.borrow().iter().all(|(url, _)| url == REMOTE));
    }
}

#[test]
fn a_client_machine_gets_its_own_copy_of_the_token_the_others_share() {
    let home = Home::new();
    home.guide();
    let shared = home.token("bank.token", "token-shared");
    let copy = home.token("copy.token", "token-shared");
    let voices = [
        ("Gemini CLI", REMOTE, Some(copy.as_path())),
        ("Claude Code", REMOTE, Some(shared.as_path())),
        ("Claude Desktop", REMOTE, None),
    ];
    let banks = Banks::new(&[(REMOTE, Some("token-shared"))]);
    let named =
        |home: &Home| PathBuf::from(home.env()["PSEUDOLIFE_MCP_TOKEN_FILE"].as_str().unwrap());
    let (state, detail) = home.step(None, &voices, &banks);
    assert_eq!(state, "completed", "{detail}");
    // A file another client names can later hold another bank's token.
    let first = named(&home);
    assert!(first != shared && first != copy);
    assert_eq!(read_token(&first).as_deref(), Some("token-shared"));
    let settled = home.bytes();
    assert_eq!(home.step(None, &voices, &banks).0, "current");
    assert_eq!(home.bytes(), settled);
    // Lost, then replaced by the bank: the copy follows the other clients.
    std::fs::remove_file(&first).unwrap();
    assert_eq!(home.step(None, &voices, &banks).0, "repaired");
    let second = home.token("second.token", "token-second");
    let voices = [("Gemini CLI", REMOTE, Some(second.as_path()))];
    let banks = Banks::new(&[(REMOTE, Some("token-second"))]);
    assert_eq!(home.step(None, &voices, &banks).0, "repaired");
    assert_eq!(read_token(&named(&home)).as_deref(), Some("token-second"));
    // Another client's stale token does not disturb a working entry.
    let stale = home.token("stale.token", "token-stale");
    let before = home.bytes();
    let voices = [("Gemini CLI", REMOTE, Some(stale.as_path()))];
    assert_eq!(home.step(None, &voices, &banks).0, "current");
    assert_eq!(home.bytes(), before);
}

/// The repair of our own entry follows the same rules as the first setup.
#[test]
fn a_repair_never_borrows_a_token_or_ignores_another_bank() {
    let gemini = json!(["PSEUDOLIFE_MCP_TOKENS=token-gemini:gemini"]);
    let single = json!(["PSEUDOLIFE_MCP_TOKEN=token-new"]);
    for (env, other) in [(gemini, BANK), (single, REMOTE)] {
        let home = Home::new();
        let pair = Pair {
            url: BANK.into(),
            file: Some(
                entry::local_token_base(&home.config())
                    .unwrap()
                    .with_extension(format!("{}.token", uuid::Uuid::new_v4())),
            ),
        };
        entry::record(&home.config(), &pair).unwrap();
        home.write(entry::settings(&pair));
        let before = home.bytes();
        let file = home.token("gemini.token", "token-gemini");
        let running = json!({
            "NetworkSettings": {"Ports": {"8765/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8765"}]}},
            "Config": {"Env": env},
        });
        let item = json!({"command": "x", "env": {
            "PSEUDOLIFE_MCP_DAEMON_URL": other, "PSEUDOLIFE_MCP_TOKEN_FILE": file}});
        let banks = Banks::new(&[(BANK, Some("token-gemini")), (REMOTE, Some("token-gemini"))]);
        let row = step(
            &home.config(),
            &home.layout,
            || local(&running, BANK),
            || Ok(vec![voice(&home.config(), "gemini", &item, None).unwrap()]),
            &banks,
        )
        .unwrap();
        assert_eq!(row["state"], "left", "{row}");
        assert_eq!(home.bytes(), before);
        assert!(banks.sent.borrow().is_empty());
    }
}

/// A client machine may know its bank's address only from the user's command.
#[test]
fn a_repeat_names_the_address_this_run_was_given() {
    let command = "pseudolife-mcp update --clients-only";
    assert_eq!(again(Origin::Default, BANK), command);
    // Codex can have saved another bank, so the default one is named as well.
    for (origin, url) in [(Origin::Explicit, BANK), (Origin::Saved, REMOTE)] {
        assert_eq!(again(origin, url), format!("{command} --daemon-url {url}"));
    }
    // A shell can expand the brackets of an IPv6 address.
    let quoted = "\"http://[::1]:9000\"";
    assert_eq!(
        again(Origin::Explicit, "http://[::1]:9000/"),
        format!("{command} --daemon-url {quoted}")
    );
    assert!(open_bank("http://[::1]:9000").contains(&format!(" connect {quoted} --client")));
    assert!(entry::connect_command("http://[::1]:9000", None).contains(quoted));
    assert!(entry::connect_command(ANY_BANK, None).contains(&format!(" connect {ANY_BANK} ")));
    // Never a credential in what the user, or a log, reads.
    for url in [
        "https://me:secret@bank.example.com",
        "https://bank.example.com/?key=secret",
    ] {
        assert_eq!(again(Origin::Explicit, url), command);
    }
}

/// What the entry's own bank said about tokens stands when a second question
/// to it gets no answer.
#[test]
fn an_open_bank_that_stops_answering_still_gets_its_command() {
    struct Once(std::cell::Cell<bool>);
    impl Probe for Once {
        fn needs_token(&self, _: &str) -> Option<bool> {
            (!self.0.replace(true)).then_some(false)
        }
        fn accepts(&self, _: &str, _: &str) -> Answer {
            Answer::Unclear
        }
    }
    let home = Home::new();
    let port = "http://127.0.0.1:9000";
    let pair = Pair {
        url: port.into(),
        file: Some(home.path.join("gone.token")),
    };
    entry::record(&home.config(), &pair).unwrap();
    home.write(entry::settings(&pair));
    let item = json!({"command": "x", "env": {"PSEUDOLIFE_MCP_DAEMON_URL": port}});
    let voices = || Ok(vec![voice(&home.config(), "codex", &item, None).unwrap()]);
    let once = Once(false.into());
    let row = step(&home.config(), &home.layout, || None, voices, &once).unwrap();
    let detail = row["detail"].as_str().unwrap();
    assert!(
        detail.ends_with(&format!("connect {port} --client antigravity")),
        "{detail}"
    );
}

/// Following the command repairs the entry, it never moves it to another bank.
#[test]
fn the_command_for_an_entry_of_our_own_names_its_own_bank() {
    let home = Home::new();
    let pair = Pair {
        url: REMOTE.into(),
        file: Some(home.token("own.token", "token-old")),
    };
    entry::record(&home.config(), &pair).unwrap();
    home.write(entry::settings(&pair));
    let before = home.bytes();
    let (r, o) = (home.token("r", "token-r"), home.token("o", "token-o"));
    let (same, other) = (
        ("Gemini CLI", REMOTE, Some(r.as_path())),
        ("Codex", OTHER, Some(o.as_path())),
    );
    let banks = Banks::new(&[(REMOTE, Some("token-new")), (OTHER, Some("token-o"))]);
    let all = |voices: &[_]| home.step(None, voices, &banks);
    // The others use another bank, two banks, this bank with a token it does
    // not accept either, or nothing is known.
    for (state, detail) in [all(&[other]), all(&[same, other]), all(&[same]), all(&[])] {
        assert_eq!(state, "left", "{detail}");
        let command = format!("pseudolife-mcp connect {REMOTE} ");
        assert!(detail.contains(&command), "{detail}");
        assert_eq!(detail.matches("pseudolife-mcp connect ").count(), 1);
    }
    // The same port under another name can be another bank.
    let (own, spelled) = ("http://localhost:9000", "http://127.0.0.1:9000");
    let alias = Home::new();
    let pair = Pair {
        url: own.into(),
        file: Some(alias.token("own.token", "token-old")),
    };
    entry::record(&alias.config(), &pair).unwrap();
    alias.write(entry::settings(&pair));
    let stale = alias.token("r", "token-r");
    let two = Banks::new(&[(own, Some("token-new")), (spelled, Some("token-new"))]);
    for file in [Some(stale.as_path()), None] {
        let (_, detail) = alias.step(None, &[("Codex", spelled, file)], &two);
        assert!(detail.contains(&format!("connect {own} ")), "{detail}");
    }
    // There the other one asks for no token, and the entry's file is gone.
    let lost = Pair {
        url: own.into(),
        file: Some(alias.path.join("gone.token")),
    };
    entry::record(&alias.config(), &lost).unwrap();
    alias.write(entry::settings(&lost));
    let split = Banks::new(&[(own, Some("token-new")), (spelled, None)]);
    let (state, detail) = alias.step(None, &[("Codex", spelled, None)], &split);
    assert_eq!(state, "left", "{detail}");
    assert!(
        detail.contains(&format!("connect {own} --read-code ")),
        "{detail}"
    );
    // A registration that cannot be read.
    let unread = || Err("x".to_owned());
    let row = step(&home.config(), &home.layout, || None, unread, &banks).unwrap();
    let detail = row["detail"].as_str().unwrap();
    assert!(detail.contains(&format!("connect {REMOTE} ")), "{detail}");
    assert_eq!(home.bytes(), before);
    // The entry's own token went only to its own bank.
    let sent = banks.sent.borrow();
    assert!(sent.iter().all(|(url, _)| url == REMOTE), "{sent:?}");
}

#[test]
fn an_unknown_or_contradicted_bank_changes_nothing_and_names_one_command() {
    let file = |home: &Home, name: &str, token: &str| home.token(name, token);
    let banks = Banks::new(&[
        (BANK, Some("token-one")),
        (REMOTE, Some("token-r")),
        (OTHER, Some("token-o")),
    ]);
    let home = Home::new();
    home.guide();
    let r = file(&home, "r.token", "token-r");
    let o = file(&home, "o.token", "token-o");
    let command = |detail: &str| assert!(detail.contains("pseudolife-mcp connect "), "{detail}");
    // Nothing else on this machine names a bank.
    command(&home.untouched(None, &[], &banks));
    // Two clients name two banks.
    let two = [
        ("Gemini CLI", REMOTE, Some(r.as_path())),
        ("Codex", OTHER, Some(o.as_path())),
    ];
    let detail = home.untouched(None, &two, &banks);
    command(&detail);
    assert!(
        detail.contains("Gemini CLI") && detail.contains("Codex"),
        "{detail}"
    );
    // A local bank still runs, but a client already moved to another one.
    let moved = [("Codex", REMOTE, Some(r.as_path()))];
    command(&home.untouched(Some((BANK, Some("token-one"))), &moved, &banks));
    // One address, two tokens.
    let second = file(&home, "r2.token", "token-second");
    let split = [
        ("Gemini CLI", REMOTE, Some(r.as_path())),
        ("Codex", REMOTE, Some(second.as_path())),
    ];
    command(&home.untouched(None, &split, &banks));
    // An address without a token file, and one whose file is gone.
    command(&home.untouched(None, &[("Codex", REMOTE, None)], &banks));
    let gone = home.path.join("gone.token");
    command(&home.untouched(None, &[("Codex", REMOTE, Some(&gone))], &banks));
}

#[test]
fn a_bank_that_refuses_or_does_not_answer_changes_nothing() {
    let home = Home::new();
    home.guide();
    let before = home.bytes();
    let file = home.token("r.token", "token-old");
    let voices = [("Codex", REMOTE, Some(file.as_path()))];
    let refusing = Banks::new(&[(REMOTE, Some("token-new"))]);
    let (state, detail) = home.step(None, &voices, &refusing);
    assert_eq!(state, "left", "{detail}");
    let (state, detail) = home.step(None, &voices, &Banks::default());
    assert_eq!(state, "failed", "{detail}");
    assert!(detail.ends_with(&format!("Retry: {AGAIN}")), "{detail}");
    let failing = Banks {
        down: true,
        ..Banks::new(&[(REMOTE, Some("token-old"))])
    };
    assert_eq!(home.step(None, &voices, &failing).0, "failed");
    assert_eq!(home.bytes(), before);
    // A credential only ever went to the address its own client uses.
    assert_eq!(
        *refusing.sent.borrow(),
        [(REMOTE.to_owned(), "token-old".to_owned())]
    );
}

#[test]
fn an_entry_that_is_not_ours_is_reported_and_left() {
    let home = Home::new();
    let file = home.token("r.token", "token-r");
    let voices = [("Codex", REMOTE, Some(file.as_path()))];
    let banks = Banks::new(&[(REMOTE, Some("token-r"))]);
    let launcher = json!(home.layout.launcher);
    let guide = json!({"PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1"});
    let mut literal = guide.clone();
    literal["PSEUDOLIFE_MCP_TOKEN"] = json!("token-r");
    let mut address = guide.clone();
    address["PSEUDOLIFE_MCP_DAEMON_URL"] = json!(REMOTE);
    for entry in [
        json!({"command": home.path.join("bin/other"), "args": [], "env": guide}),
        json!({"command": launcher, "args": ["serve"], "env": guide}),
        json!({"command": launcher, "args": [], "env": guide, "disabled": true}),
        json!({"command": launcher, "args": [], "env": literal}),
        json!({"command": launcher, "args": [], "env": address}),
        json!({"serverUrl": REMOTE}),
    ] {
        home.write_entry(entry);
        home.untouched(None, &voices, &banks);
    }
}

#[test]
fn a_machine_without_an_entry_has_no_row() {
    let home = Home::new();
    let none = |home: &Home| {
        step(
            &home.config(),
            &home.layout,
            || panic!("Docker was asked"),
            || panic!("other clients were read"),
            &Banks::default(),
        )
        .is_none()
    };
    assert!(none(&home));
    std::fs::write(home.config(), r#"{"mcpServers": {"other": {}}}"#).unwrap();
    assert!(none(&home));
}

#[test]
fn only_a_port_this_machines_container_publishes_is_its_bank() {
    let running = |ip: &str, port: &str| {
        json!({
            "NetworkSettings": {"Ports": {"8765/tcp": [{"HostIp": ip, "HostPort": port}]}},
            "Config": {"Env": ["PSEUDOLIFE_MCP_TOKEN=single", "PSEUDOLIFE_MCP_TOKENS=mine:antigravity,x:codex"]},
        })
    };
    let found = |ip: &str, port: &str, url: &str| {
        local(&running(ip, port), url).map(|bank| {
            assert_eq!(bank.token, Ok(Some("mine".to_owned())));
            bank.url
        })
    };
    assert_eq!(found("127.0.0.1", "8765", BANK).as_deref(), Some(BANK));
    // `localhost` may reach a program the container does not publish to.
    let named = found("127.0.0.1", "8765", "http://localhost:8765");
    assert_eq!(named.as_deref(), Some(BANK));
    assert_eq!(found("0.0.0.0", "8765", BANK).as_deref(), Some(BANK));
    assert_eq!(found("127.0.0.1", "8765", "http://[::1]:8765"), None);
    assert_eq!(found("127.0.0.1", "9000", BANK), None);
    assert_eq!(found("192.0.2.4", "8765", BANK), None);
    assert_eq!(found("127.0.0.1", "8765", REMOTE), None);
    assert!(local(&json!({"NetworkSettings": {"Ports": {}}}), BANK).is_none());
}

#[test]
fn a_registration_binds_its_token_only_to_an_address_of_its_own() {
    let home = Home::new();
    let file = home.token("r.token", "token-r");
    let read = |item: Value, ambient: Option<&str>| {
        voice(&home.config(), "codex", &item, ambient).map(|voice| {
            let token = match voice.token {
                Held::None => None,
                Held::Token(token) => Some(token),
                Held::Compared(token, _) => Some(format!("compared {token}")),
                Held::Shared(token) => Some(format!("shared {token}")),
                Held::Unusable(_) => Some("unusable".into()),
            };
            (voice.url, token)
        })
    };
    let token = |token: &str| Some(token.to_owned());
    let own = json!({"command": "x", "env": {"PSEUDOLIFE_MCP_DAEMON_URL": REMOTE, "PSEUDOLIFE_MCP_TOKEN_FILE": file}});
    assert_eq!(
        read(own, Some(OTHER)),
        Ok((REMOTE.into(), token("token-r")))
    );
    // The updater's environment may not be this client's.
    let bare = json!({"command": "x", "env": {"PSEUDOLIFE_MCP_TOKEN_FILE": file}});
    assert_eq!(read(bare.clone(), Some(OTHER)), Ok((OTHER.into(), None)));
    assert_eq!(read(bare, None), Ok((BANK.into(), None)));
    let literal = json!({"command": "x", "env": {"PSEUDOLIFE_MCP_DAEMON_URL": REMOTE, "PSEUDOLIFE_MCP_TOKEN": "token-l"}});
    assert_eq!(read(literal, None), Ok((REMOTE.into(), token("token-l"))));
    let gone = json!({"command": "x", "env": {"PSEUDOLIFE_MCP_DAEMON_URL": REMOTE, "PSEUDOLIFE_MCP_TOKEN_FILE": home.path.join("gone")}});
    assert_eq!(read(gone, None), Ok((REMOTE.into(), token("unusable"))));
    let http = json!({"type": "http", "url": "https://bank.example.com/mcp", "headers": {"authorization": "bearer  token-h"}});
    assert_eq!(
        read(http, None),
        Ok((REMOTE.into(), token("compared token-h")))
    );
    let odd = json!({"command": "x", "env": {"PSEUDOLIFE_MCP_DAEMON_URL": "${BANK}"}});
    assert!(read(odd, None).is_err());
    assert!(read(json!({"type": "http"}), None).is_err());
}

/// A client-only setup and an install of a bank on this machine fill the same
/// default files. Only a container here makes their token doubtful.
#[test]
fn a_clients_default_file_counts_unless_a_bank_is_installed_here() {
    for name in ["claude-code", "claude-desktop", "gemini"] {
        let home = Home::new();
        home.guide();
        let before = home.bytes();
        let file = home.token(&format!(".pseudolife-mcp/{name}.token"), "token-r");
        let own = home.token("codex.token", "token-codex");
        let client = |who: &str, url: &str, file: &Path| {
            let item = json!({"command": "x", "env": {
                "PSEUDOLIFE_MCP_DAEMON_URL": url, "PSEUDOLIFE_MCP_TOKEN_FILE": file}});
            voice(&home.config(), who, &item, None).unwrap()
        };
        let banks = Banks::new(&[(REMOTE, Some("token-r"))]);
        let row = |voices: Vec<Voice>, container: Option<bool>| {
            let voices = || Ok(settle(voices.clone(), || container));
            let row = step(&home.config(), &home.layout, || None, voices, &banks).unwrap();
            let text = |key: &str| row[key].as_str().unwrap().to_owned();
            (text("state"), text("detail"))
        };
        for (container, reason) in [(Some(true), "a bank of its own"), (None, "Start Docker")] {
            let (state, detail) = row(vec![client(name, REMOTE, &file)], container);
            assert_eq!(state, "left", "{detail}");
            assert!(detail.contains(reason), "{detail}");
        }
        // Another client's token is not taken over the doubtful one's head.
        let both = vec![client(name, REMOTE, &file), client("codex", REMOTE, &own)];
        for container in [Some(false), Some(true), None] {
            let (state, detail) = row(both.clone(), container);
            assert_eq!(state, "left", "{detail}");
            assert!(detail.contains("different tokens"), "{detail}");
        }
        assert!(banks.sent.borrow().is_empty());
        assert_eq!(home.bytes(), before);
        // The ordinary client-only machine.
        let (state, detail) = row(vec![client(name, REMOTE, &file)], Some(false));
        assert_eq!(state, "completed", "{detail}");
        // A tunnel puts a remote bank on loopback, so the address proves nothing.
        assert!(client(name, BANK, &file).token == Held::Shared("token-r".into()));
    }
}

/// Another machine's engine cannot say that this one has no container.
#[test]
fn only_this_machines_engine_proves_that_no_bank_is_here() {
    let here = "unix:///run/docker.sock";
    let answer = |endpoint: &'static str, inspect: (i32, &'static str)| {
        let mut update = Update::new(crate::cli::update::Options::default());
        update.docker = "fixture-docker".into();
        update.command_script = Some(Box::new(move |args| {
            let args: Vec<_> = args.iter().map(String::as_str).collect();
            match args[..] {
                ["context", "inspect", ..] => (0, format!("{endpoint}\n")),
                ["--host", host, "inspect", ..] if host == endpoint => {
                    (inspect.0, inspect.1.to_owned())
                }
                _ => panic!("unexpected call: {args:?}"),
            }
        }));
        update.container_here()
    };
    let absent = (1, "Error: No such object: pseudolife-mcp-daemon");
    assert_eq!(answer(here, absent), Some(false));
    assert_eq!(answer(here, (0, "id")), Some(true));
    assert_eq!(
        answer(here, (1, "Cannot connect to the Docker daemon")),
        None
    );
    for elsewhere in ["ssh://bank.example.com", "tcp://10.0.0.7:2375", ""] {
        assert_eq!(answer(elsewhere, absent), None, "{elsewhere}");
    }
    // A Docker named for this run that cannot start is not "no Docker".
    let mut wrong = Update::new(crate::cli::update::Options::default());
    wrong.docker = "no-such-docker-program".into();
    wrong.command_script = Some(Box::new(|_| (1, "missing executable".into())));
    assert_eq!(wrong.container_here(), None);
}

/// Docker is asked after the files were read, and only when it matters.
#[test]
fn the_container_is_asked_only_about_a_default_file() {
    let home = Home::new();
    let item = json!({"command": "x", "env": {
        "PSEUDOLIFE_MCP_DAEMON_URL": REMOTE, "PSEUDOLIFE_MCP_TOKEN": "token-a"}});
    let plain = voice(&home.config(), "codex", &item, None).unwrap();
    let kept = settle(vec![plain], || panic!("Docker was asked"));
    assert!(kept[0].token == Held::Token("token-a".into()));
}

#[test]
fn an_http_bearer_is_compared_and_never_sent() {
    let home = Home::new();
    home.guide();
    let before = home.bytes();
    let banks = Banks::new(&[(REMOTE, Some("token-a"))]);
    let http = |bearer: &str| {
        let item = json!({"type": "http", "url": format!("{REMOTE}/mcp"),
            "headers": {"Authorization": format!("Bearer {bearer}")}});
        voice(&home.config(), "claude-code", &item, None).unwrap()
    };
    let shim = json!({"command": "x", "env": {
        "PSEUDOLIFE_MCP_DAEMON_URL": REMOTE, "PSEUDOLIFE_MCP_TOKEN": "token-a"}});
    let shim = || voice(&home.config(), "codex", &shim, None).unwrap();
    let row = |voices: Vec<Voice>| {
        let row = step(
            &home.config(),
            &home.layout,
            || None,
            || Ok(voices.clone()),
            &banks,
        );
        row.unwrap()["state"].as_str().unwrap().to_owned()
    };
    assert_eq!(row(vec![http("token-a")]), "left");
    assert_eq!(row(vec![http("token-b"), shim()]), "left");
    assert!(banks.sent.borrow().is_empty());
    assert_eq!(home.bytes(), before);
    assert_eq!(row(vec![http("token-a"), shim()]), "completed");
}

/// The user can put a new token in the chosen file while the bank is asked.
#[test]
fn a_token_that_changed_since_the_decision_is_left() {
    let home = Home::new();
    let chosen = home.token("chosen.token", "token-old");
    let pair = Pair {
        url: BANK.into(),
        file: Some(chosen.clone()),
    };
    entry::record(&home.config(), &pair).unwrap();
    home.write(entry::settings(&pair));
    let before = home.bytes();
    let local = || {
        std::fs::write(&chosen, "token-mine").unwrap();
        Some(Local {
            url: BANK.into(),
            token: Ok(Some("token-one".into())),
        })
    };
    let banks = Banks::new(&[(BANK, Some("token-one"))]);
    let row = step(&home.config(), &home.layout, local, || Ok(vec![]), &banks).unwrap();
    assert_eq!(row["state"], "failed", "{row}");
    assert_eq!(home.bytes(), before);
}

/// An entry without a token file inherits the token in Antigravity's
/// environment, so an update never writes one.
#[test]
fn an_open_bank_gets_no_entry_that_could_inherit_a_token() {
    let home = Home::new();
    home.guide();
    let before = home.bytes();
    let gone = home.path.join("gone.token");
    let port = "http://127.0.0.1:9000";
    let banks = Banks::new(&[(BANK, None), (port, None), (REMOTE, None)]);
    // The guide's two settings reach the default address without a token.
    let voices = [("Gemini CLI", BANK, Some(gone.as_path()))];
    let (state, detail) = home.step(Some((BANK, None)), &voices, &banks);
    assert_eq!(state, "current", "{detail}");
    // At another address on this machine the user decides, with a command that
    // needs no token. `connect` refuses an open bank on another machine.
    let command = |url: &str| match url {
        REMOTE => format!("Once the bank has a token: pseudolife-mcp connect {url} --read-code "),
        _ => format!("To use this bank anyway: pseudolife-mcp connect {url} --client antigravity"),
    };
    for (local, voices, url) in [
        (Some((port, None)), vec![], port),
        (None, vec![("Gemini CLI", REMOTE, None)], REMOTE),
    ] {
        let (state, detail) = home.step(local, &voices, &banks);
        assert_eq!(state, "left", "{detail}");
        assert!(detail.contains(&command(url)), "{detail}");
    }
    // An entry of our own whose token file is gone gets the same command for
    // its own bank, whatever the other clients name.
    let elsewhere = [("Gemini CLI", OTHER, None)];
    for (url, voices) in [(BANK, &[][..]), (REMOTE, &[][..]), (REMOTE, &elsewhere[..])] {
        let ours = Home::new();
        let pair = Pair {
            url: url.into(),
            file: Some(gone.clone()),
        };
        entry::record(&ours.config(), &pair).unwrap();
        ours.write(entry::settings(&pair));
        let (state, detail) = ours.step(None, voices, &banks);
        assert_eq!(state, "left", "{detail}");
        assert!(detail.contains(&command(url)), "{detail}");
    }
    // `localhost` can be another bank than the one the guide's entry reaches.
    let named = "http://localhost:8765";
    let voices = [("Gemini CLI", named, None)];
    let both = Banks::new(&[(named, None), (BANK, None)]);
    assert_eq!(home.step(None, &voices, &both).0, "left");
    assert_eq!(home.bytes(), before);
    assert!(banks.sent.borrow().is_empty());
}

#[test]
fn a_bank_that_does_not_answer_is_not_called_current() {
    let home = Home::new();
    home.guide();
    let up = Banks::new(&[(BANK, Some("token-one"))]);
    let local = Some((BANK, Some("token-one")));
    home.step(local, &[], &up);
    let before = home.bytes();
    let down = Banks { down: true, ..up };
    let (state, detail) = home.step(local, &[], &down);
    assert_eq!(state, "left", "{detail}");
    assert!(detail.contains("was not checked"), "{detail}");
    assert!(detail.ends_with(&format!("Retry: {AGAIN}")), "{detail}");
    assert_eq!(home.bytes(), before);
}

/// Another setup can finish the entry between the decision and the write.
#[test]
fn an_entry_that_changed_since_the_decision_is_left() {
    let home = Home::new();
    home.guide();
    let saved = RefCell::new(Vec::new());
    let other = home.token("other.token", "token-other");
    let local = || {
        let pair = Pair {
            url: BANK.into(),
            file: Some(other.clone()),
        };
        entry::record(&home.config(), &pair).unwrap();
        home.write(entry::settings(&pair));
        *saved.borrow_mut() = home.bytes();
        Some(Local {
            url: BANK.into(),
            token: Ok(Some("token-one".into())),
        })
    };
    let banks = Banks::new(&[(BANK, Some("token-one"))]);
    let row = step(&home.config(), &home.layout, local, || Ok(vec![]), &banks).unwrap();
    assert_eq!(row["state"], "failed", "{row}");
    assert_eq!(home.bytes(), *saved.borrow());
}

#[test]
fn a_literal_token_counts_when_the_clients_are_compared() {
    let home = Home::new();
    home.guide();
    let before = home.bytes();
    let banks = Banks::new(&[(REMOTE, Some("token-a"))]);
    let row = |second: &str| {
        let client = |name: &str, token: &str| {
            let item = json!({"command": "x", "env": {
                "PSEUDOLIFE_MCP_DAEMON_URL": REMOTE, "PSEUDOLIFE_MCP_TOKEN": token}});
            voice(&home.config(), name, &item, None).unwrap()
        };
        let voices = || Ok(vec![client("codex", "token-a"), client("gemini", second)]);
        step(&home.config(), &home.layout, || None, voices, &banks).unwrap()
    };
    assert_eq!(row("token-b")["state"], "left");
    assert_eq!(home.bytes(), before);
    assert_eq!(row("token-a")["state"], "completed");
}

#[test]
fn addresses_are_one_bank_only_by_scheme_host_and_port() {
    assert!(same_bank("http://localhost:8765", BANK));
    assert!(same_bank("https://BANK.example.com:443", REMOTE));
    assert!(!same_bank("http://[::1]:8765", BANK));
    assert!(!same_bank("http://127.0.0.1:8766", BANK));
    assert!(!same_bank("http://bank.example.com", REMOTE));
}

#[test]
fn a_remote_docker_engine_is_not_this_machines() {
    for (endpoint, here) in [
        ("unix:///var/run/docker.sock", Some(true)),
        ("npipe:////./pipe/dockerDesktopLinuxEngine", Some(true)),
        ("npipe:////server/pipe/docker_engine", None),
        ("ssh://user@bank.example.com", Some(false)),
        ("tcp://10.0.0.7:2375", Some(false)),
        ("tcp://127.0.0.1:2375", None),
        ("", None),
    ] {
        assert_eq!(on_this_machine(endpoint), here, "{endpoint}");
    }
}

/// A reply that never ends must not hold the update.
#[test]
fn a_bank_that_trickles_its_reply_does_not_hold_the_update() {
    use std::io::{Read, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let slow = std::thread::spawn(move || {
        let (mut client, _) = server.accept().unwrap();
        let _ = client.read(&mut [0; 1024]);
        let _ = client.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\n");
        while client.write_all(b" ").is_ok() {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    });
    assert_eq!(Http.needs_token(&url), None);
    slow.join().unwrap();
}
