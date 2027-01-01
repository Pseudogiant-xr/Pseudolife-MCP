//! The user's answer to "may PseudoLife approve its Codex hooks", kept so a
//! later release-mode `pseudolife-mcp update` knows whether it may approve
//! them again for the release it installs (`setup::codex::reapproval`), and
//! the one retry entry that update leaves while it works.
//!
//! The record is `<codex home>/pseudolife/hook-trust.json`, beside the
//! managed connection file. Only this exact document counts as a yes:
//! `{"version":1,"consent":"yes","plugin":"pseudolife-memory@pseudolife-mcp",
//! "codex_home":"<the Codex home, canonical>"}`. A missing file, another
//! field, another value or a record written for another Codex home all
//! count as no, because an approval the user never gave must never be
//! written (and existing approvals in Codex's files are not that answer).
//!
//! The installer writes the record when the user answers (yes or an explicit
//! no; a run that never asked writes nothing), and so does release-mode
//! `update --codex-hook-trust yes|no`.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The plugin whose hooks the record covers.
pub const PLUGIN: &str = "pseudolife-memory@pseudolife-mcp";
const VERSION: u64 = 1;
/// Both files are a few hundred bytes; anything larger is not ours.
const LIMIT: usize = 64 * 1024;

/// The user's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Consent {
    Yes,
    No,
}

/// What the record says, as [`read`] judges it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recorded {
    /// The exact record, with this answer.
    Answer(Consent),
    /// No record: the user was never asked on this host.
    Absent,
    /// A record that is not exactly ours (a field, a value, another Codex
    /// home, unreadable): counted as no, with the reason.
    Unrecognised(String),
}

impl Recorded {
    /// Only an exact yes is a yes.
    pub fn is_yes(&self) -> bool {
        *self == Recorded::Answer(Consent::Yes)
    }
}

/// The record's path for the Codex home `home`.
pub fn record_path(home: &Path) -> PathBuf {
    home.join("pseudolife").join("hook-trust.json")
}

/// The note that the user set Codex up without hooks (`--codex-hooks skip`).
/// Only `doctor` reads it. It is no answer about approval, so `update` still
/// asks the user before it moves hooks that were approved some other way.
pub fn skip_path(home: &Path) -> PathBuf {
    home.join("pseudolife").join("hooks-skipped.json")
}

/// Leave the note, or take back an earlier one: it follows the latest setup.
pub fn note_skip(home: &Path, skip: bool) -> Result<(), String> {
    let path = skip_path(home);
    if skip == skipped(home) {
        return Ok(());
    }
    if skip {
        return write_document(&path, &json!({"version": VERSION, "hooks": "skip"}), false)
            .map(|_| ());
    }
    std::fs::remove_file(&path)
        .map_err(|error| format!("{} could not be removed ({error})", path.display()))
}

/// Whether the note is there.
pub fn skipped(home: &Path) -> bool {
    matches!(read_document(&skip_path(home)), Ok(Some(note)) if note["hooks"] == "skip")
}

/// The retry entry's path for the Codex home `home`.
pub fn pending_path(home: &Path) -> PathBuf {
    home.join("pseudolife").join("hook-reapproval-pending.json")
}

/// The Codex home as the record names it: canonical, in the ordinary
/// spelling (never Windows' `\\?\` form), so the same home always gives the
/// same text.
pub fn canonical_home(home: &Path) -> Option<String> {
    crate::setup::codex::resolved_path(home)
        .ok()
        .and_then(|path| path.to_str().map(str::to_owned))
}

fn read_document(path: &Path) -> Result<Option<Value>, String> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{} could not be read ({error})", path.display())),
        Ok(_) => {}
    }
    let bytes = crate::board::state::read(path, LIMIT)
        .map_err(|cause| format!("{} could not be read ({cause})", path.display()))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| format!("{} is not JSON", path.display()))
}

fn write_document(path: &Path, document: &Value, first: bool) -> Result<PathBuf, String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no folder", path.display()))?;
    crate::credentials::reject_ancestor_redirects(path)
        .map_err(|_| format!("{} sits under a link, which is refused", path.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("{} could not be created ({error})", parent.display()))?;
    let mut bytes = serde_json::to_vec_pretty(document).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    if first {
        super::files::create_exclusive(path, &bytes).map_err(|error| error.to_string())?;
    } else {
        crate::board::state::atomic_write(path, &bytes, None)
            .map_err(|cause| format!("{} could not be written ({cause})", path.display()))?;
    }
    Ok(path.to_owned())
}

/// The answer recorded for the Codex home `home`.
pub fn read(home: &Path) -> Recorded {
    let path = record_path(home);
    let document = match read_document(&path) {
        Ok(None) => return Recorded::Absent,
        Ok(Some(document)) => document,
        Err(cause) => return Recorded::Unrecognised(cause),
    };
    let unrecognised = |why: &str| Recorded::Unrecognised(format!("{} {why}", path.display()));
    let Some(fields) = document.as_object() else {
        return unrecognised("is not a JSON object");
    };
    if fields.len() != 4
        || !["version", "consent", "plugin", "codex_home"]
            .iter()
            .all(|key| fields.contains_key(*key))
    {
        return unrecognised(
            "does not have exactly the fields version, consent, plugin and codex_home",
        );
    }
    if fields["version"].as_u64() != Some(VERSION) {
        return unrecognised("has a version this release does not know");
    }
    if fields["plugin"].as_str() != Some(PLUGIN) {
        return unrecognised("names another plugin");
    }
    match (fields["codex_home"].as_str(), canonical_home(home)) {
        (Some(recorded), Some(here)) if recorded == here => {}
        _ => return unrecognised("was written for another Codex home"),
    }
    match fields["consent"].as_str() {
        Some("yes") => Recorded::Answer(Consent::Yes),
        Some("no") => Recorded::Answer(Consent::No),
        _ => unrecognised("records an answer other than yes or no"),
    }
}

