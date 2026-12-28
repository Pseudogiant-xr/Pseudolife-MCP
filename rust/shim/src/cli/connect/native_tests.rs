//! The Windows variables and the Codex rows, through their seams: a fake
//! registry backend and a fake Codex app-server. No test reads or writes
//! the real registry, the real Codex home or a real Codex.
use super::discover::{self, Ctx};
use super::user_env::{self, Backend, Value};
use super::*;
use serde_json::{Value as Json, json};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const NEW: &str = "http://10.0.0.7:8765";
const OLD: &str = "http://10.0.0.5:8765";

#[test]
fn an_unsupported_user_scope_url_is_redacted() {
    let rows = env_rows(FakeEnv {
        user: Some(value(
            "REG_SZ",
            "http://fixture-user:fixture-secret@[v1.x]:9",
        )),
        ..FakeEnv::default()
    });
    assert_eq!(rows[0].state, "manual");
    assert!(rows[0].detail.contains("<unreadable URL>"));
    assert!(!rows[0].detail.contains("fixture-secret"));
}

#[test]
fn read_token_del_is_refused_before_creating_a_directory() {
    let root = std::env::temp_dir().join(format!("connect-del-{}", uuid::Uuid::new_v4()));
    let path = root.join("client.token");
    let result = files::write_token_file(&path, b"fixture-secret\x7f");
    let absent = !root.exists();
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        matches!(result, Err(files::TokenFail::Helper(ref reason)) if reason.contains("DEL") && reason.contains("write-token-file") && !reason.contains("--read-token") && !reason.contains("fixture-secret"))
    );
    assert!(absent);
    let result = files::write_token_file_for(&path, b"fixture-secret\x7f", "stdin (--read-token)");
    assert!(
        matches!(result, Err(files::TokenFail::Helper(ref reason)) if reason.contains("--read-token") && !reason.contains("fixture-secret"))
    );
    assert!(!root.exists());
    files::write_token_file(&path, b"fixture-secret~")
        .unwrap_or_else(|_| panic!("valid token was refused"));
    assert!(path.is_file());
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn non_unicode_config_filename_names_the_location() {
    use std::os::unix::ffi::OsStringExt;
    let root = std::env::temp_dir().join(format!("connect-name-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let path = root.join(std::ffi::OsString::from_vec(b"fixture-\xff.json".to_vec()));
    std::fs::write(&path, "{}").unwrap();
    let error = files::load_json(&path).err().unwrap().0;
    let _ = std::fs::remove_dir_all(root);
    assert!(error.contains("fixture-"), "{error}");
}

#[test]
fn schedule_compatibility_refusal_does_not_repeat_no_changes() {
    let error = Refusal::from(Defer);
    let message = format!("{}; nothing was changed", error.0);
    assert_eq!(message.matches("nothing was changed").count(), 1);
}

fn ctx(clients: Vec<&'static str>, url: &str) -> Ctx {
    Ctx {
        url: url.to_owned(),
        remote: true,
        logins: Logins::new(url, None, Vec::new()),
        antigravity_named: false,
        clients,
        layout: None,
        seen: RefCell::default(),
        around: RefCell::default(),
        codex_takes_a_login: RefCell::default(),
        starts: starts::Starts::default(),
    }
}

#[derive(Default)]
struct FakeEnv {
    user: Option<Value>,
    machine: Option<Value>,
    user_error: Option<String>,
}
impl Backend for FakeEnv {
    fn user(&self, name: &str) -> Result<Option<Value>, String> {
        match &self.user_error {
            Some(cause) => Err(cause.clone()),
            None => Ok(self.user.clone().filter(|_| name == URL_KEY)),
        }
    }
    fn machine(&self, name: &str) -> Result<Option<Value>, String> {
        Ok(self.machine.clone().filter(|_| name == URL_KEY))
    }
}

fn value(kind: &str, data: &str) -> Value {
    Value {
        kind: kind.into(),
        data: data.into(),
    }
}

fn env_rows(fake: FakeEnv) -> Vec<discover::Row> {
    user_env::with_backend(Rc::new(fake), || {
        discover::windows_environment_rows(&ctx(vec![], NEW), true)
            .ok()
            .unwrap()
    })
}

/// One sentence, with the address, that nothing depends on it, and the one step
/// for hooks that still do.
#[test]
fn a_user_scope_url_naming_another_daemon_is_named_and_stays() {
    let rows = env_rows(FakeEnv {
        user: Some(value("REG_EXPAND_SZ", OLD)),
        ..FakeEnv::default()
    });
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        (row.client, row.place, row.state),
        ("environment", "user", "manual")
    );
    assert!(row.changes.is_empty());
    for part in [
        &format!("{URL_KEY}={OLD}"),
        "do not need them",
        "change the address and its login together",
        "`pseudolife-mcp update --clients-only` and approve its hooks once",
    ] {
        assert!(row.detail.contains(part), "{part}: {}", row.detail);
    }
}

#[test]
fn a_user_scope_url_that_matches_or_is_absent_adds_no_row_and_none_is_created() {
    assert!(
        env_rows(FakeEnv {
            user: Some(value("REG_SZ", NEW)),
            ..FakeEnv::default()
        })
        .is_empty()
    );
    // Same daemon, spelled with a trailing slash: still current.
    assert!(
        env_rows(FakeEnv {
            user: Some(value("REG_SZ", &format!("{NEW}/"))),
            ..FakeEnv::default()
        })
        .is_empty()
    );
    assert!(env_rows(FakeEnv::default()).is_empty());
    // An empty value is unset on Windows: never re-pointed into existence.
    assert!(
        env_rows(FakeEnv {
            user: Some(value("REG_SZ", "")),
            ..FakeEnv::default()
        })
        .is_empty()
    );
}

#[test]
fn a_machine_scope_url_with_no_user_value_over_it_is_a_manual_row() {
    let rows = env_rows(FakeEnv {
        machine: Some(value("REG_SZ", OLD)),
        ..FakeEnv::default()
    });
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].place, rows[0].state), ("machine", "manual"));
    assert!(rows[0].detail.contains("connect leaves them as they are"));
    assert!(
        rows[0]
            .detail
            .contains("change the address and its login together")
    );
    // A User-scope value counts before it: only that one is named.
    let rows = env_rows(FakeEnv {
        user: Some(value("REG_SZ", OLD)),
        machine: Some(value("REG_SZ", OLD)),
        ..FakeEnv::default()
    });
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].place, "user");
    // A Machine-scope value naming this daemon needs nothing.
    assert!(
        env_rows(FakeEnv {
            machine: Some(value("REG_SZ", NEW)),
            ..FakeEnv::default()
        })
        .is_empty()
    );
}

#[test]
fn an_unreadable_user_scope_is_a_manual_row_naming_the_cause() {
    let rows = env_rows(FakeEnv {
        user_error: Some("reg.exe could not be started: denied".into()),
        ..FakeEnv::default()
    });
    assert_eq!(rows[0].state, "manual");
    assert!(
        rows[0]
            .detail
            .contains("reg.exe could not be started: denied")
    );
}

