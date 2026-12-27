//! The last client step of every update: each app's login lies in the folder
//! of its bank (`cli::entries::folders`), and an app that lost its login gets
//! a kept one back. Nobody is asked anything, and an app that cannot be
//! changed keeps what it has. Nothing here fails an update.
use super::super::{DAEMON_CONTAINER, DAEMON_SERVICE, Update, engine};
use crate::bank_store::{App, BankStore, TokenFor};
use crate::cli::entries;
use crate::cli::entries::asking::Http;
use crate::cli::entries::borrowers;
use crate::cli::entries::folders::{Bank, Folders, HeldUp, Named, Report, Standing};
use crate::cli::entries::own_bank::{Docker, Local};
use serde_json::{Value, json};

impl Docker for Update {
    fn installed(&self) -> bool {
        self.docker != "docker" || crate::cli::program_lookup::find_program_path("docker").is_some()
    }
    fn call(&self, arguments: &[&str]) -> (i32, String) {
        let (code, out) = self.docker_call(arguments);
        if code == 0 || !out.trim().is_empty() {
            return (code, out);
        }
        // For a container it does not know, Docker prints an empty line and
        // puts the reason on stderr.
        let arguments: Vec<String> = arguments.iter().map(|word| word.to_string()).collect();
        self.command_stderr(&arguments, None, 60)
    }
}

/// Look at every place on this computer, with `docker` to tell this
/// computer's own bank.
pub(in crate::cli) fn settle(docker: &impl Docker, container: &str) -> Report {
    let (places, unknown) = entries::places(docker.installed());
    let mut report = match BankStore::for_user() {
        Err(error) => Report {
            left: vec![format!(
                "the folder for the apps' logins cannot be used: {error}"
            )],
            ..Report::default()
        },
        Ok(store) => {
            let find = || Local::find(docker, container, std::thread::sleep);
            let folders = folders(store, &find);
            match runtime() {
                Ok(runtime) => runtime.block_on(folders.run(&places)),
                Err(error) => Report {
                    later: vec![format!(
                        "the apps' logins were not looked at ({error}). The next update tries again"
                    )],
                    ..Report::default()
                },
            }
        }
    };
    report.left.extend(unknown);
    report
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

fn folders<'a>(store: BankStore, find: &'a dyn Fn() -> Local) -> Folders<'a, Http> {
    let codex = crate::setup::codex::token_copy_path(
        &crate::setup::codex::expanded_home(std::env::var_os("CODEX_HOME").as_deref())
            .unwrap_or_default(),
    );
    Folders {
        earlier: crate::credentials::expand_user(std::path::Path::new("~/.pseudolife-mcp"))
            .unwrap_or_default(),
        codex: codex.parent().unwrap_or(&codex).to_owned(),
        local: Default::default(),
        find,
        held_up: &settings_held_up,
        codex_says: &|home, everywhere| Box::pin(entries::codex::ask(home.to_owned(), everywhere)),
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

/// The Docker command line as the installers call it.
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
pub(in crate::cli) fn standing(app: App, file: &std::path::Path, pair: &TokenFor) -> Standing {
    let ask = || {
        let (Ok(store), Ok(runtime)) = (BankStore::for_user(), runtime()) else {
            return Standing::Keep;
        };
        let docker = docker();
        let (places, _) = entries::places(docker.installed());
        let find = || Local::find(&docker, DAEMON_CONTAINER, std::thread::sleep);
        runtime.block_on(folders(store, &find).standing(app, file, pair, &places))
    };
    // On a thread of its own: a caller can be inside a runtime already, and
    // tokio panics when one starts in another.
    std::thread::scope(|scope| scope.spawn(ask).join().unwrap_or(Standing::Keep))
}

/// `installer app-logins`: the same step at the end of an installer run, one
/// line for each app and bank. Exit 0 always: no app is worse off after it.
pub(in crate::cli) fn installer_step() -> u8 {
    for line in settle(&docker(), DAEMON_CONTAINER).lines() {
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
        let report = settle(&*self, &container);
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
