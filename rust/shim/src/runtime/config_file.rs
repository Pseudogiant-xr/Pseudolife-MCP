//! Preserve the actual displaced configuration, including concurrent writes.
use super::*;
use registrations::read_optional;
use std::io::Write;

pub fn write_config(path: &Path, before: &[u8], after: &[u8]) -> Result<PathBuf> {
    write_config_with(path, before, after, || {})
}

pub(super) fn write_config_with(
    path: &Path,
    before: &[u8],
    after: &[u8],
    before_replace: impl FnOnce(),
) -> Result<PathBuf> {
    write_checked(path, before, after, before_replace, false)
}

pub(crate) fn write_antigravity(
    path: &Path,
    before: &[u8],
    after: &[u8],
    copies: Copies,
) -> std::result::Result<PathBuf, Stopped> {
    write_raced_with(
        path,
        before,
        after,
        || {},
        || {},
        Raced::PutBackMarked,
        copies,
    )
}

/// [`write_config`] for a file that its app may be saving at the same moment:
/// one that was refused, or found another file than `before`, leaves no
/// folder, and one that ended halfway says which file it kept and what to do.
pub(crate) fn write_shared(
    path: &Path,
    before: &[u8],
    after: &[u8],
    copies: Copies,
) -> std::result::Result<PathBuf, Stopped> {
    write_raced_with(path, before, after, || {}, || {}, Raced::Shared, copies)
}

/// Which copies of a settings file stay after a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Copies {
    /// This write's and the two before it.
    Newest,
    /// All, and this write's never counts as one of the newest: `uninstall`
    /// takes it away itself.
    All,
}

/// A write that did not go through as asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stopped {
    /// What happened, with the folder to look into when one is left.
    pub why: String,
    pub left: Left,
}

/// What a stopped write left behind. What nothing proves is uncertain, and is
/// never concluded from the settings file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Left {
    /// Nothing moved: the file is what it was, or what the app saved.
    Untouched,
    /// Ours was in place, and the app may have read it. What the app saved is
    /// in place now.
    Theirs,
    /// Ours may be in place, and a save of the app may have been replaced:
    /// the message names what was kept.
    Uncertain,
}

impl Stopped {
    /// Reading the file again is enough to know what is in place.
    pub(crate) fn settled(&self) -> bool {
        self.left != Left::Uncertain
    }
}

/// A check before anything was touched.
impl From<String> for Stopped {
    fn from(why: String) -> Self {
        Self {
            why,
            left: Left::Untouched,
        }
    }
}
impl From<&str> for Stopped {
    fn from(why: &str) -> Self {
        why.to_owned().into()
    }
}

/// What becomes of a save by the app that came between the last comparison
/// and the replacement, which displaced it.
#[derive(Clone, Copy, PartialEq)]
enum Raced {
    /// It stays in the recovery folder, which the error names.
    Keep,
    /// The same, and the error says what to do. A write that moved nothing
    /// leaves no folder.
    Shared,
    /// It goes back into place, with a marker that stops every later run
    /// while the outcome is not certain (Antigravity).
    PutBackMarked,
}

const INTENT: &str = "antigravity.intent";

/// Never infer completion from the live JSON. The displaced save may be
/// under pending (exchange), previous (backup), or contested (restore).
pub(crate) fn check_antigravity_recovery(path: &Path) -> Result<()> {
    let parent = path.parent().ok_or("client config has no parent")?;
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_error(e)),
    };
    for item in entries {
        let item = item.map_err(io_error)?;
        if !item
            .file_name()
            .to_string_lossy()
            .starts_with(".client-native-backup-")
            || !item.file_type().map_err(io_error)?.is_dir()
        {
            continue;
        }
        check_recovery(&item.path())?;
    }
    Ok(())
}

/// [`check_antigravity_recovery`] for one recovery folder.
fn check_recovery(dir: &Path) -> Result<()> {
    if dir.join(INTENT).try_exists().map_err(io_error)?
        || (dir.join("contested").try_exists().map_err(io_error)?
            && dir.join("previous").try_exists().map_err(io_error)?)
    {
        return Err(format!(
            "Interrupted Antigravity recovery. Preserve any current mcp_config.json, compare it with observed, pending, previous and contested where present in {}, restore the intended settings, then move that backup directory outside the config folder and retry.",
            dir.display()
        ));
    }
    Ok(())
}

/// The name beside the settings that a replacement on Windows waits under
/// until it has taken theirs: one for each recovery folder.
fn staged_name(recovery: &Path) -> Option<PathBuf> {
    let run = recovery
        .file_name()?
        .to_str()?
        .strip_prefix(".client-native-backup-")?;
    Some(recovery.with_file_name(format!(".client-native-pending-{run}")))
}

