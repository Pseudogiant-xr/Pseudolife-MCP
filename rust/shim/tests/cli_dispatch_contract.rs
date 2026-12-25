#![forbid(unsafe_code)]
mod common;
use common::cli::native_text as bytes;
use sha2::{Digest, Sha256};
use std::process::Command;

#[test]
fn help_aliases_ignore_trailing_arguments_before_daemon_attachment() {
    for arguments in [
        vec!["help"],
        vec!["-h"],
        vec!["--help"],
        vec!["help", "anything"],
        vec!["--help", "--invalid"],
        vec!["shim", "--help"],
        vec!["shim", "-h"],
        vec!["channel", "--help"],
        vec!["channel", "-h"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pseudolife-stdio"))
            .args(arguments)
            .env("PSEUDOLIFE_MCP_PYTHON", "missing-fixture-interpreter")
            .env("PSEUDOLIFE_MCP_URL", "http://127.0.0.1:1")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        // SHA-256 of cli_help.txt (cli.py::_USAGE with serve and embedded refused, move's
        // installed-release target, the native installer steps and the telemetry mode; no retired tunnel), with
        // Windows CRLF.
        let expected = if cfg!(windows) {
            "5eb017a1b54ca72c7fcfe6b037125fd03befaa3238e01909c2576340f56dfa82"
        } else {
            "3aa4eee21e6bcf2b3a18a81510ad0b37263aa25f8ac628174373622652342564"
        };
        assert_eq!(format!("{:x}", Sha256::digest(&output.stdout)), expected);
        assert!(output.stderr.is_empty());
    }
}

/// Asking for help never registers or removes a service, wherever the flag
/// stands and whatever stands beside it. Both services are registered in a
/// disposable home with a stand-in `systemctl`, and the same command without
/// the flag removes them at the end, so an empty result would not pass.
#[cfg(target_os = "linux")]
#[test]
fn help_for_the_autostart_commands_changes_nothing() {
    use std::{collections::BTreeMap, fs, os::unix::fs as unix, path::Path};
    fn files(dir: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, found);
            } else if !path.is_symlink() {
                found.insert(path.display().to_string(), fs::read(&path).unwrap());
            }
        }
    }
    let home = std::env::temp_dir().join(format!("autostart-help-{}", uuid::Uuid::new_v4()));
    let (bin, units) = (home.join("bin"), home.join(".config/systemd/user"));
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&units).unwrap();
    for tool in ["bash", "rm"] {
        unix::symlink(Path::new("/bin").join(tool), bin.join(tool)).unwrap();
    }
    let systemctl = bin.join("systemctl");
    fs::write(&systemctl, "#!/bin/sh\necho \"$@\" >> \"$HOME/calls\"\n").unwrap();
    fs::set_permissions(&systemctl, unix::PermissionsExt::from_mode(0o755)).unwrap();
    let services = [
        ("claude", units.join("pseudolife-sonnet-shim.service")),
        ("codex", units.join("pseudolife-codex-shim.service")),
    ];
    for &(provider, ref unit) in &services {
        fs::write(unit, provider).unwrap();
    }
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pseudolife-stdio"))
            .arg("extractor-shim")
            .args(args)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", &bin)
            .current_dir(&home)
            .output()
            .unwrap()
    };
    let state = || {
        let mut found = BTreeMap::new();
        files(&home, &mut found);
        found
    };
    let before = state();
    for command in ["install-autostart", "uninstall-autostart"] {
        for &(provider, _) in &services {
            for help in ["-h", "--help"] {
                let mut forms = vec![vec![help], vec![help, provider], vec![provider, help]];
                for word in ["--replace-sibling", "--dry-run", "--name=x"] {
                    forms.push(vec![provider, word, help]);
                    forms.push(vec![provider, help, word]);
                }
                for option in [
                    "--env-file",
                    "--repo",
                    "--name",
                    "--native-exe",
                    "--startup-timeout",
                    "--task-logon-type",
                    "--cli",
                    "--model",
                    "--host",
                    "--port",
                    "--log",
                    "--emulate-tools",
                ] {
                    // In the place of the value, after it, and before both.
                    forms.push(vec![provider, option, help]);
                    forms.push(vec![provider, option, "1", help]);
                    forms.push(vec![provider, help, option, "1"]);
                }
                for form in forms {
                    let args = [&[command][..], &form].concat();
                    let output = run(&args);
                    let said = String::from_utf8_lossy(&output.stdout);
                    assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
                    assert!(
                        said.starts_with("usage: pseudolife-mcp extractor-shim install-autostart"),
                        "{args:?}: {said}"
                    );
                    assert!(state() == before, "{args:?} changed something");
                }
            }
        }
    }
    for &(provider, ref unit) in &services {
        let output = run(&["uninstall-autostart", provider]);
        assert!(output.status.success() && !unit.exists(), "{output:?}");
    }
    fs::remove_dir_all(&home).unwrap();
}

