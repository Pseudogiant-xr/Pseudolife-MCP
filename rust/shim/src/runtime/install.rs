use super::*;
use futures::StreamExt;
use std::{
    io::{Cursor, Write},
    process::{Command, Stdio},
    time::Duration,
};

// A release contains exactly one CLI executable. Limits apply before allocation
// and during decompression, including when an archive lies about its size.
const ARCHIVE_LIMIT: usize = 128 * 1024 * 1024;
const BINARY_LIMIT: u64 = 256 * 1024 * 1024;

pub fn target_triple() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Ok("aarch64-unknown-linux-gnu"),
        ("macos", "x86_64") => Ok("x86_64-apple-darwin"),
        ("macos", "aarch64") => Ok("aarch64-apple-darwin"),
        ("windows", "x86_64") => Ok("x86_64-pc-windows-msvc"),
        _ => Err(
            "no native release binary for this platform; build the Rust CLI from a checkout".into(),
        ),
    }
}
pub fn archive_name(version: &str) -> Result<String> {
    if !valid_version(version) {
        return Err("invalid release version (omit the v prefix)".into());
    }
    Ok(format!(
        "pseudolife-mcp-{version}-{}.{}",
        target_triple()?,
        if cfg!(windows) { "zip" } else { "tar.gz" }
    ))
}
pub fn checksum(sums: &str, name: &str) -> Result<String> {
    let mut matched = None;
    for line in sums.lines() {
        // Either standard form of a record: `<digest>  <name>`, or the
        // binary-mode `<digest> *<name>` that `sha256sum` writes under Git
        // Bash; nothing looser.
        let Some((digest, file)) = line.split_once(' ').and_then(|(digest, rest)| {
            rest.strip_prefix(' ')
                .or_else(|| rest.strip_prefix('*'))
                .map(|file| (digest, file))
        }) else {
            return Err("invalid SHA256SUMS record".into());
        };
        if !valid_digest(digest)
            || file.is_empty()
            || file.starts_with([' ', '*'])
            || file.contains(['/', '\\'])
        {
            return Err("invalid SHA256SUMS record".into());
        }
        if file == name {
            if matched.is_some() {
                return Err("duplicate archive checksum".into());
            }
            matched = Some(digest.to_owned());
        }
    }
    matched.ok_or_else(|| "release checksum does not name the platform archive".into())
}

/// The one executable in the archive of release `version`, or a refusal that
/// names what this archive has wrong, where it came from (`from`, when the
/// caller knows) and what to do about it (#1633). The callers have verified
/// the checksum, so the cause is the archive's shape, not its transfer.
fn unpack(version: &str, from: Option<&str>, bytes: &[u8]) -> Result<Vec<u8>> {
    let unpacked = if cfg!(windows) {
        unpack_zip(bytes, BINARY_LIMIT)
    } else {
        unpack_tar(bytes, BINARY_LIMIT)
    };
    unpacked.map_err(|cause| {
        let from = from.map_or(String::new(), |from| format!(" It came from {from}."));
        format!(
            "release archive refused, nothing was installed: {cause}.{from} The archive of release {version} must hold one regular file, {BINARY}, at its root and nothing else (docs/dev/release-assets.md). If you built it, build it again that way; if it is a published one, this client cannot install that release: report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues"
        )
    })
}

