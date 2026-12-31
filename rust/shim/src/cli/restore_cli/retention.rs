//! Whose each pair in a backup folder is, and how the bank's rows compare
//! with those of the last week's pairs.
//!
//! Which pairs go is decided by their age alone (`docker_backup::rotate`),
//! and never for a pair that may be another bank's: two computers can back up
//! into one folder, and their containers have the same names. So each pair
//! gets a manifest that names the computer. The row counts in it are
//! information for the user; no pair is kept or removed because of them.
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use serde_json::{Value, json};

use super::docker_backup;

pub(super) type Counts = BTreeMap<String, i64>;

/// The tables whose rows are the user's memory, and what a person calls them.
const TABLES: [(&str, &str); 3] = [
    ("public.entries", "notes"),
    ("public.facts", "facts"),
    ("public.lessons", "lessons"),
];
/// "Far fewer" is a fall by more than this share of the rows ...
const DROP_PERCENT: i64 = 25;
/// ... and by at least this many, so that a new user who deletes three of ten
/// notes hears nothing ...
const DROP_ROWS: i64 = 10;
/// ... or a table that held at least this many and is empty.
const EMPTIED_ROWS: i64 = 5;
const COMPUTER: &str = "backup-computer.json";
const WEEK: Duration = Duration::from_secs(7 * 86_400);

/// Which bank a run backs up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Bank {
    /// This computer, as [`computer`] names it.
    pub computer: String,
    pub container: String,
    pub database: String,
    /// The run's options named it; else it is this computer's own.
    pub named: bool,
}

/// One pair of this bank, or what is left of it.
#[derive(Debug)]
pub(super) struct Pair {
    pub stamp: String,
    /// When its dump was written, if both halves are there.
    pub complete: Option<SystemTime>,
    counts: Option<Counts>,
}

/// A backup folder as one bank's run sees it.
#[derive(Debug, Default)]
pub(super) struct Folder {
    pub own: Vec<Pair>,
    /// When each whole pair that names no bank was written: an older
    /// release's, or one whose run was killed before it wrote the manifest.
    /// Nobody can tell whose they are, so nothing ever removes them.
    pub unnamed: Vec<SystemTime>,
}

fn manifest_name(stamp: &str) -> String {
    format!("pseudolife_backup-{stamp}.json")
}

/// The stamp of one of this command's manifests.
pub(super) fn manifest_stamp(name: &str) -> Option<&str> {
    let stamp = name
        .strip_prefix("pseudolife_backup-")?
        .strip_suffix(".json")?;
    docker_backup::stamp_shape(stamp).then_some(stamp)
}

/// Write `value` beside `path`, flush it and rename it into place, private
/// to this user as the dumps are.
fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    use std::io::Write;
    let mut part = path.as_os_str().to_os_string();
    part.push(".part");
    let part = PathBuf::from(part);
    match fs::remove_file(&part) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let written = (|| {
        let mut file = super::docker::private_file(&part)?;
        file.write_all(format!("{value:#}\n").as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&part, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&part);
    }
    written
}

/// This computer's own name in the manifests, once a run has made it.
pub(super) fn known_computer(data_dir: &Path) -> io::Result<Option<String>> {
    match fs::read(data_dir.join(COMPUTER)) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes).unwrap_or_default();
            Ok(value["id"].as_str().map(str::to_owned))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The same; the first run makes it, at random. Runs under the update lock.
