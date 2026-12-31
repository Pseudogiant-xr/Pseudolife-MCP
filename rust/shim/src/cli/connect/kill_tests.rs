//! The kill table of `connect`: a run that ends after any single write leaves
//! every app with an address and a login that work together, an open session
//! goes on, and a next run finishes. Every app of a home takes part, Codex
//! through a stand-in for its app-server that keeps `config.toml`, and so does
//! the scheduled update. That one and the Windows variables are files of that
//! home: no run here reaches the real ones.
use super::*;
use crate::bank_store;
use crate::setup::codex::{Rpc, SetupError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Codex's app-server, as far as `connect` uses it: the user's file and one
/// write of a server's variables.
pub(in crate::cli) struct FileCodex(PathBuf);

/// The variables that a layer above the user's sets.
const LAYER: &str = "layer.json";
/// The projects that the user trusts.
pub(super) const TRUSTED: &str = "projects.json";
/// The names that mark the top of a project, where the user sets some.
const MARKERS: &str = "markers.json";

/// The first line of a project's settings that Codex does not answer about.
const SILENT: &str = "# no answer\n";

/// A list of names as TOML, each a text or a table with its `name`.
fn inline(names: &Value) -> String {
    let names = names.as_array().into_iter().flatten();
    let names: Vec<String> = names
        .map(|name| match name.get("name") {
            Some(name) => format!("{{ name = {name} }}"),
            None => name.to_string(),
        })
        .collect();
    format!("[{}]", names.join(", "))
}

/// A Codex configuration whose server has these variables.
pub(super) fn config_toml(env: &Value, forwards: &Value) -> String {
    let lines: String = env
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, value)| format!("{name} = {value}\n"))
        .collect();
    format!(
        "model = \"x\"\n\n[mcp_servers.{SERVER}]\ncommand = \"pseudolife-mcp\"\nenv_vars = {}\n\n[mcp_servers.{SERVER}.env]\n{lines}",
        inline(forwards)
    )
}

impl FileCodex {
    fn read(&self) -> Result<(Value, String), SetupError> {
        let bytes = std::fs::read(self.0.join("config.toml"))
            .map_err(|_| SetupError("the stand-in cannot read config.toml"))?;
        let text = String::from_utf8_lossy(&bytes);
        let data: toml::Value =
            toml::from_str(&text).map_err(|_| SetupError("the stand-in cannot parse it"))?;
        let mut data = serde_json::to_value(data).unwrap();
        if let Ok(bytes) = std::fs::read(self.0.join(TRUSTED)) {
            data["projects"] = serde_json::from_slice(&bytes).unwrap();
        }
        if let Ok(bytes) = std::fs::read(self.0.join(MARKERS)) {
            data["project_root_markers"] = serde_json::from_slice(&bytes).unwrap();
        }
        let version = Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok((data, version))
    }
}

impl Rpc for FileCodex {
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, SetupError> {
        let (data, version) = self.read()?;
        let asked = Path::new(params["cwd"].as_str().unwrap_or_default());
        if std::fs::read_to_string(asked.join(".codex/config.toml"))
            .is_ok_and(|text| text.starts_with(SILENT))
        {
            return Err(SetupError("Codex did not answer in time."));
        }
        if method == "config/batchWrite" {
            let edits = params["edits"].as_array().unwrap();
            let staged = self.0.join("config.toml.new");
            let forwards = &data["mcp_servers"][SERVER]["env_vars"];
            std::fs::write(&staged, config_toml(&edits[0]["value"], forwards)).unwrap();
            std::fs::rename(staged, self.0.join("config.toml")).unwrap();
            crate::fault::point();
            return Ok(json!({"version": self.read()?.1}));
        }
        // What another layer of Codex's settings, where a test has one, sets.
        let mut effective = data.clone();
        if let Ok(bytes) = std::fs::read(self.0.join(LAYER)) {
            let layer: Value = serde_json::from_slice(&bytes).unwrap();
            for (key, value) in layer.as_object().unwrap() {
                effective["mcp_servers"][SERVER]["env"][key] = value.clone();
            }
        }
        // The settings of a trusted repository lie over the user's, from its top
        // down to the folder that is asked for.
        let mut own = Vec::new();
        let cwd = Path::new(params["cwd"].as_str().unwrap_or_default());
        let default = json!([".git"]);
        let markers = data.get("project_root_markers").unwrap_or(&default);
        let marks = |dir: &Path| {
            let mut names = markers.as_array().unwrap().iter();
            names.any(|name| dir.join(name.as_str().unwrap()).exists())
        };
        let top = cwd.ancestors().find(|dir| marks(dir));
        // The folder itself, the top of its project, or its repository.
        let trusted = |dir: &Path| {
            let main = super::starts::Starts::main_of(dir);
            [Some(dir), top, main.as_deref()]
                .into_iter()
                .flatten()
                .any(|dir| data["projects"][dir.to_str().unwrap()]["trust_level"] == "trusted")
        };
        for dir in cwd.ancestors() {
            let file = dir.join(".codex/config.toml");
            if trusted(cwd)
                && file != self.0.join("config.toml")
                && let Ok(text) = std::fs::read_to_string(file)
            {
                let text: toml::Value = toml::from_str(&text).unwrap();
                own.push(serde_json::to_value(text).unwrap());
            }
            if dir == top.unwrap_or(cwd) {
                break;
            }
        }
        for layer in own.iter().rev() {
            let layer = &layer["mcp_servers"][SERVER];
            for (key, value) in layer["env"].as_object().into_iter().flatten() {
                effective["mcp_servers"][SERVER]["env"][key] = value.clone();
            }
            if layer["env_vars"].is_array() {
                effective["mcp_servers"][SERVER]["env_vars"] = layer["env_vars"].clone();
            }
        }
        // Codex gives these in another order each time.
        let env = effective["mcp_servers"][SERVER]["env"].take();
        let mut entries: Vec<(String, Value)> = match env {
            Value::Object(env) => env.into_iter().collect(),
            _ => Vec::new(),
        };
        if !entries.is_empty() {
            let turn = usize::from(uuid::Uuid::new_v4().as_bytes()[0]) % entries.len();
            entries.rotate_left(turn);
        }
        effective["mcp_servers"][SERVER]["env"] = Value::Object(entries.into_iter().collect());
        let mut layers: Vec<Value> = own
            .into_iter()
            .map(|config| json!({"name": {"type": "project"}, "config": config}))
            .collect();
        layers.push(json!({
            "name": {"type": "user", "file": self.0.join("config.toml")},
            "version": version, "config": data}));
        Ok(json!({"config": effective, "layers": layers}))
    }
}

impl codex::Opener for codex::AppServer {
    type Client = FileCodex;
    async fn open(&self, home: &Path, _cwd: &Path) -> Result<FileCodex, SetupError> {
        Ok(FileCodex(home.to_owned()))
    }
}

// -- the Windows variables and the schedule ---------------------------------------

/// Both, as files in the folder of one test. Each write is one step.
pub(super) struct Kept(pub(super) PathBuf);

pub(super) const VARIABLES: &str = "windows.json";
pub(super) const SCHEDULE_FILE: &str = "schedule.json";
/// The Machine-scope variables, where a test has some.
pub(super) const MACHINE: &str = "machine.json";

impl Kept {
    fn read(&self, name: &str) -> Value {
        std::fs::read(self.0.join(name))
            .map_or(Value::Null, |data| serde_json::from_slice(&data).unwrap())
    }

    fn write(&self, name: &str, data: &Value) {
        let staged = self.0.join(format!("{name}.new"));
        std::fs::write(&staged, data.to_string()).unwrap();
        std::fs::rename(staged, self.0.join(name)).unwrap();
        crate::fault::point();
    }
}

impl user_env::Backend for Kept {
    fn user(&self, name: &str) -> Result<Option<user_env::Value>, String> {
        Ok(self.read(VARIABLES)[name]
            .as_str()
            .map(|text| user_env::Value {
                kind: "REG_SZ".into(),
                data: text.into(),
            }))
    }
    fn machine(&self, name: &str) -> Result<Option<user_env::Value>, String> {
        let text = std::fs::read(self.0.join(MACHINE)).unwrap_or(b"{}".to_vec());
        let data: Value = serde_json::from_slice(&text).unwrap();
        Ok(data[name].as_str().map(|text| user_env::Value {
            kind: "REG_SZ".into(),
            data: text.into(),
        }))
    }
}

impl schedule::Scheduler for Kept {
    fn found(&self) -> Vec<schedule::Found> {
        let data = self.read(SCHEDULE_FILE);
        let text = |key: &str| data[key].as_str().map(str::to_owned);
        if data.is_null() {
            return Vec::new();
        }
        vec![schedule::Found {
            client: data["client"] == true,
            place: "the scheduled task".into(),
            time: Some("03:07".into()),
            url: text(URL_KEY),
            token_file: text(FILE_KEY),
            unloaded: false,
            shaped: true,
            why: None,
            overridden: None,
            differs: None,
            encoded: false,
            mismatch: None,
            remove: "remove it".into(),
        }]
    }
    fn load(&self) -> bool {
        false
    }
    fn reread(&self, _client: bool) -> Result<Option<schedule::Found>, String> {
        Ok(self.found().pop())
    }
    fn preflight(&self, _client: bool, _url: &str) -> Result<(), schedule::Refusal> {
        Ok(())
    }
    fn recreate(
        &self,
        client: bool,
        _when: &str,
        url: &str,
        token_file: Option<&str>,
        check: &dyn Fn() -> Result<(), String>,
    ) -> Result<(), schedule::Stop> {
        check().map_err(schedule::Stop::Changed)?;
        if self.read(SCHEDULE_FILE)["refuses"] == true {
            return Err(schedule::Stop::Failed("access is denied".into()));
        }
        self.write(
            SCHEDULE_FILE,
            &json!({"client": client, URL_KEY: url, FILE_KEY: token_file}),
        );
        Ok(())
    }
    fn cancelled(&self) -> bool {
        false
    }
}

// -- the banks ------------------------------------------------------------------

/// What a board says that does not let a login in. An empty one is of a bank
/// that gives no reason.
const NOT_LET_IN: [&str; 7] = [
    "off; reason=principal_not_allowed",
    "off; reason=disabled",
    "off; reason=coordination_requires_postgres",
    "off; reason=principals_unavailable",
    "",
    NO_ANSWER,
    READ_ONLY,
];
const NO_ANSWER: &str = "no answer";
/// The board says "on", and the bank takes nothing that is written.
const READ_ONLY: &str = "read-only";

#[derive(Default)]
pub(super) struct Shown {
    /// Runs once at the board check, the last request before the writes.
    before_the_writes: Option<Box<dyn FnOnce() + Send>>,
    /// Runs once when `/health` is asked for.
    at_health: Option<Box<dyn FnOnce() + Send>>,
    /// Runs once when a login is refused.
    at_refusal: Option<Box<dyn FnOnce() + Send>>,
    pub(super) tokens: BTreeSet<String>,
    pub(super) seen: BTreeSet<String>,
    /// A code works once.
    pub(super) code: bool,
    /// It asks for no login.
    pub(super) open: bool,
    /// The logins that its board lets in, where not all, and what it says to
    /// the others.
    board: Option<(BTreeSet<String>, &'static str)>,
    pub(super) paired: Option<String>,
    closed: bool,
}

pub(super) struct Bank {
    pub(super) url: String,
    pub(super) shown: Arc<Mutex<Shown>>,
}

pub(super) fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

// Each parallel row starts its own banks and children on the same thread.
// Record only phases and ephemeral peer ports, never request data.
type Events = Arc<Mutex<Vec<(Instant, u16, &'static str)>>>;
thread_local! {
    static EVENTS: Events = Events::default();
}

fn serve(
    stream: std::net::TcpStream,
    id: &str,
    shown: &Mutex<Shown>,
    note: impl Fn(&'static str),
) -> std::io::Result<()> {
    let mut stream = stream;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
    let (mut length, mut token) = (0, String::new());
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim_end().is_empty() {
            break;
        }
        if let Some((name, value)) = header.trim_end().split_once(':') {
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().unwrap_or(0),
                "authorization" => {
                    token = value.trim().trim_start_matches("Bearer ").to_owned();
                }
                _ => {}
            }
        }
    }
    let mut body = vec![0; length];
    std::io::Read::read_exact(&mut reader, &mut body)?;
    let asks_the_board = path.starts_with("/api/hook/coordination-start");
    note(match path.as_str() {
        "/health" => "health read",
        "/api/pair" => "pair read",
        _ if asks_the_board => "board read",
        _ => "other request read",
    });
    let (status, body, board) = {
        let mut bank = shown.lock().unwrap();
        let board = match &bank.board {
            Some((known, says)) if !known.contains(&token) => *says,
            _ => "on",
        };
        let read_only = matches!(bank.board, Some((_, READ_ONLY)));
        let board = if board == READ_ONLY { "on" } else { board };
        if !token.is_empty() {
            bank.seen.insert(token.clone());
        }
        let allowed = bank.open
            || bank.tokens.contains(&token)
            || bank.paired.as_ref() == Some(&hash(&token));
        if allowed
            && asks_the_board
            && let Some(hook) = bank.before_the_writes.take()
        {
            hook();
        }
        if path == "/health"
            && let Some(hook) = bank.at_health.take()
        {
            hook();
        }
        if !allowed
            && !token.is_empty()
            && let Some(hook) = bank.at_refusal.take()
        {
            hook();
        }
        let (status, body) = match path.as_str() {
            "/health" => (
                200,
                json!({"status": "ok", "auth": !bank.open, "version": "0", "bank": id,
                       "read_only": read_only}),
            ),
            "/api/pair" if bank.code => {
                let sent: Value = serde_json::from_slice(&body).unwrap_or_default();
                bank.code = false;
                bank.paired = sent["token_sha256"].as_str().map(str::to_owned);
                (
                    200,
                    json!({"principal": "laptop", "tier": "writer", "bank": "b"}),
                )
            }
            "/api/pair" => (400, json!({"error": "refused"})),
            _ if asks_the_board && board == NO_ANSWER => (503, json!({})),
            _ if allowed => (200, json!({"episodes": []})),
            _ => (401, json!({"error": "unauthorized"})),
        };
        (status, body, board)
    };
    let (body, board) = match board {
        "" if asks_the_board => (String::new(), String::new()),
        board => (body.to_string(), format!("x-pl-board: {board}\r\n")),
    };
    write!(
        stream,
        "HTTP/1.1 {status} X\r\n{board}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )?;
    note("answered");
    Ok(())
}

pub(super) fn bank(id: &'static str, tokens: &[&str]) -> Bank {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let shown = Arc::new(Mutex::new(Shown {
        tokens: tokens.iter().map(|token| (*token).to_owned()).collect(),
        code: true,
        ..Shown::default()
    }));
    let state = Arc::clone(&shown);
    let events = EVENTS.with(Arc::clone);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if state.lock().is_ok_and(|bank| bank.closed) {
                break;
            }
            let state = Arc::clone(&state);
            let events = events.clone();
            let port = stream.peer_addr().map_or(0, |peer| peer.port());
            let note = move |phase: &'static str| {
                events.lock().unwrap().push((Instant::now(), port, phase))
            };
            note("accepted");
            std::thread::spawn(move || {
                let _ = serve(stream, id, &state, &note);
                note("closed");
            });
        }
    });
    Bank { url, shown }
}

