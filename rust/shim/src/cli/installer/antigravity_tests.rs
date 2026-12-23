use super::*;
use crate::runtime::Layout;

const BANK: &str = "http://127.0.0.1:8765";
const OTHER: &str = "https://bank.example.com";

/// A home folder with Antigravity's config folder and a launcher path.
struct Home {
    path: PathBuf,
    layout: Layout,
}
impl Home {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("antigravity-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&path).unwrap();
        // macOS keeps its temporary folder behind a link.
        let path = std::fs::canonicalize(path).unwrap();
        #[cfg(windows)]
        let path = PathBuf::from(path.to_str().unwrap().trim_start_matches(r"\\?\"));
        std::fs::create_dir_all(path.join(".gemini/config")).unwrap();
        let layout = Layout {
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
    fn token(&self, name: &str, token: &str) -> PathBuf {
        let path = self.path.join(name);
        files::create_exclusive(&path, token.as_bytes()).unwrap();
        path
    }
    /// The config with `entry` beside another server and a foreign setting.
    fn write(&self, entry: &Value) -> Vec<u8> {
        let data = json!({"mcpServers": {"other": {"command": "other"}, SERVER: entry}, "keep": 1});
        let bytes = serde_json::to_vec(&data).unwrap();
        std::fs::write(self.config(), &bytes).unwrap();
        bytes
    }
    fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.config()).unwrap()
    }
    fn data(&self) -> Value {
        serde_json::from_slice(&self.bytes()).unwrap()
    }
    fn entry(&self) -> Value {
        self.data()["mcpServers"][SERVER].clone()
    }
    fn named_token(&self) -> Option<String> {
        read_token(Path::new(self.entry()["env"][FILE_KEY].as_str()?))
    }
    fn ours(&self, env: Value) -> Value {
        json!({"command": self.layout.launcher, "args": [], "env": env})
    }
    fn run(&self, caller: Caller, url: &str, credential: Credential) -> Result<Done, Refusal> {
        self.run_with(caller, url, credential, || {})
    }
    fn run_with(
        &self,
        caller: Caller,
        url: &str,
        credential: Credential,
        before_write: impl Fn(),
    ) -> Result<Done, Refusal> {
        let config = self.config();
        Setup {
            config: &config,
            launcher: &self.layout.launcher,
            layout: &self.layout,
            url,
            credential,
            base: local_token_base(&config).unwrap(),
            caller,
            seen: None,
        }
        .apply_with(before_write)
    }
    fn install(&self, url: &str, token: &str) -> Result<Done, Refusal> {
        self.run(
            Caller::Installer,
            url,
            Credential::Bank(Some(token.to_owned())),
        )
    }
    fn files(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(self.path.join(".pseudolife-mcp"))
            .into_iter()
            .flatten()
            .map(|item| item.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn a_rerun_after_a_token_change_publishes_a_new_file_and_names_it() {
    let home = Home::new();
    home.write(&home.ours(guide()));
    assert_eq!(home.install(BANK, "token-one"), Ok(Done::Repaired));
    let first = home.entry()["env"][FILE_KEY].clone();
    assert_eq!(home.install(BANK, "token-one"), Ok(Done::Unchanged));
    assert_eq!(home.install(BANK, "token-two"), Ok(Done::Repaired));
    assert_eq!(home.named_token().as_deref(), Some("token-two"));
    assert_ne!(home.entry()["env"][FILE_KEY], first);
    // A late save by Antigravity can bring the first pair back.
    assert_eq!(
        read_token(Path::new(first.as_str().unwrap())).as_deref(),
        Some("token-one")
    );
    let settled = home.bytes();
    assert_eq!(home.install(BANK, "token-two"), Ok(Done::Unchanged));
    assert_eq!(home.bytes(), settled);
    assert_eq!(home.data()["keep"], 1);
    assert_eq!(home.data()["mcpServers"]["other"]["command"], "other");
}

#[test]
fn a_token_change_leaves_an_entry_that_is_not_provably_ours() {
    let refused = |change: &dyn Fn(&Home, &mut Value)| {
        let home = Home::new();
        home.install(BANK, "token-one").unwrap();
        let mut entry = home.entry();
        change(&home, &mut entry);
        let before = home.write(&entry);
        let files = home.files();
        let result = home.install(BANK, "token-two");
        assert!(matches!(result, Err(Refusal::Left(_))), "{result:?}");
        assert_eq!(home.bytes(), before);
        assert_eq!(home.files(), files);
    };
    // No receipt.
    refused(&|home, _| {
        for name in home.files().iter().filter(|name| name.ends_with(".owner")) {
            std::fs::remove_file(home.path.join(".pseudolife-mcp").join(name)).unwrap();
        }
    });
    // The receipt is for another address.
    refused(&|_, entry| entry["env"][URL_KEY] = json!(OTHER));
    // The receipt is for another file.
    refused(&|home, entry| {
        entry["env"][FILE_KEY] = json!(home.token("copied.token", "token-one"));
    });
    refused(&|_, entry| entry["env"]["EXTRA"] = json!("1"));
    refused(&|_, entry| entry["disabled"] = json!(false));
    refused(&|_, entry| entry["args"] = json!(["serve"]));
    refused(&|home, entry| entry["command"] = json!(home.path.join("bin/other")));
    refused(&|_, entry| entry["env"][TOKEN_KEY] = json!("token-one"));
    refused(&|_, entry| {
        entry["env"].as_object_mut().unwrap().remove(URL_KEY);
    });
    refused(&|_, entry| entry["env"][NO_SPAWN_KEY] = json!("0"));
}

#[test]
fn a_rerun_moves_our_entry_to_the_address_and_credential_of_that_run() {
    let home = Home::new();
    let first = home.token("a.token", "token-a");
    let second = home.token("b.token", "token-b");
    let run = |url: &str, file: &Path| {
        home.run(Caller::Installer, url, Credential::File(file.to_path_buf()))
    };
    assert_eq!(run(BANK, &first), Ok(Done::Registered));
    assert_eq!(run(OTHER, &second), Ok(Done::Moved(BANK.into())));
    assert_eq!(
        home.entry()["env"],
        settings(&Pair {
            url: OTHER.into(),
            file: Some(second.clone())
        })
    );
    let settled = home.bytes();
    assert_eq!(run(OTHER, &second), Ok(Done::Unchanged));
    assert_eq!(home.bytes(), settled);
    // Pairing the machine again brings a new file for the same address.
    assert_eq!(run(OTHER, &first), Ok(Done::Repaired));
    assert_eq!(home.entry()["env"][FILE_KEY], json!(first));
    // Neither an update nor a local install is given an address, so both leave
    // an entry of another bank. An update takes `localhost` for one as well.
    let before = home.bytes();
    let token = || Credential::Bank(Some("token-local".into()));
    let stays = |url: &str| Ok(Done::Elsewhere(url.into()));
    let refused = || Credential::Refused("no token".into());
    for caller in [Caller::Update, Caller::Local] {
        for credential in [token(), refused()] {
            assert_eq!(home.run(caller, BANK, credential), stays(OTHER));
            assert_eq!(home.bytes(), before);
        }
    }
    let named = "http://localhost:8765";
    assert_eq!(run(named, &second), Ok(Done::Moved(OTHER.into())));
    let before = home.bytes();
    assert_eq!(home.run(Caller::Update, BANK, token()), stays(named));
    let missing = home.run(Caller::Local, BANK, refused());
    assert_eq!(missing, Err(Refusal::Left("no token".into())));
    // An unfinished replacement comes before every other answer.
    let folder = home.path.join(".gemini/config/.client-native-backup-x");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("antigravity.intent"), b"1").unwrap();
    let pending = home.run(Caller::Local, OTHER, token());
    assert!(matches!(pending, Err(Refusal::Left(_))), "{pending:?}");
    std::fs::remove_dir_all(folder).unwrap();
    assert_eq!(home.bytes(), before);
    assert_eq!(home.run(Caller::Local, BANK, token()), Ok(Done::Repaired));
    assert_eq!(home.entry()["env"][URL_KEY], BANK);
}

#[test]
fn an_entry_typed_in_our_form_stays_and_the_refusal_names_the_command() {
    let home = Home::new();
    let file = home.token("bank.token", "token-a");
    let chosen = home.token("chosen.token", "token-b");
    let typed = settings(&Pair {
        url: BANK.into(),
        file: Some(file.clone()),
    });
    let before = home.write(&home.ours(typed));
    let run = |url: &str, file: &Path| {
        home.run(Caller::Installer, url, Credential::File(file.to_path_buf()))
    };
    assert_eq!(run(BANK, &file), Ok(Done::Unchanged));
    let Err(Refusal::Left(why)) = run(OTHER, &chosen) else {
        panic!("a hand-written entry was moved");
    };
    assert!(
        why.contains(&connect_command(OTHER, Some(&chosen))),
        "{why}"
    );
    assert_eq!(home.bytes(), before);
    assert!(home.files().is_empty());
}

#[test]
fn a_chosen_file_that_is_rewritten_later_is_copied() {
    let home = Home::new();
    std::fs::create_dir_all(home.path.join(".pseudolife-mcp")).unwrap();
    let gemini = home.token(".pseudolife-mcp/gemini.token", "token-one");
    let run = || home.run(Caller::Installer, OTHER, Credential::File(gemini.clone()));
    assert_eq!(run(), Ok(Done::Registered));
    assert_ne!(home.entry()["env"][FILE_KEY], json!(gemini));
    assert_eq!(home.named_token().as_deref(), Some("token-one"));
    let settled = home.bytes();
    assert_eq!(run(), Ok(Done::Unchanged));
    assert_eq!(home.bytes(), settled);
    // A file that cannot be read now is never named instead of copied.
    std::fs::write(&gemini, "").unwrap();
    assert!(matches!(run(), Err(Refusal::Left(_))));
    assert_eq!(home.bytes(), settled);
    std::fs::write(&gemini, "token-two").unwrap();
    assert_eq!(home.named_token().as_deref(), Some("token-one"));
    assert_eq!(run(), Ok(Done::Repaired));
    assert_eq!(home.named_token().as_deref(), Some("token-two"));
}

#[test]
fn a_bank_that_gets_its_first_token_reaches_our_entry() {
    let home = Home::new();
    let open = || home.run(Caller::Installer, BANK, Credential::Bank(None));
    assert_eq!(open(), Ok(Done::Registered));
    assert!(home.entry()["env"].get(FILE_KEY).is_none());
    assert_eq!(open(), Ok(Done::Unchanged));
    assert_eq!(home.install(BANK, "token-one"), Ok(Done::Repaired));
    assert_eq!(home.named_token().as_deref(), Some("token-one"));
}

#[test]
fn a_save_at_the_write_wins_and_a_retry_finishes() {
    let home = Home::new();
    home.write(&home.ours(guide()));
    let mut saved = home.data();
    saved["mcpServers"]["later"] = json!({"command": "later"});
    let saved = serde_json::to_vec(&saved).unwrap();
    let raced = home.run_with(
        Caller::Update,
        BANK,
        Credential::Bank(Some("token-one".into())),
        || std::fs::write(home.config(), &saved).unwrap(),
    );
    assert!(matches!(raced, Err(Refusal::Failed(_))), "{raced:?}");
    assert_eq!(home.bytes(), saved);
    let retried = home.run(
        Caller::Update,
        BANK,
        Credential::Bank(Some("token-one".into())),
    );
    assert_eq!(retried, Ok(Done::Repaired));
    assert_eq!(home.data()["mcpServers"]["later"]["command"], "later");
    assert_eq!(home.named_token().as_deref(), Some("token-one"));
}

/// A running Antigravity can have loaded the new entry before its own save of
/// the old bytes, and can save that copy later: the file it names must stay.
#[test]
fn a_new_token_file_stays_once_its_entry_was_in_place() {
    let home = Home::new();
    let before = home.write(&home.ours(guide()));
    let credential = || Credential::Bank(Some("token-one".into()));
    registrations::after_replace({
        let (config, before) = (home.config(), before.clone());
        move || std::fs::write(config, before).unwrap()
    });
    let raced = home.run(Caller::Update, BANK, credential());
    assert!(matches!(raced, Err(Refusal::Failed(_))), "{raced:?}");
    assert_eq!(home.bytes(), before);
    let store = home.path.join(".pseudolife-mcp");
    let tokens = || {
        let names = std::fs::read_dir(&store).unwrap();
        let names = names.map(|entry| entry.unwrap().path());
        names
            .filter(|path| path.extension().is_some_and(|kind| kind == "token"))
            .collect::<Vec<_>>()
    };
    let kept = tokens();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(read_token(&kept[0]).as_deref(), Some("token-one"));
    // The late save of the new entry works, and is still ours.
    let pair = Pair {
        url: BANK.into(),
        file: Some(kept[0].clone()),
    };
    home.write(&home.ours(settings(&pair)));
    let found = inspect(&home.config(), &home.layout.launcher).unwrap();
    assert_eq!(found, Entry::Installed(pair));
    // A write that never reached the file leaves no token behind.
    home.write(&home.ours(guide()));
    let refused = home.run_with(Caller::Update, BANK, credential(), || {
        let folder = home.path.join(".gemini/config/.client-native-backup-x");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("antigravity.intent"), b"1").unwrap();
    });
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(tokens(), kept);
}

/// The user can put a new token in the file while the entry is being written.
#[test]
fn a_token_that_arrives_just_before_the_write_keeps_the_entry() {
    let home = Home::new();
    let chosen = home.token("chosen.token", "token-old");
    home.run(Caller::Installer, BANK, Credential::File(chosen.clone()))
        .unwrap();
    let before = home.bytes();
    let files = home.files();
    let config = home.config();
    let seen = Seen {
        entry: inspect(&config, &home.layout.launcher).unwrap(),
        token: Some(Some("token-old".into())),
    };
    let result = Setup {
        config: &config,
        launcher: &home.layout.launcher,
        layout: &home.layout,
        url: BANK,
        credential: Credential::Bank(Some("token-other".into())),
        base: local_token_base(&config).unwrap(),
        caller: Caller::Update,
        seen: Some(&seen),
    }
    .apply_with(|| std::fs::write(&chosen, "token-new").unwrap());
    assert!(
        matches!(&result, Err(Refusal::Failed(why)) if why.starts_with(CHANGED)),
        "{result:?}"
    );
    registrations::check_antigravity_recovery(&config).unwrap();
    assert_eq!(home.bytes(), before);
    assert_eq!(home.named_token().as_deref(), Some("token-new"));
    // The unused copy is gone again; its receipt names a file nobody has.
    let left: Vec<_> = home
        .files()
        .into_iter()
        .filter(|n| !files.contains(n))
        .collect();
    assert!(left.iter().all(|name| name.ends_with(".owner")), "{left:?}");
}

/// Every step that survives an interruption before the entry is written.
#[test]
fn an_interruption_before_the_write_leaves_the_old_entry_and_a_repeat_finishes() {
    let home = Home::new();
    home.install(BANK, "token-one").unwrap();
    let before = home.bytes();
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        home.run_with(
            Caller::Installer,
            BANK,
            Credential::Bank(Some("token-two".into())),
            || panic!("stopped"),
        )
    }));
    assert!(stopped.is_err());
    assert_eq!(home.bytes(), before);
    assert_eq!(home.install(BANK, "token-two"), Ok(Done::Repaired));
    assert_eq!(home.named_token().as_deref(), Some("token-two"));
}