/// What an archive says about one of its entries, before its body is read.
struct Listed {
    name: String,
    kind: Kind,
    size: u64,
    /// The setuid, setgid and sticky bits; a zip's are never applied.
    special_mode: u32,
}
enum Kind {
    File,
    /// Where it points, when the archive says so.
    Link(Option<String>),
    Folder,
    Other,
}
impl Listed {
    /// Why this entry is not the client, or `None` when it may be read.
    fn problem(&self, limit: u64) -> Option<String> {
        let name = shown(&self.name);
        match &self.kind {
            Kind::File => {}
            Kind::Link(Some(target)) => {
                return Some(format!("its entry {name} is a link to {}", shown(target)));
            }
            Kind::Link(None) => return Some(format!("its entry {name} is a link")),
            Kind::Folder => return Some(format!("its entry {name} is a folder")),
            Kind::Other => return Some(format!("its entry {name} is not a regular file")),
        }
        if self.name != BINARY {
            return Some(if self.name.rsplit(['/', '\\']).next() == Some(BINARY) {
                format!("its entry {name} has a path; the entry must be named {BINARY} alone")
            } else {
                format!("its entry {name} is not {BINARY}")
            });
        }
        if self.special_mode != 0 {
            return Some(format!(
                "its entry {name} asks for setuid, setgid or sticky permissions (mode bits {:04o})",
                self.special_mode
            ));
        }
        (self.size > limit).then(|| {
            format!(
                "its entry {name} is {} bytes, over the limit of {limit} bytes ({} MiB) for the client; a debug build can be that large, a release build is not",
                self.size,
                limit / (1024 * 1024)
            )
        })
    }
}
/// Text from the archive, or a reader's error that can repeat some of it,
/// quoted, its control characters escaped and its length bounded.
fn shown(text: &str) -> String {
    const LONGEST: usize = 120;
    let mut short: String = text.chars().take(LONGEST).collect();
    if short.len() < text.len() {
        short.push_str("...");
    }
    format!("{short:?}")
}
fn read_entry(entry: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    entry
        .take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|error| {
            format!(
                "its entry {BINARY:?} cannot be read ({})",
                shown(&error.to_string())
            )
        })?;
    if data.is_empty() {
        return Err(format!("its entry {BINARY:?} is empty"));
    }
    // The size an archive states is its own claim; this is what came out.
    if data.len() as u64 > limit {
        return Err(format!(
            "its entry {BINARY:?} unpacks to more than the limit of {limit} bytes, although the archive states less"
        ));
    }
    Ok(data)
}
pub(super) fn unpack_zip(bytes: &[u8], limit: u64) -> Result<Vec<u8>> {
    let unreadable = |error: zip::result::ZipError| {
        format!(
            "it is not a readable zip archive ({})",
            shown(&error.to_string())
        )
    };
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(unreadable)?;
    // The directory names every entry, each name once, so an additional one
    // is refused before any body is unpacked.
    if archive.len() > 1 {
        for index in 0..archive.len() {
            let entry = archive.by_index_raw(index).map_err(unreadable)?;
            let name = entry.name().map_err(unreadable)?;
            if name != BINARY {
                return Err(additional(&name));
            }
        }
        return Err(additional(BINARY));
    }
    if archive.is_empty() {
        return Err("it holds no entry".into());
    }
    let mut entry = archive.by_index(0).map_err(unreadable)?;
    let kind = if entry.is_symlink() {
        Kind::Link(None)
    } else if entry.is_dir() {
        Kind::Folder
    } else if entry.is_file()
        && entry
            .unix_mode()
            .is_none_or(|m| matches!(m & 0o170000, 0 | 0o100000))
    {
        Kind::File
    } else {
        Kind::Other
    };
    let listed = Listed {
        name: entry.name().map_err(unreadable)?.to_string(),
        kind,
        size: entry.size(),
        special_mode: 0,
    };
    match listed.problem(limit) {
        Some(problem) => Err(problem),
        None => read_entry(&mut entry, limit),
    }
}
/// The start of a name or link target in a tar, whose length only the
/// archive bounds. Nothing this long is the client's name.
fn tar_name(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned()
}
pub(super) fn unpack_tar(bytes: &[u8], limit: u64) -> Result<Vec<u8>> {
    let unreadable = |error: io::Error| {
        format!(
            "it is not a readable tar.gz archive ({})",
            shown(&error.to_string())
        )
    };
    let decoder = flate2::read::GzDecoder::new(Cursor::new(bytes));
    // The tar reader itself is bounded: padding, metadata and skipped entries
    // cannot inflate indefinitely before it reaches the only permitted file.
    let mut archive = tar::Archive::new(decoder.take(limit + 1024 * 1024));
    let mut data = None;
    for entry in archive.entries().map_err(unreadable)? {
        let mut entry = entry.map_err(unreadable)?;
        let name = tar_name(&entry.path_bytes());
        if data.is_some() {
            return Err(additional(&name));
        }
        let kind = entry.header().entry_type();
        let listed = Listed {
            kind: if kind.is_file() {
                Kind::File
            } else if kind.is_symlink() || kind.is_hard_link() {
                Kind::Link(entry.link_name_bytes().map(|target| tar_name(&target)))
            } else if kind.is_dir() {
                Kind::Folder
            } else {
                Kind::Other
            },
            size: entry.size(),
            // Only a file's permissions would be applied.
            special_mode: if kind.is_file() {
                entry.header().mode().map_err(unreadable)? & 0o7000
            } else {
                0
            },
            name,
        };
        if let Some(problem) = listed.problem(limit) {
            return Err(problem);
        }
        data = Some(read_entry(&mut entry, limit)?);
    }
    data.ok_or_else(|| "it holds no entry".into())
}
fn additional(name: &str) -> String {
    format!("it holds an additional entry {}", shown(name))
}
pub(super) fn native_header(bytes: &[u8]) -> bool {
    #[cfg(windows)]
    {
        bytes.starts_with(b"MZ")
    }
    #[cfg(target_os = "linux")]
    {
        bytes.starts_with(b"\x7fELF")
    }
    #[cfg(target_os = "macos")]
    {
        bytes.get(..4).is_some_and(|m| {
            [
                b"\xcf\xfa\xed\xfe",
                b"\xfe\xed\xfa\xcf",
                b"\xca\xfe\xba\xbe",
                b"\xbe\xba\xfe\xca",
            ]
            .iter()
            .any(|magic| magic.as_slice() == m)
        })
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// Install an R3 archive. The caller holds `UpdateLock` through registration
/// migration and pruning; R5 can use the same guard for its setup transaction.
pub fn install_archive(
    layout: &Layout,
    version: &str,
    source: &str,
    archive: &[u8],
    sums: &str,
) -> Result<Runtime> {
    install_archive_from(layout, version, source, None, archive, sums)
}

/// [`install_archive`] for a caller that knows where the archive came from:
/// `from` is the file or address a refusal of it names.
pub(super) fn install_archive_from(
    layout: &Layout,
    version: &str,
    source: &str,
    from: Option<&str>,
    archive: &[u8],
    sums: &str,
) -> Result<Runtime> {
    if archive.len() > ARCHIVE_LIMIT {
        return Err("release archive exceeds the download limit".into());
    }
    let digest = checksum(sums, &archive_name(version)?)?;
    if format!("{:x}", Sha256::digest(archive)) != digest {
        return Err("release archive checksum mismatch; nothing activated".into());
    }
    let data = unpack(version, from, archive)?;
    install_bytes(layout, version, source, None, Some(digest), &data)
}

/// Checkout artifact installation never invokes Python or modifies that checkout.
pub fn install_binary(
    layout: &Layout,
    version: &str,
    source: &str,
    source_commit: Option<String>,
    binary: &Path,
) -> Result<Runtime> {
    if !plain_file(binary) {
        return Err("native checkout executable is missing or redirected".into());
    }
    let mut data = Vec::new();
    fs::File::open(binary)
        .map_err(io_error)?
        .take(BINARY_LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(io_error)?;
    install_bytes(layout, version, source, source_commit, None, &data)
}
fn install_bytes(
    layout: &Layout,
    version: &str,
    source: &str,
    source_commit: Option<String>,
    archive_sha256: Option<String>,
    data: &[u8],
) -> Result<Runtime> {
    if !valid_version(version) || data.len() as u64 > BINARY_LIMIT || !native_header(data) {
        return Err("invalid native executable or version; no runtime was activated".into());
    }
    crate::board::state::private_dir(&layout.root).map_err(str::to_owned)?;
    let highest = fs::read_dir(&layout.root)
        .map_err(io_error)?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().and_then(sequence))
        .max()
        .unwrap_or(0);
    let mut next = highest + 1;
    let path = loop {
        if next > 999999 {
            return Err("runtime sequence exhausted; no runtime was activated".into());
        }
        let path = layout.root.join(format!("{next:06}"));
        match fs::create_dir(&path) {
            Ok(()) => break path,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => next += 1,
            Err(e) => return Err(e.to_string()),
        }
    };
    let result = (|| {
        crate::board::state::private_dir(&path).map_err(str::to_owned)?;
        let binary = path.join(BINARY);
        let mut opened = crate::board::state::create(&binary).map_err(str::to_owned)?;
        opened
            .file
            .write_all(data)
            .and_then(|_| opened.file.sync_all())
            .map_err(io_error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            opened
                .file
                .set_permissions(fs::Permissions::from_mode(0o755))
                .map_err(io_error)?;
        }
        drop(opened);
        let marker = Marker {
            format: 1,
            kind: "native".into(),
            version: version.into(),
            source: source.into(),
            source_commit,
            target: target_triple()?.into(),
            binary: BINARY.into(),
            installed_at: chrono::Utc::now().to_rfc3339(),
            binary_sha256: hash_file(&binary)?,
            archive_sha256,
        };
        // The selector's only completion signal is published after activation.
        // Dropping an uncommitted activation restores the old stable launcher.
        let activation = activate_launcher(layout, &binary)?;
        crate::board::state::atomic_create(
            &path.join(MARKER),
            &serde_json::to_vec_pretty(&marker).map_err(|e| e.to_string())?,
        )
        .map_err(str::to_owned)?;
        let runtime = read_runtime(&path)?;
        activation.commit();
        Ok(runtime)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&path);
    }
    result
}

pub(crate) struct Activation {
    launcher: PathBuf,
    backup: Option<PathBuf>,
    python_record: PathBuf,
    record_backup: Option<PathBuf>,
    committed: bool,
    changed: bool,
}
impl Activation {
    pub fn commit(mut self) {
        self.committed = true;
        // Windows can retain an open legacy image. Deletion then fails safely;
        // never stop a running session merely to remove its displaced launcher.
        for backup in [&self.backup, &self.record_backup].into_iter().flatten() {
            let _ = fs::remove_file(backup);
        }
    }
}
impl Drop for Activation {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let restored = if !self.changed {
            true
        } else if let Some(backup) = &self.backup {
            // Replace atomically: a failed restore leaves the current launcher
            // and recovery copy intact, without an unlink-then-rename gap.
            rename_retry(backup, &self.launcher).is_ok()
        } else {
            fs::remove_file(&self.launcher).is_ok()
        };
        if restored && let Some(backup) = &self.record_backup {
            // Restore the Python cache only alongside its original launcher.
            let _ = rename_retry(backup, &self.python_record);
        }
    }
}
pub(crate) fn rename_retry(source: &Path, target: &Path) -> Result<()> {
    for attempt in 0..5 {
        match fs::rename(source, target) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && attempt < 4 => {
                std::thread::sleep(Duration::from_millis(100 * (attempt + 1)))
            }
            Err(e) => return Err(crate::board::state::denied_cause(source, &e)),
        }
    }
    unreachable!()
}
/// The record the Python client writes beside each launcher it writes
/// (`pseudolife_memory/runtimes.py` `_launcher_record`). A committed
/// activation removes it, so it exists only while the launcher is Python's.
pub(crate) fn python_launcher_record(layout: &Layout) -> PathBuf {
    let mut name = layout.launcher.as_os_str().to_os_string();
    name.push(".json");
    PathBuf::from(name)
}
pub(crate) fn activate_launcher(layout: &Layout, binary: &Path) -> Result<Activation> {
    let parent = layout
        .launcher
        .parent()
        .ok_or("launcher has no parent directory")?;
    crate::board::state::private_dir(parent).map_err(str::to_owned)?;
    crate::credentials::reject_ancestor_redirects(&layout.launcher)
        .map_err(|_| "launcher path is redirected")?;
    let exists = fs::symlink_metadata(&layout.launcher).is_ok();
    if exists && !plain_file(&layout.launcher) {
        return Err("stable launcher is not a regular file; nothing replaced".into());
    }
    let unchanged = exists && hash_file(&layout.launcher)? == hash_file(binary)?;
    let id = uuid::Uuid::new_v4();
    let python_record = python_launcher_record(layout);
    let record_backup = match fs::symlink_metadata(&python_record) {
        Ok(meta) if meta.is_file() && !redirect(&meta) => {
            let backup = parent.join(format!(".python-launcher-record.old-native-{id}"));
            rename_retry(&python_record, &backup)?;
            Some(backup)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        _ => return Err("Python launcher record is unavailable or redirected; repair the sibling launcher .json file before retrying".into()),
    };
    let mut activation = Activation {
        launcher: layout.launcher.clone(),
        backup: None,
        python_record,
        record_backup,
        committed: false,
        changed: false,
    };
    if unchanged {
        return Ok(activation);
    }
    let temp = parent.join(format!(".native-launcher-{id}"));
    let backup = exists.then(|| {
        parent.join(format!(
            "{}.old-native-{id}",
            layout.launcher.file_name().unwrap().to_string_lossy()
        ))
    });
    let result = (|| {
        fs::copy(binary, &temp).map_err(io_error)?;
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&temp)
            .and_then(|f| f.sync_all())
            .map_err(io_error)?;
        if let Some(backup) = &backup {
            #[cfg(windows)]
            rename_retry(&layout.launcher, backup)?;
            #[cfg(not(windows))]
            {
                fs::copy(&layout.launcher, backup).map_err(io_error)?;
            }
        }
        activation.backup = backup.clone();
        activation.changed = true;
        #[cfg(windows)]
        rename_retry(&temp, &layout.launcher)?;
        #[cfg(not(windows))]
        if let Err(error) = rename_retry(&temp, &layout.launcher) {
            // On POSIX rename failure leaves the original in place.
            activation.changed = false;
            if let Some(backup) = &activation.backup {
                let _ = fs::remove_file(backup);
            }
            return Err(error);
        }
        Ok(activation)
    })();
    let _ = fs::remove_file(&temp);
    result
}

