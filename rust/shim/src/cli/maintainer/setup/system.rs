//! Bounded subprocess and HTTP seams for guided setup. No Python runtime.
use super::{Error, Result, SETUP};
use serde_json::Value;
use std::{ffi::OsString, path::PathBuf, process::Stdio, time::Duration};

pub(super) const CONTAINER: &str = "pseudolife-mcp-daemon";
/// The daemon's port, in its container and by default on the host.
pub(super) const PORT: u16 = 8765;
/// Every daemon image and Compose file of this project sets it.
const ENGINE_FILTER: &str = "label=org.pseudolife.engine";
#[derive(Clone, Debug)]
pub(super) enum Tier {
    Local,
    Docker(OsString, String),
}

/// `maintainer_setup.which(name)`, `program_lookup.find_program`: only an
/// absolute `PATH` directory, never the current directory.
pub(super) fn which(name: &str) -> Option<PathBuf> {
    crate::cli::program_lookup::find_program_path(name)
}

/// `expose_cli.find_tailscale()`: `which("tailscale")`, then the default
/// install location (a relative Program Files value is passed over).
pub(super) fn tailscale() -> Result<Option<PathBuf>> {
    if let Some(found) = which("tailscale") {
        return Ok(Some(found));
    }
    crate::cli::program_lookup::tailscale_install_location().map_err(|()| {
        Error::refused(
            "ProgramW6432 or ProgramFiles holds a value this command cannot read (text that is not UTF-8, or a bare share root such as \\\\server\\): set it to the Program Files folder (C:\\Program Files), then retry",
        )
    })
}

pub(super) struct Output {
    pub code: i32,
    pub out: String,
    pub err: String,
}
impl Output {
    pub fn detail(&self) -> String {
        self.err
            .lines()
            .find(|v| !v.trim().is_empty())
            .map(|v| v.trim().into())
            .unwrap_or_else(|| format!("exit {}", self.code))
    }
}
pub(super) async fn run(command: &[OsString], seconds: u64) -> Output {
    use tokio::io::AsyncReadExt;
    let mut child = tokio::process::Command::new(&command[0]);
    child
        .args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let Ok(mut child) = child.spawn() else {
        return Output {
            code: 127,
            out: String::new(),
            err: "could not start the requested program".into(),
        };
    };
    type Bytes = std::sync::Arc<std::sync::Mutex<Vec<u8>>>;
    fn read(
        mut source: impl tokio::io::AsyncRead + Unpin + Send + 'static,
        bytes: Bytes,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut chunk = [0u8; 8192];
            while let Ok(count) = source.read(&mut chunk).await {
                if count == 0 {
                    break;
                }
                bytes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend_from_slice(&chunk[..count]);
            }
        })
    }
    let out = Bytes::default();
    let err = Bytes::default();
    let mut stdout = read(child.stdout.take().unwrap(), out.clone());
    let mut stderr = read(child.stderr.take().unwrap(), err.clone());
    let result = tokio::time::timeout(Duration::from_secs(seconds), async {
        let status = child.wait().await;
        let _ = (&mut stdout).await;
        let _ = (&mut stderr).await;
        status
    })
    .await;
    let code = match result {
        Ok(Ok(status)) => status.code().unwrap_or(1),
        Ok(Err(_)) => 1,
        Err(_) => {
            // Preserve output already read, notably the tailnet admin enable
            // link printed before tailscale waits. Stop only this child.
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            tokio::task::yield_now().await;
            124
        }
    };
    stdout.abort();
    stderr.abort();
    let decode = |bytes: Bytes| {
        String::from_utf8_lossy(
            &bytes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .replace("\r\n", "\n")
        .replace('\r', "\n")
    };
    Output {
        code,
        out: decode(out),
        err: if code == 124 {
            format!("timed out after {seconds}s")
        } else {
            decode(err)
        },
    }
}

