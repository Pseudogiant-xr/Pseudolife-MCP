//! Which bank a client of this machine belongs to: the one decision a local
//! install asks for before it writes anything for that client.
//!
//! A client keeps its bank's address in its registration and the bank's token
//! in a file the registration names, so the two belong together. The installer
//! fills a client's default token file for the bank it installs only when
//! nothing on this machine names that file, or that client, for another bank.
//! A client of another bank stays exactly as it is and the run says so.
//!
//! Only reads. An address counts as the shim takes it: the entry's own, else
//! the one the client starts it with, else the local default.
pub(super) use super::antigravity::same_bank;
use super::antigravity::same_file;
use crate::cli::connect::files::{self, Fail};
use crate::cli::connect::pyjson::{self, J};
use crate::daemon_url;
use crate::runtime::{self, registrations};
use crate::setup::codex;
use serde_json::{Map, Value, json};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

const SERVER: &str = registrations::SERVER;
const DESKTOP_SERVER: &str = "pseudolife-desktop";
const URL_KEY: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
const FILE_KEY: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
const TOKEN_KEY: &str = "PSEUDOLIFE_MCP_TOKEN";

/// The clients whose files the installers fill or whose settings they write.
/// Antigravity decides for its own entry (`antigravity.rs`).
pub(super) const CLIENTS: [&str; 4] = ["claude-code", "claude-desktop", "codex", "gemini"];

pub(super) fn label(client: &str) -> &'static str {
    match client {
        "claude-code" => "Claude Code",
        "claude-desktop" => "Claude Desktop",
        "codex" => "Codex",
        "gemini" => "Gemini CLI",
        "antigravity" => "Google Antigravity",
        _ => "another client",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// The client's user registration of the shim.
    Shim,
    /// The client's user registration over HTTP.
    Http,
    /// What the client's hooks use beside a registration (Claude Code's
    /// settings.json, Codex's saved connection).
    Hooks,
    /// A project entry, another profile's, or an entry nobody here wrote.
    Other,
}

/// One place that names a bank, a token file, or both.
#[derive(Clone, Debug)]
struct Place {
    client: &'static str,
    kind: Kind,
    file: PathBuf,
    /// The bank's address, or why it cannot be told.
    url: Result<String, String>,
    token_file: Option<String>,
    /// It takes its address or its token file from its client's own settings.
    borrows: bool,
}

/// A configuration that could not be read, with the text that could.
#[derive(Clone, Debug)]
struct Unread {
    client: &'static str,
    file: PathBuf,
    /// Another profile's file does not decide for the client itself.
    own: bool,
    why: String,
    text: Option<String>,
}

#[derive(Default, Debug)]
struct Found {
    places: Vec<Place>,
    unread: Vec<Unread>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    /// Free, or already this bank's.
    Here,
    /// It stays as it is, for it belongs to another bank, or Claude Desktop
    /// logs in to this one with two tokens; the line for the user.
    Elsewhere(String),
    /// It cannot be told; the reason and what to do.
    Unreadable(String),
}

impl Decision {
    pub(super) fn report(self) -> Value {
        match self {
            Self::Here => json!({"status": "here"}),
            Self::Elsewhere(message) => json!({"status": "elsewhere", "message": message}),
            Self::Unreadable(recovery) => json!({"status": "unreadable", "recovery": recovery}),
        }
    }
}

/// The bank a local install sets up: its address, and where its container
/// really publishes it when Docker said so (`NetworkSettings.Ports`).
pub(super) struct Bank<'a> {
    pub url: &'a str,
    pub ports: Option<Value>,
}

impl<'a> Bank<'a> {
    pub(super) fn new(url: &'a str) -> Self {
        let ports = std::env::var("PSEUDOLIFE_INSTALLER_PORTS").ok();
        let ports = ports.and_then(|ports| serde_json::from_str::<Value>(&ports).ok());
        Self {
            url,
            // A port Docker lists without a binding is published nowhere. One
            // it does not list tells nothing: a stopped container, host networking.
            ports: ports.and_then(|ports| Some(ports.get("8765/tcp")?.clone())),
        }
    }

    /// Whether `named` reaches this bank.
    pub(super) fn is(&self, named: &str) -> bool {
        // An address the user chose for this bank in ops/.env, as a proxy's.
        // One of this machine's own counts only where Docker publishes it.
        (same_bank(named, self.url) && (self.ports.is_none() || !daemon_url::is_loopback(self.url)))
            || self.published(named)
    }

