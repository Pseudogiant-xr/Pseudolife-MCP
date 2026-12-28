//! Read the install-managed connection for shell commands inside Codex.
use crate::credentials::CredentialProvider;
use crate::setup::codex::{self, FILE_KEY, SetupError, TOKEN_KEY, URL_KEY};
use std::{ffi::OsString, path::PathBuf};

/// Only additions are retained; ambient credentials are never copied here.
#[derive(Debug, Default)]
pub(super) struct Environment(Vec<(String, String)>);

impl Environment {
    pub(super) fn additions(&self) -> &[(String, String)] {
        &self.0
    }

    pub(super) fn lookup(&self, key: &str) -> Option<OsString> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| OsString::from(value))
            .or_else(|| std::env::var_os(key))
    }

    pub(super) fn daemon_url(&self) -> Result<String, &'static str> {
        crate::daemon_url::validate(
            &self
                .lookup(URL_KEY)
                .and_then(|value| value.into_string().ok())
                .unwrap_or_else(|| crate::daemon_url::DEFAULT_URL.to_owned()),
        )
    }

    pub(super) fn discover(mode: &str, arguments: &[String]) -> Result<Self, SetupError> {
        discover_from(mode, arguments, |key| std::env::var_os(key))
    }
}

fn discover_from(
    mode: &str,
    arguments: &[String],
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Result<Environment, SetupError> {
    if !selected(mode, arguments) {
        return Ok(Environment::default());
    }
    from_lookup(lookup)
}

fn selected(mode: &str, arguments: &[String]) -> bool {
    let flags = || arguments.iter().take_while(|value| value.as_str() != "--");
    if flags().any(|value| matches!(value.as_str(), "--help" | "-h")) {
        return false;
    }
    match mode {
        "lease"
            if arguments.first().is_some_and(|action| {
                matches!(
                    action.as_str(),
                    "break" | "conductor" | "delegate" | "designate"
                )
            }) =>
        {
            false
        }
        "lease" => !flags().any(|value| value == "--no-board"),
        "doctor" => !flags().any(|value| value == "--disposable-proof"),
        _ => false,
    }
}

fn conflict(file: bool, reason: &str, literal: Option<&str>) -> SetupError {
    use crate::extractor_shim::restart::quoted_command;
    let key = if file { FILE_KEY } else { TOKEN_KEY };
    // PATH may still name the pre-upgrade client. Quote both the command
    // and the PowerShell script that carries it into the child process.
    let program = std::env::current_exe()
        .ok()
        .and_then(|path| path.into_os_string().into_string().ok())
        .filter(|path| !path.contains(char::is_control) && !path.contains('`'))
        .filter(|path| !literal.is_some_and(|v| !v.is_empty() && path.contains(v)))
        .unwrap_or_else(|| "pseudolife-mcp".into());
    let doctor = quoted_command(&[program, "doctor".into()]);
    let test = if cfg!(windows) {
        let script = format!(
            "Remove-Item Env:{FILE_KEY},Env:{TOKEN_KEY} -ErrorAction SilentlyContinue; {doctor}"
        );
        let command = quoted_command(&[
            "powershell.exe".into(),
            "-NoProfile".into(),
            "-Command".into(),
            script,
        ]);
        format!(
            "In PowerShell, test the saved connection in a child process with `{command}`. If it works, check the Windows User environment and the launching app for an outdated override. Restart the app after correcting it."
        )
    } else {
        format!(
            "Test the saved connection with `env -u {FILE_KEY} -u {TOKEN_KEY} {doctor}`. If it works, check your shell profile and the launching app for an outdated override."
        )
    };
    SetupError::detail(format!(
        "The active {key} {reason}. {test} If the override is intentional, use its matching daemon. Set PSEUDOLIFE_MCP_DAEMON_URL to the intended daemon and retry."
    ))
}

/// The daemon's address this client itself uses, when it is on another
/// computer as far as the address shows: `PSEUDOLIFE_MCP_DAEMON_URL`, or in a
/// Codex shell without it the saved connection's, with a host that is not
/// loopback. `None` for no address, one the client would refuse, a saved
/// connection that cannot be read and a loopback address (a tunnel's
/// included), which prove nothing. Only the address is read, so a problem
/// with the credentials never stops a command that needs none.
///
/// The computer the daemon runs on can be configured with its own network
/// address, so this alone does not prove that the bank is elsewhere.
pub(super) fn remote_daemon() -> Option<String> {
    remote_from(|key| std::env::var_os(key))
}

fn remote_from(lookup: impl Fn(&str) -> Option<OsString>) -> Option<String> {
    let url = match lookup(URL_KEY) {
        Some(url) => url.into_string().ok()?,
        None => saved_connection(&lookup).ok()??.0,
    };
    crate::daemon_url::validate(&url)
        .ok()
        .filter(|url| !crate::daemon_url::is_loopback(url) && !leads_back_here(url))
}

/// Whether the HTTP client would turn the host of `url` into an address of
/// this computer that [`crate::daemon_url::is_loopback`] does not read as
/// one: another spelling of loopback (`127.1`, `0x7f000001`, `localhost.`)
/// or the unspecified address, which connects to the computer itself.
fn leads_back_here(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| {
        url.host_str().is_some_and(|host| {
            let host = host.trim_end_matches('.');
            matches!(host, "0.0.0.0" | "[::]")
                || crate::daemon_url::is_loopback(&format!("http://{host}"))
        })
    })
}