/// The variables of one user.
#[derive(Default)]
struct FakeVariables {
    now: RefCell<BTreeMap<String, Value>>,
}
impl Backend for FakeVariables {
    fn user(&self, name: &str) -> Result<Option<Value>, String> {
        Ok(self.now.borrow().get(name).cloned())
    }
    fn machine(&self, _name: &str) -> Result<Option<Value>, String> {
        Ok(None)
    }
}

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("connect-codex-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        let path = paths::strip_verbatim(std::fs::canonicalize(&path).unwrap());
        Self(path)
    }
    fn config(&self) -> PathBuf {
        self.0.join("config.toml")
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Codex's configuration, shared by every client the opener hands out.
#[derive(Clone)]
struct FakeCodex {
    config: Rc<RefCell<Json>>,
    fail_open: Option<&'static str>,
    reject_write: bool,
}
impl FakeCodex {
    fn new(home: &Path, env: Json) -> Self {
        let values = json!({"mcp_servers": {"pseudolife-memory": {"command": "pseudolife-mcp", "env": env}}});
        Self {
            config: Rc::new(RefCell::new(json!({
                "config": values,
                "layers": [{"name": {"type": "user", "file": home.join("config.toml")},
                            "version": "version-a", "config": values}],
            }))),
            fail_open: None,
            reject_write: false,
        }
    }
}
impl crate::setup::codex::Rpc for FakeCodex {
    async fn rpc(
        &mut self,
        method: &str,
        params: Json,
    ) -> Result<Json, crate::setup::codex::SetupError> {
        let mut config = self.config.borrow_mut();
        if method == "config/batchWrite" {
            if self.reject_write {
                return Err(crate::setup::codex::SetupError::rejected("fixture refusal"));
            }
            for edit in params["edits"].as_array().unwrap() {
                assert_eq!(
                    edit["keyPath"],
                    "\"mcp_servers\".\"pseudolife-memory\".\"env\""
                );
                config["layers"][0]["config"]["mcp_servers"]["pseudolife-memory"]["env"] =
                    edit["value"].clone();
                config["config"]["mcp_servers"]["pseudolife-memory"]["env"] = edit["value"].clone();
            }
            config["layers"][0]["version"] = json!("version-b");
            // Codex answers a write with the user layer's new version.
            return Ok(json!({"version": "version-b"}));
        }
        let mut config = config.clone();
        // A project's settings lie over the user's.
        let folder = Path::new(params["cwd"].as_str().unwrap_or_default());
        if let Ok(text) = std::fs::read_to_string(folder.join(".codex/config.toml")) {
            let own: toml::Value = toml::from_str(&text).unwrap();
            let own = serde_json::to_value(own).unwrap();
            let above = &own["mcp_servers"]["pseudolife-memory"];
            let server = &mut config["config"]["mcp_servers"]["pseudolife-memory"];
            for (key, value) in above["env"].as_object().into_iter().flatten() {
                server["env"][key] = value.clone();
            }
            if above["env_vars"].is_array() {
                server["env_vars"] = above["env_vars"].clone();
            }
            let layers = config["layers"].as_array_mut().unwrap();
            layers.insert(0, json!({"name": {"type": "project"}, "config": own}));
        }
        Ok(config)
    }
}
impl codex::Opener for FakeCodex {
    type Client = FakeCodex;
    async fn open(
        &self,
        _home: &Path,
        _cwd: &Path,
    ) -> Result<FakeCodex, crate::setup::codex::SetupError> {
        match self.fail_open {
            Some(reason) => Err(crate::setup::codex::SetupError(reason)),
            None => Ok(self.clone()),
        }
    }
}

fn block<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

#[test]
fn a_codex_registration_naming_another_daemon_plans_both_codex_rows() {
    let home = Home::new();
    let fake = FakeCodex::new(
        &home.0,
        json!({URL_KEY: OLD, TOKEN_KEY: "literal-fixture-token"}),
    );
    let rows = block(codex::rows_for(
        &ctx(vec!["codex"], NEW),
        &home.config(),
        Some("pseudolife-mcp".into()),
        &fake,
    ))
    .ok()
    .unwrap();
    assert_eq!(rows.len(), 2);
    let (registration, connection) = (&rows[0], &rows[1]);
    assert_eq!(
        (registration.place, registration.state),
        ("registration", "change")
    );
    let mut keys: Vec<&str> = registration
        .changes
        .iter()
        .map(|(k, _, _)| k.as_str())
        .collect();
    keys.sort_unstable();
    let mut wanted = vec![URL_KEY, NO_SPAWN_KEY, TOKEN_KEY, FILE_KEY];
    wanted.sort_unstable();
    assert_eq!(keys, wanted);
    // The literal token is never shown, and moves into Codex's token copy.
    let token = registration
        .changes
        .iter()
        .find(|(k, _, _)| k == TOKEN_KEY)
        .unwrap();
    assert_eq!(token.1.as_deref(), Some("<literal token>"));
    assert!(
        registration
            .notes
            .iter()
            .any(|n| n.contains("moves into Codex's token copy"))
    );
    assert!(matches!(
        registration.credential,
        Some(Some(Cred::Literal(_)))
    ));
    assert_eq!(
        (connection.place, connection.state),
        ("connection", "change")
    );
    assert_eq!(
        connection.changes[0],
        ("daemon_url".to_owned(), None, Some(NEW.to_owned()))
    );
    assert!(
        rows.iter()
            .all(|r| r.codex.as_deref() == Some(home.0.as_path()))
    );
}

/// Codex gives its server what the entry holds and what `env_vars` forwards. So
/// an entry that names only a login is for the default address, and its login
/// goes along on the same word as from an entry that names it.
#[test]
fn a_codex_entry_without_an_address_is_one_for_the_default_address() {
    let forwards = |item: Json| json!(["HOME", item]);
    for (forwarded, leaving, only, goes) in [
        (Json::Null, true, true, true),
        (Json::Null, true, false, true),
        (Json::Null, false, false, false),
        (forwards(json!("PATH")), true, true, true),
        (forwards(json!(URL_KEY)), true, false, false),
        (forwards(json!({"name": URL_KEY})), true, false, false),
        (forwards(json!({"name": URL_KEY})), true, true, false),
    ] {
        let case = format!("{forwarded} leaving {leaving} only {only}");
        let inherits = forwarded.to_string().contains(URL_KEY);
        let home = Home::new();
        let file = home.0.join("codex.token");
        crate::board::state::atomic_create(&file, b"t-codex").unwrap();
        let file = file.to_str().unwrap();
        let fake = FakeCodex::new(&home.0, json!({FILE_KEY: file}));
        if !forwarded.is_null() {
            let mut config = fake.config.borrow_mut();
            for at in ["/config", "/layers/0/config"] {
                config.pointer_mut(at).unwrap()["mcp_servers"]["pseudolife-memory"]["env_vars"] =
                    forwarded.clone();
            }
        }
        let mut context = ctx(vec!["codex"], NEW);
        let word = leaving.then(|| Address::parse(LOCAL_OLD).unwrap());
        context.logins = Logins::new(NEW, None, word.into_iter().collect())
            .limited(only)
            .with_store(crate::bank_store::BankStore::at(home.0.join("banks")));
        let rows = |context: &Ctx| {
            let command = Some("pseudolife-mcp".into());
            block(codex::rows_for(context, &home.config(), command, &fake))
                .ok()
                .unwrap()
        };
        let first = rows(&context);
        let held = first[0].held.clone();
        let named = held.as_ref().and_then(|held| held.url.clone());
        assert_eq!(named.as_deref(), (!inherits).then_some(LOCAL_OLD), "{case}");
        let entries = first
            .into_iter()
            .filter_map(|row| Some((row.client, row.held?)))
            .collect();
        let bank = login::Bank {
            auth: true,
            id: None,
            read_only: false,
        };
        let look = context
            .logins
            .look(bank, entries, BTreeMap::new(), BTreeMap::new());
        block(look);
        let planned = rows(&context);
        let detail = &planned[0].detail;
        if goes {
            assert_eq!(planned[0].state, "change", "{case}: {detail}");
            let keys: Vec<&str> = planned[0]
                .changes
                .iter()
                .map(|(k, ..)| k.as_str())
                .collect();
            for key in [URL_KEY, FILE_KEY] {
                assert!(keys.contains(&key), "{case}: {keys:?}");
            }
            continue;
        }
        assert_eq!((planned.len(), planned[0].state), (1, "manual"), "{case}");
        let why = if inherits {
            format!("it takes {URL_KEY} from what Codex itself inherits")
        } else {
            format!("stays at {LOCAL_OLD}")
        };
        assert!(detail.contains(&why), "{case}: {detail}");
    }
}

/// Windows does not look at the case of a variable, so an entry that names one of
/// ours in another spelling does not say which bank it is for. It stays.
#[test]
fn an_entry_with_another_spelling_stays_on_windows() {
    for key in [URL_KEY, FILE_KEY, TOKEN_KEY] {
        let home = Home::new();
        let env = json!({key.to_lowercase(): "x", FILE_KEY: home.0.join("codex.token")});
        let fake = FakeCodex::new(&home.0, env);
        let command = Some("pseudolife-mcp".into());
        let context = ctx(vec!["codex"], NEW);
        let rows = block(codex::rows_for(&context, &home.config(), command, &fake))
            .ok()
            .unwrap();
        assert_eq!(rows[0].held.is_none(), cfg!(windows), "{key}");
        let named = rows[0].detail.contains("in another spelling");
        assert_eq!(named, cfg!(windows), "{key}: {}", rows[0].detail);
        // The other apps' entries, and Claude Code's settings.
        let env = vec![(key.to_lowercase(), pyjson::J::Str("x".into()))];
        let why = discover::customised(&env, &context, "gemini");
        assert_eq!(why.is_some(), cfg!(windows), "{key}: {why:?}");
    }
}

/// In a trusted project that has Codex pass an address on, an entry that names
/// none is not for the default address. It stays as it is and the project is
/// named, also when the project does so only after the plan was made.
#[test]
fn a_codex_entry_that_gets_an_address_in_a_project_stays() {
    use super::kill_tests::config_toml;
    let (name, table) = (json!([URL_KEY]), json!(["HOME", {"name": URL_KEY}]));
    let (none, whole) = (json!({}), json!({URL_KEY: OLD, FILE_KEY: "/own"}));
    for (forwards, project, named, late, goes) in [
        (&name, &none, false, false, false),
        (&table, &none, false, false, false),
        (&name, &none, false, true, false),
        (&table, &none, false, true, false),
        // An address that is named wins over the one that is passed on.
        (&name, &none, true, false, true),
        (&name, &none, true, true, true),
        (&name, &whole, false, false, true),
        (&json!(["HOME"]), &none, false, false, true),
    ] {
        let case = format!("{forwards} {project} named {named} late {late}");
        let home = Home::new();
        let file = home.0.join("codex.token");
        crate::board::state::atomic_create(&file, b"t-codex").unwrap();
        let mut env = json!({FILE_KEY: file});
        if named {
            env[URL_KEY] = json!(LOCAL_OLD);
        }
        let fake = FakeCodex::new(&home.0, env.clone());
        let work = home.0.join("work");
        let listed = json!({work.to_str().unwrap(): {"trust_level": "trusted"}});
        fake.config.borrow_mut()["config"]["projects"] = listed;
        let settings = work.join(".codex/config.toml");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        let appears = || std::fs::write(&settings, config_toml(project, forwards)).unwrap();
        if !late {
            appears();
        }
        let mut context = ctx(vec!["codex"], NEW);
        let word = vec![Address::parse(LOCAL_OLD).unwrap()];
        context.logins = Logins::new(NEW, None, word)
            .with_store(crate::bank_store::BankStore::at(home.0.join("banks")));
        let rows = |context: &Ctx| {
            let command = Some("pseudolife-mcp".into());
            block(codex::rows_for(context, &home.config(), command, &fake))
                .ok()
                .unwrap()
        };
        let first = rows(&context);
        assert_eq!(first[0].held.is_some(), goes || late, "{case}");
        let entries = first
            .into_iter()
            .filter_map(|row| Some((row.client, row.held?)))
            .collect();
        let bank = login::Bank {
            auth: true,
            id: None,
            read_only: false,
        };
        let look = context
            .logins
            .look(bank, entries, BTreeMap::new(), BTreeMap::new());
        block(look);
        let mut planned = rows(&context);
        let names_it = |why: &str| {
            let step = "an address and a token file of its own, then run connect again";
            for part in [URL_KEY, work.to_str().unwrap(), step] {
                assert!(why.contains(part), "{case}: {why}");
            }
        };
        if !goes && !late {
            assert_eq!((planned.len(), planned[0].state), (1, "manual"), "{case}");
            names_it(&planned[0].detail);
            continue;
        }
        assert_eq!(planned[0].state, "change", "{case}: {}", planned[0].detail);
        if late {
            appears();
        }
        // The run stores the login there before it writes an entry.
        let stored = planned[0].codex_after.as_ref().unwrap()[FILE_KEY].clone();
        let stored = Path::new(stored.as_str().unwrap());
        for folder in [home.0.join("banks"), stored.parent().unwrap().to_owned()] {
            crate::board::state::private_dir(&folder).unwrap();
        }
        if !stored.exists() {
            crate::board::state::atomic_create(stored, b"t-codex").unwrap();
        }
        let mut refs: Vec<&mut discover::Row> = planned.iter_mut().collect();
        let written = block(codex::apply(&context, &mut refs, &fake));
        let now = fake.config.borrow()["config"]["mcp_servers"]["pseudolife-memory"]["env"].clone();
        if goes {
            if let Err(Written::Failed { reason, .. }) = &written {
                panic!("{case}: {reason}");
            }
            assert!(written.is_ok(), "{case}: it changed");
            assert_eq!(now[URL_KEY], NEW, "{case}");
            continue;
        }
        let Err(Written::Failed { reason, .. }) = written else {
            panic!("{case}: it was not refused");
        };
        names_it(&reason);
        assert_eq!(now, env, "{case}");
    }
}

/// A broken connection file is named as the reason, before and after there is a
/// choice for the other apps: to run `connect` again would not help.
#[test]
fn a_broken_codex_connection_is_named_as_the_reason() {
    let home = Home::new();
    let saved = crate::setup::codex::connection_path(&home.0);
    std::fs::create_dir_all(saved.parent().unwrap()).unwrap();
    crate::board::state::atomic_create(&saved, b"{}").unwrap();
    let env = json!({URL_KEY: OLD, FILE_KEY: home.0.join("codex.token")});
    let fake = FakeCodex::new(&home.0, env);
    let mut context = ctx(vec!["codex"], NEW);
    let bank = login::Bank {
        auth: true,
        id: None,
        read_only: false,
    };
    for looked in [false, true] {
        if looked {
            let none = Vec::new();
            block(
                context
                    .logins
                    .look(bank.clone(), none, BTreeMap::new(), BTreeMap::new()),
            );
        }
        let command = Some("pseudolife-mcp".into());
        let rows = block(codex::rows_for(&context, &home.config(), command, &fake))
            .ok()
            .unwrap();
        assert_eq!((rows.len(), rows[0].state), (1, "manual"));
        let detail = &rows[0].detail;
        assert!(
            detail.contains("connection file is unsafe or malformed"),
            "{looked}: {detail}"
        );
        assert!(detail.contains("repair or remove it"), "{looked}: {detail}");
    }
}

#[test]
fn a_codex_that_does_not_start_is_a_manual_row_naming_why() {
    let home = Home::new();
    let mut fake = FakeCodex::new(&home.0, json!({URL_KEY: OLD}));
    fake.fail_open = Some("Codex CLI is unavailable; install or update Codex, then rerun setup.");
    let rows = block(codex::rows_for(
        &ctx(vec!["codex"], NEW),
        &home.config(),
        Some("x".into()),
        &fake,
    ))
    .ok()
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, "manual");
    assert!(rows[0].detail.starts_with("Codex CLI is unavailable"));
    assert!(
        rows[0]
            .detail
            .contains("Edit [mcp_servers.pseudolife-memory.env] where it is set")
    );
}

