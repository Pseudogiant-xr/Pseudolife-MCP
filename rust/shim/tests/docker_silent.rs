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

    /// A `docker` whose every call fails with `said` on stderr; with
    /// `FAKE_RUNNING` set, it says that every container runs.
    fn docker(&self, said: &str) -> PathBuf {
        fs::write(self.0.join("said"), cli::native_text(&format!("{said}\n"))).unwrap();
        #[cfg(windows)]
        let (name, script) = (
            "failing-docker.cmd",
            "@echo off\r\nif defined FAKE_RUNNING if \"%~1\"==\"inspect\" (echo true& exit /b 0)\r\ntype \"%FAKE_SAID%\" 1>&2\r\nexit /b 1\r\n",
        );
        #[cfg(unix)]
        let (name, script) = (
            "failing-docker",
            "#!/bin/sh\nif [ -n \"$FAKE_RUNNING\" ] && [ \"$1\" = inspect ]; then echo true; exit 0; fi\nIFS= read -r line < \"$FAKE_SAID\"\nprintf '%s\\n' \"$line\" >&2\nexit 1\n",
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

    /// The folder of a stopped lite bank, as its move to Docker leaves it.
    fn lite_bank(&self, folder: &str) {
        let folder = self.0.join(folder).join("embedded_pg");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("PG_VERSION"), "18\n").unwrap();
    }

    fn run(&self, docker: &Path, arguments: &[String]) -> Output {
        self.command(docker, arguments).output().unwrap()
    }

    fn command(&self, docker: &Path, arguments: &[String]) -> std::process::Command {
        let mut command = cli::cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")));
        command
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
            .env("FAKE_SAID", self.0.join("said"));
        command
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
    let dump = home.0.join("dump.sql.gz");
    let mut zipped = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    zipped
        .write_all(b"-- PostgreSQL database dump complete\n")
        .unwrap();
    fs::write(&dump, zipped.finish().unwrap()).unwrap();
    let dump = dump.display().to_string();
    let all: [(&[&str], Option<&str>); 10] = [
        (&["board-audit", "stats"], Some("no bank found")),
        (
            &["telemetry", "report", "--since", &yesterday],
            Some("no bank found"),
        ),
        (&["lease", "break", "fixture"], Some("no bank found")),
        (&["maintainer", "list"], Some("no bank found")),
        (&["maintainer", "setup", "--port", &port], None),
        (
            &[
                "maintainer",
                "setup",
                "--container",
                "bank-two",
                "--port",
                &port,
            ],
            Some("cannot read running container bank-two; use docker ps"),
        ),
        (&["invite", "laptop"], Some("container is not running")),
        (
            &["invite", "--list"],
            Some("psql in pseudolife-mcp-postgres"),
        ),
        (&["installer", "engine", "foreign", "--repo", &repo], None),
        (
            &["restore", "--backup-file", &dump, "--yes"],
            Some("does not exist"),
        ),
    ];
    all.into_iter()
        .map(|(arguments, none)| (arguments.iter().map(|a| (*a).to_owned()).collect(), none))
        .collect()
}

/// What the command printed names the cause and leaves out Docker's setting.
fn quotes(output: &Output, cause: &str) {
    let all = [&output.stderr[..], &output.stdout[..]].concat();
    let all = String::from_utf8_lossy(&all);
    for setting in ["someone", "pw1", "example.com", "docker.sock"] {
        assert!(!all.contains(setting), "{all}");
    }
    assert!(all.contains(cause), "{cause}: {all}");
}

const SILENT: [&str; 3] = [
    "docker did not answer",
    "the Docker engine is not answering",
    "Cannot inspect the existing daemon container",
];

#[test]
fn a_docker_that_does_not_answer_is_never_read_as_no_container() {
    let home = Home::new();
    let port = health();
    // What Docker says, and the start of it that a message quotes.
    for (said, quoted) in [
        (
            "failed to connect to the docker API at unix:///var/run/docker.sock; check if the path is correct and if the daemon is running: dial unix /var/run/docker.sock: connect: no such file or directory",
            "(failed to connect to the docker API at ...: no such file or directory)",
        ),
        (
            "permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock",
            "(permission denied while trying to connect to the Docker daemon socket at ...)",
        ),
        (
            "error during connect: Get \"https://build.example.com:2376/v1.51/containers/x/json\": dial tcp: lookup build.example.com: no such host",
            "(error during connect: Get ...: no such host)",
        ),
        (
            "Failed to initialize: unable to resolve docker endpoint: context \"work\": context not found: open /home/someone/.docker/contexts/meta/0/meta.json: no such file or directory",
            "(Failed to initialize: unable to resolve docker endpoint: context ...: no such file or directory)",
        ),
        // A malformed host setting, and an ssh host.
        (
            "Failed to initialize: unable to resolve docker endpoint: invalid bind address format: http://someone:pw1@build.example.com:2376",
            "(Failed to initialize: unable to resolve docker endpoint: invalid bind address format: ...)",
        ),
        (
            "error during connect: Get \"http://docker.example.com/v1.56/containers/x/json\": command [ssh -l someone -o ConnectTimeout=30 -T -- build.example.com docker system dial-stdio] has exited with exit status 255",
            "(error during connect: Get ...)",
        ),
    ] {
        let docker = home.docker(said);
        let json = ["invite", "laptop", "--json"].map(str::to_owned);
        quotes(&home.run(&docker, &json), quoted);
        for (arguments, none) in commands(&home, port) {
            let output = home.run(&docker, &arguments);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{arguments:?} after {said:?}");
            assert!(
                SILENT.iter().any(|words| stderr.contains(words)),
                "{arguments:?} after {said:?}: {stderr}"
            );
            // Docker's own words, because they name the cause, without
            // the address in them.
            quotes(
                &output,
                if stderr.contains(SILENT[2]) {
                    ""
                } else {
                    quoted
                },
            );
            if stderr.contains(SILENT[0]) {
                // The bank can be on another computer, whatever Docker does here.
                assert!(stderr.contains("run this there"), "{arguments:?}: {stderr}");
            }
            // Another Docker can hold another bank, so none is just "one that works".
            if stderr.contains("docker context ls") {
                assert!(
                    stderr.contains("switch to the Docker that holds the bank"),
                    "{arguments:?}: {stderr}"
                );
            }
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

/// A lite bank's folder can stay behind when the bank moves to Docker, so the
/// folder speaks for the bank only when Docker says that it has no container.
#[test]
fn a_leftover_lite_folder_does_not_speak_for_a_docker_that_does_not_answer() {
    let home = Home::new();
    home.lite_bank("data");
    let port = health();
    for (said, silent) in [
        ("Cannot connect to the Docker daemon. Is it running?", true),
        ("Error: No such object: pseudolife-mcp-daemon", false),
    ] {
        let docker = home.docker(said);
        for (arguments, _) in commands(&home, port) {
            if !matches!(
                (arguments[0].as_str(), arguments[1].as_str()),
                ("maintainer", "list") | ("invite", "laptop") | ("restore", _)
            ) {
                continue;
            }
            let output = home.run(&docker, &arguments);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{arguments:?} after {said:?}");
            assert_eq!(
                SILENT.iter().any(|words| stderr.contains(words)),
                silent,
                "{arguments:?} after {said:?}: {stderr}"
            );
            assert_eq!(
                stderr.contains("lite-tier bank"),
                !silent,
                "{arguments:?} after {said:?}: {stderr}"
            );
        }
        // `lease` asks Docker past a folder only on a client of a bank
        // elsewhere, and only past one that nobody named.
        for folder in [
            "share/pseudolife-mcp",
            "local/pseudolife-mcp",
            "Library/Application Support/pseudolife-mcp",
        ] {
            home.lite_bank(folder);
        }
        let output = home
            .command(&docker, &["lease", "break", "fixture"].map(str::to_owned))
            .env_remove("PSEUDOLIFE_MCP_DATA_DIR")
            .env("PSEUDOLIFE_MCP_DAEMON_URL", "http://192.0.2.7:8765")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.contains(SILENT[0]), silent, "{said:?}: {stderr}");
        // Either way the user reads where the bank is.
        assert!(
            stderr.contains("the bank at http://192.0.2.7:8765"),
            "{said:?}: {stderr}"
        );
    }
}

/// `invite` first asks the image in the container what it knows. Docker's own
/// refusal to run that, as while an update replaces the container, says
/// nothing about the image.
#[test]
fn a_container_that_went_during_invite_is_not_an_old_image() {
    let home = Home::new();
    for (said, old) in [
        (
            "Error response from daemon: No such container: pseudolife-mcp-daemon",
            false,
        ),
        ("error: unknown mode 'invite'", true),
    ] {
        let docker = home.docker(said);
        let output = home
            .command(&docker, &["invite", "laptop"].map(str::to_owned))
            .env("FAKE_RUNNING", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(4), "{said:?}: {stderr}");
        assert_eq!(stderr.contains("predates"), old, "{said:?}: {stderr}");
        assert_eq!(
            stderr.contains("did not run the check"),
            !old,
            "{said:?}: {stderr}"
        );
    }
}

/// `move` and `backup` ask Docker first of all: they name the cause that it
/// gives and leave out the address.
#[test]
fn move_and_backup_name_the_cause_and_leave_out_the_address() {
    let home = Home::new();
    let ssh = home.docker("ssh is not asked");
    let suffix = if cfg!(windows) { ".cmd" } else { "" };
    fs::rename(ssh, home.0.join("bin").join(format!("ssh{suffix}"))).unwrap();
    let to = [
        "move",
        "--to",
        "box",
        "--target-url",
        "http://192.0.2.7:8765",
    ];
    for (said, cause) in [
        (
            "Failed to initialize: unable to resolve docker endpoint: invalid bind address format: http://someone:pw1@build.example.com:2376",
            "invalid bind address format: ...; docker version shows the rest",
        ),
        (
            "error during connect: Get \"http://docker.example.com/v1.56/version\": command [ssh -l someone -- build.example.com docker system dial-stdio] has exited with exit status 255",
            "error during connect: Get ...; docker version shows the rest",
        ),
        (
            "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock",
            "permission denied while trying to connect to the docker API at ...",
        ),
        (
            "failed to connect to the docker API at unix:///var/run/docker.sock; check if the path is correct and if the daemon is running: dial unix /var/run/docker.sock: connect: no such file or directory",
            "failed to connect to the docker API at ...: no such file or directory",
        ),
        (
            "failed to connect to the docker API at unix:///var/run/docker.sock: connect: no such file or directory: http://someone:pw1@build.example.com:2376",
            "failed to connect to the docker API at ...",
        ),
    ] {
        let docker = home.docker(said);
        for arguments in [
            vec!["backup"],
            [&to[..], &["--dry-run"]].concat(),
            [&to[..], &["--dry-run", "--json"]].concat(),
            [&to[..], &["--yes"]].concat(),
            [&to[..], &["--yes", "--json"]].concat(),
        ] {
            let arguments: Vec<String> = arguments.into_iter().map(str::to_owned).collect();
            let output = home.run(&docker, &arguments);
            assert!(!output.status.success(), "{arguments:?} after {said:?}");
            quotes(&output, cause);
        }
    }
}
