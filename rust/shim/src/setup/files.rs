//! Private installer writes, preflighted before any configuration mutation.
use super::codex::SetupError;
use crate::board::state;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

const LIMIT: usize = 4 * 1024 * 1024;
pub(crate) const LOCK_NAME: &str = ".pseudolife-setup.lock";
mod removal;

/// Stable private advisory lock shared by native setup transactions. Refuse a
/// concurrent installer rather than waiting while its user may be responding.
pub(crate) struct TransactionLock(std::fs::File);
impl TransactionLock {
    pub fn acquire(config: &Path) -> Result<Self, SetupError> {
        Self::acquire_for(config, "Codex")
    }

    pub(crate) fn acquire_for(config: &Path, client: &str) -> Result<Self, SetupError> {
        let parent = config
            .parent()
            .ok_or_else(|| file_error(config, "parent"))?;
        let path = parent.join(LOCK_NAME);
        let opened = Self::open_in(parent, &path)?;
        Self::lock(&path, opened, client)
    }

    /// The lock of `folder`, waiting up to `patience` for another holder:
    /// for a short write that has nobody to ask.
    pub(crate) fn wait_for(
        folder: &Path,
        patience: std::time::Duration,
    ) -> Result<Self, SetupError> {
        let path = folder.join(LOCK_NAME);
        let opened = Self::open_in(folder, &path)?;
        let deadline = std::time::Instant::now() + patience;
        loop {
            match opened.file.try_lock() {
                Ok(()) => return Self::verified(&path, opened),
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(SetupError::detail(format!(
                        "Another Pseudolife command is changing {folder:?}; retry after it finishes."
                    )));
                }
                Err(fs::TryLockError::Error(_)) => return Err(file_error(&path, "open")),
            }
        }
    }

    fn open_in(parent: &Path, path: &Path) -> Result<state::PrivateFile, SetupError> {
        crate::credentials::reject_ancestor_redirects(path)
            .map_err(|_| file_error(path, "path"))?;
        fs::create_dir_all(parent).map_err(|_| file_error(path, "parent"))?;
        // Windows create() hardens the ACL after opening. Publish an already
        // private file so a racing installer never sees the inherited ACL.
        // POSIX create_new with mode 0600 is private and exclusive at creation.
        #[cfg(windows)]
        let created = create_private_lock(path);
        #[cfg(unix)]
        let created = state::create(path);
        created
            .or_else(|_| open_published_lock(path))
            .map_err(|cause| file_error(path, cause))
    }

    /// Discovery must not create a lock or a client directory. Reopen the
    /// publisher's lock and verify that it is still the same file.
    pub(crate) fn existing_antigravity(config: &Path) -> Result<Self, SetupError> {
        let path = config.with_file_name(LOCK_NAME);
        let opened = open_published_lock(&path).map_err(|_| {
            SetupError("Cannot verify Antigravity setup ownership. Let setup finish, then rerun the installer.")
        })?;
        Self::lock(&path, opened, "Antigravity")
    }

    fn lock(path: &Path, opened: state::PrivateFile, client: &str) -> Result<Self, SetupError> {
        opened.file.try_lock().map_err(|_| {
            SetupError::detail(format!(
                "Another {client} setup is in progress; retry after it finishes."
            ))
        })?;
        Self::verified(path, opened)
    }

    fn verified(path: &Path, opened: state::PrivateFile) -> Result<Self, SetupError> {
        if state::open(path)
            .map_err(|cause| file_error(path, cause))?
            .identity
            != opened.identity
        {
            return Err(file_error(path, "changed"));
        }
        Ok(Self(opened.file))
    }
}

