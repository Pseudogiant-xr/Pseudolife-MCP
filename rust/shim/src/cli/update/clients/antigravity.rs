//! The Google Antigravity step: finish the old guide's two-setting entry,
//! and repair the installer's own entry, with what this machine already knows
//! about its bank.
//!
//! Nobody names a bank to an update, so an address and a token count as known
//! only as a pair the user already chose here: the local bank's own container
//! configuration, or what every other client's registration agrees on. One
//! that names another bank leaves the entry alone. Antigravity's own entry is
//! never a source. The step runs last and touches no other client's file.
use super::super::options::Origin;
use super::super::{DAEMON_CONTAINER, Update, engine, seams, truthy};
use super::result;
use crate::cli::installer::antigravity::{
    self as entry, Caller, Credential, Done, Entry, Pair, Refusal, Seen, Setup, read_token,
    same_bank, same_origin,
};
use crate::cli::installer::credentials::token_for;
use crate::runtime::{self, registrations};
use crate::setup::codex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const ANY_BANK: &str = "<your bank's address>";

/// The local bank as its running container is configured.
struct Local {
    url: String,
    /// Its token for this client: `None` when it names no token at all, an
    /// error when it names tokens for other clients only.
    token: Result<Option<String>, String>,
}

/// The bank another client's registration, or the environment, names, with the
/// token that registration itself pairs with its address.
#[derive(Clone)]
struct Voice {
    who: String,
    url: String,
    token: Held,
}

