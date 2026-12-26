//! The bank this computer runs itself, as its container describes it.
//!
//! An address is this computer's own bank only when all three hold: it is a
//! loopback address at a port the container publishes there, what answers
//! shows the container's own fingerprint, and it accepts the token (which
//! the caller asks before it changes an entry). The fingerprint alone proves
//! nothing: anybody can read one, and a restored copy of a bank shows the
//! same. A stopped container is not started for this.
use super::folders::Health;
use serde_json::Value;
use std::time::Duration;

/// Docker's command line; the exit code and what it printed.
pub(in crate::cli) trait Docker {
    /// Without one there is no container here.
    fn installed(&self) -> bool;
    fn call(&self, arguments: &[&str]) -> (i32, String);
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::cli) enum Local {
    /// This computer has no bank of its own.
    None,
    /// Docker did not say.
    Unknown,
    Own(OwnBank),
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::cli) struct OwnBank {
    /// Where Docker publishes the daemon: the address of the host, the port.
    ports: Vec<(String, u16)>,
    /// The fingerprint, asked inside the container.
    bank: Option<String>,
    /// `PSEUDOLIFE_MCP_TOKENS` and `PSEUDOLIFE_MCP_TOKEN` as it runs.
    map: Option<String>,
    single: Option<String>,
}

/// It holds tokens.
impl std::fmt::Debug for Local {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Unknown => f.write_str("Unknown"),
            Self::Own(own) => f
                .debug_struct("Own")
                .field("ports", &own.ports)
                .field("bank", &own.bank)
                .finish_non_exhaustive(),
        }
    }
}

const DAEMON_PORT: &str = "8765/tcp";

impl Local {
    /// Ask Docker about the container named `container`. `pause` waits
    /// between two looks at a daemon that is still finding its identity.
    pub(in crate::cli) fn find(
        docker: &impl Docker,
        container: &str,
        mut pause: impl FnMut(Duration),
    ) -> Self {
        if !docker.installed() {
            return Self::None;
        }
        // A remote engine publishes its ports on its own machine. The local
        // one is named in every call, so that a context changed in between
        // cannot answer from another machine.
        let (code, endpoint) =
            docker.call(&["context", "inspect", "-f", "{{.Endpoints.docker.Host}}"]);
        let endpoint = endpoint.trim().to_owned();
        match on_this_machine(&endpoint).filter(|_| code == 0) {
            Some(true) => {}
            Some(false) => return Self::None,
            None => return Self::Unknown,
        }
        let (code, told) = docker.call(&["--host", &endpoint, "inspect", container]);
        if code != 0 {
            let told = told.to_ascii_lowercase();
            let absent = told.contains("no such object") || told.contains("no such container");
            return if absent { Self::None } else { Self::Unknown };
        }
        let Some(told) = serde_json::from_str::<Value>(&told)
            .ok()
            .and_then(|all| all.get(0).cloned())
        else {
            return Self::Unknown;
        };
        let mut own = OwnBank::read(&told);
        if told["State"]["Running"] == true {
            // Not measured; the daemon tries its identity again after 5 to 60
            // seconds, and an update that waited longer would look stuck.
            const LOOKS: u32 = 30;
            for look in 0..LOOKS {
                if look > 0 {
                    pause(Duration::from_secs(2));
                }
                let (code, health) = docker.call(&[
                    "--host",
                    &endpoint,
                    "exec",
                    container,
                    "curl",
                    "-s",
                    "--max-time",
                    "5",
                    "http://127.0.0.1:8765/health",
                ]);
                let health: Value = serde_json::from_str(health.trim()).unwrap_or(Value::Null);
                own.bank = health["bank"].as_str().map(str::to_owned);
                let waiting = health["pending"]
                    .as_array()
                    .is_some_and(|pending| pending.iter().any(|step| step == "bank_identity"));
                if own.bank.is_some() || code != 0 || !waiting {
                    break;
                }
            }
        }
        Self::Own(own)
    }

    /// Whether `url`, which answered with `health`, is this computer's bank
    /// and can be no other: `localhost` is a name for two addresses, and a
    /// tunnel to another bank can hold the one that Docker does not.
    pub(in crate::cli) fn is(&self, url: &str, health: &Health) -> bool {
        let named = reqwest::Url::parse(url)
            .is_ok_and(|url| url.host_str().is_some_and(|host| host == "localhost"));
        !named && self.reached(url, health)
    }

    /// Whether this computer's bank answered at `url` just now.
    pub(in crate::cli) fn reached(&self, url: &str, health: &Health) -> bool {
        self.shows(health) && self.may_be(url)
    }

    /// Whether what answered shows the fingerprint of this computer's bank,
    /// as every copy of it does.
    pub(in crate::cli) fn shows(&self, health: &Health) -> bool {
        // Two unknown fingerprints are not the same one.
        matches!(self, Self::Own(own) if own.bank.is_some() && own.bank == health.bank)
    }