/// Finish a run that was stopped, where what it left behind proves that no
/// save of the app was displaced: clear its marker, and before that give the
/// settings their name back if Windows stopped between its two renames. The
/// caller holds the setup lock, so no live run owns the marker. Everything
/// else stays for [`check_antigravity_recovery`], and for its reader.
pub(crate) fn clear_finished_antigravity(path: &Path) -> Result<()> {
    let parent = path.parent().ok_or("client config has no parent")?;
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_error(e)),
    };
    let missing = |path: &Path| {
        fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    };
    for item in entries {
        let item = item.map_err(io_error)?;
        let dir = item.path();
        if !item
            .file_name()
            .to_string_lossy()
            .starts_with(".client-native-backup-")
            || !item.file_type().map_err(io_error)?.is_dir()
            || missing(&dir.join(INTENT))
        {
            continue;
        }
        let [observed, pending, previous] =
            ["observed", "pending", "previous"].map(|name| dir.join(name));
        // What the run had read, and was about to replace.
        let Some(read) = read_optional(&observed)? else {
            continue;
        };
        let same = |path: &Path| read_optional(path).is_ok_and(|held| held.as_ref() == Some(&read));
        // Windows replaces with two renames. Stopped between them, or when
        // the second one fails, the settings have no name but `previous`,
        // and the new ones still wait, beside them or back in `pending`.
        // Only a free name is taken: what the app has written since stays.
        let waits =
            || !missing(&pending) || staged_name(&dir).is_some_and(|staged| !missing(&staged));
        let halfway = || !missing(&previous) && waits();
        if halfway() && missing(path) && missing(&dir.join("contested")) && same(&previous) {
            let _ = crate::setup::files::move_exclusive(&previous, path);
            crate::fault::point();
        }
        // The displaced file, wherever the run was stopped: beside the marker,
        // still under the staged name, or never moved at all.
        let displaced = if missing(&previous) {
            missing(&dir.join("contested")) && (same(&pending) || same(path))
        } else {
            missing(&dir.join("contested")) && same(&previous) && !halfway()
        };
        // Without the settings file the marker keeps everybody from writing
        // a new one.
        if displaced && !missing(path) {
            finish_replacement(&dir, true)?;
        }
    }
    Ok(())
}

fn start_replacement(recovery: &Path) -> Result<()> {
    use crate::setup::files::{create_exclusive, sync_parent};
    let intent = recovery.join(INTENT);
    create_exclusive(&intent, b"1")
        .and_then(|()| sync_parent(&intent))
        .and_then(|()| sync_parent(recovery))
        .map_err(|e| e.to_string())
}

fn finish_replacement(recovery: &Path, retry_cleanup: bool) -> Result<()> {
    use crate::setup::files::sync_parent;
    let intent = recovery.join(INTENT);
    // Persist both sides of the rename before clearing the refusal.
    sync_parent(recovery)
        .and_then(|()| sync_parent(&intent))
        .map_err(|e| e.to_string())?;
    // A reader can deny deletion even after a verified no-move refusal.
    // Keep both locks and retry only cleanup. Re-entering publication with
    // the marker still present would look like an interrupted replacement.
    let mut retries = if retry_cleanup { 40 } else { 0 };
    loop {
        match fs::remove_file(&intent) {
            Err(e) if retries > 0 && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                #[cfg(all(test, windows))]
                tests::release_marker_reader(&e);
                retries -= 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            result => break result.map_err(io_error)?,
        }
    }
    sync_parent(&intent).map_err(|e| e.to_string())
}

fn write_checked(
    path: &Path,
    before: &[u8],
    after: &[u8],
    before_replace: impl FnOnce(),
    restore_conflicts: bool,
) -> Result<PathBuf> {
    let raced = if restore_conflicts {
        Raced::PutBackMarked
    } else {
        Raced::Keep
    };
    write_raced(path, before, after, before_replace, raced).map_err(|stopped| stopped.why)
}

fn write_raced(
    path: &Path,
    before: &[u8],
    after: &[u8],
    before_replace: impl FnOnce(),
    raced: Raced,
) -> std::result::Result<PathBuf, Stopped> {
    write_raced_with(
        path,
        before,
        after,
        before_replace,
        || {},
        raced,
        Copies::Newest,
    )
}