    /// Whether a bank installed here can answer at its own address.
    fn answers(&self) -> bool {
        !daemon_url::is_loopback(self.url)
            || match self.ports {
                Some(_) => self.published(self.url),
                None => same_bank(self.url, daemon_url::DEFAULT_URL),
            }
    }

    fn published(&self, named: &str) -> bool {
        let Some(ports) = &self.ports else {
            return false;
        };
        let Ok(parsed) = reqwest::Url::parse(named) else {
            return false;
        };
        let host = parsed.host_str().unwrap_or_default().trim_end_matches('.');
        let host = if host == "localhost" {
            "127.0.0.1"
        } else {
            host
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let (Ok(host), Some(port)) = (host.parse::<IpAddr>(), parsed.port_or_known_default())
        else {
            return false;
        };
        parsed.scheme() == "http"
            && ports.as_array().into_iter().flatten().any(|bound| {
                let on = bound["HostIp"].as_str().unwrap_or_default();
                let every = match host {
                    IpAddr::V4(_) => ["0.0.0.0", ""].contains(&on),
                    IpAddr::V6(_) => on == "::",
                };
                bound["HostPort"] == port.to_string().as_str()
                    && (on.parse() == Ok(host)
                        // Every address of this machine, and no other's.
                        || (every && std::net::UdpSocket::bind((host, 0)).is_ok()))
            })
    }
}

fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// `value` with the variables this process can fill in; others stay.
fn expanded(value: &Value, outer: &[&Map<String, Value>]) -> Value {
    let Some(raw) = value.as_str() else {
        return value.clone();
    };
    let mut out = String::new();
    let mut rest = raw;
    while let Some((before, (name, after))) = rest
        .split_once("${")
        .and_then(|(before, tail)| Some((before, tail.split_once('}')?)))
    {
        let (key, default) = match name.split_once(":-") {
            Some((key, default)) => (key, Some(default.to_owned())),
            None => (name, None),
        };
        let held = outer
            .iter()
            .find_map(|env| text(env.get(key)))
            .or_else(|| std::env::var(key).ok().filter(|held| !held.is_empty()))
            .or(default);
        out.push_str(before);
        out.push_str(&held.unwrap_or_else(|| format!("${{{name}}}")));
        rest = after;
    }
    out.push_str(rest);
    json!(out)
}

/// What an entry names. `outer` is what its client starts it with, the
/// nearest first.
fn place(
    client: &'static str,
    kind: Kind,
    file: &Path,
    entry: &Value,
    outer: &[&Map<String, Value>],
) -> Place {
    let unclear = |what: &str| {
        Err(format!(
            "the {what} of its pseudolife entry in {} is not one this installer can read",
            file.display()
        ))
    };
    let found = |kind, url, token_file: Option<String>| Place {
        client,
        kind,
        file: file.to_owned(),
        url,
        borrows: entry.to_string().contains("${PSEUDOLIFE_MCP_")
            || (entry.get("command").is_some()
                && ![URL_KEY, FILE_KEY]
                    .iter()
                    .all(|key| entry["env"].get(*key).is_some())),
        token_file,
    };
    let http = ["url", "httpUrl"]
        .iter()
        .find_map(|key| match entry.get(*key) {
            Some(url) if client == "claude-code" => text(Some(&expanded(url, outer))),
            url => text(url),
        });
    if entry.get("command").is_none() {
        let url = http
            .and_then(|url| reqwest::Url::parse(&url).ok())
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .map(|url| url.origin().ascii_serialization());
        let kind = if kind == Kind::Shim { Kind::Http } else { kind };
        return found(kind, url.map_or_else(|| unclear("address"), Ok), None);
    }
    let env = match entry.get("env") {
        None | Some(Value::Null) => Map::new(),
        // Claude Code fills in `${NAME}` and `${NAME:-default}`.
        Some(Value::Object(env)) if client == "claude-code" => env
            .iter()
            .map(|(key, value)| (key.clone(), expanded(value, outer)))
            .collect(),
        Some(Value::Object(env)) => env.clone(),
        Some(_) => return found(kind, unclear("environment"), None),
    };
    let named = |key: &str| {
        if env.get(key).is_some_and(|value| !value.is_string()) {
            return Some(None);
        }
        std::iter::once(&env)
            .chain(outer.iter().copied())
            .find_map(|env| text(env.get(key)))
            .map(Some)
    };
    let url = match named(URL_KEY) {
        None => Ok(daemon_url::DEFAULT_URL.to_owned()),
        Some(url) => url
            .and_then(|url| daemon_url::validate(&url).ok())
            .map_or_else(|| unclear("address"), Ok),
    };
    found(kind, url, named(FILE_KEY).flatten())
}

/// A configuration's JSON object; `None` when it is absent or empty, or does
/// not name Pseudolife at all, whatever else keeps it from being read.
fn json_file(found: &mut Found, client: &'static str, path: &Path, own: bool) -> Option<Value> {
    let mut unread = |why: String, text: Option<String>| {
        found.unread.push(Unread {
            client,
            file: path.to_owned(),
            own,
            why,
            text,
        });
        None
    };
    let bytes = match registrations::read_optional(path) {
        Ok(bytes) => bytes?,
        Err(why) => return unread(why, None),
    };
    // Read as text it survives comments and a two-byte encoding.
    let raw: Vec<u8> = bytes.iter().copied().filter(|byte| *byte != 0).collect();
    let raw = String::from_utf8_lossy(&raw).to_ascii_lowercase();
    let ours = raw.contains("pseudolife");
    match registrations::json_bytes(&bytes) {
        Err(_) if !ours => None,
        Ok(data) if data.is_object() => match data.get("mcpServers") {
            None | Some(Value::Null | Value::Object(_)) => Some(data),
            Some(_) if !ours => None,
            Some(_) => unread("mcpServers is not an object".into(), Some(raw)),
        },
        Ok(_) if !ours => None,
        Ok(_) => unread("it is not a JSON object".into(), Some(raw)),
        Err(_) => unread("it is not valid JSON".into(), Some(raw)),
    }
}

/// Which of Claude Code's profiles is read.
#[derive(Clone, Copy, PartialEq)]
enum Profile {
    /// The one this run sets up.
    Own,
    /// Another one that starts with the same settings.json.
    SameSettings,
    Other,
}

/// `planned` is what this run is about to add to the profile's settings.json:
/// a project's entry takes from there what it does not set, or refers to.
fn claude(
    found: &mut Found,
    config: &Path,
    settings: &Path,
    planned: Option<&Map<String, Value>>,
    profile: Profile,
    outer: &Map<String, Value>,
) {
    let own = profile == Profile::Own;
    let mut hooks = Map::new();
    if let Some(data) = json_file(found, "claude-code", settings, own) {
        match data.get("env") {
            None | Some(Value::Null) => {}
            Some(Value::Object(env)) => hooks = env.clone(),
            Some(_) => found.unread.push(Unread {
                client: "claude-code",
                file: settings.to_owned(),
                own,
                why: "its env is not an object".into(),
                text: Some(String::new()),
            }),
        }
        if profile != Profile::SameSettings
            && [URL_KEY, FILE_KEY]
                .iter()
                .any(|key| hooks.contains_key(*key))
        {
            let entry = json!({"command": "", "env": hooks});
            let kind = if own { Kind::Hooks } else { Kind::Other };
            let mut held = place("claude-code", kind, settings, &entry, &[outer]);
            held.borrows = false;
            found.places.push(held);
        }
    }
    let Some(data) = json_file(found, "claude-code", config, own) else {
        return;
    };
    // `claude-settings-env` leaves settings with a credential as they are.
    let credential = [TOKEN_KEY, FILE_KEY]
        .iter()
        .any(|key| text(hooks.get(*key)).is_some() || text(outer.get(*key)).is_some());
    if let Some(planned) = planned.filter(|_| !credential) {
        for (key, value) in planned {
            if text(hooks.get(key)).is_none() {
                hooks.insert(key.clone(), value.clone());
            }
        }
    }
    // Claude Code hands settings.json's environment to the servers it starts.
    let outer = [&hooks, outer];
    let kind = if own { Kind::Shim } else { Kind::Other };
    let mut places = servers(&data, "claude-code", config, &outer, |key, _| {
        if key == SERVER { kind } else { Kind::Other }
    });
    if profile == Profile::SameSettings {
        // Its hooks use the settings, whatever its registration names.
        for place in &mut places {
            place.borrows = true;
        }
    }
    for (folder, project) in data
        .get("projects")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        // A project's own settings and the entries it shares, for every
        // project it was opened in. A session in a subfolder reads the
        // shared entries and settings.local.json, not settings.json.
        let folder = Path::new(folder);
        let [shared, local] = ["settings.json", "settings.local.json"].map(|name| {
            let file = folder.join(".claude").join(name);
            if !folder.is_absolute() || !file.is_file() || same_file(&file, settings) {
                return (file, Map::new());
            }
            let data = json_file(found, "claude-code", &file, false).unwrap_or_default();
            let env = data.get("env").and_then(Value::as_object).cloned();
            (file, env.unwrap_or_default())
        });
        let mut both = shared.1.clone();
        both.extend(local.1.clone());
        let sessions = if both == local.1 {
            vec![&local.1]
        } else {
            vec![&both, &local.1]
        };
        let names = |env: &Map<String, Value>| {
            let mut keys = [URL_KEY, FILE_KEY].iter();
            keys.any(|key| env.contains_key(*key))
        };
        for env in sessions {
            if names(env) {
                let file = if names(&local.1) { &local.0 } else { &shared.0 };
                let entry = json!({"command": "", "env": env});
                places.push(place("claude-code", Kind::Other, file, &entry, &outer));
            }
            let outer = [env, outer[0], outer[1]];
            // Claude Code reads the shared entries of the folders above, too.
            for above in folder.ancestors().filter(|_| folder.is_absolute()) {
                let shared = above.join(".mcp.json");
                if shared.is_file()
                    && let Some(data) = json_file(found, "claude-code", &shared, false)
                {
                    places.extend(servers(&data, "claude-code", &shared, &outer, |_, _| {
                        Kind::Other
                    }));
                }
            }
            places.extend(servers(project, "claude-code", config, &outer, |_, _| {
                Kind::Other
            }));
        }
    }
    for place in &mut places {
        // Only the settings this run writes, and an app's own registration
        // is looked at by itself.
        place.borrows &= profile != Profile::Other && place.kind == Kind::Other;
    }
    found.places.append(&mut places);
}

