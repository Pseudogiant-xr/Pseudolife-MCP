#![forbid(unsafe_code)]
mod common;
use common::{LeaseHome as Home, cli::native_text};
use std::{
    ffi::OsStr,
    process::{Command, Output},
};

const REFUSAL: &str = "{\"ok\": false, \"error\": \"ExplicitDisposableDatabaseRequired\", \"recovery\": \"Set PSEUDOLIFE_TEST_DATABASE_URL to an explicitly disposable fixture server; no configured bank or bench default is used.\"}\n";

// Each cell runs even on the baseline so its failure is observed separately.
#[test]
fn native_argument_cells_never_defer_or_echo_values() {
    let home = Home::new();
    let mut failures = Vec::new();
    for (args, code, needle) in [
        (vec!["--help"], 0, "Usage:"),
        (vec!["-h"], 0, "Usage:"),
        (
            vec!["--timeout=20", "--disposable-proof"],
            2,
            "ExplicitDisposableDatabaseRequired",
        ),
        (
            vec!["--host=codex", "--disposable-proof"],
            2,
            "ExplicitDisposableDatabaseRequired",
        ),
        (
            vec!["--timeout", "1e2", "--disposable-proof"],
            2,
            "ExplicitDisposableDatabaseRequired",
        ),
        (
            vec!["--timeout", "+20", "--disposable-proof"],
            2,
            "ExplicitDisposableDatabaseRequired",
        ),
        (
            vec!["--timeout", "1000000.5", "--disposable-proof"],
            2,
            "ExplicitDisposableDatabaseRequired",
        ),
        (
            vec!["--timeout", "20", "--timeout", "30", "--disposable-proof"],
            2,
            "ExplicitDisposableDatabaseRequired",
        ),
        (
            vec!["--host", "generic", "--host", "codex", "--disposable-proof"],
            2,
            "ExplicitDisposableDatabaseRequired",
        ),
        (
            vec!["--disposable-proof", "--disposable-proof"],
            2,
            "ExplicitDisposableDatabaseRequired",
        ),
        (vec!["--host", "w44-secret-value"], 2, "--host"),
        (vec!["--timeout", "1e300"], 2, "--timeout"),
        (vec!["--timeout", "NaN"], 2, "--timeout"),
        (vec!["--timeout", "0"], 2, "--timeout"),
        (vec!["--timeout", "-1"], 2, "--timeout"),
        (vec!["--timeout"], 2, "--timeout"),
        (vec!["--host"], 2, "--host"),
        (vec!["--agent-state"], 2, "--agent-state"),
        (vec!["--agent-state", ""], 2, "--agent-state"),
        (vec!["--time", "20"], 2, "--help"),
        (vec!["--dispos"], 2, "--help"),
        (vec!["--disposable-proof=false"], 2, "--disposable-proof"),
        (vec!["w44-secret-value"], 2, "--help"),
    ] {
        let output = command(&home).arg("doctor").args(&args).output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let ok = output.status.code() == Some(code)
            && text.contains(needle)
            && !text.contains("deferred")
            && !text.contains("w44-secret-value");
        eprintln!("native argument cell {args:?}: {ok}");
        if !ok {
            failures.push(args);
        }
    }
    assert!(failures.is_empty(), "failed cells: {failures:?}");
}

#[test]
fn native_agent_paths_report_findings_even_offline() {
    let home = Home::new();
    std::fs::create_dir(home.0.join("child")).unwrap();
    let mut failures = Vec::new();
    for name in [
        "child/../missing.json",
        "child/../bad.json",
        "bad.json/",
        "bad.json",
    ] {
        std::fs::write(
            home.0.join("bad.json"),
            br#"{"credential":"w44-secret-value","n":NaN}"#,
        )
        .unwrap();
        let output = diagnose(&home, "http://127.0.0.1:1")
            .arg("--agent-state")
            .arg(home.0.join(name))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let ok = text.contains("agent_state")
            && text.contains("--agent-state")
            && text.contains("daemon_status")
            && !text.contains("w44-secret-value")
            && output.stderr.is_empty();
        eprintln!("native agent path {name}: {ok}");
        if !ok {
            failures.push(name);
        }
    }
    assert!(failures.is_empty(), "failed paths: {failures:?}");
}

fn command(home: &Home) -> Command {
    let mut command = home.command();
    command
        .env("COLUMNS", "80")
        .env("CODEX_HOME", home.0.join("codex"))
        .env("CLAUDE_CONFIG_DIR", home.0.join("claude"))
        .env("XDG_CONFIG_HOME", home.0.join("config"));
    command
}

fn refusal(output: Output) {
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, native_text(REFUSAL));
    assert!(output.stderr.is_empty());
}

fn usage_error(output: Output) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("pseudolife-mcp doctor:"), "{stderr}");
    assert!(!stderr.contains("deferred"));
}

#[test]
fn original_absent_and_empty_disposable_dsn_cells() {
    let home = Home::new();
    for dsn in [None, Some(OsStr::new(""))] {
        let mut command = command(&home);
        if let Some(dsn) = dsn {
            command.env("PSEUDOLIFE_TEST_DATABASE_URL", dsn);
        }
        refusal(
            command
                .args(["doctor", "--disposable-proof"])
                .output()
                .unwrap(),
        );
        assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
    }
}

#[test]
fn saved_state_proof_requests_are_usage_errors_without_mutation() {
    let home = Home::new();
    let path = home.0.join("owned-state.json");
    let sentinel = b"owned state sentinel\n";
    std::fs::write(&path, sentinel).unwrap();
    for dsn in ["", "postgresql://fixture.invalid/disposable"] {
        for proof_first in [false, true] {
            let mut command = command(&home);
            command
                .env("PSEUDOLIFE_TEST_DATABASE_URL", dsn)
                .arg("doctor");
            if proof_first {
                command.arg("--disposable-proof");
            }
            command.arg("--agent-state").arg(&path);
            if !proof_first {
                command.arg("--disposable-proof");
            }
            let output = command.output().unwrap();
            assert_eq!(output.status.code(), Some(2));
            assert!(output.stdout.is_empty());
            assert!(
                String::from_utf8_lossy(&output.stderr)
                    .contains("--disposable-proof cannot use a saved --agent-state")
            );
        }
    }
    assert_eq!(std::fs::read(&path).unwrap(), sentinel);
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 1);
}

#[test]
fn canonical_options_allow_any_order_and_the_four_hosts() {
    let home = Home::new();
    for host in ["codex", "claude-code", "claude-desktop", "generic"] {
        for arguments in [
            vec!["--disposable-proof", "--timeout", "20", "--host", host],
            vec!["--disposable-proof", "--host", host, "--timeout", "20"],
            vec!["--timeout", "20", "--disposable-proof", "--host", host],
            vec!["--timeout", "20", "--host", host, "--disposable-proof"],
            vec!["--host", host, "--disposable-proof", "--timeout", "20"],
            vec!["--host", host, "--timeout", "20", "--disposable-proof"],
        ] {
            refusal(
                command(&home)
                    .arg("doctor")
                    .args(arguments)
                    .output()
                    .unwrap(),
            );
        }
    }
    for timeout in ["0.5", ".5", "1.", "00020.0"] {
        refusal(
            command(&home)
                .args(["doctor", "--timeout", timeout, "--disposable-proof"])
                .output()
                .unwrap(),
        );
    }
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

#[test]
fn malformed_arguments_have_usage_diagnostics() {
    let home = Home::new();
    for arguments in [
        vec!["--time", "20"],
        vec!["--disposable-proof=false"],
        vec!["--dispos"],
        vec!["--h"],
        vec!["unexpected"],
        vec!["--host", "invalid"],
        vec!["--host"],
        vec!["--timeout"],
        vec!["--agent-state"],
        vec!["--agent-state", ""],
    ] {
        usage_error(
            command(&home)
                .args(["doctor", "--disposable-proof"])
                .args(arguments)
                .output()
                .unwrap(),
        );
    }
    let overflow = "9".repeat(400);
    for timeout in [
        "", ".", "0", "-1", "-1\n", "-.5\n", "2_0", "nan", "inf", " 20", "20\n", "1.2.3", "２０",
        &overflow,
    ] {
        usage_error(
            command(&home)
                .args(["doctor", "--disposable-proof", "--timeout", timeout])
                .output()
                .unwrap(),
        );
    }
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

#[test]
fn nonempty_proof_requires_native_prerequisites_and_help_is_local() {
    let home = Home::new();
    let output = command(&home)
        .args(["doctor", "--disposable-proof", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage:"));
    assert!(output.stderr.is_empty());
    for dsn in [" ", "postgresql://fixture.invalid/disposable"] {
        let output = command(&home)
            .env("PSEUDOLIFE_TEST_DATABASE_URL", dsn)
            .args(["doctor", "--disposable-proof"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            ["NativeDaemonRequired", "ProvisionedModelsRequired"]
                .contains(&report["error"].as_str().unwrap())
        );
    }
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

#[test]
fn non_unicode_nonempty_dsn_has_named_refusal() {
    #[cfg(unix)]
    let dsn = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![0xff])
    };
    #[cfg(windows)]
    let dsn = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[0xd800])
    };
    let home = Home::new();
    let output = command(&home)
        .env("PSEUDOLIFE_TEST_DATABASE_URL", dsn)
        .args(["doctor", "--disposable-proof"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["error"], "DisposableDatabaseInvalid");
    assert!(
        parsed["recovery"]
            .as_str()
            .unwrap()
            .contains("PSEUDOLIFE_TEST_DATABASE_URL")
    );
    assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
}

// --- read-only diagnostics -----------------------------------------------------

use common::{Fixture, Reply, Setup};
use serde_json::{Value, json};

/// Every entry under `root`, with file bytes, so a run can be shown to
/// leave the home as it found it.
fn tree(root: &std::path::Path) -> Vec<(String, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                stack.push(path);
                out.push((rel, None));
            } else {
                out.push((rel, Some(std::fs::read(&path).unwrap())));
            }
        }
    }
    out.sort();
    out
}

/// `doctor` against `url`, with a PATH that names an empty directory and
/// the home as working directory.
fn diagnose(home: &Home, url: &str) -> Command {
    let mut command = command(home);
    command
        .env("PSEUDOLIFE_MCP_DAEMON_URL", url)
        .env("PATH", home.0.join("empty-bin"))
        .current_dir(&home.0)
        .arg("doctor");
    command
}

fn report(output: &Output) -> serde_json::Map<String, Value> {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(output.stdout, native_text(&text.replace("\r\n", "\n")));
    let text = text.replace("\r\n", "\n");
    // json.dumps(indent=2) and print's newline.
    assert!(
        text.starts_with("{\n  \"ok\": ") && text.ends_with("\n}\n"),
        "{text}"
    );
    let Value::Object(map) = serde_json::from_str(&text).unwrap() else {
        panic!("not an object: {text}");
    };
    map
}

const GIT_BASH_KEYS: [&str; 5] = [
    "git_bash",
    "bash_on_path",
    "bash_on_path_is_wsl_launcher",
    "git_bash_required",
    "git_bash_recovery",
];

fn keys(map: &serde_json::Map<String, Value>) -> Vec<&str> {
    map.keys()
        .map(String::as_str)
        .filter(|key| !GIT_BASH_KEYS.contains(key))
        .collect()
}

