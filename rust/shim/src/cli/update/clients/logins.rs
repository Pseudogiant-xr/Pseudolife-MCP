//! The last client step of every update: each app's login lies in the folder
//! of its bank (`cli::entries::folders`), and an app that lost its login gets
//! a kept one back. Nobody is asked anything, and an app that cannot be
//! changed keeps what it has. Nothing here fails an update.
use super::super::{DAEMON_CONTAINER, DAEMON_SERVICE, Update, engine};
use crate::bank_store::{App, BankStore, TokenFor};
use crate::cli::connect::starts::Starts;
use crate::cli::entries;
use crate::cli::entries::asking::Http;
use crate::cli::entries::borrowers;
use crate::cli::entries::folders::{Asked, Bank, Folders, HeldUp, Named, Report, Standing};
use crate::cli::entries::own_bank::{Docker, Local};
use serde_json::{Value, json};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The longest that the step may take, for a folder on a drive that does not
/// answer: reading it has no limit of its own. Not measured. The step's own
/// waits are about two minutes for Docker, at most five for Codex and its
/// projects, and ten seconds for each entry whose bank is silent.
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
    borrowers::held_up(before, after)
}

/// The Docker command line.
struct Cli(String);

impl Docker for Cli {
    fn installed(&self) -> bool {
        self.0 != "docker" || crate::cli::program_lookup::find_program_path("docker").is_some()
    }
    fn call(&self, arguments: &[&str]) -> (i32, String) {
        use super::super::seams::{run_cli, run_cli_stderr_tail};
        let mut argv = vec![self.0.clone()];
        argv.extend(arguments.iter().map(|word| word.to_string()));
        let (code, out) = run_cli(&argv, None, 60, false);
        if code == 0 || !out.trim().is_empty() {
            return (code, out);
        }
        // For a container it does not know, Docker prints an empty line and
        // puts the reason on stderr.
        run_cli_stderr_tail(&argv, None, 60)
    }
}

/// `PSEUDOLIFE_DOCKER`, else `docker`.
fn docker() -> Cli {
    Cli(std::env::var("PSEUDOLIFE_DOCKER")
        .ok()
        .filter(|program| !program.is_empty())
        .unwrap_or_else(|| "docker".into()))
}

/// Whether an installer may store this computer's own token for `url`. A
/// loopback address is its own. Another one comes from the installation's
/// settings, and can name another bank by now: what answers there has to
/// show the fingerprint of the bank in this computer's container.
pub(in crate::cli) fn own_address(url: &str) -> Result<(), String> {
    if crate::daemon_url::is_loopback(url) {
        return Ok(());
    }
    let health = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()
        .and_then(|runtime| runtime.block_on(Http.health(url)));
    let find = || Local::find(&docker(), DAEMON_CONTAINER, std::thread::sleep);
    if health.is_some_and(|health| find().shows(&health)) {
        return Ok(());
    }
    Err(format!(
        "this installation's settings name the bank at {url}, and it was not confirmed that this computer's own bank answers there, so its token was not stored for that address. Check PSEUDOLIFE_MCP_DAEMON_URL in ops/.env, or start the daemon and rerun. For a bank on another computer, run the installer with --client-only --daemon-url {url}"
    ))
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
