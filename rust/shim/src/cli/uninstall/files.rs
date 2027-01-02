//! Pseudolife's own folder: logins, records and logs go; whatever holds
//! memory, and whatever this list does not know, stays and is named.
use super::apps::{holds_data, link_to, near_data, not_through_links, remove_empty, remove_folder};
use super::{Machine, Plan};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The containers of a bank that runs on this computer.
const CONTAINERS: [&str; 3] = [
    crate::cli::update::PG_CONTAINER,
    crate::cli::update::DAEMON_CONTAINER,
    "pseudolife-mcp-extractor",
];

/// The same as services of our Compose project.
const SERVICES: [&str; 3] = ["pseudolife-pg", "pseudolife-daemon", "pseudolife-extractor"];

/// The name of the container in a line of [`containers`], when it is ours.
/// An update that was cut off can leave it with twelve characters before its
/// own name, so its place in our Compose project counts as well. The one that
/// keeps the bank's volumes in use is known by its label.
fn ours(line: &str) -> Option<&str> {
    let mut parts = line.split('\t');
    let name = parts.next()?.trim();
    let (project, service) = (parts.next()?.trim(), parts.next()?.trim());
    let renamed = name
        .split_once('_')
        .is_some_and(|(id, own)| id.len() == 12 && CONTAINERS.contains(&own));
    let keeps_volumes = parts.next().is_some_and(|label| !label.trim().is_empty());
    (CONTAINERS.contains(&name)
        || renamed
        || keeps_volumes
        || (project == "pseudolife-mcp" && SERVICES.contains(&service)))
    .then_some(name)
}

/// Runs Docker and gives its exit code and what it said.
pub(super) fn docker(
    words: &[&str],
    environment: Option<&BTreeMap<String, String>>,
) -> (i32, String) {
    let program = std::env::var("PSEUDOLIFE_DOCKER")
        .ok()
        .filter(|docker| !docker.is_empty())
        .unwrap_or_else(|| "docker".into());
    let argv: Vec<String> = std::iter::once(program)
        .chain(words.iter().map(|word| (*word).to_owned()))
        .collect();
    // Postgres can take a minute to end by itself.
    let longest = if words.first() == Some(&"stop") {
        240
    } else {
        60
    };
    crate::cli::update::run_cli(&argv, environment, longest, false)
}

/// The cause that Docker gives for a failure, in plain words.
pub(super) fn cause(said: &str) -> String {
    use crate::pg::resolution::{plain_cause, plain_words};
    // What the engine answered is about one thing that it has, and `docker
    // version` shows nothing of that, unless it does not take this client.
    let answered = said.lines().any(|line| {
        line.trim_start()
            .strip_prefix("Error response from daemon: ")
            .is_some_and(|rest| !rest.starts_with("client version"))
    });
    let words = if answered {
        plain_words(said)
    } else {
        plain_cause(said)
    };
    words.unwrap_or_else(|| "docker version shows why".into())
}

/// Which of our containers Docker has here, running or not; nothing where
/// there is no Docker, as far as this shell can find it.
pub(super) fn containers() -> Result<Option<Vec<String>>, String> {
    let format = [
        "com.docker.compose.project",
        "com.docker.compose.service",
        crate::cli::restore_cli::keeper::LABEL,
    ]
    .iter()
    .fold(String::from("{{.Names}}"), |format, label| {
        format!("{format}\t{{{{.Label \"{label}\"}}}}")
    });
    let (code, said) = docker(&["ps", "--all", "--format", &format], None);
    if code == 0 {
        return Ok(Some(
            said.lines().filter_map(ours).map(str::to_owned).collect(),
        ));
    }
    if said.contains(crate::cli::update::seams::MISSING) {
        return Ok(None);
    }
    Err(cause(&said))
}

/// Why nobody can say that the Docker in use is this computer's own. Another
/// computer's has containers and volumes of the same names as ours. The rule
/// is that of the installers: a socket or a pipe is taken for ours, and a port,
/// which can be a tunnel, is not.
pub(super) fn docker_elsewhere() -> Option<String> {
    let (code, said) = docker(
        &["context", "inspect", "-f", "{{.Endpoints.docker.Host}}"],
        None,
    );
    if code != 0 {
        return Some(format!("does not say where it works ({})", cause(&said)));
    }
    let endpoint = said.trim();
    if endpoint.is_empty() {
        return Some("does not say where it works".into());
    }
    (crate::cli::entries::own_bank::on_this_machine(endpoint) != Some(true))
        .then(|| "works at another address than this computer's own socket or pipe".into())
}

