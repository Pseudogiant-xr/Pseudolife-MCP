//! The bank this computer runs itself, as its container describes it.
//!
//! An address is this computer's own bank only when all three hold: it is a
//! loopback address at a port the container publishes there, what answers
//! shows the container's own fingerprint, and it accepts the token (which
//! the caller asks before it changes an entry). The fingerprint alone proves
//! nothing: anybody can read one, and a restored copy of a bank shows the
//! same. A stopped container is not started for this.
//!
//! An installer asks before it has a daemon that answers: [`leads`] goes by
//! the port alone, and what answers can only speak against it. Only the
//! address that `expose` set up needs an answer of this bank.
use super::folders::Health;
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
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

/// Why an address is not known to lead to this computer's own bank.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) enum Why {
    NoDocker,
    /// The program that `PSEUDOLIFE_DOCKER` names does not start.
    NotStarted,
    /// Docker works on another computer.
    Elsewhere,
    /// Docker does not say on which computer it works.
    Unplaced,
    /// Docker says nothing about its container.
    Silent,
    NoContainer,
    /// The container publishes no port at an address that this computer has;
    /// one that is stopped or restarts publishes none.
    NoPort,
    /// The container publishes another address: this one.
    At(String),
    /// `localhost` means this address too, and something else answers there;
    /// the container's own is the second one.
    Shared(IpAddr, String),
    /// The bank that answers shows another fingerprint.
    AnotherBank,
}

/// What this computer's network says about an address.
pub(in crate::cli) trait Network {
    /// Whether it is one of this computer's addresses.
    fn holds(&self, ip: IpAddr) -> bool;
    /// Whether nobody listens there.
    fn closed(&self, ip: IpAddr, port: u16) -> bool;
    /// Whether it is this computer's, and passed on to the same port of
    /// 127.0.0.1, as `expose` sets it up.
    fn forwards(&self, ip: IpAddr, port: u16) -> bool;
}

/// The container as Docker describes it.
struct Container {
    endpoint: String,
    running: bool,
    own: OwnBank,
}

impl Container {
    fn inspect(docker: &impl Docker, name: &str) -> Result<Self, Why> {
        if !docker.installed() {
            return Err(Why::NoDocker);
        }
        // A remote engine publishes its ports on its own machine. The local
        // one is named in every call, so that a context changed in between
        // cannot answer from another machine.
        let (code, endpoint) =
            docker.call(&["context", "inspect", "-f", "{{.Endpoints.docker.Host}}"]);
        let endpoint = endpoint.trim().to_owned();
        match on_this_machine(&endpoint).filter(|_| code == 0) {
            Some(true) => {}
            Some(false) => return Err(Why::Elsewhere),
            None if endpoint == crate::cli::update::seams::MISSING => return Err(Why::NotStarted),
            None => return Err(Why::Unplaced),
        }
        let (code, told) = docker.call(&["--host", &endpoint, "inspect", name]);
        if code != 0 {
            let absent = crate::cli::update::seams::says_no_container(&told);
            return Err(if absent {
                Why::NoContainer
            } else {
                Why::Silent
            });
        }
        let told = serde_json::from_str::<Value>(&told)
            .ok()
            .and_then(|all| all.get(0).cloned())
            .ok_or(Why::Silent)?;
        Ok(Self {
            running: told["State"]["Running"] == true,
            own: OwnBank::read(&told),
            endpoint,
        })
    }

    /// `/health`, asked inside the container; the exit code and the answer.
    fn health(&self, docker: &impl Docker, name: &str) -> (i32, Value) {
        let (code, health) = docker.call(&[
            "--host",
            &self.endpoint,
            "exec",
            name,
            // Docker can give the container a proxy for other computers.
            "curl",
            "--noproxy",
            "*",
            "-s",
            "--max-time",
            "5",
            "http://127.0.0.1:8765/health",
        ]);
        let health = serde_json::from_str(health.trim()).unwrap_or(Value::Null);
        (code, health)
    }
}