/// The entries of an `mcpServers` object that are Pseudolife's by their name,
/// their command or the variables they set.
fn servers(
    data: &Value,
    client: &'static str,
    file: &Path,
    outer: &[&Map<String, Value>],
    kind: impl Fn(&str, &Value) -> Kind,
) -> Vec<Place> {
    data.get("mcpServers")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(key, entry)| [SERVER, DESKTOP_SERVER].contains(&key.as_str()) || ours(entry))
        .map(|(key, entry)| place(client, kind(key, entry), file, entry, outer))
        .collect()
}

/// Whether an entry under another name runs Pseudolife's client: by its
/// command, the variables it sets or those it refers to. A path that only
/// mentions Pseudolife, as another server's folder, says nothing.
fn ours(entry: &Value) -> bool {
    let program = |text: &str| {
        let name = text.rsplit(['/', '\\']).next().unwrap_or_default();
        let name = name.to_ascii_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        ["pseudolife-mcp", "pseudolife-stdio"].contains(&name)
    };
    let args = || entry["args"].as_array().into_iter().flatten();
    entry["command"].as_str().is_some_and(program)
        // `cmd /c pseudolife-mcp`, `python -m pseudolife_memory`.
        || args().filter_map(Value::as_str).any(|arg| {
            (!arg.contains(['/', '\\']) && program(arg)) || arg.starts_with("pseudolife_memory")
        })
        || entry["env"]
            .as_object()
            .is_some_and(|env| env.keys().any(|key| key.starts_with("PSEUDOLIFE_")))
        // The variables Codex passes on by name.
        || entry["env_vars"].to_string().contains("\"PSEUDOLIFE_")
        || entry.to_string().contains("${PSEUDOLIFE_")
}

