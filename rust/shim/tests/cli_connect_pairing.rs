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
    std::thread::spawn(move || {
        let mut paired: Option<String> = None;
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
            let (status, payload) = match (method.as_str(), path.as_str()) {
                ("GET", "/health") => (200, health.to_owned()),
                ("POST", "/api/pair") => {
                    let hash = body.split('"').nth(7).unwrap_or("").to_owned();
                    paired.get_or_insert(hash);
                    (
                        200,
                        r#"{"principal": "laptop", "tier": "writer", "bank": "b1"}"#.to_owned(),
                    )
                }
                ("GET", "/api/episodes?limit=1") => {
                    let token = authorization.trim_start_matches("Bearer ");
                    let hash: String = Sha256::digest(token.as_bytes())
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                    if paired.as_deref() == Some(hash.as_str()) {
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
    Daemon { url, seen }
}
impl Daemon {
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

/// `connect <url> --yes`, which `move` runs too, moves every app with its own
/// token. Claude Desktop's entry under its old name without one the bank
/// accepts stays as it is, and never holds up the others.
#[test]
fn an_old_desktop_entry_never_holds_up_the_other_apps() {
    let config = if cfg!(windows) {
        "AppData/Roaming/Claude/claude_desktop_config.json"
    } else if cfg!(target_os = "macos") {
        "Library/Application Support/Claude/claude_desktop_config.json"
    } else {
        ".config/Claude/claude_desktop_config.json"
    };
    let other = "http://bank.example.com:8765";
    let home = Home::new();
    let fixture = daemon_with(
        r#"{"status": "ok", "auth": true, "version": "0.0.0-fixture"}"#,
        true,
    );
    let gemini = home.0.join(".gemini/settings.json");
    let desktop = home.0.join(config);
    for path in [&gemini, &desktop] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    let entry = |env: serde_json::Value| {
        let entry = serde_json::json!({"command": home.0.join("shim-bin"), "env": env});
        serde_json::json!({"mcpServers": {"pseudolife-memory": entry}}).to_string()
    };
    std::fs::write(
        &gemini,
        entry(serde_json::json!({"PSEUDOLIFE_MCP_DAEMON_URL": other})),
    )
    .unwrap();
    let pair = [&fixture.url, "--client", "gemini", "--read-code", "--yes"];
    let output = home.run(&pair, b"ABCD-EFGH-JKMN\n");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let accepted = home.token_files().remove(0);
    let refused = home.0.join("refused.token");
    pseudolife_stdio::board::state::atomic_create(&refused, b"synthetic-refused").unwrap();
    let old = |file: Option<&Path>| {
        let mut env = serde_json::json!({"PSEUDOLIFE_WRITER_ID": "claude-desktop",
            "PSEUDOLIFE_MCP_DAEMON_URL": other});
        if let Some(file) = file {
            env["PSEUDOLIFE_MCP_TOKEN_FILE"] = serde_json::json!(file);
        }
        entry(env)
    };
    let elsewhere = |file: Option<&Path>| {
        let mut env = serde_json::json!({"PSEUDOLIFE_MCP_DAEMON_URL": other});
        if let Some(file) = file {
            env["PSEUDOLIFE_MCP_TOKEN_FILE"] = serde_json::json!(file);
        }
        entry(env)
    };
    let missing = home.0.join("missing.token");
    for file in [None, Some(missing.as_path()), Some(refused.as_path())] {
        std::fs::write(&gemini, elsewhere(Some(&accepted))).unwrap();
        std::fs::write(&desktop, old(file)).unwrap();
        let output = home.run(&[&fixture.url, "--yes"], b"");
        assert_eq!(output.status.code(), Some(0), "{file:?}: {output:?}");
        let moved = std::fs::read_to_string(&gemini).unwrap();
        assert!(moved.contains(&fixture.url), "{file:?}: {moved}");
        assert_eq!(std::fs::read_to_string(&desktop).unwrap(), old(file));
        let said = text(&output.stderr);
        let hint = format!(
            "pseudolife-mcp connect {} --read-code --client claude-desktop",
            fixture.url
        );
        assert!(
            said.contains("stays as it is") && said.contains(&hint),
            "{said}"
        );
        // Alone it is refused with the reason, as an entry under the new name is.
        let output = home.run(&[&fixture.url, "--client", "claude-desktop", "--yes"], b"");
        assert_eq!(output.status.code(), Some(4), "{file:?}: {output:?}");
    }
    // Already at this bank with a token it refuses.
    std::fs::write(&gemini, elsewhere(Some(&accepted))).unwrap();
    let here = old(Some(&refused)).replace(other, &fixture.url);
    std::fs::write(&desktop, &here).unwrap();
    let output = home.run(&[&fixture.url, "--yes"], b"");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        std::fs::read_to_string(&gemini)
            .unwrap()
            .contains(&fixture.url)
    );
    assert_eq!(std::fs::read_to_string(&desktop).unwrap(), here);
    // A bank without tokens asks for none.
    let open = daemon_with(
        r#"{"status": "ok", "auth": false, "version": "0.0.0-fixture"}"#,
        true,
    );
    std::fs::write(&gemini, elsewhere(None)).unwrap();
    std::fs::write(&desktop, old(None)).unwrap();
    let output = home.run(&[&open.url, "--yes"], b"");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        std::fs::read_to_string(&desktop)
            .unwrap()
            .contains(&open.url)
    );
    // With a token of the bank, its own or a given one, it moves like the others.
    std::fs::write(&gemini, elsewhere(Some(&accepted))).unwrap();
    std::fs::write(&desktop, old(Some(&accepted))).unwrap();
    let output = home.run(&[&fixture.url, "--yes"], b"");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        std::fs::read_to_string(&desktop)
            .unwrap()
            .contains(&fixture.url)
    );
    std::fs::write(&desktop, old(None)).unwrap();
    let output = home.run(
        &[
            &fixture.url,
            "--token-file",
            accepted.to_str().unwrap(),
            "--yes",
        ],
        b"",
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        std::fs::read_to_string(&desktop)
            .unwrap()
            .contains(&fixture.url)
    );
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
