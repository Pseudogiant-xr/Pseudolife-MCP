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

/// Whether an installer may give `app` this computer's own token for `url`,
/// asked before it is stored or sent: `url` has to lead to this computer's
/// container ([`own_bank::leads`]). Else the reason and the way on.
pub(in crate::cli) fn own_address(url: &str, app: Option<App>) -> Result<(), String> {
    let runtime = runtime().map_err(|error| error.to_string())?;
    let here = Here(runtime);
    let health = || here.0.block_on(Http.health(url));
    own_bank::leads(&docker(), &here, DAEMON_CONTAINER, url, health)
        .map_err(|why| refusal(url, app, &why))
}

/// The address of this computer's own daemon as Docker publishes it, if it is
/// this computer's Docker and says one.
pub(in crate::cli) fn published_address() -> Option<String> {
    own_bank::published(&docker(), &Here(runtime().ok()?), DAEMON_CONTAINER)
}

/// Whether `ip` is one of this computer's addresses.
pub(in crate::cli) fn held_here(ip: IpAddr) -> bool {
    ip.is_loopback() || runtime().is_ok_and(|runtime| Here(runtime).holds(ip))
}

/// This computer's network.
struct Here(tokio::runtime::Runtime);

impl Network for Here {
    /// A connection to an own address comes from that address. Linux takes
    /// the first one of a network instead: a further one is own when a socket
    /// can have it, unless this computer lets a socket have any address
    /// (`ip_nonlocal_bind`), as one for documentation shows. These are UDP
    /// sockets, which send nothing.
    fn holds(&self, ip: IpAddr) -> bool {
        let (any, nobodys): (IpAddr, IpAddr) = if ip.is_ipv4() {
            (
                Ipv4Addr::UNSPECIFIED.into(),
                Ipv4Addr::new(192, 0, 2, 1).into(),
            )
        } else {
            let nobodys = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
            (Ipv6Addr::UNSPECIFIED.into(), nobodys.into())
        };
        if ip.is_unspecified() || ip.is_multicast() {
            return false;
        }
        let has = |ip: IpAddr| UdpSocket::bind((ip, 0));
        let from = has(any).and_then(|socket| {
            socket.connect((ip, 9))?;
            socket.local_addr()
        });
        from.is_ok_and(|from| from.ip() == ip) || (has(ip).is_ok() && has(nobodys).is_err())
    }
    fn closed(&self, ip: IpAddr, port: u16) -> bool {
        TcpStream::connect_timeout(&(ip, port).into(), Duration::from_secs(2)).is_err()
    }
    fn forwards(&self, ip: IpAddr, port: u16) -> bool {
        self.0.block_on(crate::cli::expose::forwards_here(ip, port))
    }
}

/// Whether `url` leads to this computer: by loopback, or by an address that
/// it has. A name is looked up, so ask only about a server that has just
/// answered. An address that `validate` refuses, as one with credentials in
/// it, leads nowhere.
pub(in crate::cli) fn leads_here(url: &str) -> bool {
    crate::daemon_url::is_loopback(url)
        || crate::daemon_url::validate(url)
            .ok()
            .and_then(|origin| reqwest::Url::parse(&origin).ok())
            .and_then(|url| url.socket_addrs(|| None).ok())
            .is_some_and(|found| found.iter().any(|at| held_here(at.ip())))
}

