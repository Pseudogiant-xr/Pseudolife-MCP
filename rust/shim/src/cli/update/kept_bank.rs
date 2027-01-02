//! What an uninstall kept of this computer's bank: the folder with its
//! password and the notes about its volumes. `uninstall` writes it; an update
//! that starts the bank again reads it and removes it.

use serde_json::Value;
use std::path::{Path, PathBuf};

pub(in crate::cli) const RECORD: &str = "bank.json";
pub(in crate::cli) const PASSWORD: &str = "ops.env";
pub(in crate::cli) const READ_ME: &str = "README.txt";
/// A copy of the accepted engine selection: which release the bank last ran.
pub(in crate::cli) const ENGINE: &str = "engine.json";

/// Every file that an uninstall writes there.
pub(in crate::cli) const FILES: [&str; 4] = [PASSWORD, RECORD, READ_ME, ENGINE];

pub(in crate::cli) fn folder(own: &Path) -> PathBuf {
    own.join("kept-bank")
}

/// Always in `~/.pseudolife-mcp`, also where `PSEUDOLIFE_MCP_DATA_DIR` names
/// another folder: that one is the user's, and an uninstall writes nothing
/// there.
fn here() -> PathBuf {
    folder(&crate::runtime::home().join(".pseudolife-mcp"))
}

/// Where that copy is. With it the installer starts the same release again; it
/// refuses a bank of which nothing says what ran it.
pub(in crate::cli) fn engine() -> PathBuf {
    here().join(ENGINE)
}

/// The volume that holds the memories, as that uninstall noted it.
pub(in crate::cli) fn volume() -> Option<String> {
    let record: Value = serde_json::from_slice(&std::fs::read(here().join(RECORD)).ok()?).ok()?;
    record["bank"].as_str().map(str::to_owned)
}

/// A bank that runs again has its settings back: no old copy of its password
/// stays behind. Another bank that was set up beside it changes nothing.
pub(in crate::cli) fn opened_again() {
    let docker = std::env::var("PSEUDOLIFE_DOCKER")
        .ok()
        .filter(|docker| !docker.is_empty())
        .unwrap_or_else(|| "docker".into());
    forget(&here(), |volume| {
        let filter = format!("volume={volume}");
        let argv = [&docker, "ps", "--filter", &filter, "--format", "{{.Names}}"];
        let (code, said) = super::run_cli(&argv.map(str::to_owned), None, 60, false);
        code == 0 && said.lines().any(|name| name.trim() == super::PG_CONTAINER)
    });
}

fn forget(kept: &Path, runs_on: impl Fn(&str) -> bool) {
    match std::fs::read(kept.join(RECORD)) {
        Ok(record) => {
            let record: Value = serde_json::from_slice(&record).unwrap_or_default();
            if !record["bank"].as_str().is_some_and(runs_on) {
                return;
            }
        }
        // That uninstall was stopped before it removed anything.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return,
    }
    for name in FILES {
        let _ = std::fs::remove_file(kept.join(name));
    }
    let _ = std::fs::remove_dir(kept);
}

/// The command that starts the bank of `checkout` again after an uninstall,
/// where it was built from that checkout.
pub(super) fn start_of(checkout: &Path) -> Option<String> {
    start_in(&here(), checkout)
}

fn start_in(folder: &Path, checkout: &Path) -> Option<String> {
    let record: Value = serde_json::from_slice(&std::fs::read(folder.join(RECORD)).ok()?).ok()?;
    let from = Path::new(record["checkout"].as_str()?);
    let start = record["start"].as_str()?;
    crate::runtime::same_path(from, checkout).then(|| start.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Somebody can set up a new bank instead of opening the one they kept.
    #[test]
    fn only_the_bank_that_was_kept_ends_its_notes() {
        let folder = std::env::temp_dir().join(format!("pl-kept-bank-{}", uuid::Uuid::new_v4()));
        let keep = |record: Option<&str>| {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(PASSWORD), "POSTGRES_PASSWORD=x").unwrap();
            if let Some(record) = record {
                std::fs::write(folder.join(RECORD), record).unwrap();
            }
        };
        for record in [r#"{"bank": "mine"}"#, r#"{"bank": null}"#, "{"] {
            keep(Some(record));
            forget(&folder, |volume| volume == "another");
            assert!(folder.join(PASSWORD).exists(), "{record}");
        }
        keep(Some(r#"{"bank": "mine"}"#));
        forget(&folder, |volume| volume == "mine");
        assert!(!folder.exists());
        // Notes that cannot be read say nothing.
        keep(None);
        std::fs::create_dir(folder.join(RECORD)).unwrap();
        forget(&folder, |_| true);
        assert!(folder.join(PASSWORD).exists());
        std::fs::remove_dir(folder.join(RECORD)).unwrap();
        keep(None);
        forget(&folder, |_| false);
        assert!(!folder.exists());
    }

    /// `update --checkout` finds no daemon after an uninstall. It names the
    /// command that starts it, and only for the checkout that it came from.
    #[test]
    fn a_checkout_learns_how_to_start_the_bank_that_was_removed() {
        let folder = std::env::temp_dir().join(format!("pl-kept-bank-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        let write = |start: Option<&str>| {
            let record = json!({"checkout": folder.join("ours"), "start": start});
            std::fs::write(folder.join(RECORD), record.to_string()).unwrap();
        };
        let start = |checkout: &str| start_in(&folder, &folder.join(checkout));
        assert_eq!(start("ours"), None);
        write(Some("docker compose up"));
        assert_eq!(start("ours").as_deref(), Some("docker compose up"));
        assert_eq!(start("another"), None);
        // The installer starts one that runs released images.
        write(None);
        assert_eq!(start("ours"), None);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
