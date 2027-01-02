//! `pseudolife-mcp uninstall`: takes Pseudolife off this computer.
//!
//! It looks first, shows what goes and what stays, and asks once. Then it
//! works in this order, so that a run that stops anywhere leaves a computer
//! that works, or one that a second run finishes:
//!
//! 1. what runs by itself (it could put things back meanwhile);
//! 2. the apps, Codex first: Codex opens no session while a server it
//!    requires has lost its program (#2739);
//! 3. the logins and the working files;
//! 4. the program, whose launcher goes after everything that needs it. Until
//!    then the same command can be run again.
//!
//! Every step looks at the computer again when its turn comes, and finds
//! nothing to do where an earlier run already did it. A step that fails ends
//! the run: what comes after it can be what the app still needs, and the
//! same command goes on from there.
//!
//! What it takes away is recognised by what it is, never by a similar name;
//! an entry the user changed stays, and is named with its file.
mod apps;
mod background;
mod backups;
mod codex;
mod cut;
mod files;
mod forwards;
mod program;
mod stack;

use crate::runtime::{self, Layout};
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: pseudolife-mcp uninstall [--dry-run] [--yes] [--clients-only]

Removes Pseudolife from this computer: its entries in your apps, what it runs
in the background, its logins and the program. It shows what it found first
and asks once. Your settings files keep everything else in them.

  --dry-run       only show what would be removed
  --yes           do not ask
  --clients-only  leave everything in Docker as it is

The memory stays: the bank's volumes in Docker, its backups and your
documents. The output names them, and how to open the bank again.
";

/// How to disconnect another profile or another Codex home.
const GUIDE: &str = "https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/master/docs/guide/install-and-move.md#another-profile";

/// What a bank's own computer can do only as long as the program is there.
const ONLY_WITH_US: &str = "Two things need this program, so do them before it goes: a last backup (pseudolife-mcp backup --keep-days 36500, which deletes no earlier one), and closing a Tailscale forward to the bank, if you set one up (pseudolife-mcp expose off). The daily backup that Pseudolife set up ends with the program; a schedule of your own that runs ops/backup goes on.";

/// Finished, or there was nothing to do.
const DONE: u8 = 0;
/// Something is left to do, or the question was answered with no.
const NOT_DONE: u8 = 1;
/// Nothing was changed, and why.
const REFUSED: u8 = 2;
/// What a backup that the user stopped with Ctrl-C ends with.
const INTERRUPTED: u8 = 130;

/// This computer, as every part of the command sees it.
pub(super) struct Machine {
    /// The user's home folder.
    home: PathBuf,
    /// Where the program is.
    layout: Layout,
    /// The folder in which an update works: our own one, or the one that
    /// `PSEUDOLIFE_MCP_DATA_DIR` names.
    data: PathBuf,
    /// The last backup that this run made of the bank here.
    backed_up: std::cell::RefCell<Option<stack::Backup>>,
}

impl Machine {
    fn here() -> Result<Self, String> {
        Ok(Self {
            home: runtime::home(),
            layout: runtime::default_layout()?,
            data: std::path::absolute(crate::cli::update::data_dir())
                .map_err(|why| format!("the folder of PSEUDOLIFE_MCP_DATA_DIR: {why}"))?,
            backed_up: None.into(),
        })
    }

    /// `~/.pseudolife-mcp`, the one folder in which our names are ours.
    fn own(&self) -> PathBuf {
        self.home.join(".pseudolife-mcp")
    }

    /// Whether the user made that folder a link. What it leads to can be a
    /// folder of theirs, so it is treated like the one below.
    fn own_is_link(&self) -> bool {
        apps::link_to(&self.home, &self.own()).is_some()
    }

    /// The folder that `PSEUDOLIFE_MCP_DATA_DIR` names, where it is another
    /// one and is there. Whatever is in it is the user's: this command writes
    /// and removes nothing there.
    fn elsewhere(&self) -> Option<&Path> {
        (self.data.is_dir() && !runtime::same_path(&self.data, &self.own()))
            .then_some(self.data.as_path())
    }