fn refusal(url: &str, app: Option<App>, why: &Why) -> String {
    let rerun = "then run the installer again";
    // A login of the app's own, which works wherever the bank is. The app is
    // named, as the installer connects every app it finds otherwise. The
    // Windows form starts in PowerShell, cmd and Git Bash.
    let pair = if app == Some(App::Antigravity) {
        // That command leaves its entry of another bank as it is.
        "follow the steps for Antigravity and a bank on another computer in docs/guide/providers.md"
            .to_owned()
    } else {
        let command = if cfg!(windows) {
            "pwsh -File ops/install.ps1 -ClientOnly -Client <app> -DaemonUrl <address> -PairingCode <code>"
        } else {
            "ops/install.sh --client-only --client <app> --daemon-url <address> --pairing-code <code>"
        };
        format!(
            "run {command} in the checkout's folder, with the address at which this computer reaches that bank. <app> is claude, claude-desktop, codex or gemini. The code comes from pseudolife-mcp invite <name>, run on that bank's computer"
        )
    };
    // Not --daemon-url: with it the installer leaves its recorded choices aside.
    // The variable of the shell, which our own setup gives to Claude Code's
    // sessions, comes before the file. The installer leaves most entries
    // that are there, so after a change of port they need the second command.
    let named = |own: &str| {
        format!(
            "To use this computer's bank, set PSEUDOLIFE_MCP_DAEMON_URL={own} in ops/.env, unset that variable in the shell if it is set there, and run the installer again without naming another address. If {url} was this bank's address before, also run {}, which moves the apps that are already set up there",
            crate::cli::connect::moving(own, Some(url))
        )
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
            format!("To use the bank there, {pair}"),
        ),
        Why::Unplaced => (
            "Docker did not say that it works on this computer (docker context inspect)".into(),
            format!("To use the bank, {pair}"),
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
            format!(
                "the container {DAEMON_CONTAINER} is not running, or publishes no port at an address of this computer"
            ),
            format!(
                "Start it (docker start {DAEMON_CONTAINER}), or if it runs, give it its port back at 127.0.0.1 in the compose override, {rerun}"
            ),
        ),
        Why::At(own) => (
            format!("this computer's bank is at {own}"),
            format!("{}. To use a bank on another computer, {pair}", named(own)),
        ),
        Why::Shared(other, own) => (
            format!("localhost also means {other}, where something else answers"),
            named(own),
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
pub(in crate::cli::update) mod tests {
    use super::*;

    /// An address of this computer other than loopback, where it has a
    /// network at all.
    pub(in crate::cli::update) fn network_address() -> Option<IpAddr> {
        let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
        socket.connect("192.0.2.1:9").ok()?;
        Some(socket.local_addr().ok()?.ip())
    }

    #[test]
    fn a_url_leads_here_by_loopback_or_an_own_address() {
        for here in [
            "http://127.0.0.1:8765",
            "http://localhost:9",
            "http://[::1]:8765",
        ] {
            assert!(leads_here(here), "{here}");
        }
        for elsewhere in ["http://192.0.2.7:8765", "http://0.0.0.0:8765", "nothing"] {
            assert!(!leads_here(elsewhere), "{elsewhere}");
        }
        if let Some(own) = network_address() {
            assert!(leads_here(&format!("http://{own}:8765")), "{own}");
            assert!(!leads_here(&format!("http://name:secret@{own}:8765")));
        }
    }

    #[test]
    fn this_computers_addresses_are_told_from_others() {
        let here = Here(runtime().unwrap());
        if let Some(own) = network_address() {
            assert!(here.holds(own), "{own}");
        }
        assert!(here.holds(Ipv4Addr::LOCALHOST.into()));
        // A further address of a network that has a first one. macOS has only
        // the first one of this network.
        if !cfg!(target_os = "macos") {
            assert!(here.holds(Ipv4Addr::new(127, 0, 0, 2).into()));
        }
        for other in [
            "192.0.2.1",
            "192.0.2.7",
            "2001:db8::1",
            "0.0.0.0",
            "224.0.0.1",
        ] {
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
        let set = |own: &str| {
            format!("To use this computer's bank, set PSEUDOLIFE_MCP_DAEMON_URL={own} in ops/.env")
        };
        for own in ["http://127.0.0.1:8766", "http://10.0.0.5:8765"] {
            let said = refusal("http://127.0.0.1:9000", None, &Why::At(own.into()));
            assert!(said.contains(&set(own)), "{said}");
            // The installer leaves an entry of another address as it is, so
            // the apps that are set up already have a step of their own.
            let moves = format!(
                "pseudolife-mcp connect {own} --leaving http://127.0.0.1:9000 --only-leaving --yes,"
            );
            assert!(said.contains(&moves), "{said}");
        }
        // Brackets are a pattern to some shells.
        let said = refusal(
            "http://[::1]:9000",
            None,
            &Why::At("http://[::1]:8766".into()),
        );
        let moves =
            r#"connect "http://[::1]:8766" --leaving "http://[::1]:9000" --only-leaving --yes"#;
        assert!(said.contains(moves), "{said}");
        // Only the address that leads there, not the one just refused.
        let own = "http://127.0.0.1:8766";
        let shared = Why::Shared(Ipv6Addr::LOCALHOST.into(), own.into());
        let said = refusal("http://localhost:8766", None, &shared);
        assert!(
            said.contains(&set(own)) && !said.contains("[::1]"),
            "{said}"
        );
        // Another bank is on another computer, so no text gives the address
        // that was just refused for it.
        let words = if cfg!(windows) {
            "run pwsh -File ops/install.ps1 -ClientOnly -Client <app> -DaemonUrl <address> -PairingCode <code> in the checkout's folder"
        } else {
            "run ops/install.sh --client-only --client <app> --daemon-url <address> --pairing-code <code> in the checkout's folder"
        };
        let refused = "http://127.0.0.1:9000";
        for (why, lead) in [
            (Why::At(own.into()), "To use a bank on another computer, "),
            (Why::Elsewhere, "To use the bank there, "),
            (Why::Unplaced, "To use the bank, "),
        ] {
            let said = refusal(refused, None, &why);
            assert!(said.contains(&format!("{lead}{words}")), "{said}");
            assert!(
                said.contains("claude, claude-desktop, codex or gemini"),
                "{said}"
            );
            let (_, there) = said.split_once(lead).unwrap();
            assert!(!there.contains(refused), "{said}");
        }
        // The container can run without a port.
        let said = refusal(refused, None, &Why::NoPort);
        assert!(said.contains("give it its port back"), "{said}");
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