fn codex(found: &mut Found, home: &Path, own: bool, outer: &Map<String, Value>) {
    let config = home.join("config.toml");
    let mut unread = |file: &Path, why: &str, text: Option<String>| {
        found.unread.push(Unread {
            client: "codex",
            file: file.to_owned(),
            own,
            why: why.into(),
            text,
        });
    };
    let mut places = Vec::new();
    match registrations::read_optional(&config) {
        Err(why) => unread(&config, &why, None),
        Ok(None) => {}
        Ok(Some(bytes)) => {
            let raw = String::from_utf8_lossy(&bytes);
            let raw = raw.trim_start_matches('\u{feff}');
            match toml::from_str::<toml::Value>(raw) {
                Err(_) if raw.to_ascii_lowercase().contains("pseudolife") => {
                    unread(
                        &config,
                        "it is not valid TOML",
                        Some(raw.to_ascii_lowercase()),
                    );
                }
                Err(_) => {}
                Ok(data) => {
                    let table = data
                        .get("mcp_servers")
                        .and_then(|t| serde_json::to_value(t).ok());
                    let table = table.unwrap_or_default();
                    // Codex passes on only the variables an entry lists.
                    for (key, entry) in table.as_object().into_iter().flatten() {
                        let listed: Map<String, Value> = outer
                            .iter()
                            .filter(|(name, _)| {
                                entry["env_vars"]
                                    .as_array()
                                    .is_some_and(|vars| vars.iter().any(|var| var == *name))
                            })
                            .map(|(name, value)| (name.clone(), value.clone()))
                            .collect();
                        let one = json!({"mcpServers": {key: entry}});
                        places.extend(servers(&one, "codex", &config, &[&listed], |key, _| {
                            if own && key == SERVER {
                                Kind::Shim
                            } else {
                                Kind::Other
                            }
                        }));
                    }
                }
            }
        }
    }
    let saved = codex::connection_path(home);
    match codex::read_connection(&saved) {
        // What the hooks could still take from it.
        Err(error) => unread(
            &saved,
            &error.to_string(),
            Some(codex::connection_file(&saved)),
        ),
        Ok(None) => {}
        Ok(Some((url, token_file))) => places.push(Place {
            client: "codex",
            kind: if own { Kind::Hooks } else { Kind::Other },
            url: codex::validated_daemon_url(&url).map_err(|error| error.to_string()),
            file: saved,
            token_file: Some(token_file).filter(|file| !file.is_empty()),
            borrows: false,
        }),
    }
    found.places.append(&mut places);
}

