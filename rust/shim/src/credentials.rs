//! Bounded, coherent bearer snapshots. Diagnostics never include credential bytes.
#[cfg(unix)]
pub(crate) mod unix_accounts;

use sha2::{Digest, Sha256};
#[cfg(not(windows))]
use std::fs;
use std::{
    fmt,
    fs::{File, Metadata, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

pub const MAX_TOKEN_BYTES: usize = 4096;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CredentialError(pub &'static str);
impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for CredentialError {}

#[derive(Clone, PartialEq, Eq)]
pub struct Generation(GenerationMarker);
#[derive(Clone, PartialEq, Eq)]
enum GenerationMarker {
    Static(u64),
    File {
        identity: Vec<u128>,
        digest: [u8; 32],
    },
}
impl fmt::Debug for Generation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<credential generation>")
    }
}
/// A coherent snapshot exposes no mutable bearer or generation fields.
/// ```compile_fail
/// use pseudolife_stdio::credentials::CredentialProvider;
/// let mut snapshot = CredentialProvider::new(None, None).unwrap().snapshot().unwrap();
/// snapshot.token = None;
/// ```
#[derive(Clone)]
pub struct CredentialSnapshot {
    token: Option<String>,
    generation: Generation,
}
impl CredentialSnapshot {
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }
    pub fn generation(&self) -> &Generation {
        &self.generation
    }
}
impl fmt::Debug for CredentialSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialSnapshot")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}
struct Source {
    token: Option<String>,
    path: Option<PathBuf>,
    /// The address a file's token is sent to; `None` for a credential that
    /// is only read.
    address: Option<String>,
    generation: Generation,
    lock: Mutex<()>,
}
#[derive(Clone)]
pub struct CredentialProvider(Arc<Source>);
impl fmt::Debug for CredentialProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialProvider")
            .field(
                "source",
                &if self.path().is_some() {
                    "file"
                } else {
                    "static"
                },
            )
            .finish()
    }
}
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
impl CredentialProvider {
    /// A credential that is read and never sent: a token file is not
    /// compared with any address. Whoever sends one names the address, with
    /// [`Self::for_address`], [`Self::from_lookup`] or
    /// [`Self::from_environment`].
    pub fn new(token: Option<String>, path: Option<PathBuf>) -> Result<Self, CredentialError> {
        Self::source(None, token, path)
    }
    /// The credential for requests to `url`. A token file that is stored for
    /// another address gives no snapshot (`bank_store::check`).
    pub fn for_address(
        url: &str,
        token: Option<String>,
        path: Option<PathBuf>,
    ) -> Result<Self, CredentialError> {
        Self::source(Some(url.to_owned()), token, path)
    }
    fn source(
        address: Option<String>,
        token: Option<String>,
        path: Option<PathBuf>,
    ) -> Result<Self, CredentialError> {
        if token.is_some() && path.is_some() {
            return Err(CredentialError("configure exactly one credential source"));
        }
        if let Some(token) = &token {
            decode_token(token.as_bytes())?;
        }
        let path = path
            .map(|p| {
                if p.as_os_str().is_empty() {
                    return Err(CredentialError("configured credential file path is empty"));
                }
                absolute_expanded(&p)
                    .map_err(|_| CredentialError("configured credential file is unavailable"))
            })
            .transpose()?;
        Ok(Self(Arc::new(Source {
            token,
            path,
            address,
            generation: Generation(GenerationMarker::Static(
                NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            )),
            lock: Mutex::new(()),
        })))
    }
    /// The configured credential for requests to `url`.
    pub fn from_environment(url: &str) -> Result<Self, CredentialError> {
        Self::from_lookup(url, |key| std::env::var_os(key))
    }
    pub fn from_lookup(
        url: &str,
        mut lookup: impl FnMut(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self, CredentialError> {
        if let Some(path) = lookup("PSEUDOLIFE_MCP_TOKEN_FILE") {
            return Self::for_address(url, None, Some(path.into()));
        }
        let token = lookup("PSEUDOLIFE_MCP_TOKEN")
            .map(|v| {
                v.into_string().map_err(|_| {
                    CredentialError("credential file contains an invalid bearer token")
                })
            })
            .transpose()?
            .filter(|v| !v.is_empty());
        Self::for_address(url, token, None)
    }
    pub fn path(&self) -> Option<&Path> {
        self.0.path.as_deref()
    }
    /// Why the configured file's token may not go to this credential's
    /// address, for a message; `None` when it may.
    pub fn address_refusal(&self) -> Option<crate::bank_store::Refusal> {
        crate::bank_store::check(self.path()?, self.0.address.as_deref()?).err()
    }
    pub fn snapshot(&self) -> Result<CredentialSnapshot, CredentialError> {
        self.snapshot_checked(|_| Ok(()))
    }
    /// Additional lease admission runs after private-file checks, before decoding.
    pub(crate) fn snapshot_checked(
        &self,
        check: fn(&[u8]) -> Result<(), CredentialError>,
    ) -> Result<CredentialSnapshot, CredentialError> {
        let _guard = self
            .0
            .lock
            .lock()
            .map_err(|_| CredentialError("configured credential file is unavailable"))?;
        match self.path() {
            Some(path) => match &self.0.address {
                None => open_token_checked(path, check),
                Some(address) => {
                    reject_ancestor_redirects(path)?;
                    // The address and the token come from one folder,
                    // whatever happens to its name or a link meanwhile.
                    let folder = TokenFolder::hold(path);
                    let file = folder.token()?;
                    #[cfg(test)]
                    crate::bank_store::tests::meanwhile();
                    crate::bank_store::admit(folder.address_file(), path, address)?;
                    snapshot_file_checked(file, check)
                }
            },
            None => Ok(CredentialSnapshot {
                token: self.0.token.clone(),
                generation: self.0.generation.clone(),
            }),
        }
    }
    /// Invoke at each operation boundary, including after upstream cleanup.
    pub fn require_current(&self, snapshot: &CredentialSnapshot) -> Result<(), CredentialError> {
        if self.snapshot()?.generation != snapshot.generation {
            return Err(CredentialError("credential generation changed"));
        }
        Ok(())
    }
}

pub fn decode_token(data: &[u8]) -> Result<String, CredentialError> {
    let invalid = CredentialError("credential file contains an invalid bearer token");
    if data.is_empty() || data.len() > MAX_TOKEN_BYTES {
        return Err(invalid);
    }
    let token = std::str::from_utf8(data)
        .map_err(|_| invalid)?
        .trim_end_matches(['\r', '\n']);
    if token.is_empty() || token.chars().any(|c| c.is_whitespace() || c < '\u{20}') {
        return Err(invalid);
    }
    Ok(token.to_owned())
}

pub(crate) fn absolute_expanded(path: &Path) -> io::Result<PathBuf> {
    let expanded = expand_user(path)?;
    // On Windows this also resolves drive-relative paths through the OS,
    // matching os.path.abspath instead of merely joining the current directory.
    let absolute = std::path::absolute(expanded)?;
    let mut clean = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                clean.pop();
            }
            _ => clean.push(component.as_os_str()),
        }
    }
    Ok(clean)
}