/// A test process has only so many files open.
impl Drop for Bank {
    fn drop(&mut self) {
        if let Ok(mut shown) = self.shown.lock() {
            shown.closed = true;
        }
        let _ = std::net::TcpStream::connect(self.url.trim_start_matches("http://"));
    }
}

impl Bank {
    fn accepts(&self, token: &str) -> bool {
        let bank = self.shown.lock().unwrap();
        bank.tokens.contains(token) || bank.paired.as_ref() == Some(&hash(token))
    }
}

// -- the home -------------------------------------------------------------------

/// The login of the scheduled update, and of the Windows variables.
const UPDATE: &str = "t-update";
const APPS: [(&str, &str); 5] = [
    ("claude-code", "t-claude"),
    ("codex", "t-codex"),
    ("claude-desktop", "t-desktop"),
    ("gemini", "t-gemini"),
    ("antigravity", "t-antigravity"),
];

struct Home(PathBuf, String);
pub(super) fn desktop(home: &Path) -> PathBuf {
    home.join(if cfg!(windows) {
        "AppData/Roaming/Claude/claude_desktop_config.json"
    } else if cfg!(target_os = "macos") {
        "Library/Application Support/Claude/claude_desktop_config.json"
    } else {
        ".config/Claude/claude_desktop_config.json"
    })
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Home {
    /// A fixture label for timeout reports. Never derive it from child arguments.
    fn row(mut self, label: String) -> Self {
        self.1 = label;
        self
    }

    /// Every app at `url` with its own login, and what belongs to none of them.
    fn at(url: &str) -> Self {
        let temp = crate::setup::codex::resolved_path(&std::env::temp_dir()).unwrap();
        let home = Self(
            temp.join(format!("connect-kill-{}", uuid::Uuid::new_v4())),
            String::new(),
        );
        crate::board::state::private_dir(&home.0).unwrap();
        crate::board::state::private_dir(&home.0.join(".pseudolife-mcp")).unwrap();
        let file = |app: &str, token: &str| {
            let path = home.0.join(".pseudolife-mcp").join(format!("{app}.token"));
            crate::board::state::atomic_create(&path, token.as_bytes()).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let save = |path: PathBuf, data: Value| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
        };
        for (app, token) in APPS {
            let env = json!({URL_KEY: url, FILE_KEY: file(app, token)});
            let server = json!({"command": "pseudolife-mcp", "env": env});
            let servers = |name: &str| json!({"n": 1, "mcpServers": {name: server}});
            match app {
                "claude-code" => {
                    save(home.0.join(".claude.json"), servers(SERVER));
                    save(home.0.join(".claude/settings.json"), json!({"env": env}));
                }
                "codex" => {
                    std::fs::create_dir_all(home.0.join(".codex")).unwrap();
                    std::fs::write(
                        home.0.join(".codex/config.toml"),
                        config_toml(&env, &json!([])),
                    )
                    .unwrap();
                    let connection = crate::setup::codex::connection_path(&home.0.join(".codex"));
                    crate::board::state::private_dir(connection.parent().unwrap()).unwrap();
                    crate::board::state::atomic_create(
                        &connection,
                        &crate::setup::codex::connection_bytes(
                            url,
                            env[FILE_KEY].as_str().unwrap(),
                        ),
                    )
                    .unwrap();
                }
                "claude-desktop" => save(desktop(&home.0), servers(DESKTOP_SERVER)),
                "gemini" => save(home.0.join(".gemini/settings.json"), servers(SERVER)),
                _ => save(
                    home.0.join(".gemini/config/mcp_config.json"),
                    servers(SERVER),
                ),
            }
        }
        let shared = json!({URL_KEY: url, FILE_KEY: file("update", UPDATE)});
        save(home.0.join(VARIABLES), shared.clone());
        save(home.0.join(SCHEDULE_FILE), shared);
        home
    }

    /// Set or take out variables of Gemini CLI's entry.
    fn gemini(&self, env: Value) {
        let path = self.0.join(".gemini/settings.json");
        let mut data: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        data["mcpServers"][SERVER]["env"] = env;
        std::fs::write(path, data.to_string()).unwrap();
    }

    /// Give one place of [`Self::pairs`] these variables.
    fn set(&self, place: &str, env: &Value) {
        let (file, at) = match place {
            "gemini" => return self.gemini(env.clone()),
            "codex" => {
                let text = config_toml(env, &json!([]));
                return std::fs::write(self.0.join(".codex/config.toml"), text).unwrap();
            }
            "the schedule" => {
                return std::fs::write(self.0.join(SCHEDULE_FILE), env.to_string()).unwrap();
            }
            "claude-code" => (".claude.json", "/mcpServers/pseudolife-memory/env"),
            "claude-code's hooks" => (".claude/settings.json", "/env"),
            _ => panic!("{place}"),
        };
        let file = self.0.join(file);
        let mut data: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        *data.pointer_mut(at).unwrap() = env.clone();
        std::fs::write(file, data.to_string()).unwrap();
    }

    fn pair_of(&self, wanted: &str) -> (String, String) {
        let found = self
            .pairs()
            .into_iter()
            .find(|(place, ..)| *place == wanted);
        found.map(|(_, url, file)| (url, file)).unwrap()
    }

    /// Every place with the address and the token file it names.
    fn pairs(&self) -> Vec<(&'static str, String, String)> {
        let env = |data: &Value| {
            let text = |key: &str| data[key].as_str().unwrap_or("").to_owned();
            (text(URL_KEY), text(FILE_KEY))
        };
        let read = |path: PathBuf| -> Value {
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
        };
        let codex: toml::Value =
            toml::from_str(&std::fs::read_to_string(self.0.join(".codex/config.toml")).unwrap())
                .unwrap();
        let codex = serde_json::to_value(codex).unwrap();
        let (url, file) = crate::setup::codex::read_connection(
            &crate::setup::codex::connection_path(&self.0.join(".codex")),
        )
        .unwrap()
        .unwrap();
        let mut found = vec![("codex's hooks", url, file)];
        for (place, (url, file)) in [
            ("the schedule", env(&read(self.0.join(SCHEDULE_FILE)))),
            (
                "claude-code",
                env(&read(self.0.join(".claude.json"))["mcpServers"][SERVER]["env"]),
            ),
            (
                "claude-code's hooks",
                env(&read(self.0.join(".claude/settings.json"))["env"]),
            ),
            ("codex", env(&codex["mcp_servers"][SERVER]["env"])),
            (
                "claude-desktop",
                env(&read(desktop(&self.0))["mcpServers"][DESKTOP_SERVER]["env"]),
            ),
            (
                "gemini",
                env(&read(self.0.join(".gemini/settings.json"))["mcpServers"][SERVER]["env"]),
            ),
            (
                "antigravity",
                env(
                    &read(self.0.join(".gemini/config/mcp_config.json"))["mcpServers"][SERVER]["env"],
                ),
            ),
        ] {
            found.push((place, url, file));
        }
        found
    }
}

const ARGUMENTS: &str = "PSEUDOLIFE_UNIT_TEST_CONNECT";
/// A file that somebody writes at the handshake, and its text: every bank gets
/// that one, also where no board is asked.
const AT_HANDSHAKE: &str = "at-handshake.json";
/// One that somebody writes as soon as `seen` in it names `text_there`: between
/// two writes of the run, or as many steps later as `skip` says.
const BETWEEN: &str = "between.json";
/// How a run ends that goes on for too long.
const TOO_LONG: i32 = 98;

/// Not a test of its own: one run in a process that the table below stops.
#[test]
fn a_connect_that_the_kill_table_stops() {
    let Ok(arguments) = std::env::var(ARGUMENTS) else {
        return;
    };
    let values: Vec<OsString> = arguments.split('\n').map(OsString::from).collect();
    let args = args::parse(&values).unwrap_or_else(|why| panic!("{why}"));
    let kept = || Rc::new(Kept(std::env::current_dir().unwrap()));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    if let Ok(later) = std::fs::read(AT_HANDSHAKE) {
        let later: Value = serde_json::from_slice(&later).unwrap();
        net::AT_HANDSHAKE.set(Some(Box::new(move || {
            let of = |key: &str| later[key].as_str().unwrap().to_owned();
            std::fs::write(of("file"), of("text")).unwrap();
        })));
    }
    let between = std::fs::read(BETWEEN)
        .ok()
        .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap());
    let skip = Cell::new(
        between
            .as_ref()
            .and_then(|later| later["skip"].as_u64())
            .unwrap_or(0),
    );
    let started = Instant::now();
    let last = Arc::new(Mutex::new((0_u32, Duration::ZERO)));
    let writes = last.clone();
    crate::fault::watch(Some(Box::new(move || {
        {
            let mut point = writes.lock().unwrap();
            *point = (point.0 + 1, started.elapsed());
        }
        if let Some(later) = &between {
            let of = |key: &str| later[key].as_str().unwrap();
            let there = std::fs::read_to_string(of("seen"));
            let there = there.is_ok_and(|text| text.contains(of("text_there")));
            let file = Path::new(of("file"));
            if there && skip.get() > 0 {
                skip.set(skip.get() - 1);
            } else if there && !file.exists() {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, of("text")).unwrap();
            }
        }
    })));
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(60));
        let point = last.try_lock().ok().map(|point| *point);
        let _ = writeln!(
            std::io::stderr(),
            "\nconnect watchdog after {:?}, last write (number, elapsed) {point:?}",
            started.elapsed()
        );
        std::process::exit(TOO_LONG);
    });
    // The runtime has this one thread, so the stand-ins hold for all of it.
    let code = user_env::with_backend(kept(), || {
        schedule::with_backend(kept(), || runtime.block_on(connect(args)))
    });
    std::process::exit(code.unwrap_or_else(|why| panic!("{why}")).into());
}

#[track_caller]
fn run_apart(home: &Home, stop: Option<u32>, arguments: &[&str]) -> i32 {
    run(home, stop, arguments, "start").0
}

/// `connect` with `--json` as well, and its report.
#[track_caller]
fn report(home: &Home, arguments: &[&str]) -> (i32, Value) {
    let (code, text) = run(home, None, &[arguments, &["--json"]].concat(), "report");
    let start = text
        .find("{\n")
        .unwrap_or_else(|| panic!("no report in {text}"));
    let report = serde_json::Deserializer::from_str(&text[start..])
        .into_iter()
        .next()
        .unwrap()
        .unwrap();
    (code, report)
}

/// The command a report names, word for word, as arguments of `connect`.
fn command_of(report: &Value) -> Vec<String> {
    let command = report["command"]
        .as_str()
        .unwrap_or_else(|| panic!("{report}"));
    command
        .strip_prefix("pseudolife-mcp connect ")
        .unwrap()
        .split_whitespace()
        .map(|word| word.trim_matches(['"', '\'']).to_owned())
        .collect()
}

/// `connect` in a process of its own, with every home folder inside `home`.
#[track_caller]
fn run(home: &Home, stop: Option<u32>, arguments: &[&str], phase: &str) -> (i32, String) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            "cli::connect::kill_tests::a_connect_that_the_kill_table_stops",
        ])
        .env(ARGUMENTS, arguments.join("\n"))
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("APPDATA", home.0.join("AppData/Roaming"))
        .env("LOCALAPPDATA", home.0.join("AppData/Local"))
        .env("XDG_CONFIG_HOME", home.0.join(".config"))
        .env("XDG_DATA_HOME", home.0.join(".local/share"))
        .env("CODEX_HOME", home.0.join(".codex"))
        .current_dir(&home.0)
        .stdin(std::process::Stdio::null());
    for name in [
        "CLAUDE_CONFIG_DIR",
        URL_KEY,
        FILE_KEY,
        TOKEN_KEY,
        crate::fault::STOP_AT,
    ] {
        child.env_remove(name);
    }
    if let Some(stop) = stop {
        child.env(crate::fault::STOP_AT, stop.to_string());
    }
    let events = EVENTS.with(Arc::clone);
    events.lock().unwrap().clear();
    let label = format!(
        "{} {phase} at line {}, stop {stop:?}",
        home.1,
        std::panic::Location::caller().line()
    );
    // Write directly to nextest before each launch in the long tables. If
    // the whole machine pauses, even the sampler below may never run again.
    if !home.1.is_empty() {
        let _ = writeln!(std::io::stderr(), "connect starting {label}");
    }
    let start = Instant::now();
    // A late watchdog alone cannot tell us whether the parent stalled too.
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let sampler = std::thread::spawn(move || {
        let mut previous = start;
        let mut reported = start;
        let mut longest = (Duration::ZERO, Duration::ZERO);
        loop {
            let result = finished.recv_timeout(Duration::from_secs(1));
            let now = Instant::now();
            longest = longest.max((now.duration_since(previous), previous.duration_since(start)));
            let done = result != Err(std::sync::mpsc::RecvTimeoutError::Timeout);
            if done || now.duration_since(reported) >= Duration::from_secs(10) {
                let recent = events
                    .lock()
                    .unwrap()
                    .iter()
                    .rev()
                    .take(12)
                    .map(|(at, port, phase)| (at.saturating_duration_since(start), *port, *phase))
                    .collect::<Vec<_>>();
                let progress = format!(
                    "{label}, parent elapsed {:?}, longest sample gap {:?} at {:?}, bank events (newest first) {recent:?}",
                    start.elapsed(),
                    longest.0,
                    longest.1
                );
                if done {
                    return progress;
                }
                let _ = writeln!(std::io::stderr(), "connect waiting {progress}");
                reported = now;
            }
            previous = now;
        }
    });
    let output = child.output().unwrap();
    drop(done);
    let progress = sampler.join().unwrap();
    if output.status.code() == Some(TOO_LONG) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let watchdog = stderr
            .lines()
            .find(|line| line.starts_with("connect watchdog"))
            .unwrap_or("missing child watchdog report");
        panic!("{watchdog}, {progress}");
    }
    let text = [output.stdout, output.stderr].concat();
    let text = String::from_utf8_lossy(&text).replace("\r\n", "\n");
    (output.status.code().unwrap(), text)
}