pub(super) const GROUP: &str = "Files";

/// What a name in Pseudolife's folder is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Working,
    Login,
    /// It goes with the lock on it.
    Lock,
    /// It holds memory, or belongs to a bank on this computer.
    Bank,
    /// The user made it a link, so what is behind it can be theirs.
    Link,
    /// The records of the bank's programs in Docker; they go with those.
    Stack,
    /// What opens a bank again whose programs are gone.
    Kept,
    Unknown,
}

fn item(name: &str) -> Item {
    match name {
        "banks" | "claude-code-agents" | "agent-state" => Item::Login,
        "update.lock" | "update.lock.pid" => Item::Lock,
        "downloads"
        | "handshake-cache"
        | "locks"
        | "digests"
        | "t3-routes"
        | "spawn-locks"
        | "watch"
        | "tunnel"
        | "client-engine"
        | "claude-shim.log"
        | "codex-shim.log"
        | "unattended-update.log"
        | "unattended-attended-releases"
        | "extractor-shims.env" => Item::Working,
        "backups" | "documents" | "moves" | "embedded_pg" | "ownership-repair" => Item::Bank,
        "update-engine" | "compose" | "extractor-move" => Item::Stack,
        // Whether the bank has its daily backup and its volumes are kept.
        _ if name.starts_with("backup-job.") || name.starts_with("keep-volumes.") => Item::Stack,
        // Whose the backups in `backups` are.
        "backup-computer.json" => Item::Bank,
        "kept-bank" => Item::Kept,
        _ if name.ends_with(".token") => Item::Login,
        _ if name.starts_with("extractor-shims.env.")
            || name.starts_with(".extractor-shims.env.")
            || name.starts_with("update-clients")
            || (name.starts_with("client-update.") && name.ends_with(".incomplete")) =>
        {
            Item::Working
        }
        _ => Item::Unknown,
    }
}

/// What is in our own folder, by name.
fn found(machine: &Machine) -> Vec<(PathBuf, Item)> {
    // In the folder that the variable names, nothing of ours is looked for.
    if machine.own_is_link() || near_data(&machine.own()) && !holds_data(&machine.own()) {
        return Vec::new();
    }
    let mut found: Vec<_> = std::fs::read_dir(machine.own())
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let item = match item(&entry.file_name().to_string_lossy()) {
                Item::Working | Item::Login if link_to(&machine.own(), &entry.path()).is_some() => {
                    Item::Link
                }
                item => item,
            };
            // The user's folder can be below ours.
            let item = if near_data(&entry.path()) {
                Item::Unknown
            } else {
                item
            };
            Some((entry.path(), item))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// The folder for caches, and where in it the extractors note the settings
/// they run with.
pub(super) fn settings_notes() -> Option<(PathBuf, PathBuf)> {
    // Windows itself answers with the signed-in user's folder, also where the
    // environment names another one, as it does in tests.
    let named = std::env::var_os("LOCALAPPDATA").filter(|_| cfg!(windows));
    let cache = named
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::cache_dir)?;
    let notes = cache.join("pseudolife-mcp").join("extractor-settings");
    Some((cache, notes))
}

