//! The Google Antigravity step: finish the old guide's two-setting entry,
//! and repair the installer's own entry, with what this machine already knows
//! about its bank.
//!
//! Nobody names a bank to an update, so an address and a token count as known
//! only as a pair the user already chose here: the local bank's own container
//! configuration, or what every other client's registration agrees on. One
//! that names another bank leaves the entry alone. Antigravity's own entry is
//! never a source. The step runs last and touches no other client's file.
use super::super::{DAEMON_CONTAINER, Update, engine, seams, truthy};
use super::result;
use crate::cli::installer::antigravity::{
    self as entry, Caller, Credential, Done, Entry, Pair, Refusal, Setup, read_token,
};
use crate::cli::installer::credentials::token_for;
use crate::runtime::{self, registrations};
use crate::setup::codex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const RETRY: &str = "Retry: pseudolife-mcp update --clients-only";
const ANY_BANK: &str = "<your bank's address>";

/// The local bank as its running container is configured.
struct Local {
    url: String,
    token: Option<String>,
}

/// The bank another client's registration, or the environment, names.
struct Voice {
    who: String,
    url: String,
    file: Option<PathBuf>,
    /// A credential we cannot name in a token file.
    literal: bool,
}

struct Bank {
    url: String,
    credential: Credential,
}

/// Why nothing is written: `Unknown` until the user acts, `Unanswered` when
/// the next run can succeed.
#[derive(Debug, PartialEq)]
enum Missing {
    Unknown(String),
    Unanswered(String),
}

fn unknown(why: String, url: &str) -> Missing {
    Missing::Unknown(format!(
        "{why}. Antigravity's entry was not changed. To finish it: {}",
        entry::connect_command(url, None)
    ))
}

/// Scheme, host and port. `localhost` and 127.0.0.1 are one host here; ::1
/// is not, since another program can hold the same port on it.
fn origin(url: &str) -> Option<(String, String, Option<u16>)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = match parsed.host_str()?.trim_end_matches('.') {
        "localhost" => "127.0.0.1".to_owned(),
        host => host.to_owned(),
    };
    Some((
        parsed.scheme().to_owned(),
        host,
        parsed.port_or_known_default(),
    ))
}

fn same_bank(a: &str, b: &str) -> bool {
    origin(a).is_some_and(|a| Some(a) == origin(b))
}

/// The address at which a container publishing its port as `ports` answers on
/// this machine, when `url` means it. Never `localhost`: that name may reach
/// another program on the address family the container does not publish.
fn published(ports: &Value, url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "http" || !crate::daemon_url::is_loopback(url) {
        return None;
    }
    let port = parsed.port_or_known_default()?.to_string();
    let bound = |addresses: &[&str]| {
        ports.as_array().into_iter().flatten().any(|binding| {
            binding["HostPort"] == port.as_str()
                && addresses.contains(&binding["HostIp"].as_str().unwrap_or(""))
        })
    };
    if parsed.host_str() == Some("[::1]") {
        bound(&["::1", "::"]).then(|| format!("http://[::1]:{port}"))
    } else {
        bound(&["127.0.0.1", "0.0.0.0", ""]).then(|| format!("http://127.0.0.1:{port}"))
    }
}

/// The bank in the container `running` describes, when `url` is its own
/// loopback address.
fn local(running: &Value, url: &str) -> Option<Result<Local, String>> {
    let url = published(&running["NetworkSettings"]["Ports"]["8765/tcp"], url)?;
    let set = |name: &str| {
        running["Config"]["Env"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str()?.split_once('='))
            .find(|(key, value)| *key == name && !value.trim().is_empty())
            .map(|(_, value)| value.to_owned())
    };
    let token = token_for(
        "antigravity",
        set("PSEUDOLIFE_MCP_TOKENS"),
        set("PSEUDOLIFE_MCP_TOKEN"),
    );
    Some(token.map(|token| Local { url, token }))
}