/// Where the apps are when the run starts.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Start {
    /// The bank has a new address.
    Moved,
    /// They go to another bank, with a code.
    Elsewhere,
    /// They are there already, with logins that the bank does not know any
    /// more, and get a code.
    Refused,
}

/// One row of the table: `connect` to `new` ends after its write number
/// `stop`, and the runs after it. False when there is no such write any more.
fn stopped_at(stop: u32, start: Start) -> bool {
    let all: Vec<&str> = APPS
        .iter()
        .map(|(_, token)| *token)
        .chain([UPDATE])
        .collect();
    let with_a_code = start != Start::Moved;
    let old = bank("00112233445566aa", &all);
    let new = if with_a_code {
        bank("ffeeddccbbaa9988", &[])
    } else {
        bank("00112233445566aa", &all)
    };
    let home = Home::at(if start == Start::Refused {
        &new.url
    } else {
        &old.url
    })
    .row(format!("{start:?} write {stop}"));
    let before = home.pairs();
    let first: Vec<&str> = if with_a_code {
        vec![&new.url, "--yes", "--code", "ABCD-EFGH-JKMN"]
    } else {
        vec![&new.url, "--yes", "--leaving", &old.url]
    };
    let code = run_apart(&home, Some(stop), &first);
    if code == 0 {
        return false;
    }
    assert_eq!(code, crate::fault::STOPPED, "stop {stop}");
    let token = |file: &str| std::fs::read_to_string(file).unwrap_or_default();
    let works = |url: &str, file: &str| {
        bank_store::check(Path::new(file), url).is_ok()
            && if url == new.url {
                new.accepts(&token(file))
            } else {
                url == old.url && old.accepts(&token(file))
            }
    };
    if start != Start::Refused {
        for ((place, url, file), (_, old_url, old_file)) in home.pairs().iter().zip(&before) {
            // What a new session starts with, and what an open one goes on with.
            assert!(works(url, file), "stop {stop}, {place}: {url} {file}");
            assert!(works(old_url, old_file), "stop {stop}, {place}");
        }
    }
    // The next run finishes, without a question and without another code when
    // that one was spent. Where the apps were there before it, they are told
    // nothing about it, and it takes another code.
    let again = [new.url.as_str(), "--yes"];
    let spent = !new.shown.lock().unwrap().code;
    if start == Start::Refused {
        new.shown.lock().unwrap().code = true;
    }
    let next = if start == Start::Elsewhere && spent {
        &again[..]
    } else {
        &first
    };
    let (code, said) = run(&home, None, next, "recover");
    assert_eq!(code, 0, "stop {stop}: {said}");
    for (place, url, file) in home.pairs() {
        assert_eq!(url, new.url, "stop {stop}, {place}");
        assert!(works(&url, &file), "stop {stop}, {place}: {file}");
        assert!(
            Path::new(&file).starts_with(home.0.join(".pseudolife-mcp").join("banks")),
            "{file}"
        );
        assert!(!file.contains("pairing-"), "stop {stop}, {place}: {file}");
    }
    // Another bank never sees a login of this one.
    if start == Start::Elsewhere {
        let seen = new.shown.lock().unwrap().seen.clone();
        assert!(all.iter().all(|token| !seen.contains(*token)), "{seen:?}");
    }
    let tree = home.pairs();
    let (code, said) = run(&home, None, &again, "repeat");
    assert_eq!(code, 0, "stop {stop}");
    assert!(said.contains("nothing to write"), "stop {stop}: {said}");
    assert_eq!(home.pairs(), tree, "stop {stop}");
    true
}

/// The tests of a module that has the name of `$cases`, one for each part: CI
/// stops one that takes two minutes, and all cases together took up to that on a
/// hosted Windows runner (27 December 2026). The function gets its part, from 0,
/// and how many there are; they are counted here, so none can be left out.
macro_rules! in_parts {
    ($cases:ident: $($part:ident)+) => {
        const PARTS: &[&str] = &[$(stringify!($part)),+];
        $(
            #[test]
            fn $part() {
                let part = PARTS.iter().position(|name| *name == stringify!($part));
                super::$cases(part.unwrap(), PARTS.len());
            }
        )+
    };
}
pub(super) use in_parts;

/// Every case of `cases` is in exactly one of the `of` parts.
fn part_of<T>(cases: impl IntoIterator<Item = T>, part: usize, of: usize) -> Vec<T> {
    cases.into_iter().skip(part).step_by(of).collect()
}

/// A part of the table, whose rows are more than `least` in all.
fn table(start: Start, least: usize, part: usize, of: usize) {
    // Each row starts a few processes in a home of its own.
    const AT_ONCE: usize = 4;
    let mut stops = 0;
    let mut rows = (1..).skip(part).step_by(of);
    loop {
        let rows: Vec<bool> = std::thread::scope(|scope| {
            let rows: Vec<_> = (rows.by_ref().take(AT_ONCE))
                .map(|stop| scope.spawn(move || stopped_at(stop, start)))
                .collect();
            rows.into_iter().map(|row| row.join().unwrap()).collect()
        });
        stops += rows.iter().filter(|stopped| **stopped).count();
        if rows.contains(&false) {
            break;
        }
    }
    assert!(stops * of > least, "only {stops} writes were stopped");
}

mod a_connect_to_a_new_address_that_stops_after_any_write_leaves_every_app_working {
    super::in_parts!(a_connect_to_a_new_address_that_stops_after_any_write_leaves_every_app_working: one two three);
}
fn a_connect_to_a_new_address_that_stops_after_any_write_leaves_every_app_working(
    part: usize,
    of: usize,
) {
    table(Start::Moved, 30, part, of);
}

mod a_connect_with_a_code_that_stops_after_any_write_leaves_every_app_working {
    super::in_parts!(a_connect_with_a_code_that_stops_after_any_write_leaves_every_app_working: one two three);
}
fn a_connect_with_a_code_that_stops_after_any_write_leaves_every_app_working(
    part: usize,
    of: usize,
) {
    table(Start::Elsewhere, 30, part, of);
}

mod another_code_finishes_for_apps_that_are_there_after_a_stop_at_any_write {
    super::in_parts!(another_code_finishes_for_apps_that_are_there_after_a_stop_at_any_write: one two);
}
fn another_code_finishes_for_apps_that_are_there_after_a_stop_at_any_write(part: usize, of: usize) {
    table(Start::Refused, 5, part, of);
}

// -- what belongs to no app ---------------------------------------------------------

fn both_banks() -> (Bank, Bank) {
    let all: Vec<&str> = APPS
        .iter()
        .map(|(_, token)| *token)
        .chain([UPDATE])
        .collect();
    let id = "00112233445566aa";
    (bank(id, &all), bank(id, &all))
}

/// A code or a token file for one app is not the login of what several
/// programs share.
#[test]
fn a_login_for_one_app_leaves_what_programs_share_alone() {
    let (old, new) = (both_banks().0, bank("ffeeddccbbaa9988", &["t-given"]));
    let home = Home::at(&old.url);
    let given = home.0.join("given.token");
    crate::board::state::atomic_create(&given, b"t-given").unwrap();
    let own = home.0.join("own.token");
    crate::board::state::atomic_create(&own, UPDATE.as_bytes()).unwrap();
    let schedule = json!({URL_KEY: old.url, FILE_KEY: own});
    std::fs::write(home.0.join(SCHEDULE_FILE), schedule.to_string()).unwrap();
    let before = home.pair_of("the schedule");
    for login in [
        ["--code", "ABCD-EFGH-JKMN"],
        ["--token-file", given.to_str().unwrap()],
    ] {
        let words = [&new.url, "--client", "gemini", login[0], login[1], "--yes"];
        assert_eq!(run_apart(&home, None, &words), 0, "{login:?}");
        assert_eq!(home.pair_of("gemini").0, new.url);
        assert_eq!(home.pair_of("codex").0, old.url);
        assert_eq!(home.pair_of("the schedule"), before, "{login:?}");
    }
}

/// When no app can go, nothing else goes either.
#[test]
fn a_schedule_does_not_go_alone() {
    let old = both_banks().0;
    let home = Home::at(&old.url);
    std::fs::write(
        home.0.join(SCHEDULE_FILE),
        json!({"client": true, URL_KEY: old.url}).to_string(),
    )
    .unwrap();
    std::fs::write(
        home.0.join(VARIABLES),
        json!({URL_KEY: old.url}).to_string(),
    )
    .unwrap();
    let before = home.pairs();
    let same = bank("00112233445566aa", &[]);
    let other = bank("ffeeddccbbaa9988", &[]);
    for (new, leaving) in [(&same, true), (&other, false)] {
        let mut words = vec![new.url.as_str(), "--yes"];
        if leaving {
            words.extend(["--leaving", &old.url]);
        }
        let (code, said) = report(&home, &words);
        assert_eq!(code, 4, "{said}");
        assert!(
            command_of(&said).contains(&"--read-code".to_owned()),
            "{said}"
        );
        assert_eq!(home.pairs(), before);
    }
    // One of them is at the new address already, with a login that is refused.
    home.gemini(json!({URL_KEY: same.url, FILE_KEY: home.pair_of("gemini").1}));
    let before = home.pairs();
    let (code, said) = report(&home, &[&same.url, "--yes", "--leaving", &old.url]);
    assert_eq!(code, 4, "{said}");
    assert_eq!(home.pairs(), before);
}

/// `move` takes along what is at the bank it moved, and nothing else.
#[test]
fn only_what_is_at_the_old_address_goes_when_the_run_says_so() {
    let (old, new) = both_banks();
    let third = bank("ffeeddccbbaa9988", &["t-gemini", UPDATE]);
    let home = Home::at(&old.url);
    let stored = |app: &str| home.pair_of(app).1;
    // Gemini CLI was at the new address before, and is at a third bank now.
    let alone = ["--client", "gemini", "--yes", "--leaving"];
    let words = |to: &str, from: &str| -> Vec<String> {
        let mut words = vec![to.to_owned()];
        words.extend(alone.map(str::to_owned));
        words.push(from.to_owned());
        words
    };
    let go = |to: &str, from: &str| {
        let words = words(to, from);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        assert_eq!(run_apart(&home, None, &words), 0, "{words:?}");
    };
    go(&new.url, &old.url);
    home.gemini(json!({URL_KEY: third.url, FILE_KEY: stored("claude-desktop")}));
    let theirs = home.0.join("theirs.token");
    crate::board::state::atomic_create(&theirs, b"t-gemini").unwrap();
    home.gemini(json!({URL_KEY: third.url, FILE_KEY: theirs}));
    let shared = json!({URL_KEY: third.url, FILE_KEY: theirs});
    std::fs::write(home.0.join(SCHEDULE_FILE), shared.to_string()).unwrap();
    let apart = ["gemini", "the schedule"];
    let before = apart.map(|place| home.pair_of(place));
    let run = [
        new.url.as_str(),
        "--yes",
        "--leaving",
        &old.url,
        "--only-leaving",
    ];
    let (code, said) = report(&home, &run);
    assert_eq!(code, 0, "{said}");
    assert_eq!(apart.map(|place| home.pair_of(place)), before);
    for place in ["claude-code", "codex", "claude-desktop", "antigravity"] {
        assert_eq!(home.pair_of(place).0, new.url, "{place}");
    }
    let named = format!(
        "stays at {}: only what is at {} goes to {}",
        third.url, old.url, new.url
    );
    let rows = said["rows"].as_array().unwrap();
    for client in ["gemini", "unattended-update"] {
        assert!(
            rows.iter()
                .any(|row| row["client"] == client
                    && row["detail"].as_str().unwrap().contains(&named)),
            "{client}: {said}"
        );
    }
}

/// An entry that does not say where it was, and a Codex whose hooks are at
/// another bank than its registration, stay in a run for one old address.
#[test]
fn what_does_not_say_that_it_was_at_the_old_address_stays_there() {
    let (old, new) = both_banks();
    let third = bank("ffeeddccbbaa9988", &["t-codex"]);
    let home = Home::at(&old.url);
    // Both were at the new address before, so a login is stored for them.
    let there = [&new.url, "--yes", "--leaving", &old.url];
    assert_eq!(run_apart(&home, None, &there), 0);
    let back = [&old.url, "--yes", "--leaving", &new.url];
    assert_eq!(run_apart(&home, None, &back), 0);
    home.gemini(json!({"MINE": "kept"}));
    let theirs = home.0.join("theirs.token");
    crate::board::state::atomic_create(&theirs, b"t-codex").unwrap();
    let connection = crate::setup::codex::connection_path(&home.0.join(".codex"));
    let bytes = crate::setup::codex::connection_bytes(&third.url, theirs.to_str().unwrap());
    std::fs::write(&connection, bytes).unwrap();
    let before = (home.pair_of("codex"), home.pair_of("codex's hooks"));
    let run = [&new.url, "--yes", "--leaving", &old.url, "--only-leaving"];
    let with_a_code = [&run[..], &["--code", "ABCD-EFGH-JKMN"]].concat();
    // Also when the run has a new login for those that go.
    for run in [&run[..], &with_a_code] {
        let (code, said) = report(&home, run);
        assert_eq!(code, 0, "{said}");
        assert_eq!(home.pair_of("gemini"), (String::new(), String::new()));
        assert_eq!(
            (home.pair_of("codex"), home.pair_of("codex's hooks")),
            before
        );
        assert_eq!(home.pair_of("claude-code").0, new.url);
    }
}