/// Open the lock file another installer has already published.
///
/// On Windows the publisher's `MoveFileW` still holds its delete-access handle
/// for a moment after the lock name appears, and this open shares read and
/// write but not delete, so it is refused with a sharing violation until that
/// handle closes (#1469). Retry only that error, briefly: the POSIX link
/// publish has no such window, so its loser always opens the lock and gets
/// `try_lock`'s verdict, and this keeps Windows to the same answer. Every
/// other error, and a sharing violation that outlasts the bound, still reports
/// the lock file as unopenable.
fn open_published_lock(path: &Path) -> Result<state::PrivateFile, &'static str> {
    #[cfg(windows)]
    {
        // Not measured: the window is one handle close. The bound only caps
        // how long a persistent sharing violation (another program holding
        // the file) delays the refusal.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        retry_sharing_violation(
            || state::open_detailed_with_write(path, true),
            || std::time::Instant::now() >= deadline,
            || std::thread::sleep(std::time::Duration::from_millis(5)),
        )
        .map_err(|error| error.code())
    }
    #[cfg(unix)]
    state::open_with_write(path, true)
}

/// Windows `ERROR_SHARING_VIOLATION`.
#[cfg(any(windows, test))]
const ERROR_SHARING_VIOLATION: i32 = 32;

/// Call `open` again after `pause` while it fails with a sharing violation
/// and `expired` is false; return its first other result, or the sharing
/// violation once `expired` is true. The clock and the pause are parameters
/// so the policy is tested without real time.
#[cfg(any(windows, test))]
fn retry_sharing_violation<T>(
    mut open: impl FnMut() -> Result<T, state::OpenError>,
    mut expired: impl FnMut() -> bool,
    mut pause: impl FnMut(),
) -> Result<T, state::OpenError> {
    loop {
        match open() {
            Err(state::OpenError::Io(error))
                if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) && !expired() =>
            {
                pause();
            }
            result => return result,
        }
    }
}

#[cfg(windows)]
fn create_private_lock(path: &Path) -> Result<state::PrivateFile, &'static str> {
    let parent =
        fs::canonicalize(path.parent().ok_or("invalid_state")?).map_err(|_| "state_unavailable")?;
    let temp = parent.join(format!(
        ".pseudolife-lock-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let target = parent.join(path.file_name().ok_or("invalid_state")?);
    let result = (|| {
        // state::create finishes ACL hardening before the stable name appears.
        let opened = state::create(&temp)?;
        drop(opened);
        publish_exclusive(&temp, &target, &mut false)?;
        state::open_with_write(path, true)
    })();
    let _ = fs::remove_file(&temp);
    result
}

#[cfg(windows)]
#[allow(unsafe_code)] // One bounded Win32 call publishes an already-private file exclusively.
fn publish_exclusive(
    source: &Path,
    target: &Path,
    published: &mut bool,
) -> Result<(), &'static str> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;
    let source = removal::move_path(source).map_err(publish_error)?;
    let target = removal::move_path(target).map_err(publish_error)?;
    // SAFETY: both buffers are NUL-terminated paths that remain live for the
    // call. MoveFileW refuses an existing destination, preserving its inode.
    if unsafe { MoveFileW(source.as_ptr(), target.as_ptr()) } == 0 {
        return Err(publish_error(std::io::Error::last_os_error()));
    }
    *published = true;
    Ok(())
}

#[cfg(unix)]
fn publish_exclusive(
    source: &Path,
    target: &Path,
    published: &mut bool,
) -> Result<(), &'static str> {
    // link is exclusive at the destination even if another creator races us.
    fs::hard_link(source, target).map_err(publish_error)?;
    *published = true;
    // The temporary second link must be removed before strict state validation
    // (which requires nlink == 1). The receipt uses the staged inode identity,
    // never a target reopen during this two-link interval.
    fs::remove_file(source).map_err(|_| "publish_cleanup")
}

fn publish_error(error: std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::AlreadyExists => "reservation_changed",
        std::io::ErrorKind::PermissionDenied => "publish_denied",
        std::io::ErrorKind::NotFound => "publish_missing",
        _ => "publish_failed",
    }
}