/// [`write_raced`], with the moments before and after the replacement for a
/// test that saves the file in them.
fn write_raced_with(
    path: &Path,
    before: &[u8],
    after: &[u8],
    before_replace: impl FnOnce(),
    after_replace: impl FnOnce(),
    raced: Raced,
    copies: Copies,
) -> std::result::Result<PathBuf, Stopped> {
    // The folders on the way as the path names them, before resolving it: a
    // link there is followed only when no other account can change it
    // (`private_path`). Resolving first would hide such a link. The file
    // itself may be the user's link (a config kept with dotfiles): the
    // folders on the way to each place it points get the same check, as
    // written, before the last hop is resolved. (The file's own link is
    // not checked: whoever can replace it can already rewrite the config.)
    let mut hop = path.to_owned();
    for _ in 0..=crate::private_path::MAX_LINKS {
        // The refusal names the folder and its fix, for the installer's detail.
        crate::private_path::check_client_config_ancestors(&hop)
            .map_err(|refusal| refusal.to_string())?;
        let Ok(next) = fs::read_link(&hop) else {
            break;
        };
        hop = match hop.parent() {
            Some(parent) if next.is_relative() => parent.join(next),
            _ => next,
        };
    }
    let target = if path.exists() {
        fs::canonicalize(path).map_err(io_error)?
    } else {
        path.to_owned()
    };
    crate::private_path::check_client_config_ancestors(&target)
        .map_err(|refusal| refusal.to_string())?;
    let parent = target.parent().ok_or("client config has no parent")?;
    if !parent.is_dir() {
        crate::board::state::private_dir(parent).map_err(str::to_owned)?;
    }
    let meta = match fs::metadata(&target) {
        Ok(meta) => Some(meta),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(io_error(error).into()),
    };
    // Refuse only what makes this write unsafe: another account's file (its
    // replacement would cross accounts), a redirect (above) or a hard link
    // (the other name would keep the old content, and the backup's privacy
    // would reach it). Who else may write the file is not a reason: the
    // client already reads and trusts it, an account that can write it can
    // already redirect the client, and the edit keeps its owner, group and
    // mode (or ACL) or narrows them, so refusing protected nothing and
    // blocked umask-002 hosts (issue #1545). The displaced copy kept as the
    // backup is made private below.
    #[cfg(unix)]
    if let Some(meta) = &meta {
        use std::os::unix::fs::MetadataExt;
        let shown = target.display().to_string().replace('\'', "'\\''");
        let me = rustix::process::getuid().as_raw();
        if meta.uid() != me {
            // What decides the fix is whether this user can replace a file
            // in that folder: write and search on it, and in a sticky folder
            // also owning the folder (there only the owners of the folder or
            // of the file may replace it). A run as root is told to run as
            // the file's owner instead: a copy made as root would leave that
            // account's config owned by root, the very thing refused here.
            let folder = fs::metadata(parent).ok();
            let owned = folder.as_ref().is_some_and(|folder| folder.uid() == me);
            let sticky = folder
                .as_ref()
                .is_some_and(|folder| folder.mode() & 0o1000 != 0);
            let folder_writable = rustix::fs::access(
                parent,
                rustix::fs::Access::WRITE_OK | rustix::fs::Access::EXEC_OK,
            )
            .is_ok();
            let case = if me == 0 {
                ForeignOwner::RunAsRoot
            } else if folder_writable && (!sticky || owned) {
                ForeignOwner::Writable
            } else if folder_writable {
                ForeignOwner::SharedSticky
            } else if owned {
                ForeignOwner::OwnedNotWritable
            } else if inside_home(parent, home_of(me).as_deref()) {
                ForeignOwner::Foreign
            } else {
                ForeignOwner::ForeignOutsideHome
            };
            return Err(foreign_owner_refusal(
                &target.display().to_string(),
                &shown,
                &parent.display().to_string().replace('\'', "'\\''"),
                case,
                &owner_label(me),
                &owner_label(meta.uid()),
            )
            .into());
        }
        if meta.nlink() != 1 {
            return Err(format!(
                "{} has another hard link, which would keep the old content, so it was not replaced; replace the links with one file (cp '{shown}' '{shown}.copy' && mv '{shown}.copy' '{shown}'), then retry",
                target.display()
            )
            .into());
        }
    }
    #[cfg(windows)]
    let original_id = if meta.is_some() {
        use std::os::windows::fs::OpenOptionsExt;
        let opened = fs::OpenOptions::new()
            .read(true)
            .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&target)
            .map_err(io_error)?;
        Some(
            windows_config_security::validate(&opened, true).map_err(|error| {
                let shown = display_path(&target);
                format!("{shown}: {}", error.replace("<path>", &shown))
            })?,
        )
    } else {
        None
    };
    let recovery = parent.join(format!(".client-native-backup-{}", uuid::Uuid::new_v4()));
    crate::board::state::private_dir(&recovery).map_err(str::to_owned)?;
    crate::fault::point();
    let observed = recovery.join("observed");
    crate::board::state::atomic_create(&observed, before).map_err(str::to_owned)?;
    crate::fault::point();
    let pending = recovery.join("pending");
    let previous = recovery.join("previous");
    let mut opened = crate::board::state::create(&pending).map_err(str::to_owned)?;
    opened
        .file
        .write_all(after)
        .and_then(|_| opened.file.sync_all())
        .map_err(io_error)?;
    #[cfg(unix)]
    if let Some(meta) = &meta {
        keep_group_and_mode(&opened.file, &target, meta).map_err(io_error)?;
    }
    #[cfg(windows)]
    let pending_id = opened.identity;
    drop(opened.file);
    crate::fault::point();
    let look = |path: &Path| match raced {
        Raced::Shared => read_after(path),
        Raced::Keep | Raced::PutBackMarked => read_optional(path),
    };
    let mut published = false;
    let mut left = Left::Uncertain;
    let result: Result<PathBuf> = (|| {
        if read_optional(&target)?.as_deref().unwrap_or_default() != before {
            return Err(
                "client configuration changed during the edit; newer content was preserved".into(),
            );
        }
        let replacing = raced == Raced::PutBackMarked && meta.is_some();
        if replacing {
            start_replacement(&recovery)?;
            crate::fault::point();
        }
        before_replace();
        let backup = if meta.is_some() {
            if let Err(error) = replace_preserving(&target, &pending, &previous) {
                // Retry only a clean refusal: the original and staged file
                // must both be back at their original names, unchanged.
                #[cfg(windows)]
                if replacing
                    && matches!(error.raw_os_error(), Some(5 | 32 | 33))
                    && fs::symlink_metadata(&previous)
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                    && fs::File::open(&target).is_ok_and(|file| {
                        windows_config_security::validate(&file, true)
                            .is_ok_and(|id| Some(id) == original_id)
                    })
                    && crate::board::state::open(&pending)
                        .is_ok_and(|file| file.identity == pending_id)
                    && read_optional(&target)?.as_deref() == Some(before)
                    && read_optional(&pending)?.as_deref() == Some(after)
                {
                    finish_replacement(&recovery, true)?;
                }
                return Err(io_error(error));
            }
            published = true;
            crate::fault::point();
            after_replace();
            if look(&previous)?.as_deref() != Some(before) {
                if raced == Raced::Shared {
                    return Err("the app saved its settings at the same moment, and this change replaced that save".into());
                }
                if replacing {
                    restore_displaced(&target, &previous, after)?;
                    if !previous.try_exists().map_err(io_error)? {
                        finish_replacement(&recovery, false)?;
                    }
                    return Err("Antigravity saved changes during replacement. Review the current configuration and retry.".into());
                }
                return Err("client configuration changed during replacement; the actual displaced file was preserved; review the recovery copy before retrying".into());
            }
            // The displaced file kept the original's mode or ACL, which may
            // let other accounts write it; the backup is this user's alone.
            // Best effort: a backup left as it was is kept, never pruned.
            make_backup_private(&previous);
            previous.clone()
        } else if raced == Raced::PutBackMarked {
            crate::setup::files::move_exclusive(&pending, &target).map_err(io_error)?;
            observed.clone()
        } else if raced == Raced::Shared {
            create_shared(&pending, &target).map_err(io_error)?;
            published = true;
            after_replace();
            observed.clone()
        } else {
            // Atomic create-if-absent: a concurrent new file is never replaced.
            fs::hard_link(&pending, &target).map_err(io_error)?;
            observed.clone()
        };
        let live = look(&target)?;
        if live.as_deref() != Some(after) {
            if raced == Raced::Shared {
                if live.is_none() {
                    return Err("the settings file was removed right after the change".into());
                }
                left = Left::Theirs;
            }
            return Err(
                "client configuration changed after the edit; newer content was preserved".into(),
            );
        }
        if replacing {
            finish_replacement(&recovery, false)?;
            crate::fault::point();
        }
        Ok(backup)
    })();
    if let Ok(backup) = &result {
        // Retain the returned backup, including the actual displaced file.
        // Failed or conflicted publications keep every recovery artifact.
        for redundant in [&observed, &pending] {
            if redundant != backup {
                let _ = fs::remove_file(redundant);
            }
        }
        if copies == Copies::Newest {
            complete_backup(&target, backup);
        }
    }
    let why = match result {
        Ok(backup) => return Ok(backup),
        Err(why) => why,
    };
    if !published && untouched(&recovery, after) {
        left = Left::Untouched;
    }
    match raced {
        // They keep every recovery artifact, for the person who looks.
        Raced::Keep => {}
        Raced::PutBackMarked => {
            left = match check_recovery(&recovery) {
                Ok(()) if left == Left::Uncertain => Left::Theirs,
                Ok(()) => left,
                Err(_) => Left::Uncertain,
            };
        }
        Raced::Shared if left == Left::Uncertain && meta.is_some() => {
            // Where the exchange left it, or halfway there, or the copy of
            // what was read before.
            let halfway =
                || read_after(&pending).is_ok_and(|held| held.is_some_and(|held| held != after));
            let kept = if fs::symlink_metadata(&previous).is_ok() {
                &previous
            } else if halfway() {
                &pending
            } else {
                &observed
            };
            let why = format!(
                "{why}. The settings from before the change are kept as {}. If the app shows the right settings after a restart, nothing else is needed; if something is missing, it is in that file",
                display_path(kept)
            );
            return Err(Stopped { why, left });
        }
        Raced::Shared if left != Left::Uncertain => {
            for redundant in [&observed, &pending] {
                let _ = fs::remove_file(redundant);
            }
            // What was displaced is a backup like any other.
            if fs::remove_dir(&recovery).is_ok() {
                return Err(Stopped { why, left });
            }
            if copies == Copies::Newest {
                complete_backup(&target, &previous);
            }
        }
        Raced::Shared => {}
    }
    Err(Stopped {
        why: format!("{why}; recovery files: {}", recovery.display()),
        left,
    })
}