    /// Whether `url` is a loopback address at which the container answers,
    /// so far as an address can tell.
    pub(in crate::cli) fn may_be(&self, url: &str) -> bool {
        matches!(self, Self::Own(own) if own.published(url))
    }

    /// Whether this is one of the bank's own tokens.
    pub(in crate::cli) fn holds(&self, token: &str) -> bool {
        let Self::Own(own) = self else { return false };
        own.single.as_deref() == Some(token)
            || own
                .map
                .as_deref()
                .is_some_and(|map| parse_token_map(map).iter().any(|(held, _)| held == token))
    }

    /// The bank's token for `principal`: its own, else the one for everybody.
    pub(in crate::cli) fn token(&self, principal: &str) -> Result<Option<String>, String> {
        match self {
            Self::Own(own) => token_for(principal, own.map.clone(), own.single.clone()),
            Self::None | Self::Unknown => Ok(None),
        }
    }
}

impl OwnBank {
    fn read(container: &Value) -> Self {
        let set = |name: &str| {
            container["Config"]["Env"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item.as_str()?.split_once('='))
                .find(|(key, value)| *key == name && !value.trim().is_empty())
                .map(|(_, value)| value.to_owned())
        };
        Self {
            ports: container["NetworkSettings"]["Ports"][DAEMON_PORT]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|bound| {
                    Some((
                        bound["HostIp"].as_str().unwrap_or_default().to_owned(),
                        bound["HostPort"].as_str()?.parse().ok()?,
                    ))
                })
                .collect(),
            bank: None,
            map: set("PSEUDOLIFE_MCP_TOKENS"),
            single: set("PSEUDOLIFE_MCP_TOKEN"),
        }
    }

    fn published(&self, url: &str) -> bool {
        let Ok(parsed) = reqwest::Url::parse(url) else {
            return false;
        };
        if parsed.scheme() != "http" || !crate::daemon_url::is_loopback(url) {
            return false;
        }
        let host = parsed.host_str().unwrap_or_default();
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let on: &[&str] = match bare {
            // The name can mean either; the fingerprint says which answered.
            "localhost" => &["127.0.0.1", "0.0.0.0", "", "::1", "::"],
            _ if bare.contains(':') => &[bare, "::"],
            _ => &[bare, "0.0.0.0", ""],
        };
        self.ports.iter().any(|(host, port)| {
            on.contains(&host.as_str()) && Some(*port) == parsed.port_or_known_default()
        })
    }
}

/// `PSEUDOLIFE_MCP_TOKENS` (`token:principal,...`) as Python's
/// `parse_token_map` reads it: ordered `(token, principal)` pairs, the
/// principal lowercased, malformed entries and the reserved `default` and
/// `maintainer` principals skipped, the first of a duplicated token kept.
pub(in crate::cli) fn parse_token_map(raw: &str) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in raw.split(',') {
        // rpartition: principals cannot contain ":", tokens may.
        let Some((token, name)) = part.trim().rsplit_once(':') else {
            continue;
        };
        let (token, name) = (token.trim(), name.trim().to_lowercase());
        if token.is_empty() || name.is_empty() || name == "default" || name == "maintainer" {
            continue;
        }
        if !pairs.iter().any(|(t, _)| t == token) {
            pairs.push((token.to_owned(), name));
        }
    }
    pairs
}