/// Where this user's clients keep their configuration, so that the decision
/// is tested without a real profile.
struct Machine {
    home: PathBuf,
    /// `CLAUDE_CONFIG_DIR`, when Claude Code runs with another profile.
    profile: Option<PathBuf>,
    desktop: Result<Vec<PathBuf>, String>,
    codex: PathBuf,
    /// The variables this process inherited, as a client started here would.
    outer: Map<String, Value>,
}

impl Machine {
    fn here() -> Self {
        Self {
            home: runtime::home(),
            profile: std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
            desktop: registrations::desktop_files(),
            codex: registrations::codex_home(),
            outer: [URL_KEY, FILE_KEY, TOKEN_KEY]
                .iter()
                .filter_map(|key| Some(((*key).to_owned(), json!(std::env::var(key).ok()?))))
                .collect(),
        }
    }

    fn discover(&self, planned: Option<&Map<String, Value>>) -> Found {
        let (home, outer) = (&self.home, &self.outer);
        let mut found = Found::default();
        let (config, settings) = (
            home.join(".claude.json"),
            home.join(".claude/settings.json"),
        );
        match &self.profile {
            None => claude(&mut found, &config, &settings, planned, Profile::Own, outer),
            Some(profile) => {
                let (own, own_settings) =
                    (profile.join(".claude.json"), profile.join("settings.json"));
                claude(
                    &mut found,
                    &own,
                    &own_settings,
                    planned,
                    Profile::Own,
                    outer,
                );
                let (planned, profile) = if same_file(&settings, &own_settings) {
                    (planned, Profile::SameSettings)
                } else {
                    (None, Profile::Other)
                };
                claude(&mut found, &config, &settings, planned, profile, outer);
            }
        }
        match &self.desktop {
            Err(why) => found.unread.push(Unread {
                client: "claude-desktop",
                file: "claude_desktop_config.json".into(),
                own: true,
                why: why.clone(),
                text: None,
            }),
            Ok(files) => {
                for path in files {
                    let Some(data) = json_file(&mut found, "claude-desktop", path, true) else {
                        continue;
                    };
                    // Desktop starts its servers with a clean environment.
                    let mut places = servers(&data, "claude-desktop", path, &[], |key, entry| {
                        let ours = key == DESKTOP_SERVER
                            || (key == SERVER
                                && entry["env"]["PSEUDOLIFE_WRITER_ID"] == "claude-desktop");
                        if ours { Kind::Shim } else { Kind::Other }
                    });
                    found.places.append(&mut places);
                }
            }
        }
        for (client, path, own) in [
            ("gemini", home.join(".gemini/settings.json"), true),
            (
                "antigravity",
                home.join(".gemini/config/mcp_config.json"),
                false,
            ),
        ] {
            if let Some(data) = json_file(&mut found, client, &path, own) {
                let mut places = servers(&data, client, &path, &[outer], |key, _| {
                    if own && key == SERVER {
                        Kind::Shim
                    } else {
                        Kind::Other
                    }
                });
                found.places.append(&mut places);
            }
        }
        codex(&mut found, &self.codex, true, outer);
        let default = home.join(".codex");
        if !same_file(&self.codex, &default) {
            codex(&mut found, &default, false, outer);
        }
        found
    }

