//! Native guided host setup and private in-image helpers for maintainer passkeys.
macro_rules! println {
    ($($argument:tt)*) => { crate::cli::maintainer::setup::line(format_args!($($argument)*)) };
}
mod config;
mod keys;
mod prompt;
mod system;
mod tailnet;

/// The least-privilege fix for a refused Tailscale serve, shared with
/// `expose` so both commands word it once.
pub(crate) use tailnet::permission_fix as tailscale_permission_fix;

use crate::pg;
use prompt::{Answer, Terminal, interactive};
use serde_json::{Value, json};
use std::ffi::OsString;
use system::Tier;

const SETUP: &str = "pseudolife-mcp maintainer setup";
/// The command that goes on from here: it names a container or a port only
/// when it would not find them again by itself.
fn setup_command(container: Option<&str>, port: Option<u16>) -> String {
    let mut command = SETUP.to_owned();
    if let Some(container) = container.filter(|name| *name != system::CONTAINER) {
        command.push_str(&format!(" --container {container}"));
    }
    if let Some(port) = port.filter(|port| *port != system::PORT) {
        command.push_str(&format!(" --port {port}"));
    }
    command
}
static OUTPUT_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn line(arguments: std::fmt::Arguments<'_>) {
    if super::print(&format!("{arguments}\n")).is_err() {
        OUTPUT_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}
#[derive(Debug)]
struct Error {
    message: String,
    code: u8,
}
impl Error {
    fn new(message: impl Into<String>, code: u8) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
    fn refused(message: impl Into<String>) -> Self {
        Self::new(message, 4)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
type Result<T> = std::result::Result<T, Error>;
#[derive(Default)]
struct Args {
    local: bool,
    /// `None`: found by itself (the container's published port, else 8765).
    port: Option<u16>,
    https_port: u16,
    yes: bool,
    check: bool,
    replace: bool,
    container: Option<String>,
}
impl Args {
    fn resume(&self) -> String {
        setup_command(self.container.as_deref(), self.port)
    }
}
fn parse(values: &[String]) -> Result<Args> {
    let mut args = Args {
        https_port: 8443,
        ..Default::default()
    };
    let mut values = values.iter();
    while let Some(value) = values.next() {
        let (flag, inline) = value
            .split_once('=')
            .map_or((value.as_str(), None), |(a, b)| (a, Some(b)));
        match (flag, inline) {
            ("--local", None) => args.local = true,
            ("--yes", None) => args.yes = true,
            ("--check", None) => args.check = true,
            ("--replace", None) => args.replace = true,
            ("--container", _) => {
                let value = inline
                    .or_else(|| values.next().map(String::as_str))
                    .unwrap_or("");
                if value.is_empty()
                    || !value.as_bytes()[0].is_ascii_alphanumeric()
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                {
                    return Err(Error::new(
                        "argument --container: use docker ps to find the daemon, then pass --container <name>",
                        2,
                    ));
                }
                args.container = Some(value.into());
            }
            ("--port" | "--https-port", _) => {
                let value = inline
                    .or_else(|| values.next().map(String::as_str))
                    .ok_or_else(|| {
                        Error::new(format!("argument {flag}: expected one argument"), 2)
                    })?;
                let port = value
                    .parse::<u16>()
                    .ok()
                    .filter(|v| *v > 0)
                    .ok_or_else(|| {
                        Error::new(
                            format!("argument {flag}: port must be a whole number from 1 to 65535"),
                            2,
                        )
                    })?;
                if flag == "--port" {
                    args.port = Some(port);
                } else {
                    args.https_port = port;
                }
            }
            _ => return Err(Error::new(format!("unrecognized arguments: {value}"), 2)),
        }
    }
    Ok(args)
}
async fn consent(args: &Args, terminal: &mut Terminal) -> Result<()> {
    if args.yes {
        return Ok(());
    }
    if !interactive() {
        return Err(Error::new(
            "no terminal to confirm on: run this in a terminal, or rerun with --yes",
            2,
        ));
    }
    match terminal.ask("Make these changes? [y/N]: ").await {
        Ok(Answer::Line(line)) if matches!(line.to_lowercase().as_str(), "y" | "yes") => Ok(()),
        Ok(_) => Err(Error::new("declined; nothing changed", 2)),
        Err(error) => Err(Error::new(
            format!(
                "this terminal cannot ask ({error}); nothing changed: run this in another terminal, or rerun with --yes"
            ),
            2,
        )),
    }
}

/// Called by the parent maintainer dispatcher with the arguments after `setup`.
/// `--host-state` and `--host-write` are the environment boundary used by
/// `docker exec ... pseudolife-mcp maintainer setup ...`.
pub fn run(values: Vec<OsString>) -> u8 {
    std::thread::spawn(move || run_inner(values))
        .join()
        .unwrap_or(4)
}
fn run_inner(values: Vec<OsString>) -> u8 {
    let Some(values) = values
        .into_iter()
        .map(|v| v.into_string().ok())
        .collect::<Option<Vec<_>>>()
    else {
        return 2;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return 4;
    };
    let resume = parse(&values).map_or_else(|_| SETUP.into(), |args| args.resume());
    let waiting = keys::Waiting::default();
    let result = runtime.block_on(async {
        tokio::select! {
            result = entry(&values, waiting.clone()) => result,
            _ = tokio::signal::ctrl_c() => {
                crate::stderrln!("");
                let label = waiting.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                let left = match label {
                    Some(label) => format!("nothing was decided: {label:?} still waits"),
                    None => "what was done stays done".into(),
                };
                Err(Error::new(format!("stopped; {left}. Go on, today or later, with `{resume}`"), 130))
            }
        }
    });
    // An interrupted prompt's blocking read must not hold process exit.
    runtime.shutdown_background();
    if OUTPUT_FAILED.load(std::sync::atomic::Ordering::Relaxed) {
        return 120;
    }
    match result {
        Ok(code) => code,
        Err(error) => {
            if values.first().is_some_and(|v| v.starts_with("--host-")) {
                crate::stderrln!("refused: {error}");
            } else {
                crate::stderrln!("maintainer setup: {error}");
            }
            error.code
        }
    }
}

async fn entry(values: &[String], waiting: keys::Waiting) -> Result<u8> {
    if values.first().is_some_and(|v| v.starts_with("--host-")) {
        let refs: Vec<_> = values.iter().map(String::as_str).collect();
        let value = host(&refs).await?;
        println!("{}", value);
        return Ok(0);
    }
    if values.iter().any(|v| matches!(v.as_str(), "-h" | "--help")) {
        return Ok(
            if super::print(&include_str!("help.txt").replace("\r\n", "\n")).is_ok() {
                0
            } else {
                120
            },
        );
    }
    let args = parse(values)?;
    if args.check {
        let state = match system::tier(args.container.as_deref()).await {
            Ok(tier) => system::host(&tier, &["--host-state"]).await.ok(),
            Err(error) if args.container.is_some() => return Err(Error::new(error.message, 2)),
            Err(_) => None,
        };
        let (code, text): (u8, String) = match state {
            None => (2, "could not read the daemon's state".into()),
            Some(state) if !state["problem"].is_null() => (1, "not set up".into()),
            Some(state) => match keys::Keys::read(&state) {
                None => (2, "could not read the daemon's state".into()),
                Some(keys) if keys.any_active() => (0, "in place".into()),
                Some(keys) => (
                    1,
                    keys.waiting().map_or_else(
                        || "not set up".into(),
                        |key| format!("{}; run {}", keys::waiting_line(key), args.resume()),
                    ),
                ),
            },
        };
        println!("maintainer passkeys: {text}");
        return Ok(code);
    }
    setup(args, waiting).await
}

async fn host(args: &[&str]) -> Result<Value> {
    match args {
        ["--host-state"] => {
            let path = config::path(false)?;
            let data = config::read(&path, false)?;
            let section = &data["coordination"]["maintainer"];
            let rp = section.get("rp_id").unwrap_or(&Value::Null);
            let origin = section.get("origin").unwrap_or(&Value::Null);
            let rp = if rp.is_null() && section.get("rp_id").is_none() {
                json!("")
            } else {
                rp.clone()
            };
            let origin = if origin.is_null() && section.get("origin").is_none() {
                json!("")
            } else {
                origin.clone()
            };
            let problem = match (rp.as_str(), origin.as_str()) {
                (Some(rp), Some(origin)) => {
                    config::rate_limit_problem(section).or_else(|| config::problem(rp, origin))
                }
                _ => Some("coordination.maintainer.rp_id and .origin must be strings".into()),
            };
            let (keys, codes, error) = match keys().await {
                Ok((keys, codes)) => (Some(keys), Some(codes), None),
                Err(e) => (None, None, Some(e.message)),
            };
            Ok(
                json!({"config_path":path,"rp_id":rp,"origin":origin,"problem":problem,"keys":keys,"codes":codes,"keys_error":error}),
            )
        }
        // Whether this environment's own bearer may make a key that signs in.
        ["--host-owner"] => {
            let token = system::own_token(system::PORT);
            let owner = system::owner(system::PORT, token.as_deref()).await;
            Ok(json!({"owner": owner}))
        }
        // Remove a key only while it waits for its owner's answer.
        ["--host-reject", prefix] => {
            let mut session = session().await?;
            let removed = super::bank::reject(&mut session, prefix).await;
            let _ = session.close().await;
            removed
                .map(|removed| json!({"removed": removed}))
                .map_err(Error::refused)
        }
        ["--host-write", rp, origin] => {
            refuse_lite()?;
            config::write(rp, origin)
        }
        _ => Err(Error::new(
            "usage: pseudolife-mcp maintainer setup --host-state | --host-write <rp_id> <origin> | --host-owner | --host-reject <prefix>",
            2,
        )),
    }
}

async fn session() -> Result<pg::Session> {
    let (data, _) = config::data_dir()?;
    let dsn = if let Some(value) = std::env::var("PSEUDOLIFE_MCP_DATABASE_URL")
        .ok()
        .filter(|v| !v.is_empty())
    {
        value
    } else if crate::cli::retired::is_lite_bank(&data) {
        return Err(lite_refusal(&data));
    } else {
        return Err(Error::refused("NoBank"));
    };
    let dsn = pg::Dsn::parse(&dsn).map_err(|_| Error::refused("OperationalError"))?;
    tokio::time::timeout(std::time::Duration::from_secs(5), pg::Session::open(&dsn))
        .await
        .map_err(|_| Error::refused("OperationalError"))?
        .map_err(|_| Error::refused("OperationalError"))
}

/// The keys, and the unused one-time codes by the start of their hash (never
/// a code: the bank holds none).
async fn keys() -> Result<(Value, Value)> {
    let session = session().await?;
    async {
        let present: bool = session.client().query_one(
            "SELECT to_regclass('public.maintainer_passkeys') IS NOT NULL", &[]
        ).await.map_err(bank_error)?.try_get(0).map_err(bank_error)?;
        if !present {
            return Err(Error::refused("this bank has no maintainer tables yet (schema older than v54); start a v54 daemon once to create them"));
        }
        // `signs_in_as` came with v59: read through the row, so a bank before
        // it answers null instead of failing.
        let rows = session.client().query(
            "SELECT credential_id,label,state,created_at,active_from,last_used_at,\
             to_jsonb(k) ? 'signs_in_as', to_jsonb(k)->>'signs_in_as' \
             FROM maintainer_passkeys k ORDER BY created_at,credential_id", &[]
        ).await.map_err(bank_error)?;
        let mut keys = Vec::new();
        for row in rows {
            let id: String = row.try_get(0).map_err(bank_error)?;
            let label: String = row.try_get(1).map_err(bank_error)?;
            let state: String = row.try_get(2).map_err(bank_error)?;
            let time = |column: usize| row.try_get::<_, Option<f64>>(column).map_err(bank_error);
            let known: bool = row.try_get(6).map_err(bank_error)?;
            let principal: Option<String> = row.try_get(7).map_err(bank_error)?;
            keys.push(json!({
                "prefix": super::display::key_prefix(&id), "label": label, "state": state,
                "created_at": time(3)?, "active_from": time(4)?, "last_used_at": time(5)?,
                "signs_in": known.then(|| principal.is_some_and(|p| !p.is_empty())),
            }));
        }
        let mut codes = Vec::new();
        for row in session.client().query(
            "SELECT code_hash,failed_attempts FROM maintainer_bootstrap WHERE used_at IS NULL ORDER BY expires_at", &[]
        ).await.map_err(bank_error)? {
            let hash: String = row.try_get(0).map_err(bank_error)?;
            let failed: i32 = row.try_get(1).map_err(bank_error)?;
            codes.push(json!({"id": keys::code_id(&hash), "failed_attempts": failed}));
        }
        let _ = session.close().await;
        Ok((json!(keys), json!(codes)))
    }.await
}

fn lite_refusal(data: &std::path::Path) -> Error {
    Error::refused(crate::cli::retired::lite_bank_refusal(data))
}

fn refuse_lite() -> Result<()> {
    if std::env::var_os("PSEUDOLIFE_MCP_DATABASE_URL").is_some_and(|v| !v.is_empty()) {
        return Ok(());
    }
    let data = config::data_dir()?.0;
    if crate::cli::retired::is_lite_bank(&data) {
        return Err(lite_refusal(&data));
    }
    Ok(())
}

fn bank_error(error: tokio_postgres::Error) -> Error {
    Error::refused(
        error
            .code()
            .map(|code| super::sqlstate::class_name(code.code()))
            .unwrap_or("OperationalError"),
    )
}

async fn setup(args: Args, waiting: keys::Waiting) -> Result<u8> {
    let resume = args.resume();
    let tier = system::tier(args.container.as_deref()).await?;
    let port = match args.port {
        Some(port) => port,
        None => system::published_port(&tier).await,
    };
    let url = format!("http://127.0.0.1:{port}");
    let answer = system::health(port)
        .await
        .ok_or_else(|| system::no_daemon(&tier, port, &resume))?;
    if answer["auth"] != true {
        return Err(Error::refused(format!(
            "the daemon at {url} does not report \"auth\": true; maintainer passkeys need a daemon that requires a bearer token (an install without --no-token, or PSEUDOLIFE_MCP_TOKEN(S) in its environment)"
        )));
    }
    let mut terminal = Terminal::new();
    if matches!(tier, Tier::Local) {
        refuse_lite()?;
    }
    let state = system::host(&tier, &["--host-state"]).await?;
    let configured = state["problem"].is_null();
    let ts = if configured {
        if state["origin"]
            .as_str()
            .unwrap_or("")
            .starts_with("https://")
        {
            tailnet::detect().await.ok().flatten()
        } else {
            None
        }
    } else if args.local {
        None
    } else {
        tailnet::detect().await?
    };
    let (rp, origin) = if configured {
        (
            state["rp_id"].as_str().unwrap_or("").into(),
            state["origin"].as_str().unwrap_or("").into(),
        )
    } else {
        tailnet::choose(&args, port, ts.as_ref())?
    };
    let mut plan = Vec::new();
    let mut serve = None;
    if origin.starts_with("https://")
        && let Some(ts) = &ts
        && ts.dns == rp
    {
        let https = reqwest::Url::parse(&origin)
            .ok()
            .and_then(|u| u.port_or_known_default())
            .unwrap_or(443);
        let config = tailnet::configuration(ts).await?;
        let (served, detail) = tailnet::state(&config, https, &rp, port);
        if served == "foreign" {
            return Err(Error::refused(if configured {
                format!(
                    "tailnet port {https} serves {}, not this daemon: the Console at {origin} may not reach it. Fix the serve yourself",
                    detail.unwrap_or_default()
                )
            } else {
                format!(
                    "tailnet port {https} already serves {}; setup never replaces another serve. Remove it yourself, or pass --https-port for a free port",
                    detail.unwrap_or_default()
                )
            }));
        }
        if served == "none" {
            serve = Some(https);
            plan.push(format!(
                "run      tailscale serve --bg --https={https} http://127.0.0.1:{port}"
            ));
        }
    }
    let write = !configured;
    if write {
        if state["problem"] != "unset" {
            plan.push(format!(
                "replace  the daemon's coordination.maintainer ({})",
                state["problem"].as_str().unwrap_or("invalid")
            ));
        }
        plan.push(format!("write    coordination.maintainer rp_id {rp}, origin {origin} into {} (a backup beside it)",state["config_path"].as_str().unwrap_or("")));
    }
    let loaded = if configured {
        system::running_name(port).await
    } else {
        None
    };
    // Without a bearer only `/health` tells: a daemon that has the board on
    // and offers no key sign-in was started before the address was written.
    let unread = configured
        && answer["coordination"]["enabled"] == true
        && answer["console_signin"]["link"] == true
        && answer["console_signin"]["passkey"] == false;
    let restart = write || unread || loaded.is_some_and(|v| v != (rp.clone(), origin.clone()));
    if restart && matches!(tier, Tier::Docker(..)) {
        plan.push(format!(
            "restart  the daemon container ({}) so it reads them",
            match &tier {
                Tier::Docker(_, container) => container.as_str(),
                Tier::Local => unreachable!(),
            }
        ));
    }
    if origin.starts_with("http://localhost") {
        println!("Address: {origin} (keys work only in a browser on this computer)");
    }
    if !plan.is_empty() {
        println!("Keys need one fixed address for the Console. This will:");
        for line in &plan {
            println!("  {line}");
        }
        consent(&args, &mut terminal).await?;
        if let (Some(https), Some(ts)) = (serve, &ts) {
            tailnet::serve(ts, https, port).await?;
        }
        if write {
            let written = match system::host(&tier, &["--host-write", &rp, &origin]).await {
                Ok(written) => written,
                Err(error) => {
                    if let (Some(https), Some(ts)) = (serve, &ts) {
                        if tailnet::off(ts, https).await {
                            println!("took the new serve on port {https} back off");
                        } else {
                            crate::stderrln!(
                                "maintainer setup: the config write failed and the new serve remains; run `tailscale serve --https={https} off` yourself"
                            );
                        }
                    }
                    return Err(error);
                }
            };
            println!(
                "wrote {}{}",
                written["config_path"].as_str().unwrap_or(""),
                written["backup"]
                    .as_str()
                    .map(|v| format!(" (previous: {v})"))
                    .unwrap_or_default()
            );
        }
        if restart && matches!(tier, Tier::Docker(..)) {
            system::restart(&tier, port, &resume).await?;
        }
    }
    if restart && matches!(tier, Tier::Local) {
        println!(
            "Restart the daemon so it reads the address (stop it and start it again the way it was started), then run `{resume}` again to make your key."
        );
        return Ok(if write { 0 } else { 4 });
    }
    let mut session = keys::Session {
        tier,
        origin,
        port,
        resume,
        waiting,
        terminal,
    };
    let keys = keys::Keys::read(&state).ok_or_else(|| session.unreadable(&state))?;
    session.run(keys, args.replace, plan.is_empty()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn yes_only_consents_to_host_changes() {
        let args = parse(&["--yes".into(), "--local".into(), "--https-port=443".into()]).unwrap();
        assert!(args.yes);
        assert_eq!(args.https_port, 443);
        assert_eq!(args.port, None);
        assert_eq!(args.resume(), SETUP);
        let args = parse(&["--port=9000".into(), "--container=second".into()]).unwrap();
        assert_eq!(
            args.resume(),
            format!("{SETUP} --container second --port 9000")
        );
        for value in ["0", "65536", "bad"] {
            assert!(parse(&["--port".into(), value.into()]).is_err());
        }
    }
}
