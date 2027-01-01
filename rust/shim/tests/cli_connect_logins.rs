//! `connect <address>` with every app's login, as the real client runs it: a
//! throwaway home with all the apps in it, and banks that write down each
//! token they are sent. Every command that a run prints is run again here,
//! word for word.
mod common;

use common::cli::cleared_command;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};

const URL: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
const FILE: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
const TOKEN: &str = "PSEUDOLIFE_MCP_TOKEN";
const ONE: &str = "00112233445566aa";
const TWO: &str = "ffeeddccbbaa9988";
/// The apps, each with its token at the bank it starts from.
const APPS: [(&str, &str); 4] = [
    ("claude-code", "t-claude"),
    ("claude-desktop", "t-desktop"),
    ("gemini", "t-gemini"),
    ("antigravity", "t-antigravity"),
];
const ALL: [&str; 4] = ["t-claude", "t-desktop", "t-gemini", "t-antigravity"];

/// `connect --yes` changes the Windows User-scope variables and the scheduled
/// tasks it finds, and these runs meet the real registry and Task Scheduler:
/// never on a host that has either.
fn refuse_a_host_that_is_connected() {
    #[cfg(windows)]
    {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let found = |program: &str, args: &[&str]| {
            std::process::Command::new(system.join(program))
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        for key in [
            r"HKCU\Environment",
            r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ] {
            assert!(!found("reg.exe", &["query", key, "/v", URL]), "{key}");
        }
        for task in ["Pseudolife Unattended Update", "Pseudolife Client Update"] {
            assert!(!found("schtasks.exe", &["/Query", "/TN", task]), "{task}");
        }
    }
}

// -- a bank -------------------------------------------------------------------

#[derive(Default)]
struct Shown {
    /// Its fingerprint; `None` while it is still starting.
    id: Option<&'static str>,
    open: bool,
    tokens: BTreeSet<String>,
    /// The hashes of the tokens that pairings brought.
    paired: BTreeSet<String>,
    seen: BTreeSet<String>,
    requests: usize,
    /// It takes a pairing, and its answer is lost.
    loses_the_answer: bool,
    /// The pairing itself is lost on the way.
    loses_the_code: bool,
    /// The name it gives this computer.
    called: Option<&'static str>,
    /// Runs at the board check, the last request before the writes.
    before_the_writes: Option<Box<dyn FnMut() + Send>>,
}

/// A bank on this computer that answers all that `connect` asks.
struct Bank {
    url: String,
    shown: Arc<Mutex<Shown>>,
}

fn answer(id: &Value, method: &str) -> Value {
    let result = match method {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "pseudolife-memory", "version": "0.0.0-fixture"},
            "instructions": "Fixture daemon instructions.",
        }),
        "tools/list" => json!({"tools": [
            {"name": "memory_search", "description": "Search.", "inputSchema": {"type": "object"}},
        ]}),
        _ => json!({}),
    };
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn serve(stream: std::net::TcpStream, shown: &Mutex<Shown>) -> std::io::Result<()> {
    let mut stream = stream;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace().map(str::to_owned);
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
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
    reader.read_exact(&mut body)?;
    let hash: String = Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut extra = "";
    let (status, body) = {
        let mut bank = shown.lock().unwrap();
        bank.requests += 1;
        if !token.is_empty() {
            bank.seen.insert(token.clone());
        }
        let allowed = bank.open || bank.tokens.contains(&token) || bank.paired.contains(&hash);
        if path == "/health" {
            let health = json!({"status": "ok", "auth": !bank.open, "version": "0.0.0-fixture",
                                "bank": bank.id});
            (200, health.to_string())
        } else if path == "/api/pair" {
            if bank.loses_the_code {
                return Ok(());
            }
            let sent: Value = serde_json::from_slice(&body).unwrap_or_default();
            bank.paired
                .insert(sent["token_sha256"].as_str().unwrap_or_default().to_owned());
            if bank.loses_the_answer {
                return Ok(());
            }
            let name = bank.called.unwrap_or("laptop");
            let paired = json!({"principal": name, "tier": "writer", "bank": "b1"});
            (200, paired.to_string())
        } else if !allowed {
            (401, json!({"error": "unauthorized"}).to_string())
        } else if path.starts_with("/api/hook/coordination-start") {
            if let Some(hook) = bank.before_the_writes.as_mut() {
                hook();
            }
            extra = "x-pl-board: on\r\n";
            (200, "check-in".to_owned())
        } else if path.starts_with("/api/facts") {
            (200, json!({"entries": []}).to_string())
        } else if path.starts_with("/api/episode") {
            (200, json!({"episodes": []}).to_string())
        } else if path.starts_with("/mcp") && method == "POST" {
            let message: Value = serde_json::from_slice(&body).unwrap_or_default();
            extra = "mcp-session-id: fixture\r\n";
            match (message.get("id"), message["method"].as_str()) {
                (Some(id), Some(method)) => (200, answer(id, method).to_string()),
                _ => (202, String::new()),
            }
        } else {
            (405, String::new())
        }
    };
    write!(
        stream,
        "HTTP/1.1 {status} X\r\n{extra}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn bank(id: Option<&'static str>, tokens: &[&str]) -> Bank {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let shown = Arc::new(Mutex::new(Shown {
        id,
        tokens: tokens.iter().map(|token| (*token).to_owned()).collect(),
        ..Shown::default()
    }));
    let state = Arc::clone(&shown);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let state = Arc::clone(&state);
            std::thread::spawn(move || {
                let _ = serve(stream, &state);
            });
        }
    });
    Bank { url, shown }
}

/// An address where nothing answers. A port that was free a moment ago would
/// not do: the bank of a test beside this one may get it.
fn nobody() -> String {
    "http://127.0.0.1:9".to_owned()
}

impl Bank {
    /// Every token it was sent.
    fn saw(&self) -> Vec<String> {
        self.shown.lock().unwrap().seen.iter().cloned().collect()
    }
    fn forget(&self) {
        self.shown.lock().unwrap().seen.clear();
    }
    fn set(&self, change: impl FnOnce(&mut Shown)) {
        change(&mut self.shown.lock().unwrap());
    }
}