    /// Whether `command`, as a settings file names it, is this program.
    fn runs_us(&self, command: &str) -> bool {
        let path = Path::new(command);
        if runtime::same_path(path, &self.layout.launcher)
            || runtime::registrations::runtime_path(path, &self.layout).is_some()
        {
            return true;
        }
        let bare = Path::new(runtime::BINARY);
        (path == bare || Some(path.as_os_str()) == bare.file_stem())
            && runtime::registrations::absolute_command("pseudolife-mcp")
                .is_none_or(|found| runtime::same_path(&found, &self.layout.launcher))
    }

    /// A path as the plan shows it.
    fn shown(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(below) if !self.home.as_os_str().is_empty() && !below.as_os_str().is_empty() => {
                Path::new("~").join(below).display().to_string()
            }
            _ => path.display().to_string(),
        }
    }
}

/// One thing to remove. `run` looks at the computer again and does nothing
/// where nothing is left to do.
struct Step<'a> {
    /// The word at the left of the plan.
    group: &'static str,
    /// What goes, as the plan says it.
    what: String,
    run: Box<dyn Fn() -> Result<(), String> + 'a>,
}

/// What was found.
#[derive(Default)]
struct Plan<'a> {
    /// The bank runs, so one last backup of it comes before everything else.
    backup: bool,
    steps: Vec<Step<'a>>,
    /// What stays although it has to do with Pseudolife, and why.
    stays: Vec<(&'static str, String)>,
    /// Why nothing can be changed.
    refused: Vec<String>,
    /// What the user may notice afterwards.
    notes: Vec<String>,
}

impl<'a> Plan<'a> {
    fn step(
        &mut self,
        group: &'static str,
        what: impl Into<String>,
        run: impl Fn() -> Result<(), String> + 'a,
    ) {
        self.steps.push(Step {
            group,
            what: what.into(),
            run: Box::new(run),
        });
    }

    fn stays(&mut self, group: &'static str, why: impl Into<String>) {
        self.stays.push((group, why.into()));
    }

    fn refuse(&mut self, why: impl Into<String>) {
        self.refused.push(why.into());
    }

    /// What goes, to compare two looks. The last backup in between leaves
    /// files of its own, so after one the records in our folder do not count.
    fn goes(&self) -> Vec<(&str, &str)> {
        self.steps
            .iter()
            .filter(|step| !self.backup || step.group != files::GROUP)
            .map(|step| (step.group, step.what.as_str()))
            .collect()
    }

    /// The plan's text: what goes, what stays, what stands in the way.
    fn text(&self) -> String {
        let mut out = String::new();
        if self.backup {
            out.push_str("First, one last backup of your memory is made.\n\n");
        }
        let mut list = |title: &str, lines: &[(&str, &str)]| {
            if lines.is_empty() {
                return;
            }
            out.push_str(title);
            out.push('\n');
            let mut last = "";
            for (group, line) in lines {
                let group = if *group == last { "" } else { *group };
                out.push_str(&format!("  {group:<14}{line}\n"));
                if !group.is_empty() {
                    last = group;
                }
            }
            out.push('\n');
        };
        let steps: Vec<_> = self
            .steps
            .iter()
            .map(|step| (step.group, step.what.as_str()))
            .collect();
        list("Will be removed", &steps);
        let stays: Vec<_> = self
            .stays
            .iter()
            .map(|(group, why)| (*group, why.as_str()))
            .collect();
        list("Stays", &stays);
        for note in &self.notes {
            out.push_str(&format!("Note: {note}\n"));
        }
        if !self.notes.is_empty() {
            out.push('\n');
        }
        out
    }
}

#[derive(Default)]
struct Options {
    yes: bool,
    dry_run: bool,
    clients_only: bool,
}

fn options(arguments: &[OsString]) -> Result<Option<Options>, String> {
    let mut options = Options::default();
    for argument in arguments {
        match argument.to_str() {
            Some("--yes" | "-y") => options.yes = true,
            Some("--dry-run") => options.dry_run = true,
            Some("--clients-only") => options.clients_only = true,
            Some("--help" | "-h") => return Ok(None),
            _ => {
                return Err(format!(
                    "unknown option {}. Nothing was changed",
                    argument.to_string_lossy()
                ));
            }
        }
    }
    Ok(Some(options))
}