#[test]
fn without_a_codex_registration_a_url_server_or_unreadable_file_is_manual_and_otherwise_absent() {
    let home = Home::new();
    let fake = FakeCodex::new(&home.0, json!({}));
    let run = |text: Option<&str>| {
        match text {
            Some(text) => std::fs::write(home.config(), text).unwrap(),
            None => {
                let _ = std::fs::remove_file(home.config());
            }
        }
        let rows = block(codex::rows_for(
            &ctx(vec!["codex"], NEW),
            &home.config(),
            None,
            &fake,
        ))
        .ok()
        .unwrap();
        (rows[0].state, rows[0].detail.clone())
    };
    let (state, detail) = run(Some(
        "[mcp_servers.pseudolife-memory]\nurl = \"https://example.com/mcp\"\n",
    ));
    assert_eq!(state, "manual");
    assert!(detail.contains("a url server"), "{detail}");
    let (state, detail) = run(Some("[mcp_servers.pseudolife-memory\nnot toml"));
    assert_eq!(state, "manual");
    assert!(detail.contains("not valid TOML"), "{detail}");
    assert_eq!(run(Some("[other]\nx = 1\n")).0, "absent");
    assert_eq!(run(None).0, "absent");
}

#[test]
fn applying_the_codex_rows_writes_through_the_app_server() {
    let home = Home::new();
    let token = home.0.join("t.token");
    crate::board::state::atomic_create(&token, b"fixture-token").unwrap();
    let fake = FakeCodex::new(
        &home.0,
        json!({URL_KEY: OLD, FILE_KEY: token.to_str().unwrap()}),
    );
    let context = ctx(vec!["codex"], NEW);
    let mut rows = block(codex::rows_for(
        &context,
        &home.config(),
        Some("pseudolife-mcp".into()),
        &fake,
    ))
    .ok()
    .unwrap();
    let mut refs: Vec<&mut discover::Row> = rows.iter_mut().collect();
    match block(codex::apply(&context, &mut refs, &fake)) {
        Ok(()) => {}
        Err(Written::Changed) => panic!("it changed"),
        Err(Written::Failed { reason, .. }) => panic!("{reason}"),
    }
    let env = fake.config.borrow()["config"]["mcp_servers"]["pseudolife-memory"]["env"].clone();
    assert_eq!(env[URL_KEY], NEW);
    let connection = crate::setup::codex::connection_path(&home.0);
    assert_eq!(
        crate::setup::codex::read_connection(&connection)
            .unwrap()
            .map(|(url, _)| url),
        Some(NEW.to_owned())
    );
    assert!(rows[1].created, "the connection file was created");
}