// -- a home -------------------------------------------------------------------

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        refuse_a_host_that_is_connected();
        let path = std::env::temp_dir().join(format!("connect-logins-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(path.join("cwd")).unwrap();
        // Windows and macOS spell their temporary folder through links.
        let path = fs::canonicalize(&path).unwrap();
        let shown = path.to_str().unwrap();
        Self(PathBuf::from(shown.strip_prefix(r"\\?\").unwrap_or(shown)))
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        self.run_from(&[], args, stdin)
    }

    /// `run` from a shell with these variables.
    fn run_from(&self, shell: &[(&str, &str)], args: &[&str], stdin: &str) -> Output {
        let mut command = cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")));
        let home = &self.0;
        let mut child = command
            .current_dir(home.join("cwd"))
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("APPDATA", home.join("AppData").join("Roaming"))
            .env("LOCALAPPDATA", home.join("AppData").join("Local"))
            .env("CODEX_HOME", home.join(".codex"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local").join("share"))
            // The containers of the host that runs this test are not asked.
            .env("PSEUDOLIFE_DOCKER", home.join("no-docker"))
            .envs(shell.iter().copied())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that asks for nothing can end before this is written.
        match child.stdin.take().unwrap().write_all(stdin.as_bytes()) {
            Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
            written => written.unwrap(),
        }
        // A run that does not end is a failure, not a test that hangs.
        fn all(mut from: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                from.read_to_end(&mut bytes).unwrap();
                bytes
            })
        }
        let (stdout, stderr) = (
            all(child.stdout.take().unwrap()),
            all(child.stderr.take().unwrap()),
        );
        let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() > end {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{args:?} did not end");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        Output {
            status,
            stdout: stdout.join().unwrap(),
            stderr: stderr.join().unwrap(),
        }
    }

    fn connect(&self, url: &str, args: &[&str]) -> Output {
        let mut argv = vec!["connect", url];
        argv.extend(args);
        self.run(&argv, "")
    }

    /// A command as a run printed it, word for word, with a pairing code on
    /// stdin for the one that reads it.
    fn literally(&self, command: &str) -> Output {
        let words: Vec<&str> = command
            .split_whitespace()
            .map(|word| word.trim_matches(['"', '\'']))
            .collect();
        assert_eq!(words[0], "pseudolife-mcp", "{command}");
        self.run(&words[1..], "ABCD-EFGH-JKMN\n")
    }

    fn token(&self, name: &str, token: &str) -> String {
        let path = self.0.join(".pseudolife-mcp").join(name);
        let shown = path.to_str().unwrap().to_owned();
        let args = [
            "installer",
            "credentials",
            "write-token-file",
            "--path",
            &shown,
        ];
        let output = self.run(&args, token);
        assert!(output.status.success(), "{output:?}");
        shown
    }

    fn config(&self, app: &str) -> PathBuf {
        self.0.join(match app {
            "claude-code" => ".claude.json",
            "claude-desktop" if cfg!(windows) => {
                r"AppData\Roaming\Claude\claude_desktop_config.json"
            }
            "claude-desktop" if cfg!(target_os = "macos") => {
                "Library/Application Support/Claude/claude_desktop_config.json"
            }
            "claude-desktop" => ".config/Claude/claude_desktop_config.json",
            "gemini" => ".gemini/settings.json",
            _ => ".gemini/config/mcp_config.json",
        })
    }

    fn write(&self, path: &Path, data: &Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec_pretty(data).unwrap()).unwrap();
    }

    /// The app's registration with these variables.
    fn register(&self, app: &str, env: Value) {
        let server = if app == "claude-desktop" {
            "pseudolife-desktop"
        } else {
            "pseudolife-memory"
        };
        let entry = json!({"command": "pseudolife-mcp", "args": [], "env": env});
        let other =
            json!({"command": "other", "env": {URL: "http://other.example:1", FILE: "/mine"}});
        self.write(
            &self.config(app),
            &json!({"kept": [1, 2.5], "mcpServers": {"other": other, server: entry}}),
        );
    }

    fn settings(&self) -> PathBuf {
        self.0.join(".claude").join("settings.json")
    }

    /// Every app at `url`, each with its own login in a file that earlier
    /// setups wrote; Claude Code's hooks have the same one.
    fn all_at(url: &str) -> Self {
        let home = Self::new();
        for (app, token) in APPS {
            let file = home.token(&format!("{app}.token"), token);
            home.register(app, json!({URL: url, FILE: file}));
            if app == "claude-code" {
                home.write(&home.settings(), &json!({"env": {URL: url, FILE: file}}));
            }
        }
        home
    }

    fn env(&self, app: &str) -> Value {
        let data: Value = serde_json::from_slice(&fs::read(self.config(app)).unwrap()).unwrap();
        let servers = &data["mcpServers"];
        servers["pseudolife-desktop"]
            .as_object()
            .or(servers["pseudolife-memory"].as_object())
            .unwrap()["env"]
            .clone()
    }

    /// The address an app's entry names and the token it would send there.
    fn at(&self, app: &str) -> (String, String) {
        let env = self.env(app);
        let token = env[FILE].as_str().map_or_else(
            || env[TOKEN].as_str().unwrap_or("").to_owned(),
            |file| fs::read_to_string(file).unwrap_or_else(|why| format!("{file}: {why}")),
        );
        (env[URL].as_str().unwrap_or("").to_owned(), token)
    }

    /// Every app is at `url` with its own token, in the folder of that bank.
    #[track_caller]
    fn all_moved(&self, url: &str) {
        let banks = self.0.join(".pseudolife-mcp").join("banks");
        for (app, token) in APPS {
            assert_eq!(self.at(app), (url.to_owned(), token.to_owned()), "{app}");
            let file = PathBuf::from(self.env(app)[FILE].as_str().unwrap());
            assert!(file.starts_with(&banks), "{app}: {file:?}");
            assert_eq!(
                file.file_name().unwrap().to_str(),
                Some(&*format!("{app}.token"))
            );
        }
        let settings: Value = serde_json::from_slice(&fs::read(self.settings()).unwrap()).unwrap();
        assert_eq!(settings["env"][URL], url);
        assert_eq!(settings["env"][FILE], self.env("claude-code")[FILE]);
    }

    /// Every file but the locks.
    fn tree(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if !path.to_string_lossy().ends_with(".lock") {
                    out.insert(path.clone(), fs::read(&path).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.0, &mut out);
        out
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn out(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}
fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
}
#[track_caller]
fn exits(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "\nstdout: {}\nstderr: {}",
        out(output),
        err(output)
    );
}

/// The one command in what a run printed: the text from it to the line's end.
#[track_caller]
fn command(output: &Output) -> String {
    let text = format!("{}{}", out(output), err(output));
    let found: Vec<&str> = text
        .lines()
        .filter_map(|line| line.rfind("pseudolife-mcp connect ").map(|at| &line[at..]))
        .collect();
    assert_eq!(found.len(), 1, "one command in: {text}");
    found[0].to_owned()
}

// -- the same bank, or one that looks the same ---------------------------------

/// Two banks show the same fingerprint, as a restored copy of a bank does.
/// The copy gets no login unless somebody says that it is the bank.
#[test]
fn a_bank_that_looks_the_same_gets_no_login_until_somebody_says_so() {
    let bank_here = bank(Some(ONE), &ALL);
    let copy = bank(Some(ONE), &ALL);
    let home = Home::all_at(&bank_here.url);
    let before = home.tree();
    let runs: [&[&str]; 6] = [
        &[],
        &["--yes"],
        &["--dry-run"],
        &["--json"],
        &["--yes", "--json"],
        &["--client", "gemini,antigravity", "--yes"],
    ];
    for args in runs {
        let output = home.connect(&copy.url, args);
        exits(&output, if args == ["--dry-run"] { 0 } else { 4 });
        assert_eq!(copy.saw(), Vec::<String>::new(), "{args:?}");
        assert_eq!(bank_here.saw(), Vec::<String>::new(), "{args:?}");
        assert_eq!(home.tree(), before, "{args:?}");
        let named = if args.contains(&"--json") {
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(
                report["error"]
                    .as_str()
                    .unwrap()
                    .contains("looks like the same bank as")
            );
            assert_eq!(report["exit"], 4);
            report["command"].as_str().unwrap().to_owned()
        } else {
            command(&output)
        };
        let clients = if args.contains(&"--client") {
            " --client gemini,antigravity"
        } else {
            ""
        };
        assert_eq!(
            named,
            format!(
                "pseudolife-mcp connect {} --leaving {}{clients} --yes",
                copy.url, bank_here.url
            ),
            "{args:?}"
        );
    }
    let asked = home.connect(&copy.url, &["--yes"]);
    assert!(
        err(&asked).contains("--yes does not say whether it is.")
            && err(&asked).contains("Nothing was sent and nothing was changed."),
        "{asked:?}"
    );
    // Said so, by the command that was printed.
    let done = home.literally(&command(&asked));
    exits(&done, 0);
    home.all_moved(&copy.url);
    let mut all: Vec<String> = ALL.iter().map(|token| (*token).to_owned()).collect();
    all.sort();
    assert_eq!(copy.saw(), all);
    // The files the apps had before are still there: an open session goes on.
    for (app, token) in APPS {
        let file = home.0.join(".pseudolife-mcp").join(format!("{app}.token"));
        assert_eq!(fs::read_to_string(file).unwrap(), token);
    }
    // The same command again changes nothing, and says so.
    let (tree, again) = (home.tree(), home.literally(&command(&asked)));
    exits(&again, 0);
    assert!(
        out(&again).contains(&format!(
            "every place already names {}; nothing to write",
            copy.url
        )),
        "{again:?}"
    );
    assert_eq!(home.tree(), tree);
}

/// The bank moved, nothing answers at the old address, and no fingerprint of it
/// was noted: `--leaving` needs none.
#[test]
fn a_bank_at_a_new_address_takes_every_app_along() {
    let old = nobody();
    let new = bank(Some(ONE), &ALL);
    let home = Home::all_at(&old);
    // Nobody can tell whether it is the same bank, so it is not called that.
    let unknown = home.connect(&new.url, &["--yes"]);
    exits(&unknown, 4);
    assert!(new.saw().is_empty());
    assert!(
        err(&unknown).contains(&format!("{old} does not answer"))
            && err(&unknown).contains(&format!("add --leaving {old} to your command")),
        "{unknown:?}"
    );
    let done = home.connect(&new.url, &["--yes", "--leaving", &old]);
    exits(&done, 0);
    home.all_moved(&new.url);
    assert!(
        out(&done).contains(&format!(
            "  gemini goes to {} with its login from {old}\n",
            new.url
        )),
        "{done:?}"
    );
}

/// After a change of port an installer names the command that moves the apps.
/// An app of another bank stays there, also when the installer has stored a
/// login of this bank for it, and the others move before and after that.
#[test]
fn the_command_of_an_installer_leaves_an_app_of_another_bank_there() {
    for stored in [true, false] {
        let (old, new) = (nobody(), bank(Some(ONE), &[&ALL[..], &["t-own"]].concat()));
        let other = bank(Some(TWO), &["t-other"]);
        let home = Home::all_at(&old);
        let file = home.token("other.token", "t-other");
        home.register("claude-code", json!({URL: other.url, FILE: file}));
        home.write(
            &home.settings(),
            &json!({"env": {URL: other.url, FILE: file}}),
        );
        let port = new.url.rsplit(':').next().unwrap().parse().unwrap();
        common::docker::stand_in(&home.0, port, Some(ONE));
        let docker = common::docker::environment(&home.0);
        let mut shell: Vec<(&str, &str)> = docker
            .iter()
            .map(|(name, value)| (*name, value.to_str().unwrap()))
            .collect();
        shell.push(("PSEUDOLIFE_INSTALLER_TOKEN", "t-own"));
        let step = |app: &str, url: &str| {
            let words = ["--principal", app, "--daemon-url", url];
            let words = [&["installer", "credentials", "bank-login"], &words[..]].concat();
            home.run_from(&shell, &words, "")
        };
        let refused = out(&step("gemini", &old));
        let (_, named) = refused.split_once("also run ").unwrap();
        let (named, _) = named.split_once(", which moves").unwrap();
        if stored {
            for (app, _) in APPS {
                exits(&step(app, &new.url), 0);
            }
        }
        let done = home.literally(named);
        exits(&done, 0);
        for (app, _) in APPS {
            let place = home.at(app);
            if app == "claude-code" {
                assert_eq!(place, (other.url.clone(), "t-other".into()), "{named}");
            } else {
                assert_eq!(place.0, new.url, "{app}: {named}");
            }
        }
        let settings: Value = serde_json::from_slice(&fs::read(home.settings()).unwrap()).unwrap();
        assert_eq!(settings["env"], json!({URL: other.url, FILE: file}));
    }
}

// -- another bank ---------------------------------------------------------------

/// Another bank with a code, the way back, and there again: only the code is
/// ever typed.
#[test]
fn a_code_connects_every_app_and_the_ways_back_and_forth_need_nothing() {
    let (one, two) = (bank(Some(ONE), &ALL), bank(Some(TWO), &[]));
    let home = Home::all_at(&one.url);
    let missing = home.connect(&two.url, &["--yes"]);
    exits(&missing, 4);
    assert!(two.saw().is_empty(), "{:?}", two.saw());
    assert!(
        err(&missing).contains("is another bank than"),
        "{missing:?}"
    );
    let named = command(&missing);
    assert_eq!(
        named,
        format!("pseudolife-mcp connect {} --read-code --yes", two.url)
    );
    exits(&home.literally(&named), 0);
    let banks = home.0.join(".pseudolife-mcp").join("banks");
    let mut tokens = BTreeSet::new();
    for (app, _) in APPS {
        let (url, token) = home.at(app);
        assert_eq!(url, two.url, "{app}");
        assert!(Path::new(home.env(app)[FILE].as_str().unwrap()).starts_with(&banks));
        tokens.insert(token);
    }
    assert_eq!(tokens.len(), 1, "one code is one login");
    // Only that login lies there: nothing is left of the pairing itself.
    let folder = PathBuf::from(home.env("gemini")[FILE].as_str().unwrap());
    let names: BTreeSet<String> = fs::read_dir(folder.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".token"))
        .collect();
    assert_eq!(names, APPS.map(|(app, _)| format!("{app}.token")).into());

    // Back and forth: each login was kept for its own bank.
    for url in [&one.url, &two.url, &one.url] {
        let there = home.connect(url, &["--yes"]);
        exits(&there, 0);
        assert!(
            out(&there).contains(&format!(
                "  gemini goes to {url} with the login stored for it\n"
            )),
            "{there:?}"
        );
        for (app, _) in APPS {
            assert_eq!(&home.at(app).0, url, "{app}");
        }
    }
    home.all_moved(&one.url);
}

/// Another bank was at the new address before. The logins stored for it are
/// tried first and refused, and the word that the bank is there now counts.
#[test]
fn a_login_of_the_bank_that_was_there_before_holds_nobody_back() {
    let (one, two) = (bank(Some(ONE), &ALL), bank(Some(TWO), &[]));
    let home = Home::all_at(&one.url);
    let paired = home.connect(&two.url, &["--code", "ABCD-EFGH-JKMN", "--yes"]);
    exits(&paired, 0);
    exits(&home.connect(&one.url, &["--yes"]), 0);
    home.all_moved(&one.url);
    // The first bank takes the address of the second one.
    two.set(|shown| {
        shown.id = Some(ONE);
        shown.tokens = ALL.iter().map(|token| (*token).to_owned()).collect();
        shown.paired.clear();
    });
    two.forget();
    let before = home.tree();
    let unsaid = home.connect(&two.url, &["--yes"]);
    exits(&unsaid, 4);
    assert_eq!(home.tree(), before);
    assert!(
        ALL.iter()
            .all(|token| !two.saw().contains(&(*token).to_owned())),
        "{:?}",
        two.saw()
    );
    assert!(
        err(&unsaid).contains(&format!(
            "If it is the same bank at a new address, add --leaving {} to your command.",
            one.url
        )),
        "{unsaid:?}"
    );
    let said = home.connect(&two.url, &["--yes", "--leaving", &one.url]);
    exits(&said, 0);
    for (app, token) in APPS {
        assert_eq!(home.at(app), (two.url.clone(), token.to_owned()), "{app}");
        // The refused login stays: its bank can come back to that address.
        let file = PathBuf::from(home.env(app)[FILE].as_str().unwrap());
        assert_eq!(
            file.file_name().unwrap(),
            format!("{app}-2.token").as_str(),
            "{file:?}"
        );
        let earlier = file.with_file_name(format!("{app}.token"));
        assert!(before.contains_key(&earlier), "{earlier:?}");
        assert_eq!(fs::read(&earlier).unwrap(), before[&earlier]);
    }
    assert!(
        out(&said).contains(&format!(
            "  gemini goes to {} with its login from {}\n",
            two.url, one.url
        )),
        "{said:?}"
    );
    let again = home.connect(&two.url, &["--yes"]);
    exits(&again, 0);
    assert!(out(&again).contains("nothing to write"), "{again:?}");
}

/// `--leaving` between two banks that show different fingerprints is asked
/// about once more, and nobody is there to answer.
#[test]
fn an_old_address_of_another_bank_is_not_taken_at_its_word() {
    let (one, two) = (bank(Some(ONE), &ALL), bank(Some(TWO), &ALL));
    let home = Home::all_at(&one.url);
    let before = home.tree();
    for args in [
        &["--yes", "--leaving", &one.url][..],
        &["--leaving", &one.url],
    ] {
        let output = home.connect(&two.url, args);
        exits(&output, 4);
        assert!(two.saw().is_empty(), "{:?}", two.saw());
        assert_eq!(home.tree(), before);
        assert!(
            err(&output).contains(&format!("{} shows another bank than {}", two.url, one.url)),
            "{output:?}"
        );
        assert!(command(&output).contains(" --read-code"), "{output:?}");
    }
}

/// Another bank answers at the old address now. What was noted there about the
/// earlier one does not speak for it, also when the old address is named.
#[test]
fn another_bank_at_the_old_address_is_not_the_one_that_was_noted_there() {
    let (one, two) = (bank(Some(ONE), &ALL), bank(Some(ONE), &ALL));
    let home = Home::all_at(&two.url);
    // The note is made with the logins.
    exits(
        &home.connect(&one.url, &["--yes", "--leaving", &two.url]),
        0,
    );
    one.set(|shown| shown.id = Some(TWO));
    let third = bank(Some(ONE), &ALL);
    let before = home.tree();
    for args in [&["--yes"][..], &["--yes", "--leaving", &one.url]] {
        let output = home.connect(&third.url, args);
        exits(&output, 4);
        assert!(third.saw().is_empty(), "{:?}", third.saw());
        assert_eq!(home.tree(), before);
        assert!(command(&output).contains(" --read-code"), "{output:?}");
    }
}

/// `--dry-run` names what the real run names, also where the old address is
/// given and shows another bank, and where only one of two is given.
#[test]
fn a_dry_run_names_the_command_of_the_real_run() {
    let (one, two) = (bank(Some(ONE), &ALL), bank(Some(TWO), &ALL));
    let home = Home::all_at(&one.url);
    let same = |to: &str, args: &[&str]| {
        let dry = home.connect(to, &[args, &["--dry-run"]].concat());
        let real = home.connect(to, args);
        exits(&dry, 0);
        exits(&real, 4);
        assert_eq!(command(&dry), command(&real));
        real
    };
    same(&two.url, &["--yes", "--leaving", &one.url]);
    same(&two.url, &["--yes"]);
    let copy = bank(Some(ONE), &ALL);
    same(&copy.url, &["--yes"]);
    // The apps are somewhere else than the address that was given.
    let real = same(&copy.url, &["--yes", "--leaving", "http://127.0.0.1:7"]);
    assert!(
        err(&real).contains(&format!("add --leaving {} to your command", one.url)),
        "{real:?}"
    );
}

/// One code for one app: the others stay where they are.
#[test]
fn a_named_app_moves_alone() {
    let (one, two) = (bank(Some(ONE), &ALL), bank(Some(TWO), &[]));
    let home = Home::all_at(&one.url);
    let done = home.connect(
        &two.url,
        &[
            "--client",
            "antigravity",
            "--code",
            "ABCD-EFGH-JKMN",
            "--yes",
        ],
    );
    exits(&done, 0);
    for (app, token) in APPS {
        if app == "antigravity" {
            assert_eq!(home.at(app).0, two.url);
        } else {
            assert_eq!(home.at(app), (one.url.clone(), token.to_owned()), "{app}");
        }
    }
}

// -- an app that cannot go --------------------------------------------------------

/// One login is not accepted at the new address. The others move, that app
/// keeps its whole entry, and one command finishes it.
#[test]
fn an_app_whose_login_is_refused_stays_whole_and_the_others_move() {
    let old = bank(Some(ONE), &ALL);
    let new = bank(Some(ONE), &["t-claude", "t-desktop", "t-antigravity"]);
    let home = Home::all_at(&old.url);
    let gemini = fs::read(home.config("gemini")).unwrap();
    let partly = home.connect(&new.url, &["--yes", "--leaving", &old.url]);
    exits(&partly, 5);
    assert_eq!(fs::read(home.config("gemini")).unwrap(), gemini);
    for (app, token) in APPS.iter().filter(|(app, _)| *app != "gemini") {
        assert_eq!(
            home.at(app),
            (new.url.clone(), (*token).to_owned()),
            "{app}"
        );
    }
    let named = command(&partly);
    assert_eq!(
        named,
        format!(
            "pseudolife-mcp connect {} --read-code --client gemini --yes",
            new.url
        )
    );
    assert!(
        err(&partly).contains(&format!(
            "gemini stays at {}: {} does not accept its login",
            old.url, new.url
        )),
        "{partly:?}"
    );
    // `doctor` says that the apps are at two addresses, and which is where.
    let doctor = home.run(&["doctor", "--timeout", "3"], "");
    let report: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    let line = report["app_addresses"].as_str().unwrap();
    assert!(
        line.contains(&format!("{}: gemini", old.url)) && line.contains(&format!("{}: ", new.url)),
        "{line}"
    );
    // A second run goes on where this one ended: it names the app that is
    // left, and changes nothing.
    let (tree, second) = (home.tree(), home.connect(&new.url, &["--yes"]));
    exits(&second, 4);
    assert_eq!(home.tree(), tree);
    assert!(
        err(&second).contains(&format!(
            "{} looks like the same bank as {}, for gemini.",
            new.url, old.url
        )),
        "{second:?}"
    );
    let third = home.literally(&command(&second));
    exits(&third, 4);
    assert_eq!(command(&third), named, "{third:?}");
    assert_eq!(home.at("gemini"), (old.url.clone(), "t-gemini".to_owned()));
    exits(&home.literally(&named), 0);
    assert_eq!(home.at("gemini").0, new.url);
    let done = home.connect(&new.url, &["--yes"]);
    exits(&done, 0);
    assert!(out(&done).contains("nothing to write"), "{done:?}");
    let doctor = home.run(&["doctor", "--timeout", "3"], "");
    let report: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert!(report.get("app_addresses").is_none(), "{report}");
}

/// No app can go: nothing is written, and the exit code is the old one.
#[test]
fn a_bank_that_accepts_no_login_changes_nothing() {
    let old = nobody();
    let new = bank(Some(ONE), &[]);
    let home = Home::all_at(&old);
    let before = home.tree();
    let output = home.connect(&new.url, &["--yes", "--leaving", &old]);
    exits(&output, 4);
    assert!(err(&output).contains("Nothing was written."), "{output:?}");
    assert_eq!(home.tree(), before);
    assert_eq!(
        command(&output),
        format!("pseudolife-mcp connect {} --read-code --yes", new.url)
    );
}

/// An app at the bank already whose token file is gone is named with that
/// reason, and the others go on.
#[test]
fn an_app_that_is_there_without_its_file_is_named_with_the_reason() {
    let (old, new) = (nobody(), bank(Some(ONE), &ALL));
    let home = Home::all_at(&old);
    let gone = home.0.join("gone.token").to_str().unwrap().to_owned();
    home.register("gemini", json!({URL: new.url, FILE: gone}));
    let partly = home.connect(&new.url, &["--yes", "--leaving", &old]);
    exits(&partly, 5);
    assert!(
        err(&partly).contains(&format!(
            "gemini stays at {}: its token file {gone} cannot be used",
            new.url
        )),
        "{partly:?}"
    );
    assert_eq!(home.at("antigravity").0, new.url);
}

/// The old token file is gone, or the entry names one that is stored for a
/// third address: neither is used, also when the old address is named.
#[test]
fn a_login_that_is_missing_or_for_a_third_address_is_not_used() {
    let (old, new) = (nobody(), bank(Some(ONE), &ALL));
    let home = Home::all_at(&old);
    fs::remove_file(home.0.join(".pseudolife-mcp/gemini.token")).unwrap();
    // Claude Desktop's file lies in the folder of another address.
    let third = bank(Some(TWO), &["t-third"]);
    let file = home.token("third.token", "t-third");
    let args = ["--client", "claude-desktop", "--token-file", &file, "--yes"];
    exits(&home.connect(&third.url, &args), 0);
    exits(&home.run(&["installer", "app-logins"], ""), 0);
    let stored = home.env("claude-desktop")[FILE].clone();
    home.register("claude-desktop", json!({URL: old, FILE: stored}));

    let output = home.connect(&new.url, &["--yes", "--leaving", &old]);
    exits(&output, 5);
    assert_eq!(new.saw(), ["t-antigravity", "t-claude"]);
    assert_eq!(home.at("gemini").0, old);
    assert_eq!(home.env("claude-desktop"), json!({URL: old, FILE: stored}));
    assert!(
        command(&output).contains(" --client claude-desktop,gemini "),
        "{output:?}"
    );
}

// -- entries of other forms --------------------------------------------------------

/// A bank that asks for no login gets none, and the entry names none.
#[test]
fn a_bank_that_asks_for_no_login_gets_none() {
    let old = nobody();
    let open = bank(Some(TWO), &[]);
    open.set(|bank| bank.open = true);
    let home = Home::all_at(&old);
    home.register(
        "gemini",
        json!({URL: old, TOKEN: "t-gemini", "MINE": "kept"}),
    );
    let done = home.connect(&open.url, &["--yes"]);
    exits(&done, 0);
    assert_eq!(open.saw(), Vec::<String>::new());
    for (app, _) in APPS {
        assert_eq!(home.at(app), (open.url.clone(), String::new()), "{app}");
    }
    assert_eq!(home.env("gemini"), json!({URL: open.url, "MINE": "kept"}));
}

/// A token written into the entry goes into a file, which the entry names from
/// then on, and to another address not without the word either.
#[test]
fn a_token_in_the_entry_itself_goes_along_only_on_the_word() {
    let old = nobody();
    let new = bank(Some(ONE), &["t-written"]);
    let home = Home::new();
    home.register("gemini", json!({URL: old, TOKEN: "t-written"}));
    let before = home.tree();
    exits(&home.connect(&new.url, &["--yes"]), 4);
    assert!(new.saw().is_empty());
    assert_eq!(home.tree(), before);
    exits(&home.connect(&new.url, &["--yes", "--leaving", &old]), 0);
    assert!(home.env("gemini")[TOKEN].is_null());
    assert_eq!(home.at("gemini"), (new.url.clone(), "t-written".to_owned()));
    // Another bank with a code: the token is not lost, it stays stored for
    // the address it was written beside.
    let other = bank(Some(TWO), &[]);
    let args = ["--yes", "--code", "ABCD-EFGH-JKMN"];
    exits(&home.connect(&other.url, &args), 0);
    assert!(home.env("gemini")[TOKEN].is_null());
    exits(&home.connect(&new.url, &["--yes"]), 0);
    assert_eq!(home.at("gemini"), (new.url.clone(), "t-written".to_owned()));
}

/// Entries that the app or the user completes in another way are left alone
/// and named, each with the one thing to do.
#[test]
fn a_customised_entry_is_left_alone_and_named_once() {
    let old = nobody();
    let new = bank(Some(ONE), &ALL);
    for (entry, says) in [
        (
            json!({URL: "${BANK}", FILE: "/x.token"}),
            "from a variable, so connect leaves it alone. Set the address to",
        ),
        (
            json!({URL: old, FILE: "$HOME/x.token"}),
            "from a variable, so connect leaves it alone. Set the address to",
        ),
        (
            json!({URL: old, FILE: 7}),
            "is not text, so connect leaves it alone; fix it by hand",
        ),
    ] {
        for args in [
            &["--yes", "--leaving", &old][..],
            &["--yes", "--code", "ABCD-EFGH-JKMN"],
        ] {
            let home = Home::new();
            home.register("gemini", entry.clone());
            let before = home.tree();
            let output = home.connect(&new.url, args);
            exits(&output, 3);
            let text = format!("{}{}", out(&output), err(&output));
            assert_eq!(text.matches(says).count(), 1, "{text}");
            assert_eq!(home.tree(), before, "{entry} {args:?}");
            assert!(new.saw().is_empty());
        }
    }
}

/// Half a path lies where the app starts. The file of that name in the folder
/// of the run is not opened, in a dry run or a real one, and the entry stays as
/// it is. Only a login that the run is given takes its place.
#[test]
fn an_entry_with_half_a_path_is_named_and_a_given_login_takes_its_place() {
    let (old, new) = (nobody(), bank(Some(ONE), &ALL));
    for url in [&old, &new.url] {
        let home = Home::new();
        let given = home.token("given.token", "t-gemini");
        fs::copy(&given, home.0.join("cwd").join("x.token")).unwrap();
        home.register("gemini", json!({URL: url, FILE: "x.token"}));
        let before = home.tree();
        for how in ["--dry-run", "--yes"] {
            let output = home.connect(&new.url, &[how, "--leaving", &old]);
            exits(&output, 3);
            let text = format!("{}{}", out(&output), err(&output));
            let says = "its token file x.token is not named by a full path, so connect leaves it alone. Name the token file by its full path, then run connect again";
            assert_eq!(text.matches(says).count(), 1, "{text}");
            assert_eq!(home.tree(), before, "{url} {how}");
            assert!(new.saw().is_empty(), "{url} {how}");
        }
        exits(
            &home.connect(&new.url, &["--yes", "--token-file", &given]),
            0,
        );
        let env = home.env("gemini");
        assert_eq!((&env[URL], &env[FILE]), (&json!(new.url), &json!(given)));
        new.forget();
    }
}

/// The shell names another bank: with a login beside the address, both are
/// named.
#[test]
fn a_shell_with_a_login_is_not_told_to_change_its_address_alone() {
    let (old, new) = (nobody(), bank(Some(ONE), &ALL));
    let home = Home::all_at(&old);
    let args = ["connect", &new.url, "--dry-run", "--leaving", &old];
    for (shell, says) in [
        (vec![(URL, old.as_str())], "Unset it or set it to http"),
        (
            vec![(URL, &old), (FILE, "/x.token")],
            "Unset PSEUDOLIFE_MCP_DAEMON_URL, PSEUDOLIFE_MCP_TOKEN_FILE and PSEUDOLIFE_MCP_TOKEN there",
        ),
    ] {
        let output = home.run_from(&shell, &args, "");
        exits(&output, 0);
        assert!(out(&output).contains(says), "{output:?}");
    }
}

/// An entry without an address may take one from anywhere: its login is not
/// known to be for any bank, whatever address is named.
#[test]
fn an_entry_without_an_address_says_nothing_about_its_login() {
    let (old, new) = (nobody(), bank(Some(ONE), &ALL));
    let home = Home::new();
    let file = home.token("gemini.token", "t-gemini");
    home.register("gemini", json!({FILE: file}));
    let before = home.tree();
    for args in [&["--yes"][..], &["--yes", "--leaving", &old]] {
        let output = home.connect(&new.url, args);
        exits(&output, 4);
        assert!(new.saw().is_empty());
        assert_eq!(home.tree(), before);
        assert!(
            err(&output).contains("does not say which bank its login is for"),
            "{output:?}"
        );
    }
    exits(
        &home.literally(&command(&home.connect(&new.url, &["--yes"]))),
        0,
    );
    assert_eq!(home.at("gemini").0, new.url);
}

/// A pairing that `pair` made for this computer, or that a stopped run left
/// behind, is found by the next `connect`.
#[test]
fn a_login_that_pair_stored_is_used_without_a_question() {
    let (old, new) = (nobody(), bank(Some(TWO), &[]));
    let home = Home::all_at(&old);
    exits(&home.run(&["pair", &new.url, "ABCD-EFGH-JKMN"], ""), 0);
    let done = home.connect(&new.url, &["--yes"]);
    exits(&done, 0);
    for (app, _) in APPS {
        assert_eq!(home.at(app).0, new.url, "{app}");
        let file = home.env(app)[FILE].as_str().unwrap().to_owned();
        assert!(file.ends_with(&format!("{app}.token")), "{file}");
    }
}

/// That login is for apps that have none for the bank. Where the person says
/// that it is the same bank, each app keeps its own; and a run that gives one
/// login to several apps says so.
#[test]
fn a_login_that_pair_stored_does_not_replace_the_apps_own() {
    let old = bank(Some(ONE), &ALL);
    let new = bank(Some(ONE), &ALL);
    let home = Home::all_at(&old.url);
    exits(&home.run(&["pair", &new.url, "ABCD-EFGH-JKMN"], ""), 0);
    let shared = home.connect(&new.url, &["--dry-run"]);
    exits(&shared, 0);
    assert!(
        err(&shared)
            .contains("will share one principal through the login that a pairing stored here"),
        "{shared:?}"
    );
    let done = home.connect(&new.url, &["--yes", "--leaving", &old.url]);
    exits(&done, 0);
    home.all_moved(&new.url);
    assert!(!err(&done).contains("share one principal"), "{done:?}");
}

/// Two entries of one app, one of them there already (a run that stopped
/// between the two): the next run finishes with the login that is there.
#[test]
fn an_app_that_is_half_there_is_finished_without_a_question() {
    let old = bank(Some(ONE), &ALL);
    let new = bank(Some(ONE), &ALL);
    let home = Home::all_at(&old.url);
    let settings = fs::read(home.settings()).unwrap();
    exits(
        &home.connect(
            &new.url,
            &["--client", "claude-code", "--yes", "--leaving", &old.url],
        ),
        0,
    );
    fs::write(home.settings(), settings).unwrap();
    let done = home.connect(&new.url, &["--client", "claude-code", "--yes"]);
    exits(&done, 0);
    let now: Value = serde_json::from_slice(&fs::read(home.settings()).unwrap()).unwrap();
    assert_eq!(now["env"][URL], new.url);
    assert_eq!(now["env"][FILE], home.env("claude-code")[FILE]);
}

/// The report keeps every field it had, and has the apps and the command.
#[test]
fn the_report_keeps_its_fields_and_names_the_apps() {
    let (old, new) = (nobody(), bank(Some(ONE), &["t-claude"]));
    let home = Home::all_at(&old);
    let output = home.connect(&new.url, &["--yes", "--json", "--leaving", &old]);
    exits(&output, 5);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    for key in [
        "url",
        "remote",
        "dry_run",
        "daemon",
        "rows",
        "verification",
        "warnings",
        "notes",
        "restart",
        "rollback",
        "error",
        "exit",
    ] {
        assert!(report.get(key).is_some(), "{key}: {report}");
    }
    assert_eq!(report["rollback"], json!([]));
    let logins: BTreeMap<&str, &str> = report["logins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|app| {
            (
                app["client"].as_str().unwrap(),
                app["login"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        logins,
        BTreeMap::from([
            ("antigravity", "left"),
            ("claude-code", "along"),
            ("claude-desktop", "left"),
            ("gemini", "left"),
        ])
    );
    assert_eq!(
        report["command"],
        format!(
            "pseudolife-mcp connect {} --read-code --client claude-desktop,gemini,antigravity --yes",
            new.url
        )
    );
}

// -- things that go wrong on the way ------------------------------------------------

/// The file with a code's login that a run left, as its command names it.
#[track_caller]
fn named_file(command: &str) -> String {
    let mut words = command.split_whitespace();
    words.find(|word| *word == "--token-file").unwrap();
    words.next().unwrap().trim_matches(['"', '\'']).to_owned()
}

/// Every file in the banks' folders that has the name of a pairing.
fn left_files(home: &Home) -> Vec<String> {
    fs::read_dir(home.0.join(".pseudolife-mcp").join("banks"))
        .unwrap()
        .flat_map(|folder| fs::read_dir(folder.unwrap().path()).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("pairing-"))
        .collect()
}

/// The bank takes the code and its answer is lost: the command that is named
/// goes on with that login, for the app that was named and no other, also
/// where the app has one for that bank that works. The same command again
/// changes nothing, and neither does a plain run.
#[test]
fn a_lost_answer_to_a_code_is_finished_by_the_command_it_names() {
    let (old, new) = (nobody(), bank(Some(TWO), &["t-antigravity"]));
    for there in [false, true] {
        let home = Home::all_at(&old);
        if there {
            // It is at the bank with another login that works.
            let file = home.token("there.token", "t-antigravity");
            home.register("antigravity", json!({URL: new.url, FILE: file}));
        }
        new.set(|bank| bank.loses_the_answer = true);
        let args = ["--client", "antigravity", "--read-code", "--yes"];
        let lost = home.run(
            &[&["connect", new.url.as_str()][..], &args].concat(),
            "ABCD-EFGH-JKMN\n",
        );
        exits(&lost, 4);
        let named = command(&lost);
        assert!(named.ends_with(" --client antigravity --yes"), "{named}");
        let file = named_file(&named);
        new.set(|bank| bank.loses_the_answer = false);
        exits(&home.literally(&named), 0);
        let (url, token) = home.at("antigravity");
        assert_eq!(url, new.url);
        assert_ne!(token, "t-antigravity");
        assert_eq!(home.env("antigravity")[FILE], file);
        assert_eq!(home.at("gemini"), (old.clone(), "t-gemini".to_owned()));
        let tree = home.tree();
        for again in [
            home.literally(&named),
            home.connect(&new.url, &["--client", "antigravity", "--yes"]),
        ] {
            exits(&again, 0);
            assert!(out(&again).contains("nothing to write"), "{again:?}");
            assert_eq!(home.tree(), tree);
        }
    }
}

/// The same in a run for what is at one old address: the command keeps to that
/// and uses the code's login, not the one the app had there.
#[test]
fn the_command_after_a_lost_answer_keeps_to_the_old_address() {
    let (old, third) = (nobody(), "http://127.0.0.1:19".to_owned());
    let new = bank(Some(ONE), &ALL);
    let home = Home::all_at(&old);
    let file = home.token("third.token", "t-antigravity");
    home.register("antigravity", json!({URL: third, FILE: file}));
    new.set(|bank| bank.loses_the_answer = true);
    let args = [
        "--code",
        "ABCD-EFGH-JKMN",
        "--leaving",
        &old,
        "--only-leaving",
        "--yes",
    ];
    let lost = home.connect(&new.url, &args);
    exits(&lost, 4);
    new.set(|bank| bank.loses_the_answer = false);
    let named = command(&lost);
    let file = named_file(&named);
    exits(&home.literally(&named), 0);
    for app in ["claude-code", "claude-desktop", "gemini"] {
        assert_eq!(home.env(app)[FILE], file, "{app}");
        assert_eq!(home.at(app).0, new.url, "{app}");
    }
    assert_eq!(home.at("antigravity").0, third);
}

/// A run with a code ends before it is done, and another one runs beside it or
/// after it: nothing takes that login away, and an app that has one of its own
/// that works keeps it.
#[test]
fn a_plain_run_leaves_the_login_of_a_code_where_it_is() {
    let new = bank(Some(ONE), &ALL);
    let home = Home::all_at(&new.url);
    // The first run has written the file, and the bank has not taken the code.
    new.set(|bank| bank.loses_the_code = true);
    let code = ["--code", "ABCD-EFGH-JKMN", "--yes"];
    let first = home.connect(&new.url, &code);
    exits(&first, 4);
    new.set(|bank| bank.loses_the_code = false);
    let named = command(&first);
    let file = named_file(&named);
    let token = fs::read_to_string(&file).unwrap().trim().to_owned();
    let tree = home.tree();
    for _ in 0..2 {
        let beside = home.connect(&new.url, &["--yes"]);
        exits(&beside, 0);
        assert!(out(&beside).contains("nothing to write"), "{beside:?}");
    }
    // The bank does not know it: nobody gets it.
    exits(&home.literally(&named), 4);
    assert_eq!(home.tree(), tree);
    // The bank takes the code after all.
    new.set(|bank| {
        bank.tokens.insert(token.clone());
    });
    exits(&home.literally(&named), 0);
    for (app, _) in APPS {
        let (url, now) = home.at(app);
        assert_eq!(
            (url, now.trim()),
            (new.url.clone(), token.as_str()),
            "{app}"
        );
    }
}

/// A run with a code that comes to its end leaves no file but one for each app.
#[test]
fn a_code_leaves_one_file_for_each_app() {
    let new = bank(Some(ONE), &[]);
    let home = Home::all_at(&nobody());
    let code = ["--code", "ABCD-EFGH-JKMN", "--yes"];
    exits(&home.connect(&new.url, &code), 0);
    assert_eq!(left_files(&home), Vec::<String>::new());
}

/// One entry changes while a run with a code is under way: the login stays
/// where the command says, and that finishes it.
#[test]
fn an_entry_that_changes_in_a_run_with_a_code_is_finished_with_its_login() {
    let new = bank(Some(ONE), &ALL);
    let home = Home::all_at(&new.url);
    // It names a file that is not the one it gets.
    let config = home.config("gemini");
    let mut done = false;
    new.set(|bank| {
        bank.before_the_writes = Some(Box::new(move || {
            if !std::mem::replace(&mut done, true) {
                let mut data: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
                data["mcpServers"]["pseudolife-memory"]["args"] = json!(["mine"]);
                fs::write(&config, data.to_string()).unwrap();
            }
        }));
    });
    let first = home.connect(&new.url, &["--code", "ABCD-EFGH-JKMN", "--yes"]);
    exits(&first, 1);
    assert_eq!(home.at("gemini").1, "t-gemini");
    let named = command(&first);
    let file = named_file(&named);
    exits(&home.literally(&named), 0);
    assert_eq!(home.env("gemini")[FILE], file);
    assert_ne!(home.at("gemini").1, "t-gemini");
    assert_eq!(home.at("gemini").1, home.at("claude-code").1);
}

/// `pair` stores a login under the name the bank has for this computer, and
/// two apps use it. That name can look like one that `connect` draws.
#[test]
fn a_login_under_any_name_stays_for_the_other_app_that_uses_it() {
    let new = bank(Some(ONE), &ALL);
    for name in ["pairing-laptop.gemini", "pairing-0a1b2c3d", "gemini"] {
        let home = Home::all_at(&new.url);
        new.set(|bank| bank.called = Some(name));
        let paired = home.run(&["pair", &new.url, "--read-code"], "ABCD-EFGH-JKMN\n");
        exits(&paired, 0);
        let file = home
            .tree()
            .into_keys()
            .find(|path| path.ends_with(format!("{name}.token")))
            .unwrap();
        for app in ["gemini", "antigravity"] {
            home.register(app, json!({URL: new.url, FILE: file}));
        }
        let tree = home.tree();
        for args in [&["--client", "gemini", "--yes"][..], &["--yes"]] {
            exits(&home.connect(&new.url, args), 0);
            assert_eq!(home.tree(), tree, "{name}");
        }
    }
}

/// Claude Code's registration is at the bank with a token in it that the bank
/// refuses, its settings are at the old address with a login that works. The
/// run ends, and with the word for the old address both get that login.
#[test]
fn a_refused_token_in_one_entry_gives_way_to_the_login_of_the_other() {
    let (old, new) = (nobody(), bank(Some(ONE), &ALL));
    let home = Home::new();
    let file = home.token("claude-code.token", "t-claude");
    home.register("claude-code", json!({URL: new.url, TOKEN: "t-dead"}));
    home.write(&home.settings(), &json!({"env": {URL: old, FILE: file}}));
    let before = home.tree();
    let unsaid = home.connect(&new.url, &["--yes"]);
    exits(&unsaid, 4);
    assert_eq!(home.tree(), before);
    exits(&home.connect(&new.url, &["--yes", "--leaving", &old]), 0);
    assert_eq!(
        home.at("claude-code"),
        (new.url.clone(), "t-claude".to_owned())
    );
    assert!(home.env("claude-code").get(TOKEN).is_none());
    let settings: Value = serde_json::from_slice(&fs::read(home.settings()).unwrap()).unwrap();
    assert_eq!(settings["env"][URL], new.url);
}

/// Another setup holds Google Antigravity's settings: its entry stays whole,
/// the others are done, and the command that is named finishes it.
#[test]
fn an_entry_that_cannot_be_written_stays_and_the_named_command_finishes_it() {
    let (old, new) = (nobody(), bank(Some(ONE), &ALL));
    let home = Home::all_at(&old);
    // An earlier change of the entry made the lock.
    let entry = fs::read(home.config("antigravity")).unwrap();
    let args = ["--client", "antigravity", "--yes", "--leaving", &old];
    exits(&home.connect(&new.url, &args), 0);
    fs::write(home.config("antigravity"), entry).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(
            home.config("antigravity")
                .with_file_name(".pseudolife-setup.lock"),
        )
        .unwrap();
    lock.lock().unwrap();
    let before = fs::read(home.config("antigravity")).unwrap();
    let output = home.connect(&new.url, &["--yes", "--leaving", &old]);
    lock.unlock().unwrap();
    exits(&output, 1);
    assert_eq!(fs::read(home.config("antigravity")).unwrap(), before);
    assert_eq!(home.at("gemini").0, new.url);
    exits(&home.literally(&command(&output)), 0);
    home.all_moved(&new.url);
}

/// One entry cannot be written, and another app's login is refused: the one
/// command goes on with both, and the next one it names ends it.
#[test]
fn two_kinds_of_unfinished_work_are_reached_by_the_commands_that_are_named() {
    let (old, new) = (
        nobody(),
        bank(Some(ONE), &["t-claude", "t-desktop", "t-antigravity"]),
    );
    let home = Home::all_at(&old);
    let config = home.config("antigravity");
    let edit = {
        let config = config.clone();
        move || {
            let mut data: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
            data["mcpServers"]["pseudolife-memory"]["args"] = json!(["mine"]);
            fs::write(&config, data.to_string()).unwrap();
        }
    };
    new.set(|bank| bank.before_the_writes = Some(Box::new(edit)));
    let first = home.connect(&new.url, &["--yes", "--leaving", &old, "--json"]);
    new.set(|bank| bank.before_the_writes = None);
    exits(&first, 1);
    let named = |output: &Output| -> String {
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        report["command"].as_str().unwrap().to_owned()
    };
    let second = home.literally(&format!("{} --json", named(&first)));
    exits(&second, 5);
    assert_eq!(home.at("antigravity").0, new.url);
    let last = named(&second);
    assert!(last.contains(" --read-code --client gemini "), "{last}");
    exits(&home.literally(&last), 0);
    assert_eq!(home.at("gemini").0, new.url);
}

/// The token is written in the entry, the login that is stored for the new
/// address is refused there, and the person says that the bank is there now.
#[test]
fn a_token_in_the_entry_follows_a_stored_login_that_is_refused() {
    let (one, two) = (bank(Some(ONE), &ALL), bank(Some(TWO), &[]));
    let home = Home::new();
    home.register("gemini", json!({URL: one.url, TOKEN: "t-gemini"}));
    exits(
        &home.connect(&two.url, &["--code", "ABCD-EFGH-JKMN", "--yes"]),
        0,
    );
    home.register("gemini", json!({URL: one.url, TOKEN: "t-gemini"}));
    two.set(|shown| {
        shown.id = Some(ONE);
        shown.tokens = ALL.iter().map(|token| (*token).to_owned()).collect();
        shown.paired.clear();
    });
    exits(
        &home.connect(&two.url, &["--yes", "--leaving", &one.url]),
        0,
    );
    assert_eq!(home.at("gemini"), (two.url.clone(), "t-gemini".to_owned()));
    assert!(home.env("gemini").get(TOKEN).is_none());
}

/// What an app saves while `connect` runs is kept.
#[test]
fn what_an_app_saves_during_the_run_is_kept() {
    let old = nobody();
    for app in ["claude-code", "claude-desktop", "gemini", "antigravity"] {
        let new = bank(Some(ONE), &ALL);
        let home = Home::all_at(&old);
        let config = home.config(app);
        let save = move |edit: fn(&mut Value)| {
            let config = config.clone();
            move || {
                let mut data: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
                edit(&mut data);
                fs::write(&config, data.to_string()).unwrap();
            }
        };
        let later = save(|data| data["mcpServers"]["later"] = json!({"command": "later"}));
        new.set(|bank| bank.before_the_writes = Some(Box::new(later)));
        exits(&home.connect(&new.url, &["--yes", "--leaving", &old]), 0);
        home.all_moved(&new.url);
        let data: Value = serde_json::from_slice(&fs::read(home.config(app)).unwrap()).unwrap();
        assert_eq!(
            data["mcpServers"]["later"],
            json!({"command": "later"}),
            "{app}"
        );
    }
}

/// An entry that an app changed while `connect` ran is left as it is now.
#[test]
fn an_entry_that_an_app_changes_during_the_run_stays() {
    let old = nobody();
    for app in ["claude-code", "claude-desktop", "gemini", "antigravity"] {
        let new = bank(Some(ONE), &ALL);
        let home = Home::all_at(&old);
        let config = home.config(app);
        new.set(|bank| {
            bank.before_the_writes = Some(Box::new(move || {
                let mut data: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
                for (name, server) in data["mcpServers"].as_object_mut().unwrap() {
                    if name.starts_with("pseudolife") {
                        server["args"] = json!(["mine"]);
                    }
                }
                fs::write(&config, data.to_string()).unwrap();
            }));
        });
        let output = home.connect(&new.url, &["--yes", "--leaving", &old]);
        exits(&output, 1);
        assert!(
            err(&output).contains("it changed while connect ran"),
            "{output:?}"
        );
        assert_eq!(home.at(app).0, old, "{app}");
        new.set(|bank| bank.before_the_writes = None);
        exits(&home.literally(&command(&output)), 0);
        assert_eq!(home.at(app).0, new.url, "{app}");
    }
}

/// The bank refuses one app's login once or twice, and the run looks again for
/// the next one: what somebody else did in that time ends it, before any entry
/// is written, and the command it names goes on.
#[test]
fn what_changes_while_another_login_is_tried_ends_the_run() {
    type Change = fn(&mut Value);
    let mine: Change = |entry| entry["args"] = json!(["mine"]);
    let variable: Change = |entry| entry["env"][URL] = json!("${BANK}");
    let gone: Change = |entry| *entry = Value::Null;
    for (refused, change) in [(1, mine), (2, mine), (1, variable), (1, gone)] {
        let (one, two) = (bank(Some(ONE), &ALL), bank(Some(TWO), &[]));
        let home = Home::all_at(&one.url);
        let code = ["--client", "gemini", "--code", "ABCD-EFGH-JKMN", "--yes"];
        exits(&home.connect(&two.url, &code), 0);
        if refused == 2 {
            let stored = home.env("gemini")[FILE].as_str().unwrap().to_owned();
            fs::copy(&stored, stored.replace("gemini.token", "gemini-2.token")).unwrap();
        }
        exits(&home.connect(&one.url, &["--yes"]), 0);
        // The first bank takes the address of the second one.
        let config = home.config("claude-desktop");
        let changed = home.0.join("changed.json");
        let copy = changed.clone();
        let mut done = false;
        two.set(|shown| {
            shown.id = Some(ONE);
            shown.tokens = ALL.iter().map(|token| (*token).to_owned()).collect();
            shown.paired.clear();
            shown.before_the_writes = Some(Box::new(move || {
                if !std::mem::replace(&mut done, true) {
                    let mut data: Value =
                        serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
                    let servers = data["mcpServers"].as_object_mut().unwrap();
                    change(&mut servers["pseudolife-desktop"]);
                    servers.retain(|_, entry| !entry.is_null());
                    fs::write(&config, data.to_string()).unwrap();
                    fs::copy(&config, &copy).unwrap();
                }
            }));
        });
        let said = home.connect(&two.url, &["--yes", "--leaving", &one.url]);
        exits(&said, 4);
        assert!(
            err(&said).contains("no app was moved (claude-desktop: "),
            "{said:?}"
        );
        let unchanged = fs::read(&changed).unwrap();
        assert_eq!(fs::read(home.config("claude-desktop")).unwrap(), unchanged);
        assert_eq!(home.at("gemini").0, one.url);
        assert_eq!(home.at("antigravity").0, one.url);
        exits(&home.literally(&command(&said)), 0);
        assert_eq!(home.at("gemini"), (two.url.clone(), "t-gemini".to_owned()));
        assert_eq!(home.at("antigravity").0, two.url);
    }
}

/// The file that is given holds a login the bank does not know, as after a code
/// that never arrived. For every app, the command that is named takes a new
/// code and ends it.
#[test]
fn a_given_login_that_is_refused_names_the_way_to_a_new_one() {
    for (app, _) in APPS {
        let (old, new) = (nobody(), bank(Some(ONE), &[]));
        let home = Home::all_at(&old);
        let file = home.token("given.token", "not-known");
        let run = ["--client", app, "--token-file", &file, "--yes"];
        let refused = home.connect(&new.url, &run);
        exits(&refused, 4);
        let named = command(&refused);
        assert!(
            named.ends_with(&format!(" --read-code --client {app} --yes")),
            "{named}"
        );
        exits(&home.literally(&named), 0);
        assert_eq!(home.at(app).0, new.url, "{app}");
    }
}

/// A user without Google Antigravity hears nothing about it, unless it is
/// asked for by name.
#[test]
fn a_computer_without_antigravity_is_not_told_about_it() {
    let (old, new) = (nobody(), bank(Some(ONE), &ALL));
    let home = Home::new();
    let silent = |output: &Output| {
        let text = format!("{}{}", out(output), err(output)).to_lowercase();
        assert!(!text.contains("antigravity"), "{text}");
    };
    let nothing = home.connect(&new.url, &["--yes"]);
    exits(&nothing, 3);
    silent(&nothing);
    let file = home.token("claude-code.token", "t-claude");
    home.register("claude-code", json!({URL: old, FILE: file}));
    let done = home.connect(&new.url, &["--yes", "--leaving", &old]);
    exits(&done, 0);
    silent(&done);
    let named = home.connect(&new.url, &["--client", "antigravity", "--yes"]);
    exits(&named, 3);
    assert!(
        out(&named).contains("  absent   antigravity registration")
            && out(&named).contains("--client antigravity"),
        "{named:?}"
    );
}

/// A token file that the user names is used as it always was: the entries
/// name it, and nothing is asked about it.
#[test]
fn a_token_file_that_is_given_is_named_by_every_entry() {
    let old = bank(Some(ONE), &ALL);
    let new = bank(Some(ONE), &["t-given"]);
    let home = Home::all_at(&old.url);
    let file = home.token("given.token", "t-given");
    exits(
        &home.connect(&new.url, &["--token-file", &file, "--yes"]),
        0,
    );
    for (app, _) in APPS {
        assert_eq!(home.env(app)[URL], new.url, "{app}");
        assert_eq!(home.env(app)[FILE], file, "{app}");
    }
    assert_eq!(new.saw(), ["t-given"]);
    assert!(old.saw().is_empty());
}
