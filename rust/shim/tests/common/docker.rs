//! A stand-in for the `docker` program: this computer's engine with the
//! daemon's container.
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

fn program(home: &Path) -> PathBuf {
    let extension = if cfg!(windows) { "cmd" } else { "sh" };
    home.join("fake-docker").with_extension(extension)
}

/// What a client needs in its environment to use it.
pub fn environment(home: &Path) -> [(&'static str, PathBuf); 2] {
    [
        ("PSEUDOLIFE_DOCKER", program(home)),
        ("FAKE_DOCKER", home.join("docker")),
    ]
}

/// The container publishes the daemon at `port` of 127.0.0.1; `bank` is the
/// fingerprint it shows when asked inside.
pub fn stand_in(home: &Path, port: u16, bank: Option<&str>) {
    let folder = home.join("docker");
    fs::create_dir_all(&folder).unwrap();
    let host = if cfg!(windows) {
        "npipe:////./pipe/docker_engine"
    } else {
        "unix:///var/run/docker.sock"
    };
    fs::write(folder.join("context"), format!("{host}\n")).unwrap();
    let container = json!([{
        "State": {"Running": true},
        "Config": {"Env": ["PSEUDOLIFE_MCP_TOKENS=l-claude:claude-code",
                           "PSEUDOLIFE_MCP_TOKEN=l-all"]},
        "NetworkSettings": {"Ports": {"8765/tcp": [
            {"HostIp": "127.0.0.1", "HostPort": port.to_string()}]}}
    }]);
    fs::write(folder.join("inspect"), format!("{container}\n")).unwrap();
    fs::write(
        folder.join("exec"),
        format!("{}\n", json!({"status": "ok", "bank": bank})),
    )
    .unwrap();
    let script = program(home);
    #[cfg(windows)]
    fs::write(
        &script,
        "@echo off\r\nset WHAT=%~1\r\nset NEXT=%~2\r\nif \"%WHAT%\"==\"--host\" set NEXT=%~4\r\nif \"%WHAT%\"==\"--host\" set WHAT=%~3\r\nif \"%~3\"==\"{{json .Config.Labels}}\" set WHAT=labels\r\nif \"%~3\"==\"{{json .Config.Env}}\" set WHAT=env\r\nif exist \"%FAKE_DOCKER%\\%WHAT%.reason\" goto reason\r\nif not exist \"%FAKE_DOCKER%\\%WHAT%\" exit /b 3\r\ntype \"%FAKE_DOCKER%\\%WHAT%\"\r\nexit /b 0\r\n:reason\r\nif \"%NEXT%\"==\"-f\" (echo.) else (echo [])\r\ntype \"%FAKE_DOCKER%\\%WHAT%.reason\" 1>&2\r\nexit /b 1\r\n",
    )
    .unwrap();
    // A shell writes it, so no descriptor of this process names the file
    // when it runs (ETXTBSY).
    #[cfg(unix)]
    {
        let text = "#!/bin/sh\n[ \"$1\" != --host ] || shift 2\nwhat=$1\ncase \"$3\" in *.Labels*) what=labels ;; *Config.Env*) what=env ;; esac\nif [ -f \"$FAKE_DOCKER/$what.reason\" ]; then\n    if [ \"$2\" = -f ]; then echo; else echo '[]'; fi\n    IFS= read -r line < \"$FAKE_DOCKER/$what.reason\"\n    printf '%s\\n' \"$line\" >&2\n    exit 1\nfi\n[ -f \"$FAKE_DOCKER/$what\" ] || exit 3\nIFS= read -r line < \"$FAKE_DOCKER/$what\"\nprintf '%s\\n' \"$line\"\n";
        assert!(
            std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"",
                    "sh"
                ])
                .arg(&script)
                .arg(text)
                .status()
                .unwrap()
                .success()
        );
    }
}