#[derive(Clone, PartialEq)]
enum Held {
    /// It names no token, or none that it binds to an address of its own.
    None,
    Token(String),
    /// The token in a file that the installer also fills for a bank on this
    /// machine. `settle` decides which of the two it is.
    Shared(String),
    /// A token that may belong elsewhere, and why: compared, never sent.
    Compared(String, &'static str),
    /// It names a token file that cannot be read.
    Unusable(PathBuf),
}

/// The address this machine agrees on and the token that belongs to it, or why
/// there is none: that matters only to a bank that asks for one.
struct Known {
    url: String,
    token: Result<String, Missing>,
}

const LOCAL_FILE: &str = "this machine has a bank of its own, and that file may belong to it";
const UNSEEN: &str = "this machine's own Docker did not say whether a bank is installed here, and that file may belong to it. Start Docker, or select its local context, and run the update again";
/// A proxy can route other paths of the MCP address to another server.
const MCP_ONLY: &str = "it is registered for the MCP address alone";

/// Why nothing is written: `Unknown` until the user acts, `Unanswered` when
/// the next run can succeed.
#[derive(Clone, Debug, PartialEq)]
enum Missing {
    Unknown(String),
    Unanswered(String),
    /// Nothing is missing.
    Nothing(String),
}

/// The command that repeats this step, with the address this run was given: a
/// client machine may have no other record of it, or one of another bank.
/// One that is no plain address can hold a credential and is not shown.
fn again(origin: Origin, url: &str) -> String {
    let command = "pseudolife-mcp update --clients-only";
    match crate::daemon_url::validate(url) {
        Ok(url) if origin != Origin::Default => {
            format!("{command} --daemon-url {}", entry::argument(&url))
        }
        _ => command.to_owned(),
    }
}

/// For a bank that asks for no token. Only the user decides on an entry that
/// Antigravity's own environment could give another bank's token, and
/// `connect` refuses such a bank on another machine.
fn open_bank(url: &str) -> String {
    if crate::daemon_url::is_loopback(url) {
        format!(
            "the bank at {url} asks for no token. Antigravity could send it one of another bank from its environment, so its entry was not changed. To use this bank anyway: {}",
            entry::open_command(url)
        )
    } else {
        format!(
            "the bank at {url} asks for no token, and such a bank must not be reached over a network, so Antigravity's entry was not changed. Once the bank has a token: {}",
            entry::connect_command(url, None)
        )
    }
}

fn unknown(why: String, url: &str) -> Missing {
    Missing::Unknown(format!(
        "{why}. Antigravity's entry was not changed. To finish it: {}",
        entry::connect_command(url, None)
    ))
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

/// Whether a Docker endpoint is this machine's, by its socket or named pipe;
/// `None` when it does not say, as for a loopback port that may be a tunnel.
fn on_this_machine(endpoint: &str) -> Option<bool> {
    if endpoint.starts_with("unix://") || endpoint.starts_with("npipe:////./pipe/") {
        return Some(true);
    }
    let host = reqwest::Url::parse(endpoint).ok()?.host_str()?.to_owned();
    (!crate::daemon_url::is_loopback(&format!("http://{host}"))).then_some(false)
}

/// The bank in the container `running` describes, when `url` is its own
/// loopback address.
fn local(running: &Value, url: &str) -> Option<Local> {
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
    let map = set("PSEUDOLIFE_MCP_TOKENS");
    let mapped = map.is_some();
    let token = match token_for("antigravity", map, set("PSEUDOLIFE_MCP_TOKEN")) {
        Ok(None) if mapped => Err(format!(
            "the bank at {url} has tokens for its clients, and none for antigravity"
        )),
        token => token,
    };
    Some(Local { url, token })
}

/// What the entry of `client` says about its bank. A stdio entry without an
/// address uses the environment's, then the default. That environment is the
/// client's, not ours, so such an entry can rule a bank out, but its token is
/// not known to belong to any address.
fn voice(
    config: &Path,
    client: &str,
    item: &Value,
    ambient: Option<&str>,
) -> Result<Voice, String> {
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
        let bearer = ["headers", "http_headers"]
            .iter()
            .filter_map(|key| item[*key].as_object())
            .flatten()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .and_then(|(_, value)| text(value))
            .and_then(|value| {
                // The daemon accepts the scheme in any case.
                let (scheme, token) = value.split_once(char::is_whitespace)?;
                let bearer = scheme.eq_ignore_ascii_case("bearer");
                bearer.then(|| token.trim().to_owned())
            });
        return Ok(Voice {
            url: parsed.origin().ascii_serialization(),
            who,
            token: bearer.map_or(Held::None, |token| Held::Compared(token, MCP_ONLY)),
        });
    }
    let env = &item["env"];
    let named = text(&env["PSEUDOLIFE_MCP_DAEMON_URL"]);
    let url = named
        .as_deref()
        .or(ambient)
        .unwrap_or(crate::daemon_url::DEFAULT_URL);
    let url = crate::daemon_url::validate(url).map_err(|_| unreadable())?;
    // The shim reads the file before the literal.
    let file = text(&env["PSEUDOLIFE_MCP_TOKEN_FILE"]).map(PathBuf::from);
    let token = match (file, text(&env["PSEUDOLIFE_MCP_TOKEN"])) {
        _ if named.is_none() => Held::None,
        (Some(file), _) => match file.is_absolute().then(|| read_token(&file)).flatten() {
            Some(token) if entry::local_client_file(config, &file) => Held::Shared(token),
            Some(token) => Held::Token(token),
            None => Held::Unusable(file),
        },
        (None, Some(token)) => Held::Token(token),
        (None, None) => Held::None,
    };
    Ok(Voice { who, url, token })
}

/// A client's default file can belong to the bank its registration names or to
/// a bank on this machine, so its token counts only when there is no bank here.
/// `container` says so, and is asked after the files were read.
fn settle(mut voices: Vec<Voice>, container: impl Fn() -> Option<bool>) -> Vec<Voice> {
    let shared = |voice: &Voice| matches!(voice.token, Held::Shared(_));
    if !voices.iter().any(shared) {
        return voices;
    }
    let container = container();
    for voice in &mut voices {
        if let Held::Shared(token) = &voice.token {
            let token = token.clone();
            voice.token = match container {
                Some(false) => Held::Token(token),
                Some(true) => Held::Compared(token, LOCAL_FILE),
                None => Held::Compared(token, UNSEEN),
            };
        }
    }
    voices
}

fn voices(config: &Path) -> Result<Vec<Voice>, String> {
    let ambient = std::env::var("PSEUDOLIFE_MCP_DAEMON_URL")
        .ok()
        .filter(|url| !url.trim().is_empty());
    let mut found = Vec::new();
    registrations::visit_entries(&|_| true, &mut |client, _, _, item| {
        found.push(voice(config, client, item, ambient.as_deref())?);
        Ok(())
    })?;
    // The copy of the address that Claude Code's hooks use.
    let settings = registrations::claude_config_dir().join("settings.json");
    let settings = super::read_json(&settings)?;
    if settings["env"]["PSEUDOLIFE_MCP_DAEMON_URL"].is_string() {
        let item = json!({"command": "", "env": settings["env"]});
        found.push(voice(config, "Claude Code's settings.json", &item, None)?);
    }
    // Codex's setup writes its token copy before this record, so a run that
    // stopped between the two leaves a token of another bank behind: the
    // record can rule a bank out, but its token is never used.
    let connection = codex::connection_path(&registrations::codex_home());
    if let Some((url, _)) = codex::read_connection(&connection).map_err(|e| e.to_string())? {
        found.push(Voice {
            who: "Codex's saved connection".to_owned(),
            url: codex::validated_daemon_url(&url).map_err(|e| e.to_string())?,
            token: Held::None,
        });
    }
    if let Some(url) = ambient {
        found.push(Voice {
            who: "PSEUDOLIFE_MCP_DAEMON_URL in the environment".to_owned(),
            url: crate::daemon_url::validate(&url)
                .map_err(|_| "PSEUDOLIFE_MCP_DAEMON_URL in the environment is not an address")?,
            token: Held::None,
        });
    }
    Ok(found)
}

#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Accepted,
    Refused,
    /// No reply, or one that says nothing about the token.
    Unclear,
}
/// How a bank answers, so the decision is tested without a network.
trait Probe {
    /// `None` when it does not answer, else whether it needs a token.
    fn needs_token(&self, url: &str) -> Option<bool>;
    fn accepts(&self, url: &str, token: &str) -> Answer;
}
struct Http;
impl Probe for Http {
    fn needs_token(&self, url: &str) -> Option<bool> {
        let (status, body) = seams::bounded_get(url, "/health", None)?;
        (200..300)
            .contains(&status)
            .then(|| truthy(&body["auth"]))
            .filter(|_| body.is_object())
    }
    fn accepts(&self, url: &str, token: &str) -> Answer {
        match seams::bounded_get(url, "/api/facts?limit=1", Some(token)) {
            Some((200..300, body)) if body["entries"].is_array() && !truthy(&body["error"]) => {
                Answer::Accepted
            }
            Some((401 | 403, _)) => Answer::Refused,
            _ => Answer::Unclear,
        }
    }
}