/// The directory Python's `Path.home()` names, read through `lookup`:
/// `USERPROFILE`, else `HOMEDRIVE` + `HOMEPATH`, on Windows, and `HOME`
/// elsewhere, falling back to the OS profile only when none is set. The
/// plugin hooks (`$HOME`), the Python shim and [`expand_user`] all honour
/// `USERPROFILE`; `dirs::home_dir()` alone does not on Windows, so a native
/// session whose profile variable pointed elsewhere wrote its board digest
/// and lease locks where nothing else looks (found 2026-11-06).
pub(crate) fn python_home_with(
    mut lookup: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> PathBuf {
    #[cfg(windows)]
    let home = lookup("USERPROFILE").map(PathBuf::from).or_else(|| {
        lookup("HOMEPATH")
            .map(|path| PathBuf::from(lookup("HOMEDRIVE").unwrap_or_default()).join(path))
    });
    // POSIX expanduser turns an explicitly empty HOME into "/" (as
    // `doorbell_seen::posix_home` does), never a working-directory path.
    #[cfg(unix)]
    let home = lookup("HOME").map(|value| {
        if value.is_empty() {
            PathBuf::from("/")
        } else {
            PathBuf::from(value)
        }
    });
    home.or_else(dirs::home_dir).unwrap_or_default()
}

pub(crate) fn expand_user(path: &Path) -> io::Result<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOMEPATH").map(|path| {
                PathBuf::from(std::env::var_os("HOMEDRIVE").unwrap_or_default()).join(path)
            })
        });
    #[cfg(unix)]
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(dirs::home_dir);
    expand_user_with(
        path,
        home.as_deref(),
        std::env::var_os("USERNAME").as_deref(),
        cfg!(windows),
        |name| {
            #[cfg(unix)]
            {
                unix_accounts::home_by_name(name)
            }
            #[cfg(windows)]
            {
                let _ = name;
                None
            }
        },
    )
}