fn say(text: &str) {
    let mut out = io::stdout().lock();
    let _ = out
        .write_all(&super::text_bytes(text))
        .and_then(|()| out.flush());
}

fn complain(text: &str) {
    let _ = io::stderr()
        .lock()
        .write_all(&super::text_bytes(&format!("uninstall: {text}\n")));
}

pub(super) fn run(arguments: Vec<OsString>) -> u8 {
    match options(&arguments) {
        Ok(Some(options)) => uninstall(&options),
        Ok(None) => {
            say(USAGE);
            DONE
        }
        Err(why) => {
            complain(&why);
            let _ = io::stderr().lock().write_all(&super::text_bytes(USAGE));
            REFUSED
        }
    }
}

/// Everything there is to remove, in the order in which it goes.
fn plan<'a>(machine: &'a Machine, options: &Options) -> Plan<'a> {
    let mut plan = Plan::default();
    let bank = bank(machine);
    if options.clients_only {
        if let Some(bank) = &bank {
            plan.stays("Docker", bank.stays());
            if matches!(bank, Bank::Here(names) if !names.is_empty()) {
                plan.notes.push(ONLY_WITH_US.into());
            }
        }
    } else if let Some(why) = bank.as_ref().and_then(Bank::refusal) {
        plan.refuse(why);
    }
    if let Some(why) = program::holds_backups(machine) {
        plan.refuse(why);
    }
    let scripts = background::add(machine, &mut plan);
    codex::add(machine, &mut plan);
    apps::add(machine, &mut plan);
    let stack = match &bank {
        _ if options.clients_only => false,
        Some(Bank::Here(names)) => stack::add(machine, &mut plan, names),
        Some(Bank::Silent(_) | Bank::Perhaps(_) | Bank::Elsewhere(_)) => false,
        // A run that was stopped after the containers went.
        None => stack::recorded(machine).is_none() || stack::add(machine, &mut plan, &[]),
    };
    let recorded = stack::recorded(machine).is_some();
    let goes = !options.clients_only && bank_goes(&plan, bank.as_ref(), recorded, stack);
    background::scripts(machine, &mut plan, scripts, goes);
    if goes {
        background::linger(&mut plan);
    }
    files::add(machine, &mut plan, bank.is_some(), stack);
    program::add(machine, &mut plan, stack);
    plan
}

/// Whether the bank's programs go, or went in a run before that was stopped.
/// Only the record of that run says so: without one the bank can still run,
/// in a Docker that this shell does not find.
/// `stack`: nothing of it stays but the container that keeps its volumes. That
/// run can have stopped before the records of the accepted release went, too.
fn bank_goes(plan: &Plan, bank: Option<&Bank>, recorded: bool, stack: bool) -> bool {
    let gone = match bank {
        None => true,
        Some(Bank::Here(_)) => stack,
        Some(Bank::Silent(_) | Bank::Perhaps(_) | Bank::Elsewhere(_)) => false,
    };
    plan.steps.iter().any(|step| step.group == stack::GROUP) || (gone && recorded)
}

/// A bank of this computer's own.
enum Bank {
    /// These containers, or none where only its record is left.
    Here(Vec<String>),
    /// Its record or the notes about it are here, and Docker does not answer.
    Silent(String),
    /// Docker does not answer, and an app names this computer's own address,
    /// which can also lead to another computer.
    Perhaps(String),
    /// Docker answers, and can be another computer's, for this reason.
    Elsewhere(String),
}

impl Bank {
    fn refusal(&self) -> Option<String> {
        match self {
            Self::Here(_) => None,
            Self::Silent(why) => Some(format!(
                "this computer has records of a memory bank of its own, and Docker does not answer ({why}). Start Docker and run this again. To remove only the apps' entries, the background jobs and the program, run: pseudolife-mcp uninstall --clients-only"
            )),
            Self::Perhaps(why) => Some(format!(
                "your apps reach their memory bank at this computer's own address, and Docker does not answer ({why}), so this command cannot tell whether the bank runs here. If it does, start Docker and run this again. If the address leads to another computer, for example through an SSH tunnel, run: pseudolife-mcp uninstall --clients-only"
            )),
            Self::Elsewhere(why) => Some(format!(
                "the docker command {why}, so the bank in it can be another computer's. If this computer runs the bank, switch to its own Docker (docker context ls lists them; the variable DOCKER_HOST comes first) and run this again. If another computer does, run the command there. To remove only the apps' entries, the background jobs and the program here, run: pseudolife-mcp uninstall --clients-only"
            )),
        }
    }