    /// The token file the installers fill for `client`.
    fn default_file(&self, client: &str) -> PathBuf {
        match client {
            "codex" => codex::token_copy_path(&self.codex),
            "claude-desktop" if text(self.outer.get(FILE_KEY)).is_some() => {
                PathBuf::from(text(self.outer.get(FILE_KEY)).unwrap_or_default())
            }
            _ => self.home.join(format!(".pseudolife-mcp/{client}.token")),
        }
    }

    /// `~/...` for a path under the home folder.
    fn shown(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) => Path::new("~")
                .join(rest.components().collect::<PathBuf>())
                .display()
                .to_string(),
            Err(_) => path.display().to_string(),
        }
    }

    /// How the user moves a place to the bank at `url`.
    fn remedy(&self, found: &Found, place: &Place, bank: &Bank) -> String {
        let registered = place.kind == Kind::Hooks
            && found
                .places
                .iter()
                .any(|other| other.client == place.client && other.kind == Kind::Shim);
        let remove = match (place.kind, place.client) {
            (kind, client) if kind == Kind::Shim || registered || client == "antigravity" => {
                return format!(
                    "To move it to this bank: pseudolife-mcp connect {} --read-code --client {client} (pseudolife-mcp invite <new name> on this machine prints the code)",
                    super::antigravity::argument(bank.url)
                );
            }
            (Kind::Http, "claude-code") => "claude mcp remove --scope user pseudolife-memory",
            (Kind::Http, "gemini") => "gemini mcp remove -s user pseudolife-memory",
            (Kind::Http, "codex") => "codex mcp remove pseudolife-memory",
            (Kind::Other, _) => {
                return "To go on: give that entry a token file of its own, then rerun the installer"
                    .into();
            }
            (_, "codex") if place.file.extension().is_some_and(|kind| kind == "json") => {
                return format!(
                    "To set it up for this bank: remove {} and rerun the installer",
                    self.shown(&place.file)
                );
            }
            _ => {
                return format!(
                    "To set it up for this bank: take {URL_KEY}, {FILE_KEY} and {TOKEN_KEY} out of {} and rerun the installer",
                    self.shown(&place.file)
                );
            }
        };
        format!(
            "To take it off that bank and set it up for this one: {remove}, then rerun the installer"
        )
    }

    fn decide(&self, client: &str, bank: &Bank, target: Option<&Path>) -> Decision {
        let now = self.judge(&self.discover(None), client, bank, target);
        if now == Decision::Here && client == "claude-desktop" {
            let files = self.desktop.iter().flatten();
            return files
                .filter_map(|path| json_file(&mut Found::default(), "claude-desktop", path, true))
                .find_map(|config| super::claude_desktop::two_logins(&config, bank.url))
                .map_or(now, Decision::Elsewhere);
        }
        if now != Decision::Here || client != "claude-code" {
            return now;
        }
        // And with the settings as this run is about to leave them.
        let own_file = self.default_file(client);
        let file = target.unwrap_or(&own_file).to_string_lossy();
        let planned = Map::from_iter([
            (URL_KEY.to_owned(), json!(bank.url)),
            (FILE_KEY.to_owned(), json!(file)),
        ]);
        let words =
            |why: String| why.replacen(" uses the token file ", " would use the token file ", 1);
        match self.judge(&self.discover(Some(&planned)), client, bank, target) {
            Decision::Elsewhere(why) => Decision::Elsewhere(words(why)),
            Decision::Unreadable(why) => Decision::Unreadable(words(why)),
            Decision::Here => Decision::Here,
        }
    }

    fn judge(&self, found: &Found, client: &str, bank: &Bank, target: Option<&Path>) -> Decision {
        let own_file = self.default_file(client);
        let target = target.unwrap_or(&own_file);
        let who = label(client);
        let own = |place: &&Place| place.client == client && place.kind != Kind::Other;
        if let Some(unread) = found
            .unread
            .iter()
            .find(|unread| unread.client == client && unread.own)
        {
            return Decision::Unreadable(format!(
                "{who} was left as it is: {} could not be read ({}), so its bank is not known. Fix that file, then rerun the installer.",
                self.shown(&unread.file),
                unread.why
            ));
        }
        // The registration first: its hint moves the hook settings as well.
        let mut own: Vec<_> = found.places.iter().filter(own).collect();
        own.sort_by_key(|place| place.kind == Kind::Hooks);
        for place in own {
            match &place.url {
                Err(why) => {
                    return Decision::Unreadable(format!(
                        "{who} was left as it is: {why}. Fix that entry, then rerun the installer."
                    ));
                }
                Ok(named) if !bank.is(named) => {
                    return Decision::Elsewhere(format!(
                        "{who} is connected to the bank at {named} ({}), so it was left as it is, token file included. {}.",
                        self.shown(&place.file),
                        self.remedy(found, place, bank)
                    ));
                }
                Ok(_) => {}
            }
        }
        self.shared(found, bank, target)
            .map_or(Decision::Here, |(decision, why)| match decision {
                Shared::Elsewhere(place) => Decision::Elsewhere(format!(
                    "{who} was not set up: {why}. {}.",
                    self.remedy(found, place, bank)
                )),
                Shared::Unclear => Decision::Unreadable(format!(
                    "{who} was not set up: {why}. Fix that file, then rerun the installer."
                )),
            })
    }

    /// The first place that uses the token file `target` for another bank, or
    /// may do so, in words.
    fn shared<'a>(
        &self,
        found: &'a Found,
        bank: &Bank,
        target: &Path,
    ) -> Option<(Shared<'a>, String)> {
        let file = self.shown(target);
        for place in &found.places {
            let uses = place.token_file.as_deref();
            if !uses.is_some_and(|file| names(file, target)) {
                continue;
            }
            let (other, at) = (label(place.client), self.shown(&place.file));
            match &place.url {
                Ok(named) if bank.is(named) => {}
                Ok(named) => {
                    return Some((
                        Shared::Elsewhere(place),
                        format!(
                            "{other} uses the token file {file} for the bank at {named} ({at})"
                        ),
                    ));
                }
                Err(why) => {
                    let why = format!("{other} uses the token file {file}, and {why}");
                    return Some((Shared::Unclear, why));
                }
            }
        }
        let unread = found
            .unread
            .iter()
            .find(|unread| may_name(unread, target))?;
        Some((
            Shared::Unclear,
            format!(
                "{} could not be read ({}), and it may use the token file {file}",
                self.shown(&unread.file),
                unread.why
            ),
        ))
    }

    /// Whether a client-only setup may create `target` for the bank.
    fn decide_file(&self, bank: &Bank, target: &Path) -> Decision {
        let found = self.discover(None);
        // The path the file is then created at.
        let target = crate::credentials::absolute_expanded(target);
        let Ok(target) = target else {
            return Decision::Unreadable("The token file's path cannot be resolved.".into());
        };
        match self.shared(&found, bank, &target) {
            None => Decision::Here,
            Some((decision, why)) => {
                let why = format!("{why}. Pass another path for the new token file.");
                match decision {
                    Shared::Elsewhere(_) => Decision::Elsewhere(why),
                    Shared::Unclear => Decision::Unreadable(why),
                }
            }
        }
    }

    /// What an earlier setup left for `client`'s hooks when nothing is
    /// registered with it and nothing else uses it.
    fn leftover(&self, client: &str, bank: &Bank) -> Option<Place> {
        let found = self.discover(None);
        let mine = || found.places.iter().filter(|place| place.client == client);
        let left = mine().find(|place| {
            place.kind == Kind::Hooks && place.url.as_ref().is_ok_and(|named| !bank.is(named))
        })?;
        let registered = mine().any(|place| matches!(place.kind, Kind::Shim | Kind::Http));
        // A project's entry may still take its address or its token there.
        let used = client == "claude-code" && mine().any(|place| place.borrows);
        // Nothing is cleared for an app that is then left as it is.
        let rest = Found {
            places: found
                .places
                .iter()
                .filter(|place| place.client != client || place.kind != Kind::Hooks)
                .cloned()
                .collect(),
            unread: found.unread.clone(),
        };
        let free = !registered && !used;
        (free && self.judge(&rest, client, bank, None) == Decision::Here).then(|| left.clone())
    }

    /// Clears a leftover before anything new is written. The address and the
    /// token go in one write. The line for the user, when it did.
    /// `sure` is asked only when there is something to clear.
    fn clear_leftover(
        &self,
        client: &str,
        bank: &Bank,
        sure: impl FnOnce() -> bool,
    ) -> Result<Option<String>, String> {
        if self.leftover(client, bank).is_none() || !sure() {
            return Ok(None);
        }
        // The answer can take minutes: what was free may be in use by now.
        let Some(left) = self.leftover(client, bank) else {
            return Ok(None);
        };
        let named = left.url.as_deref().unwrap_or_default();
        let backup = if client == "codex" {
            codex::set_aside_connection(&left.file).map_err(|error| error.to_string())?
        } else {
            clear_settings(&left.file)?
        };
        Ok(Some(format!(
            "{} had no registration, only hook settings left for the bank at {named} ({}): cleared (backup: {})",
            label(client),
            self.shown(&left.file),
            self.shown(&backup)
        )))
    }
}