/// Give the staged file its name where nothing has it. One exclusive rename
/// leaves nothing half done; only a file system that has none (some network
/// ones) gets a second name first, as an ordinary client's write does.
fn create_shared(pending: &Path, target: &Path) -> io::Result<()> {
    match crate::setup::files::move_exclusive(pending, target) {
        Err(error) if cfg!(unix) && crate::setup::files::unsupported(&error) => {
            fs::hard_link(pending, target)
        }
        done => done,
    }
}

/// Whether Windows refused because another process holds the file:
/// `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION`.
pub(crate) fn held_open(error: &str) -> bool {
    cfg!(windows)
        && ["(os error 5)", "(os error 32)", "(os error 33)"]
            .iter()
            .any(|code| error.contains(code))
}

/// What `path` holds after the exchange, when [`read_optional`]'s "nothing was
/// changed" would be false. While Windows reports the file in use it is read
/// again for up to two seconds, as long as the installers' own writes wait
/// (`cli::entries::json::retry_sharing`).
fn read_after(path: &Path) -> Result<Option<Vec<u8>>> {
    let mut attempts = 0;
    loop {
        match fs::read(path) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) if attempts < 40 && held_open(&error.to_string()) => {
                #[cfg(all(test, windows))]
                tests::release_marker_reader(&error);
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(error) => {
                return Err(format!(
                    "{} could not be read after the change ({error})",
                    display_path(path)
                ));
            }
        }
    }
}

