#![forbid(unsafe_code)]
//! `invite` and `pair` without a database: actionable native refusals
//! before any effect, and `pair` end to end against
//! an in-test stand-in daemon (the owner-only token file, the hash-only
//! redemption, the kept file of an unknown outcome). Database-backed
//! `invite` behaviour is covered by the golden harness and
//! `rust/cli_harness/test_pairing_native.py`.
#[path = "common/cli.rs"]
mod cli;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

// Keep failed assertions free of argv, input and output: all three may carry
// a credential. Each case must fail on the original generic deferral.
fn native_refusal(mode: &str, argv: &[&str], env: &[(&str, &str)], input: &[u8], cause: &str) {
    let home = Home::new("native-refusal");
    let mut cmd = command(&home.0, mode);
    cmd.args(argv).envs(env.iter().copied());
    let output = run(cmd, input);
    let combined = [output.stdout, output.stderr].concat();
    let text = String::from_utf8_lossy(&combined);
    assert!(!output.status.success(), "invalid input was accepted");
    assert!(!text.contains("deferred"), "generic deferral remains");
    assert!(text.contains(cause), "refusal did not name the cause");
    assert!(
        !text.contains("fixture-private-secret"),
        "diagnostic exposed a secret"
    );
    assert!(home.entries().is_empty(), "refusal changed local state");
}

macro_rules! native_refusal_case {
    ($name:ident, $mode:literal, $args:expr, $env:expr, $input:expr, $cause:literal) => {
        #[test]
        fn $name() {
            native_refusal($mode, $args, $env, $input, $cause);
        }
    };
}