/// The token a bank with this token map and singular token has for a client.
pub(in crate::cli) fn token_for(
    principal: &str,
    map: Option<String>,
    single: Option<String>,
) -> Result<Option<String>, String> {
    if let Some(raw) = map.filter(|r| !r.trim().is_empty()) {
        let wanted = principal.to_lowercase();
        let mut matches: Vec<String> = parse_token_map(&raw)
            .into_iter()
            .filter(|(_, name)| *name == wanted)
            .map(|(token, _)| token)
            .collect();
        if matches.len() > 1 {
            return Err(format!(
                "the daemon token map holds {} tokens for principal '{principal}'; keep exactly one",
                matches.len()
            ));
        }
        if let Some(token) = matches.pop() {
            return Ok(Some(token));
        }
    }
    Ok(single)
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

#[cfg(test)]
impl OwnBank {
    pub(super) fn fixture(port: u16, bank: &str, map: Option<&str>, single: Option<&str>) -> Self {
        Self {
            ports: vec![("127.0.0.1".into(), port)],
            bank: Some(bank.into()),
            map: map.map(str::to_owned),
            single: single.map(str::to_owned),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    const HERE: &str = "unix:///var/run/docker.sock";

    /// Docker with one container; each call takes the next `health`.
    struct Fake {
        endpoint: &'static str,
        container: (i32, String),
        health: RefCell<Vec<Value>>,
        calls: RefCell<Vec<String>>,
    }
    impl Fake {
        fn new(container: Value, health: Vec<Value>) -> Self {
            Self {
                endpoint: HERE,
                container: (0, json!([container]).to_string()),
                health: RefCell::new(health),
                calls: RefCell::default(),
            }
        }
    }
    impl Docker for Fake {
        fn installed(&self) -> bool {
            true
        }
        fn call(&self, arguments: &[&str]) -> (i32, String) {
            self.calls.borrow_mut().push(arguments.join(" "));
            if arguments[0] == "context" {
                return (0, format!("{}\n", self.endpoint));
            }
            assert_eq!(arguments[..2], ["--host", self.endpoint]);
            match arguments[2] {
                "inspect" => self.container.clone(),
                "exec" => (0, self.health.borrow_mut().remove(0).to_string()),
                other => panic!("{other}"),
            }
        }
    }

    fn container(running: bool) -> Value {
        json!({
            "State": {"Running": running},
            "Config": {"Env": ["PSEUDOLIFE_MCP_TOKENS=t-codex:codex, t-claude:claude-code",
                               "PSEUDOLIFE_MCP_TOKEN=t-all", "OTHER=x"]},
            "NetworkSettings": {"Ports": {"8765/tcp": [
                {"HostIp": "127.0.0.1", "HostPort": "8765"}]}}
        })
    }

    fn health(bank: Option<&str>) -> Health {
        Health {
            auth: true,
            bank: bank.map(str::to_owned),
        }
    }

    #[test]
    fn all_of_address_port_and_fingerprint_make_it_this_computers_bank() {
        let fake = Fake::new(container(true), vec![json!({"bank": "aa"})]);
        let local = Local::find(&fake, "daemon", |_| {});
        for (url, bank, own) in [
            ("http://127.0.0.1:8765", Some("aa"), true),
            // It answers there now, and need not the next time.
            ("http://localhost:8765/", Some("aa"), false),
            ("http://127.0.0.2:8765", Some("aa"), false),
            // Another fingerprint, or none on either side.
            ("http://127.0.0.1:8765", Some("bb"), false),
            ("http://127.0.0.1:8765", None, false),
            // The same fingerprint at an address that is not the container's.
            ("http://127.0.0.1:8766", Some("aa"), false),
            ("http://[::1]:8765", Some("aa"), false),
            ("https://127.0.0.1:8765", Some("aa"), false),
            ("https://bank.example.com:8765", Some("aa"), false),
            ("http://10.0.0.5:8765", Some("aa"), false),
        ] {
            assert_eq!(local.is(url, &health(bank)), own, "{url} {bank:?}");
        }
        assert!(local.reached("http://localhost:8765/", &health(Some("aa"))));
        assert!(!local.reached("http://localhost:8765/", &health(Some("bb"))));
        assert_eq!(local.token("codex"), Ok(Some("t-codex".into())));
        assert_eq!(local.token("gemini"), Ok(Some("t-all".into())));
        for token in ["t-codex", "t-claude", "t-all"] {
            assert!(local.holds(token));
        }
        assert!(!local.holds("x") && !Local::None.holds("x"));
        assert!(!format!("{local:?}").contains("t-all"));
    }

    #[test]
    fn a_daemon_that_is_still_finding_its_identity_is_waited_for() {
        let waiting = json!({"bank": null, "pending": ["bank_identity"]});
        let fake = Fake::new(
            container(true),
            vec![waiting.clone(), waiting, json!({"bank": "aa"})],
        );
        let mut pauses = 0;
        let local = Local::find(&fake, "daemon", |_| pauses += 1);
        assert!(local.is("http://127.0.0.1:8765", &health(Some("aa"))));
        assert_eq!(pauses, 2);
        // One that has none and gets none is not waited for.
        let fake = Fake::new(container(true), vec![json!({"bank": null, "pending": []})]);
        let local = Local::find(&fake, "daemon", |_| panic!("waited"));
        assert!(!local.is("http://127.0.0.1:8765", &health(None)));
    }

    #[test]
    fn a_stopped_container_is_not_started_and_still_tells_its_tokens() {
        let fake = Fake::new(container(false), vec![]);
        let local = Local::find(&fake, "daemon", |_| {});
        assert!(local.holds("t-all"));
        assert!(!local.is("http://127.0.0.1:8765", &health(None)));
        assert!(
            fake.calls
                .borrow()
                .iter()
                .all(|call| !call.contains("start") && !call.contains("exec"))
        );
    }

    #[test]
    fn docker_elsewhere_or_without_an_answer_is_told_apart() {
        let mut fake = Fake::new(container(true), vec![]);
        fake.endpoint = "ssh://user@other.example.com";
        assert_eq!(Local::find(&fake, "daemon", |_| {}), Local::None);
        fake.endpoint = "tcp://127.0.0.1:2375";
        assert_eq!(Local::find(&fake, "daemon", |_| {}), Local::Unknown);
        fake.endpoint = HERE;
        fake.container = (1, "Error: No such object: daemon".into());
        assert_eq!(Local::find(&fake, "daemon", |_| {}), Local::None);
        fake.container = (1, "Cannot connect to the Docker daemon".into());
        assert_eq!(Local::find(&fake, "daemon", |_| {}), Local::Unknown);
    }
}