enum Shared<'a> {
    Elsewhere(&'a Place),
    Unclear,
}

fn clear_settings(path: &Path) -> Result<PathBuf, String> {
    let failed = |fail: Fail| match fail {
        Fail::Helper(why) => why,
        Fail::Name(why) => format!("{why} while writing {}", path.display()),
    };
    let mut data = match files::load_json(path) {
        Ok(files::Read::Ok(data)) => data,
        _ => return Err(format!("{} could not be read", path.display())),
    };
    if let Some(J::Dict(env)) = pyjson::get_mut(&mut data, "env") {
        for key in [URL_KEY, FILE_KEY, TOKEN_KEY] {
            pyjson::remove(env, key);
        }
    }
    let backup = files::backup(path).map_err(failed)?;
    files::write_json(path, &data).map_err(failed)?;
    Ok(backup.into())
}

/// Whether an entry's `file` is `target`. A relative path or one with a
/// variable in it cannot be followed from here, so its name decides.
fn names(file: &str, target: &Path) -> bool {
    let path = Path::new(file);
    let plain = !file.contains(['$', '%']) && (path.is_absolute() || file.starts_with('~'));
    if plain && let Ok(path) = crate::credentials::absolute_expanded(path) {
        return same_file(&path, target);
    }
    let name = |path: &str| {
        path.rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_lowercase()
    };
    name(file) == name(&target.to_string_lossy())
}