pub(super) async fn tier(selected: Option<&str>) -> Result<Tier> {
    let container = selected.unwrap_or(CONTAINER);
    let scoped_refusal = || {
        Error::refused(format!(
            "cannot read running container {container}; use docker ps to find the daemon, then run pseudolife-mcp maintainer setup --container <name>"
        ))
    };
    // The in-image helpers never inspect or recurse into Docker.
    if selected.is_none()
        && std::env::var_os("PSEUDOLIFE_DAEMON_EXEC").is_some_and(|v| !v.is_empty())
    {
        return Ok(Tier::Local);
    }
    let docker = std::env::var_os("PSEUDOLIFE_DOCKER")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "docker".into());
    if docker == "docker" && which("docker").is_none() {
        if selected.is_some() {
            return Err(scoped_refusal());
        }
        return Ok(Tier::Local);
    }
    let output = run(&scoped_inspect(&docker, container, false), 60).await;
    if output.code == 0 {
        if output.out.trim() != "true" {
            if selected.is_some() {
                return Err(scoped_refusal());
            }
            return Err(Error::refused(format!(
                "the daemon is stopped. Start it with `docker start {CONTAINER}`, then run `{SETUP}` again"
            )));
        }
        return Ok(Tier::Docker(docker, container.into()));
    }
    if selected.is_some() {
        return Err(scoped_refusal());
    }
    if format!("{}{}", output.out, output.err)
        .to_lowercase()
        .contains("no such")
    {
        return other_daemons(docker).await;
    }
    Err(Error::refused(format!(
        "docker did not answer ({}), so whether the daemon is the {CONTAINER} container cannot be told: start Docker (or run this as a user who can use it) and run this again",
        output.detail()
    )))
}
/// No container has the usual name: take the one that is a daemon under
/// another name, and never choose between two.
async fn other_daemons(docker: OsString) -> Result<Tier> {
    let command: Vec<OsString> = vec![
        docker.clone(),
        "ps".into(),
        "--filter".into(),
        ENGINE_FILTER.into(),
        "--format".into(),
        "{{.Names}}".into(),
    ];
    let output = run(&command, 60).await;
    let names: Vec<&str> = output
        .out
        .lines()
        .map(str::trim)
        .filter(|name| output.code == 0 && !name.is_empty())
        .collect();
    match names.as_slice() {
        [] => Ok(Tier::Local),
        [name] => Ok(Tier::Docker(docker, (*name).into())),
        names => Err(Error::refused(format!(
            "more than one daemon runs on this computer. Run the line for yours:{}",
            names
                .iter()
                .map(|name| format!("\n  {SETUP} --container {name}"))
                .collect::<String>()
        ))),
    }
}

/// The host port the daemon's container publishes, else the usual one.
pub(super) async fn published_port(tier: &Tier) -> u16 {
    let Tier::Docker(docker, container) = tier else {
        return PORT;
    };
    let mut command = scoped_inspect(docker, container, false);
    let format = command.len() - 2;
    command[format] = "{{json .NetworkSettings.Ports}}".into();
    let output = run(&command, 60).await;
    serde_json::from_str::<Value>(output.out.trim())
        .ok()
        .filter(|_| output.code == 0)
        .and_then(|ports| host_port(&ports))
        .unwrap_or(PORT)
}

/// `{"8765/tcp": [{"HostIp": "127.0.0.1", "HostPort": "8765"}]}`.
fn host_port(ports: &Value) -> Option<u16> {
    ports[format!("{PORT}/tcp")]
        .as_array()?
        .iter()
        .find_map(|binding| binding["HostPort"].as_str()?.parse().ok())
}

/// Nothing answers `/health`: the likely reason and the one next command.
pub(super) fn no_daemon(tier: &Tier, port: u16, resume: &str) -> Error {
    if let Tier::Docker(_, container) = tier {
        return Error::refused(format!(
            "the daemon ({container}) does not answer at http://127.0.0.1:{port}/health. If it was just started, wait a minute and run `{resume}` again; otherwise see `docker logs {container}`"
        ));
    }
    let elsewhere = std::env::var("PSEUDOLIFE_MCP_DAEMON_URL")
        .ok()
        .and_then(|url| reqwest::Url::parse(&url).ok())
        .and_then(|url| url.host_str().map(str::to_owned))
        .filter(|host| host != "localhost" && !host.starts_with("127.") && host != "[::1]");
    Error::refused(match elsewhere {
        Some(host) => format!(
            "no daemon answers on this computer (http://127.0.0.1:{port}/health). This computer uses the daemon on {host}: run `{resume}` there"
        ),
        None => format!(
            "no daemon answers on this computer (http://127.0.0.1:{port}/health). Run `{resume}` on the computer that runs the daemon; if that is this one, start the daemon first (or pass --port)"
        ),
    })
}

/// This environment's own bearer for the daemon on this port. A stored token
/// that names another daemon's address is none.
pub(super) fn own_token(port: u16) -> Option<String> {
    crate::credentials::CredentialProvider::from_environment(&format!("http://127.0.0.1:{port}"))
        .ok()
        .and_then(|provider| provider.snapshot().ok())
        .and_then(|snapshot| snapshot.token().map(str::to_owned))
}

/// Whether the daemon takes this bearer for the bank owner's, whose keys sign
/// in to the Console. Being admitted to the board is not enough for that. The
/// route that binds a key to a sign-in asks exactly this first and answers
/// 403 for anybody else; an empty body only asks. `None`: it cannot be told,
/// as with a daemon from before that route.
pub(super) async fn owner(port: u16, token: Option<&str>) -> Option<bool> {
    let reply = crate::cli::hook_http::call_json(
        &format!("http://127.0.0.1:{port}"),
        "/api/console/passkey-bind",
        Some(format!("Bearer {}", token?).as_bytes()),
        Some(b"{}"),
        Duration::from_secs(10),
        (Some(65_536), Some(65_536)),
    )
    .await
    .ok()?;
    match reply.status {
        403 => Some(false),
        // A challenge, or no key yet to put one to.
        200 | 409 => Some(true),
        _ => None,
    }
}