#[test]
fn a_failed_codex_write_leaves_the_entry_as_it_was() {
    let home = Home::new();
    let token = home.0.join("t.token");
    crate::board::state::atomic_create(&token, b"fixture-token").unwrap();
    let mut fake = FakeCodex::new(
        &home.0,
        json!({URL_KEY: OLD, FILE_KEY: token.to_str().unwrap()}),
    );
    let context = ctx(vec!["codex"], NEW);
    let mut rows = block(codex::rows_for(
        &context,
        &home.config(),
        Some("pseudolife-mcp".into()),
        &fake,
    ))
    .ok()
    .unwrap();
    fake.reject_write = true;
    let mut refs: Vec<&mut discover::Row> = rows.iter_mut().collect();
    let Err(Written::Failed { reason, .. }) = block(codex::apply(&context, &mut refs, &fake))
    else {
        panic!("it was not refused");
    };
    assert!(!reason.is_empty());
    let env = fake.config.borrow()["config"]["mcp_servers"]["pseudolife-memory"]["env"].clone();
    assert_eq!(env[URL_KEY], OLD, "the refused write changed nothing");
}

#[test]
fn before_pairing_the_codex_plan_names_the_file_the_login_will_have() {
    let home = Home::new();
    let fake = FakeCodex::new(&home.0, json!({URL_KEY: OLD}));
    let mut context = ctx(vec!["codex"], NEW);
    context.logins = Logins::new(NEW, Some(Given::Pairing), Vec::new());
    let rows = block(codex::rows_for(
        &context,
        &home.config(),
        Some("pseudolife-mcp".into()),
        &fake,
    ))
    .ok()
    .unwrap();
    let file = rows[0]
        .changes
        .iter()
        .find(|(k, _, _)| k == FILE_KEY)
        .unwrap();
    let file = PathBuf::from(file.2.as_deref().unwrap());
    let key = Address::parse(NEW).unwrap().key();
    assert!(
        file.ends_with(Path::new("banks").join(key).join("codex.token")),
        "{file:?}"
    );
}

#[test]
fn a_codex_configuration_changed_after_the_plan_is_refused_untouched() {
    let home = Home::new();
    let token = home.0.join("t.token");
    crate::board::state::atomic_create(&token, b"fixture-token").unwrap();
    let fake = FakeCodex::new(
        &home.0,
        json!({URL_KEY: OLD, FILE_KEY: token.to_str().unwrap()}),
    );
    let context = ctx(vec!["codex"], NEW);
    let mut rows = block(codex::rows_for(
        &context,
        &home.config(),
        Some("pseudolife-mcp".into()),
        &fake,
    ))
    .ok()
    .unwrap();
    // Someone edits Codex's configuration between the plan and the write.
    for root in ["/config", "/layers/0/config"] {
        fake.config.borrow_mut().pointer_mut(root).unwrap()["mcp_servers"]["pseudolife-memory"]["env"]
            ["EXTRA"] = json!("added later");
    }
    let mut refs: Vec<&mut discover::Row> = rows.iter_mut().collect();
    let done = block(codex::apply(&context, &mut refs, &fake));
    assert!(matches!(done, Err(Written::Changed)));
    let env = fake.config.borrow()["config"]["mcp_servers"]["pseudolife-memory"]["env"].clone();
    assert_eq!(env[URL_KEY], OLD);
}

// ---- the unattended-update schedules, through a fake scheduler ----

/// (client, url, time, shaped, why) for one schedule installed.
type Installed = (
    bool,
    Option<&'static str>,
    Option<&'static str>,
    bool,
    Option<&'static str>,
);

#[derive(Default)]
struct FakeScheduler {
    installed: Vec<Installed>,
    /// (other kind, reason) when `--schedule` here would refuse.
    refuse_here: Option<(bool, String)>,
    refuse_write: Option<String>,
    /// Set on every schedule installed: (cause, fix).
    overridden: Option<(&'static str, &'static str)>,
    /// What a re-read after a write returns instead of what was written.
    after_write: Option<Vec<Installed>>,
    /// Set on what a re-read after a write returns: (cause, fix).
    after_overridden: Option<(&'static str, &'static str)>,
    differs: Option<&'static str>,
    encoded: bool,
    /// Set on every schedule installed.
    mismatch: Option<&'static str>,
    /// Why the re-read before writing fails, when it does.
    reread_error: Option<String>,
    made: RefCell<Vec<(bool, String, String)>>,
    /// What the daemon's run is given, as its definition names it.
    token_file: RefCell<Option<String>>,
    /// Its files are written and not loaded yet.
    unloaded: Cell<bool>,
}
fn blocker(
    pair: Option<(&'static str, &'static str)>,
) -> Option<crate::cli::update::schedules::Blocker> {
    pair.map(|(cause, fix)| crate::cli::update::schedules::Blocker::new(cause, fix))
}

impl FakeScheduler {
    fn listed(
        &self,
        list: &[Installed],
        overridden: Option<(&'static str, &'static str)>,
    ) -> Vec<schedule::Found> {
        list.iter()
            .map(|(client, url, time, shaped, why)| {
                let task = if *client { "client" } else { "daemon" };
                schedule::Found {
                    client: *client,
                    place: format!("the scheduled task '{task}'"),
                    time: time.map(str::to_owned),
                    url: url.map(str::to_owned),
                    token_file: self.token_file.borrow().clone().filter(|_| !client),
                    unloaded: self.unloaded.get(),
                    shaped: *shaped && !self.unloaded.get(),
                    why: why.map(str::to_owned),
                    overridden: blocker(
                        overridden.or(self
                            .unloaded
                            .get()
                            .then_some(("systemd has not loaded it", "load it"))),
                    ),
                    differs: self.differs.map(str::to_owned),
                    encoded: self.encoded,
                    mismatch: self.mismatch.map(str::to_owned),
                    remove: format!("schtasks /Delete /TN \"{task}\" /F"),
                }
            })
            .collect()
    }
}

