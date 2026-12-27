//! Codex's two places: the registration in the user's `config.toml`, and the
//! saved connection its hooks use. `connect` and the installers change both
//! in one transaction (`setup::codex::apply_replace_detailed`); here each is
//! read and changed alone, because each is a whole pair of its own.
//!
//! The registration is read from `config.toml` itself, which is the user's
//! layer and needs no Codex on PATH. It is only written through Codex's own
//! versioned interface, which refuses a file that changed in the meantime and
//! shows whether a project or managed layer decides a setting.
use super::{
    Entry, FILE_KEY, Found, Kind, Pair, Replaced, SERVER, Setting, TOKEN_KEY, URL_KEY, Whole,
};
use crate::runtime::registrations;
use crate::setup::codex::{self, Rpc, SetupError};
use crate::setup::files;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// A private scratch directory used as the app-server's working directory,
/// so no project configuration layer applies. Removed on drop.
pub(in crate::cli) struct Neutral(pub PathBuf);
impl Neutral {
    pub fn new(prefix: &str) -> Result<Self, SetupError> {
        // Resolved first: macOS's temp folder sits below the /var symlink,
        // which the private-folder check refuses as a redirect.
        let temp = codex::resolved_path(&std::env::temp_dir())?;
        let path = temp.join(format!("{prefix}{}", uuid::Uuid::new_v4().simple()));
        crate::board::state::private_dir(&path).map_err(|_| {
            SetupError("A private temporary directory could not be created for Codex setup.")
        })?;
        Ok(Self(path))
    }
}
impl Drop for Neutral {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) async fn read_registration(home: &Path) -> Found {
    registration(home).unwrap_or_else(Found::Unreadable)
}

fn registration(home: &Path) -> Result<Found, String> {
    let path = home.join("config.toml");
    let Some(bytes) = registrations::read_optional(&path)? else {
        return Ok(Found::Nothing);
    };
    let broken = || format!("{} is not valid TOML", path.display());
    let text = std::str::from_utf8(&bytes).map_err(|_| broken())?;
    let data: toml::Value =
        toml::from_str(text.trim_start_matches('\u{feff}')).map_err(|_| broken())?;
    let Some(server) = data.get("mcp_servers").and_then(|all| all.get(SERVER)) else {
        return Ok(Found::Nothing);
    };
    let server = serde_json::to_value(server).map_err(|_| broken())?;
    Ok(Found::Entry(entry(&server)))
}

fn entry(server: &Value) -> Entry {
    let setting = |value: Option<&Value>| match value {
        None => Setting::Unset,
        Some(Value::String(text)) => Setting::Text(text.clone()),
        Some(_) => Setting::Other,
    };
    let mut found = Entry {
        kind: Kind::Other,
        url: Setting::Unset,
        file: Setting::Unset,
        literal: false,
        whole: Whole::Codex(Map::new()),
    };
    if server["command"].is_string() {
        let none = Map::new();
        let env = match server.get("env") {
            None => &none,
            Some(Value::Object(env)) => env,
            Some(_) => return found,
        };
        found.kind = Kind::Program;
        found.url = match setting(env.get(URL_KEY)) {
            // The one Codex's server connects to: nothing else reaches it.
            Setting::Unset if !server.as_object().is_some_and(codex::forwards_address) => {
                Setting::Text(crate::daemon_url::DEFAULT_URL.to_owned())
            }
            named => named,
        };
        found.file = setting(env.get(FILE_KEY));
        found.literal = env
            .get(TOKEN_KEY)
            .and_then(Value::as_str)
            .is_some_and(|token| !token.is_empty());
        found.whole = Whole::Codex(server.as_object().cloned().unwrap_or_default());
    } else if server.get("url").is_some() {
        found.kind = Kind::Http;
        found.whole = Whole::Codex(server.as_object().cloned().unwrap_or_default());
        found.url = setting(server.get("url"));
        found.literal = ["http_headers", "env_http_headers", "bearer_token_env_var"]
            .iter()
            .any(|key| server.get(*key).is_some());
    }
    found
}