fn offline_coordination(host: &str) -> Value {
    let (wake, last) = match host {
        "generic" => (
            "unsupported",
            "No host selected and no configured wake path detected; use --host claude-code or --host codex to diagnose that client's wake setup.",
        ),
        "claude-desktop" => (
            "unsupported",
            "Claude Desktop shares its MCP process across conversations; use a supported session host for a mailbox.",
        ),
        _ => (
            "unavailable",
            "This host has no configured idle wake path; check its stop_hook or doorbell reason above and enable that client's plugin or wake setting, or pull mail on the next turn.",
        ),
    };
    json!({
        "daemon": "offline", "health": "not_verified", "authentication": "offline",
        "registration": if host == "claude-desktop" { "unsupported_host" } else { "not_checked" },
        "transport": {"coordination_tools": "not_checked", "mailbox_pull": "not_verified"},
        "host": host, "wake": {"state": wake, "evidence": "configuration_only"},
        "delivery": "unverified",
        "next": ["Start the intended daemon and retry; HTTP health does not prove mail delivery.", last],
    })
}

#[test]
fn an_unreachable_daemon_is_reported_without_touching_the_home() {
    for host in ["generic", "codex", "claude-code", "claude-desktop"] {
        let home = Home::new();
        let output = diagnose(&home, "http://127.0.0.1:1")
            .args(["--host", host, "--timeout", "5"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stderr.is_empty(), "{:?}", output.stderr);
        let map = report(&output);
        assert_eq!(
            keys(&map),
            [
                "ok",
                "interpreter",
                "source",
                "pseudolife-mcp",
                "credential_source",
                "token_sha256_prefix",
                "board",
                "maintainer_passkeys",
                "daemon_status",
                "dreams",
                "error",
                "recovery",
                "wake",
                "coordination",
                "path_resolution",
            ]
        );
        assert_eq!(map["ok"], json!(false));
        assert_eq!(
            map["interpreter"],
            json!(env!("CARGO_BIN_EXE_pseudolife-stdio"))
        );
        assert_eq!(map["pseudolife-mcp"], json!(env!("CARGO_PKG_VERSION")));
        // Maintainer decision 2026-10-09: no MCP SDK line in the native report.
        assert!(!map.contains_key("mcp"));
        assert_eq!(map["credential_source"], json!("none"));
        assert_eq!(
            map["board"],
            json!(
                "off - no bearer token, so the daemon has no principal to admit (open-loopback install)"
            )
        );
        assert_eq!(
            map["maintainer_passkeys"],
            json!({"state": "not_checked", "line": "not checked - the board is off for this token"})
        );
        assert_eq!(map["daemon_status"], json!("unreachable"));
        assert_eq!(map["dreams"], json!("unknown"));
        assert_eq!(map["error"], json!("DaemonUnavailable"));
        assert_eq!(
            map["recovery"],
            json!("Start the intended daemon, then retry; doctor never starts one.")
        );
        assert_eq!(
            map["wake"],
            json!({"claude_code": {"registered": false}, "codex": {"registered": false},
                   "caps": "unknown (daemon unreachable)"})
        );
        assert_eq!(map["coordination"], offline_coordination(host));
        assert_eq!(
            map["path_resolution"],
            json!({"on_path": null, "launcher": null})
        );
        assert_eq!(cfg!(windows), map.contains_key("git_bash"));
        assert!(tree(&home.0).is_empty());
    }
}

#[test]
fn a_saved_instance_is_not_checked_while_the_board_is_off() {
    for host in ["generic", "claude-desktop"] {
        let home = Home::new();
        let output = diagnose(&home, "http://127.0.0.1:1")
            .args(["--host", host, "--agent-state"])
            .arg(home.0.join("absent.json"))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let map = report(&output);
        assert_eq!(map["ok"], json!(false));
        assert_eq!(
            map["coordination"]["registration"],
            json!(if host == "generic" {
                "not_checked"
            } else {
                "unsupported_host"
            })
        );
        assert!(tree(&home.0).is_empty());
    }
}

fn annotated(name: &str) -> Value {
    json!({"name": name, "inputSchema": {"type": "object"},
           "annotations": {"readOnlyHint": true}})
}

#[test]
fn a_healthy_daemon_is_checked_through_this_runtimes_own_shim() {
    let home = Home::new();
    let fixture = Fixture::start_with(Setup {
        lists: vec![Reply::Result(json!({"tools": [
            annotated("memory_search"), annotated("memory_agents"), annotated("memory_message"),
            {"name": "bare", "inputSchema": {"type": "object"}}]}))],
        ..Setup::default()
    });
    let output = diagnose(&home, &fixture.url).output().unwrap();
    let map = report(&output);
    assert_eq!(map["daemon_status"], json!("ok"));
    assert_eq!(map["dreams"], json!("no stall reported"));
    assert_eq!(
        map["backup"],
        json!(
            "the daemon knows of no backup of this bank; to back it up every day, run on the bank's computer: pseudolife-mcp backup --schedule"
        )
    );
    assert_eq!(map["daemon_version"], json!(env!("CARGO_PKG_VERSION")));
    assert_eq!(map["codex_hooks"], json!("not-configured"));
    assert_eq!(map["instructions_present"], json!(true));
    assert_eq!(map["tool_count"], json!(4));
    assert_eq!(map["tools_missing_annotations"], json!(["bare"]));
    assert_eq!(map["coordination_tools_present"], json!(true));
    assert_eq!(map["ok"], json!(false));
    assert_eq!(output.status.code(), Some(1));
    // This home configures no Claude Code plugin, so even a Windows host
    // without Git for Windows keeps the handshake's failure (#1865).
    assert!(!map.contains_key("error"));
    assert_eq!(
        map["recovery"],
        json!(
            "Check shim stderr and daemon MCP access, then compare daemon and shim versions; update the component missing instructions or annotations and reconnect."
        )
    );
    assert_eq!(
        map["wake"]["caps"],
        json!("unknown (the daemon does not report them; update it)")
    );
    assert_eq!(
        map["coordination"]["transport"]["coordination_tools"],
        json!("advertised")
    );
    let records = fixture.records.lock().unwrap().clone();
    // Doctor's own probe comes first and carries no credential.
    assert_eq!(
        (records[0].verb.as_str(), records[0].path.as_str()),
        ("GET", "/health")
    );
    assert!(!records[0].headers.contains_key("authorization"));
    // urllib's request fields exactly: no Accept, identity encoding, close.
    let mut fields: Vec<(&str, &str)> = records[0]
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    fields.sort();
    let host = fixture.url.trim_start_matches("http://");
    assert_eq!(
        fields,
        [
            ("accept-encoding", "identity"),
            ("connection", "close"),
            ("host", host),
            ("user-agent", "Python-urllib/3.11"),
        ]
    );
    let methods: Vec<&str> = records
        .iter()
        .filter_map(|record| record.message.get("method").and_then(Value::as_str))
        .collect();
    assert!(methods.contains(&"initialize") && methods.contains(&"tools/list"));
    // The only files are the shim's own handshake cache.
    for (rel, _) in tree(&home.0) {
        let rel = rel.replace('\\', "/");
        assert!(rel.starts_with(".pseudolife-mcp"), "unexpected file {rel}");
    }
}

/// A loopback daemon answering each request path with raw response bytes,
/// then holding the connection open for a while (a body that never comes).
struct RawDaemon {
    url: String,
    paths: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl RawDaemon {
    fn start(answer: impl Fn(&str) -> (Vec<u8>, u64) + Send + Sync + 'static) -> Self {
        use std::io::{Read, Write};
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let answer = std::sync::Arc::new(answer);
        let (seen, halt) = (paths.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !halt.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                };
                let (seen, halt) = (seen.clone(), halt.clone());
                let answer = answer.clone();
                std::thread::spawn(move || {
                    stream.set_nonblocking(false).unwrap();
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let path = head.split(' ').nth(1).unwrap_or("").to_owned();
                    seen.lock().unwrap().push(path.clone());
                    let (reply, hold) = answer(&path);
                    let _ = stream.write_all(&reply);
                    let _ = stream.flush();
                    let until = std::time::Instant::now() + std::time::Duration::from_millis(hold);
                    while std::time::Instant::now() < until && !halt.load(Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                    }
                });
            }
        });
        Self {
            url,
            paths,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for RawDaemon {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

#[test]
fn a_maintainer_refusal_whose_body_never_arrives_is_not_checked() {
    // Python's exc.read(65536) runs inside `except HTTPError`: a timeout
    // there escapes maintainer_probe and doctor ends in a traceback. The
    // native doctor names the probe and reports the rest.
    let daemon = RawDaemon::start(|path| {
        match path {
        "/api/hook/coordination-start" => (
            b"HTTP/1.1 200 OK\r\nX-PL-Board: on\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx"
                .to_vec(),
            0,
        ),
        "/api/maintainer" => (
            b"HTTP/1.1 409 Conflict\r\nContent-Length: 5000\r\nConnection: close\r\n\r\n{\"error\": "
                .to_vec(),
            4000,
        ),
        _ => (
            b"HTTP/1.1 404 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            0,
        ),
    }
    });
    let home = Home::new();
    let before = tree(&home.0);
    let output = diagnose(&home, &daemon.url)
        .env("PSEUDOLIFE_MCP_TOKEN", "fixture-token")
        .args(["--timeout", "1"])
        .output()
        .unwrap();
    let map = report(&output);
    assert_eq!(map["board"], json!("on - token present, principal allowed"));
    assert_eq!(
        map["maintainer_passkeys"],
        json!({"state": "not_checked",
               "line": "not checked - could not read maintainer answer: GET /api/maintainer returned HTTP 409 and its refusal body was incomplete; restore the daemon connection and retry"})
    );
    // The 404 /health is no health answer: the daemon is unavailable.
    assert_eq!(map["error"], json!("DaemonUnavailable"));
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        *daemon.paths.lock().unwrap(),
        ["/api/hook/coordination-start", "/api/maintainer", "/health"]
    );
    assert_eq!(tree(&home.0), before);
}

#[test]
fn a_health_redirect_to_ftp_is_an_unrecognized_daemon() {
    // urllib would follow it through its FTP handler; no daemon does.
    let daemon = RawDaemon::start(|_| {
        (
            b"HTTP/1.1 302 Found\r\nLocation: ftp://example.com/health\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
            0,
        )
    });
    let home = Home::new();
    let output = diagnose(&home, &daemon.url).output().unwrap();
    let map = report(&output);
    assert_eq!(map["daemon_status"], json!("unrecognized"));
    assert_eq!(map["error"], json!("DaemonUnrecognized"));
    assert!(map["wake"].get("codex").is_some());
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(*daemon.paths.lock().unwrap(), ["/health"]);
}

type Prepare = fn(&Home, &mut Command);

#[test]
fn formerly_deferred_paths_and_timeouts_have_native_results() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("x")).unwrap();
    std::fs::write(home.0.join("state.json"), b"{}").unwrap();
    let before = tree(&home.0);
    let output = diagnose(&home, "http://127.0.0.1:1")
        .arg("--agent-state")
        .arg(home.0.join("x/../state.json"))
        .output()
        .unwrap();
    assert!(report(&output)["agent_state"].is_string());
    let output = diagnose(&home, "http://127.0.0.1:1")
        .args(["--timeout", "1000000.5"])
        .output()
        .unwrap();
    assert_eq!(report(&output)["daemon_status"], "unreachable");
    usage_error(
        diagnose(&home, "http://127.0.0.1:1")
            .args(["--timeout", "100000000000000000000"])
            .output()
            .unwrap(),
    );
    assert_eq!(tree(&home.0), before);
}