/// A one-time sign-in code for the link, as `pseudolife-mcp console` gets
/// one: with this environment's bearer, else with the one the daemon's
/// container was given, and with neither when it is known not to be the
/// owner's: a key made after such a sign-in would not sign the owner in.
/// `None`: the person signs in another way, and the key code still works.
/// Only the code is taken from an answer, never an address.
pub(super) async fn signin_code(tier: &Tier, port: u16) -> Option<String> {
    let url = format!("http://127.0.0.1:{port}");
    let token = own_token(port);
    if let Some(token) = token
        && owner(port, Some(&token)).await != Some(false)
    {
        let body = serde_json::json!({"origin": url}).to_string();
        let reply = crate::cli::hook_http::call_json(
            &url,
            "/api/console/link",
            Some(format!("Bearer {token}").as_bytes()),
            Some(body.as_bytes()),
            Duration::from_secs(10),
            (Some(65_536), Some(65_536)),
        )
        .await;
        if let Ok(reply) = reply
            && reply.status == 200
            && let Some(code) = link_code(&reply.body)
        {
            return Some(code);
        }
    }
    if matches!(tier, Tier::Local) {
        return None;
    }
    // An image from before `--host-owner` cannot tell: its bearer is used.
    if let Ok(answer) = host(tier, &["--host-owner"]).await
        && answer["owner"] == false
    {
        return None;
    }
    let output = run(
        &command(tier, &["console", "--no-open", "--json"]).ok()?,
        60,
    )
    .await;
    (output.code == 0)
        .then(|| link_code(output.out.trim().as_bytes()))
        .flatten()
}

/// `{"code": "ABCD-EFGH-JKMN", ...}`, in the daemon's own alphabet.
fn link_code(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let code = value["code"].as_str()?;
    (code.len() == 14
        && code
            .bytes()
            .all(|b| b == b'-' || b.is_ascii_digit() || b.is_ascii_uppercase()))
    .then(|| code.to_owned())
}

fn scoped_inspect(docker: &std::ffi::OsStr, container: &str, engine: bool) -> Vec<OsString> {
    let mut command = if engine {
        crate::pg::resolution::container_engine_inspect(docker)
    } else {
        crate::pg::resolution::container_inspect(docker)
    };
    *command.last_mut().expect("container inspect argument") = container.into();
    command
}

pub(super) fn command(tier: &Tier, args: &[&str]) -> Result<Vec<OsString>> {
    // Both image engines expose the same installed CLI. Setup's Rust path
    // never falls back to a Python interpreter, including on the host.
    let mut command = match tier {
        Tier::Local => vec![
            std::env::current_exe()
                .map_err(|_| Error::refused("cannot locate this CLI executable"))?
                .into_os_string(),
        ],
        Tier::Docker(docker, container) => vec![
            docker.clone(),
            "exec".into(),
            "-e".into(),
            "PSEUDOLIFE_DAEMON_EXEC=1".into(),
            container.into(),
            "pseudolife-mcp".into(),
        ],
    };
    command.extend(args.iter().map(OsString::from));
    Ok(command)
}

pub(super) async fn host(tier: &Tier, args: &[&str]) -> Result<Value> {
    let reading = args[0] == "--host-state";
    let doing = match args[0] {
        "--host-state" => "reading the daemon's config",
        "--host-reject" => "removing the key",
        "--host-owner" => "asking who the owner is",
        _ => "writing the daemon's config",
    };
    let code = if reading { 4 } else { 5 };
    if matches!(tier, Tier::Local) {
        return super::host(args).await.map_err(|error| {
            let refused = if reading { "" } else { "refused: " };
            Error::new(format!("{doing} failed: {refused}{error}"), code)
        });
    }
    let Tier::Docker(docker, container) = tier else {
        unreachable!()
    };
    let engine = run(&scoped_inspect(docker, container, true), 60).await;
    let invocation = if engine.code == 0 && engine.out.trim() == "rust" {
        command(tier, &[&["maintainer", "setup"][..], args].concat())?
    } else {
        // Older and explicitly Python images expose the internal Python
        // helper, whose subcommands predate the native --host-* flags.
        let mut command = vec![
            docker.clone(),
            "exec".into(),
            container.into(),
            "python".into(),
            "-m".into(),
            "pseudolife_memory.maintainer_setup".into(),
            args[0].trim_start_matches("--host-").into(),
        ];
        command.extend(args[1..].iter().map(OsString::from));
        command
    };
    let output = run(&invocation, 120).await;
    if output.code != 0 {
        return Err(Error::new(
            format!("{doing} failed: {}", output.detail()),
            code,
        ));
    }
    let value: Value =
        serde_json::from_str(output.out.lines().last().unwrap_or("")).map_err(|_| {
            Error::refused("the daemon's environment answered something that is not JSON")
        })?;
    if !value.is_object() {
        return Err(Error::refused(
            "the daemon's environment answered an unexpected shape",
        ));
    }
    Ok(value)
}