pub(super) fn computer(data_dir: &Path) -> io::Result<String> {
    if let Some(id) = known_computer(data_dir)? {
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    write_json(&data_dir.join(COMPUTER), &json!({"id": id}))?;
    Ok(id)
}

fn counts_in(manifest: &Value) -> Option<Counts> {
    TABLES
        .iter()
        .map(|(table, _)| Some(((*table).to_owned(), manifest["tables"][*table].as_i64()?)))
        .collect()
}

/// The bank a manifest's pair is of.
fn bank_of(manifest: &Value) -> Option<Bank> {
    let text = |key: &str| manifest[key].as_str().map(str::to_owned);
    Some(Bank {
        computer: text("computer")?,
        container: text("container")?,
        database: text("database")?,
        named: manifest["named"].as_bool()?,
    })
}

/// Whether both are the same bank. This computer's own is that one, whatever
/// its container is called.
fn same(a: &Bank, b: &Bank) -> bool {
    a.computer == b.computer
        && a.named == b.named
        && (!a.named || (&a.container, &a.database) == (&b.container, &b.database))
}

/// Look through `directory` for the pairs that say they are `bank`'s.
pub(super) fn scan(directory: &Path, bank: &Bank) -> io::Result<Folder> {
    let mut found: BTreeMap<String, [Option<PathBuf>; 2]> = BTreeMap::new();
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Folder::default()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some((half, stamp)) = name.to_str().and_then(docker_backup::rotation_name) else {
            continue;
        };
        if fs::symlink_metadata(entry.path()).is_ok_and(|meta| meta.is_file()) {
            found.entry(stamp.to_owned()).or_default()[half as usize] = Some(entry.path());
        }
    }
    let mut folder = Folder::default();
    for (stamp, halves) in found {
        let complete = match &halves {
            [Some(dump), Some(_)] => fs::metadata(dump).and_then(|meta| meta.modified()).ok(),
            _ => None,
        };
        // One that is there and cannot be read may be anybody's.
        let manifest = match fs::read(directory.join(manifest_name(&stamp))) {
            Ok(bytes) => Some(serde_json::from_slice(&bytes).unwrap_or(Value::Null)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => Some(Value::Null),
        };
        match &manifest {
            None => folder.unnamed.extend(complete),
            Some(manifest) if bank_of(manifest).is_some_and(|of| same(&of, bank)) => {
                folder.own.push(Pair {
                    stamp,
                    complete,
                    counts: counts_in(manifest),
                });
            }
            Some(_) => {}
        }
    }
    Ok(folder)
}

/// The manifest of the pair `stamp`.
pub(super) fn manifest(stamp: &str, bank: &Bank, rows: &Counts, now: SystemTime) -> Value {
    let tables: Counts = TABLES
        .iter()
        // A table the dump does not carry holds none.
        .map(|(table, _)| ((*table).to_owned(), rows.get(*table).copied().unwrap_or(0)))
        .collect();
    json!({
        "dump": format!("pseudolife_memory-{stamp}.sql.gz"),
        "created_at": chrono::DateTime::<chrono::Utc>::from(now)
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string(),
        "computer": bank.computer,
        "container": bank.container,
        "database": bank.database,
        "named": bank.named,
        "rotation": "ok",
        "tables": tables,
    })
}

/// The manifest beside the pair `stamp`, if it can be read.
pub(super) fn read_manifest(directory: &Path, stamp: &str) -> Option<Value> {
    serde_json::from_slice(&fs::read(directory.join(manifest_name(stamp))).ok()?).ok()
}

pub(super) fn write_manifest(directory: &Path, stamp: &str, manifest: &Value) -> io::Result<()> {
    write_json(&directory.join(manifest_name(stamp)), manifest)
}

/// What the bank lost against the most that any pair of the last week holds,
/// as `notes 1200 to 300, lessons 40 to 0`; `None` when that is not much.
pub(super) fn shrunk(own: &[Pair], now: SystemTime, manifest: &Value) -> Option<String> {
    let after = counts_in(manifest)?;
    let mut most: HashMap<&str, i64> = HashMap::new();
    for pair in own {
        let lately = pair
            .complete
            .is_some_and(|at| now.duration_since(at).is_ok_and(|age| age <= WEEK));
        for (table, rows) in pair.counts.iter().flatten().filter(|_| lately) {
            let entry = most.entry(table).or_default();
            *entry = (*entry).max(*rows);
        }
    }
    let lost: Vec<String> = TABLES
        .iter()
        .filter_map(|(table, called)| {
            let (was, is) = (most.get(table).copied().unwrap_or(0), after[*table]);
            let fell = was.saturating_sub(is);
            let share = i128::from(fell) * 100 > i128::from(was) * i128::from(DROP_PERCENT);
            ((share && fell >= DROP_ROWS) || (is == 0 && was >= EMPTIED_ROWS))
                .then(|| format!("{called} {was} to {is}"))
        })
        .collect();
    (!lost.is_empty()).then(|| lost.join(", "))
}

/// Delete the manifests whose dump rotation removed.
pub(super) fn sweep_manifests(directory: &Path, removed: &[PathBuf]) {
    for path in removed {
        let stamp = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(docker_backup::rotation_name)
            .map(|(_, stamp)| stamp);
        if let Some(stamp) = stamp
            && !directory
                .join(format!("pseudolife_memory-{stamp}.sql.gz"))
                .exists()
        {
            let _ = fs::remove_file(directory.join(manifest_name(stamp)));
        }
    }
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