/// In a Codex shell, the address and token file its setup saved.
fn saved_connection(
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<(String, String)>, SetupError> {
    let truthy = |key| lookup(key).is_some_and(|value| !value.is_empty());
    if !(truthy("CODEX_SESSION_ID") || truthy("CODEX_THREAD_ID")) {
        return Ok(None);
    }
    let home = lookup("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("~/.codex"));
    let home = crate::credentials::expand_user(&home)
        .map_err(|_| SetupError("The Codex configuration path is invalid."))?;
    codex::read_connection(&codex::connection_path(&home))
}

fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Environment, SetupError> {
    let truthy = |key| lookup(key).is_some_and(|value| !value.is_empty());
    if lookup(URL_KEY).is_some() {
        return Ok(Environment::default());
    }
    let Some((url, token_file)) = saved_connection(&lookup)? else {
        return Ok(Environment::default());
    };
    let url = codex::validated_daemon_url(&url)?;
    let mut additions = vec![(URL_KEY.to_owned(), url.clone())];
    let file = lookup(FILE_KEY).is_some();
    if file || truthy(TOKEN_KEY) {
        let problem = |reason| {
            conflict(
                file,
                reason,
                lookup(TOKEN_KEY).as_deref().and_then(|v| v.to_str()),
            )
        };
        let unmatched = || problem("could not be matched to the saved Codex connection");
        // The exported credential is the one that goes to the saved address.
        let provider = CredentialProvider::from_lookup(&url, &lookup).map_err(|_| unmatched())?;
        if let Some(refusal) = provider.address_refusal() {
            return Err(SetupError::detail(format!(
                "The active {FILE_KEY} cannot be used with the saved Codex connection: {refusal}"
            )));
        }
        let ambient = provider.snapshot().map_err(|_| unmatched())?;
        let saved = if token_file.is_empty() {
            None
        } else {
            CredentialProvider::new(None, Some(PathBuf::from(&token_file)))
                .and_then(|provider| provider.snapshot())
                .map_err(|_| unmatched())?
                .token()
                .map(str::to_owned)
        };
        if !ambient.token().zip(saved.as_deref()).is_some_and(|(a, b)| {
            crate::board::identity::constant_time_equal(a.as_bytes(), b.as_bytes())
        }) {
            return Err(problem("differs from the saved Codex connection"));
        }
    } else if !token_file.is_empty() {
        additions.push((FILE_KEY.to_owned(), token_file));
    } else {
        additions.push((TOKEN_KEY.to_owned(), String::new()));
    }
    Ok(Environment(additions))
}

#[cfg(test)]
#[path = "host_connection_tests.rs"]
mod tests;
