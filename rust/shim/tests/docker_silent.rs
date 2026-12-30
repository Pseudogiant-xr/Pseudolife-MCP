#![forbid(unsafe_code)]
//! A Docker that does not answer is told to the user as that, whatever words
//! it uses (issue #2764). Only its own "no such container" (or object) means
//! that this computer has no container of ours.
#[path = "common/cli.rs"]
mod cli;
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Output,
};

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("docker-silent-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(path.join("bin")).unwrap();
        fs::create_dir_all(path.join("repo/rust/shim")).unwrap();
        fs::write(
            path.join("repo/rust/shim/Cargo.toml"),
            "[package]\nname = \"pseudolife-stdio\"\nversion = \"0.23.0\"\n",
        )
        .unwrap();
        Self(path)
    }

    /// A `docker` whose every call fails with `said` on stderr.
    fn docker(&self, said: &str) -> PathBuf {
        fs::write(self.0.join("said"), cli::native_text(&format!("{said}\n"))).unwrap();
        #[cfg(windows)]
        let (name, script) = (
            "failing-docker.cmd",
            "@echo off\r\ntype \"%FAKE_SAID%\" 1>&2\r\nexit /b 1\r\n",
        );
        #[cfg(unix)]
        let (name, script) = (
            "failing-docker",
            "#!/bin/sh\nIFS= read -r line < \"$FAKE_SAID\"\nprintf '%s\\n' \"$line\" >&2\nexit 1\n",
        );
        let path = self.0.join("bin").join(name);
        #[cfg(windows)]
        fs::write(&path, script).unwrap();
        // A shell writes it, so no descriptor of this process names the file
        // when it runs (ETXTBSY).
        #[cfg(unix)]
        assert!(
            std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"",
                    "sh"
                ])
                .arg(&path)
                .arg(script)
                .status()
                .unwrap()
                .success()
        );
        path
    }

    fn run(&self, docker: &Path, arguments: &[String]) -> Output {
        cli::cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")))
            .args(arguments)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("APPDATA", self.0.join("roaming"))
            .env("LOCALAPPDATA", self.0.join("local"))
            .env("XDG_DATA_HOME", self.0.join("share"))
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env("PATH", self.0.join("bin"))
            .env("PSEUDOLIFE_MCP_DATA_DIR", self.0.join("data"))
            .env("PSEUDOLIFE_MCP_DAEMON_URL", "http://127.0.0.1:9")
            .env("PSEUDOLIFE_DOCKER", docker)
            .env("FAKE_SAID", self.0.join("said"))
            .output()
            .unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `/health` of a daemon that asks for a login, for `maintainer setup`.
fn health() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut asked = Vec::new();
            let mut chunk = [0; 1024];
            while !asked.windows(4).any(|end| end == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(count) if count > 0 => asked.extend_from_slice(&chunk[..count]),
                    _ => break,
                }
            }
            let body = r#"{"status":"ok","version":"0.23.0","auth":true}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

/// The commands that ask Docker for our container, and what each says of a
/// computer that has none (`None`: nothing, it goes on).
fn commands(home: &Home, port: u16) -> Vec<(Vec<String>, Option<&'static str>)> {
    let repo = home.0.join("repo").display().to_string();
    let port = port.to_string();
    // The report covers at most 366 days, so the start is yesterday.
    let yesterday = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 86_400;
    let yesterday = yesterday.to_string();
    let all: [(&[&str], Option<&str>); 8] = [
        (&["board-audit", "stats"], Some("no bank found")),
        (
            &["telemetry", "report", "--since", &yesterday],
            Some("no bank found"),
        ),
        (&["lease", "break", "fixture"], Some("no bank found")),
        (&["maintainer", "list"], Some("no bank found")),
        (&["maintainer", "setup", "--port", &port], None),
        (&["invite", "laptop"], Some("container is not running")),
        (
            &["invite", "--list"],
            Some("psql in pseudolife-mcp-postgres"),
        ),
        (&["installer", "engine", "foreign", "--repo", &repo], None),
    ];
    all.into_iter()
        .map(|(arguments, none)| (arguments.iter().map(|a| (*a).to_owned()).collect(), none))
        .collect()
}

const SILENT: [&str; 2] = [
    "docker did not answer",
    "Cannot inspect the existing daemon container",
];

#[test]
fn a_docker_that_does_not_answer_is_never_read_as_no_container() {
    let home = Home::new();
    let port = health();
    for said in [
        "failed to connect to the docker API at unix:///var/run/docker.sock; check if the path is correct and if the daemon is running: dial unix /var/run/docker.sock: connect: no such file or directory",
        "permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock",
        "error during connect: Get \"https://build.example.com:2376/v1.51/containers/x/json\": dial tcp: lookup build.example.com: no such host",
        "Failed to initialize: unable to resolve docker endpoint: context \"work\": context not found",
    ] {
        let docker = home.docker(said);
        for (arguments, none) in commands(&home, port) {
            let output = home.run(&docker, &arguments);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{arguments:?} after {said:?}");
            assert!(
                SILENT.iter().any(|words| stderr.contains(words)),
                "{arguments:?} after {said:?}: {stderr}"
            );
            if let Some(none) = none {
                assert!(
                    !stderr.contains(none),
                    "{arguments:?} after {said:?}: {stderr}"
                );
            }
        }
    }
}

#[test]
fn a_docker_without_our_container_still_says_so() {
    let home = Home::new();
    let port = health();
    for said in [
        "Error: No such object: pseudolife-mcp-daemon",
        "error: no such object: pseudolife-mcp-daemon",
        "Error response from daemon: No such container: pseudolife-mcp-daemon",
    ] {
        let docker = home.docker(said);
        for (arguments, none) in commands(&home, port) {
            let output = home.run(&docker, &arguments);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                !SILENT.iter().any(|words| stderr.contains(words)),
                "{arguments:?} after {said:?}: {stderr}"
            );
            if let Some(none) = none {
                assert!(
                    stderr.contains(none),
                    "{arguments:?} after {said:?}: {stderr}"
                );
            }
        }
    }
}