/// The status and the body; the body of an error is not read, so it is null.
pub(super) async fn get(url: &str, path: &str, token: Option<&str>) -> Option<(u16, Value)> {
    let authorization = token.map(|v| format!("Bearer {v}"));
    let reply = crate::cli::hook_http::get(
        url,
        path,
        authorization.as_deref().map(str::as_bytes),
        Duration::from_secs(if path == "/health" { 3 } else { 2 }),
        false,
    )
    .await?;
    let body = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    Some((reply.status, body))
}
pub(super) async fn health(port: u16) -> Option<Value> {
    get(&format!("http://127.0.0.1:{port}"), "/health", None)
        .await
        .filter(|(status, _)| !(300..400).contains(status))
        .map(|(_, v)| v)
        .filter(Value::is_object)
}
pub(super) async fn running_name(port: u16) -> Option<(String, String)> {
    let url = format!("http://127.0.0.1:{port}");
    let provider = crate::credentials::CredentialProvider::from_environment(&url).ok()?;
    let snapshot = provider.snapshot().ok()?;
    let token = snapshot.token()?;
    let (status, value) = get(&url, "/api/maintainer", Some(token)).await?;
    if status == 200 {
        return Some((
            value["rp_id"].as_str().unwrap_or("").into(),
            value["origin"].as_str().unwrap_or("").into(),
        ));
    }
    // The daemon has no address yet (`maintainer_https_required`).
    (status == 409).then(Default::default)
}

pub(super) async fn restart(tier: &Tier, port: u16, resume: &str) -> Result<()> {
    let Tier::Docker(docker, container) = tier else {
        return Ok(());
    };
    let output = run(&[docker.clone(), "restart".into(), container.into()], 300).await;
    if output.code != 0 {
        return Err(Error::new(
            format!(
                "the daemon restart failed ({}); the config is written: run `docker restart {container}`, then `{resume}` again",
                output.detail()
            ),
            5,
        ));
    }
    println!("restarted the daemon; waiting for it to answer...");
    // Matches the oracle's design bound: a cold embedder loads before health.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    loop {
        if health(port).await.is_some_and(|v| v["status"] == "ok") {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::new(
                format!(
                    "the daemon did not report healthy within 180 s of its restart: check `docker logs {container}`, then run `{resume}` again"
                ),
                5,
            ));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_published_port_and_the_code_are_read_strictly() {
        let ports = serde_json::json!({"8765/tcp": [{"HostIp": "127.0.0.1", "HostPort": "9001"}]});
        assert_eq!(host_port(&ports), Some(9001));
        for ports in [
            serde_json::json!({"8765/tcp": null}),
            serde_json::json!({"5432/tcp": [{"HostPort": "5433"}]}),
            serde_json::json!(null),
        ] {
            assert_eq!(host_port(&ports), None);
        }
        assert_eq!(
            link_code(br#"{"code":"ABCD-EFGH-JKMN","url":"https://elsewhere.example"}"#).as_deref(),
            Some("ABCD-EFGH-JKMN")
        );
        for body in [
            &br#"{"code":"ABCD-EFGH-JKMN&key=X"}"#[..],
            br#"{"code":"abcd-efgh-jkmn"}"#,
            br#"{"error":"unauthorized"}"#,
            b"",
        ] {
            assert_eq!(link_code(body), None);
        }
    }
    #[test]
    fn timeout_output_fixture() {
        let name = "cli::maintainer::setup::system::tests::timeout_output_fixture";
        let args: Vec<_> = std::env::args().collect();
        if !args.windows(2).any(|v| v[0] == "--exact" && v[1] == name) {
            return;
        }
        println!("https://login.tailscale.com/fixture-enable");
        std::thread::sleep(Duration::from_secs(60));
    }
    #[tokio::test]
    async fn timeout_preserves_the_enable_link_and_reaps_its_child() {
        let command = vec![
            std::env::current_exe().unwrap().into_os_string(),
            "--exact".into(),
            "cli::maintainer::setup::system::tests::timeout_output_fixture".into(),
            "--nocapture".into(),
        ];
        let output = run(&command, 2).await;
        assert_eq!(output.code, 124);
        assert!(
            output
                .out
                .contains("https://login.tailscale.com/fixture-enable")
        );
        assert_eq!(output.err, "timed out after 2s");
    }
}
