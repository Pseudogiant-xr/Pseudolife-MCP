//! `connect` with Google Antigravity's entry, end to end: the real binary, a
//! throwaway home, the installer's own step for the entry, and stand-in
//! daemons that record which token reached which address.
mod common;

use common::cli::cleared_command;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const URL: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
const FILE: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
const SERVER: &str = "pseudolife-memory";

/// `connect --yes` re-points a Windows User-scope daemon URL it finds and
/// re-creates an unattended-update scheduled task it finds, and these tests
/// run the real binary against the real registry and Task Scheduler: never
/// on a host that has either.
fn refuse_a_host_with_a_user_scope_url() {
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
            assert!(
                !found("reg.exe", &["query", key, "/v", URL]),
                "this host sets {URL} in {key}; these runs need a host without it"
            );
        }
        for task in ["Pseudolife Unattended Update", "Pseudolife Client Update"] {
            assert!(
                !found("schtasks.exe", &["/Query", "/TN", task]),
                "this host has the scheduled task '{task}'; these runs need a host without one"
            );
        }
    }
}

type Seen = Arc<Mutex<Vec<(String, String)>>>;
type Hook = Box<dyn FnMut() + Send>;

/// A daemon that accepts `tokens` and answers connect's whole verification.
struct Daemon {
    url: String,
    /// Each request's path, with the token it carried.
    seen: Seen,
    /// Runs at the board check, connect's last request before it writes.
    before_write: Arc<Mutex<Option<Hook>>>,
    /// Runs at every health check but the first: the last one is after the
    /// writes and before connect reads the files again.
    after_write: Arc<Mutex<Option<Hook>>>,
    /// Runs when the first authenticated check has been answered for.
    after_check: Arc<Mutex<Option<Hook>>>,
    /// The daemon answers its health check and nothing over MCP.
    no_mcp: Arc<AtomicBool>,
    /// It takes a pairing, and its reply is lost.
    lost_pairing: Arc<AtomicBool>,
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

impl Daemon {
    fn start(auth: bool, tokens: &[&str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Seen::default();
        let before_write = Arc::new(Mutex::new(None::<Hook>));
        let accepted: Arc<Vec<String>> = Arc::new(tokens.iter().map(|t| (*t).to_owned()).collect());
        let after_write = Arc::new(Mutex::new(None::<Hook>));
        let (record, hook) = (seen.clone(), before_write.clone());
        let after_check = Arc::new(Mutex::new(None::<Hook>));
        let no_mcp = Arc::new(AtomicBool::new(false));
        let (after, check) = (after_write.clone(), after_check.clone());
        let lost_pairing = Arc::new(AtomicBool::new(false));
        let (mute, lost) = (no_mcp.clone(), lost_pairing.clone());
        let paired = Arc::new(Mutex::new(None));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (record, hook, accepted) = (record.clone(), hook.clone(), accepted.clone());
                let (paired, after) = (paired.clone(), after.clone());
                let (check, mute) = (check.clone(), mute.clone());
                let lost = lost.clone();
                std::thread::spawn(move || {
                    let _ = Self::serve(
                        stream,
                        auth,
                        &accepted,
                        &paired,
                        &record,
                        [&hook, &after, &check],
                        [&mute, &lost],
                    );
                });
            }
        });
        Self {
            url,
            seen,
            before_write,
            after_write,
            after_check,
            no_mcp,
            lost_pairing,
        }
    }

    fn serve(
        mut stream: std::net::TcpStream,
        auth: bool,
        accepted: &[String],
        paired: &Mutex<Option<String>>,
        record: &Seen,
        [hook, after, check]: [&Mutex<Option<Hook>>; 3],
        [mute, lost]: [&AtomicBool; 2],
    ) -> std::io::Result<()> {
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
        record.lock().unwrap().push((path.clone(), token.clone()));
        let hash: String = Sha256::digest(token.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let allowed =
            !auth || accepted.contains(&token) || paired.lock().unwrap().as_ref() == Some(&hash);
        let mut extra = "";
        let checks = record
            .lock()
            .unwrap()
            .iter()
            .filter(|(seen, _)| seen == "/health")
            .count();
        let (status, body) = if path == "/health" {
            if checks > 1
                && let Some(hook) = after.lock().unwrap().as_mut()
            {
                hook();
            }
            let health = json!({"status": "ok", "auth": auth, "version": "0.0.0-fixture"});
            (200, health.to_string())
        } else if path.starts_with("/api/hook/coordination-start") {
            if let Some(hook) = hook.lock().unwrap().as_mut() {
                hook();
            }
            extra = "x-pl-board: on\r\n";
            (200, "check-in".to_owned())
        } else if path == "/api/pair" {
            let text = String::from_utf8_lossy(&body);
            *paired.lock().unwrap() = text.split('"').nth(7).map(str::to_owned);
            if lost.load(Ordering::SeqCst) {
                return Ok(());
            }
            let answer = json!({"principal": "laptop", "tier": "writer", "bank": "b1"});
            (200, answer.to_string())
        } else if !allowed {
            (401, json!({"error": "unauthorized"}).to_string())
        } else if path.starts_with("/api/episode") {
            if let Some(hook) = check.lock().unwrap().as_mut() {
                hook();
            }
            (200, json!({"episodes": []}).to_string())
        } else if path.starts_with("/mcp") && method == "POST" && !mute.load(Ordering::SeqCst) {
            let message: Value = serde_json::from_slice(&body).unwrap_or_default();
            extra = "mcp-session-id: fixture\r\n";
            match (message.get("id"), message["method"].as_str()) {
                (Some(id), Some(method)) => (200, answer(id, method).to_string()),
                _ => (202, String::new()),
            }
        } else {
            (405, String::new())
        };
        write!(
            stream,
            "HTTP/1.1 {status} X\r\n{extra}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    /// The same daemon, by an address connect takes for another machine's.
    fn away(&self) -> String {
        let host = if cfg!(windows) { "localhost." } else { "127.1" };
        self.url.replace("127.0.0.1", host)
    }

    /// Every token this address was ever sent.
    fn tokens(&self) -> Vec<String> {
        let mut found: Vec<String> = self
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|(_, token)| token.clone())
            .filter(|token| !token.is_empty())
            .collect();
        found.sort();
        found.dedup();
        found
    }

    fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        refuse_a_host_with_a_user_scope_url();
        let path = std::env::temp_dir().join(format!("connect-ag-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(path.join("cwd")).unwrap();
        // Windows and macOS spell their temporary folder through links.
        let path = std::fs::canonicalize(&path).unwrap();
        let shown = path.to_str().unwrap();
        Self(PathBuf::from(shown.strip_prefix(r"\\?\").unwrap_or(shown)))
    }

    /// A home with Antigravity in it.
    fn with_antigravity() -> Self {
        let home = Self::new();
        std::fs::create_dir_all(home.config().parent().unwrap()).unwrap();
        home
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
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
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn connect(&self, url: &str, args: &[&str]) -> Output {
        let mut argv = vec!["connect", url];
        argv.extend(args);
        self.run(&argv, "")
    }

    fn launcher(&self) -> PathBuf {
        if cfg!(windows) {
            self.0
                .join("AppData")
                .join("Local")
                .join("pseudolife-mcp")
                .join("bin")
                .join("pseudolife-mcp.exe")
        } else {
            self.0
                .join(".local/share/pseudolife-mcp/bin/pseudolife-mcp")
        }
    }

    fn config(&self) -> PathBuf {
        self.0
            .join(".gemini")
            .join("config")
            .join("mcp_config.json")
    }

    /// A private token file, written by the installer's own step.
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

    /// The installer's own Antigravity step.
    fn install(&self, url: &str, file: &str) {
        let (config, launcher) = (self.config(), self.launcher());
        let output = self.run(
            &[
                "installer",
                "credentials",
                "antigravity",
                "--config",
                config.to_str().unwrap(),
                "--command",
                launcher.to_str().unwrap(),
                "--daemon-url",
                url,
                "--token-file",
                file,
            ],
            "",
        );
        assert!(output.status.success(), "{output:?}");
    }

    /// Another client's registration in `file`, below the home folder.
    fn register(&self, file: &str, url: &str, token: &str) -> PathBuf {
        let path = self.0.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let entry = json!({"command": self.launcher(), "env": {URL: url, FILE: token, "PSEUDOLIFE_MCP_NO_SPAWN": "1"}});
        std::fs::write(&path, json!({"mcpServers": {SERVER: entry}}).to_string()).unwrap();
        path
    }

    fn claude(&self, url: &str, token: &str) -> PathBuf {
        self.register(".claude.json", url, token)
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.config()).unwrap()).unwrap()
    }

    fn entry(&self) -> Value {
        self.json()["mcpServers"][SERVER].clone()
    }

    fn write_entry(&self, entry: &Value) -> Vec<u8> {
        let other = json!({"command": "other", "disabled": true, "n": 7});
        let text =
            json!({"mcpServers": {"other": other, SERVER: entry}, "x": [1, 2.50]}).to_string();
        std::fs::write(self.config(), &text).unwrap();
        text.into_bytes()
    }

    /// Every file but the locks and backups a run may leave.
    fn tree(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if !path.to_string_lossy().ends_with(".lock") {
                    out.insert(path.clone(), std::fs::read(&path).unwrap());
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
        let _ = std::fs::remove_dir_all(&self.0);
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

fn pair(entry: &Value) -> (&str, &str) {
    (
        entry["env"][URL].as_str().unwrap_or("(unset)"),
        entry["env"][FILE].as_str().unwrap_or("(unset)"),
    )
}

/// The bank at the address most of these entries name has moved.
const MOVED: [&str; 3] = ["--yes", "--leaving", "http://127.0.0.1:9"];

/// The entry names a private copy of a file connect chose by itself.
#[track_caller]
fn borrowed(home: &Home, url: &str, file: &str, token: &str) {
    let entry = home.entry();
    let (named, copy) = pair(&entry);
    assert_eq!(named, url);
    assert!(
        copy != file && copy.contains("antigravity-local."),
        "{copy}"
    );
    assert_eq!(std::fs::read_to_string(copy).unwrap(), token);
}

#[test]
fn the_installers_entry_follows_the_other_clients_with_its_own_token() {
    let home = Home::with_antigravity();
    let (old, new) = (
        Daemon::start(true, &["claude", "gravity"]),
        Daemon::start(true, &["claude", "gravity"]),
    );
    let claude = home.token("claude.token", "claude");
    let own = home.token("own.token", "gravity");
    std::fs::write(
        home.config(),
        r#"{"mcpServers": {"other": {"command": "other", "env": {"K": "v"}, "n": 1.50}}, "x": [1]}"#,
    )
    .unwrap();
    home.install(&old.url, &own);
    let config = home.claude(&old.url, &claude);
    let others = home.json()["mcpServers"]["other"].clone();
    let before = home.tree();

    let plan = home.connect(&new.url, &["--dry-run"]);
    exits(&plan, 0);
    assert!(
        out(&plan).contains(&format!(
            "  change   antigravity registration: {} [{SERVER}]\n             {URL}: {} -> {}\n",
            home.config().display(),
            old.url,
            new.url
        )),
        "{}",
        out(&plan)
    );
    assert_eq!(home.tree(), before);
    assert!(new.tokens().is_empty());

    // Unattended without --yes: nothing is asked and nothing is written.
    let unconfirmed = home.connect(&new.url, &[]);
    exits(&unconfirmed, 2);
    assert_eq!(home.tree(), before);

    let applied = home.connect(&new.url, &["--yes"]);
    exits(&applied, 0);
    assert!(
        out(&applied).contains("restart Google Antigravity"),
        "{}",
        out(&applied)
    );
    assert_eq!(pair(&home.entry()), (new.url.as_str(), own.as_str()));
    assert_eq!(home.json()["mcpServers"]["other"], others);
    assert_eq!(home.json()["x"], json!([1]));
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains(&format!("\"{}\"", new.url))
    );
    assert_eq!(new.tokens(), ["claude", "gravity"]);
    // No token went back to the address the machine left.
    assert_eq!(old.requests(), 0);

    let after = home.tree();
    let again = home.connect(&new.url, &["--yes"]);
    exits(&again, 0);
    assert!(
        out(&again).ends_with(&format!(
            "every place already names {}; nothing to write\n",
            new.url
        )),
        "{}",
        out(&again)
    );
    assert_eq!(home.tree(), after);

    // The entry connect wrote is still the installer's own: a rerun of the
    // installer's step changes nothing, and the way back works.
    home.install(&new.url, &own);
    assert_eq!(pair(&home.entry()), (new.url.as_str(), own.as_str()));
    exits(&home.connect(&old.url, &["--yes"]), 0);
    assert_eq!(pair(&home.entry()), (old.url.as_str(), own.as_str()));
}

#[test]
fn a_token_the_new_bank_refuses_leaves_the_old_pair_and_the_others_move() {
    let home = Home::with_antigravity();
    let (old, new) = (
        Daemon::start(true, &["claude", "gravity"]),
        Daemon::start(true, &["claude"]),
    );
    let claude = home.token("claude.token", "claude");
    let own = home.token("own.token", "gravity");
    home.install(&old.url, &own);
    let config = home.claude(&old.url, &claude);
    let before = std::fs::read(home.config()).unwrap();

    let applied = home.connect(&new.url, &["--yes"]);
    exits(&applied, 5);
    let told = err(&applied);
    assert!(
        told.contains(&format!(
            "connect: Google Antigravity was not re-pointed and still names {} (the daemon at {} refused token file {own}",
            old.url, new.url
        )) && told.contains(&format!(
            "pseudolife-mcp connect {} --read-code --client antigravity (",
            new.url
        )),
        "{told}"
    );
    assert_eq!(told.matches("Google Antigravity").count(), 1, "{told}");
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains(&format!("\"{}\"", new.url))
    );
    // The report a move reads carries the same line, once, in the row.
    home.claude(&old.url, &claude);
    let report = home.connect(&new.url, &["--yes", "--json"]);
    exits(&report, 5);
    let report: Value = serde_json::from_slice(&report.stdout).unwrap();
    let row = report["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["client"] == "antigravity")
        .unwrap();
    assert_eq!(row["state"], "manual");
    assert_eq!(row["detail"], report["error"]);
    assert_eq!(report["only_antigravity_left"], true);

    // The command it names finishes the job, and asked alone about the
    // entry's own token connect refuses with nothing written.
    let args = ["--client", "antigravity", "--yes", "--leaving", &old.url];
    let alone = home.connect(&new.url, &args);
    exits(&alone, 4);
    assert!(
        err(&alone).contains("No registration was written"),
        "{alone:?}"
    );
    let alone = home.connect(&new.url, &[&args[..], &["--json"]].concat());
    exits(&alone, 4);
    let alone: Value = serde_json::from_slice(&alone.stdout).unwrap();
    assert_eq!(alone["only_antigravity_left"], true);
    assert_eq!(alone["rows"][0]["state"], "manual");
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
    let args = ["--client", "antigravity", "--token-file", &claude, "--yes"];
    exits(&home.connect(&new.url, &args), 0);
    assert_eq!(pair(&home.entry()), (new.url.as_str(), claude.as_str()));
}

#[test]
fn an_entry_that_is_not_the_installers_is_left_as_it_is_and_its_token_stays_home() {
    let (old, other, new) = (
        Daemon::start(true, &["claude"]),
        Daemon::start(true, &["gravity"]),
        Daemon::start(true, &["claude"]),
    );
    type Edit = fn(&mut Value);
    let customise: [(&str, Edit); 6] = [
        ("an argument", |e| e["args"] = json!(["--verbose"])),
        ("another command", |e| e["command"] = json!("/opt/mine")),
        ("a client setting", |e| e["disabled"] = json!(false)),
        ("an environment setting", |e| e["env"]["MINE"] = json!("1")),
        ("a literal token", |e| {
            e["env"]["PSEUDOLIFE_MCP_TOKEN"] = json!("literal")
        }),
        // Exactly the installer's form, but no installer wrote this pair.
        ("a hand-edited address", |e| {
            e["env"][URL] = json!("http://127.0.0.1:9")
        }),
    ];
    for (what, change) in customise {
        let home = Home::with_antigravity();
        let claude = home.token("claude.token", "claude");
        let own = home.token("own.token", "gravity");
        home.install(&old.url, &own);
        let mut entry = home.entry();
        change(&mut entry);
        let before = home.write_entry(&entry);
        let config = home.claude(&old.url, &claude);
        let applied = home.connect(&new.url, &["--yes"]);
        exits(&applied, 0);
        let told = out(&applied);
        assert_eq!(
            told.matches("manual   antigravity registration").count(),
            1,
            "{what}: {told}"
        );
        assert_eq!(std::fs::read(home.config()).unwrap(), before, "{what}");
        assert!(
            std::fs::read_to_string(&config)
                .unwrap()
                .contains(&format!("\"{}\"", new.url))
        );
        if what != "a hand-edited address" {
            // Naming the client and giving a token changes nothing about a
            // customised entry.
            let args = ["--client", "antigravity", "--token-file", &claude, "--yes"];
            exits(&home.connect(&new.url, &args), 3);
            assert_eq!(std::fs::read(home.config()).unwrap(), before, "{what}");
        }
    }
    // An installer's entry for a third bank, which nobody asked to leave.
    let home = Home::with_antigravity();
    let claude = home.token("claude.token", "claude");
    let own = home.token("own.token", "gravity");
    home.install(&other.url, &own);
    home.claude(&old.url, &claude);
    let before = std::fs::read(home.config()).unwrap();
    for _ in 0..2 {
        let applied = home.connect(&new.url, &["--yes"]);
        exits(&applied, 0);
        assert!(
            out(&applied).contains(&format!(
                "it names {}, which no other registration here names",
                other.url
            )),
            "{applied:?}"
        );
        assert_eq!(std::fs::read(home.config()).unwrap(), before);
    }
    assert_eq!(new.tokens(), ["claude"]);
    assert_eq!(old.requests() + other.requests(), 0);
}

#[test]
fn a_customised_entry_that_already_names_the_bank_needs_nothing() {
    let home = Home::with_antigravity();
    let bank = Daemon::start(true, &["claude"]);
    let before = home.write_entry(
        &json!({"command": "/opt/mine", "args": ["x"], "env": {URL: bank.url, FILE: "/t"}}),
    );
    let applied = home.connect(&bank.url, &["--yes"]);
    exits(&applied, 0);
    assert!(
        out(&applied).contains("  current  antigravity registration"),
        "{applied:?}"
    );
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
}

#[test]
fn a_given_token_and_the_address_change_together() {
    let home = Home::with_antigravity();
    let (old, new) = (
        Daemon::start(true, &["claude", "gravity"]),
        Daemon::start(true, &["fresh"]),
    );
    let claude = home.token("claude.token", "claude");
    let own = home.token("own.token", "gravity");
    let fresh = home.token("fresh.token", "fresh");
    home.install(&old.url, &own);
    home.claude(&old.url, &claude);
    exits(
        &home.connect(&new.url, &["--token-file", &fresh, "--yes"]),
        0,
    );
    assert_eq!(pair(&home.entry()), (new.url.as_str(), fresh.as_str()));
    assert_eq!(new.tokens(), ["fresh"]);

    // The same address with a new token, as pairing again gives it.
    let again = Home::with_antigravity();
    let old_file = again.token("own.token", "gravity");
    let new_file = again.token("fresh.token", "fresh");
    again.install(&new.url, &old_file);
    exits(
        &again.connect(&new.url, &["--token-file", &new_file, "--yes"]),
        0,
    );
    assert_eq!(pair(&again.entry()), (new.url.as_str(), new_file.as_str()));
    // The old file keeps its token: a late save may name it again.
    assert_eq!(std::fs::read_to_string(&old_file).unwrap(), "gravity");
    assert_eq!(new.tokens(), ["fresh"]);
}

#[test]
fn another_clients_refusal_leaves_antigravity_untouched() {
    let home = Home::with_antigravity();
    let (old, new) = (
        Daemon::start(true, &["claude", "gravity"]),
        Daemon::start(true, &["gravity"]),
    );
    let claude = home.token("claude.token", "claude");
    let own = home.token("own.token", "gravity");
    home.install(&old.url, &own);
    home.claude(&old.url, &claude);
    let before = home.tree();
    exits(&home.connect(&new.url, &["--yes"]), 4);
    assert_eq!(home.tree(), before);
}

/// A later client's write fails after an earlier one was written: the
/// rollback leaves Antigravity's file as if it had never been considered.
#[cfg(unix)]
#[test]
fn a_rollback_of_the_others_never_meets_an_antigravity_write() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::with_antigravity();
    let new = Daemon::start(true, &["claude", "gravity"]);
    let claude = home.token("claude.token", "claude");
    let own = home.token("own.token", "gravity");
    home.install("http://127.0.0.1:9", &own);
    let config = home.claude("http://127.0.0.1:9", &claude);
    let gemini = home.register(".gemini/settings.json", "http://127.0.0.1:9", &claude);
    let before = [&config, &gemini, &home.config()].map(|path| std::fs::read(path).unwrap());
    let folder = home.0.join(".gemini");
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    if std::fs::write(folder.join("probe"), "").is_ok() {
        return; // root ignores the mode
    }
    let failed = home.connect(&new.url, &["--yes"]);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    exits(&failed, 1);
    assert!(out(&failed).contains("restored"), "{failed:?}");
    assert_eq!(
        [&config, &gemini, &home.config()].map(|path| std::fs::read(path).unwrap()),
        before
    );
    exits(&home.connect(&new.url, &["--yes"]), 0);
    assert_eq!(pair(&home.entry()), (new.url.as_str(), own.as_str()));
}

#[test]
fn hand_written_entries_use_this_machines_own_connection_or_stay() {
    let guide = |home: &Home| {
        json!({"command": home.launcher(), "args": [], "env": {
            "PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1"}})
    };
    let (old, new) = (
        Daemon::start(true, &["shared", "gravity"]),
        Daemon::start(true, &["shared", "gravity"]),
    );
    // Completed by hand with Gemini CLI's address and token file.
    let home = Home::with_antigravity();
    let shared = home.token("shared.token", "shared");
    home.register(".gemini/settings.json", &old.url, &shared);
    let mut entry = guide(&home);
    entry["env"][URL] = json!(old.url);
    entry["env"][FILE] = json!(shared);
    home.write_entry(&entry);
    exits(&home.connect(&new.url, &["--yes"]), 0);
    borrowed(&home, &new.url, &shared, "shared");
    assert_eq!(home.json()["mcpServers"]["other"]["disabled"], json!(true));

    // The old guide's two settings: the other registrations send one token
    // to the bank on another machine.
    let away = new.away();
    let home = Home::with_antigravity();
    let first = home.token("claude.token", "shared");
    let second = home.token("gemini.token", "shared");
    home.claude(&old.url, &first);
    home.register(".gemini/settings.json", &old.url, &second);
    home.write_entry(&guide(&home));
    exits(&home.connect(&away, &["--yes"]), 0);
    borrowed(&home, &away, &first, "shared");

    // They send two different ones: which is this client's is not guessed.
    let home = Home::with_antigravity();
    let first = home.token("claude.token", "shared");
    let second = home.token("gemini.token", "gravity");
    home.claude(&old.url, &first);
    home.register(".gemini/settings.json", &old.url, &second);
    let before = home.write_entry(&guide(&home));
    let applied = home.connect(&away, &["--yes"]);
    exits(&applied, 0);
    assert!(
        out(&applied).contains("it names no token file"),
        "{applied:?}"
    );
    assert_eq!(std::fs::read(home.config()).unwrap(), before);

    // Another file at the same address belongs to nobody we know. Named with
    // a token, the client's entry is taken over.
    let own = home.token("own.token", "gravity");
    let mut entry = guide(&home);
    entry["env"][URL] = json!(old.url);
    entry["env"][FILE] = json!(own);
    let before = home.write_entry(&entry);
    home.claude(&old.url, &first);
    let applied = home.connect(&new.url, &["--yes"]);
    exits(&applied, 0);
    assert!(
        out(&applied).contains("it was not written by the installer"),
        "{applied:?}"
    );
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
    let args = ["--client", "antigravity", "--token-file", &own, "--yes"];
    exits(&home.connect(&new.url, &args), 0);
    assert_eq!(pair(&home.entry()), (new.url.as_str(), own.as_str()));
    assert_eq!(old.requests(), 0);
}

#[test]
fn a_bank_without_a_token_and_a_missing_token_file() {
    let home = Home::with_antigravity();
    let (open, bank) = (Daemon::start(false, &[]), Daemon::start(true, &["gravity"]));
    home.write_entry(&json!({"command": home.launcher(), "args": [], "env": {
        "PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1"}}));
    exits(&home.connect(&open.url, &["--yes"]), 0);
    assert_eq!(pair(&home.entry()), (open.url.as_str(), "(unset)"));
    exits(&home.connect(&open.url, &["--yes"]), 0);

    // The next bank needs a token, and this machine knows none for it.
    let before = std::fs::read(home.config()).unwrap();
    exits(&home.connect(&bank.url, &["--yes"]), 3);
    assert_eq!(std::fs::read(home.config()).unwrap(), before);

    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    home.install(&bank.url, &own);
    std::fs::remove_file(&own).unwrap();
    let before = std::fs::read(home.config()).unwrap();
    let missing = home.connect(&bank.url, &["--yes"]);
    exits(&missing, 3);
    assert!(
        out(&missing).contains(&format!("its token file {own} is missing")),
        "{missing:?}"
    );
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
}

/// Antigravity saves its file after the plan was made and checked.
#[test]
fn a_save_during_the_run_is_kept_and_a_changed_entry_is_left() {
    let bank = Daemon::start(true, &["gravity"]);
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    home.install("http://127.0.0.1:9", &own);
    let save = |edit: fn(&mut Value)| {
        let config = home.config();
        let hook: Hook = Box::new(move || {
            let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
            edit(&mut data);
            std::fs::write(&config, data.to_string()).unwrap();
        });
        *bank.before_write.lock().unwrap() = Some(hook);
    };
    save(|data| data["mcpServers"]["late"] = json!({"command": "late", "disabled": true}));
    exits(&home.connect(&bank.url, &MOVED), 0);
    assert_eq!(pair(&home.entry()), (bank.url.as_str(), own.as_str()));
    assert_eq!(
        home.json()["mcpServers"]["late"],
        json!({"command": "late", "disabled": true})
    );

    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    home.install("http://127.0.0.1:9", &own);
    let config = home.config();
    *bank.before_write.lock().unwrap() = Some(Box::new(move || {
        let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        data["mcpServers"][SERVER]["args"] = json!(["mine"]);
        std::fs::write(&config, data.to_string()).unwrap();
    }));
    let changed = home.connect(&bank.url, &MOVED);
    exits(&changed, 1);
    assert!(
        err(&changed).contains("its entry changed after the plan was shown"),
        "{changed:?}"
    );
    assert_eq!(home.entry()["args"], json!(["mine"]));
    assert_eq!(pair(&home.entry()), ("http://127.0.0.1:9", own.as_str()));
}

/// Run connect while another setup holds Antigravity's lock: the others are
/// written, its entry is not. Returns the command the run names.
fn stop_before_antigravity(home: &Home, url: &str, args: &[&str]) -> Vec<String> {
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(home.config().with_file_name(".pseudolife-setup.lock"))
        .unwrap();
    lock.lock().unwrap();
    let before = std::fs::read(home.config()).unwrap();
    let output = home.connect(url, args);
    exits(&output, 5);
    let told = err(&output);
    // The same command stands on the screen before anything is written, for
    // a run that cannot say anything any more.
    let (_, early) = out(&output)
        .split_once("If this run is stopped before that: ")
        .map(|(a, b)| (a.to_owned(), b.lines().next().unwrap().to_owned()))
        .unwrap();
    assert!(told.trim_end().ends_with(&early), "{output:?}");
    assert!(told.contains("setup is in progress"), "{output:?}");
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
    lock.unlock().unwrap();
    let (_, command) = told
        .trim_end()
        .split_once("To finish it: pseudolife-mcp ")
        .unwrap();
    // The command, up to the note on where the code comes from.
    assert!(
        command.contains("(pseudolife-mcp invite <new name> on"),
        "{command}"
    );
    let command = command
        .split_once(" (")
        .map_or(command, |(command, _)| command);
    assert!(!command.contains("--token-file"), "{command}");
    command.split_whitespace().map(str::to_owned).collect()
}

/// The others are written and Antigravity's step is not reached. Nothing is
/// remembered: the command the run names finishes it. The same command again
/// leaves an entry that names a bank, and says what moves it.
#[test]
fn the_named_command_finishes_a_run_that_stopped_before_antigravity() {
    let bank = Daemon::start(true, &["claude", "gravity", "fresh"]);
    let away = "http://127.0.0.1:9";
    for kind in ["guide", "by hand", "installed"] {
        for given in [true, false] {
            if !given && kind != "installed" {
                continue; // Without a token these are not this run's to move.
            }
            let home = Home::with_antigravity();
            let claude = home.token("claude.token", "claude");
            let own = home.token("own.token", "gravity");
            let fresh = home.token("fresh.token", "fresh");
            home.install(away, &own);
            if kind != "installed" {
                let mut entry = json!({"command": home.launcher(), "args": [], "env": {
                    "PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1"}});
                if kind == "by hand" {
                    entry["env"][URL] = json!(away);
                    entry["env"][FILE] = json!(claude);
                }
                home.write_entry(&entry);
            }
            home.claude(away, &claude);
            let mut args = vec!["--yes"];
            if given {
                args.extend(["--token-file", &fresh]);
            }
            let command = stop_before_antigravity(&home, &bank.url, &args);
            let before = std::fs::read(home.config()).unwrap();
            // The plain command again leaves it, and says so.
            let sent = bank.tokens();
            let plain = home.connect(&bank.url, &args);
            exits(&plain, 0);
            let told = out(&plain);
            if kind == "guide" {
                // It names no bank, so the same command just completes it.
                let entry = home.entry();
                assert_eq!(pair(&entry), (bank.url.as_str(), fresh.as_str()));
                continue;
            }
            assert!(
                told.contains("  manual   antigravity registration"),
                "{told}"
            );
            let (_, row) = told.split_once("manual   antigravity").unwrap();
            assert!(
                row.contains("--read-code --client antigravity") && !row.contains("--token-file"),
                "{row}"
            );
            assert_eq!(std::fs::read(home.config()).unwrap(), before);
            assert_eq!(bank.tokens(), sent);
            let mut named: Vec<&str> = command.iter().map(String::as_str).collect();
            named.push("--yes");
            exits(&home.run(&named, "ABCD-EFGH-JKMN\n"), 0);
            let entry = home.entry();
            let (url, file) = pair(&entry);
            assert_eq!(url, bank.url, "{kind}");
            assert!(file.ends_with("laptop.token"), "{kind}: {file}");
            let after = home.tree();
            exits(&home.connect(&bank.url, &["--yes"]), 0);
            assert_eq!(home.tree(), after, "{kind}");
        }
    }
}

/// An entry nobody proved ours names another client's file. The same token in
/// the file the user gives makes it no current entry.
#[test]
fn an_unproven_entry_with_another_file_is_repaired_not_trusted() {
    let bank = Daemon::start(true, &["fresh"]);
    let home = Home::with_antigravity();
    let theirs = home.token("gemini.token", "fresh");
    let given = home.token("claude-code.token", "fresh");
    let before = home.write_entry(&json!({"command": home.launcher(), "args": [], "env": {
        "PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1",
        URL: bank.url, FILE: theirs}}));
    exits(
        &home.connect(&bank.url, &["--token-file", &given, "--yes"]),
        3,
    );
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
    let args = ["--token-file", &given, "--client", "antigravity", "--yes"];
    exits(&home.connect(&bank.url, &args), 0);
    borrowed(&home, &bank.url, &given, "fresh");
}

/// The bank takes the pairing and its reply is lost. The retry connect names
/// is limited to the client the user named: the others keep their bank.
#[test]
fn the_retry_of_a_lost_pairing_changes_no_other_client() {
    let bank = Daemon::start(true, &["claude"]);
    bank.lost_pairing.store(true, Ordering::SeqCst);
    let home = Home::with_antigravity();
    let away = "http://127.0.0.1:9";
    let own = home.token("own.token", "gravity");
    let claude = home.token("claude.token", "claude");
    home.install(away, &own);
    let others = home.claude(away, &claude);
    let before = std::fs::read(&others).unwrap();
    let args = [
        "connect",
        &bank.url,
        "--read-code",
        "--yes",
        "--leaving",
        away,
    ];
    let lost = home.run(
        &[&args[..], &["--client", "antigravity"]].concat(),
        "ABCD-EFGH-JKMN\n",
    );
    exits(&lost, 4);
    let told = err(&lost);
    let (_, retry) = told.split_once("Re-run `pseudolife-mcp ").unwrap();
    let (retry, _) = retry.split_once('`').unwrap();
    let limited = format!("connect <url> --client antigravity --leaving {away} --token-file ");
    assert!(retry.starts_with(&limited), "{retry}");
    let retry = retry.replace("<url>", &bank.url);
    let mut named: Vec<&str> = retry.split_whitespace().collect();
    named.push("--yes");
    exits(&home.run(&named, ""), 0);
    assert_eq!(pair(&home.entry()).0, bank.url);
    assert_eq!(std::fs::read(&others).unwrap(), before);
    // A run for every client stays one: named so, or as before.
    for (named, says) in [(&[][..], ""), (&["--client", "all"][..], " --client all")] {
        let all = home.run(&[&args[..], named].concat(), "ABCD-EFGH-JKMN\n");
        exits(&all, 4);
        let retry = format!("connect <url>{says} --leaving {away} --token-file ");
        assert!(err(&all).contains(&retry), "{all:?}");
    }
    // An address with brackets is one word in every shell.
    let bracketed = [
        "connect",
        &bank.url,
        "--read-code",
        "--yes",
        "--leaving",
        "http://[::1]:9",
    ];
    let quoted = home.run(&bracketed, "ABCD-EFGH-JKMN\n");
    exits(&quoted, 4);
    assert!(
        err(&quoted).contains("connect <url> --leaving \"http://[::1]:9\" --token-file "),
        "{quoted:?}"
    );
    // A file name is no template.
    let odd = home
        .0
        .join(".pseudolife-mcp")
        .join("{selection}{path}.token");
    let odd = odd.to_str().unwrap();
    let kept = home.run(
        &[&args[..], &["--token-file", odd]].concat(),
        "ABCD-EFGH-JKMN\n",
    );
    exits(&kept, 4);
    assert!(
        err(&kept).contains(&format!("--token-file {odd}` once")),
        "{kept:?}"
    );
}

/// A bank without tokens cannot pair: its command works without a code.
#[test]
fn an_open_bank_is_finished_without_a_pairing_code() {
    let bank = Daemon::start(false, &[]);
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    home.write_entry(&json!({"command": home.launcher(), "args": [], "env": {
        "PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1",
        URL: "http://127.0.0.1:9", FILE: own}}));
    let left = home.connect(&bank.url, &["--yes"]);
    exits(&left, 3);
    let command = format!("pseudolife-mcp connect {} --client antigravity", bank.url);
    assert!(
        out(&left).contains(&command) && !out(&left).contains("--read-code"),
        "{left:?}"
    );
    exits(
        &home.connect(&bank.url, &["--client", "antigravity", "--yes"]),
        0,
    );
    assert_eq!(pair(&home.entry()), (bank.url.as_str(), "(unset)"));
    assert!(bank.tokens().is_empty());
}

/// The file a copy was taken from changes before the run ends: the entry and
/// its copy are right, and the run says so.
#[test]
fn a_source_that_changes_after_the_write_disturbs_nothing() {
    let bank = Daemon::start(true, &["fresh"]);
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    let fresh = home.token("claude-code.token", "fresh");
    home.install("http://127.0.0.1:9", &own);
    let (config, url, file) = (home.config(), bank.url.clone(), fresh.clone());
    *bank.after_write.lock().unwrap() = Some(Box::new(move || {
        if std::fs::read_to_string(&config).unwrap().contains(&url) {
            std::fs::write(&file, "changed-token").unwrap();
        }
    }));
    exits(
        &home.connect(&bank.url, &["--token-file", &fresh, "--yes"]),
        0,
    );
    borrowed(&home, &bank.url, &fresh, "fresh");
}

/// An entry of ours that goes to a bank without tokens: its own token is for
/// the bank it names. It is not sent, and not needed when its file is gone.
#[test]
fn an_open_bank_never_gets_the_entrys_own_token() {
    let bank = Daemon::start(false, &[]);
    for lost in [false, true] {
        let home = Home::with_antigravity();
        let own = home.token("own.token", "gravity");
        let claude = home.token("claude.token", "claude");
        home.install("http://127.0.0.1:9", &own);
        // Another client at another address: the entry is not asked to leave.
        home.claude(&bank.url, &claude);
        if lost {
            std::fs::remove_file(&own).unwrap();
        }
        let left = home.connect(&bank.url, &["--yes"]);
        exits(&left, 0);
        let command = format!("pseudolife-mcp connect {} --client antigravity", bank.url);
        assert!(out(&left).contains(&command), "{left:?}");
        let args = ["--client", "antigravity", "--yes"];
        exits(&home.connect(&bank.url, &args), 0);
        assert_eq!(pair(&home.entry()), (bank.url.as_str(), "(unset)"));
        assert_eq!(Path::new(&own).exists(), !lost);
        let after = home.tree();
        exits(&home.connect(&bank.url, &args), 0);
        assert_eq!(home.tree(), after);
    }
    assert!(!bank.tokens().contains(&"gravity".to_owned()));
}

/// A token file that is there but that Antigravity cannot read is as good as
/// lost, also when the entry already names the bank: it is never "current".
#[test]
fn a_token_file_that_cannot_be_used_is_no_current_entry() {
    let (open, bank) = (Daemon::start(false, &[]), Daemon::start(true, &["gravity"]));
    let empty: fn(&Path) = |file| std::fs::write(file, "").unwrap();
    let damaged: fn(&Path) = |file| std::fs::write(file, "two words").unwrap();
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut faults = vec![("empty", empty), ("damaged", damaged)];
    #[cfg(unix)]
    {
        let shared: fn(&Path) = |file| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644)).unwrap();
        };
        let link: fn(&Path) = |file| {
            let real = file.with_file_name("real.token");
            std::fs::rename(file, &real).unwrap();
            std::os::unix::fs::symlink(real, file).unwrap();
        };
        faults.extend([("shared", shared), ("link", link)]);
    }
    let named = ["--client", "antigravity", "--yes"];
    for (kind, fault) in faults {
        // A bank without tokens needs none: the entry gets the address alone.
        let home = Home::with_antigravity();
        let own = home.token("own.token", "gravity");
        home.install(&open.url, &own);
        let settled = home.tree();
        exits(&home.connect(&open.url, &named), 0);
        assert_eq!(home.tree(), settled, "{kind}");
        fault(Path::new(&own));
        let broken = std::fs::read(&own).unwrap();
        exits(&home.connect(&open.url, &named), 0);
        let entry = home.entry();
        assert_eq!(pair(&entry), (open.url.as_str(), "(unset)"), "{kind}");
        assert_eq!(std::fs::read(&own).unwrap(), broken, "{kind}");
        let settled = home.tree();
        exits(&home.connect(&open.url, &named), 0);
        assert_eq!(home.tree(), settled, "{kind}");

        // Any other bank: the entry stays, and pairing finishes it.
        let home = Home::with_antigravity();
        let own = home.token("own.token", "gravity");
        home.install(&bank.url, &own);
        exits(&home.connect(&bank.url, &named), 0);
        fault(Path::new(&own));
        let before = home.tree();
        let left = home.connect(&bank.url, &named);
        exits(&left, 3);
        let says = format!("its token file {own} cannot be used");
        let command = format!("connect {} --read-code --client antigravity", bank.url);
        assert!(
            out(&left).contains(&says) && out(&left).contains(&command),
            "{kind}: {left:?}"
        );
        assert_eq!(home.tree(), before, "{kind}");
        let args = [
            "connect",
            &bank.url,
            "--read-code",
            "--client",
            "antigravity",
            "--yes",
        ];
        exits(&home.run(&args, "ABCD-EFGH-JKMN\n"), 0);
        assert_eq!(pair(&home.entry()).0, bank.url, "{kind}");
        assert_ne!(pair(&home.entry()).1, own, "{kind}");
    }
    assert!(open.tokens().is_empty());
}

/// A row that leaves an entry names no token file, whatever this run was
/// given: by the time somebody follows it the file may hold another token.
#[test]
fn a_row_names_no_token_file() {
    let bank = Daemon::start(true, &["fresh"]);
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    home.write_entry(&json!({"command": home.launcher(), "args": [], "env": {
        "PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1",
        URL: "http://127.0.0.1:9", FILE: own}}));
    let new = home.0.join(".pseudolife-mcp").join("new.token");
    let new = new.to_str().unwrap();
    let managed = home.token("claude-code.token", "fresh");
    let usable = home.token("fresh.token", "fresh");
    for args in [
        vec!["--read-token", "--token-file", new],
        vec!["--read-code", "--token-file", new],
        vec!["--read-code"],
        vec!["--token-file", &managed],
        vec!["--token-file", &usable],
    ] {
        let mut argv = vec!["connect", &bank.url, "--yes"];
        argv.extend(&args);
        let left = home.run(&argv, "ABCD-EFGH-JKMN\n");
        exits(&left, 3);
        let told = out(&left);
        let (_, advice) = told.split_once("If it should use this bank: ").unwrap();
        assert!(
            advice.contains("--read-code --client antigravity") && !advice.contains("--token-file"),
            "{args:?}: {advice}"
        );
    }
    assert!(bank.tokens().is_empty());
}

/// The same command with the given token file gone: that is not "nothing to
/// write", whichever way the entry came to name the file.
#[test]
fn a_given_token_file_that_is_gone_is_no_current_entry() {
    let bank = Daemon::start(true, &["fresh"]);
    let home = Home::with_antigravity();
    let fresh = home.token("fresh.token", "fresh");
    home.install(&bank.url, &fresh);
    let args = ["--token-file", fresh.as_str(), "--yes"];
    exits(&home.connect(&bank.url, &args), 0);
    std::fs::remove_file(&fresh).unwrap();
    let before = std::fs::read(home.config()).unwrap();
    exits(&home.connect(&bank.url, &args), 4);
    let mut entry = home.entry();
    entry["command"] = json!(home.launcher());
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
    assert_eq!(home.entry(), entry);
}

/// The run stops after the check, and the given file changes. Following the
/// command sends nothing of what the file holds then.
#[test]
fn the_named_command_never_sends_what_a_file_holds_later() {
    let bank = Daemon::start(true, &["fresh"]);
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    let fresh = home.token("claude-code.token", "fresh");
    home.install(&bank.url, &own);
    home.claude("http://127.0.0.1:9", &own);
    // The same address with a new token: nothing in the entry shows later
    // that it was to change, so the line on the screen has to.
    let args = ["--token-file", fresh.as_str(), "--yes"];
    let command = stop_before_antigravity(&home, &bank.url, &args);
    std::fs::write(&fresh, "changed-token").unwrap();
    let mut named: Vec<&str> = command.iter().map(String::as_str).collect();
    named.push("--yes");
    exits(&home.run(&named, "ABCD-EFGH-JKMN\n"), 0);
    let entry = home.entry();
    let (url, file) = pair(&entry);
    assert_eq!(url, bank.url);
    assert!(file.ends_with("laptop.token"), "{file}");
    assert!(!bank.tokens().contains(&"changed-token".to_owned()));
}

/// A file only Antigravity uses changes between the bank's two checks: what
/// was read once is sent, and the entry is not written.
#[test]
fn a_given_token_file_that_changes_during_the_check_is_not_sent() {
    let bank = Daemon::start(true, &["fresh"]);
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    let fresh = home.token("fresh.token", "fresh");
    home.install("http://127.0.0.1:9", &own);
    let before = std::fs::read(home.config()).unwrap();
    let file = fresh.clone();
    *bank.after_check.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(&file, "changed-token").unwrap();
    }));
    let changed = home.connect(&bank.url, &["--token-file", &fresh, "--yes"]);
    exits(&changed, 1);
    // Nor does the command name a file that holds something else by now.
    assert!(
        err(&changed).contains("its token file changed after it was checked")
            && err(&changed).contains("--read-code --client antigravity"),
        "{changed:?}"
    );
    assert_eq!(bank.tokens(), ["fresh"]);
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
}