    fn stays(&self) -> String {
        match self {
            Self::Here(names) if !names.is_empty() => format!(
                "the memory bank with everything in it: the container(s) {}, their volumes and images",
                names.join(", ")
            ),
            Self::Here(_) => {
                "whatever is left there of the memory bank that this computer ran".into()
            }
            Self::Silent(why) => {
                format!("the memory bank with everything in it (Docker does not answer: {why})")
            }
            Self::Perhaps(why) => {
                format!("a memory bank, if one runs here (Docker does not answer: {why})")
            }
            Self::Elsewhere(why) => {
                format!("a memory bank, if there is one (the docker command {why})")
            }
        }
    }
}

/// The bank of this computer, when it is not only a client of one elsewhere.
fn bank(machine: &Machine) -> Option<Bank> {
    let recorded = [&machine.own(), &machine.data].into_iter().any(|folder| {
        folder
            .join("update-engine")
            .join("docker-compose.release-accepted.json")
            .is_file()
    });
    let noted = stack::recorded(machine).is_some();
    let found = files::containers();
    if let Ok(Some(names)) = &found
        && (recorded || noted || !names.is_empty())
        && let Some(why) = files::docker_elsewhere()
    {
        return Some(Bank::Elsewhere(why));
    }
    match found {
        Ok(Some(names)) if recorded || !names.is_empty() => Some(Bank::Here(names)),
        // The bank can run in a Docker that this shell does not find.
        Ok(None) if recorded => Some(Bank::Silent("the docker command was not found".into())),
        Ok(_) => None,
        // Without an answer from Docker its record says that there is one, or
        // an app that uses a bank at this computer's own address.
        Err(why) if recorded || noted => Some(Bank::Silent(why)),
        Err(why) => apps::local_bank().then_some(Bank::Perhaps(why)),
    }
}