/// A receipt for the inode we created and filled before publishing its name.
/// Native transaction locks serialize cooperating writers; the final pathname
/// check and rename are not an atomic CAS against uncooperative file editors.
struct StagedPrivate {
    path: PathBuf,
    identity: Vec<u128>,
    published: bool,
}
impl StagedPrivate {
    fn new(target: &Path, bytes: &[u8]) -> Result<Self, SetupError> {
        let parent = target
            .parent()
            .ok_or_else(|| file_error(target, "parent"))?;
        let path = parent.join(format!(
            ".pseudolife-publish-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let staged = (|| {
            let mut opened = state::create(&path).map_err(|cause| file_error(target, cause))?;
            opened
                .file
                .write_all(bytes)
                .and_then(|()| opened.file.sync_all())
                .map_err(|_| file_error(target, "write"))?;
            // This is the actual staged file's identity, captured before its
            // handle closes for Windows rename's no-delete-sharing contract.
            Ok(Self {
                path: path.clone(),
                identity: opened.identity,
                published: false,
            })
        })();
        if staged.is_err() {
            let _ = fs::remove_file(&path);
        }
        staged
    }

    fn publish(&mut self, target: &Path, expected: Option<&[u128]>) -> Result<(), SetupError> {
        if let Some(expected) = expected {
            if state::open(target)
                .map_err(|cause| file_error(target, cause))?
                .identity
                != expected
            {
                return Err(file_error(target, "changed"));
            }
            fs::rename(&self.path, target).map_err(|_| file_error(target, "write"))?;
            self.published = true;
            Ok(())
        } else {
            publish_exclusive(&self.path, target, &mut self.published)
                .map_err(|cause| file_error(target, cause))
        }
    }
}
impl Drop for StagedPrivate {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Publish a new private file without replacing a concurrent writer's file.
/// The caller checks and creates the parent, then syncs it after publication.
pub(crate) fn create_exclusive(path: &Path, bytes: &[u8]) -> Result<(), SetupError> {
    let staged = StagedPrivate::new(path, bytes)?;
    // The reader refuses multiple links. A crash between link and unlink
    // would make the published answer unreadable even on the next run.
    removal::restore_exclusive(&staged.path, path)
        .map_err(|error| file_error(path, publish_error(error)))
}

/// The longest wait for a program that keeps a file open. Not measured: the
/// client holds a token file open for one read, and the installers' own
/// writers wait as long (`cli::entries::json::retry_sharing`).
pub(crate) const IN_USE_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// Publish a whole private file or none, for a caller that holds its
/// folder's lock. Without `replace` a file already there is refused and left
/// as it is. While Windows reports either name in use (a client reading the
/// token, a scanner) the last step is tried again for a while.
pub(crate) fn publish_waiting(path: &Path, bytes: &[u8], replace: bool) -> Result<(), SetupError> {
    let staged = StagedPrivate::new(path, bytes)?;
    crate::fault::point();
    if replace {
        waiting(|| fs::rename(&staged.path, path))
    } else {
        move_waiting(&staged.path, path)
    }
    .map_err(|error| file_error(path, publish_error(error)))?;
    crate::fault::point();
    sync_parent(path)
}

/// [`move_exclusive`], tried again while Windows reports a name in use.
pub(crate) fn move_waiting(from: &Path, to: &Path) -> std::io::Result<()> {
    waiting(|| removal::restore_exclusive(from, to))
}

fn waiting(step: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let deadline = std::time::Instant::now() + IN_USE_PATIENCE;
    retry_in_use(
        step,
        in_use,
        || std::time::Instant::now() >= deadline,
        pause_in_use,
    )
}

/// The pause between two tries of a file in use.
pub(crate) fn pause_in_use() {
    // A test closes the file here, once a try has met it open.
    #[cfg(test)]
    crate::bank_store::tests::meanwhile();
    std::thread::sleep(std::time::Duration::from_millis(20));
}

/// Whether Windows refused a rename because a program holds the file:
/// `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION`.
fn in_use(error: &std::io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// Call `step` again after `pause` while it fails as `held` says and
/// `expired` is false. The clock and the pause are parameters so the policy
/// is tested without real time.
fn retry_in_use<T>(
    mut step: impl FnMut() -> std::io::Result<T>,
    held: impl Fn(&std::io::Error) -> bool,
    mut expired: impl FnMut() -> bool,
    mut pause: impl FnMut(),
) -> std::io::Result<T> {
    loop {
        match step() {
            Err(error) if held(&error) && !expired() => pause(),
            result => return result,
        }
    }
}

pub(crate) fn move_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    removal::restore_exclusive(from, to)
}

/// The filesystem or kernel lacks the operation (not a refusal of this file).
/// By number, because Rust sorts macOS's `ENOTSUP` under no kind of its own.
pub(crate) fn unsupported(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = error.raw_os_error() {
        return [libc::EINVAL, libc::ENOSYS, libc::ENOTSUP, libc::EOPNOTSUPP].contains(&code);
    }
    false
}

pub(crate) fn sync_parent(path: &Path) -> Result<(), SetupError> {
    #[cfg(unix)]
    fs::File::open(path.parent().ok_or_else(|| file_error(path, "parent"))?)
        .and_then(|file| file.sync_all())
        .map_err(|_| file_error(path, "write"))?;
    let _ = path;
    Ok(())
}
impl Drop for TransactionLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(crate) fn backup(path: &Path, bytes: &[u8]) -> Result<PathBuf, SetupError> {
    let name = path
        .file_name()
        .ok_or(SetupError("Invalid setup file path."))?;
    let mut name = name.to_os_string();
    name.push(format!(".bak-pseudolife-{}", uuid::Uuid::new_v4().simple()));
    let target = path.with_file_name(name);
    let mut opened = state::create(&target).map_err(|cause| file_error(path, cause))?;
    let result = opened
        .file
        .write_all(bytes)
        .and_then(|()| opened.file.sync_all());
    drop(opened);
    if result.is_err() {
        let _ = fs::remove_file(&target);
        return Err(file_error(path, "write"));
    }
    crate::fault::point();
    Ok(target)
}

fn file_error(path: &Path, reason: &str) -> SetupError {
    let detail = match reason {
        "invalid_state" => "is not a private regular file owned by this account",
        "path" => "has a redirected parent path",
        "changed" => "changed during setup",
        "reservation_changed" => "was created by another writer during setup",
        "publish_denied" => "could not be published because filesystem access was denied",
        "publish_missing" => "could not be published because a source or parent path is missing",
        "publish_failed" => "could not be published because the filesystem operation failed",
        "publish_cleanup" => "was published but its temporary link could not be removed",
        "parent" => "has an unavailable parent directory",
        "write" => "could not be written durably",
        "read" => "could not be read",
        "remove" => "could not be removed during rollback",
        "metadata" => "is not an accessible regular file within the size limit",
        _ => "could not be opened",
    };
    let fix = match reason {
        "reservation_changed" => "review the existing file and retry setup",
        "publish_denied" | "publish_failed" | "publish_cleanup" => {
            "check the destination directory permissions and retry setup"
        }
        "publish_missing" => "restore the destination directory and retry setup",
        _ => "repair that file and retry",
    };
    SetupError::detail(format!("Setup file {path:?} {detail}; {fix}."))
}

/// Contents are intentionally absent from Debug and all reports.
pub(crate) struct PrivateEdit {
    path: PathBuf,
    before: Option<Vec<u8>>,
    after: Vec<u8>,
    identity: Option<Vec<u128>>,
    published_identity: Option<Vec<u128>>,
    pub backup: Option<PathBuf>,
    committed: bool,
}

impl PrivateEdit {
    pub fn prepare(path: &Path, after: Vec<u8>) -> Result<Self, SetupError> {
        crate::credentials::reject_ancestor_redirects(path)
            .map_err(|_| file_error(path, "path"))?;
        let (before, identity) = match fs::symlink_metadata(path) {
            Ok(_) => {
                let identity = state::open(path)
                    .map_err(|cause| file_error(path, cause))?
                    .identity;
                let bytes = state::read(path, LIMIT).map_err(|cause| file_error(path, cause))?;
                (Some(bytes), Some(identity))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (None, None),
            Err(_) => return Err(file_error(path, "metadata")),
        };
        Ok(Self {
            path: path.to_owned(),
            before,
            after,
            identity,
            published_identity: None,
            backup: None,
            committed: false,
        })
    }

    pub fn changed(&self) -> bool {
        self.before.as_deref() != Some(self.after.as_slice())
    }
    pub fn created(&self) -> bool {
        self.committed && self.before.is_none()
    }
    pub fn committed(&self) -> bool {
        self.committed
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn still_before(&self) -> bool {
        match &self.before {
            None => fs::symlink_metadata(&self.path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            Some(before) => {
                state::read(&self.path, LIMIT).is_ok_and(|bytes| bytes == *before)
                    && state::open(&self.path)
                        .is_ok_and(|opened| Some(&opened.identity) == self.identity.as_ref())
            }
        }
    }

    /// Publish only a missing credential. A crash must never leave a second
    /// hard link that prevents the credential reader from opening it.
    pub(crate) fn commit_missing(&mut self) -> Result<(), SetupError> {
        if self.before.is_some() {
            return Err(file_error(&self.path, "changed"));
        }
        crate::credentials::reject_ancestor_redirects(&self.path)
            .map_err(|_| file_error(&self.path, "path"))?;
        let parent = self
            .path
            .parent()
            .ok_or_else(|| file_error(&self.path, "parent"))?;
        fs::create_dir_all(parent).map_err(|_| file_error(&self.path, "parent"))?;
        let mut staged = StagedPrivate::new(&self.path, &self.after)?;
        removal::restore_exclusive(&staged.path, &self.path)
            .map_err(|error| file_error(&self.path, publish_error(error)))?;
        staged.published = true;
        self.published_identity = Some(staged.identity.clone());
        self.committed = true;
        sync_parent(&self.path)
    }

    pub fn commit(&mut self) -> Result<(), SetupError> {
        if !self.changed() {
            return Ok(());
        }
        let parent = self
            .path
            .parent()
            .ok_or_else(|| file_error(&self.path, "parent"))?;
        crate::credentials::reject_ancestor_redirects(&self.path)
            .map_err(|_| file_error(&self.path, "path"))?;
        fs::create_dir_all(parent).map_err(|_| file_error(&self.path, "parent"))?;
        if let Some(before) = &self.before {
            if state::read(&self.path, LIMIT).map_err(|cause| file_error(&self.path, cause))?
                != *before
            {
                return Err(file_error(&self.path, "changed"));
            }
            self.backup = Some(backup(&self.path, before)?);
        }
        let mut staged = StagedPrivate::new(&self.path, &self.after)?;
        let result = staged.publish(&self.path, self.identity.as_deref());
        if staged.published {
            // Retain ownership even when unlinking the staging alias or the
            // directory durability check fails after successful publication.
            self.published_identity = Some(staged.identity.clone());
            self.committed = true;
        }
        result?;
        sync_parent(&self.path)
    }

    pub fn rollback(&mut self) -> Result<(), SetupError> {
        if !self.committed {
            return Ok(());
        }
        let opened = state::open(&self.path).map_err(|cause| file_error(&self.path, cause))?;
        if Some(&opened.identity) != self.published_identity.as_ref() {
            return Err(self.rollback_conflict("replaced by another writer"));
        }
        let mut bytes = Vec::new();
        (&opened.file)
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| file_error(&self.path, "read"))?;
        if bytes != self.after {
            return Err(self.rollback_conflict("changed by another writer"));
        }
        let identity = opened.identity;
        drop(opened.file);
        if let Some(bytes) = &self.before {
            let mut staged = StagedPrivate::new(&self.path, bytes)?;
            let result = removal::restore_existing(
                &staged.path,
                &self.path,
                &identity,
                &self.after,
                &mut staged.published,
                self.backup.as_deref(),
            )
            .map_err(SetupError::detail);
            if staged.published {
                // This restoration is another inode we own, not the original
                // inode from prepare. A legitimate rerun may replace it again.
                self.identity = Some(staged.identity.clone());
                self.published_identity = None;
                self.committed = false;
            }
            result?;
        } else {
            removal::remove_created(&self.path, &identity, &self.after)
                .map_err(SetupError::detail)?;
            self.published_identity = None;
            self.committed = false;
        }
        sync_parent(&self.path)
    }

    fn rollback_conflict(&self, cause: &str) -> SetupError {
        let fix = match &self.backup {
            Some(backup) => format!(
                "review the current file against backup {backup:?} before retrying recovery"
            ),
            None => {
                "review the current file and resolve the competing change before retrying recovery"
                    .into()
            }
        };
        SetupError::detail(format!(
            "Setup rollback refused file {:?}, {cause}; {fix}.",
            self.path
        ))
    }
}

pub(crate) fn read_config(path: &Path) -> Result<Option<Vec<u8>>, SetupError> {
    crate::credentials::reject_ancestor_redirects(path).map_err(|_| file_error(path, "path"))?;
    match fs::symlink_metadata(path) {
        Ok(info)
            if info.is_file() && !info.file_type().is_symlink() && info.len() <= LIMIT as u64 =>
        {
            fs::read(path)
                .map(Some)
                .map_err(|_| file_error(path, "read"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(file_error(path, "metadata")),
    }
}

#[cfg(test)]
mod lock_retry_tests {
    use super::*;
    use std::cell::Cell;

    fn io(code: i32) -> state::OpenError {
        state::OpenError::Io(std::io::Error::from_raw_os_error(code))
    }
    fn raw(result: &Result<u8, state::OpenError>) -> Option<i32> {
        match result {
            Err(state::OpenError::Io(error)) => error.raw_os_error(),
            _ => None,
        }
    }

    #[test]
    fn a_transient_sharing_violation_is_retried_until_the_open_succeeds() {
        let (opens, pauses) = (Cell::new(0), Cell::new(0));
        let result = retry_sharing_violation(
            || {
                opens.set(opens.get() + 1);
                if opens.get() <= 3 {
                    Err(io(ERROR_SHARING_VIOLATION))
                } else {
                    Ok(7u8)
                }
            },
            || false,
            || pauses.set(pauses.get() + 1),
        );
        assert_eq!(result.ok(), Some(7));
        assert_eq!((opens.get(), pauses.get()), (4, 3));
    }

    #[test]
    fn a_rename_is_tried_again_only_while_the_file_is_in_use() {
        let error = |code| Err::<(), _>(std::io::Error::from_raw_os_error(code));
        let held = |error: &std::io::Error| error.raw_os_error() == Some(32);
        let (steps, pauses) = (Cell::new(0), Cell::new(0));
        let step = |answers: &'static [i32]| {
            steps.set(0);
            pauses.set(0);
            let steps = &steps;
            move || {
                let answer = answers.get(steps.get()).copied();
                steps.set(steps.get() + 1);
                answer.map_or(Ok(()), error)
            }
        };
        let pause = || pauses.set(pauses.get() + 1);
        assert!(retry_in_use(step(&[32, 32]), held, || false, pause).is_ok());
        assert_eq!((steps.get(), pauses.get()), (3, 2));
        let other = retry_in_use(step(&[32, 2, 32]), held, || false, pause).unwrap_err();
        assert_eq!(other.raw_os_error(), Some(2));
        assert_eq!((steps.get(), pauses.get()), (2, 1));
        let late = retry_in_use(step(&[32, 32, 32]), held, || steps.get() > 1, pause).unwrap_err();
        assert_eq!(late.raw_os_error(), Some(32));
        assert_eq!((steps.get(), pauses.get()), (2, 1));
    }

    #[test]
    fn a_sharing_violation_past_the_deadline_is_returned_unchanged() {
        let (opens, checks) = (Cell::new(0), Cell::new(0));
        let result: Result<u8, _> = retry_sharing_violation(
            || {
                opens.set(opens.get() + 1);
                Err(io(ERROR_SHARING_VIOLATION))
            },
            || {
                checks.set(checks.get() + 1);
                checks.get() > 2
            },
            || {},
        );
        assert_eq!(raw(&result), Some(ERROR_SHARING_VIOLATION));
        assert_eq!(
            result.err().map(|error| error.code()),
            Some("state_unavailable")
        );
        assert_eq!(opens.get(), 3);
    }

    #[test]
    fn every_other_open_error_returns_at_once() {
        // 5 is access denied (also a directory at the lock path on Windows),
        // 2 is a missing file; InvalidState is a lock that is not private.
        for (error, code) in [
            (io(5), "state_unavailable"),
            (io(2), "state_unavailable"),
            (state::OpenError::InvalidState, "invalid_state"),
        ] {
            let (opens, checks, pauses) = (Cell::new(0), Cell::new(0), Cell::new(0));
            let mut error = Some(error);
            let result: Result<u8, _> = retry_sharing_violation(
                || {
                    opens.set(opens.get() + 1);
                    Err(error.take().expect("opened twice"))
                },
                || {
                    checks.set(checks.get() + 1);
                    false
                },
                || pauses.set(pauses.get() + 1),
            );
            assert_eq!(result.err().map(|error| error.code()), Some(code));
            assert_eq!((opens.get(), checks.get(), pauses.get()), (1, 0, 0));
        }
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    struct Home(PathBuf);
    impl Home {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("setup-file-recovery-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn file(&self) -> PathBuf {
            self.0.join("credential")
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn created_file_conflict_does_not_invent_a_backup() {
        let home = Home::new();
        let path = home.file();
        let mut edit = PrivateEdit::prepare(&path, b"fixture-value".to_vec()).unwrap();
        edit.commit().unwrap();
        state::atomic_write(&path, b"fixture-value", None).unwrap();
        let error = edit.rollback().unwrap_err().to_string();
        assert!(!error.contains("backup"));
        assert!(error.contains("review") && error.contains("retry"));
    }

    #[test]
    fn interrupted_first_publication_needs_no_cleanup_to_be_readable() {
        let home = Home::new();
        let path = home.file();
        let staged = StagedPrivate::new(&path, b"choice").unwrap();
        removal::restore_exclusive(&staged.path, &path).unwrap();
        // No Drop or other cleanup has run since the rename.
        assert!(!staged.path.exists());
        assert_eq!(state::read(&path, LIMIT).unwrap(), b"choice");
        assert!(create_exclusive(&path, b"another choice").is_err());
        assert_eq!(state::read(&path, LIMIT).unwrap(), b"choice");
    }

    #[test]
    fn first_creator_conflict_names_the_competing_writer() {
        let home = Home::new();
        let path = home.file();
        let mut staged = StagedPrivate::new(&path, b"our value").unwrap();
        state::atomic_create(&path, b"competing value").unwrap();
        let error = staged.publish(&path, None).unwrap_err().to_string();
        assert!(error.contains("another writer") && error.contains("retry"));
        assert_eq!(state::read(&path, LIMIT).unwrap(), b"competing value");
    }

    #[test]
    fn missing_staged_file_is_not_reported_as_a_competing_writer() {
        let home = Home::new();
        let path = home.file();
        let mut staged = StagedPrivate::new(&path, b"our value").unwrap();
        fs::remove_file(&staged.path).unwrap();
        let error = staged.publish(&path, None).unwrap_err().to_string();
        assert!(error.contains("could not be published"));
        assert!(!error.contains("changed during setup"));
        assert!(!path.exists());
    }
}