/// The token file changes between the bank's two checks, or after them: only
/// what was read once is sent, and the entry is not written.
#[test]
fn a_token_file_that_changes_during_the_check_is_not_sent() {
    let bank = Daemon::start(true, &["gravity"]);
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    home.install("http://127.0.0.1:9", &own);
    let before = std::fs::read(home.config()).unwrap();
    let file = own.clone();
    *bank.after_check.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(&file, "changed-token").unwrap();
    }));
    let changed = home.connect(&bank.url, &MOVED);
    exits(&changed, 1);
    assert!(
        err(&changed).contains("its token file changed after it was checked"),
        "{changed:?}"
    );
    assert_eq!(bank.tokens(), ["gravity"]);
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
}

/// The commands the messages name, on an entry with the old guide's two
/// settings, on one completed by hand and on the installer's own.
#[test]
fn a_pairing_code_or_a_token_file_finishes_any_entry_of_ours() {
    let bank = Daemon::start(true, &["fresh"]);
    let guide = |home: &Home| {
        json!({"command": home.launcher(), "args": [], "env": {
            "PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1"}})
    };
    for (kind, from) in [
        ("guide", ""),
        ("by hand", "http://127.0.0.1:9"),
        ("installed", "http://127.0.0.1:9"),
        ("installed", bank.url.as_str()),
    ] {
        for code in [true, false] {
            let home = Home::with_antigravity();
            let own = home.token("own.token", "gravity");
            let fresh = home.token("fresh.token", "fresh");
            let mut entry = guide(&home);
            if kind == "installed" {
                home.install(from, &own);
            } else {
                if kind == "by hand" {
                    entry["env"][URL] = json!(from);
                    entry["env"][FILE] = json!(own);
                }
                home.write_entry(&entry);
            }
            let mut args = vec!["connect", &bank.url, "--client", "antigravity", "--yes"];
            if code {
                args.push("--read-code");
            } else {
                args.extend(["--token-file", &fresh]);
            }
            let output = home.run(&args, "ABCD-EFGH-JKMN\n");
            exits(&output, 0);
            let entry = home.entry();
            let (url, file) = pair(&entry);
            assert_eq!(url, bank.url, "{kind}");
            if code {
                assert!(file.ends_with("laptop.token"), "{kind}: {file}");
            } else {
                assert_eq!(file, fresh, "{kind}");
            }
        }
    }
    assert!(!bank.tokens().contains(&"gravity".to_owned()));
}

