//! The last client step of every update: each app's login lies in the folder
//! of its bank (`cli::entries::folders`), and an app that lost its login gets
//! a kept one back. Nobody is asked anything, and an app that cannot be
//! changed keeps what it has. Nothing here fails an update.
use super::super::{DAEMON_CONTAINER, DAEMON_SERVICE, Update, engine};
use crate::bank_store::{App, BankStore, TokenFor};
use crate::cli::connect::starts::Starts;
use crate::cli::entries;
use crate::cli::entries::asking::Http;
use crate::cli::entries::folders::{Asked, Bank, Folders, HeldUp, Named, Report, Standing};
use crate::cli::entries::own_bank::{self, Docker, Local, Network, Why};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpStream, UdpSocket};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The longest that the step may take, for a folder on a drive that does not
/// answer: reading it has no limit of its own. Not measured, and not a sum of
/// the waits inside: an ordinary run ends within seconds.
const LONGEST: Duration = Duration::from_secs(600);

/// What `work` gives, unless it takes longer than `limit`. Then it is left
/// behind and ends with this process: every write in it can stop anywhere.
fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, RecvTimeoutError> {
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(work()));
    result.recv_timeout(limit)
}

/// Look at every place on this computer, with `docker` to tell this
/// computer's own bank.
fn settle(docker: Cli, container: String) -> Report {
    reported(LONGEST, move |report| look(&docker, &container, report))
}

/// What `work` reported, to the end or until `limit`.
fn reported(limit: Duration, work: impl FnOnce(&Mutex<Report>) + Send + 'static) -> Report {
    let said = Arc::new(Mutex::new(Report::default()));
    let report = Arc::clone(&said);
    let ended = within(limit, move || work(&report));
    let mut said = said.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let why = match ended {
        Ok(()) => return said,
        Err(RecvTimeoutError::Timeout) => {
            "it took more than ten minutes. A network drive or a bank may not answer"
        }
        Err(RecvTimeoutError::Disconnected) => "this client stopped at a fault of its own",
    };
    said.later.push(format!(
        "not every app's login was looked at, because {why}. The next update tries again"
    ));
    said
}

fn look(docker: &Cli, container: &str, report: &Mutex<Report>) {
    let (places, unknown) = entries::places(docker.installed());
    let (mut left, mut later) = (unknown, None);
    match (BankStore::for_user(), runtime()) {
        (Err(error), _) => left.insert(
            0,
            format!("the folder for the apps' logins cannot be used: {error}"),
        ),
        (_, Err(error)) => {
            later = Some(format!(
                "the apps' logins were not looked at ({error}). The next update tries again"
            ));
        }
        (Ok(store), Ok(runtime)) => {
            let find = || Local::find(docker, container, std::thread::sleep);
            let starts = Rc::new(Starts::default());
            let codex = |home: &Path, everywhere| -> Asked {
                Box::pin(entries::codex::ask(
                    home.to_owned(),
                    everywhere,
                    Rc::clone(&starts),
                ))
            };
            let folders = folders(store, &find, &codex);
            runtime.block_on(folders.run(&places, report));
        }
    }
    let mut report = report.lock().unwrap_or_else(PoisonError::into_inner);
    report.left.extend(left);
    report.later.extend(later);
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

fn folders<'a>(
    store: BankStore,
    find: &'a dyn Fn() -> Local,
    codex_says: &'a dyn Fn(&Path, bool) -> Asked,
) -> Folders<'a, Http> {
    let codex = crate::setup::codex::token_copy_path(
        &crate::setup::codex::expanded_home(std::env::var_os("CODEX_HOME").as_deref())
            .unwrap_or_default(),
    );
    Folders {
        earlier: crate::credentials::expand_user(Path::new("~/.pseudolife-mcp"))
            .unwrap_or_default(),
        codex: codex.parent().unwrap_or(&codex).to_owned(),
        local: Default::default(),
        find,
        held_up: &settings_held_up,
        codex_says,
        bank: &Http,
        asked: Default::default(),
        settled: Default::default(),
        store,
    }
}

/// Who stands in the way when Claude Code's settings go from `before` to
/// `after`: address, token file and token, as their `env` names them.
pub(in crate::cli) fn settings_held_up(before: &Named, after: &Named) -> Option<HeldUp> {
    crate::cli::connect::pair::settings_held_up(before, after)
}

/// The Docker command line.
struct Cli(String);

impl Docker for Cli {
    fn installed(&self) -> bool {
        self.0 != "docker" || crate::cli::program_lookup::find_program_path("docker").is_some()
    }
    fn call(&self, arguments: &[&str]) -> (i32, String) {
        let mut argv = vec![self.0.clone()];
        argv.extend(arguments.iter().map(|word| word.to_string()));
        super::super::seams::run_cli(&argv, None, 60, false)
    }
}

/// `PSEUDOLIFE_DOCKER`, else `docker`.
fn docker() -> Cli {
    Cli(std::env::var("PSEUDOLIFE_DOCKER")
        .ok()
        .filter(|program| !program.is_empty())
        .unwrap_or_else(|| "docker".into()))
}

