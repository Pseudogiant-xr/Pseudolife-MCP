//! The container that keeps the bank's volumes in use.
//!
//! `docker compose down` removes the bank's containers, and from then on
//! `docker volume prune -a` deletes its volumes as unused. A small container
//! outside the stack mounts both, read-only and without a network, so Docker
//! never counts them as unused. It starts with Docker (`--restart always`,
//! because Docker does not start an `unless-stopped` one that was stopped
//! before a restart). The installer and `update` make it and see to it that
//! it holds the volumes the bank uses.
//!
//! It protects from pruning, not from `docker volume rm` after the container
//! itself was removed, and not from a lost disk: that is what the backups
//! are for.
use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

use super::{
    bank::{self, Absence},
    docker::{self, Docker, Ran},
};
use crate::cli::lease::lock;

/// The container's name says what it is for whoever finds it in a list.
pub(in crate::cli) const NAME: &str = "pseudolife-mcp-keep-volumes";
/// The stack's Compose project. An installer refuses a container of another
/// project that holds the bank's volumes, so this one is labelled as the
/// stack's. Compose itself goes by [`COMPOSED`], which this one has not:
/// `down`, `rm` and `--remove-orphans` pass it by (measured with Compose 2.17
/// to 5.8).
pub(in crate::cli) const PROJECT: &str = "pseudolife-mcp";
/// The label by which Compose knows its own containers. An image that was
/// saved from one of them (the installer's copy of a PostgreSQL it replaces)
/// carries it, and every container made from that image has it, also when it
/// is set to nothing.
const COMPOSED: &str = "com.docker.compose.config-hash";
/// What tells this container from others, whatever its name.
pub(in crate::cli) const LABEL: &str = "org.pseudolife.keeps-volumes";
const LABEL_TEXT: &str = "Keeps the memory bank's volumes in use, so that docker volume prune does not delete them. Without this container the bank has no such protection. To remove it: pseudolife-mcp installer keep-volumes off";
/// In the data folder while the user wants no such container.
const OFF: &str = "keep-volumes.off";
/// Held while the container or [`OFF`] changes, by one run at a time.
const LOCK: &str = "keep-volumes.lock";
const TURN_ON: &str = "pseudolife-mcp installer keep-volumes on";
const TURN_OFF: &str = "pseudolife-mcp installer keep-volumes off";
/// Where the images declare a volume: PostgreSQL 18 and later, before that,
/// and the daemon.
const DECLARED: [&str; 3] = ["/var/lib/postgresql", "/var/lib/postgresql/data", STATE];
/// Where the container has the volumes it holds.
const HELD_AT: &str = "/keep/";
const STATE: &str = "/data";
const MINUTE: Duration = Duration::from_secs(60);