impl schedule::Scheduler for FakeScheduler {
    fn found(&self) -> Vec<schedule::Found> {
        self.listed(&self.installed, self.overridden)
    }
    fn load(&self) -> bool {
        self.unloaded.replace(false)
    }
    fn preflight(&self, _client: bool, _url: &str) -> Result<(), schedule::Refusal> {
        match &self.refuse_here {
            Some((other_kind, reason)) => Err(schedule::Refusal {
                other_kind: *other_kind,
                reason: reason.clone(),
            }),
            None => Ok(()),
        }
    }
    fn reread(&self, client: bool) -> Result<Option<schedule::Found>, String> {
        if let Some(cause) = &self.reread_error {
            return Err(cause.clone());
        }
        // After a write, what was written (as `--schedule` writes it), or what
        // the test says the read back shows.
        let made = self
            .made
            .borrow()
            .iter()
            .rev()
            .find(|made| made.0 == client)
            .cloned();
        if let Some((_, when, url)) = made {
            if let Some(after) = &self.after_write {
                return Ok(self
                    .listed(after, self.after_overridden)
                    .into_iter()
                    .find(|found| found.client == client));
            }
            let written: Installed = (
                client,
                Some(Box::leak(url.into_boxed_str())),
                Some(Box::leak(when.into_boxed_str())),
                true,
                None,
            );
            return Ok(self
                .listed(&[written], self.after_overridden)
                .into_iter()
                .next());
        }
        Ok(self
            .found()
            .into_iter()
            .find(|found| found.client == client))
    }
    fn recreate(
        &self,
        client: bool,
        when: &str,
        url: &str,
        token_file: Option<&str>,
        check: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), schedule::Stop> {
        if let Some(cause) = &self.refuse_write {
            return Err(schedule::Stop::Failed(cause.clone()));
        }
        // As `--schedule` does: its own checks, then `check`, then the write.
        check().map_err(schedule::Stop::Changed)?;
        if !client {
            *self.token_file.borrow_mut() = token_file.map(str::to_owned);
        }
        self.made
            .borrow_mut()
            .push((client, when.to_owned(), url.to_owned()));
        Ok(())
    }
    fn cancelled(&self) -> bool {
        false
    }
}

const LOCAL_OLD: &str = "http://127.0.0.1:8765";
const LOCAL_NEW: &str = "http://127.0.0.1:8766";

fn schedule_rows(fake: &Rc<FakeScheduler>, url: &str, remote: bool) -> Vec<discover::Row> {
    let mut context = ctx(CLIENTS.to_vec(), url);
    context.remote = remote;
    schedule::with_backend(fake.clone(), || schedule::rows(&context).ok().unwrap())
}

#[test]
fn a_local_daemon_schedule_naming_another_daemon_is_re_created_keeping_its_time() {
    let fake = Rc::new(FakeScheduler {
        installed: vec![(false, Some(LOCAL_OLD), Some("03:07"), true, None)],
        ..FakeScheduler::default()
    });
    let rows = schedule_rows(&fake, LOCAL_NEW, false);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        (row.client, row.place, row.state),
        ("unattended-update", "schedule", "change")
    );
    assert_eq!(
        row.changes,
        vec![(
            "--daemon-url".to_owned(),
            Some(LOCAL_OLD.to_owned()),
            Some(LOCAL_NEW.to_owned())
        )]
    );
    let (notes, failures) = schedule::apply(&rows, LOCAL_NEW, true, "", fake.as_ref());
    assert!(failures.is_empty());
    assert_eq!(
        *fake.made.borrow(),
        vec![(false, "03:07".to_owned(), LOCAL_NEW.to_owned())]
    );
    assert!(notes[0].contains("daily at 03:07"), "{notes:?}");
}

/// Without a login of its own the real scheduler writes nothing for a daemon's
/// schedule: the one in this process's environment can be for another address.
/// The check refuses, so that a write is never reached here.
#[test]
fn a_daemon_schedule_never_takes_its_login_from_the_environment() {
    let refuse = || Err("reached".to_owned());
    let stopped = schedule::backend().recreate(false, "03:07", LOCAL_NEW, None, &refuse);
    let Err(schedule::Stop::Failed(why)) = stopped else {
        panic!("it went on to the write");
    };
    assert_eq!(why, "it has no login for that daemon");
}

/// The scheduled update is given its address and its login in one definition,
/// and its login goes to another address on the same word as every app's.
#[test]
fn a_daemon_schedule_goes_to_a_new_address_with_its_login_or_stays() {
    for leaving in [true, false] {
        let root = Home::new();
        let file = root.0.join("update.token");
        crate::board::state::atomic_create(&file, b"t-update").unwrap();
        let file = file.to_str().unwrap().to_owned();
        let fake = Rc::new(FakeScheduler {
            installed: vec![(false, Some(LOCAL_OLD), Some("03:07"), true, None)],
            token_file: RefCell::new(Some(file.clone())),
            ..FakeScheduler::default()
        });
        let mut context = ctx(CLIENTS.to_vec(), LOCAL_NEW);
        context.remote = false;
        let word = leaving.then(|| Address::parse(LOCAL_OLD).unwrap());
        context.logins = Logins::new(LOCAL_NEW, None, word.into_iter().collect())
            .with_store(crate::bank_store::BankStore::at(root.0.join("banks")));
        let rows = |context: &Ctx| {
            schedule::with_backend(fake.clone(), || schedule::rows(context).ok().unwrap())
        };
        let entries = rows(&context)
            .into_iter()
            .map(|row| (row.client, row.held.unwrap()))
            .collect();
        let bank = login::Bank {
            auth: true,
            id: None,
            read_only: false,
        };
        block(
            context
                .logins
                .look(bank, entries, BTreeMap::new(), BTreeMap::new()),
        );
        let mut planned = rows(&context);
        if !leaving {
            assert_eq!(planned[0].state, "manual");
            assert!(
                planned[0].detail.contains(&format!("stays at {LOCAL_OLD}"))
                    && planned[0].detail.contains(&format!(
                        "from a shell with {URL_KEY}={LOCAL_NEW} and {FILE_KEY}="
                    )),
                "{}",
                planned[0].detail
            );
            assert!(
                schedule::apply(&planned, LOCAL_NEW, false, "", fake.as_ref())
                    .0
                    .is_empty()
            );
            assert_eq!(*fake.token_file.borrow(), Some(file));
            continue;
        }
        let keys: Vec<&str> = planned[0]
            .changes
            .iter()
            .map(|(k, ..)| k.as_str())
            .collect();
        assert_eq!(
            (planned[0].state, keys),
            ("change", vec!["--daemon-url", FILE_KEY])
        );
        context.logins.read_logins();
        context.logins.store();
        planned[0].settle(&context.logins);
        let (notes, failures) = schedule::apply(&planned, LOCAL_NEW, false, "", fake.as_ref());
        assert_eq!((notes.len(), failures), (1, Vec::new()));
        let stored = fake.token_file.borrow().clone().unwrap();
        assert!(stored.ends_with("unattended-update.token"), "{stored}");
        assert_eq!(
            check_token_file(LOCAL_NEW, &stored).unwrap().token(),
            "t-update"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "t-update");
    }
}

/// A run that ended between the two steps of a schedule's write: the plan says
/// that the last one is left, looking changes nothing, and the run makes it.
#[test]
fn a_schedule_that_was_not_loaded_is_loaded_by_the_run_not_by_the_plan() {
    for named in [OLD, NEW] {
        let fake = Rc::new(FakeScheduler {
            installed: vec![(true, Some(named), Some("04:30"), true, None)],
            unloaded: Cell::new(true),
            ..FakeScheduler::default()
        });
        let rows = schedule_rows(&fake, NEW, true);
        assert!(fake.unloaded.get(), "looking loads nothing");
        assert_eq!(rows[0].state, "change", "{}", rows[0].detail);
        assert!(
            rows[0].notes[0].contains("connect has it load them"),
            "{:?}",
            rows[0].notes
        );
        let (notes, failures) = schedule::apply(&rows, NEW, false, "", fake.as_ref());
        assert!(!fake.unloaded.get());
        assert_eq!((notes.len(), failures), (1, Vec::new()));
        assert_eq!(fake.made.borrow().len(), 1);
    }
}

