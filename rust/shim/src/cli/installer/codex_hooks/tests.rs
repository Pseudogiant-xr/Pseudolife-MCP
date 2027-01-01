//! The cases of the frozen Python setup's tests
//! (`tests/test_codex_hook_setup_edges.py`, `tests/test_codex_hook_launcher.py`)
//! against the native step, plus the golden the Python output is pinned to.
use super::definitions::*;
use super::*;
use crate::cli::installer::fake_codex::{FakeCodex, THREAD};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs,
    rc::Rc,
    time::Duration,
};

fn checkout() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        // Private, as a profile folder is: the shared configuration writer
        // refuses a file another account may write.
        let temp = crate::setup::codex::resolved_path(&std::env::temp_dir()).unwrap();
        let path = temp.join(format!("w7-hooks-{}", uuid::Uuid::new_v4().simple()));
        crate::board::state::private_dir(&path).unwrap();
        let path = crate::setup::codex::resolved_path(&path).unwrap();
        Self(path)
    }
    /// A Codex home whose path holds a space, so commands quote it.
    fn home(&self, name: &str) -> PathBuf {
        let home = self.0.join(name).join("w7 hooks").join("codex");
        fs::create_dir_all(&home).unwrap();
        crate::setup::codex::resolved_path(&home).unwrap()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// -- the golden recorded from the Python setup --------------------------------

fn golden() -> Value {
    let family = if cfg!(windows) { "windows" } else { "posix" };
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/cli/installer/codex_hooks/testdata")
        .join(format!("definitions-{family}.json"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn the_definitions_are_the_python_setups_byte_for_byte() {
    let golden = golden();
    let definitions = golden["definitions"].as_object().unwrap();
    assert!(!definitions.is_empty());
    for (literal, expected) in definitions {
        let home = Path::new(literal);
        let bundle = hooks_root(home).join("0123456789abcdef0123");
        assert_eq!(
            Value::Object(launcher_definitions(home)),
            expected["launcher"],
            "{literal}"
        );
        assert_eq!(
            Value::Object(manual_definitions(&bundle, true)),
            expected["manual_marker"],
            "{literal}"
        );
        assert_eq!(
            Value::Object(manual_definitions(&bundle, false)),
            expected["manual_plain"],
            "{literal}"
        );
    }
}

fn substitute(value: &Value, from: &[(&str, String)]) -> Value {
    match value {
        Value::String(text) => {
            let mut text = text.clone();
            for (mark, real) in from {
                text = text.replace(mark, real);
            }
            Value::String(text)
        }
        Value::Array(items) => Value::Array(items.iter().map(|v| substitute(v, from)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), substitute(v, from)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[test]
fn install_writes_the_python_setups_hooks_json_for_every_scenario() {
    let golden = golden();
    let legacy = legacy_commands(&checkout()).unwrap();
    for (name, scenario) in golden["scenarios"].as_object().unwrap() {
        let temp = Temp::new();
        let home = temp.home(name);
        let old = hooks_root(&home).join("0123456789abcdef0123");
        let home_text = home.to_string_lossy().into_owned();
        let old_text = old.to_string_lossy().into_owned();
        if !scenario["input"].is_null() {
            fs::create_dir_all(&old).unwrap();
            let given = substitute(
                &scenario["input"],
                &[("{OLD}", old_text.clone()), ("{HOME}", home_text.clone())],
            );
            fs::write(home.join("hooks.json"), serde_json::to_vec(&given).unwrap()).unwrap();
        }
        let plugin = scenario["plugin"] == true;
        let mut report = Report::default();
        manual::install(
            &home,
            &mut report,
            plugin,
            &checkout().join("plugin/hooks"),
            &legacy,
        )
        .unwrap();
        let first = fs::read(home.join("hooks.json")).unwrap();
        manual::install(
            &home,
            &mut Report::default(),
            plugin,
            &checkout().join("plugin/hooks"),
            &legacy,
        )
        .unwrap();
        assert_eq!(
            fs::read(home.join("hooks.json")).unwrap(),
            first,
            "{name}: a rerun changed hooks.json"
        );
        let written: Value = serde_json::from_slice(&first).unwrap();
        let back = substitute(
            &written,
            &[
                (old_text.as_str(), "{OLD}".into()),
                (home_text.as_str(), "{HOME}".into()),
            ],
        );
        assert_eq!(back, scenario["output"], "{name}");
        let mut text = String::from_utf8(first).unwrap();
        for (real, mark) in [(old_text.as_str(), "{OLD}"), (home_text.as_str(), "{HOME}")] {
            let escaped = serde_json::to_string(real).unwrap();
            text = text.replace(&escaped[1..escaped.len() - 1], mark);
        }
        assert_eq!(
            text,
            scenario["output_text"].as_str().unwrap(),
            "{name}: file bytes"
        );
        if !plugin {
            let pointer = fs::read_to_string(hooks_root(&home).join(POINTER)).unwrap();
            let files = bundle_bytes(&checkout().join("plugin/hooks"), &SCRIPTS).unwrap();
            assert_eq!(pointer.trim(), bundle_digest(&files));
            for (launcher, data) in LAUNCHERS {
                assert_eq!(fs::read(hooks_root(&home).join(launcher)).unwrap(), data);
            }
        }
        if !scenario["input"].is_null() {
            // A bundle from before the launcher is never removed: a running
            // session's commands may still name it.
            assert!(old.is_dir(), "{name}");
            assert!(
                !report.backups.is_empty(),
                "{name}: the displaced file is kept"
            );
        }
    }
}

#[test]
fn the_python_files_bytes_are_a_rerun_noop_for_the_native_install() {
    // A hooks.json the Python setup wrote is already what native writes.
    let temp = Temp::new();
    let home = temp.home("noop");
    let golden = golden();
    let text = golden["scenarios"]["fresh"]["output_text"]
        .as_str()
        .unwrap()
        .replace(
            "{HOME}",
            serde_json::to_string(&home.to_string_lossy())
                .unwrap()
                .trim_matches('"'),
        );
    fs::write(home.join("hooks.json"), &text).unwrap();
    let mut report = Report::default();
    let legacy = legacy_commands(&checkout()).unwrap();
    manual::install(
        &home,
        &mut report,
        false,
        &checkout().join("plugin/hooks"),
        &legacy,
    )
    .unwrap();
    assert_eq!(fs::read_to_string(home.join("hooks.json")).unwrap(), text);
    assert!(report.backups.is_empty());
}

// -- a fake host ------------------------------------------------------------------

/// The overrides and environment a session was started with.
type Opened = (Value, Vec<(String, Option<String>)>);

struct Shared {
    codex: RefCell<FakeCodex>,
    opened: RefCell<Vec<Opened>>,
    turned: Cell<bool>,
    closed_after_turn: Cell<bool>,
}

struct FakeSession {
    shared: Rc<Shared>,
    events: Vec<Value>,
}

impl Rpc for FakeSession {
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, SetupError> {
        let result = {
            let mut codex = self.shared.codex.borrow_mut();
            let result = codex.call(method, params);
            self.events.append(&mut codex.pending);
            result
        };
        if method == "turn/start" {
            self.shared.turned.set(true);
        }
        result
    }
}

impl Session for FakeSession {
    fn events(&self) -> &[Value] {
        &self.events
    }
    async fn receive(&mut self, _timeout: Duration) -> Result<Value, SetupError> {
        Err(SetupError("fixture: no further messages"))
    }
    async fn close(&mut self) {
        if self.shared.turned.get() {
            self.shared.closed_after_turn.set(true);
        }
    }
}

struct Launcher(Rc<Shared>);
impl Codex for Launcher {
    type Session = FakeSession;
    async fn open(
        &self,
        overrides: &Value,
        environment: &[(String, Option<String>)],
    ) -> Result<FakeSession, SetupError> {
        self.0
            .opened
            .borrow_mut()
            .push((overrides.clone(), environment.to_vec()));
        self.0.codex.borrow_mut().session_overrides = overrides
            .as_object()
            .filter(|o| !o.is_empty())
            .map(|_| overrides.clone());
        Ok(FakeSession {
            shared: self.0.clone(),
            events: vec![],
        })
    }
}

#[derive(Clone)]
struct FakeDaemon {
    shared: Rc<Shared>,
    healthy: bool,
    checkin: bool,
    opens: bool,
    closes: bool,
}
impl Daemon for FakeDaemon {
    async fn healthy(&self) -> bool {
        self.healthy
    }
    async fn serves_checkin(&self) -> bool {
        self.checkin
    }
    async fn episode_open(&self, thread: &str) -> Result<bool, SetupError> {
        assert_eq!(thread, THREAD);
        Ok(self.opens
            && self.shared.turned.get()
            && !(self.closes && self.shared.closed_after_turn.get()))
    }
    fn health_wait(&self) -> Duration {
        Duration::ZERO
    }
    fn hook_wait(&self) -> Duration {
        Duration::from_millis(10)
    }
}

struct FakeHost {
    shared: Rc<Shared>,
    daemon: RefCell<Option<FakeDaemon>>,
    env: BTreeMap<String, String>,
    connected: RefCell<Option<(String, Option<String>)>>,
    /// Why the checkout's plugin folder is not the release's, if it is not.
    not_release: RefCell<Option<String>>,
}

impl Host for FakeHost {
    type Codex = Launcher;
    type Daemon = FakeDaemon;
    fn codex(&self, _home: &Path, _cwd: &Path) -> Result<Launcher, Fail> {
        Ok(Launcher(self.shared.clone()))
    }
    fn daemon(&self, url: String, token: Option<TokenFor>) -> FakeDaemon {
        let token = token.map(|pair| {
            assert_eq!(pair.url(), url);
            pair.token().to_owned()
        });
        *self.connected.borrow_mut() = Some((url, token));
        self.daemon.borrow().clone().unwrap()
    }
    fn var(&self, key: &str) -> Option<String> {
        self.env.get(key).cloned()
    }
    fn release_checkout(&self, _checkout: &Path, _version: &str) -> Result<(), String> {
        self.not_release.borrow().clone().map_or(Ok(()), Err)
    }
}

/// A Codex home with config.toml and hooks.json a user wrote, and a fake
/// Codex over it whose turn reports every hook healthy.
struct World {
    _temp: Temp,
    home: PathBuf,
    host: FakeHost,
    seeded: Vec<(PathBuf, Vec<u8>)>,
}

impl World {
    fn new() -> Self {
        let temp = Temp::new();
        let home = temp.home("world");
        let config = home.join("config.toml");
        fs::write(&config, b"# Preserve trust and preferences\n[hooks.state.other]\ntrusted_hash = \"user-hash\"\n").unwrap();
        let hooks = home.join("hooks.json");
        fs::write(
            &hooks,
            br#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo user"}]}]}}"#,
        )
        .unwrap();
        let seeded = [config, hooks]
            .into_iter()
            .map(|p| {
                let b = fs::read(&p).unwrap();
                (p, b)
            })
            .collect();
        let mut codex = FakeCodex::new(
            &home,
            json!({"mcp_servers": {"pseudolife-memory": {"command": "/opt/pseudolife-mcp", "args": [], "env": {}}}}),
        );
        codex.manual_from = Some(home.join("hooks.json"));
        let digests = temp.0.join("digests");
        codex.turn_mark =
            Some(digests.join(format!("{:x}.mark", Sha256::digest(THREAD.as_bytes()))));
        let shared = Rc::new(Shared {
            codex: RefCell::new(codex),
            opened: RefCell::new(vec![]),
            turned: Cell::new(false),
            closed_after_turn: Cell::new(false),
        });
        let daemon = FakeDaemon {
            shared: shared.clone(),
            healthy: true,
            checkin: false,
            opens: true,
            closes: true,
        };
        let env = BTreeMap::from([(
            "PSEUDOLIFE_DIGEST_DIR".to_owned(),
            digests.to_string_lossy().into_owned(),
        )]);
        let host = FakeHost {
            shared,
            daemon: RefCell::new(Some(daemon)),
            env,
            connected: RefCell::new(None),
            not_release: RefCell::new(None),
        };
        let world = Self {
            _temp: temp,
            home,
            host,
            seeded,
        };
        world.healthy_turn(3, 2);
        world
    }
    fn codex(&self) -> std::cell::RefMut<'_, FakeCodex> {
        self.host.shared.codex.borrow_mut()
    }
    fn daemon(&self, change: impl FnOnce(&mut FakeDaemon)) {
        change(self.host.daemon.borrow_mut().as_mut().unwrap());
    }
    fn healthy_turn(&self, starts: usize, prompts: usize) {
        let mut runs = Vec::new();
        for _ in 0..starts {
            runs.push(json!({"eventName": "sessionStart", "status": "completed",
                "entries": [{"text": "Session episode: e1\nUse memory_agents(action=list) at the first task"}]}));
        }
        for _ in 0..prompts {
            runs.push(
                json!({"eventName": "userPromptSubmit", "status": "completed", "entries": []}),
            );
        }
        self.codex().turn_runs = runs;
    }
    /// The plugin as Codex lists it, from a copy of the checkout's hooks.
    fn plugin(&self) -> Vec<Value> {
        let directory = self.home.join("plugin").join("hooks");
        copy_dir(&checkout().join("plugin/hooks"), &directory);
        let manifest: Value =
            serde_json::from_slice(&fs::read(directory.join("hooks.json")).unwrap()).unwrap();
        let mut listed = Vec::new();
        for (event, groups) in manifest["hooks"].as_object().unwrap() {
            for (g, group) in groups.as_array().unwrap().iter().enumerate() {
                for (h, handler) in group["hooks"].as_array().unwrap().iter().enumerate() {
                    listed.push(json!({
                        "key": format!("plugin-{event}-{g}-{h}"), "currentHash": format!("sha256:{}", "a".repeat(64)),
                        "eventName": format!("{}{}", event[..1].to_lowercase(), &event[1..]),
                        "enabled": true, "trustStatus": "untrusted", "isManaged": false,
                        "sourcePath": directory.join("hooks.json"), "source": "plugin",
                        "pluginId": PLUGIN_ID, "handlerType": "command",
                        "command": handler["commandWindows"],
                    }));
                }
            }
        }
        listed
    }
    fn unchanged(&self) -> bool {
        self.seeded
            .iter()
            .all(|(path, bytes)| fs::read(path).unwrap() == *bytes)
    }
    async fn run(&self, source: &str, trust: &str, instructions: &str) -> Report {
        let mut options = Options {
            source: source.into(),
            trust: trust.into(),
            instructions: instructions.into(),
            non_interactive: true,
            checkout: checkout(),
        };
        let (approved, fallback) = consent(&mut options, false, &mut &b""[..], &mut Vec::new());
        setup(&options, &self.home, &self.host, approved, fallback).await
    }
    fn methods(&self) -> Vec<String> {
        self.codex().calls.iter().map(|(m, _)| m.clone()).collect()
    }
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

fn read_only(methods: &[String]) -> bool {
    methods
        .iter()
        .all(|m| m == "config/read" || m == "hooks/list")
}

// -- consent and the report ------------------------------------------------------------

#[test]
fn consent_never_reads_input_off_a_terminal_and_eof_is_not_approval() {
    let mut options = Options {
        source: "auto".into(),
        trust: "ask".into(),
        instructions: "auto".into(),
        non_interactive: false,
        checkout: checkout(),
    };
    assert_eq!(
        consent(
            &mut options.clone(),
            false,
            &mut &b"1\n"[..],
            &mut Vec::new()
        ),
        (false, false)
    );
    assert_eq!(
        consent(&mut options.clone(), true, &mut &b""[..], &mut Vec::new()),
        (false, false)
    );
    assert_eq!(
        consent(&mut options.clone(), true, &mut &b"\n"[..], &mut Vec::new()),
        (true, true)
    );
    assert_eq!(
        consent(&mut options, true, &mut &b"2\n"[..], &mut Vec::new()),
        (false, true)
    );
    let mut ask = Options {
        source: "auto".into(),
        trust: "ask".into(),
        instructions: "append".into(),
        non_interactive: false,
        checkout: checkout(),
    };
    let mut prompt = Vec::new();
    assert_eq!(
        consent(&mut ask, true, &mut &b"y\n"[..], &mut prompt),
        (true, true)
    );
    assert!(String::from_utf8(prompt).unwrap().ends_with("[y/N] "));
    let mut yes = Options {
        trust: "yes".into(),
        ..ask.clone()
    };
    assert_eq!(
        consent(&mut yes, false, &mut &b""[..], &mut Vec::new()),
        (true, true)
    );
}

/// The answer recorded for later updates is the one the user gave: the
/// flag, a typed y or n (or Enter, the y/N prompt's stated default), the
/// menu's 1 (or Enter, its default), 2 or 3.
/// Not being asked (no terminal, unattended, end of input) or typing
/// anything else records nothing, so it never counts as a yes or a no.
#[test]
fn only_an_answer_the_user_gave_is_recorded() {
    let base = Options {
        source: "auto".into(),
        trust: "ask".into(),
        instructions: "auto".into(),
        non_interactive: false,
        checkout: checkout(),
    };
    let with = |trust: &str, instructions: &str, non_interactive: bool| Options {
        trust: trust.into(),
        instructions: instructions.into(),
        non_interactive,
        ..base.clone()
    };
    let cases: [(Options, bool, &[u8], Option<Consent>); 15] = [
        (with("yes", "auto", true), false, b"", Some(Consent::Yes)),
        (with("no", "auto", true), false, b"", Some(Consent::No)),
        (with("ask", "auto", true), true, b"1\n", None),
        (with("ask", "auto", false), false, b"1\n", None),
        (with("ask", "auto", false), true, b"", None),
        (with("ask", "auto", false), true, b"\n", Some(Consent::Yes)),
        (with("ask", "auto", false), true, b"1\n", Some(Consent::Yes)),
        (with("ask", "auto", false), true, b"2\n", Some(Consent::No)),
        (with("ask", "auto", false), true, b"3\n", Some(Consent::No)),
        (with("ask", "auto", false), true, b"maybe\n", None),
        (
            with("ask", "append", false),
            true,
            b"y\n",
            Some(Consent::Yes),
        ),
        (
            with("ask", "append", false),
            true,
            b"n\n",
            Some(Consent::No),
        ),
        (with("ask", "append", false), true, b"\n", Some(Consent::No)),
        (with("ask", "append", false), true, b"", None),
        (with("ask", "append", false), true, b"later\n", None),
    ];
    for (mut options, terminal, input, expected) in cases {
        let label = format!(
            "{} {} {} {:?}",
            options.trust,
            options.instructions,
            terminal,
            String::from_utf8_lossy(input)
        );
        let (_, _, answer) =
            consent_answer(&mut options, terminal, &mut &input[..], &mut Vec::new());
        assert_eq!(answer, expected, "{label}");
    }
}

/// Both prompts say what a yes lets later updates do, and what happens
/// without it, in the wording the maintainer chose (12 December 2026); the
/// menu stays inside 80 columns and its default stays option 1.
#[test]
fn the_consent_text_says_updates_approve_the_hooks_again() {
    for prompt in [HOOKS_PROMPT, MENU_PROMPT] {
        let flat = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("the hooks again for the release it installs"),
            "{flat}"
        );
        assert!(flat.contains("Codex asks after every update"), "{flat}");
        assert!(!flat.contains("--codex-hook-trust"), "{flat}");
    }
    assert!(HOOKS_PROMPT.ends_with("[y/N] "));
    assert!(
        MENU_PROMPT.lines().all(|line| line.len() < 80),
        "{MENU_PROMPT}"
    );
    assert_eq!(MENU_DEFAULT, "1");
}

#[test]
fn a_recorded_answer_is_what_later_updates_read() {
    use crate::setup::codex_hook_consent::{Recorded, read};
    let raw = std::env::temp_dir().join(format!(
        "pseudolife-answer-{}",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&raw).unwrap();
    assert_eq!(record_answer(&raw, Consent::Yes), None);
    assert!(matches!(read(&raw), Recorded::Answer(Consent::Yes)));
    assert_eq!(record_answer(&raw, Consent::No), None);
    assert!(matches!(read(&raw), Recorded::Answer(Consent::No)));
    let _ = fs::remove_dir_all(&raw);
}

#[test]
fn a_skip_is_noted_and_never_counts_as_an_answer_about_approval() {
    use crate::setup::codex_hook_consent::{Recorded, read, skipped};
    let raw =
        std::env::temp_dir().join(format!("pseudolife-skip-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&raw).unwrap();
    // A run that asked nobody records nothing.
    assert_eq!(record_choice(&raw, false, None), None);
    assert!(!skipped(&raw) && read(&raw) == Recorded::Absent);
    // `update` asks only where no answer is recorded, so a skip leaves none:
    // hooks approved some other way keep that question.
    for _ in 0..2 {
        assert_eq!(record_choice(&raw, true, None), None);
        assert!(skipped(&raw) && read(&raw) == Recorded::Absent);
    }
    // The note follows the latest run; an answer is recorded beside it.
    assert_eq!(record_choice(&raw, false, Some(Consent::Yes)), None);
    assert!(!skipped(&raw) && read(&raw) == Recorded::Answer(Consent::Yes));
    let _ = fs::remove_dir_all(&raw);
}

#[test]
fn options_need_a_checkout_and_known_choices() {
    let strings =
        |items: &[&str]| -> Vec<String> { items.iter().map(|s| (*s).to_owned()).collect() };
    assert!(
        parse(&strings(&["--source", "auto"]))
            .unwrap_err()
            .contains("--checkout")
    );
    assert!(parse(&strings(&["--checkout", "/r", "--source", "both"])).is_err());
    assert!(parse(&strings(&["--checkout", "/r", "--trust", "maybe"])).is_err());
    assert!(
        parse(&strings(&[
            "--checkout",
            "/r",
            "--non-interactive",
            "--non-interactive"
        ]))
        .is_err()
    );
    let parsed = parse(&strings(&[
        "--checkout",
        "/r",
        "--instructions",
        "append",
        "--non-interactive",
    ]))
    .unwrap()
    .unwrap();
    assert_eq!(
        (
            parsed.source.as_str(),
            parsed.trust.as_str(),
            parsed.instructions.as_str()
        ),
        ("auto", "ask", "append")
    );
}

#[test]
fn the_report_keeps_the_fields_the_installers_read_and_its_exit_code() {
    let report = Report {
        source: "plugin".into(),
        status: "unavailable".into(),
        instructions: "appended".into(),
        recovery: Some("why".into()),
        ..Report::default()
    };
    let json = report.json();
    for key in ["status", "source", "instructions", "recovery", "backups"] {
        assert!(json.get(key).is_some(), "{key}");
    }
    assert_eq!(report.exit(), 0, "appended instructions are a success");
    let pending = Report {
        status: "pending".into(),
        instructions: "skipped".into(),
        ..Report::default()
    };
    assert_eq!(pending.exit(), 1);
    assert_eq!(pending.json()["recovery"], Value::Null);
}

// -- the edge cases -----------------------------------------------------------------

#[tokio::test]
async fn unapproved_setup_preserves_hook_files_and_trust() {
    for source in ["auto", "manual", "plugin"] {
        for trust in ["no", "ask"] {
            let world = World::new();
            if source == "plugin" {
                let plugin = world.plugin();
                world.codex().hooks = plugin;
            }
            let report = world.run(source, trust, "auto").await;
            assert_eq!(
                report.status, "pending",
                "{source}/{trust}: {:?}",
                report.recovery
            );
            assert_eq!(report.instructions, "skipped");
            assert!(world.unchanged(), "{source}/{trust}");
            assert!(!world.home.join("pseudolife").exists(), "{source}/{trust}");
            assert!(report.backups.is_empty());
            assert!(
                read_only(&world.methods()),
                "{source}/{trust}: {:?}",
                world.methods()
            );
            assert!(
                report
                    .recovery
                    .as_deref()
                    .is_some_and(|r| r.contains("not installed") || r.contains("await")),
                "{source}/{trust}: {:?}",
                report.recovery
            );
            assert!(!report.recovery.unwrap().contains("python"));
        }
    }
}

#[tokio::test]
async fn explicitly_disabled_hooks_survive_approval_and_get_the_fallback() {
    for disabled in ["feature", "hook"] {
        let world = World::new();
        let mut plugin = world.plugin();
        if disabled == "hook" {
            plugin[0]["enabled"] = json!(false);
            let first_event = plugin[0]["eventName"].clone();
            assert!(
                optional_most(first_event.as_str().unwrap()).is_none(),
                "the first handler is a lifecycle one"
            );
        } else {
            world.codex().overlay = json!({"features": {"hooks": false}});
        }
        world.codex().hooks = plugin;
        let report = world.run("auto", "yes", "auto").await;
        assert_eq!(report.status, "unavailable", "{disabled}");
        assert!(
            report.recovery.as_deref().unwrap().contains("disabled"),
            "{disabled}: {:?}",
            report.recovery
        );
        assert_eq!(report.instructions, "appended");
        assert!(
            fs::read_to_string(world.home.join("AGENTS.md"))
                .unwrap()
                .contains("memory_search")
        );
        assert!(world.unchanged());
        assert!(read_only(&world.methods()));
    }
}

#[tokio::test]
async fn an_unexpected_plugin_is_not_trusted_or_replaced() {
    for problem in ["partial", "script-mismatch"] {
        let world = World::new();
        let mut plugin = world.plugin();
        if problem == "partial" {
            plugin.retain(|h| h["eventName"] != "sessionEnd");
        } else {
            fs::write(
                world.home.join("plugin/hooks/lifecycle.ps1"),
                "Write-Output 'custom user script'\n",
            )
            .unwrap();
        }
        world.codex().hooks = plugin;
        let report = world.run("auto", "yes", "auto").await;
        assert_eq!(report.status, "unavailable", "{problem}");
        assert_eq!(report.source, "plugin");
        assert_eq!(report.instructions, "appended");
        assert!(world.unchanged());
        assert!(!world.home.join("pseudolife/hooks").exists());
        assert!(
            world.codex().writes().is_empty(),
            "{problem}: nothing trusted"
        );
    }
}

#[tokio::test]
async fn an_approved_plugin_setup_trusts_every_listed_hook_and_verifies() {
    let dropped_sets: [&[&str]; 4] = [
        &[],
        &["stop"],
        &["subagentStart", "subagentStop"],
        &["stop", "subagentStart", "subagentStop", "preToolUse"],
    ];
    for dropped in dropped_sets {
        let world = World::new();
        let mut plugin = world.plugin();
        plugin.retain(|h| !dropped.contains(&h["eventName"].as_str().unwrap()));
        let keys: Vec<String> = plugin
            .iter()
            .map(|h| h["key"].as_str().unwrap().to_owned())
            .collect();
        world.codex().hooks = plugin;
        let report = world.run("auto", "yes", "auto").await;
        assert_eq!(report.status, "ready", "{dropped:?}: {:?}", report.recovery);
        assert_eq!(report.source, "plugin");
        assert_eq!(report.instructions, "covered-by-hooks");
        let writes = world
            .codex()
            .writes()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let mut written: Vec<String> = writes[0]["edits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["keyPath"].as_str().unwrap().to_owned())
            .collect();
        let mut expected: Vec<String> = keys
            .iter()
            .map(|k| crate::setup::codex::dotted(&["hooks", "state", k, "trusted_hash"]))
            .collect();
        written.sort();
        expected.sort();
        assert_eq!(written, expected, "{dropped:?}");
        // The mailbox tool is approved with consent, nothing else.
        assert_eq!(report.mailbox_approval.as_deref(), Some("set"));
        assert_eq!(
            world.codex().user["mcp_servers"]["pseudolife-memory"]["tools"]["memory_message"]["approval_mode"],
            "approve"
        );
        assert!(
            report
                .mailbox_approval_notice
                .unwrap()
                .contains("No other tool was approved")
        );
        // The check ran in an isolated runtime: other servers off.
        let opened = world.host.shared.opened.borrow();
        let (overrides, _) = opened.last().unwrap();
        assert_eq!(
            overrides["mcp_servers"]["pseudolife-memory"],
            json!({"enabled": false})
        );
        assert_eq!(
            overrides["model_providers.pseudolife_hook_fixture.base_url"],
            "http://127.0.0.1:1/v1"
        );
        // The prompt hook's cursor was removed after the check.
        assert!(!world.codex().turn_mark.clone().unwrap().exists());
    }
}

/// The installer pins Codex's PseudoLife marketplace to its own release
/// (#2290) first, in an app-server of its own with plugins off, so Codex's
/// startup auto-upgrade cannot race the refresh; a pinned host's rerun starts
/// no such app-server.
#[tokio::test]
async fn the_installer_pins_codexs_marketplace_first_in_its_own_process() {
    let world = World::new();
    world.codex().hooks = world.plugin();
    let source = "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git";
    let config = world.home.join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "\n[plugins.\"{PLUGIN_ID}\"]\nenabled = true\n\n[marketplaces.pseudolife-mcp]\nsource_type = \"git\"\nsource = \"{source}\"\n"
    ));
    fs::write(&config, &text).unwrap();
    {
        let mut codex = world.codex();
        codex.user["plugins"] = json!({(PLUGIN_ID): {"enabled": true}});
        codex.user["marketplaces"] =
            json!({"pseudolife-mcp": {"source_type": "git", "source": source}});
    }
    let target = format!("v{}", env!("CARGO_PKG_VERSION"));
    let plugins_off = |world: &World| {
        world
            .host
            .shared
            .opened
            .borrow()
            .iter()
            .filter(|(overrides, _)| *overrides == json!({"features.plugins": false}))
            .count()
    };

    let report = world.run("auto", "yes", "auto").await;
    let pin = report.marketplace.clone().unwrap();
    assert_eq!(pin["state"], "pinned", "{pin}");
    assert_eq!(pin["ref"], target.as_str());
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    assert_eq!(
        world.host.shared.opened.borrow()[0].0,
        json!({"features.plugins": false}),
        "the pin's app-server is the first Codex process"
    );
    assert_eq!(plugins_off(&world), 1);
    let methods = world.methods();
    let upgrade = methods
        .iter()
        .position(|m| m == "marketplace/upgrade")
        .unwrap();
    let listed = methods.iter().position(|m| m == "hooks/list").unwrap();
    assert!(upgrade < listed, "{methods:?}");
    assert_eq!(
        world.codex().user["marketplaces"]["pseudolife-mcp"]["ref"],
        target.as_str()
    );
    assert_eq!(report.json()["marketplace"]["state"], "pinned");

    // Codex wrote the ref into config.toml; the rerun reads it there and
    // starts no app-server for the pin.
    fs::write(
        &config,
        text.replace(
            &format!("source = \"{source}\"\n"),
            &format!("source = \"{source}\"\nref = \"{target}\"\n"),
        ),
    )
    .unwrap();
    let report = world.run("auto", "yes", "auto").await;
    assert_eq!(report.marketplace.unwrap()["state"], "current");
    assert_eq!(plugins_off(&world), 1);
}

/// From a checkout whose plugin folder is not the release's, the installer
/// leaves Codex's marketplace where it is and says why, since the hooks are
/// vetted against that checkout right after.
#[tokio::test]
async fn a_checkout_that_is_not_the_release_does_not_move_the_marketplace() {
    let world = World::new();
    world.codex().hooks = world.plugin();
    let source = "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git";
    let config = world.home.join("config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "\n[plugins.\"{PLUGIN_ID}\"]\nenabled = true\n\n[marketplaces.pseudolife-mcp]\nsource_type = \"git\"\nsource = \"{source}\"\n"
    ));
    fs::write(&config, &text).unwrap();
    *world.host.not_release.borrow_mut() =
        Some("this checkout's plugin folder differs from release v0.29.0".into());
    let report = world.run("auto", "yes", "auto").await;
    let pin = report.marketplace.clone().unwrap();
    assert_eq!(pin["state"], "left", "{pin}");
    let detail = pin["detail"].as_str().unwrap();
    assert!(detail.contains("differs from release"), "{detail}");
    assert!(detail.contains("git checkout v"), "{detail}");
    assert!(
        world
            .host
            .shared
            .opened
            .borrow()
            .iter()
            .all(|(overrides, _)| *overrides != json!({"features.plugins": false})),
        "no app-server is started for the pin"
    );
    assert!(!world.methods().iter().any(|m| m == "marketplace/upgrade"));
}

/// Codex 0.164.0 and later lists a plugin hook's hash as
/// `<declaration>/<bundle>` and runs it only while both are approved
/// (issue #1875): consent writes both, at exactly the hashes Codex reported.
#[tokio::test]
async fn an_approved_plugin_setup_on_a_content_bound_codex_writes_both_hashes() {
    let world = World::new();
    let plugin = world.plugin();
    let keys: Vec<String> = plugin
        .iter()
        .map(|h| h["key"].as_str().unwrap().to_owned())
        .collect();
    {
        let mut codex = world.codex();
        codex.hooks = plugin;
        codex.content_bound = true;
    }
    let report = world.run("auto", "yes", "auto").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    let bundle = crate::setup::codex_hook_trust::bundle_hash(&world.home.join("plugin")).unwrap();
    let writes = world
        .codex()
        .writes()
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
    let mut written: Vec<(String, Value)> = writes[0]["edits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["keyPath"].as_str().unwrap().to_owned(),
                e["value"].clone(),
            )
        })
        .collect();
    let mut expected: Vec<(String, Value)> = keys
        .iter()
        .flat_map(|k| {
            [
                (
                    crate::setup::codex::dotted(&["hooks", "state", k, "trusted_hash"]),
                    json!(format!("sha256:{}", "a".repeat(64))),
                ),
                (
                    crate::setup::codex::dotted(&["hooks", "state", k, "trusted_content_hash"]),
                    json!(bundle),
                ),
            ]
        })
        .collect();
    written.sort_by(|a, b| a.0.cmp(&b.0));
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(written, expected);
}

/// What the approval refuses: a bundle hash that is not the bundle on disk,
/// a content hash on a hook that is not a plugin's, and any hash form it
/// does not recognise. Each writes nothing.
#[tokio::test]
async fn a_plugin_approval_refuses_what_it_cannot_confirm() {
    let declaration = format!("sha256:{}", "a".repeat(64));
    let other = format!("sha256:{}", "b".repeat(64));
    type Change = Box<dyn Fn(&mut Value)>;
    let cases: [(&str, Change); 5] = [
        (
            "another bundle",
            Box::new(move |h: &mut Value| {
                h["currentHash"] = json!(format!("{declaration}/{other}"));
            }),
        ),
        (
            "a user hook with a bundle hash",
            Box::new(|h: &mut Value| {
                let hash = format!("sha256:{}/sha256:{}", "a".repeat(64), "b".repeat(64));
                h["currentHash"] = json!(hash);
                h["source"] = json!("user");
            }),
        ),
        (
            "three parts",
            Box::new(|h: &mut Value| {
                h["currentHash"] =
                    json!(format!("sha256:{0}/sha256:{0}/sha256:{0}", "a".repeat(64)));
            }),
        ),
        (
            "another algorithm",
            Box::new(|h: &mut Value| {
                h["currentHash"] = json!(format!("sha512:{}", "a".repeat(128)));
            }),
        ),
        (
            "upper-case hex",
            Box::new(|h: &mut Value| {
                h["currentHash"] = json!(format!("sha256:{}", "A".repeat(64)));
            }),
        ),
    ];
    for (name, change) in cases {
        let world = World::new();
        let mut plugin = world.plugin();
        for hook in plugin.iter_mut() {
            change(hook);
        }
        world.codex().hooks = plugin;
        let report = world.run("auto", "yes", "auto").await;
        assert_ne!(report.status, "ready", "{name}");
        assert!(
            world.codex().writes().iter().all(|w| w["edits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| !e["keyPath"].as_str().unwrap().contains("hooks.state"))),
            "{name}: nothing approved"
        );
        assert!(world.unchanged(), "{name}");
    }
}

#[tokio::test]
async fn a_disabled_optional_handler_does_not_block_setup() {
    for disabled in [
        &["stop"][..],
        &["subagentStart", "subagentStop"],
        &["preToolUse"],
    ] {
        let world = World::new();
        let mut plugin = world.plugin();
        let mut off = Vec::new();
        for hook in plugin.iter_mut() {
            if disabled.contains(&hook["eventName"].as_str().unwrap()) {
                hook["enabled"] = json!(false);
                off.push(hook["key"].as_str().unwrap().to_owned());
            }
        }
        let total = plugin.len();
        world.codex().hooks = plugin;
        let report = world.run("auto", "yes", "auto").await;
        assert_eq!(
            report.status, "ready",
            "{disabled:?}: {:?}",
            report.recovery
        );
        let writes = world
            .codex()
            .writes()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let edits = writes[0]["edits"].as_array().unwrap();
        assert_eq!(edits.len(), total - off.len());
        assert!(edits.iter().all(|e| {
            off.iter()
                .all(|k| !e["keyPath"].as_str().unwrap().contains(k.as_str()))
        }));
    }
}

#[tokio::test]
async fn an_optional_handler_listed_twice_or_too_many_handlers_are_refused() {
    let world = World::new();
    let mut plugin = world.plugin();
    let stop = plugin
        .iter()
        .find(|h| h["eventName"] == "stop")
        .unwrap()
        .clone();
    let mut twice = stop.clone();
    twice["key"] = json!("plugin-Stop-9-9");
    plugin.push(twice);
    world.codex().hooks = plugin;
    let report = world.run("auto", "yes", "auto").await;
    assert_eq!(report.status, "unavailable", "{:?}", report.recovery);
    assert!(world.codex().writes().is_empty());
}

#[tokio::test]
async fn plugin_commands_must_keep_their_manifest_roles() {
    let world = World::new();
    let mut plugin = world.plugin();
    let start = plugin
        .iter()
        .position(|h| h["eventName"] == "sessionStart")
        .unwrap();
    let prompt = plugin
        .iter()
        .position(|h| h["eventName"] == "userPromptSubmit")
        .unwrap();
    let (a, b) = (
        plugin[start]["command"].clone(),
        plugin[prompt]["command"].clone(),
    );
    plugin[start]["command"] = b;
    plugin[prompt]["command"] = a;
    world.codex().hooks = plugin;
    let report = world.run("auto", "yes", "auto").await;
    assert!(
        report.recovery.as_deref().unwrap().contains("differ"),
        "{:?}",
        report.recovery
    );
}

#[tokio::test]
async fn plugin_commands_may_name_either_platform_and_an_expanded_root() {
    for (field, expand) in [
        ("commandWindows", false),
        ("command", false),
        ("commandWindows", true),
        ("command", true),
    ] {
        let world = World::new();
        let mut plugin = world.plugin();
        let manifest: Value =
            serde_json::from_slice(&fs::read(world.home.join("plugin/hooks/hooks.json")).unwrap())
                .unwrap();
        let root = world.home.join("plugin").to_string_lossy().into_owned();
        for hook in plugin.iter_mut() {
            let key = hook["key"].as_str().unwrap().to_owned();
            let parts: Vec<&str> = key.rsplitn(3, '-').collect();
            let (h, g) = (
                parts[0].parse::<usize>().unwrap(),
                parts[1].parse::<usize>().unwrap(),
            );
            let event = parts[2].trim_start_matches("plugin-");
            let mut command = manifest["hooks"][event][g]["hooks"][h][field]
                .as_str()
                .unwrap()
                .to_owned();
            if expand {
                command = command
                    .replace("${CLAUDE_PLUGIN_ROOT}", &root)
                    .replace("$env:CLAUDE_PLUGIN_ROOT", &root);
            }
            hook["command"] = json!(command);
        }
        world.codex().hooks = plugin;
        let report = world.run("auto", "yes", "auto").await;
        assert_eq!(
            report.status, "ready",
            "{field}/{expand}: {:?}",
            report.recovery
        );
    }
}

#[tokio::test]
async fn manual_setup_installs_trusts_and_verifies_then_a_rerun_is_quiet() {
    let world = World::new();
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    assert_eq!(report.source, "manual");
    let root = hooks_root(&world.home);
    let current = fs::read_to_string(root.join(POINTER)).unwrap();
    assert!(is_bundle_name(current.trim()));
    let hooks: Value =
        serde_json::from_slice(&fs::read(world.home.join("hooks.json")).unwrap()).unwrap();
    // The user's own hook stays first; ours follow in role order.
    assert_eq!(
        hooks["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "echo user"
    );
    assert_eq!(hooks["hooks"]["SessionStart"].as_array().unwrap().len(), 4);
    let first_writes = world.codex().writes().len();
    assert!(first_writes >= 1);
    // A rerun: nothing to install, trust or approve; still ready.
    world.host.shared.turned.set(false);
    world.host.shared.closed_after_turn.set(false);
    let again = world.run("manual", "yes", "auto").await;
    assert_eq!(again.status, "ready", "{:?}", again.recovery);
    assert_eq!(
        world.codex().writes().len(),
        first_writes,
        "a rerun wrote config"
    );
    assert_eq!(again.mailbox_approval.as_deref(), Some("already"));
    assert!(again.backups.is_empty(), "{:?}", again.backups);
}

#[tokio::test]
async fn verification_counts_every_selected_hook_and_needs_the_prompt_cursor() {
    let world = World::new();
    world.healthy_turn(2, 2);
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "unavailable");
    assert!(
        report
            .recovery
            .as_deref()
            .unwrap()
            .contains("SessionStart did not return"),
        "{:?}",
        report.recovery
    );
    assert_eq!(
        report.instructions, "appended",
        "the fallback follows a failed check"
    );

    let world = World::new();
    world.codex().turn_mark = None;
    let report = world.run("manual", "yes", "auto").await;
    assert!(
        report
            .recovery
            .as_deref()
            .unwrap()
            .contains("UserPromptSubmit did not return"),
        "{:?}",
        report.recovery
    );
}

#[tokio::test]
async fn verification_expects_the_checkin_only_where_the_board_works_and_the_episode_closes() {
    let world = World::new();
    world.daemon(|d| d.checkin = true);
    world.healthy_turn(3, 2);
    world
        .codex()
        .turn_runs
        .iter_mut()
        .for_each(|r| r["entries"] = json!([{"text": "Session episode: e1"}]));
    let report = world.run("manual", "yes", "auto").await;
    assert!(
        report
            .recovery
            .as_deref()
            .unwrap()
            .contains("CoordinationStart"),
        "{:?}",
        report.recovery
    );

    let mut world = World::new();
    world.daemon(|d| d.checkin = true);
    world
        .host
        .env
        .insert("PSEUDOLIFE_AGENT_COORDINATION".into(), "0".into());
    world
        .codex()
        .turn_runs
        .iter_mut()
        .for_each(|r| r["entries"] = json!([{"text": "Session episode: e1"}]));
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(
        report.status, "ready",
        "an opt-out expects no check-in: {:?}",
        report.recovery
    );

    let world = World::new();
    world.daemon(|d| d.closes = false);
    let report = world.run("manual", "yes", "auto").await;
    assert!(
        report
            .recovery
            .as_deref()
            .unwrap()
            .contains("SessionEnd did not close"),
        "{:?}",
        report.recovery
    );

    let world = World::new();
    world.daemon(|d| d.healthy = false);
    let report = world.run("manual", "yes", "auto").await;
    assert!(
        report
            .recovery
            .as_deref()
            .unwrap()
            .contains("memory daemon is not ready"),
        "{:?}",
        report.recovery
    );
}

#[tokio::test]
async fn legacy_commands_migrate_exactly_and_lookalikes_stay() {
    let world = World::new();
    let legacy = legacy_commands(&checkout()).unwrap();
    let hooks = json!({"hooks": {
        "SessionStart": [{"hooks": [{"type": "command", "command": legacy[0]}]},
                         {"hooks": [{"type": "command", "command": format!("{} --extra", legacy[0])}]}],
        "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "pseudolife-mcp prompt-hook"}]}],
    }});
    fs::write(
        world.home.join("hooks.json"),
        serde_json::to_vec(&hooks).unwrap(),
    )
    .unwrap();
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    let written: Value =
        serde_json::from_slice(&fs::read(world.home.join("hooks.json")).unwrap()).unwrap();
    let commands: Vec<String> = written["hooks"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|g| g.as_array().unwrap().clone())
        .flat_map(|g| g["hooks"].as_array().unwrap().clone())
        .map(|h| h["command"].as_str().unwrap().to_owned())
        .collect();
    assert!(!commands.contains(&legacy[0]));
    assert!(!commands.contains(&"pseudolife-mcp prompt-hook".to_owned()));
    assert!(
        commands.contains(&format!("{} --extra", legacy[0])),
        "a lookalike stays"
    );
}

#[tokio::test]
async fn a_custom_platform_override_stops_migration_without_duplicates() {
    for custom in ["command", "commandWindows"] {
        let world = World::new();
        let legacy = legacy_commands(&checkout()).unwrap();
        let mut handler =
            json!({"type": "command", "command": legacy[0], "commandWindows": legacy[0]});
        handler[custom] = json!("custom user command");
        let hooks = json!({"hooks": {"SessionStart": [{"hooks": [handler]}]}});
        let bytes = serde_json::to_vec(&hooks).unwrap();
        fs::write(world.home.join("hooks.json"), &bytes).unwrap();
        let report = world.run("manual", "yes", "auto").await;
        assert_eq!(report.status, "unavailable", "{custom}");
        assert!(
            report
                .recovery
                .as_deref()
                .unwrap()
                .contains("custom platform command"),
            "{custom}: {:?}",
            report.recovery
        );
        assert_eq!(fs::read(world.home.join("hooks.json")).unwrap(), bytes);
    }
}

#[tokio::test]
async fn an_unknown_or_unversioned_config_api_does_not_write() {
    for layers in [
        json!([]),
        json!([{"name": {"type": "user", "file": "unused"}}]),
    ] {
        let world = World::new();
        world.codex().layers = Some(layers);
        let report = world.run("manual", "yes", "auto").await;
        assert_eq!(report.status, "unavailable", "{:?}", report.recovery);
        assert!(world.codex().writes().is_empty());
    }
}

#[tokio::test]
async fn skip_appends_only_on_request_and_never_twice() {
    let world = World::new();
    let report = world.run("skip", "no", "append").await;
    assert_eq!(
        (report.status.as_str(), report.instructions.as_str()),
        ("skipped", "appended")
    );
    assert_eq!(report.exit(), 0);
    let again = world.run("skip", "no", "append").await;
    assert_eq!(again.instructions, "present");
    let skipped = World::new().run("skip", "no", "auto").await;
    assert_eq!(skipped.instructions, "skipped");
    assert_eq!(skipped.exit(), 1);
    assert!(
        world.host.shared.opened.borrow().is_empty(),
        "skip never starts Codex"
    );
}

// -- the launcher, bundle and pointer ---------------------------------------------------

fn installed_world() -> World {
    let world = World::new();
    let legacy = legacy_commands(&checkout()).unwrap();
    manual::install(
        &world.home,
        &mut Report::default(),
        false,
        &checkout().join("plugin/hooks"),
        &legacy,
    )
    .unwrap();
    world
}

fn listed_manual(world: &World) -> Vec<Hook> {
    let listing = world.codex().call("hooks/list", json!({})).unwrap();
    listing["data"][0]["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Hook::parse)
        .filter(|h| manual::owned(h, &world.home))
        .collect()
}

#[test]
fn verification_refuses_a_changed_launcher_bundle_or_pointer() {
    for damage in ["launcher", "bundle", "pointer", "missing-bundle"] {
        let world = installed_world();
        let root = hooks_root(&world.home);
        let current = fs::read_to_string(root.join(POINTER))
            .unwrap()
            .trim()
            .to_owned();
        match damage {
            "launcher" => fs::write(root.join("run.sh"), "echo changed\n").unwrap(),
            "bundle" => fs::write(
                root.join(&current).join("session-start.sh"),
                "echo changed\n",
            )
            .unwrap(),
            "pointer" => fs::write(root.join(POINTER), "../../elsewhere\n").unwrap(),
            _ => fs::remove_dir_all(root.join(&current)).unwrap(),
        }
        let hooks = listed_manual(&world);
        let refs: Vec<&Hook> = hooks.iter().collect();
        assert_eq!(refs.len(), 6, "{damage}");
        assert!(manual::vet(&refs, &world.home, true).is_err(), "{damage}");
    }
}

#[test]
fn an_approved_setup_repairs_the_launcher_and_pointer() {
    for damage in ["launcher", "pointer", "missing-pointer"] {
        let world = installed_world();
        let root = hooks_root(&world.home);
        match damage {
            "launcher" => fs::write(root.join("run.ps1"), "# edited\n").unwrap(),
            "pointer" => fs::write(root.join(POINTER), "not-a-bundle\n").unwrap(),
            _ => fs::remove_file(root.join(POINTER)).unwrap(),
        }
        let hooks = listed_manual(&world);
        let refs: Vec<&Hook> = hooks.iter().collect();
        manual::vet(&refs, &world.home, false).unwrap_or_else(|e| panic!("{damage}: {e}"));
        let legacy = legacy_commands(&checkout()).unwrap();
        manual::install(
            &world.home,
            &mut Report::default(),
            false,
            &checkout().join("plugin/hooks"),
            &legacy,
        )
        .unwrap();
        manual::vet(&refs, &world.home, true).unwrap_or_else(|e| panic!("{damage}: {e}"));
    }
}

#[test]
fn an_old_bundle_the_checkout_matches_is_never_pruned() {
    let world = World::new();
    let files = bundle_bytes(&checkout().join("plugin/hooks"), &SCRIPTS).unwrap();
    let bundle = hooks_root(&world.home).join(bundle_digest(&files));
    fs::create_dir_all(&bundle).unwrap();
    for (name, data) in &files {
        fs::write(bundle.join(name), data).unwrap();
    }
    let old = manual_definitions(&bundle, true);
    let hooks = json!({"hooks": {
        "SessionStart": manual_roles("sessionStart").iter().map(|r| json!({"hooks": [old[*r]]})).collect::<Vec<_>>(),
        "UserPromptSubmit": manual_roles("userPromptSubmit").iter().map(|r| json!({"hooks": [old[*r]]})).collect::<Vec<_>>(),
        "SessionEnd": [{"hooks": [old["SessionEnd"]]}],
    }});
    fs::write(
        world.home.join("hooks.json"),
        serde_json::to_vec(&hooks).unwrap(),
    )
    .unwrap();
    let legacy = legacy_commands(&checkout()).unwrap();
    manual::install(
        &world.home,
        &mut Report::default(),
        false,
        &checkout().join("plugin/hooks"),
        &legacy,
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(hooks_root(&world.home).join(POINTER))
            .unwrap()
            .trim(),
        bundle.file_name().unwrap().to_string_lossy()
    );
    // It was not written by this call, so it is not a launcher bundle.
    assert!(
        fs::read_to_string(hooks_root(&world.home).join(LAUNCHED))
            .unwrap_or_default()
            .trim()
            .is_empty()
    );
}

#[test]
fn more_listed_handlers_than_the_plugin_ships_are_not_a_complete_set() {
    let world = World::new();
    let listed = world.plugin();
    let mut hooks: Vec<Hook> = listed.iter().filter_map(Hook::parse).collect();
    assert!(manual::complete_set(
        &hooks.iter().collect::<Vec<_>>(),
        "plugin"
    ));
    let mut extra = hooks
        .iter()
        .find(|h| h.event == "subagentStop")
        .unwrap()
        .clone();
    extra.key = "plugin-SubagentStop-9-0".into();
    extra.command = "pwsh -File other.ps1".into();
    hooks.push(extra);
    assert!(!manual::complete_set(
        &hooks.iter().collect::<Vec<_>>(),
        "plugin"
    ));
}

#[test]
fn a_replacement_refuses_a_file_changed_since_it_was_read() {
    let temp = Temp::new();
    let path = temp.0.join("hooks.json");
    fs::write(&path, b"{\"hooks\": {}}\n").unwrap();
    let snapshot = fs::read(&path).unwrap();
    // Another program adds a hook after setup read the file.
    fs::write(&path, b"{\"hooks\": {\"SessionStart\": []}}\n").unwrap();
    let result = manual::replace_snapshot(&path, Some(&snapshot), b"{\"ours\": true}\n");
    assert!(
        result.is_err(),
        "a stale snapshot must not overwrite a newer file"
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        b"{\"hooks\": {\"SessionStart\": []}}\n"
    );
}

#[test]
fn a_new_release_moves_the_bundle_and_leaves_the_approved_commands_alone() {
    // The every-release path: new scripts, the same commands, so Codex keeps
    // its approval; the superseded launcher bundle goes, a bundle from before
    // the launcher (which a running session's commands may name) stays.
    let world = World::new();
    let legacy = legacy_commands(&checkout()).unwrap();
    let root = hooks_root(&world.home);
    let older = world.home.parent().unwrap().join("older-scripts");
    copy_dir(&checkout().join("plugin/hooks"), &older);
    let end = older.join("session-end.sh");
    let mut bytes = fs::read(&end).unwrap();
    bytes.extend_from_slice(b"\n# an older release\n");
    fs::write(&end, bytes).unwrap();
    // A pre-launcher bundle and the commands that name it.
    let files = bundle_bytes(&older, &SCRIPTS).unwrap();
    let mut tweaked = files.clone();
    tweaked[0].1.extend_from_slice(b"\n# pre-launcher\n");
    let pre = root.join(bundle_digest(&tweaked));
    fs::create_dir_all(&pre).unwrap();
    for (name, data) in &tweaked {
        fs::write(pre.join(name), data).unwrap();
    }
    let old = manual_definitions(&pre, true);
    let hooks = json!({"hooks": {
        "SessionStart": manual_roles("sessionStart").iter().map(|r| json!({"hooks": [old[*r]]})).collect::<Vec<_>>(),
        "UserPromptSubmit": manual_roles("userPromptSubmit").iter().map(|r| json!({"hooks": [old[*r]]})).collect::<Vec<_>>(),
        "SessionEnd": [{"hooks": [old["SessionEnd"]]}],
    }});
    fs::write(
        world.home.join("hooks.json"),
        serde_json::to_vec(&hooks).unwrap(),
    )
    .unwrap();

    manual::install(&world.home, &mut Report::default(), false, &older, &legacy).unwrap();
    let first = fs::read_to_string(root.join(POINTER))
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(first, bundle_digest(&files));
    let approved = fs::read(world.home.join("hooks.json")).unwrap();

    manual::install(
        &world.home,
        &mut Report::default(),
        false,
        &checkout().join("plugin/hooks"),
        &legacy,
    )
    .unwrap();
    let second = fs::read_to_string(root.join(POINTER))
        .unwrap()
        .trim()
        .to_owned();
    assert_ne!(second, first, "the pointer moved to the new bundle");
    assert_eq!(
        second,
        bundle_digest(&bundle_bytes(&checkout().join("plugin/hooks"), &SCRIPTS).unwrap())
    );
    assert_eq!(
        fs::read(world.home.join("hooks.json")).unwrap(),
        approved,
        "approved commands unchanged"
    );
    assert!(
        !root.join(&first).exists(),
        "the superseded launcher bundle was pruned"
    );
    assert!(pre.is_dir(), "the pre-launcher bundle stays");
    assert_eq!(
        fs::read_to_string(root.join(LAUNCHED))
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        [second.as_str()]
    );
    let listed = listed_manual(&world);
    manual::vet(&listed.iter().collect::<Vec<_>>(), &world.home, true).unwrap();
}

/// Each reported backup is in the spelling `setup::codex::resolved_path`
/// gives it: the ordinary one, and the verbatim `\\?\` one only where
/// Windows needs it (an ordinary spelling of 260 UTF-16 units or more, or
/// one that does not resolve back to the same file), so a deep TEMP, or an
/// 8.3 alias that expands to one, is reported as the product resolves it.
fn assert_backups_in_resolved_spelling(backups: &[PathBuf]) {
    let pairs: Vec<_> = backups
        .iter()
        .map(|b| (b.clone(), crate::setup::codex::resolved_path(b).ok()))
        .collect();
    assert!(
        pairs
            .iter()
            .all(|(b, resolved)| resolved.as_ref() == Some(b)),
        "{pairs:?}"
    );
}

#[tokio::test]
async fn an_existing_instruction_file_is_backed_up_and_reported_in_its_resolved_spelling() {
    // The memory block is appended to an AGENTS.md that already exists, so
    // the displaced file's backup is reported, as the hooks' backups are.
    let world = World::new();
    fs::write(world.home.join("AGENTS.md"), "# Mine\n").unwrap();
    let report = world.run("manual", "yes", "append").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    assert_eq!(report.instructions, "appended");
    // The displaced AGENTS.md itself is among the reported backups (the
    // hooks file's backup sits in a folder of the same name, so match the
    // bytes, not the folder).
    assert!(
        report
            .backups
            .iter()
            .any(|b| fs::read(b).is_ok_and(|bytes| bytes == b"# Mine\n")),
        "{:?}",
        report.backups
    );
    assert_backups_in_resolved_spelling(&report.backups);
}

#[tokio::test]
async fn an_instruction_file_that_cannot_be_written_is_reported_not_silent() {
    // Hooks ready, the requested memory block refused: the step still
    // exits 0 (the hooks work), but the report and stderr say what failed.
    let world = World::new();
    fs::create_dir_all(world.home.join("AGENTS.md")).unwrap();
    let report = world.run("manual", "yes", "append").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    assert_eq!(report.instructions, "skipped");
    assert_eq!(report.exit(), 0);
    let json = report.json();
    let error = &json["instructions_error"];
    assert!(
        error["file"]
            .as_str()
            .is_some_and(|f| f.ends_with("AGENTS.md")),
        "{json}"
    );
    assert!(
        error["cause"].as_str().is_some_and(|c| !c.is_empty()),
        "{json}"
    );
    assert!(!report.backups.is_empty());
    assert_backups_in_resolved_spelling(&report.backups);
    let lines = stderr_lines(&report);
    assert!(
        lines.iter().any(|l| l.contains("AGENTS.md")
            && l.contains("not written")
            && l.contains("rerun the installer")),
        "{lines:?}"
    );
}

// -- issue #1903: the memory_message approval across install, update, rerun -----

const APPROVAL: &str = "approval_mode";

fn approval(user: &Value) -> &Value {
    &user["mcp_servers"]["pseudolife-memory"]["tools"]["memory_message"][APPROVAL]
}

/// The approvals among the config writes since `from`.
fn approval_writes(world: &World, from: usize) -> usize {
    world.codex().writes()[from..]
        .iter()
        .filter(|w| w.to_string().contains(APPROVAL))
        .count()
}

/// What `codex mcp add pseudolife-memory --env ... -- <shim>` leaves in the
/// user layer: both native installers run it after the hook step on a first
/// install (`install-native.sh` "client registrations", `install-native.ps1`
/// the same), and so did the Python installers of v0.23.1 and v0.24.0
/// (`ops/install.sh`, its first `codex mcp add` line). The token file is
/// Codex's own private copy, which their credential step wrote first.
fn register_as_codex_mcp_add(world: &World, command: &str) {
    let copy = crate::setup::codex::token_copy_path(&world.home);
    if !copy.exists() {
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        crate::board::state::atomic_create(&copy, b"fixture-installer-bearer\n").unwrap();
    }
    let token_file = copy.to_string_lossy().into_owned();
    let server = json!({
        "command": command, "args": [],
        "env": {
            "PSEUDOLIFE_WRITER_ID": "codex", "PSEUDOLIFE_MCP_NO_SPAWN": "1",
            "PSEUDOLIFE_MCP_DAEMON_URL": "http://10.0.0.5:8765",
            "PSEUDOLIFE_MCP_TOKEN_FILE": token_file,
        },
    });
    let mut codex = world.codex();
    codex.user["mcp_servers"] = json!({"pseudolife-memory": server});
    codex.version += 1;
}

fn without_registration(world: &World) {
    world
        .codex()
        .user
        .as_object_mut()
        .unwrap()
        .remove("mcp_servers");
}

/// A second session starts as a fresh Codex would.
fn new_session(world: &World) {
    world.host.shared.turned.set(false);
    world.host.shared.closed_after_turn.set(false);
}

/// The installers' first-install order: the hook step, then `codex mcp
/// add`, then `codex-runtime-defaults`, which gets `--approve-memory-message`
/// exactly when the hook step reported "after-registration".
async fn first_install(world: &World, trust: &str) -> (Report, Value, Option<String>) {
    let hooks = world.run("manual", trust, "auto").await;
    register_as_codex_mcp_add(world, "/opt/pseudolife-mcp");
    let approve = hooks.mailbox_approval.as_deref() == Some("after-registration");
    let launcher = world.host.codex(&world.home, &world.home).unwrap();
    let mut session = launcher.open(&json!({}), &[]).await.unwrap();
    let (registered, line) = crate::cli::installer::codex_config::registered_setup(
        &mut session,
        &world.home,
        &world.home,
        approve,
    )
    .await;
    (hooks, registered, line)
}

#[tokio::test]
async fn consent_before_the_server_is_registered_defers_the_approval_and_says_so() {
    let world = World::new();
    without_registration(&world);
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    // Not "unavailable": the installers register the server next and the
    // approval follows; nothing is written to a server that does not exist.
    assert_eq!(
        report.mailbox_approval.as_deref(),
        Some("after-registration")
    );
    assert_eq!(report.mailbox_approval_detail, None);
    assert_eq!(approval_writes(&world, 0), 0);
    assert!(approval(&world.codex().user).is_null());
    // The hook step says the approval follows the registration, not that it
    // failed; the step that applies it prints the outcome.
    let lines = stderr_lines(&report);
    assert!(
        lines.iter().any(|l| l
            == "Hooks ready; setup approves memory_message once Codex has registered the \
                pseudolife-memory server, later in this install. If this install does not \
                register it, rerun the installer once it can, interactively or with \
                --codex-hook-trust yes (install.ps1: -CodexHookTrust yes): that run \
                approves it.\n\
                See docs/guide/configuration.md (Experimental agent coordination)."),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("could not approve")),
        "{lines:?}"
    );
    // Without consent nothing is deferred.
    let world = World::new();
    without_registration(&world);
    let declined = world.run("manual", "no", "auto").await;
    assert_eq!(declined.mailbox_approval.as_deref(), Some("declined"));
}

/// What the installers' credential step (`installer codex-credentials`)
/// leaves on a first install, before any Codex registration exists: Codex's
/// private token copy and the managed connection the hooks read. The hook
/// step then runs with that copy and URL exported, as `install-native.sh`
/// and `install-native.ps1` export them.
fn credential_step_before_registration(world: &mut World, token_file: Option<&str>) {
    const URL: &str = "http://10.0.0.5:8765";
    let copy = crate::setup::codex::token_copy_path(&world.home);
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    crate::board::state::atomic_create(&copy, b"fixture-installer-bearer\n").unwrap();
    let copy = copy.to_string_lossy().into_owned();
    let recorded = token_file.unwrap_or(&copy);
    crate::board::state::atomic_create(
        &crate::setup::codex::connection_path(&world.home),
        &crate::setup::codex::connection_bytes(URL, recorded),
    )
    .unwrap();
    world
        .host
        .env
        .insert("PSEUDOLIFE_MCP_DAEMON_URL".into(), URL.into());
    if token_file.is_none() {
        world
            .host
            .env
            .insert("PSEUDOLIFE_MCP_TOKEN_FILE".into(), copy.clone());
    }
}

#[tokio::test]
async fn a_first_install_verifies_with_the_credential_the_hooks_use() {
    // Hosted acceptance run 46138068421 (v0.26.0, macOS): a paired
    // client-only install approved its hooks, the hooks answered with the
    // managed connection, and the check's own episode read went out with
    // no bearer, so the daemon refused it and the install exited 5.
    let mut world = World::new();
    without_registration(&world);
    credential_step_before_registration(&mut world, None);
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    assert_eq!(
        *world.host.connected.borrow(),
        Some((
            "http://10.0.0.5:8765".to_owned(),
            Some("fixture-installer-bearer".to_owned())
        )),
        "the check must read the daemon with the token the hooks send"
    );
    // The hooks still find that token through the managed connection: the
    // check does not hand them a token file of its own.
    let opened = world.host.shared.opened.borrow();
    let (_, environment) = opened.last().unwrap();
    assert!(
        environment.contains(&("PSEUDOLIFE_MCP_TOKEN_FILE".to_owned(), None)),
        "{environment:?}"
    );
}

#[tokio::test]
async fn a_first_install_on_a_tokenless_connection_checks_without_a_bearer() {
    // The near miss: a managed connection that records no token file is a
    // tokenless daemon, and the check sends no bearer, as the hooks do.
    let mut world = World::new();
    without_registration(&world);
    credential_step_before_registration(&mut world, Some(""));
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    assert_eq!(
        *world.host.connected.borrow(),
        Some(("http://10.0.0.5:8765".to_owned(), None))
    );
}

#[tokio::test]
async fn the_managed_bearer_goes_only_to_the_managed_daemon() {
    // Nothing exported: the check reads the managed connection's daemon,
    // as the hooks do, not the default loopback address.
    let mut world = World::new();
    without_registration(&world);
    credential_step_before_registration(&mut world, None);
    world.host.env.remove("PSEUDOLIFE_MCP_DAEMON_URL");
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    assert_eq!(
        *world.host.connected.borrow(),
        Some((
            "http://10.0.0.5:8765".to_owned(),
            Some("fixture-installer-bearer".to_owned())
        ))
    );
    // An exported URL naming another daemon is the mismatch the hooks
    // refuse: the check refuses it too, before any request carries the
    // bearer.
    let mut world = World::new();
    without_registration(&world);
    credential_step_before_registration(&mut world, None);
    world.host.env.insert(
        "PSEUDOLIFE_MCP_DAEMON_URL".into(),
        "http://10.0.0.6:8765".into(),
    );
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "unavailable");
    let recovery = report.recovery.unwrap_or_default();
    assert!(
        recovery.contains("http://10.0.0.6:8765") && recovery.contains("mismatch"),
        "{recovery}"
    );
    assert!(
        recovery.contains("-DaemonUrl") && recovery.contains("set it to http://10.0.0.5:8765"),
        "{recovery}"
    );
    assert_eq!(*world.host.connected.borrow(), None);
}

#[tokio::test]
async fn the_managed_bearer_goes_only_to_the_address_beside_its_file() {
    for (named, expected) in [
        ("http://10.0.0.5:8765", "ready"),
        ("http://10.0.0.6:8765", "unavailable"),
    ] {
        let mut world = World::new();
        without_registration(&world);
        credential_step_before_registration(&mut world, None);
        let managed = crate::setup::codex::connection_path(&world.home);
        let (_, file) = crate::setup::codex::read_connection(&managed)
            .unwrap()
            .unwrap();
        let beside = Path::new(&file).with_file_name(bank_store::ADDRESS_FILE);
        crate::setup::files::create_exclusive(&beside, format!("{named}\n").as_bytes()).unwrap();
        let report = world.run("manual", "yes", "auto").await;
        assert_eq!(report.status, expected, "{:?}", report.recovery);
        if expected == "unavailable" {
            assert_eq!(*world.host.connected.borrow(), None);
            let recovery = report.recovery.unwrap_or_default();
            assert!(
                recovery.contains("http://10.0.0.6:8765")
                    && recovery.contains("pseudolife-mcp connect http://10.0.0.5:8765"),
                "{recovery}"
            );
        }
    }
}

#[tokio::test]
async fn an_exported_url_that_differs_only_by_a_trailing_slash_agrees() {
    // The near miss of the mismatch refusal: the same daemon written with a
    // trailing slash is no mismatch, and the managed bearer goes to it.
    let mut world = World::new();
    without_registration(&world);
    credential_step_before_registration(&mut world, None);
    world.host.env.insert(
        "PSEUDOLIFE_MCP_DAEMON_URL".into(),
        "http://10.0.0.5:8765/".into(),
    );
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    let connected = world.host.connected.borrow().clone();
    let (url, token) = connected.expect("the check reads the daemon");
    assert_eq!(url.trim_end_matches('/'), "http://10.0.0.5:8765");
    assert_eq!(token.as_deref(), Some("fixture-installer-bearer"));
}

#[tokio::test]
async fn a_tokenless_managed_connection_names_the_daemon_whatever_is_exported() {
    // The hooks ignore an exported URL when the managed connection records
    // no token file, so the check reads the managed daemon, with no bearer,
    // instead of refusing a mismatch.
    let mut world = World::new();
    without_registration(&world);
    credential_step_before_registration(&mut world, Some(""));
    world.host.env.insert(
        "PSEUDOLIFE_MCP_DAEMON_URL".into(),
        "http://10.0.0.6:8765".into(),
    );
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    assert_eq!(
        *world.host.connected.borrow(),
        Some(("http://10.0.0.5:8765".to_owned(), None))
    );
}

#[tokio::test]
async fn a_managed_connection_without_a_url_lends_the_check_no_bearer() {
    // The hooks treat a managed connection that names no URL as a
    // connection error and use none of it, so its token file never goes to
    // the exported (or default) daemon.
    let mut world = World::new();
    without_registration(&world);
    credential_step_before_registration(&mut world, None);
    let copy = crate::setup::codex::token_copy_path(&world.home);
    let connection = crate::setup::codex::connection_path(&world.home);
    fs::remove_file(&connection).unwrap();
    crate::board::state::atomic_create(
        &connection,
        &crate::setup::codex::connection_bytes("", &copy.to_string_lossy()),
    )
    .unwrap();
    world.run("manual", "yes", "auto").await;
    assert_eq!(
        *world.host.connected.borrow(),
        Some(("http://10.0.0.5:8765".to_owned(), None)),
        "the managed token must not go to a daemon the connection does not name"
    );
}

#[tokio::test]
async fn a_registered_token_file_outranks_the_managed_connection() {
    // A rerun: the registration names the token file, and the check uses it.
    let mut world = World::new();
    register_as_codex_mcp_add(&world, "/opt/pseudolife-mcp");
    let other = world.home.join("pseudolife").join("other.token");
    crate::board::state::atomic_create(&other, b"fixture-other-bearer\n").unwrap();
    crate::board::state::atomic_create(
        &crate::setup::codex::connection_path(&world.home),
        &crate::setup::codex::connection_bytes("http://10.0.0.5:8765", &other.to_string_lossy()),
    )
    .unwrap();
    world.host.env.insert(
        "PSEUDOLIFE_MCP_DAEMON_URL".into(),
        "http://10.0.0.5:8765".into(),
    );
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.status, "ready", "{:?}", report.recovery);
    assert_eq!(
        world
            .host
            .connected
            .borrow()
            .as_ref()
            .map(|(_, t)| t.clone()),
        Some(Some("fixture-installer-bearer".to_owned()))
    );
}

#[tokio::test]
async fn a_server_another_layer_registers_is_not_deferred() {
    let world = World::new();
    without_registration(&world);
    world.codex().overlay =
        json!({"mcp_servers": {"pseudolife-memory": {"command": "/managed/pseudolife-mcp"}}});
    let report = world.run("manual", "yes", "auto").await;
    assert_eq!(report.mailbox_approval.as_deref(), Some("unavailable"));
    assert!(
        report
            .mailbox_approval_detail
            .as_deref()
            .is_some_and(|d| d.contains("no pseudolife-memory server")),
        "{:?}",
        report.mailbox_approval_detail
    );
}

#[tokio::test]
async fn a_fresh_consented_install_ends_approved_and_an_identical_rerun_changes_nothing() {
    let world = World::new();
    without_registration(&world);
    let (hooks, registered, line) = first_install(&world, "yes").await;
    assert_eq!(
        hooks.mailbox_approval.as_deref(),
        Some("after-registration")
    );
    assert_eq!(registered["status"], "ready");
    assert_eq!(registered["mailbox_approval"], "set");
    // The install's last approval line says what happened.
    let line = line.expect("the deferred approval's line");
    assert!(
        line.starts_with("Codex server registered; setup approved memory_message"),
        "{line}"
    );
    // The finished form: the server, its runtime defaults and the approval.
    let installed = world.codex().user.clone();
    assert_eq!(approval(&installed), "approve");
    assert_eq!(
        installed["mcp_servers"]["pseudolife-memory"]["required"],
        true
    );
    // The same command again: the registration exists, so the installers
    // keep it ("registration preserved", no runtime-defaults step) and only
    // the hook step runs. It must change nothing and say so.
    let writes = world.codex().writes().len();
    new_session(&world);
    let rerun = world.run("manual", "yes", "auto").await;
    assert_eq!(rerun.status, "ready", "{:?}", rerun.recovery);
    assert_eq!(rerun.mailbox_approval.as_deref(), Some("already"));
    assert_eq!(
        world.codex().writes().len(),
        writes,
        "the rerun wrote config"
    );
    assert_eq!(
        world.codex().user,
        installed,
        "the rerun changed the registration"
    );
    assert_eq!(approval(&world.codex().user), approval(&installed));
    assert!(rerun.backups.is_empty(), "{:?}", rerun.backups);
}

#[tokio::test]
async fn a_fresh_install_without_consent_approves_nothing_and_reruns_quietly() {
    let world = World::new();
    without_registration(&world);
    let (hooks, registered, line) = first_install(&world, "no").await;
    assert_eq!(hooks.mailbox_approval.as_deref(), Some("declined"));
    assert!(registered.get("mailbox_approval").is_none());
    assert_eq!(line, None);
    let installed = world.codex().user.clone();
    assert!(approval(&installed).is_null());
    new_session(&world);
    let rerun = world.run("manual", "no", "auto").await;
    assert_eq!(rerun.mailbox_approval.as_deref(), Some("declined"));
    assert_eq!(world.codex().user, installed);
}

/// The registration the Python installers of v0.23.1 and v0.24.0 leave,
/// client-only or local (they differ only in the daemon URL), after
/// `pseudolife-mcp update --clients-only` moved it to the native client:
/// their `codex mcp add` line (the credential file is Codex's own copy),
/// their runtime defaults (`ops/setup-codex-coordination.py`
/// `RUNTIME_DEFAULTS`), and no `memory_message` approval, because their
/// hook step also ran before the server was registered. The hand-off's
/// registration step (`runtime::registrations::migrate`) rewrites only
/// `command`, `args` and `cwd`; its hook step (`check_codex_hooks`) writes
/// no Codex configuration.
fn legacy_registration_after_the_handoff(world: &World) {
    register_as_codex_mcp_add(
        world,
        "/home/<user>/.local/share/pseudolife-mcp/bin/pseudolife-mcp",
    );
    let mut codex = world.codex();
    let server = codex.user["mcp_servers"]["pseudolife-memory"]
        .as_object_mut()
        .unwrap();
    server.insert("startup_timeout_sec".into(), json!(240.0));
    server.insert("tool_timeout_sec".into(), json!(240.0));
    server.insert("required".into(), json!(true));
    server.insert(
        "command".into(),
        json!("/home/<user>/.local/bin/pseudolife-mcp"),
    );
}

#[tokio::test]
async fn after_the_handoff_two_identical_installer_runs_converge_after_the_first() {
    let world = World::new();
    legacy_registration_after_the_handoff(&world);
    let handed_off = world.codex().user.clone();
    // Run 1, with consent: it completes the approval the older release
    // lost. That is its only registration change.
    let first = world.run("manual", "yes", "auto").await;
    assert_eq!(first.status, "ready", "{:?}", first.recovery);
    assert_eq!(first.mailbox_approval.as_deref(), Some("set"));
    let after_first = world.codex().user.clone();
    let mut expected = handed_off.clone();
    expected["mcp_servers"]["pseudolife-memory"]["tools"] =
        json!({"memory_message": {APPROVAL: "approve"}});
    assert_eq!(
        after_first["mcp_servers"], expected["mcp_servers"],
        "run 1 changed more than the lost approval"
    );
    // Run 2, the same inputs: byte-identical to run 1, and it says so.
    let writes = world.codex().writes().len();
    new_session(&world);
    let second = world.run("manual", "yes", "auto").await;
    assert_eq!(second.mailbox_approval.as_deref(), Some("already"));
    assert_eq!(world.codex().writes().len(), writes, "run 2 wrote config");
    assert_eq!(
        world.codex().user,
        after_first,
        "run 2 changed the registration"
    );
    assert_eq!(approval(&world.codex().user), "approve");
}

#[test]
fn an_installer_rerun_replaces_an_earlier_releases_launchers() {
    let world = installed_world();
    let root = hooks_root(&world.home);
    let definitions = fs::read(world.home.join("hooks.json")).unwrap();
    for (name, _) in LAUNCHERS {
        fs::write(
            root.join(name),
            crate::setup::codex_launchers::earlier_release(name),
        )
        .unwrap();
    }
    let hooks = listed_manual(&world);
    let refs: Vec<&Hook> = hooks.iter().collect();
    manual::vet(&refs, &world.home, true)
        .expect("an earlier release's launchers pass verification");
    let legacy = legacy_commands(&checkout()).unwrap();
    manual::install(
        &world.home,
        &mut Report::default(),
        false,
        &checkout().join("plugin/hooks"),
        &legacy,
    )
    .unwrap();
    for (name, bytes) in LAUNCHERS {
        assert_eq!(fs::read(root.join(name)).unwrap(), bytes, "{name}");
    }
    assert_eq!(
        fs::read(world.home.join("hooks.json")).unwrap(),
        definitions,
        "the approved commands stay byte for byte"
    );
}

/// A rerun of a Docker install passes `--non-interactive` to this step
/// (`ops/install-native.sh` and `.ps1` set it for every rerun of a Docker
/// install, and for any unattended or non-terminal run), so the
/// recovery for hooks that await approval must name the flag that approves
/// them, as the "not installed" recovery does, never an interactive rerun.
#[tokio::test]
async fn hooks_awaiting_approval_name_the_trust_flag() {
    for trust in ["no", "ask"] {
        let world = World::new();
        let plugin = world.plugin();
        world.codex().hooks = plugin;
        let report = world.run("plugin", trust, "auto").await;
        assert_eq!(report.status, "pending", "{trust}: {:?}", report.recovery);
        let recovery = report
            .recovery
            .expect("a pending report names its recovery");
        assert!(
            recovery.starts_with("PseudoLife hooks await approval."),
            "{trust}: the installers match this prefix: {recovery}"
        );
        assert!(
            recovery.contains("--codex-hook-trust yes") && recovery.contains("-CodexHookTrust yes"),
            "{trust}: {recovery}"
        );
        assert!(!recovery.contains("interactively"), "{trust}: {recovery}");
        // The flag also approves the memory_message tool; /hooks approves hooks only.
        assert!(
            recovery.contains("memory_message") && recovery.contains("/hooks"),
            "{trust}: {recovery}"
        );
        // And says what it allows.
        assert!(
            recovery.contains("outside Codex's sandbox") && recovery.contains("The user decides"),
            "{trust}: {recovery}"
        );
    }
}

/// The installers end a run with what still needs the user. A no is no such
/// thing, in the run that gave it and later while there are no hooks. Hooks
/// that are there and lost their approval are.
#[test]
fn hooks_that_the_user_declined_are_not_missing() {
    use crate::setup::codex_hook_consent::write;
    let world = World::new();
    let home = world.home.clone();
    const AWAIT: &str = "PseudoLife hooks await approval.";
    const DECLINED: &str = "PseudoLife hooks stay off in Codex, as the user chose";
    let report = |status: &str, recovery: &str| Report {
        status: status.into(),
        recovery: Some(recovery.into()),
        ..Report::default()
    };
    let said = |mut report: Report, answer| {
        as_chosen(&home, answer, &mut report);
        report.recovery.unwrap()
    };
    for recovery in [NOT_INSTALLED, AWAIT] {
        assert_eq!(said(report("pending", recovery), None), recovery);
    }
    write(&home, Consent::Yes).unwrap();
    for recovery in [NOT_INSTALLED, AWAIT] {
        assert_eq!(said(report("pending", recovery), None), recovery);
    }
    write(&home, Consent::No).unwrap();
    for recovery in [NOT_INSTALLED, AWAIT] {
        let no = Some(Consent::No);
        assert!(said(report("pending", recovery), no).starts_with(DECLINED));
        // A failure stays one.
        assert_eq!(said(report("unavailable", recovery), no), recovery);
    }
    assert!(said(report("pending", NOT_INSTALLED), None).starts_with(DECLINED));
    assert_eq!(said(report("pending", AWAIT), None), AWAIT);
    // Instructions that could not be written are still said.
    let mut unwritten = report("pending", NOT_INSTALLED);
    unwritten.instructions_error = Some((home.join("AGENTS.md"), "the cause".into()));
    assert!(said(unwritten, None).ends_with("could not be written: the cause"));
}

/// A git runner answering by subcommand: `(code, output)` for `rev-parse`
/// and for `diff`.
/// A git that answers `rev-parse` with fixed text and `diff --name-only`
/// as real git does: the listed paths, NUL-terminated and unquoted with
/// `-z`, else one per line with a non-ASCII name quoted, then the error
/// stream, which the runner appends after the output.
struct Git {
    rev_parse: (i32, &'static str),
    diff: (i32, &'static [&'static str], &'static str),
}
impl crate::cli::update::clients::Runner for Git {
    fn run(
        &self,
        _: &Path,
        args: &[&str],
        _: Option<&Path>,
        _: std::time::Duration,
        _: &[(&str, &str)],
    ) -> crate::cli::update::clients::Output {
        if args.contains(&"rev-parse") {
            let (code, text) = self.rev_parse;
            return crate::cli::update::clients::Output {
                code,
                bytes: text.as_bytes().to_vec(),
            };
        }
        assert!(args.contains(&"diff"), "{args:?}");
        let (code, paths, stderr) = self.diff;
        let nul = args.contains(&"-z");
        let mut bytes = Vec::new();
        for path in paths {
            if nul {
                bytes.extend(path.as_bytes());
                bytes.push(0);
            } else if path.is_ascii() {
                bytes.extend(path.as_bytes());
                bytes.push(b'\n');
            } else {
                let quoted: String = path
                    .bytes()
                    .map(|b| {
                        if b.is_ascii() {
                            char::from(b).to_string()
                        } else {
                            format!("\\{b:o}")
                        }
                    })
                    .collect();
                bytes.extend(format!("\"{quoted}\"\n").as_bytes());
            }
        }
        bytes.extend(stderr.as_bytes());
        crate::cli::update::clients::Output { code, bytes }
    }
}

/// The release gate names what happened: a difference only from git's own
/// list of files, a missing tag or repository from git's own message, a
/// timeout as a timeout, and a git that could not run (the runner's bare
/// exit 1) as that, never as a difference.
#[test]
fn the_release_gate_names_what_happened() {
    let gate = |rev_parse, diff| {
        release_checkout_with(
            &Git { rev_parse, diff },
            Path::new("/usr/bin/git"),
            Path::new("/src/checkout"),
            "0.29.0",
        )
    };
    let tagged = (0, "50c2062df0003f6754d44b73f6750c40881ab9f5\n");
    assert_eq!(gate(tagged, (0, &[], "")), Ok(()));
    let error = gate(
        tagged,
        (
            0,
            &["plugin/hooks/session-start.sh", "plugin/release.json"],
            "",
        ),
    )
    .unwrap_err();
    assert!(error.contains("differs from release v0.29.0"), "{error}");
    assert!(
        error.contains("plugin/hooks/session-start.sh and 1 more"),
        "{error}"
    );
    // A warning git prints on a diff that succeeded is not a changed file:
    // alone it leaves the checkout the release, and beside a real change
    // only the change is named.
    let warning =
        "warning: unable to access '/home/<user>/.config/git/attributes': Permission denied\n";
    assert_eq!(gate(tagged, (0, &[], warning)), Ok(()));
    let error = gate(tagged, (0, &["plugin/hooks/hooks.json"], warning)).unwrap_err();
    assert!(
        error.ends_with("differs from release v0.29.0 (plugin/hooks/hooks.json)"),
        "{error}"
    );
    // A name git would quote is named as it is.
    let error = gate(tagged, (0, &["plugin/hooks/caf\u{e9}.sh"], "")).unwrap_err();
    assert!(
        error.ends_with("differs from release v0.29.0 (plugin/hooks/caf\u{e9}.sh)"),
        "{error}"
    );
    let error = gate((128, "fatal: Needed a single revision\n"), (0, &[], "")).unwrap_err();
    assert!(error.contains("find release tag v0.29.0"), "{error}");
    assert!(error.contains("Needed a single revision"), "{error}");
    assert!(!error.contains("differs"), "{error}");
    let error = gate(
        (
            128,
            "fatal: detected dubious ownership in repository at '/src/checkout'\n",
        ),
        (0, &[], ""),
    )
    .unwrap_err();
    assert!(error.contains("dubious ownership"), "{error}");
    let error = gate(
        (
            128,
            "fatal: not a git repository (or any of the parent directories): .git\n",
        ),
        (0, &[], ""),
    )
    .unwrap_err();
    assert!(error.contains("not a git repository"), "{error}");
    assert!(!error.contains("differs"), "{error}");
    let error = gate((124, ""), (0, &[], "")).unwrap_err();
    assert!(error.contains("did not finish"), "{error}");
    let error = gate(tagged, (1, &[], "")).unwrap_err();
    assert!(error.contains("could not be run"), "{error}");
    assert!(!error.contains("differs"), "{error}");
}