/// What the container holds, and the image it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Held {
    volumes: BTreeSet<String>,
    image: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kept {
    /// It held the right volumes already.
    Already,
    /// It was made or replaced, and has this name.
    Now(String, Held),
    /// Nothing to go by or to hold: the bank's containers are not both here,
    /// or it keeps its files in folders of the host.
    Nothing,
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn why(ran: &Ran) -> String {
    if let Some(fault) = &ran.fault {
        // It took too long, or could not be started.
        return format!("a docker command failed: {fault}");
    }
    let text = String::from_utf8_lossy(&ran.stderr);
    // The engine's own words; a summary or a usage hint may follow them. Any
    // other line is of a client that did not reach it, and may hold its address.
    let mut lines = text.lines().map(str::trim);
    let answered = [
        "Error response from daemon: ",
        "Error: No such ",
        "Error: no such ",
    ];
    if let Some(cause) = lines.find(|line| answered.iter().any(|start| line.starts_with(start))) {
        return cause.to_owned();
    }
    crate::pg::resolution::plain_words(&text).map_or_else(
        || "docker failed without a reason".to_owned(),
        |said| format!("Docker does not answer ({said}); is it running?"),
    )
}

/// `docker inspect <container>`; `None` when there is no such container.
fn inspect<D: Docker>(docker: &mut D, container: &str) -> Result<Option<Value>, String> {
    let ran = docker.run(&args(&["container", "inspect", container]), MINUTE);
    if !ran.ok() {
        return match bank::absence(&ran) {
            Absence::NoContainer => Ok(None),
            _ => Err(why(&ran)),
        };
    }
    let value: Value =
        serde_json::from_slice(&ran.stdout).map_err(|_| "docker inspect was unreadable")?;
    Ok(value.get(0).cloned())
}

/// The volumes a container mounts at the paths `at` takes.
fn volumes(container: &Value, at: impl Fn(&str) -> bool) -> BTreeSet<String> {
    let mounts = container["Mounts"].as_array().into_iter().flatten();
    mounts
        .filter(|mount| mount["Type"] == "volume")
        .filter(|mount| mount["Destination"].as_str().is_some_and(&at))
        .filter_map(|mount| mount["Name"].as_str().map(str::to_owned))
        .collect()
}

/// The bank's containers, PostgreSQL's first. A stack that is down, or half
/// of it, does not say what to hold.
fn stack<D: Docker>(docker: &mut D) -> Result<Option<[Value; 2]>, String> {
    let pg = inspect(docker, bank::PG_CONTAINER)?;
    let daemon = inspect(docker, bank::DAEMON_CONTAINER)?;
    Ok(pg.zip(daemon).map(|(pg, daemon)| [pg, daemon]))
}

/// What the bank's containers use now.
fn wanted<D: Docker>(docker: &mut D, stack: &[Value; 2]) -> Result<Option<Held>, String> {
    let [pg, daemon] = stack;
    // PostgreSQL's data may lie in a volume below another one, so all of its
    // volumes count. Of the daemon's, the search models can be downloaded.
    let mut held = volumes(pg, |_| true);
    held.extend(volumes(daemon, |at| {
        at == STATE || at.starts_with(&format!("{STATE}/"))
    }));
    if held.is_empty() {
        return Ok(None);
    }
    // PostgreSQL's changes least often.
    for container in stack {
        let image = container["Image"].as_str().unwrap_or_default();
        if usable(docker, image)? {
            return Ok(Some(Held {
                volumes: held,
                image: image.to_owned(),
            }));
        }
    }
    Err("no image of the bank's containers can be used for it: Docker no longer has the image, or it was saved from a container of Docker Compose, so docker compose down would remove what is made from it. An update to a released version brings images that can: pseudolife-mcp update".to_owned())
}

/// Whether Docker still has `image` (a container runs on when a build took
/// its last name away) and Compose would not take a container made from it
/// for its own.
fn usable<D: Docker>(docker: &mut D, image: &str) -> Result<bool, String> {
    let ran = docker.run(&args(&["image", "inspect", image]), MINUTE);
    if !ran.ok() {
        let text = String::from_utf8_lossy(&ran.stderr).to_lowercase();
        return if text.contains("no such image") {
            Ok(false)
        } else {
            Err(why(&ran))
        };
    }
    let value: Value =
        serde_json::from_slice(&ran.stdout).map_err(|_| "docker image inspect was unreadable")?;
    Ok(value[0]["Config"]["Labels"][COMPOSED].is_null())
}

/// Whether `keeper` runs and holds what it should.
fn holds(keeper: &Value, held: &Held) -> bool {
    volumes(keeper, |at| at.starts_with(HELD_AT)) == held.volumes
        && keeper["Image"].as_str() == Some(&held.image)
        && keeper["State"]["Running"] == true
        && keeper["HostConfig"]["RestartPolicy"]["Name"] == "always"
}

/// `docker create` of the container. Docker makes a volume that is missing,
/// so the caller sees that all are there before and that the bank's
/// containers held them until after.
fn create_args(name: &str, held: &Held) -> Vec<String> {
    let mut argv = args(&[
        "create",
        "--name",
        name,
        "--restart",
        "always",
        "--network",
        "none",
        "--read-only",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--user",
        "65534:65534",
        "--pids-limit",
        "8",
        "--log-driver",
        "none",
        "--no-healthcheck",
        "--stop-signal",
        "SIGKILL",
        "--pull",
        "never",
        // Else it has the one of the image, which Compose built.
        "--label",
        "com.docker.compose.service=",
    ]);
    for path in DECLARED {
        // With nothing there, Docker would make a nameless volume.
        argv.extend(["--mount".to_owned(), format!("type=tmpfs,dst={path}")]);
    }
    argv.extend([
        "--label".to_owned(),
        format!("com.docker.compose.project={PROJECT}"),
        "--label".to_owned(),
        format!("{LABEL}={LABEL_TEXT}"),
    ]);
    for volume in &held.volumes {
        argv.extend([
            "--mount".to_owned(),
            format!("type=volume,src={volume},dst={HELD_AT}{volume},readonly,volume-nocopy"),
        ]);
    }
    argv.extend(args(&["--entrypoint", "sleep", &held.image, "infinity"]));
    argv
}

fn must<D: Docker>(docker: &mut D, items: &[&str]) -> Result<(), String> {
    let ran = docker.run(&args(items), MINUTE);
    if ran.ok() { Ok(()) } else { Err(why(&ran)) }
}

/// The containers with [`LABEL`], running or not.
fn ours<D: Docker>(docker: &mut D) -> Result<Vec<Value>, String> {
    let filter = format!("label={LABEL}");
    let list = ["ps", "--all", "--quiet", "--no-trunc", "--filter", &filter];
    let ran = docker.run(&args(&list), MINUTE);
    if !ran.ok() {
        return Err(why(&ran));
    }
    let mut found = Vec::new();
    for id in String::from_utf8_lossy(&ran.stdout).split_whitespace() {
        found.extend(inspect(docker, id)?);
    }
    Ok(found)
}

fn remove<D: Docker>(docker: &mut D, container: &Value) -> Result<(), String> {
    let id = container["Id"].as_str().unwrap_or_default();
    must(docker, &["rm", "--force", id])
}

/// [`NAME`], or while one of `there` has it, the same with a number.
fn free_name(there: &[Value]) -> String {
    let taken = |name: &str| {
        let mut names = there
            .iter()
            .filter_map(|container| container["Name"].as_str());
        names.any(|known| known.trim_start_matches('/') == name)
    };
    let mut name = NAME.to_owned();
    let mut number = 1;
    while taken(&name) {
        number += 1;
        name = format!("{NAME}-{number}");
    }
    name
}

/// See to it that a container runs and holds the bank's volumes. No other
/// one goes before that, whatever it holds and wherever an earlier run was
/// cut off.
fn ensure_with<D: Docker>(docker: &mut D) -> Result<Kept, String> {
    let Some(before) = stack(docker)? else {
        return Ok(Kept::Nothing);
    };
    let Some(held) = wanted(docker, &before)? else {
        return Ok(Kept::Nothing);
    };
    let mut others = ours(docker)?;
    let kept = if let Some(good) = others.iter().position(|keeper| holds(keeper, &held)) {
        others.remove(good);
        Kept::Already
    } else {
        for volume in &held.volumes {
            let ran = docker.run(&args(&["volume", "inspect", volume]), MINUTE);
            if !ran.ok() {
                return Err(format!("the volume {volume} is not there: {}", why(&ran)));
            }
        }
        let name = free_name(&others);
        let made = docker.run(&create_args(&name, &held), MINUTE);
        if !made.ok() {
            return Err(why(&made));
        }
        let id = String::from_utf8_lossy(&made.stdout).trim().to_owned();
        if let Err(reason) = must(docker, &["start", &id]) {
            let _ = must(docker, &["rm", "--force", &id]);
            return Err(reason);
        }
        // While the bank's containers are there, no prune takes its volumes.
        // Without them one can, and Docker then made empty ones here.
        let after = stack(docker)?;
        if !after.is_some_and(|after| {
            after[0]["Id"] == before[0]["Id"] && after[1]["Id"] == before[1]["Id"]
        }) {
            return Err("the bank's containers were removed or replaced meanwhile, and its volumes may have been pruned. Start the bank and see that your memory is there".to_owned());
        }
        Kept::Now(name, held)
    };
    for other in &others {
        // The bank is protected, and the next run tries again.
        let _ = remove(docker, other);
    }
    Ok(kept)
}

/// Remove the container, if it is there; the volumes stay.
fn remove_with<D: Docker>(docker: &mut D) -> Result<bool, String> {
    let there = ours(docker)?;
    for container in &there {
        remove(docker, container)?;
    }
    Ok(!there.is_empty())
}

/// Runs `work` while no other install or update changes the container.
fn locked<T>(directory: &Path, wait: Duration, work: impl FnOnce() -> T) -> Result<T, String> {
    let mut lock = lock::Lock::new(directory.join(LOCK));
    let until = Instant::now() + wait;
    loop {
        match lock.acquire() {
            Ok(true) => return Ok(work()),
            Ok(false) if Instant::now() < until => thread::sleep(Duration::from_millis(50)),
            Ok(false) => return Err("another install or update is changing it".to_owned()),
            Err(error) => return Err(format!("its lock cannot be taken: {error}")),
        }
    }
}

fn real() -> Result<docker::Real, String> {
    Ok(docker::Real {
        program: docker::program().map_err(|_| "no docker program was found".to_owned())?,
        interruptible: false,
    })
}

/// One line for the user, and whether it is news or a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::cli) struct Done {
    pub line: String,
    pub changed: bool,
    pub failed: bool,
}