/// The command for apps without a login keeps to what the run was for.
#[test]
fn a_command_after_a_move_is_for_the_moved_bank_alone() {
    let old = both_banks().0;
    let new = bank("00112233445566aa", &[]);
    let third = bank("ffeeddccbbaa9988", &["t-gemini"]);
    let home = Home::at(&old.url);
    let theirs = home.0.join("theirs.token");
    crate::board::state::atomic_create(&theirs, b"t-gemini").unwrap();
    home.gemini(json!({URL_KEY: third.url, FILE_KEY: theirs}));
    let at_third = home.pair_of("gemini");
    let run = [&new.url, "--yes", "--leaving", &old.url, "--only-leaving"];
    let (code, said) = report(&home, &run);
    assert_eq!(code, 4, "{said}");
    let mut words = command_of(&said);
    let place = words.iter().position(|word| word == "--read-code").unwrap();
    // The code comes on a pipe there.
    words.splice(place..=place, ["--code".into(), "ABCD-EFGH-JKMN".into()]);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let (code, said) = report(&home, &words);
    assert_eq!(code, 0, "{said}");
    assert_eq!(home.pair_of("claude-code").0, new.url);
    assert_eq!(home.pair_of("gemini"), at_third);
}

/// The file with the login of a code that a run left behind when it stopped,
/// as soon as there is one.
fn left_by_a_code(home: &Home, bank: &Bank) -> PathBuf {
    for stop in 1..12 {
        let words = [&bank.url, "--code", "ABCD-EFGH-JKMN", "--yes"];
        run_apart(home, Some(stop), &words);
        let found = std::fs::read_dir(home.0.join(".pseudolife-mcp/banks"))
            .unwrap()
            .flat_map(|folder| std::fs::read_dir(folder.unwrap().path()).unwrap())
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                let name = path.file_name().unwrap().to_str().unwrap();
                name.starts_with("pairing-") && name.ends_with(".token")
            });
        if let Some(file) = found {
            return file;
        }
    }
    panic!("no run stopped after its code")
}

/// The bank does not know the login of an earlier code any more. The schedule
/// never gets it: neither over a login that works, nor in the place of one that
/// is missing.
#[test]
fn a_login_that_the_bank_does_not_know_is_stored_for_nothing() {
    for missing in [false, true] {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let go = [&new.url, "--yes", "--leaving", &old.url];
        assert_eq!(run_apart(&home, None, &go), 0);
        let dead = left_by_a_code(&home, &new);
        {
            let mut shown = new.shown.lock().unwrap();
            shown.paired = None;
            shown.code = true;
        }
        let file = PathBuf::from(home.pair_of("the schedule").1);
        if missing {
            std::fs::remove_file(&file).unwrap();
        }
        let before = std::fs::read(&file).ok();
        let given = home.0.join("given.token");
        crate::board::state::atomic_create(&given, b"t-gemini").unwrap();
        for words in [
            vec![
                "--client",
                "gemini",
                "--token-file",
                given.to_str().unwrap(),
            ],
            vec!["--client", "gemini", "--code", "ABCD-EFGH-JKMN"],
            vec![],
        ] {
            let words = [vec![new.url.as_str(), "--yes"], words].concat();
            let (code, said) = report(&home, &words);
            assert_eq!(std::fs::read(&file).ok(), before, "{words:?}: {said}");
            assert!(code == 0 || missing, "{words:?}: {code} {said}");
        }
        assert!(dead.exists());
    }
}

// -- what somebody changes during the run -----------------------------------------

/// Every place that a run reads, by its name in [`Home::pairs`].
const PLACES: [&str; 8] = [
    "claude-code",
    "claude-code's hooks",
    "codex",
    "codex's hooks",
    "claude-desktop",
    "gemini",
    "antigravity",
    "the schedule",
];

/// Give the place named `place` this address and token file.
fn set_place(home: &Path, place: &str, url: &str, file: &str) {
    let env = json!({URL_KEY: url, FILE_KEY: file});
    let json = |path: PathBuf, way: &[&str]| {
        let mut data: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let entry = way.iter().fold(&mut data, |data, key| &mut data[*key]);
        entry[URL_KEY] = json!(url);
        entry[FILE_KEY] = json!(file);
        std::fs::write(path, data.to_string()).unwrap();
    };
    let server = ["mcpServers", SERVER, "env"];
    match place {
        "claude-code" => json(home.join(".claude.json"), &server),
        "claude-code's hooks" => json(home.join(".claude/settings.json"), &["env"]),
        "claude-desktop" => json(desktop(home), &["mcpServers", DESKTOP_SERVER, "env"]),
        "gemini" => json(home.join(".gemini/settings.json"), &server),
        "antigravity" => json(home.join(".gemini/config/mcp_config.json"), &server),
        "the schedule" => json(home.join(SCHEDULE_FILE), &[]),
        "codex" => std::fs::write(
            home.join(".codex/config.toml"),
            config_toml(&env, &json!([])),
        )
        .unwrap(),
        _ => {
            let connection = crate::setup::codex::connection_path(&home.join(".codex"));
            std::fs::remove_file(&connection).unwrap();
            let bytes = crate::setup::codex::connection_bytes(url, file);
            crate::board::state::atomic_create(&connection, &bytes).unwrap();
        }
    }
}

/// What does so for `place` later, and the pair it has then.
fn somebody_sets(
    home: &Home,
    place: &'static str,
    url: &str,
) -> (Box<dyn FnOnce() + Send>, (String, String)) {
    let file = home.0.join("theirs.token");
    if !file.exists() {
        crate::board::state::atomic_create(&file, b"theirs").unwrap();
    }
    let pair = (url.to_owned(), file.to_str().unwrap().to_owned());
    let (folder, (url, file)) = (home.0.clone(), pair.clone());
    let set = move || set_place(&folder, place, &url, &file);
    (Box::new(set), pair)
}

mod a_place_that_changes_before_its_write_is_not_replaced {
    super::in_parts!(a_place_that_changes_before_its_write_is_not_replaced: one two);
}
/// Another setup takes one place to a third bank between the check and the
/// write: that stays, and Codex's two with each other. The others are done.
fn a_place_that_changes_before_its_write_is_not_replaced(part: usize, of: usize) {
    let third = bank("ffeeddccbbaa9988", &[]);
    let cases = [false, true].map(|only| PLACES.map(|place| (only, place)));
    for (only, place) in part_of(cases.concat(), part, of) {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let before = home.pairs();
        let (set, theirs) = somebody_sets(&home, place, &third.url);
        new.shown.lock().unwrap().before_the_writes = Some(set);
        let mut run = vec![new.url.as_str(), "--yes", "--leaving", &old.url];
        run.extend(only.then_some("--only-leaving"));
        let (code, said) = report(&home, &run);
        assert!(matches!(code, 1 | 5), "{place}: {code} {said}");
        for (at, url, file) in home.pairs() {
            if at == place {
                assert_eq!((url, file), theirs, "{place}: {said}");
            } else if place.starts_with("codex") && at.starts_with("codex") {
                assert!(before.contains(&(at, url, file)), "{place}: {at} {said}");
            } else {
                assert_eq!(url, new.url, "{place}: {at} {said}");
            }
        }
    }
}

mod a_run_that_looks_again_stops_when_any_place_is_not_as_it_was_shown {
    super::in_parts!(a_run_that_looks_again_stops_when_any_place_is_not_as_it_was_shown: one two three);
}
/// An app's login is refused and it has another one, so the run looks again.
/// What was shown holds only while every place is as it was then, also one
/// that had nothing to change: else no entry is written, and the command that
/// is named goes on.
fn a_run_that_looks_again_stops_when_any_place_is_not_as_it_was_shown(part: usize, of: usize) {
    let third = bank("ffeeddccbbaa9988", &[]);
    let places = || PLACES.into_iter().chain(["the client's schedule"]);
    let cases = [false, true].into_iter();
    let cases = cases.flat_map(|current| places().map(move |place| (current, place)));
    for (current, place) in part_of(cases, part, of) {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        // Gemini CLI has a login there that is not known any more.
        let code = [
            &new.url,
            "--client",
            "gemini",
            "--code",
            "ABCD-EFGH-JKMN",
            "--yes",
        ];
        assert_eq!(run_apart(&home, None, &code), 0);
        assert_eq!(
            run_apart(&home, None, &[&old.url, "--client", "gemini", "--yes"]),
            0
        );
        new.shown.lock().unwrap().paired = None;
        let mut place = place;
        if place == "the client's schedule" {
            let data = json!({"client": true, URL_KEY: old.url});
            std::fs::write(home.0.join(SCHEDULE_FILE), data.to_string()).unwrap();
            place = "the schedule";
        }
        if current && place != "gemini" {
            let (_, file) = home.pair_of(place);
            set_place(&home.0, place, &new.url, &file);
        }
        let (set, theirs) = somebody_sets(&home, place, &third.url);
        let mut expected = home.pairs();
        for (at, url, file) in &mut expected {
            if *at == place {
                (*url, *file) = theirs.clone();
            }
        }
        new.shown.lock().unwrap().before_the_writes = Some(set);
        let run = [&new.url, "--yes", "--leaving", &old.url];
        let (code, said) = report(&home, &run);
        assert_eq!(home.pairs(), expected, "{place} {current}: {said}");
        assert_eq!(code, 4, "{place} {current}: {said}");
        let error = said["error"].as_str().unwrap();
        assert!(error.contains("so no app was moved"), "{place}: {error}");
        assert!(!error.contains("othing was"), "{place}: {error}");
        assert!(error.ends_with(said["command"].as_str().unwrap()));
        // The next run shows what is there now, and goes.
        let words = command_of(&said);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        assert_eq!(words, run_words(&run));
        run_apart(&home, None, &words);
        let other = if place == "gemini" {
            "claude-desktop"
        } else {
            "gemini"
        };
        assert_eq!(home.pair_of(other).0, new.url, "{place} {current}");
    }
}

/// The arguments of `run` in the order in which a command names them.
fn run_words<'a>(run: &[&'a str]) -> Vec<&'a str> {
    let mut words: Vec<&str> = run
        .iter()
        .copied()
        .filter(|word| *word != "--yes")
        .collect();
    words.push("--yes");
    words
}

/// No login is accepted, and only the schedule changed: no app was moved, and
/// nothing says that another one was.
#[test]
fn a_run_without_an_app_that_goes_does_not_say_that_one_went() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    let code = [&new.url, "--code", "ABCD-EFGH-JKMN", "--yes"];
    assert_eq!(run_apart(&home, None, &code), 0);
    assert_eq!(run_apart(&home, None, &[&old.url, "--yes"]), 0);
    let (set, theirs) = somebody_sets(&home, "the schedule", "http://third.example.com:8765");
    {
        let mut shown = new.shown.lock().unwrap();
        shown.paired = None;
        shown.tokens.clear();
        shown.at_refusal = Some(set);
    }
    let mut before = home.pairs();
    for (at, url, file) in &mut before {
        if *at == "the schedule" {
            (*url, *file) = theirs.clone();
        }
    }
    let (code, said) = report(&home, &[&new.url, "--yes", "--leaving", &old.url]);
    assert_eq!(code, 4, "{said}");
    assert!(!said["error"].as_str().unwrap().contains("the other apps"));
    assert_eq!(home.pairs(), before);
}

/// The plan is made in two looks, with the banks asked between them. An app
/// that goes elsewhere in that time ends the run before it is shown a plan.
#[test]
fn a_place_that_changes_before_the_plan_is_shown_ends_the_run() {
    for place in PLACES {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let (set, theirs) = somebody_sets(&home, place, "http://third.example.com:8765");
        let mut before = home.pairs();
        for (at, url, file) in &mut before {
            if *at == place {
                (*url, *file) = theirs.clone();
            }
        }
        old.shown.lock().unwrap().at_health = Some(set);
        let (code, said) = report(&home, &[&new.url, "--yes", "--leaving", &old.url]);
        assert_eq!((code, home.pairs()), (4, before), "{place}: {said}");
        assert!(new.shown.lock().unwrap().seen.is_empty(), "{place}");
    }
}

/// What is stored is what was checked, also when its file gets another
/// content in between.
#[test]
fn a_login_is_stored_as_it_was_checked() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    let go = [&new.url, "--yes", "--leaving", &old.url];
    let go = [&go[..], &["--client", "antigravity"]].concat();
    assert_eq!(run_apart(&home, None, &go), 0);
    // Gemini CLI has no login there of its own, and a pairing left one.
    let given = Path::new(&home.pair_of("antigravity").1).with_file_name("laptop.token");
    crate::board::state::atomic_create(&given, b"t-given").unwrap();
    let file = given.clone();
    {
        let mut shown = new.shown.lock().unwrap();
        shown.tokens.insert("t-given".to_owned());
        shown.before_the_writes = Some(Box::new(move || {
            std::fs::write(&file, b"not-known").unwrap();
        }));
    }
    let run = [&new.url, "--yes", "--client", "gemini"];
    let (code, said) = report(&home, &run);
    assert_eq!(code, 0, "{said}");
    let copy = home.pair_of("gemini").1;
    assert_ne!(copy, given.to_str().unwrap());
    assert_eq!(std::fs::read_to_string(copy).unwrap().trim(), "t-given");
}