/// `bank`: this computer has one of its own. `stack`: its programs go, and
/// their records with them.
pub(super) fn add<'a>(machine: &'a Machine, plan: &mut Plan<'a>, bank: bool, stack: bool) {
    let all = found(machine);
    let shown = machine.shown(&machine.own());
    if all
        .iter()
        .any(|(path, item)| *item == Item::Working && path.ends_with("tunnel"))
    {
        plan.notes.push(format!(
            "The folder of the earlier ChatGPT tunnel goes, too. It can hold an OpenAI key that still works. If no other computer uses that tunnel, take its access back first: {}",
            crate::cli::tunnel::GUIDE_URL
        ));
    }
    let mut remove = |what: String, wanted: Item| {
        let goes: Vec<_> = all.iter().filter(|(_, item)| *item == wanted).collect();
        if !goes.is_empty() {
            super::backups::stop(plan, goes.into_iter().map(|(path, _)| path));
            plan.step(GROUP, what, move || {
                for (path, item) in found(machine) {
                    if item == wanted {
                        remove_folder(&machine.own(), &path)?;
                        crate::fault::point();
                    }
                }
                Ok(())
            });
        }
    };
    remove(format!("logs and records in {shown}"), Item::Working);
    remove(format!("this computer's logins in {shown}"), Item::Login);
    if stack {
        remove(format!("the bank's update records in {shown}"), Item::Stack);
    }
    let notes = settings_notes().and_then(|(cache, notes)| {
        let mut mine = not_through_links(machine, plan, GROUP, &cache, vec![notes]);
        Some((cache, mine.pop()?))
    });
    if let Some((cache, notes)) = notes {
        super::backups::stop(plan, [&notes]);
        plan.step(
            GROUP,
            format!("records in {}", machine.shown(&notes)),
            move || {
                remove_folder(&cache, &notes)?;
                if let Some(folder) = notes.parent() {
                    // It stays while anything else is in it.
                    remove_empty(&cache, folder);
                }
                Ok(())
            },
        );
    }
    if !bank && all.iter().any(|(_, item)| *item == Item::Login) {
        plan.notes.push(
            "The bank itself is not touched. To use it from this computer again, you need a new pairing code: run pseudolife-mcp invite on the bank's computer.".into(),
        );
    }
    let list = |wanted: Item| {
        all.iter()
            .filter(|(_, item)| *item == wanted)
            .map(|(path, _)| machine.shown(path))
            .collect::<Vec<_>>()
    };
    for path in list(Item::Bank) {
        plan.stays("Your memory", path);
    }
    if !stack {
        for path in list(Item::Stack) {
            plan.stays(GROUP, format!("{path} (it belongs to a memory bank)"));
        }
    }
    let unknown = list(Item::Unknown);
    if !unknown.is_empty() {
        plan.stays(
            GROUP,
            format!(
                "{} (this command does not know what it is)",
                unknown.join(", ")
            ),
        );
    }
    for path in list(Item::Link) {
        plan.stays(
            GROUP,
            format!("{path}, and what it leads to (it is a link of yours to another place)"),
        );
    }
    if machine.own_is_link() {
        plan.stays(
            GROUP,
            format!(
                "the folder {shown}, and what it leads to (it is a link of yours to another place). This computer's logins are in it, in the files named *.token and in the folder banks"
            ),
        );
    }
    if let Some(folder) = machine.elsewhere() {
        let login = if folder.join(UPDATE_LOGIN).is_file() {
            format!("; the file {UPDATE_LOGIN} in it is a login of Pseudolife's scheduled update")
        } else {
            String::new()
        };
        // The retired lite tier kept its bank beside the program.
        let own = !super::program::chosen_place(&machine.layout)
            && machine
                .layout
                .root
                .parent()
                .is_some_and(|base| crate::runtime::same_path(base, folder));
        let program = if own { ", except for the program" } else { "" };
        plan.stays(
            GROUP,
            format!(
                "the folder {}, which PSEUDOLIFE_MCP_DATA_DIR names (this command does not look for Pseudolife's files there{program}{login})",
                machine.shown(folder)
            ),
        );
    }
}

/// The login that an earlier release wrote for the scheduled update.
const UPDATE_LOGIN: &str = "unattended-update.token";

/// The files of an update's lock.
pub(super) const LOCKS: [&str; 2] = ["update.lock", "update.lock.pid"];

/// Those in our own folder. Any other folder keeps its files, whoever holds
/// a lock there.
fn locks(machine: &Machine) -> Vec<PathBuf> {
    if machine.own_is_link() {
        return Vec::new();
    }
    LOCKS
        .map(|name| machine.own().join(name))
        .into_iter()
        .filter(|path| path.symlink_metadata().is_ok_and(|meta| meta.is_file()))
        .collect()
}

pub(super) fn locks_left(machine: &Machine) -> bool {
    !locks(machine).is_empty()
}

/// Removes the lock files after their lock is released, and our own folder
/// when nothing is left in it.
pub(super) fn finish(machine: &Machine) {
    for path in locks(machine) {
        let _ = std::fs::remove_file(path);
    }
    remove_empty(&machine.home, &machine.own());
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;
