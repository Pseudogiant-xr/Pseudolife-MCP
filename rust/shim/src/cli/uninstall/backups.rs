//! Backups in a folder that goes as a whole. `PSEUDOLIFE_MCP_DATA_DIR` can
//! lead them there, and this command does not always see that variable: the
//! daily backup keeps its own copy of it. So each such folder is looked
//! through first, and a backup in one stops everything.
use super::Plan;
use std::io;
use std::path::{Path, PathBuf};

/// Whether `name` is one that an update, a backup, a restore or a move gives
/// a copy of the bank, or that the retired lite bank's backup gave it.
fn ours(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("pseudolife_") else {
        return false;
    };
    let rest = ["lite_", "safety_", "move_"]
        .iter()
        .find_map(|kind| rest.strip_prefix(kind))
        .unwrap_or(rest);
    let (stamp, ends): (_, &[&str]) = if let Some(stamp) = rest.strip_prefix("memory") {
        (stamp, &[".sql.gz"])
    } else if let Some(stamp) = rest.strip_prefix("state") {
        (stamp, &[".tgz", ".tar.gz"])
    } else {
        return false;
    };
    ends.iter()
        .filter_map(|end| stamp.strip_suffix(end))
        // A move writes one without a stamp.
        .any(|stamp| stamp.is_empty() || stamp.starts_with('-'))
}

/// The first backup in `folder`, by the names alone. It goes exactly where
/// `remove_dir_all` goes: into every folder, and through no link.
fn find(folder: &Path) -> Result<Option<PathBuf>, (PathBuf, io::Error)> {
    let mut folders = match std::fs::symlink_metadata(folder) {
        Ok(meta) if meta.is_dir() => vec![folder.to_owned()],
        Err(why) if why.kind() != io::ErrorKind::NotFound => {
            return Err((folder.to_owned(), why));
        }
        _ => return Ok(None),
    };
    while let Some(folder) = folders.pop() {
        let failed = |why| (folder.clone(), why);
        let entries = match std::fs::read_dir(&folder) {
            // An app can tidy its own folder meanwhile.
            Err(why) if why.kind() == io::ErrorKind::NotFound => continue,
            entries => entries.map_err(failed)?,
        };
        for entry in entries {
            let entry = entry.map_err(failed)?;
            let kind = entry.file_type().map_err(failed)?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() && ours(&entry.file_name().to_string_lossy()) {
                return Ok(Some(entry.path()));
            }
        }
    }
    Ok(None)
}

/// The folder to move for `backup`: the data folder around `backups` or
/// `moves`, because more than the backups can be in it; otherwise its own.
fn around<'a>(backup: &'a Path, goes: &Path) -> &'a Path {
    let own = backup.parent().unwrap_or(backup);
    own.ancestors()
        .take_while(|folder| folder.starts_with(goes) && *folder != goes)
        .filter(|folder| folder.ends_with("backups") || folder.ends_with("moves"))
        .last()
        .and_then(Path::parent)
        .unwrap_or(own)
}

/// Refuses for every one of `folders` that holds a backup, or that cannot be
/// looked through. They all go as a whole, and no link leads to them.
pub(super) fn stop<'f>(plan: &mut Plan, folders: impl IntoIterator<Item = &'f PathBuf>) {
    for goes in folders {
        // The variable names a place in it, and that is refused already.
        if super::apps::in_folder(goes) {
            continue;
        }
        match find(goes) {
            Ok(None) => {}
            Ok(Some(backup)) => plan.refuse(format!(
                "{} is a backup of your memory, and it lies in {}, a folder that this command deletes. Move the folder {} with everything in it to another place, and run this again",
                backup.display(),
                goes.display(),
                around(&backup, goes).display()
            )),
            Err((folder, why)) => plan.refuse(format!(
                "{} cannot be read ({why}), so this command cannot tell whether backups of your memory are in it, and it would delete it with {}. Give yourself the right to read it, and run this again",
                folder.display(),
                goes.display()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_to_move_is_the_one_with_everything_in_it() {
        let goes = Path::new("/p/downloads");
        for (backup, folder) in [
            ("mine/backups/x", "mine"),
            ("mine/backups/migrate/x", "mine"),
            ("mine/moves/1/backups/x", "mine"),
            ("mine/x", "mine"),
            ("backups/x", ""),
            ("x", ""),
        ] {
            assert_eq!(
                around(&goes.join(backup), goes),
                goes.join(folder),
                "{backup}"
            );
        }
    }
}
