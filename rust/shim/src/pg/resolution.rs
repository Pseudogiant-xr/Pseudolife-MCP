//! Native operator resolution and container transport.
use super::{Dsn, Error};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

pub enum Target {
    Direct(Box<Dsn>),
    ExistingEmbedded(PathBuf),
    Container,
}
/// Preserve DSN -> existing embedded -> container order, never initialize a bank.
pub fn select(
    dsn: Option<&str>,
    data_dir: &Path,
    embedded_available: bool,
) -> Result<Target, Error> {
    if let Some(dsn) = dsn.filter(|dsn| !dsn.is_empty()) {
        return Dsn::parse(dsn).map(Box::new).map(Target::Direct);
    }
    let pgdata = data_dir.join("embedded_pg");
    Ok(
        if embedded_available && pgdata.join("PG_VERSION").exists() {
            Target::ExistingEmbedded(pgdata)
        } else {
            Target::Container
        },
    )
}
pub fn data_directory(
    explicit: Option<&Path>,
    lite_default: &Path,
    cwd: &Path,
    embedded_available: bool,
) -> PathBuf {
    explicit
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| {
            if embedded_available && lite_default.exists() {
                lite_default.to_path_buf()
            } else {
                cwd.join("data")
            }
        })
}
pub fn container_inspect(docker: &std::ffi::OsStr) -> Vec<OsString> {
    [
        docker.to_owned(),
        "inspect".into(),
        "-f".into(),
        "{{.State.Running}}".into(),
        "pseudolife-mcp-daemon".into(),
    ]
    .into()
}
pub fn container_engine_inspect(docker: &std::ffi::OsStr) -> Vec<OsString> {
    [
        docker.to_owned(),
        "inspect".into(),
        "-f".into(),
        "{{index .Config.Labels \"org.pseudolife.engine\"}}".into(),
        "pseudolife-mcp-daemon".into(),
    ]
    .into()
}
/// Whether Docker's own words say that its engine has no such container.
/// Not any "no such": an engine that is not there says "no such file or
/// directory" of its socket.
pub(crate) fn says_no_container(said: &str) -> bool {
    let said = said.to_ascii_lowercase();
    said.contains("no such object") || said.contains("no such container")
}
/// The ordinary Python image's operator command (including unlabelled images).
pub fn container_exec(
    docker: &std::ffi::OsStr,
    terminal: bool,
    mode: &str,
    arguments: &[OsString],
) -> Vec<OsString> {
    container_exec_for_engine(docker, terminal, mode, arguments, false)
}

/// Preserve argv boundaries and the nesting guard on both image engines.
pub fn container_exec_for_engine(
    docker: &std::ffi::OsStr,
    terminal: bool,
    mode: &str,
    arguments: &[OsString],
    rust: bool,
) -> Vec<OsString> {
    let mut command: Vec<_> = [
        docker.to_owned(),
        "exec".into(),
        if terminal { "-it".into() } else { "-i".into() },
        "-e".into(),
        "PSEUDOLIFE_DAEMON_EXEC=1".into(),
        "pseudolife-mcp-daemon".into(),
    ]
    .into();
    if rust {
        command.push("pseudolife-mcp".into());
    } else {
        command.extend(["python".into(), "-m".into(), "pseudolife_memory.cli".into()]);
    }
    command.push(mode.into());
    command.extend_from_slice(arguments);
    command
}