/// A schedule that names no token file uses the one in the variables. It counts
/// as the schedule's login when both name the same address.
#[test]
fn a_login_in_the_variables_counts_for_a_schedule_at_the_same_address() {
    for (named, goes) in [
        ("http://10.0.0.7:8765", false),
        (LOCAL_OLD, true),
        ("", false),
    ] {
        let root = Home::new();
        let file = root.0.join("shared.token");
        crate::board::state::atomic_create(&file, b"t-shared").unwrap();
        let file = file.to_str().unwrap().to_owned();
        let variables = Rc::new(FakeVariables::default());
        variables.now.borrow_mut().extend(
            [(URL_KEY, named), (FILE_KEY, file.as_str())]
                .map(|(name, text)| (name.to_owned(), value("REG_SZ", text))),
        );
        let fake = Rc::new(FakeScheduler {
            installed: vec![(false, Some(LOCAL_OLD), Some("03:07"), true, None)],
            token_file: RefCell::new(Some(file)),
            ..FakeScheduler::default()
        });
        let mut context = ctx(CLIENTS.to_vec(), LOCAL_NEW);
        context.remote = false;
        context.logins = Logins::new(LOCAL_NEW, None, vec![Address::parse(LOCAL_OLD).unwrap()])
            .with_store(crate::bank_store::BankStore::at(root.0.join("banks")));
        let rows = |context: &Ctx| {
            user_env::with_backend(variables.clone(), || {
                schedule::with_backend(fake.clone(), || schedule::rows(context).ok().unwrap())
            })
        };
        let entries = rows(&context)
            .into_iter()
            .map(|row| (row.client, row.held.unwrap()))
            .collect();
        let bank = login::Bank {
            auth: true,
            id: None,
            read_only: false,
        };
        block(
            context
                .logins
                .look(bank, entries, BTreeMap::new(), BTreeMap::new()),
        );
        let planned = rows(&context);
        let state = if goes { "change" } else { "manual" };
        assert_eq!(planned[0].state, state, "{named}: {}", planned[0].detail);
    }
}

#[test]
fn a_client_schedule_follows_a_remote_daemon_but_a_daemon_schedule_does_not() {
    let fake = Rc::new(FakeScheduler {
        installed: vec![
            (false, Some(OLD), Some("03:07"), true, None),
            (true, Some(OLD), Some("04:30"), true, None),
        ],
        ..FakeScheduler::default()
    });
    let rows = schedule_rows(&fake, NEW, true);
    assert_eq!(rows.len(), 2);
    // The daemon's schedule updates a daemon on this machine, which is no
    // longer the one in use: a manual row, as the oracle words it.
    assert_eq!(rows[0].state, "manual");
    assert!(
        rows[0]
            .detail
            .contains("remove it here with `schtasks /Delete /TN \"daemon\" /F`"),
        "{}",
        rows[0].detail
    );
    // The client schedule names the daemon it follows: re-created.
    assert_eq!(
        (rows[1].place, rows[1].state),
        ("client-schedule", "change")
    );
    schedule::apply(&rows, NEW, true, "", fake.as_ref());
    assert_eq!(
        *fake.made.borrow(),
        vec![(true, "04:30".to_owned(), NEW.to_owned())]
    );
}

#[test]
fn a_schedule_already_naming_the_daemon_is_current_and_none_is_ever_created() {
    let current = Rc::new(FakeScheduler {
        installed: vec![(
            true,
            Some("http://10.0.0.7:8765/"),
            Some("04:30"),
            true,
            None,
        )],
        ..FakeScheduler::default()
    });
    let rows = schedule_rows(&current, NEW, true);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, "current");
    schedule::apply(&rows, NEW, true, "", current.as_ref());
    // With no schedule installed there is no row, and nothing is written.
    let none = Rc::new(FakeScheduler::default());
    let rows = schedule_rows(&none, NEW, true);
    assert!(rows.is_empty());
    schedule::apply(&rows, NEW, true, "", none.as_ref());
    assert!(current.made.borrow().is_empty() && none.made.borrow().is_empty());
}

#[test]
fn a_schedule_connect_cannot_re_create_as_written_is_left_with_the_command() {
    // Near miss beside each guard: the same schedule shaped as `--schedule`
    // writes it, with a URL and time, of the kind written here, re-creates.
    let shaped: Installed = (true, Some(OLD), Some("04:30"), true, None);
    for (installed, refuse_here, says) in [
        (
            (true, Some(OLD), Some("04:30"), false, None),
            None,
            "it is not exactly what `update --schedule` writes",
        ),
        (
            (true, None, Some("04:30"), false, None),
            None,
            "names no `--daemon-url` connect can read",
        ),
        (
            (
                true,
                Some(OLD),
                Some("04:30"),
                false,
                Some("no verified stable native launcher"),
            ),
            None,
            "cannot tell whether it is the one `update --schedule` writes (no verified stable native launcher)",
        ),
        (
            (true, Some(OLD), None, true, None),
            None,
            "its daily time could not be read",
        ),
        (
            shaped,
            Some((false, "no bearer resolves for the scheduled run".to_owned())),
            "connect cannot re-create it here (no bearer resolves for the scheduled run); fix that",
        ),
    ] {
        let fake = Rc::new(FakeScheduler {
            installed: vec![installed],
            refuse_here: refuse_here.clone(),
            ..FakeScheduler::default()
        });
        let rows = schedule_rows(&fake, NEW, true);
        assert_eq!(rows[0].state, "manual", "{says}");
        assert!(rows[0].detail.contains(says), "{}", rows[0].detail);
        let when = installed.2.unwrap_or("HH:MM");
        assert!(
            rows[0].detail.ends_with(&format!(
                "`pseudolife-mcp update --schedule {when} --daemon-url {NEW}`"
            )),
            "{}",
            rows[0].detail
        );
        schedule::apply(&rows, NEW, true, "", fake.as_ref());
        assert!(fake.made.borrow().is_empty());
    }
    let fake = Rc::new(FakeScheduler {
        installed: vec![shaped],
        ..FakeScheduler::default()
    });
    assert_eq!(schedule_rows(&fake, NEW, true)[0].state, "change");
}

#[test]
fn a_schedule_of_the_other_kind_names_its_removal_before_any_schedule_step() {
    // `--schedule` here would write the daemon's schedule beside this client
    // one: the fix removes exactly this one first, never adds a second.
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, Some(OLD), Some("04:30"), true, None)],
        refuse_here: Some((
            true,
            "this machine runs the daemon container, so `update --schedule` here writes the daemon's schedule instead".to_owned(),
        )),
        ..FakeScheduler::default()
    });
    let rows = schedule_rows(&fake, NEW, true);
    assert_eq!(rows[0].state, "manual");
    let detail = &rows[0].detail;
    let remove = detail
        .find("remove this one with `schtasks /Delete /TN \"client\" /F`")
        .expect(detail);
    let schedule = detail
        .find("pseudolife-mcp update --schedule")
        .expect(detail);
    assert!(remove < schedule, "{detail}");
    assert!(
        detail.contains("writes the daemon's schedule instead"),
        "{detail}"
    );
}

#[test]
fn a_hand_edited_url_is_a_manual_row_not_a_deferral() {
    // Unsupported saved URLs remain manual: an IPvFuture host or an invalid port.
    for url in ["http://[v1.fe]:8765", "http://10.0.0.5:8765\u{e9}"] {
        let fake = Rc::new(FakeScheduler {
            installed: vec![(true, Some(url), Some("04:30"), false, None)],
            ..FakeScheduler::default()
        });
        let rows = schedule_rows(&fake, NEW, true);
        assert_eq!(rows[0].state, "manual", "{url}");
        assert!(
            rows[0].detail.contains("<unreadable URL>"),
            "{}",
            rows[0].detail
        );
    }
}

#[test]
fn a_schedule_that_cannot_be_re_created_says_what_changed_and_the_command_that_finishes_it() {
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, Some(OLD), Some("04:30"), true, None)],
        refuse_write: Some("Task Scheduler registration failed".to_owned()),
        ..FakeScheduler::default()
    });
    let rows = schedule_rows(&fake, NEW, true);
    let (notes, failures) = schedule::apply(&rows, NEW, true, "", fake.as_ref());
    assert!(notes.is_empty());
    assert_eq!(
        failures,
        vec![format!(
            "the client registrations now name {NEW} (backups above), but the scheduled task 'client' was not re-created (Task Scheduler registration failed); finish it with `pseudolife-mcp update --schedule 04:30 --daemon-url {NEW}`"
        )]
    );
    // With no client file re-pointed, it never claims the registrations moved.
    let (_, failures) = schedule::apply(&rows, NEW, false, "", fake.as_ref());
    assert!(
        failures[0].starts_with("the scheduled task 'client' was not re-created"),
        "{}",
        failures[0]
    );
}

