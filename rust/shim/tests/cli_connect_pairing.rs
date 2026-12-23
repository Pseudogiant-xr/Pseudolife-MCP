//! `connect --code` / `--read-code` end to end against a stand-in daemon in
//! a throwaway home: the code is redeemed only on an applying run, after
//! the plan; the paired token file is owner-only and kept whatever happens
//! next; refusals change nothing.
mod common;

use common::cli::{cleared_command, native_text};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};

const CODE: &str = "abcd-efgh-jkmn";

/// `connect --yes` re-points a Windows User-scope daemon URL it finds and
/// re-creates an unattended-update scheduled task it finds, and these tests
/// run the real binary against the real registry and Task Scheduler: never
/// on a host that has either.
fn refuse_a_host_with_a_user_scope_url() {
    #[cfg(windows)]
    {
        let reg = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("reg.exe");
        for (key, scope) in [
            (r"HKCU\Environment", "User"),
            (
                r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
                "Machine",
            ),
        ] {
            let found = std::process::Command::new(&reg)
                .args(["query", key, "/v", "PSEUDOLIFE_MCP_DAEMON_URL"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(
                !found.success(),
                "this host has a {scope}-scope PSEUDOLIFE_MCP_DAEMON_URL: connect would re-point a User-scope one and report a Machine-scope one, so these runs need a host without either"
            );
        }
        let schtasks = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("schtasks.exe");
        for task in ["Pseudolife Unattended Update", "Pseudolife Client Update"] {
            let found = std::process::Command::new(&schtasks)
                .args(["/Query", "/TN", task])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(
                !found.success(),
                "this host has the scheduled task '{task}', which connect would re-create; these runs need a host without one"
            );
        }
    }
}

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        refuse_a_host_with_a_user_scope_url();
        let path = std::env::temp_dir().join(format!("connect-pairing-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(path.join("cwd")).unwrap();
        Self(path)
    }
    fn run(&self, args: &[&str], stdin: &[u8]) -> Output {
        self.cli(&[&["connect"], args].concat(), stdin)
    }
    fn cli(&self, args: &[&str], stdin: &[u8]) -> Output {
        let mut command = cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")));
        let home = &self.0;
        command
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
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin).unwrap();
        child.wait_with_output().unwrap()
    }
    fn claude(&self, url: &str) -> PathBuf {
        let path = self.0.join(".claude.json");
        let command = serde_json::to_string(self.0.join("shim-bin").to_str().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "{{\n  \"mcpServers\": {{\n    \"pseudolife-memory\": {{\n      \"command\": {command},\n      \"env\": {{\n        \"PSEUDOLIFE_MCP_DAEMON_URL\": \"{url}\"\n      }}\n    }}\n  }}\n}}\n"
            ),
        )
        .unwrap();
        path
    }
    fn tree(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    out.insert(path.clone(), None);
                    walk(&path, out);
                } else {
                    out.insert(path.clone(), Some(std::fs::read(&path).unwrap()));
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.0, &mut out);
        out
    }
    fn token_files(&self) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(self.0.join(".pseudolife-mcp"))
            .map(|entries| entries.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default();
        found.retain(|p| p.extension().is_some_and(|e| e == "token"));
        found
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `/health`, `POST /api/pair` (accepting any code once) and the
/// bearer-checked episodes probe; every request is recorded.
struct Daemon {
    url: String,
    seen: Arc<Mutex<Vec<(String, String)>>>,
    /// Every bearer it was offered, and the hashes of those it accepts.
    offered: Arc<Mutex<Vec<String>>>,
    accepted: Arc<Mutex<Vec<String>>>,
}
fn token_hash(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn daemon(health: &'static str) -> Daemon {
    daemon_with(health, false)
}
/// With `mcp` it also answers the MCP handshake `connect` checks a token with.
fn daemon_with(health: &'static str, mcp: bool) -> Daemon {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let offered = Arc::new(Mutex::new(Vec::new()));
    let accepted = Arc::new(Mutex::new(Vec::new()));
    let (bearers, hashes) = (Arc::clone(&offered), Arc::clone(&accepted));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (method, path) = (
                parts.next().unwrap_or("").to_owned(),
                parts.next().unwrap_or("").to_owned(),
            );
            let (mut length, mut authorization) = (0, String::new());
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 {
                    break;
                }
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.trim().parse().unwrap_or(0),
                        "authorization" => authorization = value.trim().to_owned(),
                        _ => {}
                    }
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let body = String::from_utf8_lossy(&body).into_owned();
            record.lock().unwrap().push((method.clone(), path.clone()));
            if !authorization.is_empty() {
                bearers.lock().unwrap().push(authorization.clone());
            }
            let (status, payload) = match (method.as_str(), path.as_str()) {
                ("GET", "/health") => (200, health.to_owned()),
                ("POST", "/api/pair") => {
                    let hash = body.split('"').nth(7).unwrap_or("").to_owned();
                    hashes.lock().unwrap().push(hash);
                    (
                        200,
                        r#"{"principal": "laptop", "tier": "writer", "bank": "b1"}"#.to_owned(),
                    )
                }
                ("GET", "/api/episodes?limit=1") => {
                    let token = authorization.trim_start_matches("Bearer ");
                    if hashes.lock().unwrap().contains(&token_hash(token)) {
                        (200, r#"{"episodes": []}"#.to_owned())
                    } else {
                        (401, r#"{"error": "unauthorized"}"#.to_owned())
                    }
                }
                ("POST", "/mcp") if mcp => {
                    let call: serde_json::Value = serde_json::from_str(&body).unwrap();
                    let result = match call["method"].as_str().unwrap_or("") {
                        "initialize" => Some(serde_json::json!({
                            "protocolVersion": call["params"]["protocolVersion"],
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "fixture", "version": "0"},
                            "instructions": "fixture"
                        })),
                        "tools/list" => Some(serde_json::json!({"tools": [
                            {"name": "memory_search", "inputSchema": {"type": "object"}}
                        ]})),
                        _ => None,
                    };
                    match result {
                        Some(result) => {
                            let id = &call["id"];
                            let reply =
                                serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
                            (200, reply.to_string())
                        }
                        None => (202, String::new()),
                    }
                }
                _ => (404, r#"{"error": "not_found"}"#.to_owned()),
            };
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                payload.len()
            );
        }
    });
    Daemon {
        url,
        seen,
        offered,
        accepted,
    }
}
impl Daemon {
    fn accept(&self, token: &str) {
        self.accepted.lock().unwrap().push(token_hash(token));
    }
    fn tokens(&self) -> Vec<String> {
        self.offered.lock().unwrap().clone()
    }
    fn paths(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(m, p)| format!("{m} {p}"))
            .collect()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

#[test]
fn a_dry_run_plans_the_paired_token_and_never_redeems_the_code() {
    let home = Home::new();
    let fixture = daemon(r#"{"status": "ok", "auth": true, "version": "0.0.0-fixture"}"#);
    home.claude("http://100.64.0.1:8765");
    let before = home.tree();
    for (args, stdin) in [
        (vec!["--code", CODE], &b""[..]),
        (vec!["--read-code"], &b"ABCD-EFGH-JKMN\n"[..]),
    ] {
        let mut argv = vec![fixture.url.as_str(), "--client", "claude-code", "--dry-run"];
        argv.extend(args);
        let output = home.run(&argv, stdin);
        let stdout = text(&output.stdout);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(
            stdout.contains("PSEUDOLIFE_MCP_TOKEN_FILE: (unset) -> ~/.pseudolife-mcp/<principal>.token (name from the daemon)"),
            "{stdout}"
        );
        assert!(stdout.ends_with("dry run: nothing was written and no token was sent; the credentials are verified only on a real run; the pairing code was not redeemed\n"), "{stdout}");
        // The code itself is never shown, in any spelling.
        let shown = format!("{stdout}{}", text(&output.stderr)).to_ascii_lowercase();
        assert!(
            !shown.contains(CODE) && !shown.contains("abcdefghjkmn"),
            "{shown}"
        );
    }
    let json = home.run(
        &[
            &fixture.url,
            "--client",
            "claude-code",
            "--dry-run",
            "--json",
            "--code",
            CODE,
        ],
        b"",
    );
    let shown = format!("{}{}", text(&json.stdout), text(&json.stderr)).to_ascii_lowercase();
    assert!(
        !shown.contains(CODE) && !shown.contains("abcdefghjkmn"),
        "{shown}"
    );
    assert!(
        fixture.paths().iter().all(|p| p == "GET /health"),
        "{:?}",
        fixture.paths()
    );
    assert_eq!(home.tree(), before);
}

#[test]
fn an_applying_run_redeems_once_keeps_the_token_and_names_it_on_a_later_refusal() {
    let home = Home::new();
    let fixture = daemon(r#"{"status": "ok", "auth": true, "version": "0.0.0-fixture"}"#);
    let config = home.claude("http://100.64.0.1:8765");
    let before = std::fs::read(&config).unwrap();
    let output = home.run(
        &[
            &fixture.url,
            "--code",
            CODE,
            "--client",
            "claude-code",
            "--yes",
        ],
        b"",
    );
    let stdout = text(&output.stdout);
    let stderr = text(&output.stderr);
    // The stand-in answers no MCP handshake, so verification refuses after
    // pairing: nothing is written, and the paired token file is kept.
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let files = home.token_files();
    assert_eq!(files.len(), 1, "{files:?}");
    let paired = files[0].to_str().unwrap().to_owned();
    assert!(
        stdout.contains(&format!(
            "paired: laptop on {}; token file {paired}\n",
            fixture.url
        )),
        "{stdout}"
    );
    assert!(
        stderr.contains(&format!("Nothing was written. The paired token file {paired} is kept: the code is spent, and the daemon accepts this token")),
        "{stderr}"
    );
    assert_eq!(std::fs::read(&config).unwrap(), before);
    assert_eq!(
        fixture
            .paths()
            .iter()
            .filter(|p| *p == "POST /api/pair")
            .count(),
        1
    );
    // Owner-only, as the shim's own reader requires.
    let provider =
        pseudolife_stdio::credentials::CredentialProvider::new(None, Some(files[0].clone()))
            .unwrap();
    assert!(provider.snapshot().is_ok());
}

#[test]
fn pairing_needs_an_authenticating_daemon() {
    let home = Home::new();
    let fixture = daemon(r#"{"status": "ok", "auth": false, "version": "0.0.0-fixture"}"#);
    home.claude("http://100.64.0.1:8765");
    let before = home.tree();
    let output = home.run(&[&fixture.url, "--code", CODE, "--yes"], b"");
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert_eq!(
        text(&output.stderr),
        text(&native_text(&format!(
            "connect: the daemon at {} does not report authentication, and pairing needs a daemon with a bearer token. Nothing was changed\n",
            fixture.url
        )))
    );
    assert_eq!(home.tree(), before);
    assert!(fixture.paths().iter().all(|p| p == "GET /health"));
}

#[test]
fn pairing_usage_refusals_change_nothing_and_send_nothing() {
    let home = Home::new();
    let fixture = daemon(r#"{"status": "ok", "auth": true}"#);
    let existing = home.0.join("existing.token");
    std::fs::write(&existing, "x").unwrap();
    let existing_text = existing.to_str().unwrap().to_owned();
    let before = home.tree();
    for (args, stdin, message) in [
        (
            vec!["--code", CODE, "--read-token", "--token-file", "t.token"],
            &b""[..],
            "--code/--read-code pair a new token and --read-token stores one you already have; pass one of them".to_owned(),
        ),
        (
            vec!["--code", CODE, "--read-code"],
            &b""[..],
            "give the pairing code with --code or --read-code, not both".to_owned(),
        ),
        (
            vec!["--code", "not-a-code"],
            &b""[..],
            "that is not a pairing code: it has 12 letters and digits, shown as XXXX-XXXX-XXXX (nothing was changed)".to_owned(),
        ),
        (
            vec!["--read-code"],
            &b"\n"[..],
            "that is not a pairing code: it has 12 letters and digits, shown as XXXX-XXXX-XXXX (nothing was changed)".to_owned(),
        ),
        (
            vec!["--code", CODE, "--token-file", existing_text.as_str()],
            &b""[..],
            format!("{existing_text} already exists; pairing creates a token file but never replaces one"),
        ),
    ] {
        let mut argv = vec![fixture.url.as_str(), "--yes"];
        argv.extend(args);
        let output = home.run(&argv, stdin);
        assert_eq!(output.status.code(), Some(2), "{argv:?}: {output:?}");
        assert_eq!(text(&output.stderr), text(&native_text(&format!("connect: {message}\n"))), "{argv:?}");
    }
    assert_eq!(home.tree(), before);
    assert!(fixture.paths().is_empty(), "{:?}", fixture.paths());
}

/// The line the installer prints for an app of another bank names a command
/// that moves it: followed to its end, the app is this bank's.
#[test]
fn the_installers_hint_moves_each_app_to_this_bank() {
    let other = "http://bank.example.com:8765";
    let desktop = if cfg!(windows) {
        "AppData/Roaming/Claude/claude_desktop_config.json"
    } else if cfg!(target_os = "macos") {
        "Library/Application Support/Claude/claude_desktop_config.json"
    } else {
        ".config/Claude/claude_desktop_config.json"
    };
    for (client, file, key, both) in [
        ("claude-code", ".claude.json", "pseudolife-memory", false),
        (
            "gemini",
            ".gemini/settings.json",
            "pseudolife-memory",
            false,
        ),
        ("claude-desktop", desktop, "pseudolife-desktop", false),
        // The name Claude Desktop's entry had before, alone and beside an
        // entry of this bank under the new one.
        ("claude-desktop", desktop, "pseudolife-memory", false),
        ("claude-desktop", desktop, "pseudolife-memory", true),
    ] {
        let home = Home::new();
        let fixture = daemon_with(
            r#"{"status": "ok", "auth": true, "version": "0.0.0-fixture"}"#,
            true,
        );
        let config = home.0.join(file);
        let held = home
            .0
            .join(".pseudolife-mcp")
            .join(format!("{client}.token"));
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::create_dir_all(held.parent().unwrap()).unwrap();
        std::fs::write(&held, "synthetic-held").unwrap();
        let entry = serde_json::json!({"command": home.0.join("shim-bin"), "env": {
            "PSEUDOLIFE_WRITER_ID": client,
            "PSEUDOLIFE_MCP_DAEMON_URL": other,
            "PSEUDOLIFE_MCP_TOKEN_FILE": held,
        }});
        let mut body = serde_json::json!({"mcpServers": {key: entry}});
        if both {
            body["mcpServers"]["pseudolife-desktop"] = serde_json::json!({
                "command": home.0.join("shim-bin"),
                "env": {"PSEUDOLIFE_WRITER_ID": client, "PSEUDOLIFE_MCP_DAEMON_URL": fixture.url},
            });
        }
        std::fs::write(&config, body.to_string()).unwrap();
        let decide = || {
            let args = [
                "installer",
                "credentials",
                "client-bank",
                "--client",
                client,
            ];
            let output = home.cli(&[&args[..], &["--daemon-url", &fixture.url]].concat(), b"");
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
        };
        let report = decide();
        assert_eq!(report["status"], "elsewhere", "{client} {key}: {report}");
        let hint = report["message"].as_str().unwrap();
        let command = hint.split_once("pseudolife-mcp ").unwrap().1;
        let command = command.split_once(" (pseudolife-mcp invite ").unwrap().0;
        let mut words: Vec<&str> = command.split(' ').collect();
        words.push("--yes");
        let output = home.cli(&words, b"ABCD-EFGH-JKMN\n");
        assert_eq!(output.status.code(), Some(0), "{client} {key}: {output:?}");
        assert_eq!(decide()["status"], "here", "{client} {key}");
        let moved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        let env = &moved["mcpServers"][key]["env"];
        assert_eq!(env["PSEUDOLIFE_MCP_DAEMON_URL"], fixture.url.as_str());
        assert_ne!(env["PSEUDOLIFE_MCP_TOKEN_FILE"], held.to_str().unwrap());
        assert_eq!(std::fs::read(&held).unwrap(), b"synthetic-held");
        if client == "claude-desktop" {
            // The installer's next run finishes, and gives the entry its name.
            let command = home.0.join("shim-bin");
            let args = [
                "installer",
                "claude-desktop",
                "--skip-shim-check",
                "--command",
            ];
            let args = [
                &args[..],
                &[command.to_str().unwrap(), "--this-bank", &fixture.url],
            ];
            let output = home.cli(&args.concat(), b"");
            assert_eq!(output.status.code(), Some(0), "{key}: {output:?}");
            let after: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
            assert!(
                after["mcpServers"]["pseudolife-memory"].is_null(),
                "{after}"
            );
            let after = &after["mcpServers"]["pseudolife-desktop"]["env"];
            assert_eq!(after["PSEUDOLIFE_MCP_DAEMON_URL"], fixture.url.as_str());
            assert_eq!(
                after["PSEUDOLIFE_MCP_TOKEN_FILE"],
                env["PSEUDOLIFE_MCP_TOKEN_FILE"]
            );
        }
    }
}

/// One run of `connect` with Claude Desktop's entry under its old name.
#[derive(Clone, Copy, Debug)]
struct OldDesktop {
    /// Entries under the old, the new or both names.
    entries: (bool, bool),
    /// What follows `--client`; nothing is every app, as `move` runs it.
    clients: &'static str,
    /// None, `--token-file` or `--read-code`.
    login: &'static str,
    /// Whether the bank takes tokens.
    tokens: bool,
    /// Where the old entry points: this bank, the one that moved, a third one.
    at: &'static str,
    /// The old entry's own login.
    own: &'static str,
    /// The bank that moved, given as `move` gives it.
    leaving: bool,
}

/// The entry changes only when the run names Claude Desktop and brings a login,
/// or the bank takes no tokens. Otherwise not a byte changes, the line names
/// the command, the other apps go on, and its own login reaches nobody.
fn old_desktop(case: OldDesktop) {
    const URL: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
    const FILE: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
    const INLINE: &str = "PSEUDOLIFE_MCP_TOKEN";
    let source = "http://bank.example.com:8765";
    let home = Home::new();
    let desktop = home.0.join(if cfg!(windows) {
        "AppData/Roaming/Claude/claude_desktop_config.json"
    } else if cfg!(target_os = "macos") {
        "Library/Application Support/Claude/claude_desktop_config.json"
    } else {
        ".config/Claude/claude_desktop_config.json"
    });
    let gemini = home.0.join(".gemini/settings.json");
    for path in [&desktop, &gemini] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    let bank = daemon_with(
        if case.tokens {
            r#"{"status": "ok", "auth": true, "version": "0.0.0-fixture"}"#
        } else {
            r#"{"status": "ok", "auth": false, "version": "0.0.0-fixture"}"#
        },
        true,
    );
    let token = |name: &str, text: &str| {
        let file = home.0.join(name);
        pseudolife_stdio::board::state::atomic_create(&file, text.as_bytes()).unwrap();
        file
    };
    let accepted = token("accepted.token", "synthetic-accepted");
    bank.accept("synthetic-accepted");
    let entry = |env: serde_json::Value| serde_json::json!({"command": home.0.join("shim-bin"), "env": env});
    // The other registrations have a login of their own that the bank takes.
    let other = || {
        let mut env = serde_json::json!({"PSEUDOLIFE_WRITER_ID": "gemini", URL: source});
        if case.tokens {
            env[FILE] = serde_json::json!(accepted);
        }
        entry(env)
    };
    let mut own = serde_json::json!({"PSEUDOLIFE_WRITER_ID": "claude-desktop", "KEEP": "1",
    URL: match case.at {
        "here" => bank.url.as_str(),
        "source" => source,
        _ => "http://third.example.com:8765",
    }});
    match case.own {
        "file" => own[FILE] = serde_json::json!(token("own.token", "synthetic-own")),
        "missing file" => own[FILE] = serde_json::json!(home.0.join("missing.token")),
        "inline" => own[INLINE] = serde_json::json!("synthetic-own"),
        "control character" => own[INLINE] = serde_json::json!("synthetic-own\u{7f}"),
        _ => {}
    }
    let mut servers = serde_json::Map::new();
    if case.entries.0 {
        servers.insert("pseudolife-memory".into(), entry(own.clone()));
    }
    if case.entries.1 {
        servers.insert("pseudolife-desktop".into(), other());
    }
    std::fs::write(
        &desktop,
        serde_json::json!({"mcpServers": servers}).to_string(),
    )
    .unwrap();
    let body = serde_json::json!({"mcpServers": {"pseudolife-memory": other()}});
    std::fs::write(&gemini, body.to_string()).unwrap();

    let mut args = vec![bank.url.as_str(), "--yes"];
    let given = token("given.token", "synthetic-given");
    bank.accept("synthetic-given");
    match case.login {
        "file" => args.extend(["--token-file", given.to_str().unwrap()]),
        "code" => args.push("--read-code"),
        _ => {}
    }
    if !case.clients.is_empty() {
        args.extend(["--client", case.clients]);
    }
    if case.leaving {
        args.extend(["--leaving", source]);
    }
    let output = home.run(&args, b"ABCD-EFGH-JKMN\n");
    let said = format!("{}{}", text(&output.stdout), text(&output.stderr));
    let offered = bank.tokens();
    assert!(
        !offered.iter().any(|token| token.contains("synthetic-own")),
        "{case:?}: {offered:?}"
    );
    let read = |path: &Path| -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    };
    let after = read(&desktop)["mcpServers"].clone();
    let named = case.clients.contains("claude-desktop");
    let alone = case.clients == "claude-desktop";
    let moves = named && (case.login != "none" || !case.tokens);
    let code = if alone && !moves && !case.entries.1 {
        3
    } else {
        0
    };
    assert_eq!(output.status.code(), Some(code), "{case:?}: {said}");
    if case.entries.1 {
        assert_eq!(
            after["pseudolife-desktop"]["env"][URL],
            bank.url.as_str(),
            "{case:?}"
        );
    }
    let expected = if alone { source } else { &bank.url };
    let env = &read(&gemini)["mcpServers"]["pseudolife-memory"]["env"];
    assert_eq!(env[URL], expected, "{case:?}: {said}");
    if !case.entries.0 {
        return;
    }
    let env = &after["pseudolife-memory"]["env"];
    if !moves {
        assert_eq!(env, &own, "{case:?}: {said}");
        let hint = format!(
            "pseudolife-mcp connect {}{} --client claude-desktop",
            bank.url,
            if case.tokens { " --read-code" } else { "" }
        );
        // The command ends its line, so that it can be copied as it stands.
        let printed = said.lines().any(|line| line.ends_with(&hint));
        assert!(printed, "{case:?}: {said}");
        return;
    }
    assert_eq!(env[URL], bank.url.as_str(), "{case:?}: {said}");
    assert_eq!(env["KEEP"], "1");
    assert!(env[INLINE].is_null(), "{case:?}: {env}");
    match case.login {
        _ if !case.tokens => assert!(env[FILE].is_null(), "{case:?}: {env}"),
        "file" => assert_eq!(env[FILE], serde_json::json!(given), "{case:?}"),
        _ => assert!(env[FILE].is_string() && !env[FILE].as_str().unwrap().contains("own.token")),
    }
}

#[test]
fn an_old_desktop_entry_changes_only_when_it_is_named_and_gets_a_login() {
    // `--leaving` is how `move` names the bank that moved, once `connect` has it.
    let help = Home::new().run(&["--help"], b"");
    let leaving = text(&help.stdout).contains("--leaving");
    let owns = [
        "file",
        "missing file",
        "inline",
        "control character",
        "none",
    ];
    let mut cases = Vec::new();
    for entries in [(true, false), (false, true), (true, true)] {
        for clients in ["", "claude-desktop", "gemini,claude-desktop"] {
            for (login, tokens) in [
                ("none", true),
                ("file", true),
                ("code", true),
                ("none", false),
                ("file", false),
            ] {
                for at in ["here", "source", "third"] {
                    for leaving in [false, true].into_iter().take(1 + usize::from(leaving)) {
                        // Every own login with every kind of run, not with every address.
                        let own = owns[cases.len() % owns.len()];
                        cases.push(OldDesktop {
                            entries,
                            clients,
                            login,
                            tokens,
                            at,
                            own,
                            leaving,
                        });
                    }
                }
            }
        }
    }
    // What `move` runs, with every login the old entry can have.
    for own in owns {
        for (at, clients) in [
            ("here", ""),
            ("source", ""),
            ("third", ""),
            ("third", "all"),
        ] {
            cases.push(OldDesktop {
                entries: (true, false),
                clients,
                login: "none",
                tokens: true,
                at,
                own,
                leaving,
            });
        }
    }
    std::thread::scope(|scope| {
        for part in cases.chunks(cases.len().div_ceil(6)) {
            scope.spawn(|| part.iter().copied().for_each(old_desktop));
        }
    });
}

/// With the old entry and at most Google Antigravity on a machine, both at
/// another bank, a run for every app writes nothing, says so and sends nothing.
#[test]
fn an_old_desktop_entry_moves_nothing_along() {
    for (antigravity, own) in [(false, false), (false, true), (true, false), (true, true)] {
        let health = r#"{"status": "ok", "auth": true, "version": "0.0.0-fixture"}"#;
        let (left, target) = (daemon_with(health, true), daemon_with(health, true));
        let home = Home::new();
        let file = |name: &str| {
            let path = home.0.join(name);
            pseudolife_stdio::board::state::atomic_create(&path, name.as_bytes()).unwrap();
            path.to_str().unwrap().to_owned()
        };
        if antigravity {
            left.accept("synthetic-antigravity");
            let launcher = home.0.join(if cfg!(windows) {
                "AppData/Local/pseudolife-mcp/bin/pseudolife-mcp.exe"
            } else {
                ".local/share/pseudolife-mcp/bin/pseudolife-mcp"
            });
            let config = home.0.join(".gemini/config/mcp_config.json");
            std::fs::create_dir_all(config.parent().unwrap()).unwrap();
            let token = file("synthetic-antigravity");
            let step = [
                "installer",
                "credentials",
                "antigravity",
                "--config",
                config.to_str().unwrap(),
                "--command",
                launcher.to_str().unwrap(),
                "--daemon-url",
                &left.url,
                "--token-file",
                &token,
            ];
            let output = home.cli(&step, b"");
            assert_eq!(output.status.code(), Some(0), "{output:?}");
        }
        let desktop = home.0.join(if cfg!(windows) {
            "AppData/Roaming/Claude/claude_desktop_config.json"
        } else if cfg!(target_os = "macos") {
            "Library/Application Support/Claude/claude_desktop_config.json"
        } else {
            ".config/Claude/claude_desktop_config.json"
        });
        std::fs::create_dir_all(desktop.parent().unwrap()).unwrap();
        let mut env = serde_json::json!({"PSEUDOLIFE_WRITER_ID": "claude-desktop",
            "PSEUDOLIFE_MCP_DAEMON_URL": left.url});
        if own {
            env["PSEUDOLIFE_MCP_TOKEN_FILE"] = serde_json::json!(file("synthetic-own"));
        }
        let entry = serde_json::json!({"command": home.0.join("shim-bin"), "env": env});
        let body = serde_json::json!({"mcpServers": {"pseudolife-memory": entry}});
        std::fs::write(&desktop, body.to_string()).unwrap();
        let before = home.tree();
        let output = home.run(&[&target.url, "--yes"], b"");
        assert_eq!(output.status.code(), Some(3), "{output:?}");
        let said = text(&output.stderr);
        assert!(said.contains("Nothing was written."), "{said}");
        assert_eq!(target.tokens(), Vec::<String>::new());
        assert!(home.tree() == before, "a file changed");
    }
}

/// Claude Desktop's entries under its two names with two logins stay until the
/// printed command has given both one; the next run makes them one entry.
#[test]
fn two_desktop_logins_become_one_with_the_printed_command() {
    let config = if cfg!(windows) {
        "AppData/Roaming/Claude/claude_desktop_config.json"
    } else if cfg!(target_os = "macos") {
        "Library/Application Support/Claude/claude_desktop_config.json"
    } else {
        ".config/Claude/claude_desktop_config.json"
    };
    const FILE: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
    const INLINE: &str = "PSEUDOLIFE_MCP_TOKEN";
    for (old, new) in [
        (FILE, INLINE),
        (INLINE, FILE),
        (FILE, FILE),
        (INLINE, INLINE),
    ] {
        let home = Home::new();
        let fixture = daemon_with(
            r#"{"status": "ok", "auth": true, "version": "0.0.0-fixture"}"#,
            true,
        );
        let path = home.0.join(config);
        let folder = home.0.join(".pseudolife-mcp");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        let usual = folder.join("claude-desktop.token");
        let command = home.0.join("shim-bin");
        let entry = |key: &str, file: &std::path::Path, token: &str| {
            let mut env = serde_json::json!({"PSEUDOLIFE_WRITER_ID": "claude-desktop",
                "PSEUDOLIFE_MCP_DAEMON_URL": fixture.url});
            if key == FILE {
                pseudolife_stdio::board::state::atomic_create(file, token.as_bytes()).unwrap();
                env[FILE] = serde_json::json!(file);
            } else {
                env[INLINE] = serde_json::json!(token);
            }
            serde_json::json!({"command": command, "env": env})
        };
        let body = serde_json::json!({"mcpServers": {
            "pseudolife-memory": entry(old, &usual, "synthetic-old"),
            "pseudolife-desktop": entry(new, &folder.join("own.token"), "synthetic-new"),
        }});
        std::fs::write(&path, body.to_string()).unwrap();
        let install = || {
            let args = [
                "installer",
                "claude-desktop",
                "--skip-shim-check",
                "--command",
            ];
            let rest = [command.to_str().unwrap(), "--this-bank", &fixture.url];
            let usual = ["--default-token-file", usual.to_str().unwrap()];
            let output = home.cli(&[&args[..], &rest, &usual].concat(), b"");
            let text = String::from_utf8_lossy(&output.stderr).into_owned();
            (output.status.code(), text)
        };
        let (code, text) = install();
        assert_eq!(code, Some(2), "{old} {new}: {text}");
        assert_eq!(std::fs::read(&path).unwrap(), body.to_string().as_bytes());
        let command = text.split_once("pseudolife-mcp connect ").expect(&text).1;
        let command = command.split_once(" (pseudolife-mcp invite ").unwrap().0;
        let mut words = vec!["connect"];
        words.extend(command.split(' '));
        words.push("--yes");
        let output = home.cli(&words, b"ABCD-EFGH-JKMN\n");
        assert_eq!(output.status.code(), Some(0), "{old} {new}: {output:?}");
        let (code, text) = install();
        assert_eq!(code, Some(0), "{old} {new}: {text}");
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let servers = after["mcpServers"].as_object().unwrap();
        assert_eq!(servers.len(), 1, "{after}");
        let env = &servers["pseudolife-desktop"]["env"];
        let token = std::fs::read_to_string(env[FILE].as_str().unwrap()).unwrap();
        assert!(!token.contains("synthetic-old") && !token.contains("synthetic-new"));
        assert!(env[INLINE].is_null(), "{after}");
    }
}

/// A client-only setup clears a connection Codex's hooks were left with for
/// another bank once the new bank accepts the token, and asks it only then.
#[test]
fn a_leftover_codex_connection_goes_when_the_new_bank_accepts_the_token() {
    let made = Home::new();
    let path = pseudolife_stdio::setup::codex::resolved_path(&made.0).unwrap();
    std::mem::forget(made);
    let home = Home(path);
    let fixture = daemon(r#"{"status": "ok", "auth": true, "version": "0.0.0-fixture"}"#);
    let folder = home.0.join(".codex").join("pseudolife");
    std::fs::create_dir_all(&folder).unwrap();
    let saved = folder.join("connection.json");
    // `http://bank.example.com:8765` and no token file, as setup saves them.
    let body = r#"{"version": 1, "daemon_url": "aHR0cDovL2JhbmsuZXhhbXBsZS5jb206ODc2NQ==", "token_file": ""}"#;
    pseudolife_stdio::board::state::atomic_create(&saved, body.as_bytes()).unwrap();
    let (good, bad) = (home.0.join("good.token"), home.0.join("bad.token"));
    pseudolife_stdio::board::state::atomic_create(&bad, b"synthetic-refused").unwrap();
    let pair = [
        "pair",
        &fixture.url,
        "--read-code",
        "--token-file",
        good.to_str().unwrap(),
    ];
    let paired = home.cli(&pair, b"ABCD-EFGH-JKMN\n");
    assert_eq!(paired.status.code(), Some(0), "{paired:?}");
    let clear = |token: &Path| {
        let args = [
            "installer",
            "credentials",
            "client-leftover",
            "--client",
            "codex",
        ];
        let rest = [
            "--daemon-url",
            &fixture.url,
            "--token-file",
            token.to_str().unwrap(),
        ];
        let output = home.cli(&[&args[..], &rest].concat(), b"");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    assert!(clear(&bad)["cleared"].is_null());
    assert_eq!(std::fs::read(&saved).unwrap(), body.as_bytes());
    let line = clear(&good)["cleared"].as_str().unwrap().to_owned();
    assert!(
        line.contains("bank.example.com") && line.contains("backup"),
        "{line}"
    );
    assert!(!saved.exists());
    let kept = std::fs::read_dir(&folder).unwrap().flatten();
    assert!(
        kept.into_iter()
            .any(|file| std::fs::read(file.path()).unwrap() == body.as_bytes())
    );
    // Nothing left to clear: the bank is not asked again.
    let asked = fixture.paths().len();
    assert!(clear(&good)["cleared"].is_null());
    assert_eq!(fixture.paths().len(), asked);
}