/// What this machine's own configuration agrees on. Nothing is sent. An entry
/// of our own already names its bank, `named`, so a command to finish it never
/// names another one, not even another spelling: `localhost` can be another
/// bank than 127.0.0.1.
fn known(
    named: Option<&str>,
    local: Option<Local>,
    voices: Result<Vec<Voice>, String>,
) -> Result<Known, Missing> {
    let any = named.unwrap_or(ANY_BANK);
    let voices = voices.map_err(|why| {
        let url = local
            .as_ref()
            .map_or(any, |local| named.unwrap_or(&local.url));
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
            any,
        ));
    };
    if let Some(other) = voices.iter().find(|voice| !same_bank(&voice.url, url)) {
        return Err(unknown(
            format!(
                "this machine names two banks: {who} {url}, {} {}",
                other.who, other.url
            ),
            any,
        ));
    }
    let url = url.to_owned();
    Ok(match local.map(|local| local.token) {
        Some(Ok(Some(token))) => Known {
            url,
            token: Ok(token),
        },
        // Never another client's token when this bank gives each its own.
        Some(Err(why)) => Known {
            token: Err(unknown(why, named.unwrap_or(&url))),
            url,
        },
        Some(Ok(None)) | None => match shared_token(&voices, &url) {
            // A token goes only to the address its own registration names.
            Ok((url, token)) => Known {
                url,
                token: Ok(token),
            },
            Err(why) => Known {
                token: Err(unknown(why, named.unwrap_or(&url))),
                url,
            },
        },
    })
}

/// The one token every client uses, with the address its registration names.
fn shared_token(voices: &[Voice], url: &str) -> Result<(String, String), String> {
    let mut agreed: Option<(&Voice, &String)> = None;
    let mut why = format!("no other client on this machine names a token for {url}");
    // The tokens that are only compared come last.
    let (sent, compared): (Vec<_>, Vec<_>) = voices
        .iter()
        .partition(|voice| !matches!(voice.token, Held::Compared(..)));
    for voice in sent.into_iter().chain(compared) {
        match (&voice.token, agreed) {
            (Held::Unusable(file), _) => {
                return Err(format!(
                    "the token file {} names ({}) cannot be used",
                    voice.who,
                    file.display()
                ));
            }
            (Held::Token(token), None) => agreed = Some((voice, token)),
            (Held::Token(token) | Held::Compared(token, _), Some((first, held)))
                if token != held =>
            {
                return Err(format!(
                    "{} and {} use different tokens for {url}",
                    first.who, voice.who
                ));
            }
            (Held::Compared(_, reason), None) => {
                why = format!(
                    "the token {} uses for {url} was not taken, because {reason}",
                    voice.who
                );
            }
            // `settle` leaves no shared one.
            (Held::None | Held::Shared(_), _) | (Held::Token(_) | Held::Compared(..), Some(_)) => {}
        }
    }
    agreed
        .map(|(voice, token)| (voice.url.clone(), token.clone()))
        .ok_or(why)
}