/// The checkout build's cargo command. It runs from the checkout root because
/// Cargo finds `.cargo/config.toml` from its working directory, never from
/// `--manifest-path`, and that file builds aws-lc without the CPU-jitter
/// entropy source that aborts the process on some machines (#1688).
pub(super) fn checkout_build_command(cargo: &Path, repo: &Path, target: &Path) -> Command {
    let mut command = Command::new(cargo);
    command
        .args([
            "build",
            "--release",
            "--package",
            "pseudolife-stdio",
            "--manifest-path",
        ])
        .arg(repo.join("rust/Cargo.toml"))
        .current_dir(repo)
        .env("CARGO_TARGET_DIR", target)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    command
}

pub fn install_source(source: &str, repo: Option<&Path>, layout: &Layout) -> Result<Runtime> {
    if let Some(repo) = repo.or_else(|| Path::new(source).is_dir().then(|| Path::new(source))) {
        let manifest = repo.join("rust/shim/Cargo.toml");
        let text = fs::read_to_string(&manifest).map_err(io_error)?;
        let parsed: toml::Value =
            toml::from_str(&text).map_err(|_| "checkout Rust manifest is invalid")?;
        let version = parsed
            .get("package")
            .and_then(|p| p.get("version"))
            .and_then(toml::Value::as_str)
            .ok_or("checkout has no Rust CLI version")?;
        let cargo = super::registrations::absolute_command("cargo").ok_or("cargo is not on an absolute PATH entry; install the Rust toolchain for checkout updates")?;
        // The native checkout path builds its own committed source, never a
        // stale shared target artifact and never a pip environment.
        let scratch =
            std::env::temp_dir().join(format!("pseudolife-native-build-{}", uuid::Uuid::new_v4()));
        ensure_build_space(repo)?;
        ensure_build_space(scratch.parent().ok_or("build directory has no parent")?)?;
        let result = (|| {
            let output = checkout_build_command(&cargo, repo, &scratch)
                .status()
                .map_err(io_error)?;
            if !output.success() {
                return Err(format!(
                    "native checkout build failed with exit {}; nothing activated",
                    output.code().unwrap_or(1)
                ));
            }
            let git = super::registrations::absolute_command("git");
            let commit = git
                .and_then(|git| {
                    Command::new(git)
                        .arg("-C")
                        .arg(repo)
                        .args(["rev-parse", "HEAD"])
                        .output()
                        .ok()
                })
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()));
            install_binary(
                layout,
                version,
                source,
                commit,
                &scratch.join("release").join(if cfg!(windows) {
                    "pseudolife-stdio.exe"
                } else {
                    "pseudolife-stdio"
                }),
            )
        })();
        let _ = fs::remove_dir_all(scratch);
        return result;
    }
    let version = source.strip_prefix("pseudolife-mcp==").unwrap_or(source);
    let (archive, sums, from, named) = download_release(version)?;
    install_archive_from(layout, version, source, from.as_deref(), &archive, &sums).map_err(named)
}