native_refusal_case!(
    native_refusal_expiry_short,
    "invite",
    &["laptop", "--expires", "59s"],
    &[],
    b"",
    "--expires"
);
native_refusal_case!(
    native_refusal_expiry_long,
    "invite",
    &["laptop", "--expires", "25h"],
    &[],
    b"",
    "--expires"
);
native_refusal_case!(
    native_refusal_expiry_shape,
    "invite",
    &["laptop", "--expires", "fixture-private-secret"],
    &[],
    b"",
    "--expires"
);
native_refusal_case!(
    native_refusal_port_range,
    "invite",
    &["--list", "--port", "65536"],
    &[],
    b"",
    "--port"
);
native_refusal_case!(
    native_refusal_port_shape,
    "invite",
    &["--list", "--port", "fixture-private-secret"],
    &[],
    b"",
    "--port"
);
native_refusal_case!(
    native_refusal_env_port,
    "invite",
    &["--list"],
    &[("PSEUDOLIFE_MCP_PORT", "fixture-private-secret")],
    b"",
    "PSEUDOLIFE_MCP_PORT"
);
native_refusal_case!(
    native_refusal_tier,
    "invite",
    &["laptop", "--tier", "fixture-private-secret"],
    &[],
    b"",
    "--tier"
);
native_refusal_case!(
    native_refusal_ownership,
    "invite",
    &["laptop", "--mine", "--someone-else"],
    &[],
    b"",
    "--mine"
);
native_refusal_case!(
    native_refusal_board_conflict,
    "invite",
    &["laptop", "--board", "--no-board"],
    &[],
    b"",
    "--board"
);
native_refusal_case!(
    native_refusal_missing_value,
    "invite",
    &["laptop", "--expires"],
    &[],
    b"",
    "--expires"
);
native_refusal_case!(
    native_refusal_unknown_argument,
    "invite",
    &["--fixture-private-secret"],
    &[],
    b"",
    "--help"
);
native_refusal_case!(
    native_refusal_extra_name,
    "invite",
    &["laptop", "fixture-private-secret"],
    &[],
    b"",
    "name"
);
native_refusal_case!(
    native_refusal_token_map_separator,
    "invite",
    &["laptop"],
    &[("PSEUDOLIFE_MCP_TOKENS", "fixture-private-secret")],
    b"",
    "PSEUDOLIFE_MCP_TOKENS"
);
native_refusal_case!(
    native_refusal_token_map_duplicate,
    "invite",
    &["laptop"],
    &[(
        "PSEUDOLIFE_MCP_TOKENS",
        "fixture-private-secret:a,fixture-private-secret:b"
    )],
    b"",
    "PSEUDOLIFE_MCP_TOKENS"
);
native_refusal_case!(
    native_refusal_token_map_reserved,
    "invite",
    &["laptop"],
    &[("PSEUDOLIFE_MCP_TOKENS", "fixture-private-secret:maintainer")],
    b"",
    "PSEUDOLIFE_MCP_TOKENS"
);
native_refusal_case!(
    native_refusal_token_map_unicode,
    "invite",
    &["laptop"],
    &[("PSEUDOLIFE_MCP_TOKENS", "fixture-private-secret:é")],
    b"",
    "PSEUDOLIFE_MCP_TOKENS"
);
native_refusal_case!(
    native_refusal_tier_map,
    "invite",
    &["laptop"],
    &[("PSEUDOLIFE_MCP_TIER_MAP", "fixture-private-secret:writer")],
    b"",
    "PSEUDOLIFE_MCP_TIER_MAP"
);
native_refusal_case!(
    native_refusal_dsn_shape,
    "invite",
    &["--list"],
    &[("PSEUDOLIFE_MCP_DATABASE_URL", "fixture-private-secret")],
    b"",
    "PSEUDOLIFE_MCP_DATABASE_URL"
);
native_refusal_case!(
    native_refusal_dsn_connection,
    "invite",
    &["--list"],
    &[(
        "PSEUDOLIFE_MCP_DATABASE_URL",
        "postgresql://unused:fixture-private-secret@127.0.0.1:9/pl_cf_unused"
    )],
    b"",
    "PSEUDOLIFE_MCP_DATABASE_URL"
);
native_refusal_case!(
    native_refusal_pair_missing_url,
    "pair",
    &[],
    &[],
    b"",
    "URL"
);
native_refusal_case!(
    native_refusal_pair_missing_path,
    "pair",
    &["http://127.0.0.1:9", "--token-file"],
    &[],
    b"",
    "--token-file"
);
native_refusal_case!(
    native_refusal_pair_extra_argument,
    "pair",
    &[
        "http://127.0.0.1:9",
        "abcd-efgh-jkmn",
        "fixture-private-secret"
    ],
    &[],
    b"",
    "--help"
);
native_refusal_case!(
    native_refusal_url_unicode,
    "pair",
    &["https://fixture-private-secret:pw@é", "abcd-efgh-jkmn"],
    &[],
    b"",
    "URL"
);
native_refusal_case!(
    native_refusal_url_space,
    "pair",
    &[
        "http://example.com/fixture-private-secret x",
        "abcd-efgh-jkmn"
    ],
    &[],
    b"",
    "URL"
);
native_refusal_case!(
    native_refusal_url_zone,
    "pair",
    &["http://[fe80::1%fixture-private-secret]", "abcd-efgh-jkmn"],
    &[],
    b"",
    "URL"
);
native_refusal_case!(
    native_refusal_url_ipvfuture,
    "pair",
    &["http://[v1.fixture-private-secret]", "abcd-efgh-jkmn"],
    &[],
    b"",
    "URL"
);
native_refusal_case!(
    native_refusal_url_bracket,
    "pair",
    &["http://[fixture-private-secret]", "abcd-efgh-jkmn"],
    &[],
    b"",
    "URL"
);
native_refusal_case!(
    native_refusal_stdin_utf8,
    "pair",
    &["http://127.0.0.1:9", "--read-code"],
    &[],
    b"fixture-private-secret\xff\n",
    "--read-code"
);
native_refusal_case!(
    native_refusal_home_relative,
    "pair",
    &["http://127.0.0.1:9", "abcd-efgh-jkmn"],
    &[("USERPROFILE", "relative"), ("HOME", "relative")],
    b"",
    "HOME"
);

#[test]
fn native_arguments_accept_equals_and_repeated_flags() {
    let home = Home::new("native-arguments");
    for args in [
        vec!["--version-check", "--expires=1m"],
        vec!["--version-check", "--json", "--json"],
        vec!["--version-check", "--port=00001"],
    ] {
        let mut cmd = command(&home.0, "invite");
        cmd.args(args);
        assert!(
            run(cmd, b"").status.success(),
            "ordinary argument spelling refused"
        );
    }
    for args in [
        vec!["--json", "http://127.0.0.1:9", "invalid"],
        vec!["http://127.0.0.1:9", "--json", "invalid", "--json"],
        vec![
            "http://127.0.0.1:9",
            "invalid",
            "--token-file=x.token",
            "--json",
        ],
    ] {
        let mut cmd = command(&home.0, "pair");
        cmd.args(args);
        let result = run(cmd, b"");
        assert!(
            result.status.code() == Some(2),
            "parser did not reach code validation"
        );
        assert!(serde_json::from_slice::<serde_json::Value>(&result.stdout).is_ok());
    }
    assert!(home.entries().is_empty());
}