/// The credential for an entry, once the bank itself has accepted it.
fn checked(known: &Known, named: Option<&str>, probe: &dyn Probe) -> Result<Credential, Missing> {
    let url = &known.url;
    let unanswered = || {
        Missing::Unanswered(format!(
            "the bank at {url} did not answer, so Antigravity's entry was not changed."
        ))
    };
    if !probe.needs_token(url).ok_or_else(unanswered)? {
        if let Some(own) = named {
            return Err(Missing::Unknown(open_bank(own)));
        }
        // An entry without a token file takes a token from Antigravity's own
        // environment, which may belong to another bank. So none is written:
        // at the default address the guide's two settings already do.
        // Exactly that address: `localhost` can be another bank.
        if url == crate::daemon_url::DEFAULT_URL {
            return Err(Missing::Nothing(format!(
                "the bank at {url} asks for no token, so Antigravity needs no other settings"
            )));
        }
        return Err(Missing::Unknown(open_bank(url)));
    }
    let token = known.token.as_ref().map_err(Clone::clone)?;
    match probe.accepts(url, token) {
        // What was checked is what gets published: a file another client
        // names can later hold the token of another bank.
        Answer::Accepted => Ok(Credential::Bank(Some(token.clone()))),
        Answer::Refused => Err(unknown(
            format!("the bank at {url} did not accept the token this machine has for it"),
            named.unwrap_or(url),
        )),
        Answer::Unclear => Err(unanswered()),
    }
}

/// The entry in `config`, finished or repaired; `None` without one.
fn step(
    config: &Path,
    layout: &runtime::Layout,
    local: impl Fn() -> Option<Local>,
    voices: impl Fn() -> Result<Vec<Voice>, String>,
    probe: &dyn Probe,
    again: &str,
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
                    "{} was not changed: {why}. Correct it in Antigravity, then run {again}",
                    config.display()
                ),
            ));
        }
        Ok(found) => found,
    };
    // What is wrong with an entry of our own that needs a repair.
    let mut broken = None;
    let mut held = None;
    let known = match &found {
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
        Entry::Guide => known(None, local(), voices()),
        Entry::Installed(pair) => {
            // The bank decides whether our entry works, not what the other
            // clients hold: a token it accepts is nobody's to replace.
            held = pair.file.as_deref().map(read_token);
            let answer = match &held {
                None => match probe.needs_token(&pair.url) {
                    Some(false) => Answer::Accepted,
                    Some(true) => Answer::Refused,
                    None => Answer::Unclear,
                },
                Some(None) => Answer::Refused,
                Some(Some(token)) => probe.accepts(&pair.url, token),
            };
            if answer == Answer::Accepted {
                return Some(current(pair));
            }
            let known = match local() {
                // The entry can mean this bank or another one, and another
                // client's token at its address is no better: this bank may
                // give each client its own.
                Some(local)
                    if same_bank(&local.url, &pair.url) && !same_origin(&local.url, &pair.url) =>
                {
                    Err(unknown(
                        format!(
                            "the bank on this machine is at {}, which can be another one",
                            local.url
                        ),
                        &pair.url,
                    ))
                }
                local => {
                    let local = local.filter(|local| same_origin(&local.url, &pair.url));
                    known(Some(&pair.url), local, voices())
                }
            };
            if answer == Answer::Unclear {
                let newer = known
                    .ok()
                    .and_then(|known| known.token.ok())
                    .is_some_and(|token| held != Some(Some(token)));
                return Some(result(
                    if newer { "failed" } else { "left" },
                    format!(
                        "the bank at {} did not answer, so Antigravity's connection was not checked and its entry was not changed. Retry: {again}",
                        pair.url
                    ),
                ));
            }
            broken = Some(if held == Some(None) {
                "Antigravity's token file cannot be used".to_owned()
            } else {
                format!(
                    "the bank at {} does not accept Antigravity's token",
                    pair.url
                )
            });
            known
        }
    };
    let named = match &found {
        Entry::Installed(pair) => Some(pair.url.as_str()),
        _ => None,
    };
    let bank = known.and_then(|known| {
        if let Some(own) = named
            && !same_origin(&known.url, own)
        {
            return Err(unknown(format!("the other clients use {}", known.url), own));
        }
        let credential = checked(&known, named, probe)?;
        Ok((known.url, credential))
    });
    let (url, credential) = match bank {
        Ok(bank) => bank,
        Err(Missing::Unknown(why)) => {
            // Pairing needs a bank with tokens, whatever the others use.
            let why = match named {
                Some(own) if held == Some(None) && probe.needs_token(own) == Some(false) => {
                    open_bank(own)
                }
                _ => why,
            };
            return Some(result(
                "left",
                match broken {
                    Some(broken) => format!("{broken}, and {why}"),
                    None => why,
                },
            ));
        }
        Err(Missing::Unanswered(why)) => {
            return Some(result("failed", format!("{why} Retry: {again}")));
        }
        Err(Missing::Nothing(why)) => return Some(result("current", why)),
    };
    let base = match entry::local_token_base(config) {
        Ok(base) => base,
        Err(why) => return Some(result("left", why)),
    };
    let seen = Seen {
        entry: found.clone(),
        token: held,
    };
    let done = Setup {
        config,
        launcher: &layout.launcher,
        layout,
        url: &url,
        credential,
        base,
        caller: Caller::Update,
        seen: Some(&seen),
    }
    .apply();
    Some(match done {
        Ok(Done::Unchanged) => result("current", format!("Antigravity uses {url}")),
        Ok(Done::Elsewhere(named)) => result(
            "left",
            format!("the entry names {named} by now, so it was not changed"),
        ),
        Ok(Done::Registered | Done::Repaired | Done::Moved(_)) => result(
            if found == Entry::Guide {
                "completed"
            } else {
                "repaired"
            },
            format!("Antigravity now uses {url}; restart it or refresh its MCP servers"),
        ),
        Err(Refusal::Left(why)) => result("left", why),
        Err(Refusal::Failed(why)) => result("failed", format!("{why} Retry: {again}")),
    })
}