/// What the entry of `client` says about its bank. A stdio entry without an
/// address uses the environment's, then the default.
fn voice(client: &str, item: &Value, ambient: Option<&str>) -> Result<Voice, String> {
    let who = match client {
        "claude-code" => "Claude Code",
        "claude-desktop" => "Claude Desktop",
        "gemini" => "Gemini CLI",
        "codex" => "Codex",
        other => other,
    }
    .to_owned();
    let unreadable = || format!("the address in {who}'s registration cannot be read");
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    if item.get("command").is_none() {
        let address = ["url", "httpUrl"].iter().find_map(|key| text(&item[*key]));
        let parsed = address
            .and_then(|url| reqwest::Url::parse(&url).ok())
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .ok_or_else(unreadable)?;
        return Ok(Voice {
            url: parsed.origin().ascii_serialization(),
            who,
            file: None,
            literal: false,
        });
    }
    let env = &item["env"];
    let named = text(&env["PSEUDOLIFE_MCP_DAEMON_URL"]);
    let url = named
        .as_deref()
        .or(ambient)
        .unwrap_or(crate::daemon_url::DEFAULT_URL);
    Ok(Voice {
        url: crate::daemon_url::validate(url).map_err(|_| unreadable())?,
        file: text(&env["PSEUDOLIFE_MCP_TOKEN_FILE"]).map(PathBuf::from),
        literal: text(&env["PSEUDOLIFE_MCP_TOKEN"]).is_some(),
        who,
    })
}

fn voices() -> Result<Vec<Voice>, String> {
    let ambient = std::env::var("PSEUDOLIFE_MCP_DAEMON_URL")
        .ok()
        .filter(|url| !url.trim().is_empty());
    let mut found = Vec::new();
    registrations::visit_entries(&|_| true, &mut |client, _, _, item| {
        found.push(voice(client, item, ambient.as_deref())?);
        Ok(())
    })?;
    // The copies of the address that the Claude Code and Codex hooks use.
    let settings = registrations::claude_config_dir().join("settings.json");
    let settings = super::read_json(&settings)?;
    if settings["env"]["PSEUDOLIFE_MCP_DAEMON_URL"].is_string() {
        let item = json!({"command": "", "env": settings["env"]});
        found.push(voice("Claude Code's settings.json", &item, None)?);
    }
    let connection = codex::connection_path(&registrations::codex_home());
    if let Some((url, file)) = codex::read_connection(&connection).map_err(|e| e.to_string())? {
        found.push(Voice {
            who: "Codex's saved connection".to_owned(),
            url: codex::validated_daemon_url(&url).map_err(|e| e.to_string())?,
            file: Some(PathBuf::from(file)).filter(|file| !file.as_os_str().is_empty()),
            literal: false,
        });
    }
    if let Some(url) = ambient {
        found.push(Voice {
            who: "PSEUDOLIFE_MCP_DAEMON_URL in the environment".to_owned(),
            url: crate::daemon_url::validate(&url)
                .map_err(|_| "PSEUDOLIFE_MCP_DAEMON_URL in the environment is not an address")?,
            file: None,
            literal: false,
        });
    }
    Ok(found)
}

/// How a bank answers, so the decision is tested without a network.
trait Probe {
    /// `None` when it does not answer, else whether it needs a token.
    fn needs_token(&self, url: &str) -> Option<bool>;
    fn accepts(&self, url: &str, token: &str) -> bool;
}
struct Http;
impl Probe for Http {
    fn needs_token(&self, url: &str) -> Option<bool> {
        seams::health_json(&format!("{url}/health"), 5, false).map(|h| truthy(&h["auth"]))
    }
    fn accepts(&self, url: &str, token: &str) -> bool {
        seams::authenticated_read(url, token)
    }
}