/// Whether a refused write moved nothing: the staged file still waits at its
/// own name, and nothing was displaced.
fn untouched(recovery: &Path, after: &[u8]) -> bool {
    read_after(&recovery.join("pending")).is_ok_and(|held| held.as_deref() == Some(after))
        && fs::symlink_metadata(recovery.join("previous"))
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// A save raced the final comparison. Inspect the file we actually moved,
/// never replace a later save, and retain both versions on any failure.
fn restore_displaced(target: &Path, previous: &Path, after: &[u8]) -> Result<()> {
    use crate::setup::files::{move_exclusive, read_config, sync_parent};
    let held = previous.with_file_name("contested");
    move_exclusive(target, &held).map_err(io_error)?;
    let source = if read_config(&held).is_ok_and(|bytes| bytes.as_deref() == Some(after)) {
        previous
    } else {
        &held
    };
    move_exclusive(source, target).map_err(|_| {
        "Concurrent save during recovery. Review the active file and retained versions before retrying.".to_owned()
    })?;
    sync_parent(target).map_err(|e| e.to_string())
}

/// Why this user cannot simply replace a client config another account owns.
#[cfg(any(unix, test))]
#[derive(Clone, Copy, Debug, PartialEq)]
enum ForeignOwner {
    /// This run is as root, on another account's file.
    RunAsRoot,
    /// This user can replace a file in the folder: no privilege is needed.
    Writable,
    /// This user owns the folder but cannot write it: it can make it writable.
    OwnedNotWritable,
    /// A sticky folder another account owns (such as `/tmp`): this user may
    /// write there but replace only its own files.
    SharedSticky,
    /// Another account owns the folder, inside this user's home (as one a
    /// `sudo` run created is), and this user cannot write it.
    Foreign,
    /// Another account owns the folder, outside this user's home (a system
    /// or shared folder), and this user cannot write it: no ownership change
    /// is offered, since taking over that folder hands over all of it.
    ForeignOutsideHome,
}

/// Whether `folder` lies in `home`, both resolved, and `home` is a real home
/// rather than `/` (which would hold every folder on the machine). Only
/// there is giving this user the folder the narrow fix.
#[cfg(any(unix, test))]
fn inside_home(folder: &Path, home: Option<&Path>) -> bool {
    let Some(home) = home else {
        return false;
    };
    let resolve = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let (folder, home) = (resolve(folder), resolve(home));
    home.parent().is_some() && folder.starts_with(&home)
}

/// The refusal for a client config another account owns (often one a `sudo`
/// run created), naming the narrowest fix.
/// - Where this user can replace a file in the folder, a copy it owns
///   replaces the file with no privilege at all (`mv -f`, because a plain
///   `mv` asks before replacing a file it cannot write); a folder it owns but
///   cannot write it can make writable first.
/// - Only root can change who owns a file: in a shared sticky folder only the
///   file's owner changes, and in a folder inside this user's home the
///   folder's too (the write creates its recovery files there). That command
///   is for an administrator to run, so it names this account (`me`) rather
///   than `$USER`, which would expand to the administrator.
/// - A folder outside this user's home that it cannot write gets no
///   ownership command: taking over a system folder such as `/etc` would
///   hand this user every other file in it.
/// - A run as root is told to run again as the file's owner (`owner`).
///
/// `quoted` and `folder_quoted` are already escaped for single quotes.
#[cfg(any(unix, test))]
fn foreign_owner_refusal(
    shown: &str,
    quoted: &str,
    folder_quoted: &str,
    case: ForeignOwner,
    me: &str,
    owner: &str,
) -> String {
    // mktemp creates the copy's name exclusively, so no existing file or
    // link there is overwritten or followed.
    let replace = format!(
        "copy=$(mktemp '{quoted}.XXXXXX') && cp '{quoted}' \"$copy\" && mv -f \"$copy\" '{quoted}'"
    );
    let me_quoted = me.replace('\'', "'\\''");
    match case {
        ForeignOwner::RunAsRoot => format!(
            "{shown} is owned by {owner}, and this run is as root, so it was not replaced: a copy written as root would leave {owner}'s config owned by root; run this again as {owner}, without sudo"
        ),
        ForeignOwner::Writable => format!(
            "{shown} is owned by another account ({owner}), so it was not replaced; this user can write its folder, so replace it with a copy this user owns (no root needed): {replace}"
        ),
        ForeignOwner::OwnedNotWritable => format!(
            "{shown} is owned by another account ({owner}), so it was not replaced; this user owns its folder but cannot write it, so make the folder writable and replace the file with a copy this user owns (no root needed): chmod u+wx '{folder_quoted}' && {replace}"
        ),
        ForeignOwner::SharedSticky => format!(
            "{shown} is owned by another account ({owner}), in a shared folder where only a file's owner may replace it, so it was not replaced; only root can change who owns a file, so ask whoever administers this machine to give it to {me}: sudo chown '{me_quoted}' '{quoted}'"
        ),
        ForeignOwner::Foreign => format!(
            "{shown} is owned by another account ({owner}), in a folder inside {me}'s home that another account owns and {me} cannot write, so it was not replaced; only root can change who owns them, so ask whoever administers this machine to give both to {me}: sudo chown '{me_quoted}' '{folder_quoted}' '{quoted}'"
        ),
        ForeignOwner::ForeignOutsideHome => format!(
            "{shown} is owned by another account ({owner}), in a folder outside {me}'s home that another account owns and {me} cannot write, so it was not replaced; no ownership change is suggested, because taking over that folder would give {me} every other file in it: keep this client's config in a folder {me} owns, or have {owner} make the change"
        ),
    }
}

/// How the owner `id` is named in a message: its passwd name, or the
/// number when it has none.
#[cfg(unix)]
fn owner_label(id: u32) -> String {
    user_record(id, |record| record.pw_name).unwrap_or_else(|| id.to_string())
}

/// The home folder of `id` from its passwd entry (never `$HOME`, which a
/// `sudo` run may have kept as another account's).
#[cfg(unix)]
fn home_of(id: u32) -> Option<PathBuf> {
    user_record(id, |record| record.pw_dir).map(PathBuf::from)
}

/// One text field of the passwd entry for `id`, when it has one.
#[cfg(unix)]
#[allow(unsafe_code)]
fn user_record(id: u32, field: fn(&libc::passwd) -> *mut libc::c_char) -> Option<String> {
    use std::ffi::CStr;
    let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut scratch = [0; 4096];
    let mut result = std::ptr::null_mut();
    // SAFETY: getpwuid_r fills `record` and points its strings into
    // `scratch`; both outlive every read below.
    let found = unsafe {
        libc::getpwuid_r(
            id,
            record.as_mut_ptr(),
            scratch.as_mut_ptr(),
            scratch.len(),
            &mut result,
        ) == 0
            && !result.is_null()
    };
    if !found {
        return None;
    }
    // SAFETY: a successful lookup initialized `record`.
    let text = field(unsafe { record.assume_init_ref() });
    if text.is_null() {
        return None;
    }
    // SAFETY: a non-null field of a found entry is a NUL-terminated string
    // inside `scratch`.
    let text = unsafe { CStr::from_ptr(text) };
    text.to_str()
        .ok()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The replacement keeps the original's group as well as its mode: a mode
/// copied onto another group (the new file's default) would widen who may
/// write it. When the group cannot be kept, or a POSIX ACL widened the group
/// bits, group write is dropped, so the edit only ever narrows access.
#[cfg(unix)]
fn keep_group_and_mode(file: &fs::File, target: &Path, meta: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut mode = meta.mode() & 0o7777;
    let kept = rustix::fs::fchown(file, None, Some(rustix::fs::Gid::from_raw(meta.gid()))).is_ok();
    if !kept || has_access_acl(target) {
        mode &= !0o020;
    }
    file.set_permissions(fs::Permissions::from_mode(mode))
}
/// Whether the file carries a POSIX access ACL (Linux), whose mask the
/// group bits show; macOS ACLs are not copied either, and are not detected.
#[cfg(unix)]
fn has_access_acl(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        // A zero-length read returns the attribute's size without its value.
        let mut empty: [u8; 0] = [];
        rustix::fs::getxattr(path, "system.posix_acl_access", &mut empty[..]).is_ok_and(|n| n > 0)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

/// A path as a user types it: Windows canonical paths drop the verbatim
/// prefix (`\\?\`), which `takeown` and most tools do not accept.
pub(crate) fn display_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

fn make_backup_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        // A link made after the target's check must not lose access through
        // the backup: only a sole name is narrowed (Codex review).
        if fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.nlink() == 1) {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, WRITE_DAC, WRITE_OWNER,
        };
        // make_private sets the owner as well as the DACL.
        if let Ok(file) = fs::OpenOptions::new()
            .access_mode(FILE_GENERIC_READ | WRITE_DAC | WRITE_OWNER)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
        {
            let _ = crate::credentials::windows_security::make_private(&file);
        }
    }
}

