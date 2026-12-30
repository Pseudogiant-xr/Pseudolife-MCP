//! Pseudolife's own folder: logins, records and logs go; whatever holds
//! memory, and whatever this list does not know, stays and is named.
use super::apps::remove_folder;
use super::{Machine, Plan};
use std::path::{Path, PathBuf};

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
/// own name, so its place in our Compose project counts as well.
fn ours(line: &str) -> Option<&str> {
    let mut parts = line.split('\t');
    let name = parts.next()?.trim();
    let (project, service) = (parts.next()?.trim(), parts.next()?.trim());
    let renamed = name
        .split_once('_')
        .is_some_and(|(id, own)| id.len() == 12 && CONTAINERS.contains(&own));
    (CONTAINERS.contains(&name)
        || renamed
        || (project == "pseudolife-mcp" && SERVICES.contains(&service)))
    .then_some(name)
}

/// Which of our containers Docker has here, running or not. A computer
/// without Docker has none.
pub(super) fn containers() -> Result<Vec<String>, String> {
    let docker = std::env::var("PSEUDOLIFE_DOCKER")
        .ok()
        .filter(|docker| !docker.is_empty())
        .unwrap_or_else(|| "docker".into());
    const FORMAT: &str = "{{.Names}}\t{{.Label \"com.docker.compose.project\"}}\t{{.Label \"com.docker.compose.service\"}}";
    let argv = [&docker, "ps", "--all", "--format", FORMAT].map(str::to_owned);
    let (code, said) = crate::cli::update::run_cli(&argv, None, 30, false);
    if code == 0 {
        return Ok(said.lines().filter_map(ours).map(str::to_owned).collect());
    }
    if said.contains(crate::cli::update::seams::MISSING) {
        return Ok(Vec::new());
    }
    Err(said.lines().next().unwrap_or_default().trim().to_owned())
}

/// What a name in Pseudolife's folder is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Working,
    Login,
    /// It goes with the lock on it.
    Lock,
    /// It holds memory, or belongs to a bank on this computer.
    Bank,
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
        "backups" | "documents" | "moves" | "update-engine" | "compose" | "embedded_pg"
        | "ownership-repair" => Item::Bank,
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

/// What is in `folder`, by name.
fn found(folder: &Path) -> Vec<(PathBuf, Item)> {
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            Some((entry.path(), item(&entry.file_name().to_string_lossy())))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// Where the extractors note the settings they run with.
fn settings_notes() -> Option<PathBuf> {
    // Windows itself answers with the signed-in user's folder, also where the
    // environment names another one, as it does in tests.
    let named = std::env::var_os("LOCALAPPDATA").filter(|_| cfg!(windows));
    let cache = named
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::cache_dir)?;
    Some(cache.join("pseudolife-mcp").join("extractor-settings"))
}

pub(super) fn add<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    const GROUP: &str = "Files";
    let all = found(&machine.data);
    let shown = machine.shown(&machine.data);
    if machine.data.join("tunnel").is_dir() {
        plan.notes.push(format!(
            "The folder of the earlier ChatGPT tunnel goes, too. It can hold an OpenAI key that still works. If no other computer uses that tunnel, take its access back first: {}",
            crate::cli::tunnel::GUIDE_URL
        ));
    }
    let mut remove = |what: String, wanted: Item| {
        if all.iter().any(|(_, item)| *item == wanted) {
            plan.step(GROUP, what, move || {
                for (path, item) in found(&machine.data) {
                    if item == wanted {
                        remove_folder(&path)?;
                        crate::fault::point();
                    }
                }
                Ok(())
            });
        }
    };
    remove(format!("logs and records in {shown}"), Item::Working);
    remove(format!("this computer's logins in {shown}"), Item::Login);
    if let Some(notes) = settings_notes().filter(|notes| notes.is_dir()) {
        plan.step(
            GROUP,
            format!("records in {}", machine.shown(&notes)),
            move || {
                remove_folder(&notes)?;
                if let Some(folder) = notes.parent() {
                    // It stays while anything else is in it.
                    let _ = std::fs::remove_dir(folder);
                }
                Ok(())
            },
        );
    }
    if all.iter().any(|(_, item)| *item == Item::Login) {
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
        plan.stays(GROUP, format!("{path} (it belongs to a memory bank)"));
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
}

pub(super) fn locks_left(machine: &Machine) -> bool {
    found(&machine.data)
        .iter()
        .any(|(_, item)| *item == Item::Lock)
}

/// Removes the lock files after their lock is released, and the folder when
/// nothing is left in it.
pub(super) fn finish(machine: &Machine) {
    for (path, item) in found(&machine.data) {
        if item == Item::Lock {
            let _ = std::fs::remove_file(path);
        }
    }
    let _ = std::fs::remove_dir(&machine.data);
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;
