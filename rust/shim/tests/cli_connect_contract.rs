#![forbid(unsafe_code)]
//! `pseudolife-mcp connect` without Python or PostgreSQL: native arguments, refusals before any connection, and file-only plans against a
//! stand-in `/health`. Expected bytes are the Python oracle's
//! (`connect_cli.py`), captured by the CLI-CONNECT harness row; the
//! differential row proves verification, writes and rollback.
mod common;
use common::cli::{cleared_command, native_text};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const DEAD: &str = "http://127.0.0.1:9";

// Each case is independent so the baseline records every removed fallback.
macro_rules! native_arguments {
    ($($name:ident: $args:expr => $code:expr, $message:expr;)*) => {$ (
        #[test]
        fn $name() {
            let home = Home::new();
            let before = home.tree();
            let output = home.run(DEAD, $args);
            assert_eq!(output.status.code(), Some($code), "{output:?}");
            let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            assert!(text.contains($message), "{text}");
            assert!(!text.contains("is deferred"));
            assert_eq!(home.tree(), before);
        }
    )*};
}

native_arguments! {
    native_help: &["--help"] => 0, "Usage: pseudolife-mcp connect";
    native_short_help: &["-h"] => 0, "Usage: pseudolife-mcp connect";
    native_option_before_url: &["--dry-run", DEAD] => 4, "/health";
    native_equals_option: &[DEAD, "--token-file=t", "--dry-run"] => 4, "/health";
    native_repeated_flag: &[DEAD, "--yes", "--yes", "--dry-run"] => 4, "/health";
    native_separator: &["--dry-run", "--", DEAD] => 4, "/health";
    native_missing_url: &[] => 2, "URL is required";
    native_missing_value: &[DEAD, "--code"] => 2, "--code needs a value";
    native_option_as_value: &[DEAD, "--code", "--yes"] => 2, "--code needs a value";
    native_unknown_option: &[DEAD, "--tok", "t"] => 2, "unknown option";
    native_extra_url: &[DEAD, "extra"] => 2, "one daemon URL";
    native_empty_value: &[DEAD, "--client", ""] => 2, "--client needs a value";
    native_empty_url: &["", DEAD] => 2, "daemon URL must not be empty";
    native_duplicate_value: &[DEAD, "--client", "gemini", "--client", "codex"] => 2, "--client was given more than once";
    native_invalid_ipvfuture: &["http://[v1.x]:9", "--dry-run"] => 2, "daemon URL";
    native_invalid_ipv6: &["http://[nonsense]:9", "--dry-run"] => 2, "daemon URL";
    native_invalid_zone: &["http://[fe80::1%25eth0]:9", "--dry-run"] => 2, "daemon URL";
    native_url_control: &["http://127.0.0.1:9\n", "--dry-run"] => 2, "daemon URL";
    native_dash_value: &[DEAD, "--token-file", "-t", "--dry-run"] => 4, "/health";
    native_flag_with_value: &[DEAD, "--yes=false"] => 2, "--yes takes no value";
}