/// The token file that an app's entry or a schedule names, when it is a full
/// path. Any other one starts in the folder of whoever reads it, so for this
/// run it names no file.
pub(crate) fn full_path_named(file: &str) -> Option<PathBuf> {
    expand_user(Path::new(file))
        .ok()
        .filter(|path| path.is_absolute())
}

fn expand_user_with(
    path: &Path,
    home: Option<&Path>,
    current_user: Option<&std::ffi::OsStr>,
    windows: bool,
    mut lookup: impl FnMut(&str) -> Option<PathBuf>,
) -> io::Result<PathBuf> {
    let mut components = path.components();
    let Some(first) = components.next().and_then(|c| c.as_os_str().to_str()) else {
        return Ok(path.to_path_buf());
    };
    let Some(name) = first.strip_prefix('~') else {
        return Ok(path.to_path_buf());
    };
    let root = if name.is_empty() {
        home.map(Path::to_path_buf)
    } else if !windows {
        lookup(name)
    } else {
        home.and_then(|home| {
            if current_user == Some(std::ffi::OsStr::new(name)) {
                Some(home.to_path_buf())
            } else if current_user.is_some() && home.file_name() == current_user {
                home.parent().map(|parent| parent.join(name))
            } else {
                None
            }
        })
    }
    .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    // POSIX expanduser with HOME="" is root-based, never cwd-relative.
    let root = if !windows && root.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        root
    };
    Ok(root.join(components.as_path()))
}

fn is_redirect(info: &Metadata) -> bool {
    if info.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if info.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}