/// Whether an installer may give an app this computer's own token for `url`,
/// asked before it is stored or sent: `url` has to lead to this computer's
/// container ([`own_bank::leads`]). Else the reason and the way on.
pub(in crate::cli) fn own_address(url: &str) -> Result<(), String> {
    let runtime = runtime().map_err(|error| error.to_string())?;
    let here = Here(runtime);
    let health = || here.0.block_on(Http.health(url));
    own_bank::leads(&docker(), &here, DAEMON_CONTAINER, url, health)
        .map_err(|why| refusal(url, &why))
}

/// This computer's network.
struct Here(tokio::runtime::Runtime);

impl Network for Here {
    /// A connection to an own address comes from that address. This one is a
    /// UDP socket's, which sends nothing.
    fn holds(&self, ip: IpAddr) -> bool {
        let any: IpAddr = if ip.is_ipv4() {
            Ipv4Addr::UNSPECIFIED.into()
        } else {
            Ipv6Addr::UNSPECIFIED.into()
        };
        UdpSocket::bind((any, 0))
            .and_then(|socket| {
                socket.connect((ip, 9))?;
                socket.local_addr()
            })
            .is_ok_and(|from| from.ip() == ip)
    }
    fn closed(&self, ip: IpAddr, port: u16) -> bool {
        TcpStream::connect_timeout(&(ip, port).into(), Duration::from_secs(2)).is_err()
    }
    fn forwards(&self, ip: IpAddr, port: u16) -> bool {
        self.0.block_on(crate::cli::expose::forwards_here(ip, port))
    }
}

fn refusal(url: &str, why: &Why) -> String {
    // The script goes with its options: Windows has both, one for each shell.
    let (address, client, code) = if cfg!(windows) {
        (
            r"ops\install.ps1 -DaemonUrl",
            r"ops\install.ps1 -ClientOnly -DaemonUrl",
            "-PairingCode",
        )
    } else {
        (
            "ops/install.sh --daemon-url",
            "ops/install.sh --client-only --daemon-url",
            "--pairing-code",
        )
    };
    let rerun = "then run the installer again";
    // A login of the app's own, which works wherever the bank is.
    let from = "Its code comes from pseudolife-mcp invite <name>, run on that bank's computer";
    let pair = format!("run {client} {url} {code} <code>. {from}");
    let named = |own: &str| {
        // The option with an address that is not loopback asks for a client
        // without a bank of its own.
        let option = if crate::daemon_url::is_loopback(own) {
            format!("{address}, or ")
        } else {
            String::new()
        };
        format!("name {own} ({option}PSEUDOLIFE_MCP_DAEMON_URL in ops/.env)")
    };
    let (why, way) = match why {
        Why::NoDocker => (
            "Docker was not found".to_owned(),
            format!("Put docker on PATH, {rerun}"),
        ),
        Why::NotStarted => (
            "the program that PSEUDOLIFE_DOCKER names could not be started".into(),
            format!("Unset it, or set it to the docker program's full path, {rerun}"),
        ),
        Why::Elsewhere => (
            "Docker works on another computer here".into(),
            // `url` can be this computer's own, where that bank is not.
            format!(
                "To use the bank there, run {client} <address> {code} <code>, with the address at which this computer reaches that bank. {from}"
            ),
        ),
        Why::Unplaced => (
            "Docker did not say that it works on this computer (docker context inspect)".into(),
            format!("To use the bank there, {pair}"),
        ),
        Why::Silent => (
            "Docker did not answer".into(),
            format!("Check docker info, {rerun}"),
        ),
        Why::NoContainer => (
            format!("Docker has no container {DAEMON_CONTAINER}"),
            "Run the installer again".into(),
        ),
        Why::NoPort => (
            format!("the container {DAEMON_CONTAINER} is not running, or publishes no port"),
            format!("Start it (docker start {DAEMON_CONTAINER}), {rerun}"),
        ),
        Why::At(own) => (
            format!("this computer's bank is at {own}"),
            format!(
                "To use this computer's bank, {}. To use the bank at {url}, {pair}",
                named(own)
            ),
        ),
        Why::Shared(other, own) => (
            format!("localhost also means {other}, where something else answers"),
            format!("To use this computer's bank, {}", named(own)),
        ),
        Why::AnotherBank => (
            "another bank answers there".into(),
            format!("Stop what else listens on that port, {rerun}"),
        ),
    };
    format!("the token of this computer's own bank was not used for {url}: {why}. {way}")
}

/// What an installer does with `pair`, the login that `app` has in `file`, in
/// the folder of this computer's own bank. Nothing known against it keeps it.
pub(in crate::cli) fn standing(app: App, file: &Path, pair: &TokenFor) -> Standing {
    let (file, pair) = (file.to_owned(), pair.clone());
    let ask = move || {
        let (Ok(store), Ok(runtime)) = (BankStore::for_user(), runtime()) else {
            return Standing::Keep;
        };
        let docker = docker();
        let (places, _) = entries::places(docker.installed());
        let find = || Local::find(&docker, DAEMON_CONTAINER, std::thread::sleep);
        let folders = folders(store, &find, &|_, _| unreachable!("no entry changes here"));
        runtime.block_on(folders.standing(app, &file, &pair, &places))
    };
    // Its thread is needed as well: a caller can be inside a runtime already,
    // and tokio panics when one starts in another.
    within(LONGEST, ask).unwrap_or(Standing::Keep)
}