/// `claude-code.token` belongs to Claude Code's setup: Antigravity's entry
/// gets its own copy.
#[test]
fn a_file_of_another_clients_setup_is_copied_and_never_named() {
    let bank = Daemon::start(true, &["claude"]);
    let home = Home::with_antigravity();
    let shared = home.token("claude-code.token", "claude");
    let own = home.token("own.token", "gravity");
    home.install("http://127.0.0.1:9", &own);
    let given = ["--token-file", shared.as_str(), "--yes"];
    let applied = home.connect(&bank.url, &given);
    exits(&applied, 0);
    assert!(
        out(&applied).contains(&format!("-> a private copy of {shared}")),
        "{applied:?}"
    );
    let entry = home.entry();
    let (url, copy) = pair(&entry);
    assert_eq!(url, bank.url);
    assert!(
        copy != shared && copy.contains("antigravity-local."),
        "{copy}"
    );
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "claude");
    // The same command again: the copy is recognised.
    let after = home.tree();
    exits(&home.connect(&bank.url, &given), 0);
    assert_eq!(home.tree(), after);
    std::fs::write(&shared, "changed-token").unwrap();
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "claude");

    // The file an entry of ours names has become one of them, and nobody
    // sends it to the target.
    #[cfg(unix)]
    {
        let home = Home::with_antigravity();
        let own = home.token("own.token", "another");
        home.install("http://127.0.0.1:9", &own);
        std::os::unix::fs::symlink(&own, home.0.join(".pseudolife-mcp/claude-code.token")).unwrap();
        let before = std::fs::read(home.config()).unwrap();
        let left = home.connect(&bank.url, &["--yes"]);
        exits(&left, 3);
        assert!(
            out(&left).contains("belongs to another client's setup"),
            "{left:?}"
        );
        assert_eq!(std::fs::read(home.config()).unwrap(), before);
    }
    assert_eq!(bank.tokens(), ["claude"]);
}