/// What [`download_release`] hands on: the archive, its `SHA256SUMS`, the
/// archive's address unless an override chose it, and the function that
/// names that override in an error about them.
type Downloaded<F> = (Vec<u8>, String, Option<String>, F);

/// Downloads a release's archive for this platform and its `SHA256SUMS`
/// from [`release_base`].
fn download_release(version: &str) -> Result<Downloaded<impl Fn(String) -> String>> {
    let name = archive_name(version)?;
    let configured = std::env::var("PSEUDOLIFE_NATIVE_ARCHIVE_URL").ok();
    let base = release_base(configured.as_deref(), version)?;
    // A forgotten override outlives the test it was set for: every error
    // below names it, so the cause is visible.
    let overridden = configured.is_some_and(|v| !v.trim().is_empty());
    // A private runtime avoids nested Tokio runtimes in synchronous CLI callers.
    let base_clone = base.clone();
    let from = archive_address(&base, &name, overridden);
    let named = move |detail: String| override_note(detail, &base, overridden);
    let name_clone = name.clone();
    let downloaded = std::thread::spawn(move || -> Result<(Vec<u8>, String)> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(io_error)?
            .block_on(async {
                let client = crate::http_client::builder()
                    .https_only(https_only_for(&base_clone))
                    .timeout(Duration::from_secs(300))
                    .build()
                    .map_err(|e| e.to_string())?;
                let sums = fetch(&client, &format!("{base_clone}/SHA256SUMS"), 1024 * 1024).await?;
                let sums = String::from_utf8(sums).map_err(|_| "SHA256SUMS is not UTF-8")?;
                checksum(&sums, &name_clone)?;
                let archive = fetch(
                    &client,
                    &format!("{base_clone}/{name_clone}"),
                    ARCHIVE_LIMIT,
                )
                .await?;
                Ok((archive, sums))
            })
    })
    .join()
    .map_err(|_| "release download worker failed".to_owned())?;
    match downloaded {
        Ok((archive, sums)) => Ok((archive, sums, from, named)),
        Err(detail) => Err(named(detail)),
    }
}