#[test]
fn a_health_answer_that_is_no_daemon_report_is_named_before_the_handshake() {
    for health in ["[1, 2]".to_owned(), json!({"status": 7}).to_string()] {
        let home = Home::new();
        let fixture = Fixture::start_with(Setup {
            health: vec![Reply::Http(200, health)],
            ..Setup::default()
        });
        let before = tree(&home.0);
        let output = diagnose(&home, &fixture.url).output().unwrap();
        let map = report(&output);
        assert_eq!(map["daemon_status"], json!("unrecognized"));
        assert_eq!(map["error"], json!("DaemonUnrecognized"));
        assert!(
            map["recovery"]
                .as_str()
                .unwrap()
                .contains("PSEUDOLIFE_MCP_DAEMON_URL")
        );
        assert!(map["wake"].get("claude_code").is_some());
        assert!(map.contains_key("path_resolution"));
        assert_eq!(output.status.code(), Some(1));
        let records = fixture.records.lock().unwrap().clone();
        assert_eq!(records.len(), 1, "only doctor's own health probe");
        assert_eq!(
            (records[0].verb.as_str(), records[0].path.as_str()),
            ("GET", "/health")
        );
        assert_eq!(tree(&home.0), before);
    }
}

#[test]
fn a_codex_hook_copy_in_any_state_is_reported_and_the_handshake_runs() {
    // The plugin is enabled but Codex never installed its hook copy.
    let digest = json!({"status": "ok", "version": env!("CARGO_PKG_VERSION"),
                        "hooks_digest": "0123456789abcdef"});
    let plugin = b"[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n";
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("codex")).unwrap();
    std::fs::write(home.0.join("codex").join("config.toml"), plugin).unwrap();
    let fixture = Fixture::start_with(Setup {
        health: vec![Reply::Http(200, digest.to_string())],
        lists: vec![Reply::Result(json!({"tools": [
            annotated("memory_search"), annotated("memory_agents"), annotated("memory_message")]}))],
        ..Setup::default()
    });
    let output = diagnose(&home, &fixture.url).output().unwrap();
    let map = report(&output);
    assert_ordinary(&map, &output);
    assert_handshake_passed(&map, &output);
    let line = map["codex_hooks"].as_str().unwrap();
    assert!(line.starts_with("plugin-managed: "), "{line}");
    assert!(line.contains("plugin manager"), "{line}");
}

#[test]
fn a_codex_marketplace_pinned_to_a_release_gets_the_updates_step() {
    // #2314: on a pinned host Codex's plugin manager only fetches the same
    // release again; the clients' update moves the pin and its copy.
    let version = env!("CARGO_PKG_VERSION");
    let health = json!({"status": "ok", "version": version, "hooks_digest": "0123456789abcdef"});
    let ours = "source_type = \"git\"\nsource = \"https://github.com/Pseudogiant-xr/Pseudolife-MCP.git\"\n";
    let fork = "source_type = \"git\"\nsource = \"https://github.com/example/Pseudolife-MCP.git\"\nref = \"v0.1.0\"\n";
    let pinned = format!("{ours}ref = \"v0.1.0\"\n");
    let same = format!("{ours}ref = \"v{version}\"\n");
    let branch = format!("{ours}ref = \"my-branch\"\n");
    let older = Some("follows release v0.1.0");
    let already = format!("follows the daemon's release v{version}");
    let (none, already) = (None, Some(already.as_str()));
    for (name, marketplace, copy, follows) in [
        ("pinned, copy missing", pinned.as_str(), false, older),
        ("pinned, copy edited", pinned.as_str(), true, older),
        // Already at the daemon's release, where the update moves nothing.
        ("current pin, copy edited", same.as_str(), true, already),
        // The near misses keep today's advice.
        ("default branch, copy missing", ours, false, none),
        ("default branch, copy edited", ours, true, none),
        ("a branch", branch.as_str(), true, none),
        ("a fork at a tag", fork, true, none),
    ] {
        let home = Home::new();
        let codex = home.0.join("codex");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(
            codex.join("config.toml"),
            format!(
                "[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n\n[marketplaces.pseudolife-mcp]\n{marketplace}"
            ),
        )
        .unwrap();
        if copy {
            let hooks = codex.join("plugins/cache/pseudolife-mcp/pseudolife-memory/local/hooks");
            std::fs::create_dir_all(&hooks).unwrap();
            std::fs::write(hooks.join("hooks.json"), b"{\"hooks\": {}}").unwrap();
        }
        let fixture = Fixture::start_with(Setup {
            health: vec![Reply::Http(200, health.to_string())],
            lists: vec![Reply::Result(json!({"tools": [
                annotated("memory_search"), annotated("memory_agents"), annotated("memory_message")]}))],
            ..Setup::default()
        });
        let output = diagnose(&home, &fixture.url).output().unwrap();
        let map = report(&output);
        assert_ordinary(&map, &output);
        let line = map["codex_hooks"].as_str().unwrap();
        let state = if copy { "stale: " } else { "plugin-managed: " };
        assert!(line.starts_with(state), "{name}: {line}");
        assert!(line.contains("/hooks"), "{name}: {line}");
        assert_eq!(
            line.contains("plugin manager"),
            follows.is_none(),
            "{name}: {line}"
        );
        assert_eq!(
            line.contains(&format!(
                "{}; run pseudolife-mcp update --clients-only --tag {version}, which",
                follows.unwrap_or_default()
            )),
            follows.is_some(),
            "{name}: {line}"
        );
        assert_eq!(
            line.contains("codex plugin add"),
            follows.is_some_and(|_| !copy || follows == already),
            "{name}: {line}"
        );
        assert!(!line.contains("marketplace upgrade"), "{name}: {line}");
    }
}

#[test]
fn a_dream_stall_is_reported_and_the_handshake_runs() {
    let stalled = json!({"status": "ok", "version": env!("CARGO_PKG_VERSION"),
                         "stall": {"kind": "signed_out"}});
    let home = Home::new();
    let fixture = Fixture::start_with(Setup {
        health: vec![Reply::Http(200, stalled.to_string())],
        lists: vec![Reply::Result(json!({"tools": [
            annotated("memory_search"), annotated("memory_agents"), annotated("memory_message")]}))],
        ..Setup::default()
    });
    let output = diagnose(&home, &fixture.url).output().unwrap();
    let map = report(&output);
    assert_ordinary(&map, &output);
    assert_handshake_passed(&map, &output);
    let line = map["dreams"].as_str().unwrap();
    assert!(line.starts_with("stalled (signed_out)"), "{line}");
}

/// A daemon that is healthy in every other way, with an extractor set, and
/// its answer to doctor's question about it (none from an older daemon).
fn extractor_fixture(health: Value, check: Option<Value>) -> Fixture {
    let mut body = json!({"status": "ok", "version": env!("CARGO_PKG_VERSION")});
    for (key, value) in health.as_object().unwrap() {
        body[key] = value.clone();
    }
    Fixture::start_with(Setup {
        health: vec![Reply::Http(200, body.to_string())],
        lists: vec![Reply::Result(json!({"tools": [
            annotated("memory_search"), annotated("memory_agents"), annotated("memory_message")]}))],
        gets: vec![(
            EXTRACTOR_CHECK,
            check
                .map_or_else(
                    // An older daemon ignores the query and answers its status.
                    || json!({"enabled": true, "running": null}),
                    |found| json!({"extractor_check": found}),
                )
                .to_string(),
        )],
        ..Setup::default()
    })
}

const EXTRACTOR_CHECK: &str = "/api/dream/status?extractor=check";

fn extractor_questions(fixture: &Fixture) -> usize {
    let records = fixture.records.lock().unwrap();
    records.iter().filter(|r| r.path == EXTRACTOR_CHECK).count()
}

#[test]
fn a_dreamer_that_cannot_be_used_fails_the_report_with_the_fix() {
    for (state, line, fix) in [
        (
            "unreachable",
            Some("nothing answers at http://pseudolife-extractor:8081/v1; start the extractor"),
            "start the extractor",
        ),
        (
            "none",
            Some("the extractor has an address but no model name; set PSEUDOLIFE_DREAM_MODEL"),
            "no model name; set PSEUDOLIFE_DREAM_MODEL",
        ),
        // A daemon before #2503 names no setting.
        ("none", None, "set the mode to auto there"),
    ] {
        let home = Home::new();
        let fixture = extractor_fixture(
            json!({"extractor": "configured"}),
            Some(json!({"state": state, "line": line})),
        );
        let output = diagnose(&home, &fixture.url).output().unwrap();
        let map = report(&output);
        assert_ordinary(&map, &output);
        assert_eq!(map["tool_count"], json!(3), "{map:?}");
        assert_eq!(map["ok"], json!(false));
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(map["error"], json!("SetupIncomplete"));
        for key in ["dreams", "recovery"] {
            let text = map[key].as_str().unwrap();
            assert!(text.contains(fix), "{key}: {text}");
        }
        assert_eq!(extractor_questions(&fixture), 1);
    }
}

#[test]
fn a_check_that_gets_no_answer_is_said_and_is_not_an_older_daemon() {
    let home = Home::new();
    let fixture = Fixture::start_with(Setup {
        health: vec![Reply::Http(
            200,
            json!({"status": "ok", "version": env!("CARGO_PKG_VERSION"),
                "extractor": "configured"})
            .to_string(),
        )],
        lists: vec![Reply::Result(json!({"tools": [
            annotated("memory_search"), annotated("memory_agents"), annotated("memory_message")]}))],
        gets: vec![(EXTRACTOR_CHECK, String::new())],
        ..Setup::default()
    });
    let output = diagnose(&home, &fixture.url).output().unwrap();
    let map = report(&output);
    assert_ordinary(&map, &output);
    assert_handshake_passed(&map, &output);
    let line = map["dreams"].as_str().unwrap();
    assert!(line.contains("did not say in time"), "{line}");
}

#[test]
fn a_repaired_dreamer_passes_before_the_next_dream_closes_the_stall() {
    let line = "Pseudolife-MCP: dreams stalled; start the extractor";
    let stalled = json!({"extractor": "stalled", "stall": {
        "reason": "extractor_unreachable", "cause": "connection_refused", "line": line}});
    for (state, ok) in [("answers", true), ("unreachable", false)] {
        let home = Home::new();
        let found = json!({"state": state, "line": null});
        let fixture = extractor_fixture(stalled.clone(), Some(found));
        let output = diagnose(&home, &fixture.url).output().unwrap();
        let map = report(&output);
        assert_ordinary(&map, &output);
        assert_eq!(map["ok"], json!(ok), "{state}: {map:?}");
        assert_eq!(output.status.code(), Some(i32::from(!ok)), "{state}");
        assert!(map["dreams"].as_str().unwrap().contains(line), "{state}");
        assert_eq!(extractor_questions(&fixture), 1, "{state}");
    }
}

