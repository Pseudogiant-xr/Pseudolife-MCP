//! Codex's two places: the registration in the user's `config.toml`, and the
//! saved connection its hooks use. `connect` and the installers change both
//! in one transaction (`setup::codex::apply_replace_detailed`); here each is
//! read and changed alone, because each is a whole pair of its own.
//!
//! The registration is read from `config.toml` itself, which is the user's
//! layer and needs no Codex on PATH. It is only written through Codex's own
//! versioned interface, which refuses a file that changed in the meantime and
//! shows whether a project or managed layer decides a setting.
use super::codex_projects::{LONGEST, Projects, projects};
use super::folders::HeldUp;
use super::{
    Entry, FILE_KEY, Found, Kind, Pair, Replaced, SERVER, Setting, TOKEN_KEY, URL_KEY, Whole,
};
use crate::bank_address::Address;
use crate::cli::connect::pair::shown;
use crate::cli::connect::starts::Starts;
use crate::runtime::registrations;
use crate::setup::codex::{self, Rpc, SetupError};
use crate::setup::files;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::rc::Rc;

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
    entry_on(server, cfg!(windows))
}

fn entry_on(server: &Value, windows: bool) -> Entry {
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
        if super::other_spelling(env.keys().map(String::as_str), windows) {
            // It is not changed, but who else has its login still counts.
            let env = env.iter().map(|(name, value)| (name.as_str(), value));
            found.file = super::spelled(env, FILE_KEY, windows, |value| setting(Some(value)));
            return found;
        }
        found.kind = Kind::Program;
        found.url = match setting(env.get(URL_KEY)) {
            // For the default one, unless `Told` says otherwise.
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

async fn open(home: &Path) -> Result<(codex::Client, Neutral), String> {
    let open = async {
        let executable = codex::resolve_codex()?;
        let cwd = Neutral::new("pseudolife-codex-entry-")?;
        let client = codex::Client::open(&executable, home, &cwd.0).await?;
        Ok::<_, SetupError>((client, cwd))
    };
    open.await.map_err(|error| error.to_string())
}

/// Why Codex's registration stays.
const ANOTHER_LAYER: &str =
    "another configuration of Codex than your config.toml sets its address or its login";

/// What Codex says about the registration beyond the user's `config.toml`:
/// other layers can set the same variables, and so can each project that the
/// user trusts.
#[derive(Clone, Default)]
pub(in crate::cli) struct Told {
    /// Its settings where no project counts.
    config: Value,
    projects: Projects,
}

/// Ask Codex, about its trusted projects as well with `everywhere`.
pub(in crate::cli) async fn ask(
    home: PathBuf,
    everywhere: bool,
    starts: Rc<Starts>,
) -> Result<Told, String> {
    let (mut client, cwd) = open(&home).await?;
    // The projects can have changed since the run looked at them.
    starts.forget();
    let told = told_through(&mut client, &cwd.0, everywhere, &starts).await;
    client.close().await;
    told
}

async fn told_through(
    client: &mut impl Rpc,
    cwd: &Path,
    everywhere: bool,
    starts: &Starts,
) -> Result<Told, String> {
    let config = client
        .rpc("config/read", json!({"includeLayers": true, "cwd": cwd}))
        .await
        .map_err(|error| error.to_string())?;
    let projects = if everywhere {
        projects(starts, client, &config, Some(LONGEST)).await
    } else {
        Projects::default()
    };
    Ok(Told { config, projects })
}

impl Told {
    /// The effective settings of our server, and what the projects name.
    #[cfg(test)]
    pub(super) fn fixture(server: Value, projects: Projects) -> Self {
        Self {
            config: json!({"config": {"mcp_servers": {SERVER: server}}}),
            projects,
        }
    }

    #[cfg(test)]
    pub(super) fn with_file(&self, file: &Path) -> Self {
        let mut told = self.clone();
        told.config["config"]["mcp_servers"][SERVER]["env"][FILE_KEY] = json!(file);
        told
    }

    #[cfg(test)]
    pub(super) fn with_unread(&self, why: &str) -> Self {
        let mut told = self.clone();
        told.projects.unread = vec![why.to_owned()];
        told
    }

    /// Why the entry in the user's `config.toml` does not alone decide the
    /// address and the login where no project counts; `None` when it does.
    pub(super) fn undecided(&self, entry: &Entry) -> Option<String> {
        let another = || Some(ANOTHER_LAYER.to_owned());
        let Whole::Codex(server) = &entry.whole else {
            return another();
        };
        let none = Map::new();
        let env =
            |server: &'_ Map<String, Value>| server.get("env").and_then(Value::as_object).cloned();
        let own = env(server).unwrap_or_else(|| none.clone());
        let keys = [URL_KEY, FILE_KEY, TOKEN_KEY];
        let from_the_shell = |server: &Map<String, Value>| {
            let from = |key: &&str| codex::forwards(server, key) && !own.contains_key(*key);
            keys.into_iter().find(from)
        };
        if let Some(key) = from_the_shell(server) {
            return Some(format!(
                "its entry takes {key} from the shell that Codex starts in"
            ));
        }
        let Some(effective) = self.config["config"]["mcp_servers"][SERVER].as_object() else {
            return another();
        };
        let names = env(effective).unwrap_or(none);
        let decides = from_the_shell(effective).is_none()
            && !super::other_spelling(names.keys().map(String::as_str), cfg!(windows))
            && codex::users_connection(effective, &own).unwrap_or(false);
        if decides { None } else { another() }
    }

    /// Why an entry without an address is not simply one for `address`: in a
    /// trusted project it goes with another one, or nobody can tell.
    pub(super) fn another_bank(&self, address: &Address) -> Option<String> {
        let said = self.projects.found.iter().find_map(|project| {
            let folder = shown(&project.folder);
            match &project.named[0] {
                Some(url) => match Address::parse(url) {
                    Ok(named) if named == *address => None,
                    Ok(named) => Some(format!("the project {folder} names {named}")),
                    Err(_) => Some(format!("the project {folder} names an address of its own")),
                },
                None if project.passes_on[0] => Some(format!(
                    "the project {folder} takes the address from the shell"
                )),
                None => None,
            }
        });
        said.or_else(|| self.projects.unread.first().cloned())
    }

    /// Which project works with the user's token `file` at an address of its
    /// own, and would no longer once that file is one for `address` alone.
    pub(super) fn borrower(&self, file: &Path, address: &Address) -> Option<HeldUp> {
        let by = self.projects.found.iter().find_map(|project| {
            let [Some(url), None, _] = &project.named else {
                return None;
            };
            let named = Address::parse(url).ok()?;
            // One that is refused today already loses nothing.
            if named == *address || crate::bank_store::check(file, url).is_err() {
                return None;
            }
            let folder = shown(&project.folder);
            Some(HeldUp::By {
                who: format!("the project {folder}, connected to {named},"),
                way_out: format!(
                    "If both are the same bank, remove {URL_KEY} from that project's .codex/config.toml. Otherwise give it a {FILE_KEY} of its own there"
                ),
            })
        });
        by.or_else(|| self.projects.unread.first().cloned().map(HeldUp::Unread))
    }
}

pub(super) async fn replace_registration(
    home: &Path,
    expected: &Entry,
    new: &Pair,
) -> Result<Replaced, String> {
    let (mut client, cwd) = open(home).await?;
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