/// Whether `url` leads to the bank in this computer's container, so that an
/// installer may give an app this bank's token for it. Docker's word about
/// the port decides. `health` asks what answers at `url`, and only when the port
/// is right: nothing does while the container starts. At the address that
/// `expose` set up, this computer's bank has to answer.
pub(in crate::cli) fn leads(
    docker: &impl Docker,
    network: &impl Network,
    name: &str,
    url: &str,
    health: impl FnOnce() -> Option<Health>,
) -> Result<(), Why> {
    let container = Container::inspect(docker, name)?;
    let own = &container.own;
    let at = Why::At(own.address(network).ok_or(Why::NoPort)?);
    let (hosts, port) = meant(url).ok_or(at.clone())?;
    let direct = |ip: IpAddr| own.publishes(ip, port, |ip| network.holds(ip));
    let (ours, others): (Vec<IpAddr>, Vec<IpAddr>) = hosts.into_iter().partition(|ip| {
        direct(*ip)
            || (own.publishes(Ipv4Addr::LOCALHOST.into(), port, |ip| ip.is_loopback())
                && network.forwards(*ip, port))
    });
    let Some(ip) = ours.first() else {
        return Err(at);
    };
    if let Some(other) = others.into_iter().find(|ip| !network.closed(*ip, port)) {
        return Err(Why::Shared(other, origin(*ip, port)));
    }
    let mut same = false;
    if let Some(shown) = health().and_then(|health| health.bank) {
        let (_, health) = container.health(docker, name);
        match health["bank"].as_str() {
            Some(bank) if bank != shown => return Err(Why::AnotherBank),
            bank => same = bank.is_some(),
        }
    }
    if same || direct(*ip) { Ok(()) } else { Err(at) }
}

/// Where this computer's Docker publishes the container.
pub(in crate::cli) fn published(
    docker: &impl Docker,
    network: &impl Network,
    name: &str,
) -> Option<String> {
    Container::inspect(docker, name).ok()?.own.address(network)
}

/// The addresses that `url` means, and its port. A name other than
/// `localhost` can mean another computer tomorrow, and the container speaks
/// plain HTTP: `None` for both.
fn meant(url: &str) -> Option<(Vec<IpAddr>, u16)> {
    let url = reqwest::Url::parse(url).ok()?;
    if url.scheme() != "http" {
        return None;
    }
    let hosts = match url.host_str()? {
        "localhost" => vec![Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()],
        host => {
            let bare = host.trim_start_matches('[').trim_end_matches(']');
            vec![bare.parse::<IpAddr>().ok()?.to_canonical()]
        }
    };
    Some((hosts, url.port_or_known_default()?))
}