impl Update {
    /// The Docker endpoint in use, and whether it is this machine's.
    fn docker_endpoint(&self) -> (String, Option<bool>) {
        let (code, endpoint) =
            self.docker_call(&["context", "inspect", "-f", "{{.Endpoints.docker.Host}}"]);
        let endpoint = endpoint.trim().to_owned();
        let here = on_this_machine(&endpoint).filter(|_| code == 0);
        (endpoint, here)
    }

    /// Whether this machine has the daemon's container. Only its own engine can
    /// say that there is none; without Docker there cannot be one.
    fn container_here(&self) -> Option<bool> {
        if !self.docker_installed() {
            return Some(false);
        }
        let (endpoint, here) = self.docker_endpoint();
        if here != Some(true) {
            return None;
        }
        self.container_at(&["--host", &endpoint])
    }

    /// The Antigravity row of the client ladder, if this user has an entry.
    pub(in crate::cli::update) fn antigravity(&self) -> Option<Value> {
        let layout = runtime::default_layout().ok()?;
        let config = runtime::home().join(".gemini/config/mcp_config.json");
        let local = || {
            // A client machine's containers are not its bank.
            if self.report.tier == "client" {
                return None;
            }
            // This host has a bank. When Docker does not show how it is set
            // up, its token rules are unknown.
            let unseen = || {
                let url = crate::daemon_url::validate(&self.o.daemon_url).ok()?;
                crate::daemon_url::is_loopback(&url).then(|| Local {
                    token: Err(format!(
                        "Docker did not show how the bank at {url} is set up"
                    )),
                    url,
                })
            };
            let container = match &self.maintainer_context {
                Some((args, env)) => {
                    match engine::container(self, args, Some(env), super::super::DAEMON_SERVICE) {
                        Ok(container) => container,
                        Err(_) => return unseen(),
                    }
                }
                None => DAEMON_CONTAINER.to_owned(),
            };
            let (endpoint, here) = self.docker_endpoint();
            // A remote engine publishes its ports on its own machine. The
            // local one is named in the call that reads the token, so that a
            // changed Docker context cannot answer from another machine.
            let (code, running) = match here {
                Some(true) => self.docker_call(&["--host", &endpoint, "inspect", &container]),
                Some(false) => return None,
                None => self.docker_call(&["inspect", &container]),
            };
            let running = serde_json::from_str::<Value>(&running)
                .ok()
                .filter(|_| code == 0);
            let Some(running) = running else {
                return unseen();
            };
            let bank = local(running.get(0)?, &self.o.daemon_url)?;
            Some(match here {
                Some(_) => bank,
                // Its container may be the bank here, so no other client's
                // token stands in for the one it names.
                None => Local {
                    token: Err(format!(
                        "Docker did not say whether the bank at {} runs on this machine",
                        bank.url
                    )),
                    ..bank
                },
            })
        };
        let voices = || {
            let found = voices(&config)?;
            Ok(settle(found, || self.container_here()))
        };
        let again = again(self.o.origin, &self.o.daemon_url);
        step(&config, &layout, local, voices, &Http, &again)
    }
}

#[cfg(test)]
#[path = "antigravity_tests.rs"]
mod tests;