#[test]
fn the_retired_tunnel_is_not_in_the_overview() {
    // The tunnel command was retired: the overview lists no `tunnel` entry,
    // and `tunnel` itself refuses with its cleanup (cli_tunnel_retired.rs).
    let help = include_str!("../src/cli_help.txt");
    assert!(
        !help
            .lines()
            .any(|line| line.trim_start().starts_with("tunnel ")),
        "{help}"
    );
    assert!(!help.contains("Secure MCP Tunnel"), "{help}");
}

#[test]
fn unknown_mode_uses_python_quotes_and_exit_two() {
    for (mode, representation) in [
        ("bogus", "'bogus'"),
        ("", "''"),
        ("isn't-a-mode", "\"isn't-a-mode\""),
        ("'\"mode", "'\\'\"mode'"),
        ("mode\t\n\r\x01", "'mode\\t\\n\\r\\x01'"),
        ("mode\u{a0}\u{2028}\u{3000}", "'mode\\xa0\\u2028\\u3000'"),
        ("mémoire—🧠", "'mémoire—🧠'"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pseudolife-stdio"))
            .args([mode, "--help"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert_eq!(
            output.stderr,
            bytes(&format!(
                "unknown mode {representation}; see: pseudolife-mcp --help\n"
            ))
        );
    }
}

#[test]
fn move_answers_help_natively() {
    // `move` answers help without a move operation; no mode is deferred any
    // more. The empty home and closed address isolate the command if its
    // dispatch behavior changes.
    let home = std::env::temp_dir().join(format!("pl-dispatch-home-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let mode = "move";
    let output =
        common::cli::cleared_command(std::path::Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")))
            .args([mode, "--help"])
            .env("COLUMNS", "100")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", &home)
            .env("LOCALAPPDATA", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("CLAUDE_CONFIG_DIR", &home)
            .env("CODEX_HOME", &home)
            .env("PSEUDOLIFE_MCP_DAEMON_URL", "http://127.0.0.1:9")
            .env("BROWSER", "pl-dispatch-no-browser")
            .env_remove("PSEUDOLIFE_MCP_TOKEN")
            .env_remove("PSEUDOLIFE_MCP_TOKEN_FILE")
            .output()
            .unwrap();
    assert_eq!(output.status.code(), Some(0), "{mode}");
    assert!(output.stderr.is_empty(), "{mode}");
    let usage = format!("usage: pseudolife-mcp {mode}");
    assert!(output.stdout.starts_with(usage.as_bytes()), "{mode}");
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn update_dispatches_to_the_native_updater_help() {
    let output = Command::new(env!("CARGO_BIN_EXE_pseudolife-stdio"))
        .args(["update", "--help"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--engine python|rust"));
}

#[test]
fn completed_modes_answer_help_and_argument_errors_without_deferring() {
    let home = std::env::temp_dir().join(format!("pl-dispatch-completed-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&home).unwrap();
    for mode in [
        "conductor-watch",
        "delegate-watch",
        "expose",
        "test-login",
        "maintainer",
        "telemetry",
        "console",
    ] {
        for (argument, code) in [("--help", 0), ("--bad-dispatch-fixture-option", 2)] {
            let output = common::cli::cleared_command(std::path::Path::new(env!(
                "CARGO_BIN_EXE_pseudolife-stdio"
            )))
            .args([mode, argument])
            .current_dir(&home)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", &home)
            .env("LOCALAPPDATA", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("PSEUDOLIFE_MCP_DAEMON_URL", "http://127.0.0.1:9")
            .env("BROWSER", "pl-dispatch-no-browser")
            .output()
            .unwrap();
            assert_eq!(output.status.code(), Some(code), "{mode} {argument}");
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!text.contains("is deferred in this candidate"), "{mode}");
            assert!(!text.contains("unknown mode"), "{mode}");
            if code == 0 {
                assert!(!output.stdout.is_empty());
                if mode == "delegate-watch" {
                    assert_eq!(
                        output.stderr,
                        bytes(
                            "pseudolife-mcp delegate-watch is deprecated: use pseudolife-mcp conductor-watch\n"
                        )
                    );
                } else {
                    assert!(output.stderr.is_empty());
                }
            }
        }
    }
    std::fs::remove_dir_all(home).unwrap();
}