#[test]
fn an_unfinished_replacement_stops_every_caller_before_a_write() {
    let home = Home::new();
    let before = home.write(&home.ours(guide()));
    let recovery = home
        .path
        .join(".gemini/config/.client-native-backup-11111111-1111-4111-8111-111111111111");
    std::fs::create_dir(&recovery).unwrap();
    std::fs::write(recovery.join("antigravity.intent"), b"1").unwrap();
    let result = home.install(BANK, "token-one");
    assert!(matches!(result, Err(Refusal::Left(_))), "{result:?}");
    assert_eq!(home.bytes(), before);
    assert!(home.files().is_empty());
}

#[test]
fn a_receipt_can_be_written_again() {
    let home = Home::new();
    let pair = Pair {
        url: BANK.into(),
        file: None,
    };
    record(&home.config(), &pair).unwrap();
    record(&home.config(), &pair).unwrap();
    let typed = home.ours(settings(&pair));
    let whose = classify(Some(&typed), &home.config(), &home.layout.launcher);
    assert_eq!(whose, Entry::Installed(pair));
    assert_eq!(home.files().len(), 1);
}

#[test]
fn a_token_file_that_our_installers_rewrite_is_recognised() {
    let home = Home::new();
    let config = home.config();
    let store = home.path.join(".pseudolife-mcp");
    assert!(rewritten_in_place(&config, &store.join("gemini.token")));
    assert!(rewritten_in_place(
        &config,
        &registrations::codex_home().join("pseudolife/token")
    ));
    assert!(!rewritten_in_place(
        &config,
        &store.join("bank/laptop.token")
    ));
    // Codex under another home, or another spelling on Windows and macOS.
    assert!(rewritten_in_place(
        &config,
        &home.path.join("codex/PseudoLife/Token")
    ));
    #[cfg(unix)]
    {
        std::fs::create_dir_all(home.path.join("dotfiles/pseudolife")).unwrap();
        let real = home.token("dotfiles/pseudolife/token", "token-codex");
        let linked = home.path.join("linked.token");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        assert!(rewritten_in_place(&config, &real));
        assert!(rewritten_in_place(&config, &linked));
        std::fs::create_dir_all(home.path.join("plain")).unwrap();
        std::os::unix::fs::symlink(home.path.join("plain"), &store).unwrap();
        let real = home.token("plain/gemini.token", "token-gemini");
        assert!(rewritten_in_place(&config, &real));
        std::fs::remove_file(&store).unwrap();
    }
    home.install(BANK, "token-one").unwrap();
    let file = home.entry()["env"][FILE_KEY].as_str().unwrap().to_owned();
    assert!(generated(&config, Path::new(&file)));
    assert!(!generated(&config, &store.join("antigravity-local.token")));
    assert!(!generated(&config, &store.join("gemini.token")));
}

/// PowerShell joins these paths with both separators.
#[cfg(windows)]
#[test]
fn a_receipt_does_not_depend_on_the_spelling_of_its_paths() {
    let home = Home::new();
    let pair = Pair {
        url: BANK.into(),
        file: Some(home.path.join(".pseudolife-mcp/bank.token")),
    };
    record(&home.config(), &pair).unwrap();
    let spelling = |path: &Path| PathBuf::from(path.to_str().unwrap().replace('/', "\\"));
    let other = Pair {
        url: BANK.into(),
        file: pair.file.as_deref().map(spelling),
    };
    // `Path` compares by component, so only the text differs.
    assert_ne!(settings(&pair), settings(&other));
    assert!(proven(&spelling(&home.config()), &other));
}