/// The token the registration holds itself: as a setting, or in a header.
pub(super) fn token(server: &Map<String, Value>) -> Option<String> {
    let setting = server
        .get("env")
        .and_then(|env| env.get(TOKEN_KEY)?.as_str());
    if let Some(token) = setting {
        return Some(token.to_owned());
    }
    server
        .get("http_headers")?
        .as_object()?
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, header)| super::bearer(header.as_str()?))
}

pub(super) async fn replace_registration(
    home: &Path,
    expected: &Entry,
    new: &Pair,
) -> Result<Replaced, String> {
    let open = async {
        let executable = codex::resolve_codex()?;
        let cwd = Neutral::new("pseudolife-codex-entry-")?;
        let client = codex::Client::open(&executable, home, &cwd.0).await?;
        Ok::<_, SetupError>((client, cwd))
    };
    let (mut client, cwd) = open.await.map_err(|error| error.to_string())?;
    let done = replace_through(&mut client, home, &cwd.0, expected, new).await;
    // Codex works in that folder, so it ends before the folder goes.
    client.close().await;
    done
}

async fn replace_through(
    client: &mut impl Rpc,
    home: &Path,
    cwd: &Path,
    expected: &Entry,
    new: &Pair,
) -> Result<Replaced, String> {
    expected.changeable()?;
    let Whole::Codex(before) = &expected.whole else {
        return Err("Codex's registration has another form".into());
    };
    let set = [(URL_KEY, new.url.as_str()), (FILE_KEY, new.file.as_str())];
    let config = client
        .rpc("config/read", json!({"includeLayers": true, "cwd": cwd}))
        .await
        .map_err(|error| error.to_string())?;
    let Some(plan) =
        codex::plan_env(&config, home, before, &set).map_err(|error| error.to_string())?
    else {
        return Ok(Replaced::Changed);
    };
    plan.apply(client, cwd)
        .await
        .map(|written| Replaced::Done {
            backup: written.backup,
        })
        .map_err(|error| error.to_string())
}

pub(super) fn read_connection(home: &Path) -> Found {
    match codex::read_connection(&codex::connection_path(home)) {
        Err(why) => Found::Unreadable(why.to_string()),
        Ok(None) => Found::Nothing,
        Ok(Some((url, file))) => Found::Entry(Entry {
            kind: Kind::Settings,
            url: Setting::Text(url.clone()),
            // A connection to a bank without a token names no file.
            file: if file.is_empty() {
                Setting::Unset
            } else {
                Setting::Text(file.clone())
            },
            literal: false,
            whole: Whole::Connection(url, file),
        }),
    }
}

pub(super) fn replace_connection(
    home: &Path,
    expected: &Entry,
    new: &Pair,
) -> Result<Replaced, String> {
    expected.changeable()?;
    let Whole::Connection(url, file) = &expected.whole else {
        return Err("Codex's saved connection has another form".into());
    };
    if file.is_empty() {
        return Err("the entry was not changed: its bank takes no token".into());
    }
    let path = codex::connection_path(home);
    let text = |error: SetupError| error.to_string();
    // Only this client writes the file, and every writer holds this lock,
    // which lies beside the file that a linked `config.toml` leads to.
    let config = codex::resolved_path(&home.join("config.toml")).map_err(text)?;
    let _lock = files::TransactionLock::acquire(&config).map_err(text)?;
    let Some(held) = codex::read_connection(&path).map_err(text)? else {
        return Ok(Replaced::Changed);
    };
    if held == (new.url.clone(), new.file.clone()) {
        return Ok(Replaced::Done { backup: None });
    }
    if held != (url.clone(), file.clone()) {
        return Ok(Replaced::Changed);
    }
    let backup = files::backup(&path, &codex::connection_bytes(url, file)).map_err(text)?;
    files::publish_waiting(&path, &codex::connection_bytes(&new.url, &new.file), true)
        .map_err(text)?;
    Ok(Replaced::Done {
        backup: Some(backup),
    })
}

#[cfg(test)]
#[path = "codex_tests.rs"]
mod tests;