/// Downloads release `version`'s client for this platform, checks it against
/// the release's `SHA256SUMS` as [`install_source`] does, and writes its
/// executable into `directory` (a private folder the caller owns), without
/// installing a runtime or touching the stable launcher. The path of the
/// executable it wrote.
pub fn stage_release(version: &str, directory: &Path) -> Result<PathBuf> {
    let (archive, sums, from, named) = download_release(version)?;
    let staged = (|| {
        if archive.len() > ARCHIVE_LIMIT {
            return Err("release archive exceeds the download limit".to_owned());
        }
        let digest = checksum(&sums, &archive_name(version)?)?;
        if format!("{:x}", Sha256::digest(&archive)) != digest {
            return Err("release archive checksum mismatch".into());
        }
        let data = unpack(version, from.as_deref(), &archive)?;
        if !native_header(&data) {
            return Err("the release archive holds no native executable for this platform".into());
        }
        let binary = directory.join(BINARY);
        let mut opened = crate::board::state::create(&binary).map_err(str::to_owned)?;
        opened
            .file
            .write_all(&data)
            .and_then(|_| opened.file.sync_all())
            .map_err(io_error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            opened
                .file
                .set_permissions(fs::Permissions::from_mode(0o700))
                .map_err(io_error)?;
        }
        Ok(binary)
    })();
    staged.map_err(named)
}