#[test]
fn native_refusal_json_is_structured_and_secret_free() {
    let home = Home::new("native-json");
    for (mode, args) in [
        (
            "invite",
            vec!["laptop", "--expires=fixture-private-secret", "--json"],
        ),
        (
            "pair",
            vec!["https://fixture-private-secret:pw@é", "--json"],
        ),
    ] {
        let mut cmd = command(&home.0, mode);
        cmd.args(args);
        let result = run(cmd, b"");
        let value = serde_json::from_slice::<serde_json::Value>(&result.stdout);
        assert!(value.is_ok(), "native refusal did not return JSON");
        assert!(result.stderr.is_empty());
        assert!(!String::from_utf8_lossy(&result.stdout).contains("fixture-private-secret"));
    }
}

#[test]
fn native_refusal_near_misses_reach_the_next_check() {
    let home = Home::new("near-misses");
    for args in [
        vec!["--list", "--expires", "60s"],
        vec!["--list", "--expires", "24h"],
        vec!["--list", "--port", "1"],
        vec!["--list", "--port", "65535"],
        vec!["laptop", "--tier", "core"],
        vec!["laptop", "--mine"],
        vec!["laptop", "--someone-else"],
        vec!["laptop", "--board"],
        vec!["laptop", "--no-board"],
    ] {
        let mut cmd = command(&home.0, "invite");
        cmd.args(args);
        let result = run(cmd, b"");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("no database found"),
            "valid arguments refused"
        );
    }
    for (key, value) in [
        ("PSEUDOLIFE_MCP_PORT", "8765"),
        ("PSEUDOLIFE_MCP_TOKENS", "fixture-private-secret:other"),
        (
            "PSEUDOLIFE_MCP_TOKENS",
            "fixture-private-secret:other,distinct-token:another",
        ),
        ("PSEUDOLIFE_MCP_TIER_MAP", "other:core"),
    ] {
        let mut cmd = command(&home.0, "invite");
        cmd.arg("laptop").env(key, value);
        let result = run(cmd, b"");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("no database found"),
            "valid environment refused"
        );
    }
    for url in [
        "http://example.com",
        "https://xn--9ca.example",
        "http://[::1]:8765",
    ] {
        let mut cmd = command(&home.0, "pair");
        cmd.args([url, "--read-code"]);
        let result = run(cmd, b"invalid-code\n");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("not a pairing code"),
            "valid URL or stdin refused"
        );
    }
    assert!(home.entries().is_empty());
}