/// A code is spent, and the schedule cannot be written: its
/// file stays, and the command that is named goes on with it. No second code.
#[test]
fn the_login_of_a_code_stays_until_all_of_the_run_is_done() {
    // Everything is there already, with logins that do not work any more.
    let new = bank("00112233445566aa", &[]);
    let home = Home::at(&new.url);
    let refuses = |refuses: bool| {
        let path = home.0.join(SCHEDULE_FILE);
        let mut data: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        data["refuses"] = json!(refuses);
        std::fs::write(path, data.to_string()).unwrap();
    };
    refuses(true);
    let run = [&new.url, "--code", "ABCD-EFGH-JKMN", "--yes"];
    let (code, said) = report(&home, &run);
    assert_eq!(code, 5, "{said}");
    let words = command_of(&said);
    let at = words
        .iter()
        .position(|word| word == "--token-file")
        .unwrap();
    assert!(Path::new(&words[at + 1]).is_file(), "{said}");
    assert!(
        !said["error"].as_str().unwrap().contains("--schedule"),
        "{said}"
    );
    refuses(false);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    assert_eq!(run_apart(&home, None, &words), 0);
    for (at, url, file) in home.pairs() {
        let token = std::fs::read_to_string(file).unwrap();
        assert!(url == new.url && new.accepts(token.trim()), "{at}");
    }
    let (code, said) = report(&home, &words);
    assert_eq!(code, 0);
    assert!(said["notes"].to_string().contains("nothing to write"));
}

/// One app is left after a code, and the command that is named is the whole run
/// again: it changes that app and nothing that is done.
#[test]
fn the_command_after_a_code_leaves_what_is_done_as_it_is() {
    let (_, new) = both_banks();
    let home = Home::at(&new.url);
    let config = home.0.join(".gemini/settings.json");
    new.shown.lock().unwrap().before_the_writes = Some(Box::new(move || {
        let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        data["mcpServers"][SERVER]["args"] = json!(["mine"]);
        std::fs::write(&config, data.to_string()).unwrap();
    }));
    let (code, said) = report(&home, &[&new.url, "--code", "ABCD-EFGH-JKMN", "--yes"]);
    assert_eq!(code, 1, "{said}");
    let before = home.pairs();
    let words = command_of(&said);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    assert_eq!(run_apart(&home, None, &words), 0);
    for (was, now) in before.iter().zip(home.pairs()) {
        assert_eq!(*was == now, was.0 != "gemini", "{was:?} {now:?}");
    }
}

/// No entry could be written: the command that is named brings the schedule
/// and the variables along as well.
#[test]
fn the_command_after_a_run_that_wrote_nothing_is_for_all_of_it() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    for gone in [
        ".claude.json",
        ".claude/settings.json",
        ".codex/config.toml",
        ".gemini/config/mcp_config.json",
    ] {
        std::fs::remove_file(home.0.join(gone)).unwrap();
    }
    std::fs::remove_file(desktop(&home.0)).unwrap();
    let config = home.0.join(".gemini/settings.json");
    new.shown.lock().unwrap().before_the_writes = Some(Box::new(move || {
        let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        data["mcpServers"][SERVER]["args"] = json!(["mine"]);
        std::fs::write(&config, data.to_string()).unwrap();
    }));
    let (code, said) = report(&home, &[&new.url, "--yes", "--leaving", &old.url]);
    assert_eq!(code, 1, "{said}");
    let words = command_of(&said);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    assert_eq!(run_apart(&home, None, &words), 0);
    let schedule = Kept(home.0.clone()).read(SCHEDULE_FILE);
    assert_eq!(schedule[URL_KEY], json!(new.url));
}

/// The Machine scope names another bank: that is said in words, which name the
/// address and its login together. A command for each could be run alone.
#[test]
fn what_is_said_about_the_machine_scope_is_no_command() {
    let third = "http://third.example.com:8765";
    for login in [false, true] {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        std::fs::write(home.0.join(VARIABLES), "{}").unwrap();
        let mut machine = json!({URL_KEY: third});
        if login {
            machine[FILE_KEY] = json!("C:/ProgramData/third.token");
        }
        std::fs::write(home.0.join(MACHINE), machine.to_string()).unwrap();
        let (code, said) = report(&home, &[&new.url, "--yes", "--leaving", &old.url]);
        assert_eq!(code, 0, "{said}");
        let detail = row_of(&said, "environment");
        for part in [
            "another address",
            third,
            "do not need them",
            "its login together",
        ] {
            assert!(detail.contains(part), "{part}: {detail}");
        }
        for part in ["SetEnvironmentVariable", FILE_KEY] {
            assert!(!detail.contains(part), "{part}: {detail}");
        }
    }
}

/// What the report says about `client`, in its first row.
fn row_of(said: &Value, client: &str) -> String {
    let rows = said["rows"].as_array().unwrap();
    let row = rows.iter().find(|row| row["client"] == client);
    let row = row.unwrap_or_else(|| panic!("no row: {said}"));
    row["detail"].as_str().unwrap().to_owned()
}

/// Every place names a second file with a login that is not known any more, and
/// a login is given: it reaches them all. One that a place holds already, and
/// that the bank accepts, stays there.
#[test]
fn a_new_login_reaches_what_names_another_file_with_the_old_one() {
    for (how, known) in [("code", false), ("token-file", false), ("token-file", true)] {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let there = [&new.url, "--yes", "--leaving", &old.url];
        assert_eq!(run_apart(&home, None, &there), 0);
        let given = home.0.join("given.token");
        crate::board::state::atomic_create(&given, b"t-given").unwrap();
        for place in PLACES {
            let file = PathBuf::from(home.pair_of(place).1);
            let stem = file.file_stem().unwrap().to_str().unwrap();
            let second = file.with_file_name(format!("{stem}-2.token"));
            if !second.exists() {
                // A copy of the file would lose who may read it on Windows.
                let login = std::fs::read(if known { &given } else { &file }).unwrap();
                crate::board::state::atomic_create(&second, &login).unwrap();
            }
            set_place(&home.0, place, &new.url, second.to_str().unwrap());
        }
        new.shown.lock().unwrap().tokens = BTreeSet::from(["t-given".to_owned()]);
        let before = home.pairs();
        let mut run = vec![new.url.as_str(), "--yes"];
        run.extend(if how == "code" {
            ["--code", "ABCD-EFGH-JKMN"]
        } else {
            ["--token-file", given.to_str().unwrap()]
        });
        let (code, said) = report(&home, &run);
        assert_eq!(code, 0, "{how}: {said}");
        let dead: Vec<_> = home
            .pairs()
            .into_iter()
            .filter(|(_, _, file)| !new.accepts(std::fs::read_to_string(file).unwrap().trim()))
            .collect();
        assert!(dead.is_empty(), "{how}: {dead:?}");
        if known {
            for (was, now) in before.iter().zip(home.pairs()) {
                // The hooks always name the file that is stored for them.
                assert!(was.0 == "codex's hooks" || *was == now, "{was:?} {now:?}");
            }
        }
    }
}

/// Everything is there already with the login that is given, and the bank does
/// not accept it any more: that is no success, and a new login is named.
#[test]
fn a_given_login_that_is_there_already_is_checked_all_the_same() {
    for kept in [false, true] {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let code = [&new.url, "--yes", "--code", "ABCD-EFGH-JKMN"];
        assert_eq!(run_apart(&home, None, &code), 0);
        let token = std::fs::read(home.pair_of("gemini").1).unwrap();
        let given = home.0.join("given.token");
        crate::board::state::atomic_create(&given, &token).unwrap();
        let run = [&new.url, "--yes", "--token-file", given.to_str().unwrap()];
        if !kept {
            // Each entry names the given file itself.
            for place in PLACES {
                set_place(&home.0, place, &new.url, run[3]);
            }
            let file = home.pair_of("claude-desktop").1;
            assert_eq!(file, run[3]);
            assert_eq!(run_apart(&home, None, &run), 0);
        }
        let (code, said) = report(&home, &run);
        assert_eq!(code, 0, "{said}");
        assert!(said["notes"].to_string().contains("nothing to write"));
        let before = home.pairs();
        new.shown.lock().unwrap().paired = None;
        let (code, said) = report(&home, &run);
        assert_eq!(code, 4, "{said}");
        assert_eq!(home.pairs(), before);
        assert!(command_of(&said).contains(&"--read-code".to_owned()));
        assert!(said["error"].as_str().unwrap().contains("invite <name>"));
    }
}

/// Each app's login is accepted, and none can be stored: no app was moved, what
/// belongs to none does not go alone, and the same command goes on.
#[test]
fn a_run_that_can_store_no_login_moves_nothing() {
    for how in ["code", "leaving"] {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let alone = json!({URL_KEY: old.url}).to_string();
        std::fs::write(home.0.join(VARIABLES), alone).unwrap();
        let client = json!({"client": true, URL_KEY: old.url}).to_string();
        std::fs::write(home.0.join(SCHEDULE_FILE), client).unwrap();
        let store = bank_store::BankStore::at(home.0.join(".pseudolife-mcp/banks"));
        let address = Address::parse(&new.url).unwrap();
        drop(store.prepare(&address).unwrap());
        // Nothing is stored in a folder that does not say whose it is.
        let name = store.folder(&address).join(bank_store::ADDRESS_FILE);
        let (kept, damaged) = (std::fs::read(&name).unwrap(), name.clone());
        new.shown.lock().unwrap().before_the_writes =
            Some(Box::new(move || std::fs::write(damaged, "?").unwrap()));
        let mut run = vec![new.url.as_str(), "--yes"];
        run.extend(if how == "code" {
            ["--code", "ABCD-EFGH-JKMN"]
        } else {
            ["--leaving", &old.url]
        });
        let before = home.pairs();
        let (code, said) = report(&home, &run);
        std::fs::write(name, kept).unwrap();
        assert_eq!(home.pairs(), before, "{how}: {said}");
        assert_eq!(code, 4, "{how}: {said}");
        let error = said["error"].as_str().unwrap();
        assert!(error.contains("so no app was moved"), "{how}: {error}");
        assert!(!error.contains("the other apps"), "{how}: {error}");
        assert!(error.ends_with(said["command"].as_str().unwrap()));
        let words = command_of(&said);
        assert!(!words.iter().any(|word| word.contains("code")), "{words:?}");
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        assert_eq!(run_apart(&home, None, &words), 0, "{how}");
        for (place, url, _) in home.pairs() {
            assert_eq!(url, new.url, "{how}: {place}");
        }
    }
}

/// One app's login cannot be stored: the others are done, and the command that
/// is named is the same run once more, not one for a new code.
#[test]
fn an_app_whose_login_cannot_be_stored_is_finished_without_a_code() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    let store = bank_store::BankStore::at(home.0.join(".pseudolife-mcp/banks"));
    let folder = store.folder(&Address::parse(&new.url).unwrap());
    // As many as the store keeps for one app.
    let names = (2..=50).map(|n| folder.join(format!("gemini-{n}.token")));
    let names: Vec<PathBuf> = [folder.join("gemini.token")]
        .into_iter()
        .chain(names)
        .collect();
    let taken = names.clone();
    drop(store.prepare(&Address::parse(&new.url).unwrap()).unwrap());
    new.shown.lock().unwrap().before_the_writes = Some(Box::new(move || {
        for name in taken {
            crate::board::state::atomic_create(&name, b"t-another").unwrap();
        }
    }));
    let before = home.pair_of("gemini");
    let run = [&new.url, "--leaving", &old.url, "--yes"];
    let (code, said) = report(&home, &run);
    for name in names {
        std::fs::remove_file(name).unwrap();
    }
    assert_eq!(code, 5, "{said}");
    assert_eq!(home.pair_of("gemini"), before);
    assert_eq!(home.pair_of("codex").0, new.url);
    let words = command_of(&said);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    assert_eq!(words, run, "{said}");
    assert_eq!(run_apart(&home, None, &words), 0);
    assert_eq!(home.pair_of("gemini").0, new.url);
}

/// Gemini CLI has a login at `new` that is not known there any more, so a run
/// that says where the bank was looks a third time.
fn looks_a_third_time(home: &Home, old: &Bank, new: &Bank) {
    let code = [
        &new.url,
        "--client",
        "gemini",
        "--code",
        "ABCD-EFGH-JKMN",
        "--yes",
    ];
    assert_eq!(run_apart(home, None, &code), 0);
    let back = [&old.url, "--client", "gemini", "--yes"];
    assert_eq!(run_apart(home, None, &back), 0);
    new.shown.lock().unwrap().paired = None;
}

/// What decides about an entry without being one that the run writes is part of
/// what was shown as well: another layer of Codex's settings, and what a project
/// names over Claude Code's settings.
/// A file that cannot be read any more ends the run in the same way.
#[test]
fn what_decides_about_an_entry_is_compared_like_the_entry() {
    let project = |home: &Path, env: Value| {
        let path = home.join(".claude.json");
        let folder = home.join("work");
        std::fs::create_dir_all(&folder).unwrap();
        let mut data: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        data["projects"][folder.to_str().unwrap()]["mcpServers"][SERVER] =
            json!({"command": "pseudolife-mcp", "env": env});
        std::fs::write(path, data.to_string()).unwrap();
    };
    for late in [false, true] {
        for what in ["layer", "project", "unreadable"] {
            let (old, new) = both_banks();
            let home = Home::at(&old.url);
            looks_a_third_time(&home, &old, &new);
            let whole = json!({URL_KEY: old.url, FILE_KEY: home.pair_of("codex").1});
            let half = json!({URL_KEY: old.url});
            let folder = home.0.clone();
            let run = [new.url.as_str(), "--yes", "--leaving", &old.url];
            let set: Box<dyn FnOnce() + Send> = match what {
                "layer" => Box::new(move || {
                    let layer = json!({URL_KEY: "http://layer.example.com:8765"});
                    std::fs::write(folder.join(".codex").join(LAYER), layer.to_string()).unwrap();
                }),
                "project" => {
                    project(&home.0, half);
                    Box::new(move || project(&folder, whole))
                }
                _ => Box::new(move || {
                    // Deeper than `connect` reads.
                    let path = folder.join(".gemini/settings.json");
                    let text = std::fs::read_to_string(&path).unwrap();
                    let deep = format!("{}{}", "[".repeat(105), "]".repeat(105));
                    let text = text.replacen('{', &format!("{{\"deep\": {deep}, "), 1);
                    std::fs::write(path, text).unwrap();
                }),
            };
            if late {
                new.shown.lock().unwrap().at_refusal = Some(set);
            } else {
                old.shown.lock().unwrap().at_health = Some(set);
            }
            let (code, said) = report(&home, &run);
            let case = format!("{what}, late {late}");
            assert_eq!(code, 4, "{case}: {said}");
            let error = said["error"].as_str().unwrap();
            assert!(error.contains("so no app was moved"), "{case}: {error}");
            if late {
                let words = command_of(&said);
                let words: Vec<&str> = words.iter().map(String::as_str).collect();
                assert!(words.contains(&"--leaving"), "{case}");
                assert!(error.ends_with(said["command"].as_str().unwrap()));
            }
            for (place, url, _) in home.pairs() {
                assert_eq!(url, old.url, "{case}: {place}");
            }
        }
    }
}