fn uninstall(options: &Options) -> u8 {
    let machine = match Machine::here() {
        Ok(machine) => machine,
        Err(why) => {
            complain(&format!("{why}. Nothing was changed"));
            return REFUSED;
        }
    };
    let found = plan(&machine, options);
    if found.steps.is_empty() && found.refused.is_empty() {
        // A run that was stopped at its very end leaves only its locks.
        if !options.dry_run && program::locks_left(&machine) {
            match locks(&machine) {
                Ok(locks) => drop(locks),
                Err(why) => {
                    complain(&why);
                    return REFUSED;
                }
            }
            let _ = program::finish(&machine);
            say("Pseudolife was removed before; its last lock files are gone now, too.\n");
            return DONE;
        }
        say(&match program::kept(&machine) {
            Some(program) => format!(
                "Nothing is left to remove. What stays is {program}: you chose that place, so nothing is removed there.\n"
            ),
            None => "Pseudolife is not installed here; nothing was changed.\n".into(),
        });
        return DONE;
    }
    say(&format!("Found on this computer:\n\n{}", found.text()));
    if !found.refused.is_empty() {
        let mut why = String::from("nothing was changed, because:");
        for reason in &found.refused {
            why.push_str(&format!("\n  - {reason}"));
        }
        complain(&why);
        return REFUSED;
    }
    if options.dry_run {
        say("Nothing was changed (--dry-run).\n");
        return DONE;
    }
    if !options.yes {
        if !crate::cli::connect::terminal::interactive() {
            let only = if options.clients_only {
                " --clients-only"
            } else {
                ""
            };
            complain(&format!(
                "nobody is there to answer, so nothing was changed. To remove all of this without a question, run: pseudolife-mcp uninstall --yes{only}"
            ));
            return REFUSED;
        }
        say(if options.clients_only {
            "Remove this? Everything in Docker stays. [y/N]: "
        } else {
            "Remove Pseudolife from this computer? What stays is listed above. [y/N]: "
        });
        let mut answer = String::new();
        let _ = io::stdin().lock().read_line(&mut answer);
        if !is_yes(&answer) {
            say("Nothing was changed.\n");
            return NOT_DONE;
        }
    }
    // Before the locks: a backup takes the update's lock itself.
    if found.backup {
        // The question can have waited for long, and Docker can have been
        // switched to another computer's.
        if let Some(why) = files::docker_elsewhere() {
            let why = Bank::Elsewhere(why).refusal().unwrap_or_default();
            complain(&format!("nothing was changed, because {why}"));
            return REFUSED;
        }
        let of = stack::running_now();
        match stack::last_backup() {
            0 => *machine.backed_up.borrow_mut() = of,
            INTERRUPTED => {
                say("Stopped; nothing was removed.\n");
                return NOT_DONE;
            }
            _ => say(
                "No last backup could be made; the reason is above. The rest goes on, because the memory itself stays in Docker.\n",
            ),
        }
    }
    // Both locks are held to the end: no update puts the program back while
    // it goes. The lock files go last.
    let locks = match locks(&machine) {
        Ok(locks) => locks,
        Err(why) => {
            complain(&why);
            return REFUSED;
        }
    };
    // The question can have waited for long, and so can the locks. What is
    // done is what was shown, or nothing.
    let now = plan(&machine, options);
    if now.goes() != found.goes() || now.refused != found.refused {
        complain(
            "what is installed changed since that list was made, so nothing was removed. Run the same command again to see the new list",
        );
        return REFUSED;
    }
    let found = now;
    let (program, before): (Vec<_>, Vec<_>) = found
        .steps
        .iter()
        .partition(|step| step.group == program::GROUP);
    for step in before {
        if let Err(why) = (step.run)() {
            complain(&format!(
                "stopped at {}, {}: {why}. What the list names before it is gone; the rest is as it was, and the program still works. Once this is solved, run the same command again; it goes on from here",
                step.group, step.what
            ));
            return NOT_DONE;
        }
        crate::fault::point();
    }
    // Our background jobs are stopped by now, so these are open sessions, or
    // a job that stays.
    let running = program::others_running(&machine.layout);
    let mut failed = Vec::new();
    for step in program {
        let Err(why) = (step.run)() else { continue };
        if machine.layout.launcher.exists() {
            complain(&format!(
                "the program could not be removed: {why}. Everything else is gone, and the program still works. Once this is solved, run the same command again"
            ));
            return NOT_DONE;
        }
        // Without the launcher there is no second run, so this one goes on.
        failed.push(why);
    }
    // Windows deletes no file that is open, so there the locks end first.
    let locks = if cfg!(windows) {
        drop(locks);
        None
    } else {
        Some(locks)
    };
    let left = program::finish(&machine);
    drop(locks);
    let memory = (!options.clients_only)
        .then(|| stack::farewell(&machine))
        .flatten();
    if !failed.is_empty() {
        let mut said = format!(
            "Pseudolife no longer runs on this computer, but not everything could be removed: {}",
            failed.join("; ")
        );
        let left = program::left(&machine.layout);
        if !left.is_empty() {
            said.push_str(&format!(
                ". Once that is solved, delete what is left of it yourself: {}",
                left.join(", ")
            ));
        }
        complain(&said);
        say(&memory.unwrap_or_default());
        return NOT_DONE;
    }
    say(if program::kept(&machine).is_some() {
        "Pseudolife is no longer set up on this computer, and its program stays where you put it.\n"
    } else {
        "Pseudolife is removed from this computer.\n"
    });
    if let Some(memory) = memory {
        say(&memory);
    } else if !found.stays.is_empty() {
        say("What stays is listed above.\n");
    }
    if running > 0 {
        say(&format!(
            "{running} program(s) of Pseudolife still run, in open sessions of your apps or in a job that is listed above. They end when you close those sessions or stop that job. Until then they can write a log or a record of their own again; that does no harm.\n"
        ));
    }
    if let Some(left) = left {
        say(&format!("{left}\n"));
    }
    DONE
}