/// Arguments and environment variables for an invalid input.
type Shape<'a> = (Vec<&'a str>, Vec<(&'a str, PathBuf)>);

struct Home(PathBuf);
impl Home {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pairing-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn entries(&self) -> Vec<String> {
        let mut found = Vec::new();
        let mut stack = vec![self.0.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                found.push(path.strip_prefix(&self.0).unwrap().display().to_string());
                if path.is_dir() {
                    stack.push(path);
                }
            }
        }
        found.sort();
        found
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn command(home: &Path, mode: &str) -> Command {
    let mut command = cli::cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")));
    command
        .arg(mode)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("PATH", home.join("no-tools"))
        .env("PSEUDOLIFE_MCP_DATA_DIR", home.join("no-bank"))
        .env("ProgramW6432", home.join("no-programs"))
        .current_dir(home);
    command
}

fn run(mut command: Command, stdin: &[u8]) -> Output {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

fn assert_output(output: &Output, code: i32, stdout: &str, stderr: &str) {
    assert_eq!(
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned()
        ),
        (
            Some(code),
            String::from_utf8(cli::native_text(stdout)).unwrap(),
            String::from_utf8(cli::native_text(stderr)).unwrap()
        )
    );
}

#[test]
fn invite_refusals_before_the_database_match_the_oracle() {
    let home = Home::new("invite-refusals");
    let cases: [(&[&str], i32, &str, &str); 8] = [
        // `target = args.name or args.revoke`: an empty --revoke is a target.
        (
            &["--list", "--revoke", ""],
            2,
            "",
            "invite: the principal name is invalid: use lowercase letters, digits, '.', '_' and '-', starting with a letter or digit, at most 64 characters\n",
        ),
        (
            &["", "--list", "--revoke", ""],
            2,
            "",
            "invite: the principal name is invalid: use lowercase letters, digits, '.', '_' and '-', starting with a letter or digit, at most 64 characters\n",
        ),
        (
            &[],
            2,
            "",
            "invite: give one of: a name to invite, --list, or --revoke NAME\n",
        ),
        (
            &["Laptop"],
            2,
            "",
            "invite: the principal name is invalid: use lowercase letters, digits, '.', '_' and '-', starting with a letter or digit, at most 64 characters\n",
        ),
        (
            &["daemon"],
            4,
            "",
            "invite: 'daemon' is reserved; choose another name\n",
        ),
        (
            &["--revoke", "alpha"],
            2,
            "",
            "invite: not interactive: re-run with --yes to revoke\n",
        ),
        (
            &["--version-check"],
            0,
            "pseudolife-mcp invite 1\npseudolife-mcp invite 2\n",
            "",
        ),
        (
            &["--list", "--revoke", "a", "--json"],
            2,
            "{\n  \"error\": \"give one of: a name to invite, --list, or --revoke NAME\",\n  \"notes\": [],\n  \"exit\": 2\n}\n",
            "",
        ),
    ];
    for (argv, code, stdout, stderr) in cases {
        let output = run(
            {
                let mut command = command(&home.0, "invite");
                command.args(argv);
                command
            },
            b"",
        );
        assert_output(&output, code, stdout, stderr);
    }
    let mut tokens = command(&home.0, "invite");
    tokens
        .args(["laptop", "--url", "http://example.com"])
        .env("PSEUDOLIFE_MCP_TOKENS", "tok:Laptop");
    assert_output(
        &run(tokens, b""),
        4,
        "",
        "invite: laptop already has a token in PSEUDOLIFE_MCP_TOKENS; an environment principal keeps working as it is, and a stored one of the same name would be shadowed by it\n",
    );
    assert_eq!(home.entries(), Vec::<String>::new());
}

/// A daemon-only update leaves the host CLI older than the image: every
/// release before v59, Python CLI and shim alike, accepted the image only
/// when the output `startswith("pseudolife-mcp invite 1")`, so it must
/// still start that way, or a plain invite is refused as an image that
/// predates `invite`.
#[test]
fn invite_version_check_still_answers_an_older_host_cli() {
    let home = Home::new("invite-version");
    let mut check = command(&home.0, "invite");
    check.arg("--version-check");
    let output = run(check, b"");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.starts_with("pseudolife-mcp invite 1"), "{stdout:?}");
    assert!(stdout.lines().any(|line| line == "pseudolife-mcp invite 2"));
}

#[test]
fn invite_failures_leave_local_state_unchanged() {
    let home = Home::new("invite-defer");
    // An address nothing listens on: a deferral must come before any use.
    let dsn = "postgresql://nobody:nothing@127.0.0.1:9/pl_cf_unused";
    std::fs::create_dir(home.0.join("tools")).unwrap();
    std::fs::write(home.0.join("tools").join("tailscale"), b"stand-in").unwrap();
    std::fs::create_dir(home.0.join("data")).unwrap();
    std::fs::write(
        home.0.join("data").join("config.yaml"),
        b"coordination: {}\n",
    )
    .unwrap();
    let before = home.entries();
    let shapes: Vec<Shape> = vec![
        (vec!["--list"], vec![]),
        (vec!["laptop", "--expires", "30s"], vec![]),
        (vec!["laptop", "--tier", "writer"], vec![]),
        (vec!["laptop", "--url=http://example.com"], vec![]),
        (vec!["laptop", "--json", "--json"], vec![]),
        (vec!["laptop"], vec![("PATH", home.0.join("tools"))]),
        (
            vec!["laptop", "--url", "http://example.com"],
            vec![("PSEUDOLIFE_MCP_DATA_DIR", home.0.join("data"))],
        ),
    ];
    for (argv, extra) in shapes {
        let mut command = command(&home.0, "invite");
        command.args(&argv);
        command.env("PSEUDOLIFE_MCP_DATABASE_URL", dsn);
        for (name, value) in extra {
            command.env(name, value);
        }
        let result = run(command, b"");
        assert!(!result.status.success());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("deferred"));
    }
    let mut malformed = command(&home.0, "invite");
    malformed
        .args(["laptop", "--url", "http://example.com"])
        .env("PSEUDOLIFE_MCP_DATABASE_URL", dsn)
        .env("PSEUDOLIFE_MCP_TOKENS", "no-separator");
    let result = run(malformed, b"");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("PSEUDOLIFE_MCP_TOKENS"));
    assert_eq!(home.entries(), before);
}