/// The bank this machine's other configuration agrees on, checked against
/// the bank itself.
fn agreed(
    config: &Path,
    local: Option<Local>,
    voices: Result<Vec<Voice>, String>,
    probe: &dyn Probe,
) -> Result<Bank, Missing> {
    let voices = voices.map_err(|why| {
        let url = local.as_ref().map_or(ANY_BANK, |local| &local.url);
        unknown(
            format!("another client's registration could not be read ({why})"),
            url,
        )
    })?;
    let first = local
        .as_ref()
        .map(|local| ("the bank on this machine", local.url.as_str()))
        .or_else(|| {
            voices
                .first()
                .map(|voice| (voice.who.as_str(), voice.url.as_str()))
        });
    let Some((who, url)) = first else {
        return Err(unknown(
            "this machine does not know your bank's address and token".into(),
            ANY_BANK,
        ));
    };
    if let Some(other) = voices.iter().find(|voice| !same_bank(&voice.url, url)) {
        return Err(unknown(
            format!(
                "this machine names two banks: {who} {url}, {} {}",
                other.who, other.url
            ),
            ANY_BANK,
        ));
    }
    let Some(needs_token) = probe.needs_token(url) else {
        return Err(Missing::Unanswered(format!(
            "the bank at {url} did not answer, so Antigravity's entry was not changed. {RETRY}"
        )));
    };
    if !needs_token {
        return Ok(Bank {
            url: url.to_owned(),
            credential: Credential::Bank(None),
        });
    }
    if let Some(Local {
        url,
        token: Some(token),
    }) = &local
    {
        return if probe.accepts(url, token) {
            Ok(Bank {
                url: url.clone(),
                credential: Credential::Bank(Some(token.clone())),
            })
        } else {
            Err(unknown(
                format!("the bank at {url} did not accept the token in its own configuration"),
                url,
            ))
        };
    }
    // Prefer a file nobody rewrites (the one the user chose, or paired).
    let mut files: Vec<(&Voice, &Path, String)> = Vec::new();
    for voice in &voices {
        let Some(file) = voice.file.as_deref() else {
            continue;
        };
        let token = file
            .is_absolute()
            .then(|| read_token(file))
            .flatten()
            .ok_or_else(|| {
                unknown(
                    format!(
                        "the token file {} names ({}) cannot be used",
                        voice.who,
                        file.display()
                    ),
                    url,
                )
            })?;
        files.push((voice, file, token));
    }
    files.sort_by_key(|(_, file, _)| entry::rewritten_in_place(config, file));
    let Some((voice, file, token)) = files.first() else {
        let literal = voices.iter().any(|voice| voice.literal);
        return Err(unknown(
            if literal {
                format!(
                    "the other clients keep the token for {url} in their own settings, not in a token file"
                )
            } else {
                format!("no other client on this machine names a token file for {url}")
            },
            url,
        ));
    };
    if let Some((other, ..)) = files.iter().find(|(_, _, held)| held != token) {
        return Err(unknown(
            format!(
                "{} and {} use different tokens for {url}",
                voice.who, other.who
            ),
            url,
        ));
    }
    if !probe.accepts(&voice.url, token) {
        return Err(unknown(
            format!(
                "the bank at {url} did not accept the token {} uses",
                voice.who
            ),
            url,
        ));
    }
    Ok(Bank {
        url: voice.url.clone(),
        credential: if entry::rewritten_in_place(config, file) {
            Credential::Bank(Some(token.clone()))
        } else {
            Credential::File(file.to_path_buf())
        },
    })
}