impl Done {
    pub fn unchanged(line: impl Into<String>) -> Self {
        Self {
            line: line.into(),
            changed: false,
            failed: false,
        }
    }
}

/// Set to `off`, the installer and `update` leave Docker alone here, for an
/// image build or a test run on a computer that is not the bank's.
const SETTING: &str = "PSEUDOLIFE_KEEP_VOLUMES";

/// What the installer and `update` do: make the container or see that it is
/// right, unless the user switched it off (`directory` holds that choice).
/// `here`: the installer or a Docker-tier update. `None`: [`SETTING`] is off.
pub(in crate::cli) fn set_up(here: bool, directory: &Path) -> Option<Done> {
    if std::env::var(SETTING).is_ok_and(|value| value.trim().eq_ignore_ascii_case("off")) {
        return None;
    }
    Some(if !here {
        Done::unchanged(
            "Bank volumes: no bank was confirmed through Docker. This update can check only the selected engine, if available",
        )
    } else {
        match real() {
            Ok(mut docker) => unless_off(&mut docker, directory),
            Err(reason) => said(Err(reason)),
        }
    })
}

fn unless_off<D: Docker>(docker: &mut D, directory: &Path) -> Done {
    let done = locked(directory, 2 * MINUTE, || {
        if directory.join(OFF).exists() {
            Done::unchanged(format!(
                "Bank volumes: the container that protects them from docker volume prune -a is switched off here; nothing changed. To switch it on: {TURN_ON}"
            ))
        } else {
            said(ensure_with(docker))
        }
    });
    done.unwrap_or_else(|reason| said(Err(reason)))
}