#[derive(PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletedBackup {
    format: u8,
    target: PathBuf,
    backup: String,
    backup_sha256: String,
    completed_at: String,
}

const COMPLETION: &str = "complete.json";

fn complete_backup(target: &Path, backup: &Path) {
    let Some(directory) = backup.parent() else {
        return;
    };
    let Ok(target) = fs::canonicalize(target) else {
        return;
    };
    let Some(digest) = backup_digest(backup) else {
        return;
    };
    let Some(name) = backup.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let completion = CompletedBackup {
        format: 1,
        target: target.clone(),
        backup: name.into(),
        backup_sha256: digest,
        completed_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
    };
    let Ok(bytes) = serde_json::to_vec(&completion) else {
        return;
    };
    if crate::board::state::atomic_create(&directory.join(COMPLETION), &bytes).is_ok() {
        prune_completed_backups(&target, directory.parent().unwrap_or(directory));
    }
}

fn backup_digest(path: &Path) -> Option<String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::getuid().as_raw()
            || meta.mode() & 0o022 != 0
            || meta.nlink() != 1
        {
            return None;
        }
    }
    #[cfg(windows)]
    windows_config_security::validate(&file, false).ok()?;
    let mut bytes = Vec::new();
    file.take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 16 * 1024 * 1024 {
        return None;
    }
    Some(
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

fn completed_backup(directory: &Path, target: &Path) -> Option<CompletedBackup> {
    crate::credentials::reject_ancestor_redirects(&directory.join(COMPLETION)).ok()?;
    let meta = fs::symlink_metadata(directory).ok()?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != rustix::process::getuid().as_raw() || meta.mode() & 0o077 != 0 {
            return None;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            READ_CONTROL,
        };
        let opened = fs::OpenOptions::new()
            .read(true)
            .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(directory)
            .ok()?;
        crate::credentials::windows_security::validate(&opened).ok()?;
    }
    let bytes = crate::board::state::read(&directory.join(COMPLETION), 256 * 1024).ok()?;
    let completion: CompletedBackup = serde_json::from_slice(&bytes).ok()?;
    if completion.format != 1
        || completion.target != target
        || !matches!(completion.backup.as_str(), "previous" | "observed")
    {
        return None;
    }
    let timestamp = chrono::DateTime::parse_from_rfc3339(&completion.completed_at).ok()?;
    if timestamp
        .with_timezone(&chrono::Utc)
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
        != completion.completed_at
    {
        return None;
    }
    let entries: Vec<_> = fs::read_dir(directory)
        .ok()?
        .take(3)
        .collect::<io::Result<_>>()
        .ok()?;
    if entries.len() != 2
        || entries.iter().any(|entry| {
            !entry.file_type().is_ok_and(|kind| kind.is_file())
                || (entry.file_name() != COMPLETION
                    && entry.file_name() != completion.backup.as_str())
        })
        || backup_digest(&directory.join(&completion.backup))? != completion.backup_sha256
    {
        return None;
    }
    Some(completion)
}