/// The entry in `config`, finished or repaired; `None` without one.
fn step(
    config: &Path,
    layout: &runtime::Layout,
    local: impl Fn() -> Option<Result<Local, String>>,
    voices: impl Fn() -> Result<Vec<Voice>, String>,
    probe: &dyn Probe,
) -> Option<Value> {
    let found = match entry::inspect(config, &layout.launcher) {
        Ok(Entry::Absent) => return None,
        found => found,
    };
    if let Err(why) = registrations::settled_antigravity(config) {
        return Some(result("left", why));
    }
    let current = |pair: &Pair| result("current", format!("Antigravity uses {}", pair.url));
    let found = match found {
        Err(why) => {
            return Some(result(
                "left",
                format!(
                    "{} was not changed: {why}. Correct it in Antigravity, then run pseudolife-mcp update --clients-only",
                    config.display()
                ),
            ));
        }
        Ok(found) => found,
    };
    // A file the user chose for this address stays while it can be read.
    let ours = |pair: &Pair| {
        pair.file
            .as_deref()
            .is_none_or(|file| entry::generated(config, file) || read_token(file).is_none())
    };
    let own = |pair: &Pair| match local().filter(|_| ours(pair)) {
        Some(Ok(local)) if same_bank(&local.url, &pair.url) => local.token.map(|token| Bank {
            url: pair.url.clone(),
            credential: Credential::Bank(Some(token)),
        }),
        _ => None,
    };
    let bank = match &found {
        Entry::Absent => return None,
        Entry::Custom => {
            return Some(result(
                "left",
                "the entry has its own command, arguments or settings, so it was not changed. Nothing to do if Antigravity reaches your bank",
            ));
        }
        Entry::Unproven(pair) => {
            return Some(result(
                "left",
                format!(
                    "the entry for {} was not written by the installer, so it was not changed. Nothing to do if Antigravity reaches your bank",
                    pair.url
                ),
            ));
        }
        Entry::Installed(pair) => {
            let held = pair.file.as_deref().map(read_token);
            match own(pair) {
                // The bank on this machine changed its token, or got one.
                Some(bank) => {
                    let Credential::Bank(Some(token)) = &bank.credential else {
                        return Some(current(pair));
                    };
                    if held == Some(Some(token.clone())) {
                        return Some(current(pair));
                    }
                    if !probe.accepts(&bank.url, token) {
                        return Some(result(
                            "failed",
                            format!(
                                "the bank at {} did not accept its configured token, so Antigravity's entry was not changed. {RETRY}",
                                bank.url
                            ),
                        ));
                    }
                    Ok(bank)
                }
                None if held != Some(None) => return Some(current(pair)),
                None => agreed(config, None, voices(), probe),
            }
        }
        Entry::Guide => match local().transpose() {
            Ok(local) => agreed(config, local, voices(), probe),
            Err(why) => Err(unknown(why, crate::daemon_url::DEFAULT_URL)),
        },
    };
    let bank = match bank {
        // An entry of ours keeps its own spelling of the same address.
        Ok(bank) => match &found {
            Entry::Installed(pair) if same_bank(&pair.url, &bank.url) => Bank {
                url: pair.url.clone(),
                ..bank
            },
            _ => bank,
        },
        Err(Missing::Unknown(why)) => return Some(result("left", why)),
        Err(Missing::Unanswered(why)) => return Some(result("failed", why)),
    };
    let base = match entry::local_token_base(config) {
        Ok(base) => base,
        Err(why) => return Some(result("left", why)),
    };
    let done = Setup {
        config,
        launcher: &layout.launcher,
        layout,
        url: &bank.url,
        credential: bank.credential,
        base,
        caller: Caller::Update,
    }
    .apply();
    Some(match done {
        Ok(Done::Unchanged) => result("current", format!("Antigravity uses {}", bank.url)),
        Ok(Done::Registered | Done::Repaired) => result(
            if found == Entry::Guide {
                "completed"
            } else {
                "repaired"
            },
            format!(
                "Antigravity now uses {}; restart it or refresh its MCP servers",
                bank.url
            ),
        ),
        Err(Refusal::Left(why)) => result("left", why),
        Err(Refusal::Failed(why)) => result("failed", format!("{why} {RETRY}")),
    })
}

impl Update {
    /// The Antigravity row of the client ladder, if this user has an entry.
    pub(in crate::cli::update) fn antigravity(&self) -> Option<Value> {
        let layout = runtime::default_layout().ok()?;
        let config = runtime::home().join(".gemini/config/mcp_config.json");
        let local = || {
            // A client machine's containers are not its bank.
            if self.report.tier == "client" {
                return None;
            }
            let container = match &self.maintainer_context {
                Some((args, env)) => {
                    engine::container(self, args, Some(env), super::super::DAEMON_SERVICE).ok()?
                }
                None => DAEMON_CONTAINER.to_owned(),
            };
            local(&engine::inspect(self, &container).ok()?, &self.o.daemon_url)
        };
        step(&config, &layout, local, voices, &Http)
    }
}

#[cfg(test)]
#[path = "antigravity_tests.rs"]
mod tests;