#[test]
fn operator_help_and_missing_bank_do_not_need_a_runtime() {
    let home = Home::new("help-no-bank");
    for (mode, expected) in [
        ("invite", include_str!("../src/cli/pairing/invite_help.txt")),
        ("pair", include_str!("../src/cli/pairing/pair_help.txt")),
    ] {
        let mut help = command(&home.0, mode);
        help.arg("--help");
        assert_output(&run(help, b""), 0, &expected.replace("\r\n", "\n"), "");
    }
    let mut invite = command(&home.0, "invite");
    invite.arg("--list");
    assert_output(
        &run(invite, b""),
        4,
        "",
        "invite: no database found: set PSEUDOLIFE_MCP_DATABASE_URL, or run this on the daemon's host (a Docker install runs it in the daemon container)\n",
    );
    assert!(home.entries().is_empty());
}

/// A stand-in daemon: `/health`, `POST /api/pair` (answers consumed in
/// order: "pair", "drop" or a status) and the bearer-checked episodes probe.
struct Daemon {
    url: String,
    seen: Arc<Mutex<Vec<(String, String, String)>>>,
}

fn daemon(health: &'static str, answers: Vec<&'static str>) -> Daemon {
    daemon_with_hook(health, answers, None)
}

fn daemon_with_hook(
    health: &'static str,
    answers: Vec<&'static str>,
    hook: Option<Box<dyn Fn() + Send>>,
) -> Daemon {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    std::thread::spawn(move || {
        let mut answers = answers.into_iter();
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
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap();
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => length = value.trim().parse().unwrap(),
                    "authorization" => authorization = value.trim().to_owned(),
                    "origin" => panic!("pair sent an Origin header"),
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body = String::from_utf8(body).unwrap();
            if method == "POST"
                && let Some(hook) = &hook
            {
                hook();
            }
            record
                .lock()
                .unwrap()
                .push((method.clone(), path.clone(), body.clone()));
            let (status, payload) = match (method.as_str(), path.as_str()) {
                ("GET", "/health") => (200, health.to_owned()),
                ("POST", "/api/pair") => match answers.next().unwrap_or("pair") {
                    "drop" => continue,
                    "pair" => {
                        let hash = body.split('"').nth(7).unwrap().to_owned();
                        paired.get_or_insert(hash);
                        (
                            200,
                            r#"{"principal": "laptop", "tier": "writer", "bank": "b1"}"#.to_owned(),
                        )
                    }
                    status => (status.parse().unwrap(), r#"{"error": "x"}"#.to_owned()),
                },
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

#[test]
fn native_refusal_cleanup_keeps_token_and_names_recovery() {
    let home = Home::new("cleanup-error");
    let directory = home.0.join("tokens");
    std::fs::create_dir(&directory).unwrap();
    let target = directory.join("new.token");
    let held = Arc::new(Mutex::new(None::<std::fs::File>));
    let hook_target = target.clone();
    let hook_held = Arc::clone(&held);
    let fixture = daemon_with_hook(
        r#"{"status":"ok","auth":true}"#,
        vec!["429"],
        Some(Box::new(move || {
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                *hook_held.lock().unwrap() = Some(
                    std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(3)
                        .open(&hook_target)
                        .unwrap(),
                );
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = &hook_held;
                std::fs::set_permissions(
                    hook_target.parent().unwrap(),
                    std::fs::Permissions::from_mode(0o500),
                )
                .unwrap();
            }
        })),
    );
    let mut cmd = command(&home.0, "pair");
    cmd.args([fixture.url.as_str(), "abcd-efgh-jkmn", "--token-file"])
        .arg(&target)
        .arg("--json");
    let output = run(cmd, b"");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    held.lock().unwrap().take();
    let token = std::fs::read_to_string(&target).unwrap();
    assert_eq!(output.status.code(), Some(5));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        report["state"] == "cleanup_failed",
        "cleanup state was lost"
    );
    assert!(
        report["refusal_state"] == "rate_limited",
        "original refusal state was lost"
    );
    assert!(
        report["token_file"] == target.to_str().unwrap(),
        "JSON lost token path"
    );
    let combined = [output.stdout, output.stderr].concat();
    let diagnostic = String::from_utf8_lossy(&combined);
    assert!(
        report["error"]
            .as_str()
            .unwrap_or_default()
            .contains(target.to_str().unwrap()),
        "cleanup error lost token path"
    );
    assert!(
        diagnostic.contains("remove"),
        "cleanup error has no recovery step"
    );
    assert!(
        !diagnostic.contains(&token),
        "cleanup error exposed the token"
    );
    assert!(
        !diagnostic.contains("abcd-efgh-jkmn"),
        "cleanup error exposed the code"
    );
    assert!(!diagnostic.contains("deferred"));
    assert_owner_only(&target);
}

/// Every file below `~/.pseudolife-mcp` but those that belong to the folder
/// of a bank's address: the address itself and the folder's lock.
fn token_files(home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![home.join(".pseudolife-mcp")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap();
            if path.is_dir() {
                folders.push(path);
            } else if !["pseudolife-bank-address", ".pseudolife-setup.lock"].contains(&name) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

fn assert_owner_only(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    // The shim's own reader refuses a file that is not owner-only.
    let provider =
        pseudolife_stdio::credentials::CredentialProvider::new(None, Some(path.to_path_buf()))
            .unwrap();
    assert!(provider.snapshot().is_ok());
}

#[test]
fn pair_mints_an_owner_only_token_and_sends_only_its_hash() {
    let home = Home::new("pair-success");
    let fixture = daemon(r#"{"status": "ok", "auth": true}"#, vec!["pair"]);
    let mut pair = command(&home.0, "pair");
    pair.args([fixture.url.as_str(), "abcd-efgh-jkmn"]);
    let output = run(pair, b"");
    let address = pseudolife_stdio::bank_address::Address::parse(&fixture.url).unwrap();
    let file = home
        .0
        .join(".pseudolife-mcp")
        .join("banks")
        .join(address.key())
        .join("laptop.token");
    assert_eq!(
        std::fs::read_to_string(file.with_file_name("pseudolife-bank-address")).ok(),
        Some(format!("{address}\n")),
        "the folder names its bank"
    );
    assert_output(
        &output,
        0,
        &format!(
            "paired: laptop (tier writer) on {}\ntoken file: {}\n",
            fixture.url,
            file.display()
        ),
        "",
    );
    assert_eq!(token_files(&home.0), vec![file.clone()]);
    let token = std::fs::read_to_string(&file).unwrap();
    assert_eq!(token.len(), 43);
    assert_owner_only(&file);
    let seen = fixture.seen.lock().unwrap().clone();
    let hash: String = Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        seen.iter()
            .map(|(m, p, b)| (m.as_str(), p.as_str(), b.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("GET", "/health", ""),
            (
                "POST",
                "/api/pair",
                format!("{{\"code\": \"ABCDEFGHJKMN\", \"token_sha256\": \"{hash}\"}}").as_str()
            ),
            ("GET", "/api/episodes?limit=1", ""),
        ]
    );
}

#[test]
fn pair_refusals_remove_the_file_and_unknown_outcomes_keep_it() {
    let home = Home::new("pair-refused");
    let fixture = daemon(r#"{"status": "ok", "auth": true}"#, vec!["429"]);
    let mut pair = command(&home.0, "pair");
    pair.args([fixture.url.as_str(), "--read-code", "--json"]);
    let output = run(pair, b"abcd-efgh-jkmn\n");
    assert_output(
        &output,
        4,
        &format!(
            "{{\n  \"url\": \"{}\",\n  \"state\": \"rate_limited\",\n  \"principal\": null,\n  \"tier\": null,\n  \"bank\": null,\n  \"token_file\": null,\n  \"warnings\": [],\n  \"error\": \"pairing is rate-limited on the daemon, try again in a minute\",\n  \"exit\": 4\n}}\n",
            fixture.url
        ),
        "",
    );
    assert!(token_files(&home.0).is_empty());

    let fixture = daemon(r#"{"status": "ok", "auth": true}"#, vec!["drop", "400"]);
    let mut pair = command(&home.0, "pair");
    pair.args([fixture.url.as_str(), "abcd-efgh-jkmn"]);
    let output = run(pair, b"");
    let kept = token_files(&home.0);
    assert_eq!(kept.len(), 1);
    let name = kept[0].file_name().unwrap().to_str().unwrap().to_owned();
    assert!(name.starts_with("pairing-") && name.ends_with(".token") && name.len() == 22);
    let path = kept[0].display().to_string();
    assert_output(
        &output,
        5,
        "",
        &format!(
            "pair: the daemon then answered HTTP 400, after an attempt whose answer was lost. {path} is kept: the code may already be spent, and this file is the only copy of a token the daemon may now accept. Re-run `pseudolife-mcp connect <url> --token-file {path}` once the daemon answers; delete the file only if the operator re-invites this machine\n"
        ),
    );
    assert_owner_only(&kept[0]);
}

#[test]
fn pair_refusals_before_any_change_match_the_oracle() {
    let home = Home::new("pair-usage");
    let fixture = daemon(r#"{"status": "ok", "auth": "yes"}"#, vec![]);
    let cases: Vec<(Vec<String>, &[u8], i32, String)> = vec![
        (
            vec!["ftp://user:pw@Host:21/x".into(), "c".into()],
            b"",
            2,
            "pair: the daemon URL given (ftp://host:21) is not an http(s) origin: give one such as http://100.64.0.2:8765, with no path, query, fragment or credentials\n".into(),
        ),
        (
            vec![fixture.url.clone()],
            b"",
            2,
            "pair: no pairing code: give it as an argument, or pass --read-code and write it on stdin\n".into(),
        ),
        (
            vec![fixture.url.clone(), "--read-code".into()],
            b" \n",
            2,
            "pair: --read-code read no code on stdin\n".into(),
        ),
        (
            vec![fixture.url.clone(), "ABCD-EFGH-JKMU".into()],
            b"",
            2,
            "pair: that is not a pairing code: it has 12 letters and digits, shown as XXXX-XXXX-XXXX\n".into(),
        ),
        (
            vec![fixture.url.clone(), "abcd-efgh-jkmn".into()],
            b"",
            4,
            format!("pair: the daemon at {} does not report authentication (auth: <invalid auth value>); pairing needs a daemon with a bearer token. Nothing was changed\n", fixture.url),
        ),
    ];
    for (argv, stdin, code, stderr) in cases {
        let mut pair = command(&home.0, "pair");
        pair.args(&argv);
        assert_output(&run(pair, stdin), code, "", &stderr);
    }
    assert!(token_files(&home.0).is_empty());
}

#[test]
fn pair_answers_health_values_only_python_holds() {
    let home = Home::new("pair-wtf");
    // A lone surrogate, as json.dumps writes it back.
    let fixture = daemon(r#"{"status": "ok", "auth": ["\ud800", 1e400]}"#, vec![]);
    let mut pair = command(&home.0, "pair");
    pair.args([fixture.url.as_str(), "abcd-efgh-jkmn"]);
    assert_output(
        &run(pair, b""),
        4,
        "",
        &format!(
            "pair: the daemon at {} does not report authentication (auth: <invalid auth value>); pairing needs a daemon with a bearer token. Nothing was changed\n",
            fixture.url
        ),
    );
    // An integer past 4300 digits is int()'s ValueError: not JSON.
    let body: &'static str = Box::leak(
        format!(
            "{{\"status\": \"ok\", \"auth\": true, \"x\": 1{}}}",
            "0".repeat(4300)
        )
        .into_boxed_str(),
    );
    let fixture = daemon(body, vec![]);
    let mut pair = command(&home.0, "pair");
    pair.args([fixture.url.as_str(), "abcd-efgh-jkmn"]);
    assert_output(
        &run(pair, b""),
        4,
        "",
        &format!(
            "pair: the daemon at {} did not answer /health with status ok; nothing was changed\n",
            fixture.url
        ),
    );
    assert!(token_files(&home.0).is_empty());
}

#[test]
fn invalid_pair_arguments_leave_local_state_unchanged() {
    let home = Home::new("pair-invalid");
    for argv in [
        vec![],
        vec!["--unknown"],
        vec!["http://example.com", "--token-file"],
    ] {
        let mut cmd = command(&home.0, "pair");
        cmd.args(argv);
        let result = run(cmd, b"");
        assert!(result.status.code() == Some(2));
        assert!(!String::from_utf8_lossy(&result.stderr).contains("deferred"));
    }
    assert!(home.entries().is_empty());
}