/// Bounded, noninteractive Docker probes; failed labels retain the Python route.
pub async fn inspect(command: &[OsString]) -> Option<std::process::Output> {
    probe(command).await.ok()
}
async fn probe(command: &[OsString]) -> std::io::Result<std::process::Output> {
    let child = tokio::process::Command::new(&command[0])
        .args(&command[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    tokio::time::timeout(std::time::Duration::from_secs(30), child.wait_with_output()).await?
}

/// How Docker's line can end when the cause stands behind the address. A
/// message holds these words of ours, never Docker's.
const CAUSES: [&str; 8] = [
    "no such file or directory",
    "The system cannot find the file specified",
    "The system cannot find the path specified",
    "permission denied",
    "Access is denied",
    "connection refused",
    "No connection could be made because the target machine actively refused it",
    "no such host",
];

/// The first line of Docker's own error, for a message: only the plain words
/// it opens with, then "..." for the rest. No message holds more of it: the
/// quote ends at the first word that is more than letters, such as an address,
/// a path or a quoted name. One of `CAUSES` follows when the line ends with
/// it. Lines that open with no plain word (its log's `time=...`) and its
/// "WARNING:" lines, about its settings file, are not the cause.
pub(crate) fn plain_words(said: &str) -> Option<String> {
    let plain = |word: &&str| {
        word.trim_end_matches([':', ';', ',', '.', '?'])
            .chars()
            .all(|c| c.is_alphabetic() || c == '-')
    };
    said.lines()
        .filter(|line| !line.trim_start().starts_with("WARNING:"))
        .find_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let mut kept: Vec<&str> = words.iter().copied().take_while(plain).collect();
            if kept.is_empty() {
                return None;
            }
            if kept.len() == words.len() {
                return Some(kept.join(" "));
            }
            kept.push("...");
            let kept = kept.join(" ");
            let end = line.trim_end().trim_end_matches('.');
            Some(
                match CAUSES.iter().find(|cause| {
                    end.strip_suffix(**cause)
                        .is_some_and(|rest| rest.ends_with(": "))
                }) {
                    Some(cause) if !kept.contains(cause) => format!("{kept}: {cause}"),
                    _ => kept,
                },
            )
        })
}

/// `plain_words`, and where the rest stands when they hold no known cause.
pub(crate) fn plain_cause(said: &str) -> Option<String> {
    let mut words = plain_words(said)?;
    if words.ends_with("...") && !CAUSES.iter().any(|cause| words.contains(cause)) {
        words.push_str("; docker version shows the rest");
    }
    Some(words)
}

/// Why no command can run in a daemon container here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    /// No Docker here, or its engine says that no such container runs.
    NoContainer,
    /// Docker is here and did not say; why, in its [`plain_words`] or ours.
    Silent(String),
}
impl Missing {
    /// What to tell the user: `none` is the caller's own words for a computer
    /// without the container.
    pub fn say(&self, none: &str) -> String {
        match self {
            Self::NoContainer => none.into(),
            Self::Silent(said) => silent(said, "pseudolife-mcp-daemon"),
        }
    }
}
/// What to tell the user of a Docker that only `said` this (its [`plain_words`]
/// or ours, never its raw line) when it was asked for `container`.
pub fn silent(said: &str, container: &str) -> String {
    format!(
        "docker did not answer ({said}), so whether the bank runs here in the {container} container cannot be told: start Docker, run this as a user who can use it, or switch to the Docker that holds the bank (docker context ls lists them), and run this again. If the bank is on another computer, run this there"
    )
}

/// Whether the daemon container runs here. Only Docker's own "no such
/// container" says that there is none: whatever else it says, it did not
/// answer.
pub async fn running(docker: &std::ffi::OsStr) -> Result<(), Missing> {
    match probe(&container_inspect(docker)).await {
        Ok(output) if output.status.success() => {
            if String::from_utf8_lossy(&output.stdout).trim() == "true" {
                Ok(())
            } else {
                Err(Missing::NoContainer)
            }
        }
        Ok(output) => {
            let said = String::from_utf8_lossy(&output.stderr);
            Err(if says_no_container(&said) {
                Missing::NoContainer
            } else {
                Missing::Silent(plain_words(&said).unwrap_or_else(|| output.status.to_string()))
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(Missing::NoContainer),
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            Err(Missing::Silent("no answer in 30 seconds".into()))
        }
        Err(error) => Err(Missing::Silent(error.to_string())),
    }
}

/// Resolve a running local daemon without ever nesting a container invocation.
pub async fn daemon() -> Result<(OsString, bool), Missing> {
    if std::env::var_os("PSEUDOLIFE_DAEMON_EXEC").is_some_and(|v| !v.is_empty()) {
        return Err(Missing::NoContainer);
    }
    let docker = std::env::var_os("PSEUDOLIFE_DOCKER")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "docker".into());
    running(&docker).await?;
    let rust = inspect(&container_engine_inspect(&docker))
        .await
        .is_some_and(|output| {
            output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "rust"
        });
    Ok((docker, rust))
}

/// Python's SystemExit(subprocess.returncode), including POSIX signals.
pub fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status
            .code()
            .unwrap_or_else(|| (256 - status.signal().unwrap_or(1)) & 255)
    }
    #[cfg(not(unix))]
    {
        status.code().unwrap_or(1)
    }
}