/// `installer app-logins`: the same step at the end of an installer run, one
/// line for each app and bank. Exit 0 always: no app is worse off after it.
pub(in crate::cli) fn installer_step() -> u8 {
    for line in settle(docker(), DAEMON_CONTAINER.to_owned()).lines() {
        println!("{line}");
    }
    0
}

impl Update {
    /// The step, printed as one line for each app and bank.
    pub(in crate::cli::update) fn logins(&mut self) -> Option<Value> {
        #[cfg(test)]
        if !self.look_at_logins {
            // A unit test never reads the home folder it runs in.
            return None;
        }
        let container = match &self.maintainer_context {
            Some((args, env)) => engine::container(self, args, Some(env), DAEMON_SERVICE)
                .unwrap_or_else(|_| DAEMON_CONTAINER.to_owned()),
            None => DAEMON_CONTAINER.to_owned(),
        };
        let report = settle(Cli(self.docker.clone()), container);
        if report.is_empty() {
            return None;
        }
        for line in report.lines() {
            self.step(line.clone());
        }
        let state = if report.changed.is_empty() {
            "left"
        } else {
            "changed"
        };
        Some(
            json!({"state": state, "changed": report.changed, "left": report.left,
                    "later": report.later}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_computers_addresses_are_told_from_others() {
        let here = Here(runtime().unwrap());
        // An address of this computer, where it has a network at all.
        let own = UdpSocket::bind("0.0.0.0:0").and_then(|socket| {
            socket.connect("192.0.2.1:9")?;
            Ok(socket.local_addr()?.ip())
        });
        if let Ok(own) = own {
            assert!(here.holds(own), "{own}");
        }
        assert!(here.holds(Ipv4Addr::LOCALHOST.into()));
        for other in ["192.0.2.1", "2001:db8::1", "0.0.0.0"] {
            assert!(!here.holds(other.parse().unwrap()), "{other}");
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(!here.closed(Ipv4Addr::LOCALHOST.into(), port));
        drop(listener);
        assert!(here.closed(Ipv4Addr::LOCALHOST.into(), port));
    }

    /// The installer takes `--daemon-url` with an address that is not
    /// loopback for a client without a bank of its own.
    #[test]
    fn a_refusal_names_the_setting_that_leads_to_the_own_bank() {
        let said = |own: &str| refusal("http://127.0.0.1:9000", &Why::At(own.into()));
        let setting = "PSEUDOLIFE_MCP_DAEMON_URL in ops/.env). To use the bank at";
        let option = if cfg!(windows) {
            r"ops\install.ps1 -DaemonUrl"
        } else {
            "ops/install.sh --daemon-url"
        };
        let near = format!("name http://127.0.0.1:8766 ({option}, or {setting}");
        assert!(said("http://127.0.0.1:8766").contains(&near));
        let far = format!("name http://10.0.0.5:8765 ({setting}");
        assert!(said("http://10.0.0.5:8765").contains(&far));
        // Only the address that leads there, not the one just refused.
        let ip = Ipv6Addr::LOCALHOST.into();
        let shared = refusal(
            "http://localhost:8765",
            &Why::Shared(ip, "http://127.0.0.1:8765".into()),
        );
        let one = "To use this computer's bank, name http://127.0.0.1:8765 (";
        assert!(
            shared.contains(one) && !shared.contains("[::1]"),
            "{shared}"
        );
        // Docker's computer is another one, so this address is not its bank's.
        let there = refusal("http://127.0.0.1:8765", &Why::Elsewhere);
        let way = there.split_once("another computer here. ").unwrap().1;
        assert!(way.contains(" <address> "), "{way}");
        assert!(!way.contains("127.0.0.1"), "{way}");
    }

    /// A step that never ends is left behind, and what it did is still said.
    #[test]
    fn a_step_that_does_not_end_is_left_and_said() {
        let changed = |report: &Mutex<Report>| {
            let mut report = report.lock().unwrap();
            report.changed.push("Codex: done".into());
        };
        let report = reported(Duration::from_secs(60), changed);
        assert_eq!(report.lines().count(), 1);
        let (hold, held) = std::sync::mpsc::channel::<()>();
        let report = reported(Duration::from_secs(2), move |report| {
            changed(report);
            let _ = held.recv();
        });
        drop(hold);
        assert_eq!(report.changed, ["Codex: done"]);
        let [line] = &report.later[..] else {
            panic!("{report:?}")
        };
        assert!(line.contains("more than ten minutes"), "{line}");
        // One that fails is over at once.
        let report = reported(Duration::from_secs(60), move |report| {
            changed(report);
            panic!("a fault");
        });
        assert_eq!(report.changed, ["Codex: done"]);
        assert!(report.later[0].contains("a fault of its own"), "{report:?}");
    }
}