#[test]
fn a_schedule_removed_or_changed_after_the_plan_is_left_as_it_now_is() {
    let read: Installed = (true, Some(OLD), Some("04:30"), true, None);
    let fake = Rc::new(FakeScheduler {
        installed: vec![read],
        ..FakeScheduler::default()
    });
    let rows = schedule_rows(&fake, NEW, true);
    assert_eq!(rows[0].state, "change");
    // Near miss: the same schedule still installed re-creates.
    let same = FakeScheduler {
        installed: vec![read],
        ..FakeScheduler::default()
    };
    let (_, failures) = schedule::apply(&rows, NEW, true, "", &same);
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(same.made.borrow().len(), 1);
    let changed =
        "it changed after connect read it (its daemon URL, token file, time, state or shape)";
    for (later, cause) in [
        (
            FakeScheduler::default(),
            "it was removed after connect read it",
        ),
        (
            FakeScheduler {
                installed: vec![(true, Some(OLD), Some("04:30"), false, None)],
                ..FakeScheduler::default()
            },
            changed,
        ),
        (
            FakeScheduler {
                installed: vec![(true, Some(OLD), Some("05:00"), true, None)],
                ..FakeScheduler::default()
            },
            changed,
        ),
        (
            FakeScheduler {
                installed: vec![(
                    true,
                    Some("http://10.0.0.9:8765"),
                    Some("04:30"),
                    true,
                    None,
                )],
                ..FakeScheduler::default()
            },
            changed,
        ),
        (
            FakeScheduler {
                installed: vec![(true, Some(OLD), Some("04:30"), true, Some("unreadable"))],
                ..FakeScheduler::default()
            },
            changed,
        ),
        (
            FakeScheduler {
                installed: vec![read],
                overridden: Some(("the systemd drop-in X sets ExecStart=", "remove it")),
                ..FakeScheduler::default()
            },
            "the systemd drop-in X sets ExecStart= (found when connect read it again immediately before writing)",
        ),
        (
            FakeScheduler {
                installed: vec![read],
                differs: Some("an end date"),
                ..FakeScheduler::default()
            },
            changed,
        ),
        (
            FakeScheduler {
                installed: vec![(false, Some(OLD), Some("04:30"), true, None)],
                ..FakeScheduler::default()
            },
            "it was removed after connect read it",
        ),
        (
            FakeScheduler {
                installed: vec![read],
                reread_error: Some("interrupted".to_owned()),
                ..FakeScheduler::default()
            },
            "connect could not read it again immediately before writing (interrupted)",
        ),
    ] {
        let (notes, failures) = schedule::apply(&rows, NEW, true, "", &later);
        assert!(later.made.borrow().is_empty(), "{cause}");
        assert!(notes.is_empty(), "{cause}");
        assert_eq!(
            failures,
            vec![format!(
                "the client registrations now name {NEW} (backups above), but the scheduled task 'client' was not re-created: {cause}, so connect leaves it as it is; re-run connect to plan it again"
            )],
        );
    }
}

#[test]
fn a_drop_in_override_is_a_manual_row_naming_it_even_when_the_base_names_the_daemon() {
    let cause = "the systemd drop-in /home/u/.config/systemd/user/pseudolife-client-update.service.d/override.conf sets ExecStart=, which takes precedence over the files `update --schedule` writes";
    let fix = "remove the drop-in and run `systemctl --user daemon-reload` for connect to re-create the schedule on its next run";
    let clause = format!("{cause}, so connect cannot vouch for it and leaves it as it is: {fix}");
    // The base unit names the new daemon (what following `--schedule` leaves)
    // and the old one: neither is current or re-created.
    for base in [NEW, OLD] {
        let fake = Rc::new(FakeScheduler {
            installed: vec![(true, Some(base), Some("04:30"), false, None)],
            overridden: Some((cause, fix)),
            ..FakeScheduler::default()
        });
        let rows = schedule_rows(&fake, NEW, true);
        assert_eq!(rows[0].state, "manual", "{base}");
        // The row is the place and the sentence discovery built, cause and
        // next step, with no `--schedule` (which rewrites only the base files).
        let detail = &rows[0].detail;
        assert_eq!(detail, &format!("the scheduled task 'client': {clause}"));
        assert!(!detail.contains("update --schedule 04:30"), "{detail}");
        schedule::apply(&rows, NEW, true, "", fake.as_ref());
        assert!(fake.made.borrow().is_empty());
    }
    // Near miss: the same schedule with no override, naming the daemon, is
    // current.
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, Some(NEW), Some("04:30"), true, None)],
        ..FakeScheduler::default()
    });
    assert_eq!(schedule_rows(&fake, NEW, true)[0].state, "current");
    // The daemon's own schedule after the daemon moved away: removing it
    // resolves it whatever the drop-in says, so that row comes first.
    let fake = Rc::new(FakeScheduler {
        installed: vec![(false, Some(OLD), Some("04:30"), false, None)],
        overridden: Some((cause, fix)),
        ..FakeScheduler::default()
    });
    let moved = schedule_rows(&fake, NEW, true);
    assert_eq!(moved[0].state, "manual");
    assert!(
        moved[0]
            .detail
            .contains("remove it here with `schtasks /Delete /TN \"daemon\" /F`"),
        "{}",
        moved[0].detail
    );
    // It names the cause found, without the fix (which promises a
    // re-creation connect will not make for a daemon that moved away).
    assert!(
        moved[0].detail.ends_with(&format!(
            "Also found here: {cause}; if that reports an error, deal with that first"
        )),
        "{}",
        moved[0].detail
    );
    assert!(!moved[0].detail.contains(fix), "{}", moved[0].detail);
    // Near miss: with the daemon still on this machine, the drop-in row.
    let here = schedule_rows(&fake, LOCAL_NEW, false);
    assert!(here[0].detail.ends_with(&clause), "{}", here[0].detail);
}

#[test]
fn a_schedule_naming_the_daemon_is_current_only_as_schedule_writes_it() {
    // Near miss: as `--schedule` writes it, naming the daemon: current.
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, Some(NEW), Some("04:30"), true, None)],
        ..FakeScheduler::default()
    });
    assert_eq!(schedule_rows(&fake, NEW, true)[0].state, "current");
    // The first `--daemon-url` names the daemon, but a hand edit (a second
    // `--daemon-url`, an added `ExecStartPost=`, a second task action) is not
    // what `--schedule` writes: never current, never re-created.
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, Some(NEW), Some("04:30"), false, None)],
        ..FakeScheduler::default()
    });
    let rows = schedule_rows(&fake, NEW, true);
    assert_eq!(rows[0].state, "manual");
    // It names the new daemon first: the row says so, not "runs against",
    // and does not blame a hand edit (another shell's environment differs
    // too); the fix makes it one connect manages.
    assert!(
        rows[0].detail.starts_with(&format!(
            "the scheduled task 'client' names {NEW} first, but is not exactly the schedule `update --schedule` writes from this shell, so connect cannot vouch"
        )),
        "{}",
        rows[0].detail
    );
    assert!(
        !rows[0].detail.contains("runs against"),
        "{}",
        rows[0].detail
    );
    assert!(!rows[0].detail.contains("hand edit"), "{}", rows[0].detail);
    assert!(
        rows[0].detail.ends_with(&format!(
            "makes it one connect manages: `pseudolife-mcp update --schedule 04:30 --daemon-url {NEW}`"
        )),
        "{}",
        rows[0].detail
    );
    schedule::apply(&rows, NEW, true, "", fake.as_ref());
    assert!(fake.made.borrow().is_empty());
    // A task naming the daemon with a setting `--schedule` does not write:
    // nothing to change for the move, said so, never called current.
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, Some(NEW), Some("04:30"), false, None)],
        differs: Some("an end date"),
        ..FakeScheduler::default()
    });
    let rows = schedule_rows(&fake, NEW, true);
    assert_eq!(rows[0].state, "manual");
    assert!(
        rows[0]
            .detail
            .contains(&format!("names {NEW} and differs from what `update --schedule` writes only in an end date, so it needs no change for this move")),
        "{}",
        rows[0].detail
    );
    // What differs is shown when discovery can name it; and a task with a
    // named setting that also differs elsewhere is not told "no change".
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, Some(NEW), Some("04:30"), false, None)],
        differs: Some("an end date"),
        mismatch: Some("it has 2 actions where `update --schedule` registers one"),
        ..FakeScheduler::default()
    });
    let detail = &schedule_rows(&fake, NEW, true)[0].detail;
    assert!(
        detail.contains(
            "writes from this shell (it has 2 actions where `update --schedule` registers one)"
        ),
        "{detail}"
    );
    assert!(!detail.contains("needs no change"), "{detail}");
    // The daemon's own schedule, already naming the new daemon on another
    // machine, is not current: its next step is removing it, by its own
    // command, never `--unschedule`, which removes the client schedule too.
    let fake = Rc::new(FakeScheduler {
        installed: vec![(false, Some(NEW), Some("04:30"), true, None)],
        ..FakeScheduler::default()
    });
    let rows = schedule_rows(&fake, NEW, true);
    assert_eq!(rows[0].state, "manual");
    assert!(
        rows[0]
            .detail
            .contains("remove it here with `schtasks /Delete /TN \"daemon\" /F`"),
        "{}",
        rows[0].detail
    );
    assert!(
        !rows[0].detail.contains("--unschedule"),
        "{}",
        rows[0].detail
    );
    // Near miss: the client schedule naming the remote daemon is current.
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, Some(NEW), Some("04:30"), true, None)],
        ..FakeScheduler::default()
    });
    assert_eq!(schedule_rows(&fake, NEW, true)[0].state, "current");
}