/// Whether a download that starts at `url` must stay on HTTPS through its
/// redirects: always for an `https://` start (the GitHub default, or an
/// HTTPS mirror), so a redirect cannot downgrade it. Only a plain `http://`
/// base, which `PSEUDOLIFE_RELEASE_BASE_URL` or `PSEUDOLIFE_NATIVE_ARCHIVE_URL`
/// must name explicitly, fetches over HTTP.
pub(crate) fn https_only_for(url: &str) -> bool {
    // The parsed scheme, as the callers' own checks read it (Url::parse trims
    // the spaces an override may carry); an unparsable URL stays HTTPS-only.
    reqwest::Url::parse(url).map_or(true, |parsed| parsed.scheme() != "http")
}

/// The address a refusal of the downloaded archive names: `None` when an
/// override chose it, which [`override_note`] names instead.
pub(crate) fn archive_address(base: &str, name: &str, overridden: bool) -> Option<String> {
    (!overridden).then(|| format!("{base}/{name}"))
}

/// A download, checksum or install error, naming the override when one chose
/// the source.
pub(crate) fn override_note(detail: String, base: &str, overridden: bool) -> String {
    if overridden {
        format!(
            "{detail} (from PSEUDOLIFE_NATIVE_ARCHIVE_URL={base}; unset it to use the GitHub release)"
        )
    } else {
        detail
    }
}