/// Another client writes its token file setting with `~`.
#[test]
fn a_shared_token_file_is_found_in_every_spelling() {
    let bank = Daemon::start(true, &["claude"]);
    let home = Home::with_antigravity();
    let file = home.token("c.token", "claude");
    home.claude("http://127.0.0.1:9", "~/.pseudolife-mcp/c.token");
    home.write_entry(&json!({"command": home.launcher(), "args": [], "env": {
        "PSEUDOLIFE_WRITER_ID": "antigravity", "PSEUDOLIFE_MCP_NO_SPAWN": "1"}}));
    exits(&home.connect(&bank.away(), &["--yes"]), 0);
    borrowed(&home, &bank.away(), &file, "claude");
}

/// `move` names the address its bank had: a lone entry for some other bank
/// is not the one that moved.
#[test]
fn a_move_takes_only_the_moved_banks_entry() {
    let (new, other) = (
        Daemon::start(true, &["gravity"]),
        Daemon::start(true, &["gravity"]),
    );
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    home.install(&other.url, &own);
    let before = std::fs::read(home.config()).unwrap();
    let left = home.connect(
        &new.url,
        &["--yes", "--json", "--leaving", "http://127.0.0.1:9"],
    );
    exits(&left, 3);
    assert!(out(&left).contains("so it stays there"), "{left:?}");
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
    assert!(new.tokens().is_empty());
    let old = other.url.as_str();
    exits(&home.connect(&new.url, &["--yes", "--leaving", old]), 0);
    assert_eq!(pair(&home.entry()), (new.url.as_str(), own.as_str()));
    exits(&home.connect(&new.url, &["--leaving", "nowhere"]), 2);
}