impl Local {
    /// Ask Docker about the container named `container_name`. `pause` waits
    /// between two looks at a daemon that is still finding its identity.
    pub(in crate::cli) fn find(
        docker: &impl Docker,
        container_name: &str,
        mut pause: impl FnMut(Duration),
    ) -> Self {
        let container = match Container::inspect(docker, container_name) {
            Ok(container) => container,
            Err(Why::NoDocker | Why::Elsewhere | Why::NoContainer) => return Self::None,
            Err(_) => return Self::Unknown,
        };
        let mut own = container.own.clone();
        if container.running {
            // Not measured; the daemon tries its identity again after 5 to 60
            // seconds, and an update that waited longer would look stuck.
            const LOOKS: u32 = 30;
            for look in 0..LOOKS {
                if look > 0 {
                    pause(Duration::from_secs(2));
                }
                let (code, health) = container.health(docker, container_name);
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

    /// Whether `url` is a loopback address of the container. `localhost` can
    /// mean either address; the fingerprint says which answered.
    fn published(&self, url: &str) -> bool {
        crate::daemon_url::is_loopback(url)
            && meant(url).is_some_and(|(hosts, port)| {
                hosts
                    .iter()
                    .any(|ip| self.publishes(*ip, port, |ip| ip.is_loopback()))
            })
    }

    /// Whether Docker publishes the daemon at this address and port, and
    /// `held` knows the address as this computer's.
    fn publishes(&self, ip: IpAddr, port: u16, held: impl Fn(IpAddr) -> bool) -> bool {
        self.ports.iter().any(|(host, on)| {
            *on == port
                && match host.parse::<IpAddr>() {
                    Ok(all) if all.is_unspecified() => all.is_ipv4() == ip.is_ipv4() && held(ip),
                    Ok(host) => host.to_canonical() == ip && (ip.is_loopback() || held(ip)),
                    Err(_) => host.is_empty() && ip.is_ipv4() && held(ip),
                }
        })
    }

    /// An address of this computer at which Docker publishes the daemon, a
    /// loopback one if there is one.
    fn address(&self, network: &impl Network) -> Option<String> {
        let mut found: Vec<(IpAddr, u16)> = self
            .ports
            .iter()
            .map(|(host, port)| {
                let ip = match host.parse::<IpAddr>() {
                    Ok(IpAddr::V6(all)) if all.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
                    Ok(ip) if !ip.is_unspecified() => ip,
                    _ => Ipv4Addr::LOCALHOST.into(),
                };
                (ip, *port)
            })
            .filter(|(ip, _)| ip.is_loopback() || network.holds(*ip))
            .collect();
        found.sort_by_key(|(ip, _)| (!ip.is_loopback(), ip.is_ipv6()));
        found.first().map(|(ip, port)| origin(*ip, *port))
    }
}

fn origin(ip: IpAddr, port: u16) -> String {
    format!("http://{}", std::net::SocketAddr::new(ip, port))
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
pub(in crate::cli) fn on_this_machine(endpoint: &str) -> Option<bool> {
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
    use std::cell::{Cell, RefCell};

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
                "exec" => {
                    // The bank inside is never asked for through a proxy.
                    assert_eq!(arguments[4..7], ["curl", "--noproxy", "*"]);
                    (0, self.health.borrow_mut().remove(0).to_string())
                }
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

    /// `::1` is open or not; `10.0.0.5` is this computer's, and so is
    /// `100.64.0.7`, which `expose` forwards at 8765.
    struct Net {
        open: bool,
    }
    impl Network for Net {
        fn holds(&self, ip: IpAddr) -> bool {
            ip.is_loopback() || ip.to_string() == "10.0.0.5"
        }
        fn closed(&self, ip: IpAddr, port: u16) -> bool {
            assert_eq!(ip, IpAddr::from(Ipv6Addr::LOCALHOST));
            assert!([8765, 8766].contains(&port));
            !self.open
        }
        fn forwards(&self, ip: IpAddr, port: u16) -> bool {
            ip.to_string() == "100.64.0.7" && port == 8765
        }
    }

    #[test]
    fn an_address_leads_to_the_container_by_its_port() {
        const AT: &str = "http://127.0.0.1:8765";
        let at = || Err(Why::At(AT.into()));
        let one: &[(&str, &str)] = &[("127.0.0.1", "8765")];
        let all: &[(&str, &str)] = &[("0.0.0.0", "8765"), ("::", "8765")];
        let lan: &[(&str, &str)] = &[("10.0.0.5", "8765"), ("127.0.0.1", "8765")];
        let gone: &[(&str, &str)] = &[("10.0.0.6", "8765"), ("127.0.0.1", "8765")];
        let no_port = Err(Why::NoPort);
        let another = Err(Why::AnotherBank);
        let (own, other, none) = (Some("aa"), Some("bb"), None);
        let shared = Err(Why::Shared(Ipv6Addr::LOCALHOST.into(), AT.into()));
        for (ports, url, shown, open, expected) in [
            (one, AT, own, true, Ok(())),
            // A first install: the container starts, and nothing answers.
            (one, AT, none, true, Ok(())),
            (one, "http://[::ffff:127.0.0.1]:8765", none, true, Ok(())),
            (one, "http://localhost:8765/", own, false, Ok(())),
            (one, "http://localhost:8765", own, true, shared),
            (one, AT, other, true, another.clone()),
            // Any address that is not its own.
            (one, "http://127.0.0.1:9000", own, true, at()),
            (one, "http://localhost:9000", own, true, at()),
            (one, "http://127.0.0.2:8765", own, true, at()),
            (one, "http://[::1]:8765", own, true, at()),
            (one, "http://10.0.0.5:8765", own, true, at()),
            (one, "http://0.0.0.0:8765", own, true, at()),
            (one, "https://127.0.0.1:8765", own, true, at()),
            (one, "http://bank.example.com:8765", own, true, at()),
            // What `expose` set up leads to 127.0.0.1, once the bank answers.
            (one, "http://100.64.0.7:8765", own, true, Ok(())),
            (one, "http://100.64.0.7:8765", none, true, at()),
            (one, "http://100.64.0.7:8765", other, true, another),
            (one, "http://100.64.0.7:9000", own, true, at()),
            (
                &[("127.0.0.1", "8766")],
                "http://100.64.0.7:8765",
                own,
                true,
                Err(Why::At("http://127.0.0.1:8766".into())),
            ),
            // Another port or more addresses, set by hand.
            (
                &[("127.0.0.1", "8766")],
                "http://127.0.0.1:8766",
                own,
                true,
                Ok(()),
            ),
            (
                &[("127.0.0.1", "8766")],
                "http://localhost:8766",
                own,
                true,
                Err(Why::Shared(
                    Ipv6Addr::LOCALHOST.into(),
                    "http://127.0.0.1:8766".into(),
                )),
            ),
            // Published at an address that this computer has, or has not.
            (lan, "http://10.0.0.5:8765", own, true, Ok(())),
            (gone, "http://10.0.0.6:8765", own, true, at()),
            (gone, "http://10.0.0.6:8765", none, true, at()),
            (gone, "http://10.0.0.5:8765", own, true, at()),
            (gone, AT, own, true, Ok(())),
            (&gone[..1], "http://10.0.0.6:8765", own, true, no_port),
            (all, "http://localhost:8765", own, true, Ok(())),
            (all, "http://[::1]:8765", own, true, Ok(())),
            (all, "http://10.0.0.5:8765", own, true, Ok(())),
            (all, "http://10.0.0.9:8765", own, true, at()),
            (&[("", "8765")], AT, own, true, Ok(())),
            (&[], AT, own, true, Err(Why::NoPort)),
        ] {
            let mut told = container(true);
            told["NetworkSettings"]["Ports"]["8765/tcp"] = ports
                .iter()
                .map(|(ip, port)| json!({"HostIp": ip, "HostPort": port}))
                .collect();
            let fake = Fake::new(told, vec![json!({"bank": "aa"})]);
            let asked = Cell::new(false);
            let found = leads(&fake, &Net { open }, "daemon", url, || {
                asked.set(true);
                shown.map(|shown| health(Some(shown)))
            });
            assert_eq!(found, expected, "{ports:?} {url} {shown:?} {open}");
            // Another address is not even asked.
            let exposed = ports == one && url == "http://100.64.0.7:8765";
            let right = exposed || matches!(found, Ok(()) | Err(Why::AnotherBank));
            assert_eq!(asked.get(), right, "{ports:?} {url}");
        }
        // The container has not said yet which bank it is.
        let fake = Fake::new(container(true), vec![json!({"bank": null})]);
        let answered = || Some(health(Some("aa")));
        let url = "http://100.64.0.7:8765";
        let found = leads(&fake, &Net { open: true }, "daemon", url, answered);
        assert_eq!(found, at());
    }

    #[test]
    fn an_address_leads_nowhere_without_dockers_word() {
        let found = |fake: &Fake| {
            let url = "http://127.0.0.1:8765";
            leads(fake, &Net { open: true }, "daemon", url, || {
                unreachable!("nothing is asked at the address")
            })
        };
        let mut fake = Fake::new(container(true), vec![]);
        for (endpoint, why) in [
            ("ssh://user@other.example.com", Why::Elsewhere),
            ("tcp://127.0.0.1:2375", Why::Unplaced),
            ("", Why::Unplaced),
            (crate::cli::update::seams::MISSING, Why::NotStarted),
        ] {
            fake.endpoint = endpoint;
            assert_eq!(found(&fake), Err(why), "{endpoint}");
        }
        fake.endpoint = HERE;
        for (said, why) in [
            ("Error: No such object: daemon", Why::NoContainer),
            ("Cannot connect to the Docker daemon", Why::Silent),
        ] {
            fake.container = (1, said.into());
            assert_eq!(found(&fake), Err(why), "{said}");
        }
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