#[test]
fn native_trailing_path_separator_selects_the_same_registration() {
    let home = Home::new();
    let health = Health::start();
    home.write(".claude.json", &claude_registration(&home, DEAD));
    let before = home.tree();
    let normal = home.run(
        &health.url,
        &[
            &health.url,
            "--client",
            "claude-code",
            "--token-file",
            "given.token",
            "--dry-run",
            "--json",
        ],
    );
    let changed = home
        .command(&health.url)
        .env("CLAUDE_CONFIG_DIR", format!("{}/", home.0.display()))
        .args([
            "connect",
            &health.url,
            "--client",
            "claude-code",
            "--token-file",
            "given.token",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(changed.status.code(), normal.status.code(), "{changed:?}");
    // CLAUDE_CONFIG_DIR also selects settings.json in this directory.
    let report: serde_json::Value = serde_json::from_slice(&changed.stdout).unwrap();
    assert_eq!(report["rows"][0]["state"], "change");
    assert_eq!(report["rows"][0]["file"], home.show(".claude.json"));
    assert_eq!(home.tree(), before);
}

#[test]
fn native_unsupported_saved_url_is_redacted_in_the_plan() {
    let home = Home::new();
    let health = Health::start();
    claude_registration(&home, "http://fixture-user:fixture-secret@[v1.x]:9");
    let before = home.tree();
    let output = home.run(
        &health.url,
        &[
            &health.url,
            "--client",
            "claude-code",
            "--token-file",
            "given.token",
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("<unreadable URL>"), "{text}");
    assert!(!text.contains("fixture-secret") && !text.contains("fixture-user"));
    assert_eq!(home.tree(), before);
}

#[test]
fn native_unsupported_process_url_is_a_manual_row() {
    let home = Home::new();
    let health = Health::start();
    let output = home.run(
        "http://[v1.x]:9",
        &[&health.url, "--client", "gemini", "--dry-run", "--json"],
    );
    assert_eq!(output.status.code(), Some(3));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = report["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["client"] == "environment")
        .unwrap();
    assert_eq!(row["state"], "manual");
    assert!(row["detail"].as_str().unwrap().contains("<unreadable URL>"));
}

#[test]
fn native_parent_components_name_the_directory_setting() {
    let home = Home::new();
    let output = home
        .command(DEAD)
        .env("CLAUDE_CONFIG_DIR", home.0.join("cwd/.."))
        .args(["connect", DEAD, "--client", "claude-code", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("CLAUDE_CONFIG_DIR") && text.contains("parent-directory"),
        "{text}"
    );
    assert_eq!(
        home.run(DEAD, &[DEAD, "--client", "claude-code", "--dry-run"])
            .status
            .code(),
        Some(4)
    );
}

macro_rules! refused_environment {
    ($($name:ident: $key:expr;)*) => {$ (
        #[test]
        fn $name() {
            let home = Home::new();
            let before = home.tree();
            let output = home.command(DEAD).env($key, "relative-directory")
                .args(["connect", DEAD, "--dry-run"]).output().unwrap();
            assert_eq!(output.status.code(), Some(2), "{output:?}");
            let text = String::from_utf8_lossy(&output.stderr);
            assert!(text.contains($key) && text.contains("absolute"), "{text}");
            assert_eq!(home.tree(), before);
            // The same setting with an absolute path is admitted.
            let output = home.command(DEAD).env($key, &home.0)
                .args(["connect", DEAD, "--dry-run"]).output().unwrap();
            assert_eq!(output.status.code(), Some(4), "{output:?}");
        }
    )*};
}
refused_environment! {
    native_relative_home: "USERPROFILE";
    native_relative_claude: "CLAUDE_CONFIG_DIR";
}

#[test]
fn native_relative_home_fallback_names_home() {
    let home = Home::new();
    for (value, code) in [("relative-directory", 2), (home.0.to_str().unwrap(), 4)] {
        let output = home
            .command(DEAD)
            .env_remove("USERPROFILE")
            .env("HOME", value)
            .args(["connect", DEAD, "--dry-run"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        if code == 2 {
            let text = String::from_utf8_lossy(&output.stderr);
            assert!(text.contains("HOME must be an absolute path"), "{text}");
        }
    }
}

fn check_layout_setting(key: &str) {
    let home = Home::new();
    let before = home.tree();
    for relative in [true, false] {
        let mut command = home.command(DEAD);
        command
            .env("PSEUDOLIFE_SHIM_RUNTIMES", home.0.join("runtimes"))
            .env(
                "PSEUDOLIFE_SHIM_LAUNCHER",
                home.0.join(if cfg!(windows) {
                    "pseudolife-mcp.exe"
                } else {
                    "pseudolife-mcp"
                }),
            );
        if relative {
            command.env(key, "relative-directory");
        }
        let output = command
            .args(["connect", DEAD, "--dry-run"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(if relative { 2 } else { 4 }),
            "{output:?}"
        );
        if relative {
            let text = String::from_utf8_lossy(&output.stderr);
            assert!(text.contains(key) && text.contains("absolute"), "{text}");
        }
        assert_eq!(home.tree(), before);
    }
}

#[test]
fn native_relative_layout_root() {
    check_layout_setting("PSEUDOLIFE_SHIM_RUNTIMES");
}

#[test]
fn native_relative_layout_launcher() {
    check_layout_setting("PSEUDOLIFE_SHIM_LAUNCHER");
}

#[cfg(unix)]
#[test]
fn native_relative_xdg_directories_use_defaults_and_report_once() {
    let home = Home::new();
    let health = Health::start();
    let before = home.tree();
    for key in ["XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
        for json in [false, true] {
            let mut command = home.command(DEAD);
            command
                .env(key, "relative-directory")
                .args(["connect", DEAD, "--dry-run"]);
            if json {
                command.arg("--json");
            }
            let output = command.output().unwrap();
            assert_eq!(output.status.code(), Some(4), "{output:?}");
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                text.matches(&format!("{key} is relative; ignored")).count(),
                1,
                "{text}"
            );
            assert!(text.contains("/health"), "{text}");
        }
        let output = home
            .command(DEAD)
            .env(key, &home.0)
            .args(["connect", DEAD, "--dry-run"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(4), "{output:?}");
        assert!(!String::from_utf8_lossy(&output.stderr).contains("ignored"));
        let normal = home
            .command(&health.url)
            .env_remove(key)
            .args(["connect", &health.url, "--dry-run", "--json"])
            .output()
            .unwrap();
        let relative = home
            .command(&health.url)
            .env(key, "relative-directory")
            .args(["connect", &health.url, "--dry-run", "--json"])
            .output()
            .unwrap();
        assert_eq!(relative.status.code(), normal.status.code());
        let normal: serde_json::Value = serde_json::from_slice(&normal.stdout).unwrap();
        let relative: serde_json::Value = serde_json::from_slice(&relative.stdout).unwrap();
        assert_eq!(relative["rows"], normal["rows"]);
    }
    assert_eq!(home.tree(), before);
}

#[cfg(windows)]
#[test]
fn native_unc_settings_are_accepted_and_device_settings_are_named() {
    let home = Home::new();
    let before = home.tree();
    for key in ["APPDATA", "LOCALAPPDATA", "USERPROFILE"] {
        // A missing local share needs no network-share fixture or write.
        for path in [
            r"\\127.0.0.1\w38-missing-share\client",
            r"\\?\UNC\127.0.0.1\w38-missing-share\client",
        ] {
            let output = home
                .command(DEAD)
                .env(key, path)
                .args(["connect", DEAD, "--dry-run"])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(4), "{key}: {output:?}");
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("/health"),
                "{output:?}"
            );
        }
        let output = home
            .command(DEAD)
            .env(key, r"\\.\C:\client")
            .args(["connect", DEAD, "--dry-run"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(text.contains(key) && text.contains("device"), "{text}");
    }
    assert_eq!(home.tree(), before);
}

#[test]
fn native_unknown_options_name_only_the_option_and_suggest_the_spelling() {
    let home = Home::new();
    for (option, hint) in [
        ("--token", "--token-file"),
        ("--tok", "--token-file"),
        ("--dry", "--dry-run"),
        ("--mystery", "--help"),
    ] {
        let output = home.run(DEAD, &[DEAD, &format!("{option}=fixture-secret")]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(
            text.contains("unknown option") && text.contains(hint),
            "{text}"
        );
        assert!(!text.contains("fixture-secret"), "{text}");
    }
    for json in [false, true] {
        let mut args = vec![DEAD, "--fixture-secret"];
        if json {
            args.push("--json");
        }
        let output = home.run(DEAD, &args);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!text.contains("fixture-secret"), "{text}");
        assert!(
            text.contains("unknown option") && text.contains("--help"),
            "{text}"
        );
    }
}
#[cfg(windows)]
refused_environment! {
    native_relative_appdata: "APPDATA";
    native_relative_localappdata: "LOCALAPPDATA";
}

fn check_json_limit(case: usize) {
    let (text, cause, good) = &[
        (
            r#"{"x":"\ud800"}"#.to_owned(),
            "surrogate",
            r#"{"x":"\ud83d\ude00"}"#.to_owned(),
        ),
        (
            format!("{{\"x\":{}{}}}", "[".repeat(100), "]".repeat(100)),
            "100",
            format!("{{\"x\":{}{}}}", "[".repeat(99), "]".repeat(99)),
        ),
        (
            format!("{{\"x\":{}}}", "1".repeat(4301)),
            "4300",
            format!("{{\"x\":{}}}", "1".repeat(4300)),
        ),
    ][case];
    let home = Home::new();
    home.write(".claude.json", text);
    let before = home.tree();
    let output = home.run(DEAD, &[DEAD, "--client", "claude-code", "--dry-run"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains(".claude.json") && message.contains(*cause),
        "{message}"
    );
    assert_eq!(home.tree(), before);
    home.write(".claude.json", good);
    assert_eq!(
        home.run(DEAD, &[DEAD, "--client", "claude-code", "--dry-run"])
            .status
            .code(),
        Some(4)
    );
}

#[test]
fn native_json_surrogate() {
    check_json_limit(0);
}
#[test]
fn native_json_depth() {
    check_json_limit(1);
}
#[test]
fn native_json_integer_limit() {
    check_json_limit(2);
}

#[test]
fn native_del_token_is_refused_without_disclosure_or_writes() {
    let home = Home::new();
    let registration = claude_registration(&home, DEAD);
    let mut data: serde_json::Value = serde_json::from_str(&registration).unwrap();
    let env = &mut data["mcpServers"]["pseudolife-memory"]["env"];
    env.as_object_mut()
        .unwrap()
        .remove("PSEUDOLIFE_MCP_TOKEN_FILE");
    env["PSEUDOLIFE_MCP_TOKEN"] = serde_json::json!("fixture-secret\u{7f}");
    home.write(".claude.json", &data.to_string());
    let before = home.tree();
    let output = home.run(DEAD, &[DEAD, "--client", "claude-code", "--yes"]);
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("PSEUDOLIFE_MCP_TOKEN") && text.contains("DEL"),
        "{text}"
    );
    assert!(!text.contains("fixture-secret"));
    assert_eq!(home.tree(), before);
    data["mcpServers"]["pseudolife-memory"]["env"]["PSEUDOLIFE_MCP_TOKEN"] =
        serde_json::json!("fixture-secret~");
    home.write(".claude.json", &data.to_string());
    assert_eq!(
        home.run(DEAD, &[DEAD, "--client", "claude-code", "--yes"])
            .status
            .code(),
        Some(4)
    );
}

fn non_unicode_value() -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![b'x', 0xff])
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[120, 0xd800])
    }
}

#[test]
fn native_non_unicode_arguments_are_named_without_echoing_them() {
    let home = Home::new();
    let output = home
        .command(DEAD)
        .args(["connect", DEAD])
        .arg(non_unicode_value())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("argument"));
    assert_eq!(
        home.run(DEAD, &[DEAD, "--client", "gemini", "--dry-run"])
            .status
            .code(),
        Some(4)
    );
}

#[test]
fn native_non_unicode_environment_is_named_without_echoing_it() {
    let home = Home::new();
    let output = home
        .command(DEAD)
        .env("CLAUDE_CONFIG_DIR", non_unicode_value())
        .args(["connect", DEAD, "--client", "claude-code", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("CLAUDE_CONFIG_DIR"));
    let output = home
        .command(DEAD)
        .env("CLAUDE_CONFIG_DIR", home.0.join("é"))
        .args(["connect", DEAD, "--client", "claude-code", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
}

#[test]
fn native_health_json_limit_has_a_remedy() {
    let home = Home::new();
    let health = Health::response("200 OK", r#"{"status":"ok","x":"\ud800"}"#, "");
    let output = home.run(
        &health.url,
        &[&health.url, "--client", "gemini", "--dry-run"],
    );
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("/health") && text.contains("surrogate"),
        "{text}"
    );
}

#[test]
fn native_unsupported_health_redirect_has_a_remedy() {
    let home = Home::new();
    let health = Health::response("302 Found", "", "Location: ftp://127.0.0.1:9/health\r\n");
    let before = home.tree();
    let output = home.run(
        &health.url,
        &[&health.url, "--client", "gemini", "--dry-run"],
    );
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("redirect") && text.contains("http"), "{text}");
    assert_eq!(home.tree(), before);
}

#[test]
fn native_missing_home_has_a_remedy() {
    let home = Home::new();
    let output = home
        .command(DEAD)
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .args(["connect", DEAD, "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("HOME") && text.contains("set"), "{text}");
}

#[cfg(unix)]
#[test]
fn native_non_unicode_working_directory_has_a_remedy() {
    let home = Home::new();
    let cwd = home.0.join(non_unicode_value());
    std::fs::create_dir(&cwd).unwrap();
    let output = home
        .command(DEAD)
        .current_dir(&cwd)
        .args(["connect", DEAD, "--client", "claude-code", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("current directory"));
    assert_eq!(
        home.run(DEAD, &[DEAD, "--client", "claude-code", "--dry-run"])
            .status
            .code(),
        Some(4)
    );
}

#[cfg(unix)]
#[test]
fn native_non_unicode_token_path_has_a_remedy() {
    let home = Home::new();
    let cwd = home.0.join(non_unicode_value());
    std::fs::create_dir(&cwd).unwrap();
    let output = home
        .command(DEAD)
        .current_dir(&cwd)
        .args([
            "connect",
            DEAD,
            "--token-file",
            "relative.token",
            "--client",
            "gemini",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--token-file"));
    assert_eq!(
        home.run(
            DEAD,
            &[
                DEAD,
                "--token-file",
                "relative.token",
                "--client",
                "gemini",
                "--dry-run"
            ]
        )
        .status
        .code(),
        Some(4)
    );
}

#[cfg(unix)]
#[test]
fn native_del_in_token_file_names_the_setting() {
    let home = Home::new();
    let path = claude_with_a_token(&home, DEAD, "fixture-secret");
    std::fs::write(&path, "fixture-secret\u{7f}").unwrap();
    let before = home.tree();
    let output = home.run(DEAD, &[DEAD, "--client", "claude-code", "--yes"]);
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("PSEUDOLIFE_MCP_TOKEN_FILE") && text.contains("DEL"),
        "{text}"
    );
    assert!(!text.contains("fixture-secret"));
    assert_eq!(home.tree(), before);
    let output = home.run(
        DEAD,
        &[
            DEAD,
            "--client",
            "claude-code",
            "--token-file",
            path.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("--token-file") && text.contains("DEL"),
        "{text}"
    );
    assert!(!text.contains("fixture-secret"));
    assert_eq!(home.tree(), before);
    std::fs::write(path, "fixture-secret~").unwrap();
    assert_eq!(
        home.run(DEAD, &[DEAD, "--client", "claude-code", "--yes"])
            .status
            .code(),
        Some(4)
    );
}

#[cfg(windows)]
#[test]
fn native_non_unicode_package_names_only_block_claude_packages() {
    let home = Home::new();
    let packages = home.0.join("AppData/Local/Packages");
    std::fs::create_dir_all(packages.join(non_unicode_value())).unwrap();
    let output = home.run(DEAD, &[DEAD, "--client", "claude-desktop", "--dry-run"]);
    assert_eq!(output.status.code(), Some(4));
    let mut name = std::ffi::OsString::from("Claude_");
    name.push(non_unicode_value());
    std::fs::create_dir(packages.join(name)).unwrap();
    let output = home.run(DEAD, &[DEAD, "--client", "claude-desktop", "--dry-run"]);
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains("LOCALAPPDATA/Packages") && text.contains("Unicode"),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn native_inaccessible_config_names_the_path_and_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let directory = home.0.join("locked");
    std::fs::create_dir(&directory).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o000)).unwrap();
    let output = home
        .command(DEAD)
        .env("CLAUDE_CONFIG_DIR", &directory)
        .args(["connect", DEAD, "--client", "claude-code", "--dry-run"])
        .output()
        .unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(
        text.contains(".claude.json") && text.contains("permission"),
        "{text}"
    );
    let output = home
        .command(DEAD)
        .env("CLAUDE_CONFIG_DIR", &directory)
        .args(["connect", DEAD, "--client", "claude-code", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
}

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
        let path = std::env::temp_dir().join(format!("connect-contract-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(path.join("cwd")).unwrap();
        Self(path)
    }
    fn command(&self, ambient_url: &str) -> Command {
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
            .env("PSEUDOLIFE_MCP_DAEMON_URL", ambient_url)
            .stdin(Stdio::piped());
        command
    }
    fn run(&self, ambient_url: &str, args: &[&str]) -> Output {
        self.command(ambient_url)
            .arg("connect")
            .args(args)
            .output()
            .unwrap()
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
    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }
    fn show(&self, relative: &str) -> String {
        self.0.join(relative).to_str().unwrap().to_owned()
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `/health` answering `{"status": "ok", ...}`; every request is recorded.
struct Health {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}
impl Health {
    fn start() -> Self {
        Self::response(
            "200 OK",
            r#"{"status": "ok", "auth": true, "version": "0.0.0-fixture"}"#,
            "",
        )
    }
    fn response(status: &str, body: &str, headers: &str) -> Self {
        let response = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, stopped) = (requests.clone(), stop.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) <= 2 {
                        break;
                    }
                }
                let target = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                seen.lock().unwrap().push(target.clone());
                let response = if target == "/health" {
                    response.as_str()
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                };
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Self {
            url,
            requests,
            stop,
        }
    }
    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}
impl Drop for Health {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(self.url.trim_start_matches("http://"));
    }
}

fn refused(output: &Output, code: i32, stderr: &str) {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&native_text(stderr))
    );
}

fn absent_rows(url: &str) -> String {
    format!(
        "  absent   claude-code registration\n             no registration; connect never creates one. To register: claude mcp add --scope user pseudolife-memory -e PSEUDOLIFE_WRITER_ID=claude-code -e PSEUDOLIFE_MCP_TOKEN_FILE=<token file> -e PSEUDOLIFE_MCP_DAEMON_URL={url} \"--\" <shim path>\n  absent   codex registration\n             no registration; connect never creates one. To register: codex mcp add pseudolife-memory --env PSEUDOLIFE_WRITER_ID=codex --env PSEUDOLIFE_MCP_TOKEN_FILE=<token file> --env PSEUDOLIFE_MCP_DAEMON_URL={url} \"--\" <shim path>\n  absent   claude-desktop registration\n             no registration; connect never creates one. To register: rerun the native installer for Claude Desktop: PSEUDOLIFE_SHIM_ENGINE=native ops/install.sh --client claude-desktop --daemon-url {url} (Windows: $env:PSEUDOLIFE_SHIM_ENGINE='native'; ops\\install.ps1 -Client claude-desktop -DaemonUrl {url})\n  absent   gemini registration\n             no registration; connect never creates one. To register: gemini mcp add -s user -e PSEUDOLIFE_WRITER_ID=gemini -e PSEUDOLIFE_MCP_TOKEN_FILE=<token file> -e PSEUDOLIFE_MCP_DAEMON_URL={url} pseudolife-memory <shim path>\n"
    )
}

#[test]
fn ordinary_argument_shapes_have_native_answers_without_effect() {
    let home = Home::new();
    home.write(".claude.json", "{\"mcpServers\": {}}\n");
    let before = home.tree();
    for shape in [
        &[][..],
        &["--dry-run", DEAD],
        &[DEAD, "--code"],
        &[DEAD, "--help"],
        &[DEAD, "-h"],
        &[DEAD, "--yes", "--yes"],
        &[DEAD, "--token-file=t"],
        &[DEAD, "--token-file", "-t"],
        &[DEAD, "--tok", "t"],
        &[DEAD, "--client"],
        &[DEAD, "--", "--yes"],
        &[DEAD, "extra"],
        &["http://[v1.x]:9", "--dry-run"],
    ] {
        let output = home.run(DEAD, shape);
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains("is deferred"),
            "{output:?}"
        );
    }
    assert_eq!(home.tree(), before);
}

#[test]
fn usage_refusals_match_the_oracle() {
    let home = Home::new();
    refused(
        &home.run(DEAD, &["http://127.0.0.1:8765/mcp", "--dry-run"]),
        2,
        "connect: the daemon URL given (http://127.0.0.1:8765) is not an http(s) origin: give one such as http://100.64.0.2:8765, with no path, query, fragment or credentials\n",
    );
    refused(
        &home.run(DEAD, &["100.64.0.2:8765"]),
        2,
        "connect: the daemon URL given (<unreadable URL>) is not an http(s) origin: give one such as http://100.64.0.2:8765, with no path, query, fragment or credentials\n",
    );
    refused(
        &home.run(DEAD, &["ftp://Host.Example:21"]),
        2,
        "connect: the daemon URL given (ftp://host.example:21) is not an http(s) origin: give one such as http://100.64.0.2:8765, with no path, query, fragment or credentials\n",
    );
    refused(
        &home.run(DEAD, &[DEAD, "--client", "claude-code,cursor"]),
        2,
        "connect: --client takes claude-code, codex, claude-desktop, gemini, antigravity or all (got 'claude-code,cursor')\n",
    );
    refused(
        &home.run(DEAD, &[DEAD, "--read-token", "--yes"]),
        2,
        "connect: --read-token creates the file --token-file names; pass both\n",
    );
    home.write(".pseudolife-mcp/claude-code.token", "x");
    let token = home.0.join(".pseudolife-mcp").join("claude-code.token");
    refused(
        &home.run(
            DEAD,
            &[
                DEAD,
                "--token-file",
                "~/.pseudolife-mcp/claude-code.token",
                "--read-token",
                "--yes",
            ],
        ),
        2,
        &format!(
            "connect: {} already exists; --read-token creates a token file but never replaces one\n",
            token.display()
        ),
    );
    let output = home.run(DEAD, &["http://user:pw@h:1/x", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&native_text(
            "{\n  \"url\": null,\n  \"remote\": null,\n  \"dry_run\": false,\n  \"daemon\": null,\n  \"rows\": [],\n  \"verification\": [],\n  \"warnings\": [],\n  \"notes\": [],\n  \"restart\": null,\n  \"rollback\": [],\n  \"error\": \"the daemon URL given (http://h:1) is not an http(s) origin: give one such as http://100.64.0.2:8765, with no path, query, fragment or credentials\",\n  \"exit\": 2\n}\n"
        ))
    );
}

#[test]
fn an_unreachable_daemon_is_refused_with_nothing_changed() {
    let home = Home::new();
    let before = home.tree();
    refused(
        &home.run(DEAD, &[DEAD, "--dry-run"]),
        4,
        "connect: the daemon at http://127.0.0.1:9 did not answer /health with status ok; nothing was changed\n",
    );
    assert_eq!(home.tree(), before);
}

#[test]
fn a_codex_registration_without_codex_on_path_is_a_manual_row() {
    // Codex's config.toml is written only through Codex's own app-server;
    // with no Codex to run, its registration is a manual row naming why.
    let home = Home::new();
    home.write(
        ".codex/config.toml",
        "[mcp_servers.pseudolife-memory]\ncommand = \"x\"\n",
    );
    let health = Health::start();
    let before = home.tree();
    let output = home.run(&health.url, &[&health.url, "--client", "codex", "--yes"]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    assert!(
        stdout.contains("  manual   codex registration: ")
            && stdout.contains("Codex CLI is unavailable"),
        "{stdout}"
    );
    assert_eq!(health.requests(), ["/health"]);
    assert_eq!(home.tree(), before);
}

#[test]
fn another_clients_unreadable_config_does_not_hide_the_codex_registration() {
    let home = Home::new();
    home.write(".claude.json", "{ not json");
    home.write(
        ".codex/config.toml",
        "[mcp_servers.pseudolife-memory]\ncommand = \"x\"\n",
    );
    let health = Health::start();
    let output = home.run(
        &health.url,
        &[&health.url, "--client", "codex", "--dry-run"],
    );
    let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    assert!(stdout.contains("Codex CLI is unavailable"), "{stdout}");
    assert!(!stdout.contains("a url server"), "{stdout}");
}

#[test]
fn no_registration_exits_3_with_the_register_commands() {
    let home = Home::new();
    let health = Health::start();
    let url = health.url.clone();
    let output = home.run(&url, &[&url, "--yes"]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&native_text(&format!(
            "connect: {url} (this machine; daemon 0.0.0-fixture, auth on)\n{}",
            absent_rows(&url)
        )))
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&native_text(
            "connect: no registration of the shim was found for claude-code, codex, claude-desktop, gemini; register a client first (the commands are above), or run the installer.\n"
        ))
    );
    assert_eq!(health.requests(), ["/health"]);
}

fn claude_registration(home: &Home, url: &str) -> String {
    let command = home.show("shim-bin");
    let text = format!(
        "{{\n  \"mcpServers\": {{\n    \"pseudolife-memory\": {{\n      \"command\": {},\n      \"env\": {{\n        \"PSEUDOLIFE_MCP_DAEMON_URL\": \"{url}\",\n        \"PSEUDOLIFE_MCP_TOKEN_FILE\": \"t.token\"\n      }}\n    }}\n  }}\n}}\n",
        serde_json::to_string(&command).unwrap()
    );
    home.write(".claude.json", &text);
    text
}

const MOVED: &str = "http://100.64.0.1:8765";

/// [`claude_registration`] with a token file of its own.
fn claude_with_a_token(home: &Home, url: &str, token: &str) -> PathBuf {
    let file = home.0.join(".pseudolife-mcp").join("claude-code.token");
    let saved = home
        .command(url)
        .args(["installer", "credentials", "write-token-file", "--path"])
        .arg(&file)
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().unwrap().write_all(token.as_bytes())?;
            child.wait()
        })
        .unwrap();
    assert!(saved.success());
    let shown = serde_json::to_string(file.to_str().unwrap()).unwrap();
    let text = claude_registration(home, url).replace("\"t.token\"", &shown);
    home.write(".claude.json", &text);
    file
}

#[test]
fn a_dry_run_plans_without_writing_or_sending_a_token() {
    let home = Home::new();
    let health = Health::start();
    let url = health.url.clone();
    let token = claude_with_a_token(&home, MOVED, "fixture-token");
    let before = home.tree();
    let output = home.run(
        &url,
        &[
            &url,
            "--client",
            "claude-code",
            "--dry-run",
            "--leaving",
            MOVED,
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let config = home.show(".claude.json");
    let settings = Path::new(&home.0)
        .join(".claude")
        .join("settings.json")
        .to_str()
        .unwrap()
        .to_owned();
    let command = home.show("shim-bin");
    let stored = home
        .0
        .join(".pseudolife-mcp")
        .join("banks")
        .join(
            pseudolife_stdio::bank_address::Address::parse(&url)
                .unwrap()
                .key(),
        )
        .join("claude-code.token");
    let (token, stored) = (token.display(), stored.display());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&native_text(&format!(
            "connect: {url} (this machine; daemon 0.0.0-fixture, auth on)\n  change   claude-code registration: {config} [pseudolife-memory]\n             PSEUDOLIFE_MCP_DAEMON_URL: {MOVED} -> {url}\n             PSEUDOLIFE_MCP_TOKEN_FILE: {token} -> {stored}\n             note: runs {command}, not the shim launcher; connect leaves the command alone (`pseudolife-mcp update --clients-only` moves it)\n  change   claude-code settings: {settings} [env]\n             PSEUDOLIFE_MCP_DAEMON_URL: (unset) -> {url}\n             PSEUDOLIFE_MCP_TOKEN_FILE: (unset) -> {stored}\n  claude-code goes to {url} with its login from {MOVED}\ndry run: nothing was written and no token was sent; the credentials are verified only on a real run\n"
        )))
    );
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(health.requests(), ["/health"]);
    assert_eq!(home.tree(), before);
}

#[test]
fn a_current_registration_has_nothing_to_write() {
    let home = Home::new();
    let health = Health::start();
    let url = health.url.clone();
    let token = claude_with_a_token(&home, &url, "fixture-token");
    let token = serde_json::to_string(token.to_str().unwrap()).unwrap();
    home.write(
        ".claude/settings.json",
        &format!(
            "{{\"env\": {{\"PSEUDOLIFE_MCP_TOKEN_FILE\": {token}, \"PSEUDOLIFE_MCP_DAEMON_URL\": \"{url}\"}}}}"
        ),
    );
    let before = home.tree();
    let output = home.run(&url, &[&url, "--client", "claude-code", "--yes"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.ends_with(
            &String::from_utf8(native_text(&format!(
                "every place already names {url}; nothing to write\n"
            )))
            .unwrap()
        ),
        "{text}"
    );
    assert!(text.contains("  current  claude-code registration: "));
    // The login that both places name is checked once.
    assert_eq!(health.requests(), ["/health", "/api/episodes?limit=1"]);
    assert_eq!(home.tree(), before);
}

#[test]
fn unsupported_json_refuses_but_a_trailing_directory_separator_is_native() {
    let health = Health::start();
    let url = health.url.clone();
    // A lone surrogate: a Python str that no Rust String holds.
    let home = Home::new();
    home.write(".claude.json", "{\"mcpServers\": {}, \"x\": \"\\ud800\"}\n");
    let before = home.tree();
    assert_eq!(
        home.run(&url, &[&url, "--client", "claude-code", "--dry-run"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(home.tree(), before);
    // A config directory pathlib would print differently.
    let home = Home::new();
    let before = home.tree();
    let mut command = home.command(&url);
    command
        .env("CLAUDE_CONFIG_DIR", format!("{}/claude/", home.0.display()))
        .args(["connect", &url, "--client", "claude-code", "--dry-run"]);
    assert_eq!(command.output().unwrap().status.code(), Some(3));
    assert_eq!(home.tree(), before);
    // The unsupported JSON was refused before the request; the ordinary path reached health.
    assert_eq!(health.requests(), ["/health"]);
}

#[test]
fn a_nan_config_is_read_as_python_reads_it() {
    let health = Health::start();
    let url = health.url.clone();
    let home = Home::new();
    home.write(".claude.json", "{\"mcpServers\": {}, \"x\": NaN}\n");
    let output = home.run(&url, &[&url, "--client", "claude-code", "--dry-run"]);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&native_text(
            "connect: no registration of the shim was found for claude-code; register a client first (the commands are above), or run the installer.\n"
        ))
    );
}

#[test]
fn a_header_urllib_cannot_send_is_refused_without_a_request() {
    // http.client refuses a header value ending in LF, so the oracle's
    // credential check returns False before anything is sent.
    let health = Health::start();
    let url = health.url.clone();
    let home = Home::new();
    home.write(
        ".gemini/settings.json",
        &format!("{{\"mcpServers\": {{\"pseudolife-memory\": {{\"command\": \"x\", \"env\": {{\"PSEUDOLIFE_MCP_DAEMON_URL\": \"{MOVED}\", \"PSEUDOLIFE_MCP_TOKEN\": \"abc\\n\"}}}}}}}}"),
    );
    let settings = home.0.join(".gemini").join("settings.json");
    let before = home.tree();
    let output = home.run(
        &url,
        &[&url, "--client", "gemini", "--yes", "--leaving", MOVED],
    );
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&native_text(&format!(
            "connect: the daemon at {url} refused the literal PSEUDOLIFE_MCP_TOKEN of gemini registration ({}) (an authenticated request that follows no redirects did not succeed). Nothing was written. On the bank's computer run `pseudolife-mcp invite <name>`, then here: pseudolife-mcp connect {url} --read-code --client gemini --yes\n",
            settings.display()
        )))
    );
    assert_eq!(health.requests(), ["/health"]);
    assert_eq!(home.tree(), before);
}

#[test]
fn a_dry_run_never_reads_a_token_or_stdin() {
    // A given token file starting with a BOM fails only the real run's check.
    let health = Health::start();
    let url = health.url.clone();
    let home = Home::new();
    let token = claude_with_a_token(&home, MOVED, "fixture-token");
    std::fs::write(&token, "\u{feff}token-value").unwrap();
    let token = token.to_str().unwrap();
    let before = home.tree();
    let run = |how| {
        home.run(
            &url,
            &[&url, "--client", "claude-code", "--token-file", token, how],
        )
    };
    let output = run("--dry-run");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let output = run("--yes");
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("byte-order mark"), "{text}");
    assert_eq!(health.requests(), ["/health", "/health"]);
    assert_eq!(home.tree(), before);
}

#[test]
fn a_run_without_a_terminal_asks_nothing_and_changes_nothing() {
    // An agent's stdin is the null device. Windows calls it a terminal to
    // `isatty()`, and nobody can answer there either.
    let home = Home::new();
    let health = Health::start();
    let url = health.url.clone();
    claude_with_a_token(&home, MOVED, "fixture-token");
    let before = home.tree();
    let output = home
        .command(&url)
        .args(["connect", &url, "--leaving", MOVED])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert!(!stderr.contains("[y/N]"), "{stderr}");
    assert!(
        stderr.ends_with(
            "connect: this run is not interactive: re-run with --yes to apply the plan above (nothing was changed)\n"
        ),
        "{stderr}"
    );
    assert_eq!(health.requests(), ["/health"]);
    assert_eq!(home.tree(), before);
}

/// The handshake cache the shim child writes during connect's verification:
/// `shim._store_handshake_cache` bytes (`json.dumps({"url": url, **cached})`),
/// captured from the oracle for this exact sequence of stores.
#[test]
fn the_handshake_cache_is_written_as_the_oracle_writes_it() {
    let home = Home::new();
    let cache = pseudolife_stdio::cache::HandshakeCache::new("http://127.0.0.1:8765", &home.0);
    cache.remember_tools(vec![serde_json::json!({
        "name": "t\u{e9}",
        "inputSchema": {"type": "object", "properties": {}},
        "annotations": {"readOnlyHint": true}
    })]);
    let tools = r#""tools": [{"name": "t\u00e9", "inputSchema": {"type": "object", "properties": {}}, "annotations": {"readOnlyHint": true}}]"#;
    let read = || String::from_utf8(std::fs::read(cache.path()).unwrap()).unwrap();
    assert_eq!(
        read(),
        format!(r#"{{"url": "http://127.0.0.1:8765", {tools}}}"#)
    );
    cache.remember_instructions(Some("Fixture \u{96ea}\u{1f600}"));
    assert_eq!(
        read(),
        format!(
            r#"{{"url": "http://127.0.0.1:8765", {tools}, "instructions": "Fixture \u96ea\ud83d\ude00"}}"#
        )
    );
    cache.remember_instructions(None);
    assert_eq!(
        read(),
        format!(r#"{{"url": "http://127.0.0.1:8765", "instructions": null, {tools}}}"#)
    );
}