#[test]
fn a_machine_without_a_dreamer_and_an_older_daemon_stay_ok() {
    for (health, check, asked, line) in [
        (
            json!({"extractor": "none"}),
            None,
            0,
            "off - no extractor is set up. To have facts drawn from new notes, set PSEUDOLIFE_DREAM_BASE_URL and PSEUDOLIFE_DREAM_MODEL in the daemon's environment and recreate the daemon, or fill in the Console's Extractor panel with the settings source config",
        ),
        (
            json!({"extractor": "disabled"}),
            None,
            0,
            "off - dreaming is turned off",
        ),
        (
            json!({"extractor": "configured"}),
            None,
            1,
            "no stall reported",
        ),
        (json!({}), None, 0, "no stall reported"),
        (
            json!({"extractor": "configured"}),
            Some(json!({"state": "answers", "line": null})),
            1,
            "no stall reported",
        ),
    ] {
        let home = Home::new();
        let fixture = extractor_fixture(health.clone(), check);
        let output = diagnose(&home, &fixture.url).output().unwrap();
        let map = report(&output);
        assert_ordinary(&map, &output);
        assert_handshake_passed(&map, &output);
        assert_eq!(map["dreams"], json!(line), "{health}");
        assert_eq!(extractor_questions(&fixture), asked, "{health}");
    }
}

#[test]
fn hooks_that_were_allowed_and_are_gone_fail_the_report_and_others_are_a_note() {
    for lost in [true, false] {
        let home = Home::new();
        let (codex, claude) = (home.0.join("codex"), home.0.join("claude"));
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::create_dir_all(claude.join("plugins")).unwrap();
        std::fs::write(
            codex.join("config.toml"),
            "[mcp_servers.pseudolife-memory]\ncommand = \"pseudolife-mcp\"\n",
        )
        .unwrap();
        std::fs::write(
            claude.join(".claude.json"),
            json!({"mcpServers": {"pseudolife-memory": {"command": "pseudolife-mcp"}}}).to_string(),
        )
        .unwrap();
        if lost {
            std::fs::write(
                claude.join("plugins/installed_plugins.json"),
                json!({"version": 2, "plugins": {"pseudolife-memory@pseudolife-mcp":
                    [{"installPath": home.0.join("gone").to_string_lossy()}]}})
                .to_string(),
            )
            .unwrap();
        }
        let fixture = healthy_fixture();
        let output = diagnose(&home, &fixture.url).output().unwrap();
        let map = report(&output);
        assert_ordinary(&map, &output);
        let line = |key: &str| map[key].as_str().unwrap().to_owned();
        assert!(line("codex_hooks").starts_with("not installed, and no choice is recorded: "));
        for way in ["--codex-hook-trust yes", "--codex-hooks skip"] {
            assert!(line("codex_hooks").contains(way), "{way}");
        }
        if lost {
            assert!(line("claude_code_hooks").starts_with("missing: "));
            assert_eq!(map["ok"], json!(false));
            assert_eq!(output.status.code(), Some(1));
            assert_eq!(map["error"], json!("SetupIncomplete"));
            assert!(line("recovery").contains("claude plugin install"));
            assert!(!line("recovery").contains("Codex"), "{}", line("recovery"));
        } else {
            assert!(line("claude_code_hooks").starts_with("not installed: "));
            assert_handshake_passed(&map, &output);
            assert!(!map.contains_key("recovery"));
        }
    }
}

#[test]
fn an_invalid_daemon_url_is_named_without_any_request() {
    let home = Home::new();
    let fixture = healthy_fixture();
    let output = diagnose(&home, &fixture.url)
        .env(
            "PSEUDOLIFE_MCP_DAEMON_URL",
            "http://user:url-secret@127.0.0.1:1/path",
        )
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(!text.contains("url-secret"), "{text}");
    let map = report(&output);
    assert_eq!(map["error"], json!("DaemonUrlInvalid"));
    assert_eq!(map["daemon_status"], json!("not_checked"));
    assert!(
        map["recovery"]
            .as_str()
            .unwrap()
            .contains("without credentials, a path, query, or fragment")
    );
    assert!(map["wake"].get("claude_code").is_some());
    assert!(map.contains_key("path_resolution"));
    // No daemon was contacted, so none is called offline.
    assert_eq!(map["coordination"]["daemon"], json!("not_checked"));
    assert_eq!(map["coordination"]["authentication"], json!("not_checked"));
    let next = map["coordination"]["next"][0].as_str().unwrap();
    assert!(
        next.starts_with("Correct PSEUDOLIFE_MCP_DAEMON_URL first"),
        "{next}"
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(fixture.records.lock().unwrap().is_empty());
}

#[test]
fn client_files_the_native_client_cannot_read_are_named_and_the_rest_runs() {
    let cases: [(&str, Prepare); 3] = [
        ("invalid config.toml", |home, _| {
            std::fs::create_dir_all(home.0.join("codex")).unwrap();
            std::fs::write(home.0.join("codex").join("config.toml"), b"[mcp_servers\n").unwrap();
        }),
        ("JSON only Python reads", |home, command| {
            command.env_remove("CLAUDE_CONFIG_DIR");
            std::fs::write(home.0.join(".claude.json"), b"{\"n\": NaN}").unwrap();
        }),
        ("no PATH", |_, command| {
            command.env_remove("PATH");
        }),
    ];
    for (name, prepare) in cases {
        if name == "no PATH" && cfg!(windows) {
            continue; // Windows has a defined default search path.
        }
        let home = Home::new();
        let fixture = healthy_fixture();
        let mut command = diagnose(&home, &fixture.url);
        prepare(&home, &mut command);
        let output = command.output().unwrap();
        let map = report(&output);
        assert_ordinary(&map, &output);
        assert_handshake_passed(&map, &output);
        let text = String::from_utf8_lossy(&output.stdout);
        if name == "no PATH" {
            // Searched in the platform's default directories instead: no
            // `unknown (not read ...)` fallback anywhere in the report
            // (whether those directories hold pseudolife-mcp is the host's).
            assert!(!text.contains("could not read"), "{text}");
            assert!(map["path_resolution"].get("on_path").is_some(), "{text}");
        } else {
            assert!(text.contains("could not read"), "{name}: {text}");
        }
    }
}

// --- conditions that once deferred the whole run ---------------------------------
//
// Each condition below used to hand the whole command to the Python client
// (or, with no Python, leave the user with no diagnosis). Each now runs every
// unrelated check and names its own limitation.

/// A daemon whose MCP surface passes every handshake check.
fn healthy_fixture() -> Fixture {
    Fixture::start_with(Setup {
        lists: vec![Reply::Result(json!({"tools": [
            annotated("memory_search"), annotated("memory_agents"), annotated("memory_message")]}))],
        ..Setup::default()
    })
}

/// The ordinary daemon, auth and client diagnostics are all present.
fn assert_ordinary(map: &serde_json::Map<String, Value>, output: &Output) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("deferred"), "{stderr}");
    for key in [
        "interpreter",
        "credential_source",
        "token_sha256_prefix",
        "board",
        "maintainer_passkeys",
        "daemon_status",
        "dreams",
        "wake",
        "coordination",
        "path_resolution",
    ] {
        assert!(map.contains_key(key), "{key} missing: {map:?}");
    }
    assert_eq!(map["daemon_status"], json!("ok"));
    assert!(map["wake"].get("claude_code").is_some());
    assert!(map["wake"].get("codex").is_some());
}

/// A healthy daemon: the handshake ran and the report is ok. These homes
/// configure no Claude Code plugin, so a Windows host without Git for
/// Windows passes too (#1865).
fn assert_handshake_passed(map: &serde_json::Map<String, Value>, output: &Output) {
    assert_eq!(map["daemon_version"], json!(env!("CARGO_PKG_VERSION")));
    assert_eq!(map["tool_count"], json!(3), "{map:?}");
    assert_eq!(map["instructions_present"], json!(true));
    assert_eq!(map["ok"], json!(true), "{map:?}");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn an_empty_tunnel_directory_keeps_every_ordinary_diagnostic() {
    let home = Home::new();
    let fixture = healthy_fixture();
    // Absent first: no tunnel section at all.
    let output = diagnose(&home, &fixture.url).output().unwrap();
    let map = report(&output);
    assert_ordinary(&map, &output);
    assert_handshake_passed(&map, &output);
    assert!(!map.contains_key("tunnels"));
    let root = home.0.join(".pseudolife-mcp").join("tunnel");
    assert!(!root.exists(), "doctor created the tunnel directory");
    // An empty, old tunnel directory: still no tunnel section, nothing lost.
    std::fs::create_dir_all(&root).unwrap();
    // A fresh daemon: the fixture answers its tool list once.
    let fixture = healthy_fixture();
    let output = diagnose(&home, &fixture.url).output().unwrap();
    let map = report(&output);
    assert_ordinary(&map, &output);
    assert_handshake_passed(&map, &output);
    assert!(!map.contains_key("tunnels"), "{map:?}");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
}

/// The tunnel command was retired: a store an earlier release left gets one
/// informational pointer at its cleanup, whatever its files hold (none is
/// read), and never fails the report.
#[test]
fn a_leftover_tunnel_store_is_one_pointer_at_the_retired_commands_cleanup() {
    let home = Home::new();
    let root = home.0.join(".pseudolife-mcp").join("tunnel");
    std::fs::create_dir_all(&root).unwrap();
    // Not a profile this client could ever have read.
    std::fs::write(root.join("dot.profile.json"), b"{not json").unwrap();
    std::fs::write(root.join("dot.key"), b"fixture-tunnel-key").unwrap();
    let fixture = healthy_fixture();
    let output = diagnose(&home, &fixture.url).output().unwrap();
    let map = report(&output);
    assert_ordinary(&map, &output);
    assert_handshake_passed(&map, &output);
    let tunnels = map["tunnels"].as_object().expect("one pointer object");
    assert_eq!(tunnels["state"], json!("retired"), "{tunnels:?}");
    let detail = tunnels["detail"].as_str().unwrap();
    assert!(
        detail.contains("retired tunnel command") && detail.contains("run pseudolife-mcp tunnel"),
        "{detail}"
    );
    assert_eq!(tunnels.len(), 2, "{tunnels:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(!text.contains("fixture-tunnel-key"), "{text}");
    assert_eq!(
        std::fs::read(root.join("dot.profile.json")).unwrap(),
        b"{not json"
    );
}

/// A loopback proxy that answers every request 502 at once: deterministic,
/// with no reused port or slow closed-port connect.
fn refusing_proxy() -> RawDaemon {
    RawDaemon::start(|_| {
        (
            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            0,
        )
    })
}

/// A daemon whose handshake fails on its own (a tool without annotations).
fn failing_handshake_fixture() -> Fixture {
    Fixture::start_with(Setup {
        lists: vec![Reply::Result(json!({"tools": [
            {"name": "bare", "inputSchema": {"type": "object"}}]}))],
        ..Setup::default()
    })
}

/// A proxy URL with credentials in it, which must never be shown.
fn secret_proxy(proxy: &RawDaemon) -> String {
    format!(
        "http://w11proxyuser:w11proxysecret@{}",
        proxy.url.trim_start_matches("http://")
    )
}

fn assert_no_proxy_secret(output: &Output) {
    for stream in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(stream);
        assert!(
            !text.contains("w11proxysecret") && !text.contains("w11proxyuser"),
            "{text}"
        );
    }
}

/// Not on Windows, where 0.0.0.0 is no address to connect to: elsewhere it
/// reaches this fixture and yet is no loopback address, so the shim follows
/// the proxy settings for it.
#[cfg(not(windows))]
#[test]
fn a_proxy_the_shim_uses_is_named_and_every_check_still_runs() {
    let home = Home::new();
    let fixture = healthy_fixture();
    let proxy = refusing_proxy();
    let output = diagnose(&home, &fixture.url.replace("127.0.0.1", "0.0.0.0"))
        .env("HTTP_PROXY", secret_proxy(&proxy))
        .output()
        .unwrap();
    assert_no_proxy_secret(&output);
    let map = report(&output);
    assert_ordinary(&map, &output);
    let note = map["proxy"].as_str().expect("a proxy note");
    assert!(note.starts_with("HTTP_PROXY set:"), "{note}");
    assert!(note.contains("through the proxy"), "{note}");
    // The shim really went through the proxy, which refused: the failure
    // names the proxy.
    assert!(!proxy.paths.lock().unwrap().is_empty());
    assert_eq!(map["ok"], json!(false));
    assert!(
        map["recovery"].as_str().unwrap().contains("NO_PROXY"),
        "{map:?}"
    );
}

#[test]
fn a_proxy_the_shim_does_not_use_never_takes_the_blame() {
    let proxy = refusing_proxy();
    let proxy_url = secret_proxy(&proxy);
    // An http proxy for a daemon on this computer, with no NO_PROXY and with
    // one that names other hosts; an https proxy only (an http daemon); and
    // an http proxy whose NO_PROXY names the daemon: the shim connects
    // directly every time.
    let cases: [&[(&str, &str)]; 4] = [
        &[("HTTP_PROXY", proxy_url.as_str())],
        &[
            ("ALL_PROXY", proxy_url.as_str()),
            ("NO_PROXY", "example.com"),
        ],
        &[("HTTPS_PROXY", proxy_url.as_str())],
        &[
            ("HTTP_PROXY", proxy_url.as_str()),
            ("NO_PROXY", "127.0.0.1"),
        ],
    ];
    for vars in cases {
        // A passing handshake: nothing goes through the proxy.
        let home = Home::new();
        let fixture = healthy_fixture();
        let mut command = diagnose(&home, &fixture.url);
        command.envs(vars.iter().copied());
        let output = command.output().unwrap();
        assert_no_proxy_secret(&output);
        let map = report(&output);
        assert_ordinary(&map, &output);
        assert_handshake_passed(&map, &output);
        let note = map["proxy"].as_str().unwrap();
        assert!(note.contains("not used for this daemon"), "{note}");
        // A handshake that fails on its own: the recovery does not blame
        // the proxy.
        let fixture = failing_handshake_fixture();
        let mut command = diagnose(&home, &fixture.url);
        command.envs(vars.iter().copied());
        let output = command.output().unwrap();
        let map = report(&output);
        assert_eq!(map["ok"], json!(false));
        let recovery = map["recovery"].as_str().unwrap();
        assert!(!recovery.contains("NO_PROXY"), "{vars:?}: {recovery}");
    }
    assert!(
        proxy.paths.lock().unwrap().is_empty(),
        "the shim used a proxy it should not"
    );
}

#[test]
fn pythons_integer_digit_limit_does_not_apply_to_the_native_client() {
    let home = Home::new();
    let fixture = healthy_fixture();
    let output = diagnose(&home, &fixture.url)
        .env("PYTHONINTMAXSTRDIGITS", "0")
        .output()
        .unwrap();
    let map = report(&output);
    assert_ordinary(&map, &output);
    assert_handshake_passed(&map, &output);
}

/// The ASCII marker every secret in these tests starts with: stdout is
/// ASCII-escaped JSON, so a printed non-ASCII secret would show only this.
const SECRET_MARK: &str = "w11sec";

/// Every string in a parsed report, keys included.
fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
        Value::Object(map) => {
            for (key, item) in map {
                out.push(key.clone());
                strings(item, out);
            }
        }
        _ => {}
    }
}