pub(crate) fn inspect_redirect(path: &Path) -> io::Result<bool> {
    #[cfg(windows)]
    {
        windows_security::inspect_redirect(path)
    }
    #[cfg(not(windows))]
    {
        fs::symlink_metadata(path).map(|info| is_redirect(&info))
    }
}
/// The private-path rule (`private_path`) for the folders above `path`: a
/// link on the way is followed only when no other account can change it.
/// A refusal is printed once on stderr with the element, the cause and the
/// fix; callers keep their own short code.
pub(crate) fn reject_ancestor_redirects(path: &Path) -> Result<(), CredentialError> {
    crate::private_path::check_ancestors(path).map_err(refusal_code)
}
/// [`reject_ancestor_redirects`] for `path` itself too: a private folder used
/// as a folder, where a link in its place is followed.
pub(crate) fn reject_redirects(path: &Path) -> Result<(), CredentialError> {
    crate::private_path::check_path(path).map_err(refusal_code)
}
fn refusal_code(refusal: crate::private_path::Refusal) -> CredentialError {
    crate::private_path::report_once(&refusal);
    CredentialError(match *refusal.cause {
        crate::private_path::Cause::Uninspectable { .. } => {
            "credential path ancestors cannot be inspected"
        }
        _ => "credential path must not contain redirects",
    })
}
fn open_failure(error: io::Error) -> CredentialError {
    CredentialError(if error.kind() == io::ErrorKind::NotFound {
        "configured credential file is missing"
    } else {
        "configured credential file is unavailable"
    })
}
#[cfg(all(test, unix))]
fn open_token(path: &Path) -> Result<CredentialSnapshot, CredentialError> {
    open_token_checked(path, |_| Ok(()))
}
fn open_token_checked(
    path: &Path,
    check: fn(&[u8]) -> Result<(), CredentialError>,
) -> Result<CredentialSnapshot, CredentialError> {
    reject_ancestor_redirects(path)?;
    snapshot_file_checked(open_regular(path)?, check)
}
/// Open a token file whose folders have passed the private-path rule.
fn open_regular(path: &Path) -> Result<File, CredentialError> {
    if inspect_redirect(path).map_err(open_failure)? {
        return Err(CredentialError(
            "credential file must be a private regular file",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        // Python's CRT os.open does not grant delete sharing. Retain that
        // lifetime: a concurrent replacement waits until this snapshot closes.
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let mut attempt = 0;
    loop {
        match options.open(path) {
            Ok(file) => return Ok(file),
            // Python maps Windows sharing/lock violations to PermissionError;
            // Rust 1.94 leaves ERROR_SHARING_VIOLATION as Uncategorized.
            Err(error)
                if cfg!(windows)
                    && (error.kind() == io::ErrorKind::PermissionDenied
                        || matches!(error.raw_os_error(), Some(32 | 33)))
                    && attempt < 19 =>
            {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(error) => return Err(open_failure(error)),
        }
    }
}

/// A token file's folder, held while two files in it are read. Both then
/// come from the same folder, also when a link to it is turned, or another
/// folder takes its name, between the two.
struct TokenFolder {
    /// The folder itself: POSIX opens files from it. `None` where this
    /// account may enter the folder but not open it (macOS).
    #[cfg(unix)]
    folder: Option<std::os::fd::OwnedFd>,
    /// The token file, without the links that lead to its folder where the
    /// system can say. On Windows the token file, once open, keeps every
    /// folder on this path in place, because it is not shared for deletion.
    token: PathBuf,
}
impl TokenFolder {
    fn hold(path: &Path) -> Self {
        let token = match (path.parent().map(std::fs::canonicalize), path.file_name()) {
            (Some(Ok(folder)), Some(name)) => folder.join(name),
            _ => path.to_path_buf(),
        };
        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags, open};
            // Linux needs no permission to list the folder for this.
            #[cfg(target_os = "linux")]
            let access = OFlags::PATH;
            #[cfg(not(target_os = "linux"))]
            let access = OFlags::RDONLY;
            let folder = token.parent().and_then(|parent| {
                open(
                    parent,
                    access | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .ok()
            });
            Self { folder, token }
        }
        #[cfg(windows)]
        {
            Self { token }
        }
    }

    /// The opened token file, refused as [`open_regular`] refuses it.
    fn token(&self) -> Result<File, CredentialError> {
        #[cfg(unix)]
        if let (Some(folder), Some(name)) = (&self.folder, self.token.file_name()) {
            return open_in(folder, name, false)
                .map_err(open_failure)?
                .ok_or(CredentialError(
                    "credential file must be a private regular file",
                ));
        }
        open_regular(&self.token)
    }

    /// The opened file that names the folder's address, `None` where there
    /// need not be one.
    fn address_file(&self) -> io::Result<Option<File>> {
        #[cfg(unix)]
        if let Some(folder) = &self.folder {
            let name = std::ffi::OsStr::new(crate::bank_store::ADDRESS_FILE);
            return match open_in(folder, name, true) {
                Ok(Some(file)) => Ok(Some(file)),
                Ok(None) => Err(io::ErrorKind::InvalidData.into()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    crate::bank_store::without_address(&self.token).map(|()| None)
                }
                Err(error) => Err(error),
            };
        }
        crate::bank_store::address_file(&self.token)
    }
}
/// `name` in `folder`, opened for reading: `None` for a link, and with
/// `regular` for anything else that is no regular file.
#[cfg(unix)]
fn open_in(
    folder: &std::os::fd::OwnedFd,
    name: &std::ffi::OsStr,
    regular: bool,
) -> io::Result<Option<File>> {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, statat};
    let kind = FileType::from_raw_mode(statat(folder, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode);
    if kind == FileType::Symlink || (regular && kind != FileType::RegularFile) {
        return Ok(None);
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = rustix::io::retry_on_intr(|| openat(folder, name, flags, Mode::empty()))?;
    Ok(Some(file.into()))
}
#[cfg(all(test, unix))]
fn snapshot_file(file: File) -> Result<CredentialSnapshot, CredentialError> {
    snapshot_file_checked(file, |_| Ok(()))
}
fn snapshot_file_checked(
    file: File,
    check: fn(&[u8]) -> Result<(), CredentialError>,
) -> Result<CredentialSnapshot, CredentialError> {
    let info = file.metadata().map_err(open_failure)?;
    if !info.is_file() || is_redirect(&info) {
        return Err(CredentialError(
            "credential file must be a private regular file",
        ));
    }
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        if info.nlink() > 1 {
            return Err(CredentialError(
                "credential file must be a private regular file",
            ));
        }
        if info.uid() != rustix::process::geteuid().as_raw() || info.mode() & 0o077 != 0 {
            return Err(CredentialError("credential file must be owner-only"));
        }
        vec![
            info.dev() as u128,
            info.ino() as u128,
            info.size() as u128,
            info.mtime() as u128,
            info.mtime_nsec() as u128,
            info.ctime() as u128,
            info.ctime_nsec() as u128,
        ]
    };
    #[cfg(windows)]
    let identity = windows_security::validate(&file)?;
    let mut data = Vec::with_capacity(MAX_TOKEN_BYTES + 1);
    file.take((MAX_TOKEN_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(open_failure)?;
    check(&data)?;
    let token = decode_token(&data)?;
    Ok(CredentialSnapshot {
        token: Some(token),
        generation: Generation(GenerationMarker::File {
            identity,
            digest: Sha256::digest(&data).into(),
        }),
    })
}

// Native Windows inspection is confined to this module. It lives in
// rust/shared/ so other crates writing private state can include it too.
#[cfg(windows)]
#[allow(unsafe_code)]
#[path = "../../shared/windows_security.rs"]
pub(crate) mod windows_security;

#[cfg(all(windows, test))]
#[allow(unsafe_code)]
mod auth_private_state {
    // The test file was written inside the module; it reaches the module's
    // items and the native names it used through these.
    use super::windows_security::*;
    use std::{mem, os::windows::io::AsRawHandle, ptr};
    use windows_sys::Win32::{
        Foundation::HANDLE,
        Security::{
            self,
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
                SE_FILE_OBJECT, SetSecurityInfo,
            },
        },
        Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
    };
    include!("../tests/auth_windows_private_state/mod.rs");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    /// Only a full path names the same file for everybody who reads it.
    #[test]
    fn a_path_that_is_not_full_names_no_file() {
        let home = expand_user(Path::new("~")).unwrap();
        assert_eq!(full_path_named("~/a.token"), Some(home.join("a.token")));
        let full = home.join("a.token");
        assert_eq!(full_path_named(full.to_str().unwrap()), Some(full));
        let partial: &[&str] = if cfg!(windows) {
            &["C:a.token", "\\a.token"]
        } else {
            &["C:\\a.token"]
        };
        for file in ["", "a.token", "./a.token", "../a.token"]
            .iter()
            .chain(partial)
        {
            assert_eq!(full_path_named(file), None, "{file}");
        }
    }

    #[test]
    fn test_named_user_expansion_matches_python_without_reading_live_homes() {
        let home = Path::new("/fixture/profiles/current");
        let current = std::ffi::OsStr::new("current");
        let lookup = |name: &str| (name == "other").then(|| PathBuf::from("/fixture/other-home"));
        assert_eq!(
            expand_user_with(
                Path::new("~/token"),
                Some(home),
                Some(current),
                false,
                lookup
            )
            .unwrap(),
            home.join("token")
        );
        assert_eq!(
            expand_user_with(
                Path::new("~other/token"),
                Some(home),
                Some(current),
                false,
                lookup
            )
            .unwrap(),
            PathBuf::from("/fixture/other-home/token")
        );
        assert!(
            expand_user_with(
                Path::new("~missing/token"),
                Some(home),
                Some(current),
                false,
                lookup
            )
            .is_err()
        );
        assert_eq!(
            expand_user_with(
                Path::new("~current/token"),
                Some(home),
                Some(current),
                true,
                lookup
            )
            .unwrap(),
            home.join("token")
        );
        assert_eq!(
            expand_user_with(
                Path::new("~other/token"),
                Some(home),
                Some(current),
                true,
                lookup
            )
            .unwrap(),
            PathBuf::from("/fixture/profiles/other/token")
        );
        assert!(
            expand_user_with(
                Path::new("~other/token"),
                Some(Path::new("/fixture/unrelated")),
                Some(current),
                true,
                lookup
            )
            .is_err()
        );
    }
    #[cfg(unix)]
    #[test]
    fn test_atomic_replacement_after_open_retains_private_snapshot() {
        let root = std::env::temp_dir().join(format!(
            "pseudolife-auth-open-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir(&root).unwrap();
        let path = root.join("token");
        let replacement = root.join("replacement");
        fs::write(&path, b"old-fixture-token").unwrap();
        fs::write(&replacement, b"new-fixture-token").unwrap();
        for path in [&path, &replacement] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let file = File::open(&path).unwrap();
        fs::rename(replacement, &path).unwrap();
        let old = snapshot_file(file).unwrap();
        let new = open_token(&path).unwrap();
        assert!(old.token.as_deref() == Some("old-fixture-token"));
        assert!(new.token.as_deref() == Some("new-fixture-token"));
        assert_ne!(old.generation, new.generation);
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod fable125_home_controls {
    use super::*;

    #[test]
    fn empty_posix_home_expansion_is_root_based() {
        for (input, expected) in [
            ("~", "/"),
            ("~/token", "/token"),
            ("~/.pseudolife-mcp/token", "/.pseudolife-mcp/token"),
        ] {
            let expanded =
                expand_user_with(Path::new(input), Some(Path::new("")), None, false, |_| None)
                    .unwrap();
            assert_eq!(expanded, Path::new(expected));
        }
        let unchanged = expand_user_with(
            Path::new("relative/token"),
            Some(Path::new("")),
            None,
            false,
            |_| None,
        )
        .unwrap();
        assert_eq!(unchanged, Path::new("relative/token"));
    }
}

#[cfg(test)]
mod python_home_tests {
    use super::python_home_with;
    use std::{collections::HashMap, ffi::OsString, path::PathBuf};

    fn home(vars: &[(&str, &str)]) -> PathBuf {
        let vars: HashMap<_, _> = vars.iter().copied().collect();
        python_home_with(|key| vars.get(key).map(OsString::from))
    }

    #[cfg(windows)]
    #[test]
    fn windows_home_follows_ntpath_expanduser() {
        assert_eq!(home(&[("USERPROFILE", "C:/p")]), PathBuf::from("C:/p"));
        assert_eq!(
            home(&[
                ("USERPROFILE", "C:/p"),
                ("HOMEDRIVE", "D:"),
                ("HOMEPATH", "/u")
            ]),
            PathBuf::from("C:/p")
        );
        assert_eq!(
            home(&[("HOMEDRIVE", "D:"), ("HOMEPATH", "/u")]),
            PathBuf::from("D:/u")
        );
        // HOME is not what Python reads on Windows.
        assert_eq!(
            home(&[("HOME", "C:/h"), ("USERPROFILE", "C:/p")]),
            PathBuf::from("C:/p")
        );
    }

    #[cfg(unix)]
    #[test]
    fn posix_home_follows_posixpath_expanduser() {
        assert_eq!(home(&[("HOME", "/h")]), PathBuf::from("/h"));
        assert_eq!(home(&[("HOME", "")]), PathBuf::from("/"));
        // USERPROFILE is not what Python reads on POSIX.
        assert_eq!(
            home(&[("HOME", "/h"), ("USERPROFILE", "/p")]),
            PathBuf::from("/h")
        );
    }
}