/// Record `consent` for the Codex home `home`, replacing any earlier
/// answer. Returns the record's path.
pub fn write(home: &Path, consent: Consent) -> Result<PathBuf, String> {
    save(home, consent, false)
}

/// A first-upgrade answer must lose to any choice made during the prompt,
/// including a flag writer that runs before acquiring the update lock.
pub fn write_first(home: &Path, consent: Consent) -> Result<PathBuf, String> {
    write_first_with_sync(home, consent, |path| {
        super::files::sync_parent(path).is_ok()
    })
}

fn write_first_with_sync(
    home: &Path,
    consent: Consent,
    sync: impl FnOnce(&Path) -> bool,
) -> Result<PathBuf, String> {
    let path =
        save(home, consent, true).map_err(|error| format!("could not save the answer: {error}"))?;
    if !sync(&path) {
        return Err("your answer was published and may already be active, but the folder could not be synced. A retry may use this choice without asking again".into());
    }
    Ok(path)
}

fn save(home: &Path, consent: Consent, first: bool) -> Result<PathBuf, String> {
    let codex_home = canonical_home(home)
        .ok_or_else(|| format!("the Codex home {} could not be resolved", home.display()))?;
    write_document(
        &record_path(home),
        &json!({
            "version": VERSION,
            "consent": match consent { Consent::Yes => "yes", Consent::No => "no" },
            "plugin": PLUGIN,
            "codex_home": codex_home,
        }),
        first,
    )
}

/// What a release-mode update recorded before it moved Codex's plugin copy:
/// the handlers that were approved for the copy installed then, so a rerun
/// for the same release can finish a re-approval the first run could not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// The release the update was installing (`0.30.0`).
    pub release: String,
    /// Codex's hash of the plugin copy installed before the update.
    pub old_bundle: String,
    /// The handler keys approved for that copy, each with the declaration
    /// hash it was approved at.
    pub keys: Vec<(String, String)>,
}

/// The retry entry for `release` in the Codex home `home`, if there is one
/// for exactly that release and home. An entry for another release or home,
/// or one that is not exactly ours, is removed and never honoured.
pub fn take_pending(home: &Path, release: &str) -> Option<Pending> {
    let path = pending_path(home);
    let document = match read_document(&path) {
        Ok(None) => return None,
        Ok(Some(document)) => Some(document),
        Err(_) => None,
    };
    let parsed = document
        .as_ref()
        .and_then(|document| parse_pending(document, home));
    match parsed {
        Some(pending) if pending.release == release => Some(pending),
        _ => {
            let _ = std::fs::remove_file(&path);
            None
        }
    }
}

fn parse_pending(document: &Value, home: &Path) -> Option<Pending> {
    let fields = document.as_object()?;
    if fields.len() != 5
        || fields.get("version")?.as_u64() != Some(VERSION)
        || fields.get("codex_home")?.as_str()? != canonical_home(home)?
    {
        return None;
    }
    let release = fields.get("release")?.as_str()?.to_owned();
    let old_bundle = fields.get("old_bundle")?.as_str()?.to_owned();
    if !crate::setup::codex_hook_trust::is_hash(&old_bundle) {
        return None;
    }
    let mut keys = Vec::new();
    for entry in fields.get("keys")?.as_array()? {
        let pair = entry.as_array()?;
        if pair.len() != 2 {
            return None;
        }
        let key = pair[0].as_str()?;
        let declaration = pair[1].as_str()?;
        if !key.starts_with(&format!("{PLUGIN}:"))
            || !crate::setup::codex_hook_trust::is_hash(declaration)
        {
            return None;
        }
        keys.push((key.to_owned(), declaration.to_owned()));
    }
    Some(Pending {
        release,
        old_bundle,
        keys,
    })
}

/// Record `pending` for the Codex home `home`.
pub fn write_pending(home: &Path, pending: &Pending) -> Result<PathBuf, String> {
    let codex_home = canonical_home(home)
        .ok_or_else(|| format!("the Codex home {} could not be resolved", home.display()))?;
    write_document(
        &pending_path(home),
        &json!({
            "version": VERSION,
            "codex_home": codex_home,
            "release": pending.release,
            "old_bundle": pending.old_bundle,
            "keys": pending.keys.iter().map(|(k, d)| json!([k, d])).collect::<Vec<_>>(),
        }),
        false,
    )
}

/// Remove the retry entry, once its re-approval is done.
pub fn clear_pending(home: &Path) {
    let _ = std::fs::remove_file(pending_path(home));
}

#[cfg(test)]
#[path = "codex_hook_consent_tests.rs"]
mod tests;