fn prune_completed_backups(target: &Path, parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let mut completed = Vec::new();
    // Bound incidental cleanup work even in a directory full of unrelated files.
    for (index, entry) in entries.enumerate() {
        if index >= 4096 {
            return;
        }
        let Ok(entry) = entry else { return };
        let name = entry.file_name();
        let Some(suffix) = name
            .to_str()
            .and_then(|name| name.strip_prefix(".client-native-backup-"))
        else {
            continue;
        };
        if !uuid::Uuid::parse_str(suffix).is_ok_and(|id| id.to_string() == suffix) {
            continue;
        }
        if let Some(completion) = completed_backup(&entry.path(), target) {
            completed.push((completion, entry.path()));
        }
    }
    completed.sort_by(|(left, left_path), (right, right_path)| {
        left.completed_at
            .cmp(&right.completed_at)
            .then_with(|| left_path.cmp(right_path))
    });
    let remove = completed.len().saturating_sub(3);
    for (observed, directory) in completed.into_iter().take(remove) {
        // Recheck the exact completion and backup before deleting only known
        // files. Extra, modified or unreadable recovery evidence is retained.
        let Some(completion) = completed_backup(&directory, target) else {
            continue;
        };
        if completion != observed {
            continue;
        }
        let removing = parent.join(format!(".client-native-pruning-{}", uuid::Uuid::new_v4()));
        if fs::rename(&directory, &removing).is_err() {
            continue;
        }
        // Quarantine first so a replaced source directory cannot redirect
        // deletion elsewhere. An unexpected or unreadable quarantine survives.
        if completed_backup(&removing, target).as_ref() != Some(&observed) {
            continue;
        }
        if fs::remove_file(removing.join(&completion.backup)).is_ok()
            && fs::remove_file(removing.join(COMPLETION)).is_ok()
        {
            let _ = fs::remove_dir(removing);
        }
    }
}

// Client applications normally inherit user, SYSTEM and Administrators ACEs;
// credential files have a stricter, separate owner-only contract.
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_config_security {
    use super::*;
    use std::{ffi::c_void, mem, os::windows::io::AsRawHandle, ptr};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GENERIC_ALL, GENERIC_WRITE, HANDLE, LocalFree},
        Security::{
            self,
            Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA,
            GetFileInformationByHandle, WRITE_DAC, WRITE_OWNER,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    struct Descriptor(*mut c_void);
    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: GetSecurityInfo allocated this descriptor with LocalAlloc.
            unsafe { LocalFree(self.0) };
        }
    }
    struct Token(HANDLE);
    impl Drop for Token {
        fn drop(&mut self) {
            // SAFETY: this guard owns the OpenProcessToken handle.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn token_information(
        token: HANDLE,
        class: Security::TOKEN_INFORMATION_CLASS,
        minimum: usize,
    ) -> Option<Vec<usize>> {
        // SAFETY: the borrowed token remains live; both output buffers are
        // initialized, and the final usize-aligned allocation is size-bounded.
        unsafe {
            let mut needed = 0;
            Security::GetTokenInformation(token, class, ptr::null_mut(), 0, &mut needed);
            if needed < minimum as u32 || needed > 65536 {
                return None;
            }
            let mut buffer = vec![0usize; (needed as usize).div_ceil(mem::size_of::<usize>())];
            (Security::GetTokenInformation(
                token,
                class,
                buffer.as_mut_ptr().cast(),
                needed,
                &mut needed,
            ) != 0)
                .then_some(buffer)
        }
    }

    /// A regular file without links or redirects, owned by this user (or by
    /// the token's default owner). `others_may_write` accepts an ACL that
    /// lets other accounts write it: true for a client's own configuration,
    /// which the client already trusts as it is; false for this tool's own
    /// backups, which must be private.
    pub(super) fn validate(file: &fs::File, others_may_write: bool) -> Result<(u32, u32, u32)> {
        let invalid = if others_may_write {
            "its owner and permissions could not be read, so it was not replaced; check that this account can read its security settings (icacls \"<path>\"), then retry"
        } else {
            "client configuration must be owned by this user and not writable by other users"
        };
        // An elevated client makes Administrators the owner of what it
        // writes. Taking such a file back needs no elevation where this
        // account has full control of it, as in its own profile (Windows dev
        // VM, 16 November 2026, UAC-style filtered token: takeown exited 0).
        let not_owner = "it is owned by another account, so it was not replaced; a file an elevated PowerShell wrote is owned by Administrators, and this account can take it back from a normal PowerShell, with no elevation, when it has full control of the file (as it does in its own profile): takeown /f \"<path>\"";
        // SAFETY: the borrowed file handle and aligned token buffer remain live
        // throughout inspection. Descriptor owns every ACL/ACE/SID pointer.
        // ACE and SID bounds are checked before their contents are inspected.
        unsafe {
            let handle = file.as_raw_handle() as HANDLE;
            let mut info: BY_HANDLE_FILE_INFORMATION = mem::zeroed();
            if GetFileInformationByHandle(handle, &mut info) == 0
                || info.nNumberOfLinks != 1
                || info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                    != 0
            {
                return Err(
                    "client configuration must be a regular file without redirects or hard links"
                        .into(),
                );
            }
            let mut owner = ptr::null_mut();
            let mut dacl = ptr::null_mut();
            let mut descriptor = ptr::null_mut();
            let status = GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                Security::OWNER_SECURITY_INFORMATION | Security::DACL_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            );
            let _descriptor = Descriptor(descriptor);
            if status != 0
                || descriptor.is_null()
                || owner.is_null()
                || (dacl.is_null() && !others_may_write)
                || Security::IsValidSid(owner) == 0
                || (!dacl.is_null() && Security::IsValidAcl(dacl) == 0)
            {
                return Err(invalid.into());
            }
            let mut token = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), Security::TOKEN_QUERY, &mut token) == 0 {
                return Err(invalid.into());
            }
            let _token = Token(token);
            let user = token_information(
                token,
                Security::TokenUser,
                mem::size_of::<Security::TOKEN_USER>(),
            )
            .ok_or(invalid)?;
            let default = token_information(
                token,
                Security::TokenOwner,
                mem::size_of::<Security::TOKEN_OWNER>(),
            )
            .ok_or(invalid)?;
            let current = (*user.as_ptr().cast::<Security::TOKEN_USER>()).User.Sid;
            let default_owner = (*default.as_ptr().cast::<Security::TOKEN_OWNER>()).Owner;
            // Elevated clients can create files owned by their token's default
            // owner group. Membership alone never authorizes another owner.
            if current.is_null()
                || Security::IsValidSid(current) == 0
                || default_owner.is_null()
                || Security::IsValidSid(default_owner) == 0
                || (Security::EqualSid(owner, current) == 0
                    && Security::EqualSid(owner, default_owner) == 0)
            {
                return Err(if others_may_write { not_owner } else { invalid }.into());
            }
            let identity = (
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
            );
            if others_may_write {
                // Who else may write it is not a reason to refuse (see
                // write_config_with); nothing below applies.
                return Ok(identity);
            }
            let acl_start = dacl as usize;
            let acl_end = acl_start + (*dacl).AclSize as usize;
            let mutable = FILE_WRITE_DATA
                | FILE_APPEND_DATA
                | FILE_WRITE_EA
                | FILE_WRITE_ATTRIBUTES
                | DELETE
                | WRITE_DAC
                | WRITE_OWNER
                | GENERIC_WRITE
                | GENERIC_ALL;
            for index in 0..(*dacl).AceCount as u32 {
                let mut ace = ptr::null_mut();
                if Security::GetAce(dacl, index, &mut ace) == 0 || ace.is_null() {
                    return Err(invalid.into());
                }
                let start = ace as usize;
                if start < acl_start + mem::size_of::<Security::ACL>()
                    || start + mem::size_of::<Security::ACE_HEADER>() > acl_end
                {
                    return Err(invalid.into());
                }
                let header = &*ace.cast::<Security::ACE_HEADER>();
                if header.AceSize < mem::size_of::<Security::ACE_HEADER>() as u16
                    || start + header.AceSize as usize > acl_end
                {
                    return Err(invalid.into());
                }
                // Deny ACEs cannot grant write access; inherit-only ACEs do not
                // apply to this file. Unknown effective ACE types fail closed.
                if header.AceType == 1
                    || u32::from(header.AceFlags) & Security::INHERIT_ONLY_ACE != 0
                {
                    continue;
                }
                if header.AceType != 0 || header.AceSize < 16 {
                    return Err(invalid.into());
                }
                let allowed = &*ace.cast::<Security::ACCESS_ALLOWED_ACE>();
                let sid = ace.cast::<u8>().add(8).cast::<c_void>();
                let sid_size = 8 + (*ace.cast::<u8>().add(9) as usize) * 4;
                if 8 + sid_size > header.AceSize as usize || Security::IsValidSid(sid) == 0 {
                    return Err(invalid.into());
                }
                if !others_may_write
                    && allowed.Mask & mutable != 0
                    && Security::EqualSid(owner, sid) == 0
                    && Security::EqualSid(current, sid) == 0
                    && Security::IsWellKnownSid(sid, Security::WinCreatorOwnerRightsSid) == 0
                    && Security::IsWellKnownSid(sid, Security::WinLocalSystemSid) == 0
                    && Security::IsWellKnownSid(sid, Security::WinBuiltinAdministratorsSid) == 0
                {
                    return Err(invalid.into());
                }
            }
            Ok(identity)
        }
    }
}