/// Stream an operator's stdio through the selected image, returning its status.
/// Explicit streams disable TTY allocation, as in Python's daemon_exec.
/// `note` is one more line for stderr, printed only when a container was
/// found and before the command runs in it.
pub async fn run_in_daemon(
    mode: &str,
    arguments: &[OsString],
    stdin: Option<std::process::Stdio>,
    stdout: Option<std::process::Stdio>,
    note: Option<&str>,
) -> Result<i32, Missing> {
    use std::io::{IsTerminal, Write};
    let (docker, rust) = daemon().await?;
    let terminal = stdin.is_none()
        && stdout.is_none()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();
    let invocation = container_exec_for_engine(&docker, terminal, mode, arguments, rust);
    crate::stderrln!(
        "pseudolife-mcp {mode}: no bank in this shell; running it inside the pseudolife-mcp-daemon container"
    );
    if let Some(note) = note {
        crate::stderrln!("{note}");
    }
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    let status = tokio::process::Command::new(&invocation[0])
        .args(&invocation[1..])
        .stdin(stdin.unwrap_or_else(std::process::Stdio::inherit))
        .stdout(stdout.unwrap_or_else(std::process::Stdio::inherit))
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|error| Missing::Silent(error.to_string()))?;
    Ok(exit_code(status))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// What Docker 29.9.3 and older ones print, and lines made up like them.
    #[test]
    fn a_refusal_quotes_the_cause_and_leaves_out_the_address() {
        for (said, quoted) in [
            (
                "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock",
                "permission denied while trying to connect to the docker API at ...",
            ),
            (
                "Got permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock: Get \"http://%2Fvar%2Frun%2Fdocker.sock/v1.24/containers/d/json\": dial unix /var/run/docker.sock: connect: permission denied",
                "Got permission denied while trying to connect to the Docker daemon socket at ...",
            ),
            (
                "Failed to initialize: unable to resolve docker endpoint: parse \"tcp://someone:p w@127.0.0.1:1\": net/url: invalid userinfo",
                "Failed to initialize: unable to resolve docker endpoint: parse ...",
            ),
            (
                "Failed to initialize: unable to resolve docker endpoint: invalid bind address format: http://someone:pw1@127.0.0.1:1",
                "Failed to initialize: unable to resolve docker endpoint: invalid bind address format: ...",
            ),
            (
                "error during connect: Get \"http://docker.example.com/v1.56/containers/d/json\": command [ssh -l someone -p 1 -o ConnectTimeout=30 -T -- 127.0.0.1 docker system dial-stdio] has exited with exit status 255",
                "error during connect: Get ...",
            ),
            (
                "WARNING: Error loading config file: open /home/someone/.docker/config.json: permission denied\n\nCannot connect to the Docker daemon. Is the docker daemon running?",
                "Cannot connect to the Docker daemon. Is the docker daemon running?",
            ),
            (
                "time=\"2026-12-31T05:00:00Z\" level=warning msg=\"x\"\nCannot connect to the Docker daemon at unix:///x.sock. Is the docker daemon running?",
                "Cannot connect to the Docker daemon at ...",
            ),
            // The cause behind the address: only one of the known endings.
            (
                "failed to connect to the docker API at unix:///x.sock; check if the path is correct and if the daemon is running: dial unix /x.sock: connect: no such file or directory",
                "failed to connect to the docker API at ...: no such file or directory",
            ),
            (
                "failed to connect to the docker API at npipe:////./pipe/docker_engine; check if the path is correct and if the daemon is running: open //./pipe/docker_engine: The system cannot find the file specified.",
                "failed to connect to the docker API at ...: The system cannot find the file specified",
            ),
            (
                "failed to connect to the docker API at npipe:////./pipe/docker_engine; check if the path is correct and if the daemon is running: open //./pipe/docker_engine: Access is denied.",
                "failed to connect to the docker API at ...: Access is denied",
            ),
            (
                "failed to connect to the docker API at tcp://192.0.2.7:1: dial tcp 192.0.2.7:1: connectex: No connection could be made because the target machine actively refused it.",
                "failed to connect to the docker API at ...: No connection could be made because the target machine actively refused it",
            ),
            (
                "failed to connect to the docker API at tcp://docker.example.com:1: lookup docker.example.com on 192.0.2.1:53: no such host",
                "failed to connect to the docker API at ...: no such host",
            ),
            // Nothing of what stands before or after a known ending, or of an unknown one.
            (
                "failed to connect to the docker API at unix:///x.sock: connect: no such file or directory: tcp://someone:pw1@192.0.2.7:1",
                "failed to connect to the docker API at ...",
            ),
            (
                "failed to connect to the docker API at unix:///x.sock: connect: no such file or directory someone: secret",
                "failed to connect to the docker API at ...",
            ),
            (
                "failed to connect to the docker API at unix:///x.sock: connect: no such file or directory (someone:pw1@192.0.2.7)",
                "failed to connect to the docker API at ...",
            ),
            (
                "failed to connect to the docker API at tcp://someone:pw1@192.0.2.7:1: connection refused: dial tcp: no such host",
                "failed to connect to the docker API at ...: no such host",
            ),
            (
                "failed to connect to the docker API at unix:///x.sock: connect: some other reason",
                "failed to connect to the docker API at ...",
            ),
            (
                "Failed to initialize: unable to resolve docker endpoint: invalid bind address format: http://someone: secret",
                "Failed to initialize: unable to resolve docker endpoint: invalid bind address format: ...",
            ),
        ] {
            assert_eq!(plain_words(said).as_deref(), Some(quoted), "{said}");
        }
        // Nothing plain to quote: the message stands without it.
        for said in ["", "\n", "someone:pw1@127.0.0.1 refused", "WARNING: x"] {
            assert_eq!(plain_words(said), None, "{said}");
        }
        // A cause that the list does not know is one command away.
        for (said, cause) in [
            (
                "error during connect: Get \"http://x\": ssh: y",
                "error during connect: Get ...; docker version shows the rest",
            ),
            (
                "permission denied while trying to connect at unix:///x.sock",
                "permission denied while trying to connect at ...",
            ),
            (
                "failed at unix:///x.sock: connect: no such file or directory",
                "failed at ...: no such file or directory",
            ),
            (
                "Failed to initialize: protocol not available",
                "Failed to initialize: protocol not available",
            ),
        ] {
            assert_eq!(plain_cause(said).as_deref(), Some(cause), "{said}");
        }
    }

    #[test]
    fn engines_preserve_boundaries_guard_and_terminal() {
        let args = vec!["--".into(), "-id with spaces".into(), "$(literal)".into()];
        for rust in [false, true] {
            for terminal in [false, true] {
                let command = container_exec_for_engine(
                    "docker".as_ref(),
                    terminal,
                    "maintainer",
                    &args,
                    rust,
                );
                assert_eq!(command[2], if terminal { "-it" } else { "-i" });
                assert_eq!(command[4], "PSEUDOLIFE_DAEMON_EXEC=1");
                let index = if rust { 7 } else { 9 };
                assert_eq!(command[index], "maintainer");
                assert_eq!(command[index + 1..], args);
                assert_eq!(command[6], if rust { "pseudolife-mcp" } else { "python" });
            }
        }
    }
}