fn said(kept: Result<Kept, String>) -> Done {
    match kept {
        Ok(Kept::Already) => Done::unchanged(
            "Bank volumes: already protected from docker volume prune -a; nothing changed",
        ),
        Ok(Kept::Now(name, held)) => {
            let names: Vec<String> = held.volumes.into_iter().collect();
            Done {
                line: format!(
                    "Bank volumes: the small container {name} now keeps {} in use, so docker volume prune -a cannot delete the bank while its stack is down. To remove it: {TURN_OFF}",
                    names.join(" and ")
                ),
                changed: true,
                failed: false,
            }
        }
        Ok(Kept::Nothing) => Done::unchanged(
            "Bank volumes: nothing to protect; the bank's two containers are not here, or they keep their files in folders of this computer",
        ),
        Err(reason) => Done {
            line: format!(
                "Bank volumes: NOT protected from docker volume prune -a: {reason}. Then run: {TURN_ON}"
            ),
            changed: false,
            failed: true,
        },
    }
}

/// The installer's `keep-volumes ensure|on|off`: the line and the exit code.
pub(in crate::cli) fn step(step: &str, directory: &Path) -> (String, u8) {
    if step == "ensure" {
        return set_up(true, directory).map_or((String::new(), 0), |done| {
            (done.line, u8::from(done.failed))
        });
    }
    match real() {
        Ok(mut docker) => {
            let on = step == "on";
            let done = locked(directory, 2 * MINUTE, || switch(&mut docker, directory, on));
            done.unwrap_or_else(|reason| {
                let line = format!("Bank volumes: nothing was changed, because {reason}");
                (line, 1)
            })
        }
        Err(reason) => (said(Err(reason)).line, 1),
    }
}

/// The user's choice. It is saved before anything else, because one that is
/// not saved would be undone by the next update.
fn switch<D: Docker>(docker: &mut D, directory: &Path, on: bool) -> (String, u8) {
    let off = directory.join(OFF);
    let saved = if on {
        match fs::remove_file(&off) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
            _ => Ok(()),
        }
    } else {
        // That the file is there says it all. Nothing is written into it, so
        // a full disk cannot leave it there and still report an error.
        fs::File::create(&off)
            .map(drop)
            .map_err(|error| error.to_string())
    };
    if let Err(error) = saved {
        return (
            format!(
                "Bank volumes: nothing was changed, because {} could not be {} ({error}). Make that folder writable, then retry",
                off.display(),
                if on { "removed" } else { "written" }
            ),
            1,
        );
    }
    if on {
        let done = said(ensure_with(docker));
        return (done.line, u8::from(done.failed));
    }
    match remove_with(docker) {
        Ok(removed) => (
            format!(
                "Bank volumes: the container {NAME} {}, and updates leave it off. The volumes stay, but while the bank's stack is down docker volume prune -a now deletes them. To switch it on again: {TURN_ON}",
                if removed {
                    "is removed"
                } else {
                    "was not there"
                }
            ),
            0,
        ),
        Err(reason) => (
            format!(
                "Bank volumes: switched off, but the container may still be there: {reason}. When Docker runs, run this again: {TURN_OFF}"
            ),
            1,
        ),
    }
}

#[cfg(test)]
#[path = "keeper_tests.rs"]
mod tests;