#[test]
fn a_write_is_reported_only_when_it_reads_back_as_written() {
    let read: Installed = (true, Some(OLD), Some("04:30"), true, None);
    let plan = |fake: &Rc<FakeScheduler>| schedule_rows(fake, NEW, true);
    // Near miss: it reads back as written: the note.
    let fake = Rc::new(FakeScheduler {
        installed: vec![read],
        ..FakeScheduler::default()
    });
    let (notes, failures) = schedule::apply(&plan(&fake), NEW, true, "", fake.as_ref());
    assert!(failures.is_empty(), "{failures:?}");
    assert!(
        notes[0].contains(&format!("now runs against {NEW}")),
        "{notes:?}"
    );
    // The write's own daemon-reload loaded a unit file from elsewhere: it was
    // written, but connect does not say it runs against the new daemon.
    let fake = Rc::new(FakeScheduler {
        installed: vec![read],
        after_overridden: Some((
            "systemd's user manager loads pseudolife-client-update.service from /home/u/.config/systemd/user.control/pseudolife-client-update.service, not from the file `update --schedule` writes",
            "remove the other unit file and run `systemctl --user daemon-reload`, or manage this schedule by hand",
        )),
        ..FakeScheduler::default()
    });
    let (notes, failures) = schedule::apply(&plan(&fake), NEW, true, "", fake.as_ref());
    assert_eq!(fake.made.borrow().len(), 1);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(
        failures,
        vec![format!(
            "the client registrations now name {NEW} (backups above), but the scheduled task 'client' was re-created for {NEW}, but when connect reads it back, systemd's user manager loads pseudolife-client-update.service from /home/u/.config/systemd/user.control/pseudolife-client-update.service, not from the file `update --schedule` writes, so connect cannot confirm the run uses the new daemon: remove the other unit file and run `systemctl --user daemon-reload`, or manage this schedule by hand"
        )]
    );
    // It reads back naming another daemon, or not shaped.
    for after in [
        (true, Some(OLD), Some("04:30"), true, None),
        (true, Some(NEW), Some("04:30"), false, None),
        (true, Some(NEW), Some("05:00"), true, None),
    ] {
        let fake = Rc::new(FakeScheduler {
            installed: vec![read],
            after_write: Some(vec![after]),
            ..FakeScheduler::default()
        });
        let (notes, failures) = schedule::apply(&plan(&fake), NEW, true, "", fake.as_ref());
        assert!(notes.is_empty(), "{after:?}");
        assert!(
            failures[0].contains("does not read back as what `update --schedule` writes"),
            "{failures:?}"
        );
    }
}

#[test]
fn a_repair_command_names_the_daemon_connect_moves_to() {
    // Discovery cannot know the target URL, so its repair commands carry a
    // placeholder that the row replaces.
    let fix = Box::leak(
        format!(
            "re-create it with `pseudolife-mcp update --schedule HH:MM --daemon-url {}` at your time",
            crate::cli::update::schedules::TARGET
        )
        .into_boxed_str(),
    );
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, None, None, false, None)],
        overridden: Some(("X is not UTF-8 text", fix)),
        ..FakeScheduler::default()
    });
    let detail = &schedule_rows(&fake, NEW, true)[0].detail;
    assert!(
        detail.ends_with(&format!("--daemon-url {NEW}` at your time")),
        "{detail}"
    );
    assert!(
        !detail.contains(crate::cli::update::schedules::TARGET),
        "{detail}"
    );
}

#[test]
fn a_task_setting_schedule_would_drop_is_named_with_both_ways_on() {
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, Some(OLD), Some("04:30"), false, None)],
        differs: Some("an end date and highest privileges"),
        ..FakeScheduler::default()
    });
    let rows = schedule_rows(&fake, NEW, true);
    assert_eq!(rows[0].state, "manual");
    assert!(
        rows[0].detail.ends_with(&format!(
            "it has an end date and highest privileges, which `update --schedule` does not write, so re-scheduling it would drop that, and connect leaves it as it is: to keep it, change the task's `--daemon-url` argument to {NEW} in Task Scheduler; to drop it, re-schedule it: `pseudolife-mcp update --schedule 04:30 --daemon-url {NEW}`"
        )),
        "{}",
        rows[0].detail
    );
    schedule::apply(&rows, NEW, true, "", fake.as_ref());
    assert!(fake.made.borrow().is_empty());
    // A task registered through the `-EncodedCommand` layout wrapper has no
    // `--daemon-url` argument to edit, so the row says how it can be kept.
    let fake = Rc::new(FakeScheduler {
        installed: vec![(true, Some(OLD), Some("04:30"), false, None)],
        differs: Some("an end date"),
        encoded: true,
        ..FakeScheduler::default()
    });
    let detail = &schedule_rows(&fake, NEW, true)[0].detail;
    assert!(detail.contains("re-register the task by hand with the new daemon URL (its URL is inside the task's `-EncodedCommand` script"), "{detail}");
    assert!(!detail.contains("argument to"), "{detail}");
    assert!(detail.ends_with(&format!("to drop it, re-schedule it: `pseudolife-mcp update --schedule 04:30 --daemon-url {NEW}`")), "{detail}");
}

#[cfg(unix)]
#[test]
fn native_runtime_failure_names_the_system_cause() {
    const CHILD: &str = "PSEUDOLIFE_CONNECT_RUNTIME_TEST";
    if let Ok(mode) = std::env::var(CHILD) {
        let result = run(["http://127.0.0.1:9", "--client", "gemini", "--dry-run"]
            .into_iter()
            .map(OsString::from)
            .collect());
        assert_eq!(
            result,
            Some(ExitCode::from(if mode == "fault" { 1 } else { 4 }))
        );
        return;
    }
    let home = std::env::temp_dir().join(format!("connect-runtime-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&home).unwrap();
    for mode in ["fault", "control"] {
        let mut child = if mode == "fault" {
            let mut command = std::process::Command::new("/bin/sh");
            command.args(["-c", "ulimit -n 4; exec \"$1\" --exact cli::connect::native_tests::native_runtime_failure_names_the_system_cause --nocapture --test-threads=1", "connect-runtime-test"])
                .arg(std::env::current_exe().unwrap());
            command
        } else {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.args([
                "--exact",
                "cli::connect::native_tests::native_runtime_failure_names_the_system_cause",
                "--nocapture",
                "--test-threads=1",
            ]);
            command
        };
        let output = child
            .env_clear()
            .env(CHILD, mode)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("PSEUDOLIFE_MCP_DAEMON_URL", "http://127.0.0.1:9")
            .current_dir(&home)
            .output()
            .unwrap();
        let empty = std::fs::read_dir(&home).unwrap().next().is_none();
        if !output.status.success() {
            let _ = std::fs::remove_dir_all(&home);
            panic!("{mode}: {output:?}");
        }
        assert!(empty);
        if mode == "fault" {
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("I/O runtime"),
                "{output:?}"
            );
        }
    }
    std::fs::remove_dir(home).unwrap();
}