/// A credential the run cannot use: named, never printed (raw, escaped or
/// decoded), never sent; the unauthenticated checks still run. `secret` is
/// the credential's text where the test wrote one.
fn assert_unusable_credential(
    fixture: &Fixture,
    output: &Output,
    error: &str,
    secret: Option<&str>,
) -> serde_json::Map<String, Value> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if let Some(secret) = secret {
        assert!(secret.starts_with(SECRET_MARK));
        assert!(
            !stdout.contains(SECRET_MARK) && !stderr.contains(SECRET_MARK),
            "{stdout}{stderr}"
        );
    }
    let map = report(output);
    if let Some(secret) = secret {
        let mut all = Vec::new();
        strings(&Value::Object(map.clone()), &mut all);
        assert!(
            all.iter().all(|text| !text.contains(secret.trim())),
            "{all:?}"
        );
    }
    assert_ordinary(&map, output);
    assert_eq!(map["ok"], json!(false));
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(map["error"], json!(error), "{map:?}");
    assert!(map["board"].as_str().unwrap().starts_with("not checked - "));
    assert_eq!(map["maintainer_passkeys"]["state"], json!("not_checked"));
    for record in fixture.records.lock().unwrap().iter() {
        assert!(
            !record.headers.contains_key("authorization"),
            "{} {} carried a credential",
            record.verb,
            record.path
        );
    }
    map
}

#[test]
fn a_token_the_shim_cannot_authenticate_with_is_named_and_the_other_checks_run() {
    for secret in ["w11sec-t\u{f6}k", "w11sec-\u{4e00}", "w11sec-\u{7f}"] {
        let home = Home::new();
        let fixture = healthy_fixture();
        let output = diagnose(&home, &fixture.url)
            .env("PSEUDOLIFE_MCP_TOKEN", secret)
            .output()
            .unwrap();
        let map = assert_unusable_credential(&fixture, &output, "BearerUnsendable", Some(secret));
        assert_eq!(map["credential_source"], json!("environment"));
        let recovery = map["recovery"].as_str().unwrap();
        assert!(recovery.contains("printable ASCII"), "{recovery}");
        assert!(recovery.contains("as UTF-8"), "{recovery}");
        assert!(recovery.contains("as Latin-1"), "{recovery}");
        assert!(!recovery.contains("no Pseudolife client"), "{recovery}");
    }
}

#[test]
fn an_inline_token_with_whitespace_is_named_as_the_inline_token() {
    for secret in ["w11sec-token ", "w11sec-\ttoken", "w11sec-\u{a0}token"] {
        let home = Home::new();
        let fixture = healthy_fixture();
        let output = diagnose(&home, &fixture.url)
            .env("PSEUDOLIFE_MCP_TOKEN", secret)
            .output()
            .unwrap();
        let map =
            assert_unusable_credential(&fixture, &output, "CredentialUnavailable", Some(secret));
        let recovery = map["recovery"].as_str().unwrap();
        assert!(
            recovery.contains("the PSEUDOLIFE_MCP_TOKEN value is empty, longer than 4096 bytes, or contains whitespace"),
            "{recovery}"
        );
        assert!(
            recovery.contains("Set PSEUDOLIFE_MCP_TOKEN again in this shell without spaces"),
            "{recovery}"
        );
        assert!(!recovery.contains("credential file"), "{recovery}");
        assert!(
            !recovery.contains("PSEUDOLIFE_MCP_TOKEN_FILE"),
            "{recovery}"
        );
    }
}

#[test]
fn an_unreadable_token_source_is_named_and_the_other_checks_run() {
    let home = Home::new();
    let fixture = healthy_fixture();
    let output = diagnose(&home, &fixture.url)
        .env("PSEUDOLIFE_MCP_TOKEN_FILE", home.0.join("absent-token"))
        .output()
        .unwrap();
    // No credential exists to print: the file is absent.
    let map = assert_unusable_credential(&fixture, &output, "CredentialUnavailable", None);
    assert_eq!(map["token_sha256_prefix"], Value::Null);
    assert!(
        map["recovery"]
            .as_str()
            .unwrap()
            .contains("(configured credential file is missing; source: environment)"),
        "{map:?}"
    );
    // The file wins while it is set, so the inline alternative names unsetting it.
    let recovery = map["recovery"].as_str().unwrap();
    assert!(
        recovery.contains("unset PSEUDOLIFE_MCP_TOKEN_FILE and set PSEUDOLIFE_MCP_TOKEN"),
        "{recovery}"
    );
    // Following that advice clears the error.
    let fixture = healthy_fixture();
    let output = diagnose(&home, &fixture.url)
        .env("PSEUDOLIFE_MCP_TOKEN", "fixture-token")
        .output()
        .unwrap();
    let map = report(&output);
    assert_ordinary(&map, &output);
    assert_ne!(
        map.get("error"),
        Some(&json!("CredentialUnavailable")),
        "{map:?}"
    );
    assert!(map["token_sha256_prefix"].is_string());
}

#[test]
fn a_registration_credential_problem_is_fixed_in_the_registration() {
    let home = Home::new();
    let missing = home.0.join("registered-token");
    let registration = json!({"mcpServers": {"pseudolife-memory": {"env": {
        "PSEUDOLIFE_MCP_TOKEN_FILE": missing.to_str().unwrap()}}}});
    std::fs::write(home.0.join(".claude.json"), registration.to_string()).unwrap();
    let fixture = healthy_fixture();
    let output = diagnose(&home, &fixture.url)
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    let map = assert_unusable_credential(&fixture, &output, "CredentialUnavailable", None);
    assert!(
        map["credential_source"]
            .as_str()
            .unwrap()
            .starts_with("Claude Code registration (")
    );
    let recovery = map["recovery"].as_str().unwrap();
    assert!(
        recovery.contains("that registration's env block"),
        "{recovery}"
    );
    assert!(
        recovery.contains("setting shell variables would only make doctor pass"),
        "{recovery}"
    );
    assert!(!recovery.contains("in this shell"), "{recovery}");
    // A refused token file gets the fix for its reason: the installer
    // rewrites only a file that is already owner-only and a client-only
    // install never writes one, so a bare rerun is no fix.
    assert!(recovery.contains("Restore the file"), "{recovery}");
    assert!(!recovery.contains("re-run ops/install"), "{recovery}");
}

