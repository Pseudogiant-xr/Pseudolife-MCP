#![forbid(unsafe_code)]
mod common;
use common::{LeaseHome as Home, cli::native_text};
use std::path::PathBuf;

const NO_BANK: &str = "no bank found: set PSEUDOLIFE_MCP_DATABASE_URL to the bank's database URL (Docker tier: start the daemon, or run `docker exec -it pseudolife-mcp-daemon pseudolife-mcp lease ...` on its host)\n";

/// The one stderr line an old action name prints before it runs as conductor.
fn deprecation(action: &str) -> String {
    if matches!(action, "delegate" | "designate") {
        format!("pseudolife-mcp lease {action} is deprecated: use pseudolife-mcp lease conductor\n")
    } else {
        String::new()
    }
}

/// A Docker whose containers run, except the one `LEASE_DOCKER_STOPPED`
/// names, and whose image knows `invite`; any other command exits 3.
fn docker_fixture(home: &Home) -> PathBuf {
    #[cfg(windows)]
    let (name, script) = (
        "owned-docker.cmd",
        "@echo off\r\necho called>>\"%LEASE_DOCKER_CALLS%\"\r\nif \"%~1\"==\"inspect\" (if \"%~4\"==\"%LEASE_DOCKER_STOPPED%\" (echo false& exit /b 0) else (echo true& exit /b 0))\r\n:args\r\nif \"%~1\"==\"\" exit /b 3\r\nif \"%~1\"==\"--version-check\" (echo pseudolife-mcp invite 2& exit /b 0)\r\n>>\"%LEASE_DOCKER_ARGUMENTS%\" echo %~1\r\nshift\r\ngoto args\r\n",
    );
    #[cfg(unix)]
    let (name, script) = (
        "owned-docker",
        "#!/bin/sh\nprintf 'called\\n' >> \"$LEASE_DOCKER_CALLS\"\nif [ \"$1\" = inspect ]; then if [ \"$4\" = \"$LEASE_DOCKER_STOPPED\" ]; then printf 'false\\n'; else printf 'true\\n'; fi; exit 0; fi\nfor a in \"$@\"; do if [ \"$a\" = --version-check ]; then printf 'pseudolife-mcp invite 2\\n'; exit 0; fi; done\nprintf '%s\\n' \"$@\" > \"$LEASE_DOCKER_ARGUMENTS\"\nexit 3\n",
    );
    let path = home.0.join(name);
    #[cfg(windows)]
    std::fs::write(&path, script).unwrap();
    // Linux refuses to exec a file anyone holds open for writing (ETXTBSY),
    // and a child another test forks while this process writes the script
    // keeps a duplicate of the descriptor until its own exec. A shell writes
    // it instead, so no descriptor of this process ever names the file.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(
            std::process::Command::new("/bin/sh")
                .args(["-c", "printf '%s' \"$2\" > \"$1\"", "sh"])
                .arg(&path)
                .arg(script)
                .status()
                .unwrap()
                .success()
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

#[test]
fn lease_home_blocks_container_even_when_an_executable_is_available() {
    let home = Home::new();
    let fake = docker_fixture(&home);
    let calls = home.0.join("calls");
    let arguments = home.0.join("arguments");
    let proof = common::cli::cleared_command(&fake)
        .env("LEASE_DOCKER_CALLS", &calls)
        .env("LEASE_DOCKER_ARGUMENTS", &arguments)
        .arg("inspect")
        .output()
        .unwrap();
    assert!(proof.status.success());
    let before = std::fs::read(&calls).unwrap();
    for board in [false, true] {
        for action in ["break", "conductor", "delegate", "designate"] {
            let mut command = if board {
                home.board_command("http://127.0.0.1:1")
            } else {
                home.command()
            };
            assert_eq!(
                command
                    .get_envs()
                    .find(|(name, _)| *name == "PSEUDOLIFE_DAEMON_EXEC")
                    .unwrap()
                    .1,
                Some(std::ffi::OsStr::new("1"))
            );
            let invocation = if action == "break" {
                vec!["lease", action, "resource"]
            } else {
                vec!["lease", action, "project", "fixture-agent"]
            };
            let output = command
                .current_dir(&home.0)
                .env("PSEUDOLIFE_DOCKER", &fake)
                .env("LEASE_DOCKER_CALLS", &calls)
                .env("LEASE_DOCKER_ARGUMENTS", &arguments)
                .args(&invocation)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
            assert_eq!(
                output.stderr,
                native_text(&format!("{}{NO_BANK}", deprecation(action)))
            );
            assert_eq!(std::fs::read(&calls).unwrap(), before);
            assert!(!arguments.exists());
        }
    }
}

#[test]
fn a_lite_bank_refuses_lease_actions_plainly_before_container_launch() {
    let home = Home::new();
    let data_dir = home.0.join("data");
    let pgdata = data_dir.join("embedded_pg");
    std::fs::create_dir_all(&pgdata).unwrap();
    std::fs::write(pgdata.join("PG_VERSION"), "18\n").unwrap();
    let fake = docker_fixture(&home);
    let calls = home.0.join("calls");
    let arguments = home.0.join("arguments");

    for (action, invocation) in [
        ("break", vec!["lease", "break", "resource"]),
        (
            "conductor",
            vec!["lease", "conductor", "project", "fixture-agent"],
        ),
        (
            "delegate",
            vec!["lease", "delegate", "project", "fixture-agent"],
        ),
    ] {
        let mut command = home.command();
        command
            .env_remove("PSEUDOLIFE_DAEMON_EXEC")
            .env_remove("PSEUDOLIFE_MCP_DATABASE_URL")
            .env("PSEUDOLIFE_MCP_DATA_DIR", &data_dir)
            .env("PSEUDOLIFE_DOCKER", &fake)
            .env("LEASE_DOCKER_CALLS", &calls)
            .env("LEASE_DOCKER_ARGUMENTS", &arguments)
            .args(invocation);
        let output = command.output().unwrap();
        assert_eq!(
            output.stderr,
            native_text(&format!(
                "{}lease: {} refused: {}\n",
                deprecation(action),
                if action == "break" {
                    "break"
                } else {
                    "conductor"
                },
                pseudolife_stdio::cli::retired::lite_bank_refusal(&data_dir)
            ))
        );
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
    }

    assert!(!calls.exists());
    assert!(!arguments.exists());
}

/// Where a lite bank lived by default in this home.
fn lite_default(home: &Home) -> PathBuf {
    if cfg!(windows) {
        home.0.join("local").join("pseudolife-mcp")
    } else if cfg!(target_os = "macos") {
        home.0.join("Library/Application Support/pseudolife-mcp")
    } else {
        home.0.join(".local/share/pseudolife-mcp")
    }
}

/// The line that says which bank a command in a container works on.
fn which_bank(command: &str, url: &str) -> String {
    format!(
        "pseudolife-mcp {command}: this works on the bank in the containers that `docker ps` shows here. The apps on this computer use the one at {url}; if that is another bank, run the command on that daemon's host instead.\n"
    )
}

#[test]
fn every_operator_command_in_a_container_says_which_bank_it_works_on() {
    // #2141: the client's own address names another bank than the container's.
    const REMOTE: &str = "http://10.0.0.5:8765";
    let home = Home::new();
    let fake = docker_fixture(&home);
    let none = home.0.join("no-docker");
    let window = ["--since", "1800000000", "--until", "1800086400"];
    for (command, invocation, stopped) in [
        ("lease", vec!["lease", "break", "resource"], ""),
        ("maintainer", vec!["maintainer", "list"], ""),
        ("board-audit", vec!["board-audit", "verify"], ""),
        ("board-audit", vec!["board-audit", "stats"], ""),
        (
            "telemetry report",
            [&["telemetry", "report"][..], &window].concat(),
            "",
        ),
        (
            "invite",
            vec!["invite", "laptop", "--url", "http://10.0.0.9:8765"],
            "",
        ),
        ("invite", vec!["invite", "--list"], ""),
        ("invite", vec!["invite", "--revoke", "laptop", "--yes"], ""),
        // Without the daemon these two go through the PostgreSQL container.
        ("invite", vec!["invite", "--list"], "pseudolife-mcp-daemon"),
        (
            "invite",
            vec!["invite", "--revoke", "laptop", "--yes"],
            "pseudolife-mcp-daemon",
        ),
    ] {
        let run = |url: &str, docker: &std::path::Path| {
            let output = home
                .command()
                .current_dir(&home.0)
                .env_remove("PSEUDOLIFE_DAEMON_EXEC")
                .env("PSEUDOLIFE_MCP_DAEMON_URL", url)
                .env("PSEUDOLIFE_DOCKER", docker)
                .env("LEASE_DOCKER_CALLS", home.0.join("calls"))
                .env("LEASE_DOCKER_ARGUMENTS", home.0.join("arguments"))
                .env("LEASE_DOCKER_STOPPED", stopped)
                .args(&invocation)
                .output()
                .unwrap();
            assert_ne!(output.status.code(), Some(0), "{invocation:?} {url}");
            String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
        };
        let stderr = run(REMOTE, &fake);
        assert_eq!(
            stderr.matches(&which_bank(command, REMOTE)).count(),
            1,
            "{invocation:?} {stopped}: {stderr}"
        );
        // The near misses: this computer's own address, and no container.
        for (url, docker) in [("http://127.0.0.1:1", &fake), (REMOTE, &none)] {
            let stderr = run(url, docker);
            assert!(
                !stderr.contains("this works on the bank"),
                "{invocation:?} {stopped} {url}: {stderr}"
            );
        }
    }
}

#[test]
fn a_client_of_a_daemon_elsewhere_passes_over_its_leftover_lite_folder() {
    const REMOTE: &str = "http://10.0.0.5:8765";
    const HERE: &str = "http://127.0.0.1:1";
    let note = which_bank("lease", REMOTE);
    let routed = "pseudolife-mcp lease: no bank in this shell; running it inside the pseudolife-mcp-daemon container\n";
    for (action, invocation) in [
        ("break", vec!["lease", "break", "resource"]),
        (
            "conductor",
            vec!["lease", "conductor", "project", "fixture-agent"],
        ),
    ] {
        let home = Home::new();
        let fake = docker_fixture(&home);
        let lite = lite_default(&home);
        let run = |url: &str, docker: bool, name: &str| {
            let calls = home.0.join(name);
            let mut command = home.command();
            command
                .current_dir(&home.0)
                .env_remove("PSEUDOLIFE_DAEMON_EXEC")
                .env("PSEUDOLIFE_MCP_DAEMON_URL", url)
                .env("LEASE_DOCKER_CALLS", &calls)
                .env("LEASE_DOCKER_ARGUMENTS", home.0.join("arguments"))
                .args(&invocation);
            if docker {
                command.env("PSEUDOLIFE_DOCKER", &fake);
            } else {
                command.env("PSEUDOLIFE_DOCKER", home.0.join("no-docker"));
            }
            let output = command.output().unwrap();
            assert!(output.stdout.is_empty(), "{action} {name}");
            (output.status.code(), output.stderr, calls.exists())
        };
        // Without the folder: a container here is used, as before, and the
        // command says which bank that is when the client's own address may
        // name another.
        let (code, stderr, _) = run(REMOTE, true, "remote-container");
        assert_eq!(code, Some(3), "{action}");
        assert_eq!(stderr, native_text(&format!("{routed}{note}")), "{action}");
        let (code, stderr, _) = run(HERE, true, "here-container");
        assert_eq!(code, Some(3), "{action}");
        assert_eq!(stderr, native_text(routed), "{action}");
        assert_eq!(
            run(REMOTE, false, "remote-nothing").1,
            native_text(NO_BANK),
            "{action}"
        );

        std::fs::create_dir_all(lite.join("embedded_pg")).unwrap();
        std::fs::write(lite.join("embedded_pg/PG_VERSION"), "18\n").unwrap();
        // With it: the same container, and without one the daemon's host.
        let (code, stderr, _) = run(REMOTE, true, "remote-leftover-container");
        assert_eq!(code, Some(3), "{action}");
        assert_eq!(stderr, native_text(&format!("{routed}{note}")), "{action}");
        let (code, stderr, _) = run(REMOTE, false, "remote-leftover");
        assert_eq!(code, Some(1), "{action}");
        assert_eq!(
            stderr,
            native_text(&format!(
                "lease: {action} refused: the apps on this computer use the bank at {REMOTE}, so the lite-tier bank in {} can be an old one. Nothing was changed. If that address is another computer, run the command on that daemon's host (Docker tier: `docker exec -it pseudolife-mcp-daemon pseudolife-mcp lease ...`). If it is this computer, look at `docker ps -a`: with a pseudolife-mcp-daemon container the bank is in Docker, so start it if it is stopped and run the command in it as above; without one the folder holds the bank, and the next step is \"Move a lite bank to Docker\" ({}).\n",
                lite.display(),
                pseudolife_stdio::cli::retired::MOVE_GUIDE
            )),
            "{action}"
        );
        // The near miss: this computer's own lite bank is still refused as
        // one, before any container is asked for.
        let (code, stderr, asked) = run(HERE, true, "here-lite");
        assert_eq!(code, Some(1), "{action}");
        assert_eq!(
            stderr,
            native_text(&format!(
                "lease: {action} refused: {}\n",
                pseudolife_stdio::cli::retired::lite_bank_refusal(&lite)
            )),
            "{action}"
        );
        assert!(!asked, "{action}");
    }
}

#[test]
fn old_names_reach_the_container_as_conductor_with_one_deprecation() {
    for old in ["delegate", "designate"] {
        let home = Home::new();
        let fake = docker_fixture(&home);
        let arguments = home.0.join("arguments");
        let output = home
            .command()
            .current_dir(&home.0)
            .env_remove("PSEUDOLIFE_DAEMON_EXEC")
            .env("PSEUDOLIFE_DOCKER", &fake)
            .env("LEASE_DOCKER_CALLS", home.0.join("calls"))
            .env("LEASE_DOCKER_ARGUMENTS", &arguments)
            .args(["lease", old, "project", "fixture-agent", "--for", "60"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert!(output.stdout.is_empty());
        assert_eq!(
            output.stderr,
            native_text(&format!(
                "{}pseudolife-mcp lease: no bank in this shell; running it inside the pseudolife-mcp-daemon container\n",
                deprecation(old)
            ))
        );
        let forwarded = std::fs::read_to_string(arguments).unwrap();
        assert_eq!(
            forwarded.lines().collect::<Vec<_>>(),
            vec![
                "exec",
                "-i",
                "-e",
                "PSEUDOLIFE_DAEMON_EXEC=1",
                "pseudolife-mcp-daemon",
                "python",
                "-m",
                "pseudolife_memory.cli",
                "lease",
                "conductor",
                "project",
                "fixture-agent",
                "--for",
                "60",
            ]
        );
    }
}

#[test]
fn malformed_dsn_fragments_are_never_operator_diagnostics() {
    for dsn in [
        "host=db password=correct horse",
        "fixture_password_fragment=synthetic",
        "postgresql://fixture@localhost/db?fixture_password_fragment=synthetic",
    ] {
        for action in ["break", "conductor", "delegate", "designate"] {
            let home = Home::new();
            let mut command = home.command();
            command
                .env("PSEUDOLIFE_MCP_DATABASE_URL", dsn)
                .args(["lease", action, "resource"]);
            if action != "break" {
                command.arg("fixture-agent");
            }
            let output = command.output().unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
            assert_eq!(
                output.stderr,
                native_text(&format!(
                    "{}cannot open the bank (unsupported PostgreSQL DSN option)\n",
                    deprecation(action)
                ))
            );
            assert_eq!(std::fs::read_dir(&home.0).unwrap().count(), 0);
        }
    }
}