/// Nothing says that the bank at the typed address is the entry's own at a new
/// one, so the entry's token is not sent there. Both ways on are named, and
/// each works as printed.
#[test]
fn an_entrys_token_is_offered_only_to_the_bank_that_moved() {
    let away = "http://127.0.0.1:9";
    for args in [&["--yes"][..], &["--yes", "--client", "antigravity"]] {
        let bank = Daemon::start(true, &["gravity"]);
        let home = Home::with_antigravity();
        let own = home.token("own.token", "gravity");
        home.install(away, &own);
        let before = home.tree();
        let left = home.connect(&bank.url, args);
        exits(&left, 3);
        let told = out(&left);
        let same = format!(
            "pseudolife-mcp connect {} --client antigravity --leaving {away} (",
            bank.url
        );
        let other = format!(
            "pseudolife-mcp connect {} --read-code --client antigravity (",
            bank.url
        );
        assert!(told.contains(&same) && told.contains(&other), "{told}");
        assert_eq!(home.tree(), before);
        assert!(bank.tokens().is_empty(), "{:?}", bank.tokens());

        // Another bank: a new token for it, and the old one stays home.
        let pairing = [
            "connect",
            &bank.url,
            "--read-code",
            "--client",
            "antigravity",
            "--yes",
        ];
        exits(&home.run(&pairing, "ABCD-EFGH-JKMN\n"), 0);
        assert_eq!(pair(&home.entry()).0, bank.url);
        assert!(!bank.tokens().contains(&"gravity".to_owned()));

        // The same bank at a new address: the entry's own token goes along.
        home.install(away, &own);
        let moved = ["--client", "antigravity", "--leaving", away, "--yes"];
        exits(&home.connect(&bank.url, &moved), 0);
        assert_eq!(pair(&home.entry()), (bank.url.as_str(), own.as_str()));
    }
}