/// Another layer decides about Codex between that look and the write: both of
/// its places stay, and it is named.
#[test]
fn codex_stays_and_is_named_when_another_layer_decides_before_its_write() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    let path = home.0.join(".codex").join(LAYER);
    new.shown.lock().unwrap().before_the_writes = Some(Box::new(move || {
        let layer = json!({URL_KEY: "http://layer.example.com:8765"});
        std::fs::write(path, layer.to_string()).unwrap();
    }));
    let (code, said) = report(&home, &[&new.url, "--yes", "--leaving", &old.url]);
    assert_eq!(code, 1, "{said}");
    assert!(said["error"].as_str().unwrap().contains("codex"), "{said}");
    for (place, url, _) in home.pairs() {
        let stays = place.starts_with("codex");
        assert_eq!(url == old.url, stays, "{place}: {said}");
    }
}

/// The same between that look and the write.
#[test]
fn codex_is_written_only_over_the_connection_that_was_shown() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    let codex = home.0.join(".codex");
    let before = home.pairs();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        for (seen, done) in [
            (None, false),
            (Some((new.url.clone(), String::new())), false),
            (Some(home.pair_of("codex's hooks")), true),
        ] {
            let mut client = FileCodex(codex.clone());
            let read = client.rpc("config/read", json!({})).await.unwrap();
            let plan = crate::setup::codex::plan_replace(&read, &codex, &new.url, None, false)
                .unwrap()
                .over(seen);
            let result =
                crate::setup::codex::apply_replace_detailed(&mut client, &codex, plan).await;
            assert_eq!(result.is_ok(), done);
            if !done {
                assert_eq!(home.pairs(), before);
            }
        }
    });
    assert_eq!(home.pair_of("codex's hooks").0, new.url);
}

/// Claude Code's settings lie under what a project names. One that names only a
/// login takes the address from them: the tools go, the settings stay with what
/// the hooks have, and the run names the project and finishes after one step.
#[test]
fn settings_that_a_project_takes_a_half_from_stay_and_are_named() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    let project = home.0.join("work");
    let file = project.join(".claude/settings.local.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let login = home.pair_of("claude-code's hooks").1;
    std::fs::write(&file, json!({"env": {FILE_KEY: login}}).to_string()).unwrap();
    let config = home.0.join(".claude.json");
    let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    data["projects"][project.to_str().unwrap()] = json!({});
    std::fs::write(&config, data.to_string()).unwrap();
    let before = home.pair_of("claude-code's hooks");
    let go = [&new.url, "--yes", "--leaving", &old.url];
    let (code, said) = report(&home, &go);
    assert_eq!(code, 5, "{said}");
    let error = said["error"].as_str().unwrap();
    for part in [
        "claude-code: ",
        project.to_str().unwrap(),
        "run connect again",
    ] {
        assert!(error.contains(part), "{part}: {error}");
    }
    assert_eq!(home.pair_of("claude-code's hooks"), before);
    for (place, url, _) in home.pairs() {
        assert_eq!(url == old.url, place == "claude-code's hooks", "{place}");
    }
    let whole = json!({"env": {URL_KEY: old.url, FILE_KEY: login}});
    std::fs::write(&file, whole.to_string()).unwrap();
    assert_eq!(run_apart(&home, None, &go), 0);
    assert_eq!(home.pair_of("claude-code's hooks").0, new.url);
}

/// A token file that is named by half a path lies where the app or the task
/// starts, which `connect` does not know. One of that name in the folder of this
/// run is not opened, and its entry stays as it is and is named. The others go.
#[test]
fn a_token_file_named_by_half_a_path_is_not_looked_for_in_this_folder() {
    const ELSEWHERE: &str = "login-of-another-bank";
    for place in [
        "gemini",
        "gemini alone",
        "claude-code",
        "claude-code's hooks",
        "codex",
        "the schedule",
        "the schedule at an old address",
        "the schedule with a login stored here",
        "the variables",
    ] {
        let all: Vec<&str> = APPS.iter().map(|(_, token)| *token).collect();
        let bank = bank("00112233445566aa", &[&all[..], &[UPDATE]].concat());
        // The same bank in another spelling, so every entry is written.
        let spelled = bank.url.replace("127.0.0.1", "127.1");
        let home = Home::at(&spelled).row(place.to_owned());
        crate::board::state::atomic_create(&home.0.join("half.token"), ELSEWHERE.as_bytes())
            .unwrap();
        let half = json!({URL_KEY: spelled, FILE_KEY: "half.token"});
        let schedule = home.0.join(SCHEDULE_FILE);
        if place.starts_with("the schedule ") {
            let old = json!({URL_KEY: "http://127.0.0.1:1", FILE_KEY: "half.token"});
            home.set("the schedule", &old);
            if place.ends_with("stored here") {
                let store = bank_store::BankStore::at(home.0.join(".pseudolife-mcp/banks"));
                let address = Address::parse(&bank.url).unwrap();
                let (app, why) = (bank_store::App::Update, bank_store::Reason::Moved);
                store.put(&address, app, UPDATE, why).unwrap();
            }
        } else if place == "the variables" {
            std::fs::write(&schedule, json!({URL_KEY: spelled}).to_string()).unwrap();
            std::fs::write(home.0.join(VARIABLES), half.to_string()).unwrap();
        } else {
            home.set(place.trim_end_matches(" alone"), &half);
        }
        let before = home.pairs();
        let mut words = vec![bank.url.as_str(), "--yes"];
        if place == "gemini alone" {
            words.extend(["--client", "gemini"]);
        }
        let (code, said) = report(&home, &words);
        let seen = bank.shown.lock().unwrap().seen.clone();
        assert!(!seen.contains(ELSEWHERE), "{place}: {said}");
        // Alone there is nothing that connect can write.
        let wanted = if place == "gemini alone" { 3 } else { 0 };
        assert_eq!(code, wanted, "{place}: {said}");
        let named = said.to_string().contains("not named by a full path");
        assert!(named, "{place}: {said}");
        let all_places: Vec<&str> = before.iter().map(|(place, ..)| *place).collect();
        let stays: &[&str] = match place {
            "gemini" => &["gemini"],
            // Its hooks keep what they have together with the entry.
            "claude-code" => &["claude-code", "claude-code's hooks"],
            "claude-code's hooks" => &["claude-code's hooks"],
            "codex" => &["codex", "codex's hooks"],
            "gemini alone" => &all_places,
            _ => &["the schedule"],
        };
        for (was, now) in before.iter().zip(home.pairs()) {
            if stays.contains(&was.0) {
                assert_eq!(*was, now, "{place}: {said}");
            } else {
                assert_eq!(now.1, bank.url, "{place}, {}: {said}", was.0);
            }
        }
    }
}

/// Only a login that the run is given takes the place of half a path, also where
/// the folder of the run is the one of the bank and has the same login by that
/// name.
#[test]
fn a_given_login_takes_the_place_of_half_a_path() {
    for (place, client, token) in [
        ("gemini", "gemini", "t-gemini"),
        ("claude-code's hooks", "claude-code", "t-claude"),
        ("codex", "codex", "t-codex"),
    ] {
        let bank = bank("00112233445566aa", &[token]);
        let home = Home::at(&bank.url);
        let given = home.pair_of(place).1;
        home.set(place, &json!({URL_KEY: bank.url, FILE_KEY: "half.token"}));
        for (name, text) in [
            ("half.token", token),
            (bank_store::ADDRESS_FILE, bank.url.as_str()),
        ] {
            crate::board::state::atomic_create(&home.0.join(name), text.as_bytes()).unwrap();
        }
        let words = [
            &bank.url,
            "--yes",
            "--client",
            client,
            "--token-file",
            &given,
        ];
        let (code, said) = report(&home, &words);
        assert_eq!(code, 0, "{place}: {said}");
        assert_eq!(home.pair_of(place), (bank.url.clone(), given), "{said}");
    }
}

/// Windows takes a variable in every spelling. A login that Claude Code's
/// settings name in small letters stays there, so Claude Code does not go to a
/// bank that asks for none; also when somebody writes it after the plan was
/// shown.
#[cfg(windows)]
#[test]
fn a_login_in_small_letters_does_not_go_along_to_a_bank_without_logins() {
    for late in [false, true] {
        for key in [FILE_KEY, TOKEN_KEY] {
            let (old, new) = (both_banks().0, bank("0f0f0f0f0f0f0f0f", &[]));
            new.shown.lock().unwrap().open = true;
            let home = Home::at(&old.url);
            std::fs::write(home.0.join(VARIABLES), "{}").unwrap();
            let settings = home.0.join(".claude/settings.json");
            let login = home.pair_of("claude-code's hooks").1;
            let small = json!({"env": {URL_KEY: old.url, key.to_lowercase(): login}}).to_string();
            if late {
                std::fs::write(&settings, "{}").unwrap();
                let later = json!({"file": settings, "text": small}).to_string();
                std::fs::write(home.0.join(AT_HANDSHAKE), later).unwrap();
            } else {
                std::fs::write(&settings, &small).unwrap();
            }
            let before = home.pair_of("claude-code");
            let (_, said) = report(&home, &[&new.url, "--yes"]);
            let case = format!("late {late}, {key}");
            assert_eq!(home.pair_of("claude-code"), before, "{case}: {said}");
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), small, "{case}");
            let named = said.to_string().contains("Claude Code's settings name");
            assert!(named, "{case}: {said}");
            // The plan says so already when it is there before.
            let after = said.to_string().contains("not changed as planned");
            assert_eq!(after, late, "{case}: {said}");
            assert_eq!(home.pair_of("gemini"), (new.url.clone(), String::new()));
        }
    }
}

/// Windows takes a variable in every spelling. Claude Code's entry that names
/// one of ours in small letters stays as it is, and with it the settings that
/// it takes its login from.
#[cfg(windows)]
#[test]
fn an_entry_with_a_variable_in_small_letters_stays_with_its_settings() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    let config = home.0.join(".claude.json");
    let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    data["mcpServers"][SERVER]["env"] = json!({
        URL_KEY: old.url,
        FILE_KEY.to_lowercase(): format!("${{{FILE_KEY}}}"),
    });
    std::fs::write(&config, data.to_string()).unwrap();
    let settings = home.0.join(".claude/settings.json");
    let both = || [&config, &settings].map(|file| std::fs::read(file).unwrap());
    let before = both();
    let (_, said) = report(&home, &[&new.url, "--yes", "--leaving", &old.url]);
    assert!(both() == before, "{said}");
    assert!(said.to_string().contains("in another spelling"), "{said}");
    assert_eq!(home.pair_of("gemini").0, new.url, "{said}");
}

/// What lies over Claude Code's settings is looked at again directly before a
/// write: a project gets settings with a login after the plan was shown.
#[test]
fn what_a_project_names_after_the_plan_counts_as_well() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    let project = home.0.join("work");
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    let config = home.0.join(".claude.json");
    let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    data["projects"][project.to_str().unwrap()] = json!({});
    std::fs::write(&config, data.to_string()).unwrap();
    let stays = "claude-code's hooks";
    let before = home.pair_of(stays);
    let file = project.join(".claude/settings.local.json");
    let later = json!({"env": {FILE_KEY: before.1}}).to_string();
    new.shown.lock().unwrap().before_the_writes =
        Some(Box::new(move || std::fs::write(file, later).unwrap()));
    let (code, said) = report(&home, &[&new.url, "--yes", "--leaving", &old.url]);
    assert_eq!(code, 1, "{said}");
    assert_eq!(home.pair_of(stays), before, "{said}");
    let error = said["error"].as_str().unwrap();
    assert!(error.contains(project.to_str().unwrap()), "{error}");
    for (place, url, _) in home.pairs() {
        assert_eq!(url == old.url, place == stays, "{place}: {said}");
    }
}

/// A trusted project's settings for Codex lie over its entry: one that names
/// only an address keeps the entry and the hooks where they are, also when it
/// does so after the plan was shown.
#[test]
fn codex_stays_while_a_project_takes_a_half_from_its_entry() {
    for late in [false, true] {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let project = home.0.join("work");
        std::fs::create_dir_all(project.join(".codex")).unwrap();
        let trusted = json!({project.to_str().unwrap(): {"trust_level": "trusted"}});
        std::fs::write(home.0.join(".codex").join(TRUSTED), trusted.to_string()).unwrap();
        let file = project.join(".codex/config.toml");
        let half = config_toml(&json!({URL_KEY: old.url}), &json!([]));
        if late {
            let file = file.clone();
            new.shown.lock().unwrap().before_the_writes =
                Some(Box::new(move || std::fs::write(file, half).unwrap()));
        } else {
            std::fs::write(&file, half).unwrap();
        }
        let go = [&new.url, "--yes", "--leaving", &old.url];
        let (code, said) = report(&home, &go);
        assert_eq!(code, if late { 1 } else { 5 }, "{late}: {said}");
        let error = said["error"].as_str().unwrap();
        assert!(error.contains("codex"), "{late}: {error}");
        assert!(error.contains(project.to_str().unwrap()), "{late}: {error}");
        for (place, url, _) in home.pairs() {
            let stays = place.starts_with("codex");
            assert_eq!(url == old.url, stays, "{late} {place}: {said}");
        }
        std::fs::remove_file(file).unwrap();
        assert_eq!(run_apart(&home, None, &go), 0, "{late}");
        assert_eq!(home.pair_of("codex").0, new.url);
    }
}