/// The URL of the directory holding a release's native archives and its
/// `SHA256SUMS`: the GitHub release `v<version>`, or
/// `PSEUDOLIFE_NATIVE_ARCHIVE_URL` (an `http(s)://` directory URL with a
/// host and no credentials, query or fragment, for a mirror, a dev-box proof or a test
/// server). The sums come from the same directory, so they prove integrity
/// (no truncation or corruption), not who published the files: use plain
/// `http://` only on loopback or a trusted network.
pub(crate) fn release_base(configured: Option<&str>, version: &str) -> Result<String> {
    let Some(value) = configured.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(format!(
            "https://github.com/Pseudogiant-xr/Pseudolife-MCP/releases/download/v{version}"
        ));
    };
    let refuse = || {
        "PSEUDOLIFE_NATIVE_ARCHIVE_URL must be an http:// or https:// URL, with a host and no query or fragment, of the directory holding the archives and SHA256SUMS; unset it to use the GitHub release; nothing was downloaded"
            .to_owned()
    };
    let url = reqwest::Url::parse(value).map_err(|_| refuse())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(refuse());
    }
    // Errors echo the URL, so it may carry no credentials.
    if !url.username().is_empty() || url.password().is_some() {
        return Err("PSEUDOLIFE_NATIVE_ARCHIVE_URL must not carry a user name or password; serve the archives without credentials in the URL; nothing was downloaded".into());
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn ensure_build_space(path: &Path) -> Result<()> {
    let available = available_space(path)?;
    if available < 8 * 1024 * 1024 * 1024 {
        return Err("less than 8 GiB is available for the native checkout build; no build or activation started".into());
    }
    Ok(())
}
#[cfg(unix)]
pub(crate) fn available_space(path: &Path) -> Result<u64> {
    let stats = rustix::fs::statvfs(path)
        .map_err(|_| "could not check available disk space; no build started")?;
    Ok((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
}
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn available_space(path: &Path) -> Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0u64;
    // Only the caller-available count is used (including user quotas), and
    // the UTF-16 directory buffer and u64 output remain live for the call.
    let result = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if result == 0 {
        return Err("could not check available disk space; no build started".into());
    }
    Ok(available)
}
async fn fetch(client: &reqwest::Client, url: &str, limit: usize) -> Result<Vec<u8>> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|_| "could not download the native release; existing runtime preserved")?
        .error_for_status()
        .map_err(|e| {
            format!(
                "native release download returned {}",
                e.status().map(|s| s.as_u16()).unwrap_or(0)
            )
        })?;
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err("release download exceeds size limit".into());
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "native release download interrupted")?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err("release download exceeds size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