/// A registration without an address takes one from its environment, which can
/// name any bank. It says nothing about the bank at the default address, so
/// Antigravity's token for that bank is not sent.
#[test]
fn a_registration_without_an_address_leaves_no_bank() {
    let bank = Daemon::start(true, &["claude", "gravity"]);
    let home = Home::with_antigravity();
    let default = "http://127.0.0.1:8765";
    let own = home.token("own.token", "gravity");
    let claude = home.token("claude.token", "claude");
    home.install(default, &own);
    let config = home.claude(default, &claude);
    let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    let env = data["mcpServers"][SERVER]["env"].as_object_mut().unwrap();
    env.remove(URL).unwrap();
    std::fs::write(&config, data.to_string()).unwrap();
    let before = std::fs::read(home.config()).unwrap();
    let moved = home.connect(&bank.url, &["--yes"]);
    exits(&moved, 0);
    let told = out(&moved);
    let command = format!("--client antigravity --leaving {default} (");
    assert!(told.contains(&command), "{told}");
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains(&bank.url)
    );
    assert_eq!(bank.tokens(), ["claude"]);
}

/// `move` names the bank by one spelling of its address and the entry by
/// another. They can be two banks, so the entry stays, and the command that
/// takes it along without a new token is named.
#[test]
fn an_entry_under_another_spelling_of_the_moved_address_names_its_own() {
    let bank = Daemon::start(true, &["gravity"]);
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    home.install("http://localhost:9", &own);
    let before = home.tree();
    let left = home.connect(&bank.url, &[&MOVED[..], &["--json"]].concat());
    exits(&left, 3);
    let command = format!(
        "pseudolife-mcp connect {} --client antigravity --leaving http://localhost:9 (",
        bank.url
    );
    assert!(out(&left).contains(&command), "{left:?}");
    assert_eq!(home.tree(), before);
    assert!(bank.tokens().is_empty());
    let args = [
        "--client",
        "antigravity",
        "--leaving",
        "http://localhost:9",
        "--yes",
    ];
    exits(&home.connect(&bank.url, &args), 0);
    assert_eq!(pair(&home.entry()), (bank.url.as_str(), own.as_str()));

    // Without a token to take along only a new pairing helps.
    home.install("http://localhost:9", &own);
    for lost in [false, true] {
        if lost {
            std::fs::remove_file(&own).unwrap();
        } else {
            std::fs::write(&own, "").unwrap();
        }
        for args in [&MOVED[..], &["--yes", "--client", "antigravity"]] {
            let left = home.connect(&bank.url, args);
            exits(&left, 3);
            let told = out(&left);
            assert!(
                told.contains("--read-code --client antigravity (") && !told.contains("--leaving"),
                "{told}"
            );
        }
    }
}

