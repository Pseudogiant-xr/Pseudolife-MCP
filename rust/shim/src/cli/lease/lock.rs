use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

pub fn directory() -> PathBuf {
    directory_with(|key| std::env::var_os(key))
}
/// `PSEUDOLIFE_LEASE_LOCK_DIR`, else `~/.pseudolife-mcp/locks` under the same
/// home as Python's `os_lock.lock_dir` (`Path.home()`, which honours
/// `USERPROFILE` on Windows).
fn directory_with(mut lookup: impl FnMut(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    let path = lookup("PSEUDOLIFE_LEASE_LOCK_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            crate::credentials::python_home_with(&mut lookup).join(".pseudolife-mcp/locks")
        });
    path.components().collect()
}
pub fn file_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let suffix = if safe == name {
        String::new()
    } else {
        format!("-{:x}", Sha256::digest(name.as_bytes()))[..9].to_owned()
    };
    format!("lease-{safe}{suffix}.lock")
}

// Lock exactly Python's first byte on Windows. File::try_lock takes a larger
// range; that would also exclude independent locks beyond byte zero.
#[cfg(windows)]
#[allow(unsafe_code)]
fn try_lock(file: &File) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::{ERROR_IO_PENDING, ERROR_LOCK_VIOLATION},
        Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx},
        System::IO::OVERLAPPED,
    };
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    if unsafe {
        LockFileEx(
            file.as_raw_handle() as _,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    } != 0
    {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if matches!(
        error.raw_os_error().map(|v| v as u32),
        Some(ERROR_LOCK_VIOLATION | ERROR_IO_PENDING)
    ) {
        Ok(false)
    } else {
        Err(error)
    }
}
#[cfg(windows)]
#[allow(unsafe_code)]
fn unlock(file: &File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{Storage::FileSystem::UnlockFileEx, System::IO::OVERLAPPED};
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    // Unlock exactly the byte-zero range acquired by try_lock.
    // Like Python, ignore unlock errors; closing the handle still releases it.
    let _ = unsafe { UnlockFileEx(file.as_raw_handle() as _, 0, 1, 0, &mut overlapped) };
}
#[cfg(unix)]
fn try_lock(file: &File) -> io::Result<bool> {
    match rustix::fs::flock(file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(true),
        Err(e) if e == rustix::io::Errno::WOULDBLOCK || e == rustix::io::Errno::ACCESS => Ok(false),
        Err(e) => Err(e.into()),
    }
}
#[cfg(unix)]
fn unlock(file: &File) {
    let _ = rustix::fs::flock(file, rustix::fs::FlockOperation::Unlock);
}
pub struct Lock {
    pub path: PathBuf,
    file: Option<File>,
}

pub struct AcquisitionError {
    error: io::Error,
    path: Option<PathBuf>,
    mkdir: bool,
}
impl std::fmt::Display for AcquisitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let raw = self.error.raw_os_error().unwrap_or(0);
        let text = self.error.to_string();
        let suffix = format!(" (os error {raw})");
        let message = text
            .strip_suffix(&suffix)
            .unwrap_or(&text)
            .trim_end_matches('.');
        let (label, message) = if cfg!(windows) && self.mkdir {
            (format!("WinError {raw}"), message.to_owned())
        } else if cfg!(windows) {
            match self.error.kind() {
                io::ErrorKind::PermissionDenied => ("Errno 13".into(), "Permission denied".into()),
                io::ErrorKind::NotFound => ("Errno 2".into(), "No such file or directory".into()),
                _ => (format!("WinError {raw}"), message.to_owned()),
            }
        } else {
            (format!("Errno {raw}"), message.to_owned())
        };
        write!(f, "[{label}] {message}")?;
        if let Some(path) = &self.path {
            write!(f, ": {}", super::repr(&path.to_string_lossy()))?;
        }
        Ok(())
    }
}
fn mkdir(path: &Path) -> Result<(), AcquisitionError> {
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(e)
            if e.kind() == io::ErrorKind::NotFound && path.parent().is_some_and(|p| p != path) =>
        {
            mkdir(path.parent().expect("parent"))?;
            fs::create_dir(path)
                .or_else(|e| if path.is_dir() { Ok(()) } else { Err(e) })
                .map_err(|error| AcquisitionError {
                    error,
                    path: Some(path.into()),
                    mkdir: true,
                })
        }
        Err(_) if path.is_dir() => Ok(()),
        Err(error) => Err(AcquisitionError {
            error,
            path: Some(path.into()),
            mkdir: true,
        }),
    }
}
impl Lock {
    pub fn new(path: PathBuf) -> Self {
        Self { path, file: None }
    }
    pub fn acquire(&mut self) -> Result<bool, AcquisitionError> {
        if self.file.is_some() {
            return Ok(true);
        }
        if let Some(parent) = self.path.parent() {
            mkdir(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&self.path)
            .map_err(|error| AcquisitionError {
                error,
                path: Some(self.path.clone()),
                mkdir: false,
            })?;
        if !try_lock(&file).map_err(|error| AcquisitionError {
            error,
            path: None,
            mkdir: false,
        })? {
            return Ok(false);
        }
        self.file = Some(file);
        Ok(true)
    }
    /// The open, locked file while this lock holds it. Unix only: a full
    /// update hand-off child inherits it there (`UpdateLock::
    /// inherit_by_children`); on Windows the child's job ends it with its
    /// parent instead.
    #[cfg(unix)]
    pub fn file(&self) -> Option<&File> {
        self.file.as_ref()
    }
    /// Frees the lock, also when a child still has the open file: closing
    /// this process's copy alone would leave it held on Unix.
    pub fn release(&mut self) {
        if let Some(file) = self.file.take() {
            unlock(&file);
        }
    }
    /// Closes this process's copy only, as its death would: a child that
    /// inherited the open file keeps the lock. On Windows no child has it,
    /// so this is [`Lock::release`].
    pub fn leave_to_children(&mut self) {
        #[cfg(windows)]
        self.release();
        self.file = None;
    }
}
/// An existing lock file, for a look at its lock. NFS gives an exclusive lock
/// only on a file that is open for writing; nothing is written.
fn open_to_look(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .or_else(|_| File::open(path))
}
pub fn probe(path: &Path) -> io::Result<Option<bool>> {
    let file = match open_to_look(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some(!try_lock(&file)?))
}

pub fn instance_id(directory: &Path) -> Option<String> {
    let path = directory.join("instance.id");
    for attempt in 0..2 {
        match fs::read(&path) {
            Ok(bytes) => {
                if !bytes.is_ascii() {
                    return None;
                }
                let text = std::str::from_utf8(&bytes)
                    .ok()?
                    .trim_matches(super::whitespace);
                return (text.len() == 12
                    && text
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
                .then(|| text.to_owned());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && attempt == 0 => (),
            _ => return None,
        }
        fs::create_dir_all(directory).ok()?;
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                use std::io::Write;
                let value = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
                // Python's text-mode create translates the newline on Windows.
                f.write_all(&super::super::text_bytes(&format!("{value}\n")))
                    .ok()?;
                return Some(value);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            _ => return None,
        }
    }
    None
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn unlock_releases_first_byte_while_original_handle_remains_open() {
        let path = std::env::temp_dir().join(format!("lease-unlock-{}.lock", uuid::Uuid::new_v4()));
        let mut original = Lock::new(path.clone());
        let mut contender = Lock::new(path.clone());
        assert!(matches!(original.acquire(), Ok(true)));
        assert!(matches!(contender.acquire(), Ok(false)));

        // Keep the actual owning handle open: dropping it cannot satisfy this test.
        let file = original.file.as_ref().expect("acquired handle");
        unlock(file);
        assert!(matches!(contender.acquire(), Ok(true)));
        assert!(file.metadata().is_ok());

        original.release();
        contender.release();
        fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
#[path = "lock_release_tests.rs"]
mod release_tests;

#[cfg(test)]
mod home_tests {
    use super::*;

    #[test]
    fn lock_directory_follows_the_profile_variable_python_reads() {
        let home = std::env::temp_dir().join("pseudolife-home-fixture");
        let profile = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let found = directory_with(|key| (key == profile).then(|| home.clone().into_os_string()));
        let want: PathBuf = home.join(".pseudolife-mcp/locks").components().collect();
        assert_eq!(found, want);
        let explicit = std::env::temp_dir().join("pseudolife-locks-fixture");
        let found = directory_with(|key| match key {
            "PSEUDOLIFE_LEASE_LOCK_DIR" => Some(explicit.clone().into_os_string()),
            _ => Some(home.clone().into_os_string()),
        });
        assert_eq!(found, explicit.components().collect::<PathBuf>());
    }
}

#[cfg(all(test, unix))]
mod look_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// On NFS the kernel answers only a file that is open for writing.
    #[test]
    fn a_look_at_a_lock_opens_the_file_for_writing_and_writes_nothing() {
        let path = std::env::temp_dir().join(format!("lease-look-{}.lock", uuid::Uuid::new_v4()));
        assert!(matches!(probe(&path), Ok(None)));
        assert!(!path.exists());
        fs::write(&path, "1").unwrap();
        let changed = fs::metadata(&path).unwrap().modified().unwrap();
        let mode = rustix::fs::fcntl_getfl(open_to_look(&path).unwrap()).unwrap();
        assert!(mode.contains(rustix::fs::OFlags::RDWR), "{mode:?}");
        let mut holder = Lock::new(path.clone());
        assert!(matches!(holder.acquire(), Ok(true)));
        assert!(matches!(probe(&path), Ok(Some(true))));
        // A file that only lets itself be read still answers.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(matches!(probe(&path), Ok(Some(true))));
        holder.release();
        assert!(matches!(probe(&path), Ok(Some(false))));
        assert_eq!(fs::read(&path).unwrap(), b"1");
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), changed);
        fs::remove_file(path).unwrap();
    }
}