/// Whether an unreadable configuration may name `target`.
fn may_name(unread: &Unread, target: &Path) -> bool {
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    // Codex's own copy is only called `token`.
    let name = if name == "token" { "pseudolife" } else { &name };
    unread.text.as_ref().is_none_or(|text| text.contains(name))
}

/// Whether the installer may set `client` up for the bank at `url`.
/// `target` is the token file it is about to write, when that is known.
pub(super) fn decide(client: &str, url: &str, target: Option<&Path>) -> Decision {
    Machine::here().decide(client, &Bank::new(url), target)
}

/// Whether a client-only setup may create the token file `target` for the
/// bank at `url`, on another machine or behind a tunnel.
pub(super) fn decide_file(target: &Path, url: &str) -> Decision {
    Machine::here().decide_file(&Bank { url, ports: None }, target)
}

/// Whether a bank installed on this machine answers at `url`, which the user
/// named for it.
pub(super) fn address(url: &str) -> Decision {
    if Bank::new(url).answers() {
        return Decision::Here;
    }
    if same_bank(url, daemon_url::DEFAULT_URL) {
        return Decision::Unreadable(format!(
            "Docker does not publish this machine's bank at {url}, where the installer and the apps expect it. Publish that port again (ops/docker-compose.yml and its override), then rerun the installer."
        ));
    }
    Decision::Unreadable(format!(
        "A bank installed on this machine does not answer at {url}. To install one here, leave that address out (--daemon-url, or PSEUDOLIFE_MCP_DAEMON_URL in the environment or ops/.env). To use the bank that answers there, add --client-only (-ClientOnly in PowerShell)."
    ))
}

/// Whether `named` reaches the bank an install knows at `url`.
pub(crate) fn is_bank(named: &str, url: &str) -> bool {
    Bank::new(url).is(named)
}

/// The leftovers of `client` alone, for a client-only install: its `connect`
/// step moves what is registered.
/// `sure` says whether the new bank accepts the new token.
pub(super) fn leftover(client: &str, url: &str, sure: impl FnOnce() -> bool) -> Value {
    let bank = Bank { url, ports: None };
    let cleared = Machine::here().clear_leftover(client, &bank, sure);
    match cleared {
        Ok(line) => json!({"status": "here", "cleared": line}),
        Err(why) => Decision::Unreadable(why).report(),
    }
}

/// As `decide`, for the start of a local install: leftovers of a setup that
/// has no registration any more are cleared first, with a line in the report.
pub(super) fn begin(client: &str, url: &str) -> Value {
    let (machine, bank) = (Machine::here(), Bank::new(url));
    let cleared = match machine.clear_leftover(client, &bank, || true) {
        Ok(cleared) => cleared,
        Err(why) => {
            return Decision::Unreadable(format!(
                "{} was left as it is: what an earlier setup left could not be cleared ({why}). Fix that, then rerun the installer.",
                label(client)
            ))
            .report();
        }
    };
    let mut report = machine.decide(client, &bank, None).report();
    if let Some(line) = cleared {
        report["cleared"] = json!(line);
    }
    report
}

#[cfg(test)]
#[path = "client_bank_tests.rs"]
mod tests;