/// Doctor's recovery for a token file others can read, named in `source`.
#[cfg(unix)]
fn shared_token_recovery(registered: bool) -> (String, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let path = home.0.join("shared token");
    std::fs::write(&path, b"w11sec-shared-file-token\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let fixture = healthy_fixture();
    let mut command = diagnose(&home, &fixture.url);
    if registered {
        let registration = json!({"mcpServers": {"pseudolife-memory": {"env": {
            "PSEUDOLIFE_MCP_TOKEN_FILE": path.to_str().unwrap()}}}});
        std::fs::write(home.0.join(".claude.json"), registration.to_string()).unwrap();
        command.env_remove("CLAUDE_CONFIG_DIR");
    } else {
        command.env("PSEUDOLIFE_MCP_TOKEN_FILE", &path);
    }
    let output = command.output().unwrap();
    let map = assert_unusable_credential(
        &fixture,
        &output,
        "CredentialUnavailable",
        Some("w11sec-shared-file-token"),
    );
    (map["recovery"].as_str().unwrap().to_owned(), path)
}

#[cfg(unix)]
#[test]
fn a_shared_token_file_is_told_to_chmod_it_wherever_it_is_configured() {
    for registered in [false, true] {
        let (recovery, path) = shared_token_recovery(registered);
        assert!(
            recovery.contains(&format!("chmod 600 '{}'", path.display())),
            "{recovery}"
        );
        assert!(!recovery.contains("re-run ops/install"), "{recovery}");
        assert_eq!(
            recovery.contains("that registration's env block"),
            registered,
            "{recovery}"
        );
        // A file that cannot be repaired in place: the registration can
        // point at another one.
        assert_eq!(
            recovery.contains(
                "Or point that registration's PSEUDOLIFE_MCP_TOKEN_FILE at another owner-only file"
            ),
            registered,
            "{recovery}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_token_file_path_holding_the_inline_token_is_never_printed() {
    use std::os::unix::fs::PermissionsExt;
    let secret = "w11sec-path-token";
    let home = Home::new();
    let folder = home.0.join(secret);
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("token");
    std::fs::write(&path, b"fixture-file-token\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let fixture = healthy_fixture();
    let output = diagnose(&home, &fixture.url)
        .env("PSEUDOLIFE_MCP_TOKEN_FILE", &path)
        .env("PSEUDOLIFE_MCP_TOKEN", secret)
        .output()
        .unwrap();
    // The file wins while it is set; the inline token is still never shown.
    let map = assert_unusable_credential(&fixture, &output, "CredentialUnavailable", Some(secret));
    let recovery = map["recovery"].as_str().unwrap();
    assert!(
        recovery.contains("chmod 600 '<the token file>'"),
        "{recovery}"
    );
}

#[cfg(unix)]
#[test]
fn a_token_file_others_can_read_is_named_and_its_contents_never_shown() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let path = home.0.join("shared-token");
    std::fs::write(&path, b"w11sec-shared-file-token\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let fixture = healthy_fixture();
    let output = diagnose(&home, &fixture.url)
        .env("PSEUDOLIFE_MCP_TOKEN_FILE", &path)
        .output()
        .unwrap();
    let map = assert_unusable_credential(
        &fixture,
        &output,
        "CredentialUnavailable",
        Some("w11sec-shared-file-token"),
    );
    assert!(
        map["recovery"]
            .as_str()
            .unwrap()
            .contains("(credential file must be owner-only; source: environment)"),
        "{map:?}"
    );
}

#[test]
fn a_missing_bearer_beside_an_unread_registration_names_both() {
    let home = Home::new();
    std::fs::write(home.0.join(".claude.json"), b"{\"n\": NaN}").unwrap();
    let auth = json!({"status": "ok", "auth": true, "version": env!("CARGO_PKG_VERSION")});
    let fixture = Fixture::start_with(Setup {
        health: vec![Reply::Http(200, auth.to_string())],
        ..Setup::default()
    });
    let output = diagnose(&home, &fixture.url)
        .env_remove("CLAUDE_CONFIG_DIR")
        .output()
        .unwrap();
    let map = report(&output);
    assert_ordinary(&map, &output);
    assert_eq!(map["error"], json!("BearerMissing"));
    assert!(
        map["registrations"]
            .as_str()
            .unwrap()
            .starts_with("could not read")
    );
    let recovery = map["recovery"].as_str().unwrap();
    assert!(recovery.contains("PSEUDOLIFE_MCP_TOKEN_FILE"), "{recovery}");
    assert!(recovery.contains("Could not read"), "{recovery}");
    assert_eq!(output.status.code(), Some(1));
}

fn private_state(path: &std::path::Path, bytes: &[u8]) {
    use std::io::Write;
    let mut file = pseudolife_stdio::board::state::create(path).unwrap();
    file.file.write_all(bytes).unwrap();
}

#[test]
fn native_agent_json_cells_and_private_path_near_misses() {
    let home = Home::new();
    std::fs::create_dir(home.0.join("child")).unwrap();
    let mut failures = Vec::new();
    let output = diagnose(&home, "http://127.0.0.1:1")
        .arg("--agent-state")
        .arg(home.0.join("child"))
        .output()
        .unwrap();
    if !report(&output)["agent_state"]
        .as_str()
        .is_some_and(|line| line.contains("not a regular file"))
    {
        failures.push(8);
    }
    for (index, bytes, cause) in [
        (0, br#"{"n":NaN}"#.to_vec(), "JSON"),
        (1, br#"{"n":Infinity}"#.to_vec(), "JSON"),
        (2, br#"{"n":"\ud800"}"#.to_vec(), "JSON"),
        (3, b"\xff".to_vec(), "UTF-8"),
        (4, b"[]".to_vec(), "object"),
        (5, b"{}".to_vec(), "bank_url"),
        (6, vec![b' '; 16385], "16384"),
        (
            7,
            format!("{}0{}", "[".repeat(257), "]".repeat(257)).into_bytes(),
            "256",
        ),
    ] {
        let path = home.0.join(format!("state-{index}.json"));
        private_state(&path, &bytes);
        let output = diagnose(&home, "http://127.0.0.1:1")
            .arg("--agent-state")
            .arg(&path)
            .output()
            .unwrap();
        let parsed: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        let ok = parsed["agent_state"]
            .as_str()
            .is_some_and(|line| line.contains(cause) && line.contains(';'));
        eprintln!("agent JSON cell {index}: {ok}");
        if !ok {
            failures.push(index);
        }
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    let good = home.0.join("valid.json");
    private_state(&good, br#"{"bank_url":"http://127.0.0.1:1","agent_id":"fixture","credential":"w44-secret-value","extra":"NaN Infinity \ud83d\ude00"}"#);
    for path in [
        good.clone(),
        home.0.join("child/../valid.json"),
        home.0.join("valid.json/"),
    ] {
        let output = diagnose(&home, "http://127.0.0.1:1")
            .arg("--agent-state")
            .arg(path)
            .output()
            .unwrap();
        let map = report(&output);
        assert!(!map.contains_key("agent_state"), "{map:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("w44-secret-value"));
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn native_non_unicode_arguments_and_environment_have_named_results() {
    #[cfg(unix)]
    let value = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![0xff])
    };
    #[cfg(windows)]
    let value = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[0xd800])
    };
    let home = Home::new();
    let mut failures = Vec::new();
    for key in [
        "HOME",
        "USERPROFILE",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "PATH",
        "PSEUDOLIFE_SHIM_LAUNCHER",
    ] {
        if (key == "HOME" && cfg!(windows)) || (key == "USERPROFILE" && cfg!(unix)) {
            continue;
        }
        let output = diagnose(&home, "http://127.0.0.1:1")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env("PSEUDOLIFE_SHIM_RUNTIMES", "fixture")
            .env(key, &value)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let ok = text.contains(key) && text.contains("Unicode") && text.contains("daemon_status");
        eprintln!("non-Unicode environment {key}: {ok}");
        if !ok {
            failures.push(key);
        }
    }
    let output = command(&home)
        .args(["doctor", "--disposable-proof"])
        .env("PSEUDOLIFE_TEST_DATABASE_URL", &value)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    if output.status.code() != Some(2)
        || !text.contains("PSEUDOLIFE_TEST_DATABASE_URL")
        || !text.contains("Unicode")
    {
        failures.push("proof DSN");
    }
    let output = diagnose(&home, "http://127.0.0.1:1")
        .arg("--agent-state")
        .arg(&value)
        .output()
        .unwrap();
    if !String::from_utf8_lossy(&output.stdout).contains("agent_state") {
        failures.push("agent path");
    }
    let good = home.0.join(&value);
    private_state(&good, br#"{"bank_url":"http://127.0.0.1:1","agent_id":"fixture","credential":"w44-secret-value"}"#);
    for inline in [false, true] {
        let mut command = diagnose(&home, "http://127.0.0.1:1");
        if inline {
            let mut argument = std::ffi::OsString::from("--agent-state=");
            argument.push(&good);
            command.arg(argument);
        } else {
            command.arg("--agent-state").arg(&good);
        }
        let output = command.output().unwrap();
        let parsed = serde_json::from_slice::<Value>(&output.stdout).ok();
        let ok = parsed.as_ref().is_some_and(|value| {
            value.get("daemon_status").is_some() && value.get("agent_state").is_none()
        });
        eprintln!("existing non-Unicode agent path (inline={inline}): {ok}");
        if !ok {
            failures.push(if inline {
                "inline non-Unicode agent path"
            } else {
                "existing non-Unicode agent path"
            });
        }
    }
    let output = command(&home).arg("doctor").arg(&value).output().unwrap();
    if output.status.code() != Some(2)
        || !String::from_utf8_lossy(&output.stderr).contains("Unicode")
    {
        failures.push("option");
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn native_saved_connection_failure_does_not_prevent_other_checks() {
    let home = Home::new();
    std::fs::create_dir_all(home.0.join("codex/pseudolife")).unwrap();
    private_state(
        &home.0.join("codex/pseudolife/connection.json"),
        b"{broken w44-secret-value",
    );
    let output = command(&home)
        .arg("doctor")
        .env_remove("PSEUDOLIFE_MCP_DAEMON_URL")
        .env("CODEX_THREAD_ID", "fixture")
        .env("PATH", home.0.join("absent"))
        .output()
        .unwrap();
    let map = report(&output);
    assert!(map["host_connection"].as_str().unwrap().contains("Codex"));
    assert_eq!(map["daemon_status"], "not_checked");
    assert!(map.contains_key("path_resolution"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("w44-secret-value"));
    // An explicit intended daemon bypasses the broken saved connection.
    let output = diagnose(&home, "http://127.0.0.1:1")
        .env("CODEX_THREAD_ID", "fixture")
        .output()
        .unwrap();
    assert!(!report(&output).contains_key("host_connection"));
}

#[test]
fn native_agent_link_and_plain_file_are_distinguished() {
    let home = Home::new();
    let path = home.0.join("state.json");
    private_state(&path, br#"{"bank_url":"http://127.0.0.1:1","agent_id":"fixture","credential":"w44-secret-value"}"#);
    let link = home.0.join("link.json");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&path, &link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&path, &link).unwrap();
    let output = diagnose(&home, "http://127.0.0.1:1")
        .arg("--agent-state")
        .arg(&link)
        .output()
        .unwrap();
    std::fs::remove_file(link).unwrap();
    let map = report(&output);
    assert!(map["agent_state"].as_str().unwrap().contains("link"));
    let output = diagnose(&home, "http://127.0.0.1:1")
        .arg("--agent-state")
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        !report(&output).contains_key("agent_state"),
        "{:?}",
        report(&output)
    );
}

#[test]
fn native_trusted_directory_redirect_is_read_normally() {
    let home = Home::new();
    // TEMP can grant other users Modify. Protect only this disposable holder.
    pseudolife_stdio::board::state::private_dir(&home.0).unwrap();
    let directory = home.0.join("original");
    pseudolife_stdio::board::state::private_dir(&directory).unwrap();
    private_state(&directory.join("state.json"), br#"{"bank_url":"http://127.0.0.1:1","agent_id":"fixture","credential":"w44-secret-value"}"#);
    let link = home.0.join("redirect");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&directory, &link).unwrap();
    #[cfg(windows)]
    {
        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&directory)
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    let output = diagnose(&home, "http://127.0.0.1:1")
        .arg("--agent-state")
        .arg(link.join("state.json"))
        .output()
        .unwrap();
    #[cfg(windows)]
    std::fs::remove_dir(link).unwrap();
    #[cfg(unix)]
    std::fs::remove_file(link).unwrap();
    assert!(
        !report(&output).contains_key("agent_state"),
        "{:?}",
        report(&output)
    );
}

#[test]
fn native_probe_header_failure_names_cause_and_continues() {
    let daemon = RawDaemon::start(|path| {
        if path == "/api/hook/coordination-start" {
            (b"HTTP/1.1 200 OK\r\nX-PL-Board: on\r\nX-PL-Board: on\r\nContent-Length: 2\r\n\r\n{}".to_vec(), 0)
        } else {
            (b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 21\r\n\r\n{\"status\":\"degraded\"}".to_vec(), 0)
        }
    });
    let home = Home::new();
    let output = diagnose(&home, &daemon.url)
        .env("PSEUDOLIFE_MCP_TOKEN", "w44-secret-value")
        .output()
        .unwrap();
    let map = report(&output);
    assert!(map["board"].as_str().unwrap().contains("X-PL-Board"));
    assert!(
        daemon
            .paths
            .lock()
            .unwrap()
            .iter()
            .any(|path| path == "/health")
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("w44-secret-value"));
}

#[cfg(unix)]
#[test]
fn native_untrusted_directory_redirect_is_a_private_finding() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let directory = home.0.join("original");
    std::fs::create_dir(&directory).unwrap();
    private_state(&directory.join("state.json"), br#"{"bank_url":"http://127.0.0.1:1","agent_id":"fixture","credential":"w44-secret-value"}"#);
    let link = home.0.join("w44-secret-value");
    std::os::unix::fs::symlink(&directory, &link).unwrap();
    std::fs::set_permissions(&home.0, std::fs::Permissions::from_mode(0o777)).unwrap();
    let output = diagnose(&home, "http://127.0.0.1:1")
        .arg("--agent-state")
        .arg(link.join("state.json"))
        .output()
        .unwrap();
    std::fs::set_permissions(&home.0, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        report(&output)["agent_state"]
            .as_str()
            .unwrap()
            .contains("replace")
    );
    assert!(output.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("w44-secret-value"));
    let output = diagnose(&home, "http://127.0.0.1:1")
        .arg("--agent-state")
        .arg(link.join("state.json"))
        .output()
        .unwrap();
    std::fs::remove_file(link).unwrap();
    assert!(!report(&output).contains_key("agent_state"));
}

#[test]
fn native_reports_do_not_echo_bearers_or_credential_urls_from_answers() {
    let home = Home::new();
    let mut failures = Vec::new();
    for health in [
        json!({"status":"ok", "version":"w44-secret-value https://user:w44-url-password@example.com https://example.com/?token=w44-query-secret"}),
        json!({"status":"w44-secret-value"}),
        json!({"status":"postgresql://fixture:w44-url-password@example.invalid/bank"}),
    ] {
        let fixture = Fixture::start_with(Setup {
            health: vec![Reply::Http(200, health.to_string())],
            ..Setup::default()
        });
        let output = diagnose(&home, &fixture.url)
            .env("PSEUDOLIFE_MCP_TOKEN", "w44-secret-value")
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let safe = !text.contains("w44-secret-value")
            && !text.contains("w44-url-password")
            && !text.contains("w44-query-secret")
            && text.contains("redacted");
        eprintln!("response redaction cell: {safe}");
        if !safe {
            failures.push("reflected response credential");
        }
    }
    // Redaction must not change version comparison or health classification.
    let fixture = healthy_fixture();
    let output = diagnose(&home, &fixture.url)
        .env("PSEUDOLIFE_MCP_TOKEN", env!("CARGO_PKG_VERSION"))
        .output()
        .unwrap();
    assert!(!report(&output).contains_key("error"));
    assert_eq!(report(&output)["ok"], true);
    assert_eq!(report(&output)["daemon_status"], "ok");
    let fixture = Fixture::start_with(Setup {
        health: vec![Reply::Http(
            200,
            json!({"status":"https://example.invalid/status"}).to_string(),
        )],
        ..Setup::default()
    });
    let output = diagnose(&home, &fixture.url).output().unwrap();
    assert_eq!(
        report(&output)["daemon_status"],
        "https://example.invalid/status"
    );
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn native_review_local_paths_redact_credentials() {
    let home = Home::new();
    let launcher = home.0.join(if cfg!(windows) {
        "w44-secret-value.exe"
    } else {
        "w44-secret-value.é"
    });
    std::fs::write(&launcher, b"fixture").unwrap();
    for token in ["w44-secret-value", "t"] {
        let output = diagnose(&home, "http://127.0.0.1:1")
            .env("PSEUDOLIFE_MCP_TOKEN", token)
            .env("PSEUDOLIFE_SHIM_RUNTIMES", "fixture")
            .env("PSEUDOLIFE_SHIM_LAUNCHER", &launcher)
            .output()
            .unwrap();
        let map = report(&output);
        assert_eq!(map["error"], "DaemonUnavailable");
        assert_eq!(map["daemon_status"], "unreachable");
        assert_eq!(map["path_resolution"]["launcher"], "[redacted]");
        if token != "t" {
            assert!(!String::from_utf8_lossy(&output.stdout).contains(token));
            assert!(!String::from_utf8_lossy(&output.stderr).contains(token));
            assert!(
                map["path_resolution"]["launcher"]
                    .as_str()
                    .unwrap()
                    .contains("[redacted]")
            );
        }
    }
}

#[test]
fn native_review_bad_claude_registration_keeps_codex_credentials() {
    let home = Home::new();
    std::fs::create_dir(home.0.join("claude")).unwrap();
    std::fs::create_dir(home.0.join("codex")).unwrap();
    std::fs::write(home.0.join("claude/.claude.json"), b"{").unwrap();
    let fixture = healthy_fixture();
    std::fs::write(
        home.0.join("codex/config.toml"),
        format!(
            "[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_MCP_TOKEN = 'w44-secret-value'\nPSEUDOLIFE_MCP_DAEMON_URL = '{}'\n",
            fixture.url
        ),
    )
    .unwrap();
    let output = diagnose(&home, &fixture.url).output().unwrap();
    let map = report(&output);
    assert!(
        map["credential_source"]
            .as_str()
            .unwrap()
            .starts_with("Codex registration")
    );
    assert!(
        map["registrations"]
            .as_str()
            .unwrap()
            .contains("invalid JSON")
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("w44-secret-value"));
    assert!(!map.contains_key("error"));
    std::fs::write(home.0.join("claude/.claude.json"), b"{}").unwrap();
    let output = diagnose(&home, &fixture.url).output().unwrap();
    let map = report(&output);
    assert!(
        map["credential_source"]
            .as_str()
            .unwrap()
            .starts_with("Codex registration")
    );
    assert!(!map.contains_key("registrations"));
}

#[test]
fn native_review_registration_source_path_redacts_credentials() {
    let home = Home::new();
    for directory in ["w44-secret-value", "ordinary-codex"] {
        let codex = home.0.join(directory);
        std::fs::create_dir(&codex).unwrap();
        std::fs::write(
            codex.join("config.toml"),
            "[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_MCP_TOKEN = 'w44-secret-value'\nPSEUDOLIFE_MCP_DAEMON_URL = 'http://127.0.0.1:1'\n",
        )
        .unwrap();
        let output = diagnose(&home, "http://127.0.0.1:1")
            .env("CODEX_HOME", &codex)
            .output()
            .unwrap();
        assert!(!String::from_utf8_lossy(&output.stdout).contains("w44-secret-value"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("w44-secret-value"));
        let map = report(&output);
        assert_eq!(map["error"], "DaemonUnavailable");
        let source = map["credential_source"].as_str().unwrap();
        assert!(source.starts_with("Codex registration ("));
        if directory == "ordinary-codex" {
            assert!(source.contains(directory));
        }
    }
}

#[cfg(windows)]
#[test]
fn native_review_git_bash_path_redacts_credentials() {
    let home = Home::new();
    let directory = home.0.join("w44-secret-value");
    std::fs::create_dir(&directory).unwrap();
    let bash = directory.join("bash.exe");
    std::fs::write(&bash, b"fixture only; never executed").unwrap();
    let output = diagnose(&home, "http://127.0.0.1:1")
        .env("CLAUDE_CODE_GIT_BASH_PATH", &bash)
        .env("PSEUDOLIFE_MCP_TOKEN", "w44-secret-value")
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&output.stdout).contains("w44-secret-value"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("w44-secret-value"));
    let output = diagnose(&home, "http://127.0.0.1:1")
        .env("CLAUDE_CODE_GIT_BASH_PATH", &bash)
        .output()
        .unwrap();
    assert_eq!(report(&output)["git_bash"], bash.to_string_lossy().as_ref());
}

#[test]
fn native_review_expanded_codex_home_does_not_claim_plugin_absent() {
    let home = Home::new();
    let codex = home.0.join("codex");
    std::fs::create_dir(&codex).unwrap();
    std::fs::write(
        codex.join("config.toml"),
        "[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n",
    )
    .unwrap();
    let fixture = Fixture::start_with(Setup {
        health: vec![Reply::Http(
            200,
            json!({"status":"ok", "version":env!("CARGO_PKG_VERSION"), "hooks_digest":"fixture"})
                .to_string(),
        )],
        ..Setup::default()
    });
    let output = diagnose(&home, &fixture.url)
        .env("CODEX_HOME", "~/codex")
        .output()
        .unwrap();
    let map = report(&output);
    let line = map["codex_hooks"].as_str().unwrap();
    assert!(
        line.contains("CODEX_HOME") && line.contains("absolute"),
        "{line}"
    );
    let fixture = Fixture::start_with(Setup {
        health: vec![Reply::Http(
            200,
            json!({"status":"ok", "version":env!("CARGO_PKG_VERSION"), "hooks_digest":"fixture"})
                .to_string(),
        )],
        ..Setup::default()
    });
    let output = diagnose(&home, &fixture.url)
        .env("CODEX_HOME", &codex)
        .output()
        .unwrap();
    let map = report(&output);
    let line = map["codex_hooks"].as_str().unwrap();
    assert!(line.starts_with("plugin-managed"), "{line}");
}

#[test]
fn review_round2_recovery_registration_path_is_redacted() {
    for (token, error) in [
        ("w44-non-ascii-é-bearer", "BearerUnsendable"),
        ("w44 invalid bearer", "CredentialUnavailable"),
    ] {
        let home = Home::new();
        for name in [token, "ordinary-registration"] {
            let directory = home.0.join(name);
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(
                directory.join("config.toml"),
                format!(
                    "[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_MCP_TOKEN = '{token}'\nPSEUDOLIFE_MCP_DAEMON_URL = 'http://127.0.0.1:1'\n"
                ),
            )
            .unwrap();
            let output = diagnose(&home, "http://127.0.0.1:1")
                .env("CODEX_HOME", &directory)
                .output()
                .unwrap();
            let map = report(&output);
            assert_eq!(map["error"], error);
            assert!(!Value::Object(map.clone()).to_string().contains(token));
            assert!(!String::from_utf8_lossy(&output.stderr).contains(token));
            if name != token {
                assert!(map["recovery"].as_str().unwrap().contains(name));
            }
        }
    }
}

#[test]
fn review_round2_runtime_identity_paths_are_redacted() {
    let home = Home::new();
    let directory = home.0.join("w44-identity-bearer");
    std::fs::create_dir(&directory).unwrap();
    let template = diagnose(&home, "http://127.0.0.1:1");
    let executable = directory.join(if cfg!(windows) {
        "doctor.exe"
    } else {
        "doctor"
    });
    std::fs::copy(template.get_program(), &executable).unwrap();
    let token_file = home.0.join("token");
    private_state(&token_file, b"w44-file-bearer");
    for (token, from_file) in [
        ("w44-identity-bearer", false),
        ("unrelated-bearer", false),
        ("w44-identity-bearer", true),
    ] {
        let mut child = Command::new(&executable);
        child
            .env_clear()
            .envs(
                template
                    .get_envs()
                    .filter_map(|(key, value)| value.map(|value| (key, value))),
            )
            .env("PSEUDOLIFE_MCP_TOKEN", token)
            .current_dir(&home.0)
            .args(["doctor", "--timeout", "0.2"]);
        if from_file {
            child.env("PSEUDOLIFE_MCP_TOKEN_FILE", &token_file);
        }
        let output = child.output().unwrap();
        let map = report(&output);
        if token == "w44-identity-bearer" {
            assert_eq!(map["interpreter"], "[redacted]");
            assert_eq!(map["source"], "[redacted]");
            assert!(!Value::Object(map).to_string().contains(token));
        } else {
            assert!(
                map["interpreter"]
                    .as_str()
                    .unwrap()
                    .contains("w44-identity-bearer")
            );
            assert!(
                map["source"]
                    .as_str()
                    .unwrap()
                    .contains("w44-identity-bearer")
            );
        }
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn review_round2_http_errors_name_daemon_repair_before_json() {
    let home = Home::new();
    for (status, error) in [(502, "DaemonUnavailable"), (200, "DaemonUnrecognized")] {
        let daemon = RawDaemon::start(move |_| {
            let body = b"<html>fixture gateway error</html>";
            (format!("HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), String::from_utf8_lossy(body)).into_bytes(), 0)
        });
        let output = diagnose(&home, &daemon.url).output().unwrap();
        let map = report(&output);
        assert_eq!(map["error"], error);
        let cause = map["health_response"].as_str().unwrap();
        assert!(cause.contains("daemon"));
        if status == 502 {
            assert!(cause.contains("502"));
        }
        assert!(!cause.contains("correct the JSON syntax"));
    }
}

#[test]
fn review_round2_maintainer_http_status_precedes_json() {
    let home = Home::new();
    for (status, body, expected) in [
        (500, "<html>fixture gateway error</html>", "not_checked"),
        (
            200,
            "{\"rp_id\":\"localhost\",\"origin\":\"http://localhost\"}",
            "on",
        ),
    ] {
        let daemon = RawDaemon::start(move |path| {
            let (status, body, header) = match path {
                "/api/hook/coordination-start" => (200, "{}", "X-PL-Board: on\r\n"),
                "/api/maintainer" => (status, body, ""),
                _ => (503, "{\"status\":\"degraded\"}", ""),
            };
            (format!("HTTP/1.1 {status} Fixture\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_bytes(), 0)
        });
        let output = diagnose(&home, &daemon.url)
            .env("PSEUDOLIFE_MCP_TOKEN", "w44-round2-bearer")
            .output()
            .unwrap();
        let map = report(&output);
        assert_eq!(map["maintainer_passkeys"]["state"], expected);
        if status == 500 {
            let line = map["maintainer_passkeys"]["line"].as_str().unwrap();
            assert!(line.contains("HTTP 500") && line.contains("daemon"));
            assert!(!line.contains("correct the JSON syntax"));
        }
    }
}

#[test]
fn review_round2_bad_settings_preserve_independent_client_checks() {
    let home = Home::new();
    let config = home.0.join("claude");
    std::fs::create_dir_all(config.join("plugins")).unwrap();
    std::fs::write(
        config.join(".claude.json"),
        "{\"mcpServers\":{\"pseudolife-memory\":{}}}",
    )
    .unwrap();
    std::fs::write(
        config.join("plugins/installed_plugins.json"),
        "{\"plugins\":{\"pseudolife-memory@pseudolife-mcp\":[{}]}}",
    )
    .unwrap();
    let bash = home.0.join("bash.exe");
    std::fs::write(&bash, b"never executed").unwrap();
    for settings in ["{", "{}"] {
        std::fs::write(config.join("settings.json"), settings).unwrap();
        let output = diagnose(&home, "http://127.0.0.1:1")
            .env("CLAUDE_CODE_GIT_BASH_PATH", &bash)
            .output()
            .unwrap();
        let map = report(&output);
        let wake = &map["wake"]["claude_code"];
        assert_eq!(wake["registered"], true);
        if settings == "{" {
            assert!(wake.to_string().contains("settings.json"));
            assert!(!wake.to_string().contains("~/.claude.json"));
        } else {
            assert_eq!(wake["stop_hook"], "on");
        }
        if cfg!(windows) {
            assert_eq!(map["git_bash"], bash.to_string_lossy().as_ref());
            assert!(map.contains_key("bash_on_path"));
            assert_eq!(map["bash_on_path_is_wsl_launcher"], false);
            if settings == "{" {
                assert!(
                    map["git_bash_settings"]
                        .as_str()
                        .unwrap()
                        .contains("settings.json")
                );
            }
        }
    }
}

#[test]
fn review_round2_unreadable_registrations_are_not_absent() {
    let home = Home::new();
    let mut failed = Vec::new();
    for name in ["claude/.claude.json", "codex/config.toml"] {
        let path = home.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"\xff").unwrap();
        let output = diagnose(&home, "http://127.0.0.1:1").output().unwrap();
        let map = report(&output);
        let found = map
            .get("registrations")
            .and_then(Value::as_str)
            .is_some_and(|finding| {
                finding.contains("UTF-8")
                    && finding.contains(path.file_name().unwrap().to_str().unwrap())
            });
        eprintln!("unreadable registration {name}: {found}");
        if !found {
            failed.push(name);
        }
        std::fs::remove_file(&path).unwrap();
        let output = diagnose(&home, "http://127.0.0.1:1").output().unwrap();
        assert!(!report(&output).contains_key("registrations"));
    }
    assert!(failed.is_empty(), "{failed:?}");
}

#[cfg(unix)]
#[test]
fn review_round2_permission_denied_registration_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let mut failed = Vec::new();
    for name in ["claude/.claude.json", "codex/config.toml"] {
        let path = home.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).unwrap();
        let output = diagnose(&home, "http://127.0.0.1:1").output().unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let found = report(&output)
            .get("registrations")
            .and_then(Value::as_str)
            .is_some_and(|finding| finding.contains("PermissionDenied"));
        eprintln!("registration permissions {name}: {found}");
        if !found {
            failed.push(name);
        }
        std::fs::remove_file(path).unwrap();
        assert!(
            !report(&diagnose(&home, "http://127.0.0.1:1").output().unwrap())
                .contains_key("registrations")
        );
    }
    assert!(failed.is_empty(), "{failed:?}");
}

#[test]
fn review_round2_utf8_bom_credentials_and_wake_agree() {
    let mut failed = Vec::new();
    for (name, text, client) in [
        (
            "claude/.claude.json",
            "{\"mcpServers\":{\"pseudolife-memory\":{\"env\":{\"PSEUDOLIFE_MCP_TOKEN\":\"w44-round2-bearer\"}}}}",
            "claude_code",
        ),
        (
            "codex/config.toml",
            "[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_MCP_TOKEN='w44-round2-bearer'\n",
            "codex",
        ),
    ] {
        let home = Home::new();
        let path = home.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut wakes = Vec::new();
        for prefix in ["", "\u{feff}"] {
            std::fs::write(&path, format!("{prefix}{text}")).unwrap();
            let output = diagnose(&home, "http://127.0.0.1:1").output().unwrap();
            let map = report(&output);
            assert!(!map.contains_key("registrations"));
            let found = map["wake"][client]["registered"] == true;
            eprintln!("BOM wake {client}, BOM={}: {found}", !prefix.is_empty());
            if !found {
                failed.push(client);
            }
            wakes.push(map["wake"][client].clone());
            assert!(!Value::Object(map).to_string().contains("w44-round2-bearer"));
        }
        if wakes[0] != wakes[1] {
            failed.push(client);
        }
        std::fs::write(&path, format!("\u{feff}\u{feff}{text}")).unwrap();
        let output = diagnose(&home, "http://127.0.0.1:1").output().unwrap();
        let map = report(&output);
        let refused = map
            .get("registrations")
            .and_then(Value::as_str)
            .is_some_and(|finding| {
                finding.contains("byte-order marks") && finding.contains("remove")
            });
        eprintln!("double BOM named finding {client}: {refused}");
        if !refused {
            failed.push(client);
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

#[cfg(windows)]
#[test]
fn review_round2_git_bash_bad_settings_keeps_path_checks() {
    let home = Home::new();
    std::fs::create_dir(home.0.join("claude")).unwrap();
    let bash = home.0.join("bash.exe");
    std::fs::write(&bash, b"never executed").unwrap();
    for settings in ["{", "{}"] {
        std::fs::write(home.0.join("claude/settings.json"), settings).unwrap();
        let output = diagnose(&home, "http://127.0.0.1:1")
            .env("CLAUDE_CODE_GIT_BASH_PATH", &bash)
            .output()
            .unwrap();
        let map = report(&output);
        assert_eq!(map["git_bash"], bash.to_string_lossy().as_ref());
        assert!(map.contains_key("bash_on_path"));
        assert_eq!(map["bash_on_path_is_wsl_launcher"], false);
        if settings == "{" {
            assert!(
                map["git_bash_settings"]
                    .as_str()
                    .unwrap()
                    .contains("settings.json")
            );
        }
    }
}

#[test]
fn review_round2_native_usage_and_help_precedence() {
    let home = Home::new();
    let value = diagnose(&home, "http://127.0.0.1:1")
        .arg("--agent-state=--help")
        .output()
        .unwrap();
    assert_eq!(value.status.code(), Some(1));
    assert_eq!(report(&value)["error"], "DaemonUnavailable");
    let output = command(&home)
        .args([
            "doctor",
            "--disposable-proof",
            "--agent-state",
            "missing.json",
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("pseudolife-mcp doctor") && !text.contains("cli.py"));
    assert_eq!(output.status.code(), Some(2));
    let output = command(&home)
        .args(["doctor", "--agent-state", "--help"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("Usage: pseudolife-mcp doctor"));
    assert!(output.stderr.is_empty());
}

#[cfg(unix)]
#[test]
fn review_round2_untrusted_credential_report_omits_link_paths() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let directory = home.0.join("original");
    std::fs::create_dir(&directory).unwrap();
    private_state(&directory.join("token"), b"w44-round2-bearer");
    let link = home.0.join("w44-private-path-marker");
    std::os::unix::fs::symlink(&directory, &link).unwrap();
    std::fs::set_permissions(&home.0, std::fs::Permissions::from_mode(0o777)).unwrap();
    let output = diagnose(&home, "http://127.0.0.1:1")
        .env("PSEUDOLIFE_MCP_TOKEN_FILE", link.join("token"))
        .output()
        .unwrap();
    std::fs::set_permissions(&home.0, std::fs::Permissions::from_mode(0o700)).unwrap();
    // The shared opener's separate stderr sink is outside this row's ownership.
    let map = report(&output);
    assert_eq!(map["error"], "CredentialUnavailable");
    assert!(
        !Value::Object(map)
            .to_string()
            .contains("w44-private-path-marker")
    );
    let output = diagnose(&home, "http://127.0.0.1:1")
        .env("PSEUDOLIFE_MCP_TOKEN_FILE", link.join("token"))
        .output()
        .unwrap();
    assert_eq!(report(&output)["error"], "DaemonUnavailable");
    assert!(output.stderr.is_empty());
}