/// The files that git writes for a repository at `main`, with a worktree.
pub(super) fn repository(main: &Path, worktree: &Path) {
    let own = main.join(".git/worktrees/fix");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::create_dir_all(main.join(".git/objects")).unwrap();
    std::fs::create_dir_all(worktree).unwrap();
    std::fs::write(main.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(own.join("commondir"), "../..\n").unwrap();
    let write = |file: PathBuf, text: String| std::fs::write(file, text).unwrap();
    let link = worktree.join(".git");
    write(own.join("gitdir"), format!("{}\n", link.display()));
    write(link, format!("gitdir: {}\n", own.display()));
}

/// The scheduled update needs the bank's board. A login that the board does not
/// let in never takes the place of its own, whatever brings it; at a new
/// address it stays where it is, and is named.
#[test]
fn a_schedule_gets_no_login_that_the_board_does_not_let_in() {
    let mut cases = Vec::new();
    for how in ["token-file", "code", "code and file", "leaving"] {
        cases.extend(NOT_LET_IN.map(|says| (how, says)));
    }
    side_by_side(cases, |(how, says)| {
        let (old, new) = both_banks();
        let home = Home::at(&old.url).row(format!("{how}, {says:?}"));
        let given = home.0.join("given.token");
        crate::board::state::atomic_create(&given, b"t-given").unwrap();
        let there = [&new.url, "--yes", "--leaving", &old.url];
        let fresh = home.0.join("fresh.token");
        let fresh = fresh.to_str().unwrap();
        if how != "leaving" {
            assert_eq!(run_apart(&home, None, &there), 0);
        }
        let login = |home: &Home| {
            let (url, file) = home.pair_of("the schedule");
            (url, std::fs::read(&file).unwrap(), file)
        };
        let before = login(&home);
        {
            let mut shown = new.shown.lock().unwrap();
            shown.tokens.insert("t-given".into());
            let known = if how == "leaving" {
                "nobody".to_owned()
            } else {
                String::from_utf8(before.1.clone()).unwrap()
            };
            shown.board = Some((BTreeSet::from([known]), says));
        }
        let run = match how {
            "token-file" => vec![&new.url, "--yes", "--token-file", given.to_str().unwrap()],
            "code" => vec![&new.url, "--yes", "--code", "ABCD-EFGH-JKMN"],
            "code and file" => vec![
                &new.url,
                "--yes",
                "--code",
                "ABCD-EFGH-JKMN",
                "--token-file",
                fresh,
            ],
            _ => there.to_vec(),
        };
        let (code, said) = report(&home, &run);
        let how_and = format!("{how}, {says:?}");
        assert_eq!(login(&home), before, "{how_and}: {said}");
        assert_eq!(home.pair_of("gemini").0, new.url, "{how_and}: {said}");
        let why = "agent board, and with this login the one at";
        assert!(said.to_string().contains(why), "{how_and}: {said}");
        let left = if how == "leaving" { 5 } else { 0 };
        assert_eq!(code, left, "{how_and}: {said}");
        // The next run has nothing to write, and says why this one stays.
        if !how.starts_with("code") {
            let (code, said) = report(&home, &run);
            assert_eq!(login(&home), before, "{how_and}: {said}");
            assert!(said.to_string().contains(why), "{how_and}: {said}");
            let every = said.to_string().contains("every place already names");
            assert_eq!(every, how != "leaving", "{how_and}: {said}");
            let left = if how == "leaving" { 4 } else { 0 };
            assert_eq!(code, left, "{how_and}: {said}");
        }
        // A login that it lets in goes to all of them.
        new.shown.lock().unwrap().board = None;
        if how == "leaving" {
            assert_eq!(run_apart(&home, None, &there), 0);
            assert_eq!(login(&home).0, new.url);
        } else if how == "token-file" {
            assert_eq!(run_apart(&home, None, &run), 0);
            assert_eq!(login(&home).1, b"t-given");
        }
    });
}

/// Run each of these cases in a home of its own, a few at once.
fn side_by_side<T: Send + Sync + Copy>(cases: Vec<T>, run: impl Fn(T) + Sync) {
    for some in cases.chunks(6) {
        std::thread::scope(|scope| {
            for case in some {
                let run = &run;
                scope.spawn(move || run(*case));
            }
        });
    }
}

mod a_run_ends_when_the_board_lets_nobody_in {
    super::in_parts!(a_run_ends_when_the_board_lets_nobody_in: one two);
}
/// The board lets in neither the login of the run nor the schedule's own: the
/// run ends all the same. That is so where the schedule spells the address of
/// the bank in another way, where it names an old one beside a login that is
/// stored for this one, and where it takes its login from the variables.
fn a_run_ends_when_the_board_lets_nobody_in(part: usize, of: usize) {
    let mut cases = Vec::new();
    for how in ["token-file", "code"] {
        for own in ["another spelling", "an old address", "the variables"] {
            cases.extend(NOT_LET_IN.map(|says| (how, own, says)));
        }
    }
    side_by_side(part_of(cases, part, of), |(how, state, says)| {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let there = [&new.url, "--yes", "--leaving", &old.url];
        assert_eq!(run_apart(&home, None, &there), 0);
        let own = home.pair_of("the schedule").1;
        let url = match state {
            "another spelling" => new.url.replace("127.0.0.1", "127.1"),
            "an old address" => old.url.clone(),
            _ => new.url.clone(),
        };
        set_place(&home.0, "the schedule", &url, &own);
        if state == "the variables" {
            let alone = json!({URL_KEY: url}).to_string();
            std::fs::write(home.0.join(SCHEDULE_FILE), alone).unwrap();
            let shared = json!({URL_KEY: url, FILE_KEY: own}).to_string();
            std::fs::write(home.0.join(VARIABLES), shared).unwrap();
        }
        let given = home.0.join("given.token");
        crate::board::state::atomic_create(&given, b"t-given").unwrap();
        {
            let mut shown = new.shown.lock().unwrap();
            shown.tokens.insert("t-given".into());
            shown.board = Some((BTreeSet::new(), says));
        }
        let mut run = vec![new.url.as_str(), "--yes"];
        run.extend(if how == "code" {
            ["--code", "ABCD-EFGH-JKMN"]
        } else {
            ["--token-file", given.to_str().unwrap()]
        });
        let case = format!("{how}, {state}, {says:?}");
        let there = state != "an old address";
        let (code, said) = report(&home, &run);
        assert_eq!(code, if there { 0 } else { 5 }, "{case}: {said}");
        assert_eq!(home.pair_of("gemini").0, new.url, "{case}: {said}");
        let (url, file) = home.pair_of("the schedule");
        assert_eq!(file, own, "{case}: {said}");
        assert_eq!(url, if there { &new.url } else { &old.url }.as_str());
    });
}

/// Codex is held up and the board does not let the schedule in: both reasons are
/// said, and nothing else is there to write.
#[test]
fn a_run_that_writes_nothing_says_each_reason() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    let project = home.0.join("work");
    std::fs::create_dir_all(project.join(".codex")).unwrap();
    let trusted = json!({project.to_str().unwrap(): {"trust_level": "trusted"}});
    std::fs::write(home.0.join(".codex").join(TRUSTED), trusted.to_string()).unwrap();
    let half = config_toml(&json!({URL_KEY: old.url}), &json!([]));
    std::fs::write(project.join(".codex/config.toml"), half).unwrap();
    new.shown.lock().unwrap().board = Some((BTreeSet::new(), NOT_LET_IN[0]));
    let run = [&new.url, "--yes", "--leaving", &old.url];
    assert_eq!(report(&home, &run).0, 5);
    let (code, said) = report(&home, &run);
    assert_eq!(code, 4, "{said}");
    let error = said["error"].as_str().unwrap();
    let board = "agent board, and with this login the one at";
    for part in [
        "codex ",
        project.to_str().unwrap(),
        board,
        "Nothing was written",
    ] {
        assert!(error.contains(part), "{part}: {error}");
    }
    assert!(error.starts_with("codex "), "{error}");
    for part in [". .", "..", ": ."] {
        assert!(!error.contains(part), "{part}: {error}");
    }
}

/// A login that Windows gives to every program counts at a bank without logins,
/// also when somebody sets it after the plan was shown: each entry that would
/// name none stays, and the run finishes when it is gone.
#[test]
fn a_login_that_windows_gets_after_the_plan_counts_as_well() {
    for scope in [VARIABLES, MACHINE] {
        for key in [FILE_KEY, TOKEN_KEY] {
            let (old, new) = (both_banks().0, bank("0f0f0f0f0f0f0f0f", &[]));
            new.shown.lock().unwrap().open = true;
            let home = Home::at(&old.url);
            std::fs::write(home.0.join(VARIABLES), "{}").unwrap();
            let later = json!({key: "theirs"}).to_string();
            let file = home.0.join(scope);
            let later = json!({"file": file, "text": later}).to_string();
            std::fs::write(home.0.join(AT_HANDSHAKE), later).unwrap();
            let before = home.pairs();
            let run = [&new.url, "--yes"];
            let (code, said) = report(&home, &run);
            let case = format!("{scope} {key}");
            assert_eq!(code, 1, "{case}: {said}");
            for (was, now) in before.iter().zip(home.pairs()) {
                // These two get nothing from there.
                let goes = ["codex", "codex's hooks", "claude-desktop"].contains(&was.0);
                assert_eq!(*was != now, goes, "{case}, {}: {said}", was.0);
            }
            let error = said["error"].as_str().unwrap();
            assert!(
                error.contains(&format!("Take {key} out")),
                "{case}: {error}"
            );
            std::fs::remove_file(home.0.join(AT_HANDSHAKE)).unwrap();
            std::fs::write(file, "{}").unwrap();
            let (code, said) = report(&home, &run);
            assert_eq!(code, 0, "{case}: {said}");
            for (place, url, file) in home.pairs() {
                // It needs the board, and this bank has none.
                let stays = place == "the schedule";
                assert_eq!(url == old.url, stays, "{case}, {place}: {said}");
                assert_eq!(file.is_empty(), !stays, "{case}, {place}: {said}");
            }
        }
    }
}

/// An entry that names the address of such a bank already, and no login, is not
/// held up.
#[test]
fn an_entry_that_is_there_already_is_not_held_up_by_windows() {
    let new = bank("0f0f0f0f0f0f0f0f", &[]);
    new.shown.lock().unwrap().open = true;
    let home = Home::at(&new.url);
    std::fs::write(
        home.0.join(VARIABLES),
        json!({TOKEN_KEY: "theirs"}).to_string(),
    )
    .unwrap();
    home.gemini(json!({URL_KEY: new.url.replace("127.0.0.1", "127.1")}));
    let (code, said) = report(&home, &[&new.url, "--yes", "--client", "gemini"]);
    assert_eq!(code, 0, "{said}");
    assert_eq!(home.pair_of("gemini"), (new.url.clone(), String::new()));
}

/// A folder that is new after the first write counts for the next one, in the
/// same repository and in one that only Claude Code has a record of.
#[test]
fn a_folder_that_is_new_between_two_writes_counts_as_well() {
    for (codex, recorded) in [(false, false), (false, true), (true, false)] {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let main = home.0.join("work");
        repository(&main, &home.0.join("fix"));
        let listed = json!({main.to_str().unwrap(): {"trust_level": "trusted"}});
        std::fs::write(home.0.join(".codex").join(TRUSTED), listed.to_string()).unwrap();
        let config = home.0.join(".claude.json");
        let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        data["projects"] = listed;
        std::fs::write(&config, data.to_string()).unwrap();
        let later = if recorded {
            home.0.join("alone")
        } else {
            home.0.join("fix").join("later")
        };
        let half = json!({"env": {URL_KEY: old.url}}).to_string();
        let (stays, seen, file, text) = if codex {
            let half = config_toml(&json!({URL_KEY: old.url}), &json!([]));
            let seen = home.0.join(".claude/settings.json");
            ("codex", seen, later.join(".codex/config.toml"), half)
        } else if recorded {
            // The folder is there, and a session starts in it now.
            std::fs::create_dir_all(later.join(".claude")).unwrap();
            std::fs::write(later.join(".claude/settings.json"), half).unwrap();
            let record = home.0.join(".claude/projects/-alone/1.jsonl");
            let line = json!({"cwd": later}).to_string();
            ("claude-code's hooks", config, record, line)
        } else {
            let file = later.join(".claude/settings.json");
            ("claude-code's hooks", config, file, half)
        };
        let between = json!({"seen": seen, "text_there": new.url, "file": file, "text": text});
        std::fs::write(home.0.join(BETWEEN), between.to_string()).unwrap();
        let go = [&new.url, "--yes", "--leaving", &old.url];
        let (code, said) = report(&home, &go);
        assert!(file.exists(), "{stays}: nobody wrote it");
        assert_eq!(code, 1, "{stays}: {said}");
        let error = said["error"].as_str().unwrap();
        assert!(error.contains(later.to_str().unwrap()), "{stays}: {error}");
        for (place, url, _) in home.pairs() {
            let same = place == stays || (codex && place.starts_with(stays));
            assert_eq!(url == old.url, same, "{place}: {said}");
        }
        std::fs::remove_dir_all(&later).unwrap();
        std::fs::remove_file(home.0.join(BETWEEN)).unwrap();
        assert_eq!(run_apart(&home, None, &go), 0, "{stays}");
        assert_eq!(home.pair_of(stays).0, new.url);
    }
}