/// Only a plain yes is one: an empty line, or none at all, changes nothing.
fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

struct Locks {
    _update: Option<crate::cli::update::UpdateLock>,
    _runtimes: Option<runtime::UpdateLock>,
}

fn locks(machine: &Machine) -> Result<Locks, String> {
    use crate::cli::lease::lock;
    // An update that was started with another environment holds the lock in
    // the other folder. That one is the user's, as is a place that they chose
    // for the program, so a lock there is only looked at.
    let own = machine.own();
    let linked = files::LOCKS
        .iter()
        .any(|name| apps::link_to(&machine.home, &own.join(name)).is_some());
    let theirs = program::chosen_place(&machine.layout);
    let looked_at = [
        linked.then(|| own.join(files::LOCKS[0])),
        machine
            .elsewhere()
            .map(|folder| folder.join(files::LOCKS[0])),
        theirs.then(|| machine.layout.root.join(".native-update.lock")),
    ];
    for file in looked_at.into_iter().flatten() {
        if file.is_file() && matches!(lock::probe(&file), Ok(Some(true))) {
            return Err(format!(
                "another pseudolife-mcp update, restore, backup or move is running (it holds {}); nothing was changed. Run this again when it has finished",
                file.display()
            ));
        }
    }
    let update = if linked {
        None
    } else {
        Some(
            crate::cli::update::UpdateLock::acquire_in(&own, None)
                .map_err(|why| why.to_string())?,
        )
    };
    let runtimes = if !theirs && machine.layout.root.is_dir() {
        Some(
            runtime::UpdateLock::acquire(&machine.layout)
                .map_err(|why| format!("{why}. Nothing was changed"))?,
        )
    } else {
        None
    };
    Ok(Locks {
        _update: update,
        _runtimes: runtimes,
    })
}

#[cfg(test)]
#[path = "whole_tests.rs"]
mod whole_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misspelled_option_never_removes_anything() {
        let parse = |words: &[&str]| {
            options(&words.iter().map(OsString::from).collect::<Vec<_>>()).map(|o| o.is_some())
        };
        assert_eq!(parse(&["--yes", "--clients-only", "--dry-run"]), Ok(true));
        assert_eq!(parse(&["--help"]), Ok(false));
        assert!(parse(&["--yes", "--dryrun"]).is_err());
        assert!(parse(&["everything"]).is_err());
    }

    /// The bank's daily backup goes on wherever its bank can still be there.
    #[test]
    fn a_docker_that_is_not_found_does_not_mean_the_bank_is_gone() {
        let nothing = Plan::default();
        assert!(!bank_goes(&nothing, None, false, true));
        let silent = Bank::Silent("no answer".into());
        assert!(!bank_goes(&nothing, Some(&silent), true, true));
        let bank = Bank::Here(vec!["x".into()]);
        assert!(!bank_goes(&nothing, Some(&bank), true, false));
        // A run that was stopped after the containers went.
        assert!(bank_goes(&nothing, None, true, true));
        // Stopped before the record of the accepted release went.
        let record = Bank::Here(Vec::new());
        assert!(bank_goes(&nothing, Some(&record), true, true));
        assert!(!bank_goes(&nothing, Some(&record), true, false));
        // Only the container that keeps the volumes is left.
        assert!(bank_goes(&nothing, Some(&bank), true, true));
        // `docker compose down` and no uninstall.
        assert!(!bank_goes(&nothing, Some(&record), false, true));
        let mut plan = Plan::default();
        plan.step(stack::GROUP, "the containers", || Ok(()));
        assert!(bank_goes(
            &plan,
            Some(&Bank::Here(vec!["x".into()])),
            false,
            true
        ));
    }

    #[test]
    fn only_a_plain_yes_is_an_answer() {
        assert!(["y\n", "Y", "yes\r\n", " Yes "].into_iter().all(is_yes));
        assert!(
            !["", "\n", "n", "no", "yep", "--yes"]
                .into_iter()
                .any(is_yes)
        );
    }
}