#[cfg(test)]
#[path = "config_file_tests.rs"]
mod tests;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn replace_preserving(target: &Path, pending: &Path, previous: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        pending,
        rustix::fs::CWD,
        target,
        rustix::fs::RenameFlags::EXCHANGE,
    )?;
    crate::fault::point();
    // If this rename fails, the displaced file remains in the private pending
    // path. Never delete it or roll back over a newer writer's target.
    fs::rename(pending, previous)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn replace_preserving(target: &Path, pending: &Path, previous: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let units: Vec<_> = path.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains NUL",
            ));
        }
        Ok(units.into_iter().chain([0]).collect())
    };
    let target_w = wide(target)?;
    let previous_w = wide(previous)?;
    // ReplaceFileW resolves inherited target ACEs against the replacement's
    // parent. Replacing directly from the private recovery directory can
    // produce an empty DACL for an ordinary, non-elevated client. A private
    // move beside the target keeps the correct inheritance context. Move the
    // sole pending name before publication: an AV deletion refusal must not
    // leave a changed, hard-linked target that subsequent retries reject.
    let staged = pending
        .parent()
        .and_then(staged_name)
        .ok_or_else(|| io::Error::other("no name to stage the configuration under"))?;
    let staged_w = wide(&staged)?;
    let pending_w = wide(pending)?;
    let move_absent = |from: &[u16], to: &[u16]| -> io::Result<()> {
        // Flags zero prohibit replacing an existing destination and copying
        // across volumes. All names and buffers remain live during the call.
        if unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(from.as_ptr(), to.as_ptr(), 0)
        } == 0
        {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    move_absent(&pending_w, &staged_w)?;
    crate::fault::point();
    // ReplaceFileW retains the actual displaced file and its attributes. All
    // buffers live for the call; no ACL-merge errors are ignored.
    let replaced = unsafe {
        windows_sys::Win32::Storage::FileSystem::ReplaceFileW(
            target_w.as_ptr(),
            staged_w.as_ptr(),
            previous_w.as_ptr(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if replaced != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 can leave the original at the backup
    // path. Restore only into an absent target; never overwrite another writer.
    if error.raw_os_error() == Some(1177) {
        let _ = move_absent(&previous_w, &target_w);
    }
    if let Err(cleanup) = move_absent(&staged_w, &pending_w)
        && cleanup.kind() != io::ErrorKind::NotFound
    {
        return Err(io::Error::new(
            error.kind(),
            format!(
                "{error}; replacement staging file retained at {}",
                staged.display()
            ),
        ));
    }
    Err(error)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn replace_preserving(_: &Path, _: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic configuration exchange is unavailable",
    ))
}