/// The entry is written, and Antigravity's user or another program puts a
/// different one there before the run ends: that is not a finished move.
#[test]
fn an_entry_replaced_right_after_the_write_is_reported() {
    for (replacement, says) in [
        (
            json!({"command": "/opt/mine", "args": [], "env": {}}),
            "something wrote another one",
        ),
        (
            Value::Null,
            "it is gone. To have it again, rerun the installer",
        ),
        (json!("disabled"), "settings such as disabled"),
        (json!("token"), "is gone or holds another token"),
        (json!("old"), "it is the earlier entry again"),
    ] {
        let bank = Daemon::start(true, &["gravity"]);
        let home = Home::with_antigravity();
        let own = home.token("own.token", "gravity");
        home.install("http://127.0.0.1:9", &own);
        let (config, put, url) = (home.config(), replacement.clone(), bank.url.clone());
        let (token, old) = (own.clone(), home.entry());
        let earlier = old.clone();
        *bank.after_write.lock().unwrap() = Some(Box::new(move || {
            let mut data: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
            // The handshake asks for the health too, before the write.
            if data["mcpServers"][SERVER]["env"][URL] != url {
                return;
            }
            if put == "token" {
                // The entry stands, and what it names is gone.
                let _ = std::fs::remove_file(&token);
                return;
            }
            if put == "old" {
                data["mcpServers"][SERVER] = old.clone();
            } else if put == "disabled" {
                // The same address and token file, and not the same entry.
                data["mcpServers"][SERVER]["disabled"] = json!(true);
            } else if put.is_null() {
                data["mcpServers"].as_object_mut().unwrap().remove(SERVER);
            } else {
                data["mcpServers"][SERVER] = put.clone();
            }
            std::fs::write(&config, data.to_string()).unwrap();
        }));
        let output = home.connect(&bank.url, &[&MOVED[..], &["--json"]].concat());
        exits(&output, 5);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["only_antigravity_left"], true);
        let row = report["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["client"] == "antigravity")
            .unwrap();
        assert_eq!(row["state"], "manual");
        assert_eq!(row["detail"], report["error"]);
        assert!(row["detail"].as_str().unwrap().contains(says), "{row}");
        if replacement == "token" {
            assert_eq!(pair(&home.entry()), (bank.url.as_str(), own.as_str()));
        } else if replacement == "old" {
            assert_eq!(home.entry(), earlier);
        } else if replacement == "disabled" {
            assert_eq!(home.entry()["disabled"], json!(true));
        } else {
            assert_eq!(home.entry(), replacement);
        }
    }
}