/// The scheduled update is at the address with a login of its own, and the one
/// of a code cannot be stored for it: something else takes the name of its file.
/// It keeps what it has, the run says so, and its command finishes.
#[test]
fn a_schedule_keeps_its_login_when_the_new_one_cannot_be_stored() {
    let (_, new) = both_banks();
    let home = Home::at(&new.url);
    let store = bank_store::BankStore::at(home.0.join(".pseudolife-mcp/banks"));
    let folder = store.folder(&Address::parse(&new.url).unwrap());
    let taken = folder.join("unattended-update.token");
    // The app before it is stored, then this file is about to get its name.
    let between = json!({"seen": folder.join("antigravity.token"), "text_there": "",
        "skip": 1, "file": taken.join("x"), "text": ""});
    std::fs::write(home.0.join(BETWEEN), between.to_string()).unwrap();
    let before = home.pair_of("the schedule");
    let (code, said) = report(&home, &[&new.url, "--yes", "--code", "ABCD-EFGH-JKMN"]);
    assert!(taken.join("x").exists(), "nothing took the name: {said}");
    assert_eq!(home.pair_of("the schedule"), before, "{said}");
    assert_eq!(code, 5, "{said}");
    let error = said["error"].as_str().unwrap();
    assert!(error.contains("the scheduled update stays"), "{error}");
    std::fs::remove_file(home.0.join(BETWEEN)).unwrap();
    std::fs::remove_dir_all(&taken).unwrap();
    let words = command_of(&said);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let (code, said) = report(&home, &words);
    assert_eq!(code, 0, "{said}");
    let login = |place: &str| std::fs::read_to_string(home.pair_of(place).1).unwrap();
    assert_eq!(login("the schedule"), login("gemini"), "{said}");
}

/// Claude Code's entry takes its login from the settings, and somebody changes
/// it there after the plan was made: nothing of the old one is written.
#[test]
fn a_login_that_changes_in_the_settings_is_not_copied_from_the_plan() {
    let (old, new) = (both_banks().0, bank("0f0f0f0f0f0f0f0f", &[]));
    new.shown.lock().unwrap().open = true;
    let home = Home::at(&old.url);
    std::fs::write(home.0.join(VARIABLES), "{}").unwrap();
    let config = home.0.join(".claude.json");
    let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    data["mcpServers"][SERVER]["env"] = json!({URL_KEY: old.url});
    std::fs::write(&config, data.to_string()).unwrap();
    let theirs = home.pair_of("gemini").1;
    let settings = json!({"env": {URL_KEY: old.url, FILE_KEY: theirs}}).to_string();
    let file = home.0.join(".claude/settings.json");
    let later = json!({"file": file, "text": settings}).to_string();
    std::fs::write(home.0.join(AT_HANDSHAKE), later).unwrap();
    let run = [&new.url, "--yes"];
    let (code, said) = report(&home, &run);
    assert_eq!(
        home.pair_of("claude-code's hooks").1,
        theirs,
        "nobody changed it"
    );
    assert_eq!(
        home.pair_of("claude-code"),
        (old.url.clone(), String::new()),
        "{said}"
    );
    assert_eq!(code, 1, "{said}");
    assert!(said["error"].as_str().unwrap().contains("claude-code"));
    assert_eq!(home.pair_of("gemini").0, new.url);
    std::fs::remove_file(home.0.join(AT_HANDSHAKE)).unwrap();
    assert_eq!(run_apart(&home, None, &run), 0);
    assert_eq!(
        home.pair_of("claude-code"),
        (new.url.clone(), String::new())
    );
}

/// Codex does not answer about a project that has settings: they may name a part
/// of a connection, so Codex stays, also when the project is new after a write.
#[test]
fn codex_stays_while_it_does_not_answer_about_a_project() {
    for late in [false, true] {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let project = home.0.join("work");
        std::fs::create_dir_all(&project).unwrap();
        let trusted = json!({project.to_str().unwrap(): {"trust_level": "trusted"}});
        std::fs::write(home.0.join(".codex").join(TRUSTED), trusted.to_string()).unwrap();
        let file = project.join(".codex").join("config.toml");
        let half = config_toml(&json!({URL_KEY: old.url}), &json!([]));
        let text = format!("{SILENT}{half}");
        if late {
            let seen = home.0.join(".claude/settings.json");
            let between = json!({"seen": seen, "text_there": new.url, "file": file, "text": text});
            std::fs::write(home.0.join(BETWEEN), between.to_string()).unwrap();
        } else {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
        }
        let go = [&new.url, "--yes", "--leaving", &old.url];
        let (code, said) = report(&home, &go);
        assert!(file.exists(), "late {late}: nobody wrote it");
        for (place, url, _) in home.pairs() {
            let stays = place.starts_with("codex");
            assert_eq!(url == old.url, stays, "late {late}, {place}: {said}");
        }
        assert_eq!(code, if late { 1 } else { 5 }, "late {late}: {said}");
        let error = said["error"].as_str().unwrap();
        assert!(
            error.contains(project.to_str().unwrap()),
            "late {late}: {error}"
        );
        std::fs::remove_file(&file).unwrap();
        let _ = std::fs::remove_file(home.0.join(BETWEEN));
        assert_eq!(run_apart(&home, None, &go), 0, "late {late}");
        // At the address already, Codex has nothing to wait for.
        std::fs::write(&file, format!("{SILENT}{half}")).unwrap();
        assert_eq!(run_apart(&home, None, &go), 0, "late {late}");
    }
}

/// One entry stays, because it takes its address from a variable: no run says
/// that every place names the bank.
#[test]
fn a_run_does_not_say_every_place_when_one_stays() {
    let (old, new) = both_banks();
    let home = Home::at(&old.url);
    home.gemini(json!({URL_KEY: "${BANK}", FILE_KEY: "x.token"}));
    let there = [&new.url, "--yes", "--leaving", &old.url];
    let (code, said) = report(&home, &there);
    assert_eq!(code, 0, "{said}");
    assert!(!said.to_string().contains("every place names"), "{said}");
    let given = home.0.join("given.token");
    crate::board::state::atomic_create(&given, b"t-given").unwrap();
    let run = [&new.url, "--yes", "--token-file", given.to_str().unwrap()];
    new.shown.lock().unwrap().tokens.insert("t-given".into());
    let own = std::fs::read_to_string(home.pair_of("the schedule").1).unwrap();
    new.shown.lock().unwrap().board = Some((BTreeSet::from([own]), NOT_LET_IN[0]));
    assert_eq!(report(&home, &run).0, 0);
    let (code, said) = report(&home, &run);
    assert_eq!(code, 0, "{said}");
    let notes = said["notes"].to_string();
    assert!(notes.contains("nothing else to write"), "{notes}");
    assert!(!notes.contains("every place"), "{notes}");
}

/// With names of the user's own for the top of a project, Codex counts settings
/// in folders below a trusted one that is no repository, and in a repository
/// inside it.
#[test]
fn codex_stays_for_a_folder_below_a_top_that_the_user_marks() {
    for (marked, inside) in [(true, false), (true, true), (false, false)] {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let codex = home.0.join(".codex");
        let project = home.0.join("work");
        std::fs::create_dir_all(project.join(".hg")).unwrap();
        let below = project.join("part").join("below");
        std::fs::create_dir_all(below.join(".codex")).unwrap();
        if inside {
            repository(&project.join("part"), &home.0.join("fix"));
        }
        if marked {
            std::fs::write(codex.join(MARKERS), json!([".hg"]).to_string()).unwrap();
        }
        let trusted = json!({project.to_str().unwrap(): {"trust_level": "trusted"}});
        std::fs::write(codex.join(TRUSTED), trusted.to_string()).unwrap();
        let file = below.join(".codex/config.toml");
        let half = config_toml(&json!({URL_KEY: old.url}), &json!([]));
        std::fs::write(&file, half).unwrap();
        let go = [&new.url, "--yes", "--leaving", &old.url];
        let (code, said) = report(&home, &go);
        let case = format!("marked {marked}, inside {inside}: {said}");
        assert_eq!(code, if marked { 5 } else { 0 }, "{case}");
        assert_eq!(home.pair_of("codex").0 == old.url, marked, "{case}");
        if marked {
            let error = said["error"].as_str().unwrap();
            assert!(error.contains(below.to_str().unwrap()), "{case}");
            std::fs::remove_file(file).unwrap();
            assert_eq!(run_apart(&home, None, &go), 0);
            assert_eq!(home.pair_of("codex").0, new.url);
        }
    }
}

mod a_command_for_what_is_held_up_brings_the_login_of_the_run {
    super::in_parts!(a_command_for_what_is_held_up_brings_the_login_of_the_run: one two);
}
/// Codex stays while a project takes a half from its entry: the command that is
/// named brings the login that this run was given, or a code that is not used
/// yet, so that it finishes the job as it is printed.
fn a_command_for_what_is_held_up_brings_the_login_of_the_run(part: usize, of: usize) {
    let cases = [
        ("token-file", false),
        ("token-file", true),
        ("code", false),
        ("code", true),
    ]
    .map(|(how, dry)| ["codex", "all"].map(|client| (how, dry, client)));
    for (how, dry, client) in part_of(cases.concat(), part, of) {
        let (old, new) = (both_banks().0, bank("ffeeddccbbaa9988", &["t-given"]));
        let home = Home::at(&old.url);
        let project = home.0.join("work");
        std::fs::create_dir_all(project.join(".codex")).unwrap();
        let trusted = json!({project.to_str().unwrap(): {"trust_level": "trusted"}});
        std::fs::write(home.0.join(".codex").join(TRUSTED), trusted.to_string()).unwrap();
        let file = project.join(".codex/config.toml");
        let half = config_toml(&json!({URL_KEY: old.url}), &json!([]));
        std::fs::write(&file, half).unwrap();
        let given = home.0.join("given.token");
        crate::board::state::atomic_create(&given, b"t-given").unwrap();
        let mut run = vec![new.url.as_str(), "--client", client, "--yes"];
        run.extend(if how == "code" {
            ["--code", "ABCD-EFGH-JKMN"]
        } else {
            ["--token-file", given.to_str().unwrap()]
        });
        if dry {
            run.push("--dry-run");
        }
        let case = format!("{how}, dry {dry}, {client}");
        let (_, said) = report(&home, &run);
        let mut words = command_of(&said);
        // Its code was used when another app went.
        let used = how == "code" && client == "all" && !dry;
        assert_eq!(
            words.contains(&"--read-code".to_owned()),
            how == "code" && !used,
            "{case}: {said}"
        );
        std::fs::remove_file(&file).unwrap();
        if let Some(place) = words.iter().position(|word| word == "--read-code") {
            // The code comes on a pipe there.
            words.splice(place..=place, ["--code".into(), "ABCD-EFGH-JKMN".into()]);
        }
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        let (code, said) = report(&home, &words);
        assert_eq!(code, 0, "{case}: {words:?} {said}");
        assert_eq!(home.pair_of("codex").0, new.url, "{case}");
    }
}

/// A folder that nobody had when the plan was made counts as well: it is
/// searched for again directly before the writes.
#[test]
fn a_folder_that_is_new_after_the_plan_counts_as_well() {
    for codex in [false, true] {
        let (old, new) = both_banks();
        let home = Home::at(&old.url);
        let main = home.0.join("work");
        repository(&main, &home.0.join("fix"));
        let listed = json!({main.to_str().unwrap(): {"trust_level": "trusted"}});
        let later = home.0.join("fix").join("later");
        let (file, text) = if codex {
            std::fs::write(home.0.join(".codex").join(TRUSTED), listed.to_string()).unwrap();
            let half = config_toml(&json!({URL_KEY: old.url}), &json!([]));
            (later.join(".codex/config.toml"), half)
        } else {
            let config = home.0.join(".claude.json");
            let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
            data["projects"] = listed;
            std::fs::write(&config, data.to_string()).unwrap();
            let half = json!({"env": {URL_KEY: old.url}}).to_string();
            (later.join(".claude/settings.json"), half)
        };
        new.shown.lock().unwrap().before_the_writes = Some(Box::new(move || {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }));
        let stays = if codex {
            "codex"
        } else {
            "claude-code's hooks"
        };
        let (code, said) = report(&home, &[&new.url, "--yes", "--leaving", &old.url]);
        assert_eq!(code, 1, "{stays}: {said}");
        let error = said["error"].as_str().unwrap();
        assert!(error.contains(later.to_str().unwrap()), "{stays}: {error}");
        for (place, url, _) in home.pairs() {
            let same = if codex {
                place.starts_with(stays)
            } else {
                place == stays
            };
            assert_eq!(url == old.url, same, "{place}: {said}");
        }
    }
}

/// A bank that asks for no login gets none from Codex either, when a project
/// has it pass one on; also when it does so after the plan was shown.
#[test]
fn codex_stays_while_a_project_passes_a_login_on_to_an_open_bank() {
    for late in [false, true] {
        let (old, new) = (both_banks().0, bank("0f0f0f0f0f0f0f0f", &[]));
        new.shown.lock().unwrap().open = true;
        let home = Home::at(&old.url);
        let project = home.0.join("work");
        std::fs::create_dir_all(project.join(".codex")).unwrap();
        let trusted = json!({project.to_str().unwrap(): {"trust_level": "trusted"}});
        std::fs::write(home.0.join(".codex").join(TRUSTED), trusted.to_string()).unwrap();
        let file = project.join(".codex/config.toml");
        let text = config_toml(&json!({}), &json!([TOKEN_KEY]));
        if late {
            let file = file.clone();
            // A bank without logins is not asked about its board.
            let later = json!({"file": file, "text": text}).to_string();
            std::fs::write(home.0.join(AT_HANDSHAKE), later).unwrap();
        } else {
            std::fs::write(&file, text).unwrap();
        }
        let before = home.pair_of("codex");
        // Windows has a login for the others here.
        let run = [&new.url, "--yes", "--client", "codex"];
        let (_, said) = report(&home, &run);
        assert_eq!(home.pair_of("codex"), before, "late {late}: {said}");
        let error = said["error"].as_str().unwrap();
        for part in ["`env_vars`", project.to_str().unwrap()] {
            assert!(error.contains(part), "late {late}: {error}");
        }
        std::fs::remove_file(file).unwrap();
        let _ = std::fs::remove_file(home.0.join(AT_HANDSHAKE));
        assert_eq!(run_apart(&home, None, &run), 0, "{late}");
        assert_eq!(home.pair_of("codex"), (new.url.clone(), String::new()));
    }
}