/// Antigravity saves its older copy right after the write. The command the
/// run names finishes with the token the bank had accepted, not with the one
/// the entry has again.
#[test]
fn a_late_save_is_finished_with_the_accepted_token() {
    for (name, others) in [
        ("fresh.token", false),
        ("claude-code.token", false),
        // With another client, which has moved by then.
        ("fresh.token", true),
        ("claude-code.token", true),
    ] {
        let bank = Daemon::start(true, &["fresh"]);
        let home = Home::with_antigravity();
        let own = home.token("own.token", "gravity");
        let fresh = home.token(name, "fresh");
        home.install("http://127.0.0.1:9", &own);
        if others {
            home.claude("http://127.0.0.1:9", &own);
        }
        let (config, url) = (home.config(), bank.url.clone());
        let old = std::fs::read(&config).unwrap();
        let saved = old.clone();
        *bank.after_write.lock().unwrap() = Some(Box::new(move || {
            if std::fs::read_to_string(&config).unwrap().contains(&url) {
                std::fs::write(&config, &saved).unwrap();
            }
        }));
        let output = home.connect(&bank.url, &["--token-file", &fresh, "--yes"]);
        exits(&output, 5);
        assert_eq!(std::fs::read(home.config()).unwrap(), old);
        *bank.after_write.lock().unwrap() = None;
        // The given file changes meanwhile.
        if name == "claude-code.token" {
            std::fs::write(&fresh, "changed-token").unwrap();
        }
        let told = err(&output);
        let (_, command) = told
            .trim_end()
            .split_once("To put this bank's back: ")
            .unwrap();
        assert!(!command.contains("--token-file"), "{command}");
        let (command, _) = command.split_once(" (").unwrap();
        let mut named: Vec<&str> = command.split_whitespace().skip(1).collect();
        named.push("--yes");
        exits(&home.run(&named, "ABCD-EFGH-JKMN\n"), 0);
        let entry = home.entry();
        let (url, file) = pair(&entry);
        assert_eq!(url, bank.url);
        assert!(file.ends_with("laptop.token"), "{file}");
        assert!(!bank.tokens().contains(&"changed-token".to_owned()));
    }
}

/// Antigravity's own token says nothing about clients that send none: the
/// bank must answer them before they are moved.
#[test]
fn clients_without_a_token_are_still_checked_beside_antigravity() {
    let bank = Daemon::start(false, &[]);
    bank.no_mcp.store(true, Ordering::SeqCst);
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    home.install("http://127.0.0.1:9", &own);
    let entry = json!({"command": home.launcher(), "env": {
        URL: "http://127.0.0.1:9", "PSEUDOLIFE_MCP_NO_SPAWN": "1"}});
    std::fs::write(
        home.0.join(".claude.json"),
        json!({"mcpServers": {SERVER: entry}}).to_string(),
    )
    .unwrap();
    let before = home.tree();
    exits(&home.connect(&bank.url, &["--yes"]), 4);
    assert_eq!(home.tree(), before);
    bank.no_mcp.store(false, Ordering::SeqCst);
    exits(&home.connect(&bank.url, &["--yes"]), 0);
    assert_eq!(pair(&home.entry()), (bank.url.as_str(), "(unset)"));
    assert!(bank.tokens().is_empty());
}

/// A token typed for Antigravity alone and refused: the file stays, because
/// nothing proves that it is still the one this run made.
#[test]
fn a_refused_new_token_can_be_given_again() {
    let bank = Daemon::start(true, &["fresh"]);
    let home = Home::with_antigravity();
    let own = home.token("own.token", "gravity");
    home.install("http://127.0.0.1:9", &own);
    for name in ["new.token", "claude-code.token"] {
        let file = home.0.join(".pseudolife-mcp").join(name);
        let shown = file.to_str().unwrap();
        let args = [
            "connect",
            &bank.url,
            "--client",
            "antigravity",
            "--read-token",
            "--token-file",
            shown,
            "--yes",
        ];
        let refused = home.run(&args, "wrong\n");
        exits(&refused, 4);
        assert!(
            err(&refused).contains("needs a file name that is not in use yet"),
            "{refused:?}"
        );
        std::fs::remove_file(&file).unwrap();
        exits(&home.run(&args, "fresh\n"), 0);
        std::fs::remove_file(&file).unwrap();
        home.install("http://127.0.0.1:9", &own);
    }
}

/// An interrupted write leaves its marker: connect reports it, touches
/// nothing of Antigravity's, and still moves the other clients.
#[test]
fn an_interrupted_write_is_reported_and_the_others_still_move() {
    let home = Home::with_antigravity();
    let new = Daemon::start(true, &["claude"]);
    let claude = home.token("claude.token", "claude");
    let own = home.token("own.token", "gravity");
    home.install("http://127.0.0.1:9", &own);
    let config = home.claude("http://127.0.0.1:9", &claude);
    let held = home
        .config()
        .with_file_name(format!(".client-native-backup-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&held).unwrap();
    std::fs::write(held.join("antigravity.intent"), "1").unwrap();
    let before = std::fs::read(home.config()).unwrap();
    let applied = home.connect(&new.url, &["--yes"]);
    exits(&applied, 0);
    assert!(
        out(&applied).contains("Interrupted Antigravity recovery"),
        "{applied:?}"
    );
    assert_eq!(std::fs::read(home.config()).unwrap(), before);
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains(&format!("\"{}\"", new.url))
    );
    assert_eq!(new.tokens(), ["claude"]);

    // The marker of a setup that is still running is no interruption.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(home.config().with_file_name(".pseudolife-setup.lock"))
        .unwrap();
    lock.lock().unwrap();
    let busy = home.connect(&new.url, &["--yes"]);
    exits(&busy, 0);
    assert!(
        out(&busy).contains("Another Antigravity setup is in progress")
            && !out(&busy).contains("Interrupted"),
        "{busy:?}"
    );
}

#[test]
fn a_machine_without_antigravity_is_not_told_about_it() {
    let home = Home::new();
    let bank = Daemon::start(true, &["claude"]);
    let nothing = home.connect(&bank.url, &["--yes"]);
    exits(&nothing, 3);
    assert!(
        !format!("{}{}", out(&nothing), err(&nothing))
            .to_lowercase()
            .contains("antigravity"),
        "{nothing:?}"
    );
    let claude = home.token("claude.token", "claude");
    home.claude("http://127.0.0.1:9", &claude);
    let applied = home.connect(&bank.url, &["--yes"]);
    exits(&applied, 0);
    assert!(
        !format!("{}{}", out(&applied), err(&applied))
            .to_lowercase()
            .contains("antigravity"),
        "{applied:?}"
    );
    assert!(!home.config().parent().unwrap().exists());
    // Asked for by name, it is reported as every other client is.
    let named = home.connect(&bank.url, &["--client", "antigravity", "--yes"]);
    exits(&named, 3);
    assert!(
        out(&named).contains("  absent   antigravity registration")
            && out(&named).contains("--client antigravity"),
        "{named:?}"
    );
}
