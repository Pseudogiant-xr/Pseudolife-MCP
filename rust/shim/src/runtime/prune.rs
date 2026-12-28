use super::*;
use std::collections::BTreeSet;

/// `(pid, parent pid, image)`. An empty image records a PID whose image could
/// not be read (a Windows process that refuses `OpenProcess`, a Linux process
/// whose `exe` link refuses this account, a macOS process `ps` names without a
/// path); it supplies tunnel liveness, never a path pin, and the exclusive
/// usage lock decides removal.
pub type Process = (u32, u32, PathBuf);
#[derive(Clone, Debug)]
pub struct Evidence {
    pub processes: Vec<Process>,
    pub registrations: BTreeSet<PathBuf>,
    pub tunnels: BTreeSet<PathBuf>,
}
pub fn default_tunnel_root() -> PathBuf {
    home().join(".pseudolife-mcp/tunnel")
}
pub fn collect_evidence(layout: &Layout) -> Result<Evidence> {
    let mut processes = process_table()?;
    verify_process_evidence(&mut processes)?;
    let registrations = registrations::pinned(layout, &registrations::find_registrations()?);
    let tunnels = tunnel_runtimes(layout, &default_tunnel_root(), &processes)?;
    Ok(Evidence {
        processes,
        registrations,
        tunnels,
    })
}

fn process_table() -> Result<Vec<Process>> {
    Ok(crate::cli::process_table()
        .map_err(|_| "process table is unreadable; no runtime was removed")?
        .ok_or("this platform has no process table; no runtime was removed")?)
}

/// How often the processes are read again while one shows no image, and the
/// pause before each time: half a second of waiting in all, however many
/// processes there are. A process shows none while it exits, until its memory
/// is freed, which is usually over by the next scan. Measured on 27 December
/// 2026 on an 8-core Linux box: beside 8 shells that start one short process
/// after another, no call in 508 needed more than 6 of the 10. A process with
/// many GB can take longer, and then refuses the removal until the next update.
#[cfg(target_os = "linux")]
const LINUX_SCANS_AGAIN: u32 = 10;
#[cfg(target_os = "linux")]
const LINUX_SCAN_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);

#[cfg(target_os = "linux")]
fn verify_process_evidence(rows: &mut Vec<Process>) -> Result<()> {
    linux_process_images(Path::new("/proc"), rows, || {
        std::thread::sleep(LINUX_SCAN_PAUSE);
        process_table()
    })
}

/// Adds the image of every process of this account under `proc` to `rows`, the
/// process table.
///
/// A process that is just exiting has no image although it is not a zombie
/// yet (issue #2490), so a scan that meets one is made again after `reread`
/// has paused and read the table anew, and refuses only when the last one
/// still meets one. Nothing read before a pause counts after it, because
/// meanwhile a pid can have a new owner, and a process can start or run
/// another image.
#[cfg(target_os = "linux")]
fn linux_process_images(
    proc: &Path,
    rows: &mut Vec<Process>,
    mut reread: impl FnMut() -> Result<Vec<Process>>,
) -> Result<()> {
    for scan in 0..=LINUX_SCANS_AGAIN {
        if scan > 0 {
            *rows = reread()?;
        }
        if let Some(images) = scan_linux_processes(proc)? {
            rows.extend(images);
            return Ok(());
        }
    }
    Err("a live process image is unreadable; no runtime was removed".into())
}

/// One scan; `None` when a process has no image and nothing says it exited.
#[cfg(target_os = "linux")]
fn scan_linux_processes(proc: &Path) -> Result<Option<Vec<Process>>> {
    use std::os::unix::fs::MetadataExt;
    let mut rows = vec![];
    for entry in fs::read_dir(proc).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let path = entry.path();
        let metadata = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Err("process ownership is unreadable; no runtime was removed".into()),
        };
        if metadata.uid() != rustix::process::getuid().as_raw() {
            continue;
        }
        // argv[0] is user-controlled and can omit the executable path. Verify
        // the actual image as well, including native paths containing spaces.
        match fs::read_link(path.join("exe")) {
            Ok(image) => rows.push((pid, 0, image)),
            // A same-account process that made itself non-dumpable (ssh-agent,
            // a browser sandbox) refuses its `exe` link. Like a Windows PID
            // that refuses `OpenProcess`, it keeps its pid for tunnel liveness
            // and the exclusive usage lock decides: a native runtime started
            // from its own directory locks itself before it dispatches and
            // holds the lock until it exits, and no runtime makes itself
            // non-dumpable.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                rows.push((pid, 0, PathBuf::new()));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // `Z` is a zombie. `X` is no proof of an exit: the kernel can
                // show it for a moment when another thread of a live process
                // replaces its first one (`exec`; read from the kernel source,
                // not reproduced), so the next scan decides.
                // Read as bytes: the kernel cuts a long name within a character.
                match fs::read(path.join("stat")) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Ok(stat)
                        if stat
                            .iter()
                            .rposition(|b| *b == b')')
                            .and_then(|name_end| stat[name_end + 1..].trim_ascii_start().first())
                            .is_some_and(|state| *state == b'Z') =>
                    {
                        continue;
                    }
                    _ => return Ok(None),
                }
            }
            Err(_) => {
                return Err("a live process image is unreadable; no runtime was removed".into());
            }
        }
    }
    Ok(Some(rows))
}
#[cfg(windows)]
fn verify_process_evidence(rows: &mut Vec<Process>) -> Result<()> {
    let (pids, completed) = windows_snapshot()?;
    windows_snapshot_evidence(rows, &pids, completed)
}

/// Every `(pid, parent pid)` in a Toolhelp snapshot, and whether the walk
/// completed. A pid the snapshot holds but `OpenProcess` refuses is kept
/// as alive.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn windows_snapshot() -> Result<(Vec<(u32, u32)>, bool)> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
    };
    let mut pids = Vec::new();
    let completed = unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
            return Err("process snapshot is unreadable; no runtime was removed".into());
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            pids.push((entry.th32ProcessID, entry.th32ParentProcessID));
            more = Process32NextW(snapshot, &mut entry);
        }
        let completed = GetLastError() == ERROR_NO_MORE_FILES;
        CloseHandle(snapshot);
        completed
    };
    Ok((pids, completed))
}

#[cfg(any(windows, test))]
fn windows_snapshot_evidence(
    rows: &mut Vec<Process>,
    pids: &[(u32, u32)],
    completed: bool,
) -> Result<()> {
    if !completed || pids.is_empty() {
        return Err("process snapshot is unreadable; no runtime was removed".into());
    }
    if rows.iter().any(|(_, _, image)| !image.is_absolute()) {
        return Err("a readable process image is ambiguous; no runtime was removed".into());
    }
    // Opening system or other-account processes is routinely denied. The
    // exclusive lifetime usage lock, acquired before removal, is authoritative
    // for native launches; an omitted image is not a readable path reference.
    // Retain these PIDs so a live tunnel cannot disappear from the evidence.
    for &(pid, ppid) in pids {
        if !rows.iter().any(|row| row.0 == pid) {
            rows.push((pid, ppid, PathBuf::new()));
        }
    }
    Ok(())
}
#[cfg(target_os = "macos")]
fn verify_process_evidence(rows: &mut Vec<Process>) -> Result<()> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,comm="])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(io_error)?;
    if !output.status.success() {
        return Err("process image table is unreadable; no runtime was removed".into());
    }
    append_macos_process_images(rows, &output.stdout)
}

/// The runtime's file name as macOS ps prints it. The parser is compiled
/// on every host for its tests, and on Windows [`BINARY`] carries `.exe`.
#[cfg(any(target_os = "macos", test))]
const MACOS_BINARY: &str = "pseudolife-mcp";

#[cfg(any(target_os = "macos", test))]
fn append_macos_process_images(rows: &mut Vec<Process>, bytes: &[u8]) -> Result<()> {
    for line in std::str::from_utf8(bytes)
        .map_err(|_| "process image table is not UTF-8")?
        .lines()
    {
        let mut parts = line.trim_start().splitn(2, char::is_whitespace);
        let pid = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or("invalid process identity")?;
        let mut rest = parts
            .next()
            .ok_or("missing process image")?
            .trim_start()
            .splitn(2, char::is_whitespace);
        let ppid = rest
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or("invalid parent process identity")?;
        let image = rest.next().unwrap_or_default().trim_start();
        // `comm` is an absolute image path only for some processes: ps prints
        // a bare name for a process started through PATH (`awk`, `node`), a
        // login shell's "-zsh", a system daemon or driver and a zombie's
        // "<defunct>" (hosted macos-15, 27 November 2026). Such a row keeps
        // its pid for tunnel liveness and the exclusive usage lock decides,
        // since a native runtime started from its own directory locks itself
        // before it dispatches. One that is not (a user's symlink to it found
        // through PATH, another data home) holds no lock, and ps names it by
        // the runtime's own file name, so that name still removes nothing.
        let image = if image.starts_with('/') {
            PathBuf::from(image)
        } else if Path::new(image)
            .file_name()
            .is_some_and(|name| name == MACOS_BINARY)
        {
            return Err(
                "a process names the native runtime without its path; no runtime was removed"
                    .into(),
            );
        } else {
            PathBuf::new()
        };
        rows.push((pid, ppid, image));
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn verify_process_evidence(_: &mut Vec<Process>) -> Result<()> {
    Err("process image inspection is unavailable; no runtime was removed".into())
}

/// One process a tunnel record (`<name>.process.json`) or refresh request
/// names: its pid and, where the record kept them, its image and argv[0].
#[derive(Debug, PartialEq)]
pub(crate) struct RecordProcess<'a> {
    pub pid: u64,
    pub exe: Option<&'a str>,
    pub argv0: Option<&'a str>,
}

/// The processes a tunnel record names: the tunnel itself (`pid`), its
/// supervisor and a refresh request's target. Pruning keeps a runtime while
/// any of these pids is in the process table, so a tunnel an earlier release
/// left running keeps the runtime it runs from.
pub(crate) fn record_processes(record: &Value) -> Vec<RecordProcess<'_>> {
    [Some(record), record.get("supervisor"), record.get("target")]
        .into_iter()
        .flatten()
        .filter_map(|identity| {
            Some(RecordProcess {
                pid: identity.get("pid")?.as_u64()?,
                exe: identity.get("exe").and_then(Value::as_str),
                argv0: identity
                    .get("argv")
                    .and_then(|argv| argv.get(0))
                    .and_then(Value::as_str),
            })
        })
        .collect()
}

/// Pruning's liveness test: any pid the record names is in the process
/// table, whatever image it runs. It over-approximates on purpose (pruning
/// deletes).
pub(crate) fn record_keeps_runtime(record: &Value, processes: &[Process]) -> bool {
    record_processes(record)
        .iter()
        .any(|named| processes.iter().any(|p| u64::from(p.0) == named.pid))
}

pub fn tunnel_runtimes(
    layout: &Layout,
    root: &Path,
    processes: &[Process],
) -> Result<BTreeSet<PathBuf>> {
    let mut pinned = BTreeSet::new();
    crate::credentials::reject_ancestor_redirects(root)
        .map_err(|_| "tunnel directory is redirected or unreadable; no runtime was removed")?;
    match fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() && !redirect(&meta) => {}
        Ok(_) => {
            return Err(
                "tunnel directory is redirected or not a directory; no runtime was removed".into(),
            );
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(pinned),
        Err(_) => return Err("tunnel directory is unreadable; no runtime was removed".into()),
    }
    for entry in
        fs::read_dir(root).map_err(|_| "tunnel directory is unreadable; no runtime was removed")?
    {
        let entry = entry.map_err(io_error)?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or("tunnel record filename is not Unicode")?;
        // Windows opens `dot.PROCESS.JSON` for `dot.process.json`, so case
        // folds there as the retired tunnel commands' own reads did.
        let folded = if cfg!(windows) {
            name.to_ascii_lowercase()
        } else {
            name.to_owned()
        };
        if !folded.ends_with(".process.json") && !folded.ends_with(".reload.json") {
            continue;
        }
        let bytes = crate::board::state::read(&entry.path(), 1024 * 1024)
            .map_err(|_| "tunnel record is unreadable or not owner-only; no runtime was removed")?;
        let record: Value = serde_json::from_slice(&bytes)
            .map_err(|_| "invalid tunnel record; no runtime was removed")?;
        if !record.is_object() {
            return Err("tunnel record is not an object; no runtime was removed".into());
        }
        let ids: Vec<_> = record_processes(&record).iter().map(|p| p.pid).collect();
        if ids.is_empty() && record.get("snapshot").is_some_and(|v| !v.is_null()) {
            return Err("tunnel snapshot has no process identity; no runtime was removed".into());
        }
        let refresh = record.get("refresh").filter(|value| !value.is_null());
        let uncertain_spawn = refresh.is_some()
            && record["native_launch"].is_string()
            && record["spawn_started"] == true
            && record["target"].is_null();
        if !uncertain_spawn && !record_keeps_runtime(&record, processes) {
            continue;
        }
        // Native supervisors may pin a runtime directly. No profile credentials
        // or remote endpoints are read while determining local dependencies.
        if let Some(refresh) = refresh {
            let path = refresh["image"]["path"]
                .as_str()
                .ok_or("native tunnel refresh image is unreadable; no runtime was removed")?;
            if let Some(runtime) = registrations::runtime_path(Path::new(path), layout) {
                pinned.insert(runtime);
            }
        }
        for key in ["executable", "runtime_path", "interpreter"] {
            if let Some(path) = record.get(key).and_then(Value::as_str)
                && let Some(runtime) = registrations::runtime_path(Path::new(path), layout)
            {
                pinned.insert(runtime);
            }
        }
        let Some(snapshot) = record.get("snapshot").filter(|v| !v.is_null()) else {
            continue;
        };
        if !snapshot.is_object() {
            return Err("invalid tunnel snapshot; no runtime was removed".into());
        }
        for key in ["executable", "runtime_path", "interpreter"] {
            if let Some(path) = snapshot.get(key).and_then(Value::as_str)
                && let Some(runtime) = registrations::runtime_path(Path::new(path), layout)
            {
                pinned.insert(runtime);
            }
        }
        let digest = snapshot
            .get("digest")
            .and_then(Value::as_str)
            .filter(|d| valid_digest(d))
            .ok_or("tunnel snapshot has no valid digest; no runtime was removed")?;
        let bridge = root.join(".bridges").join(digest);
        if snapshot.get("kind").and_then(Value::as_str) == Some("native") {
            let bytes = crate::board::state::read(&bridge.join("runtime.json"), 16384)
                .map_err(|_| "native tunnel snapshot is unreadable; no runtime was removed")?;
            let native: Value =
                serde_json::from_slice(&bytes).map_err(|_| "invalid native tunnel snapshot")?;
            let executable = native
                .get("executable")
                .and_then(Value::as_str)
                .ok_or("native tunnel snapshot has no executable")?;
            if let Some(runtime) = registrations::runtime_path(Path::new(executable), layout) {
                pinned.insert(runtime);
            }
        } else {
            // Old Python snapshots remain evidence, never executable code. A
            // bounded literal parser replaces ast.literal_eval without Python.
            let bytes = crate::board::state::read(&bridge.join("launch.py"), 1024 * 1024)
                .map_err(|_| "legacy tunnel snapshot is unreadable; no runtime was removed")?;
            let text =
                std::str::from_utf8(&bytes).map_err(|_| "legacy tunnel snapshot is not UTF-8")?;
            let line = text
                .lines()
                .find_map(|l| l.strip_prefix("sys.path[1:1]="))
                .ok_or("legacy tunnel snapshot has no dependency list; no runtime was removed")?;
            for path in literal_paths(line)? {
                if let Some(runtime) = registrations::runtime_path(Path::new(&path), layout) {
                    pinned.insert(runtime);
                }
            }
        }
    }
    Ok(pinned)
}
fn literal_paths(text: &str) -> Result<Vec<String>> {
    let mut chars = text.trim().chars().peekable();
    let error = "invalid legacy tunnel dependency literal; no runtime was removed";
    if chars.next() != Some('[') {
        return Err(error.into());
    }
    let mut paths = Vec::new();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek() == Some(&']') {
            chars.next();
            break;
        }
        let quote = chars
            .next()
            .filter(|c| *c == '\'' || *c == '"')
            .ok_or(error)?;
        let mut path = String::new();
        loop {
            let c = chars.next().ok_or(error)?;
            if c == quote {
                break;
            }
            if c != '\\' {
                path.push(c);
                continue;
            }
            match chars.next().ok_or(error)? {
                '\\' => path.push('\\'),
                '\'' => path.push('\''),
                '"' => path.push('"'),
                'n' => path.push('\n'),
                'r' => path.push('\r'),
                't' => path.push('\t'),
                escape @ ('x' | 'u' | 'U') => {
                    let n = match escape {
                        'x' => 2,
                        'u' => 4,
                        _ => 8,
                    };
                    let digits: String = chars.by_ref().take(n).collect();
                    if digits.len() != n {
                        return Err(error.into());
                    }
                    path.push(
                        u32::from_str_radix(&digits, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .ok_or(error)?,
                    );
                }
                _ => return Err(error.into()),
            }
        }
        paths.push(path);
        if paths.len() > 4096 {
            return Err(error.into());
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.next() {
            Some(',') => {}
            Some(']') => break,
            _ => return Err(error.into()),
        }
    }
    if chars.any(|c| !c.is_whitespace()) {
        return Err(error.into());
    }
    Ok(paths)
}

/// Call under `UpdateLock`. Evidence collection errors never permit deletion.
/// Only directories with a verified native marker are candidates:
/// legacy Python runtimes and malformed/incomplete directories remain intact.
pub fn remove_unused(layout: &Layout, evidence: Result<Evidence>) -> Value {
    remove_unused_with(layout, evidence, |processes| {
        tunnel_runtimes(layout, &default_tunnel_root(), processes)
    })
}

fn remove_unused_with(
    layout: &Layout,
    evidence: Result<Evidence>,
    recheck_tunnels: impl Fn(&[Process]) -> Result<BTreeSet<PathBuf>>,
) -> Value {
    let mut removed = Vec::new();
    let mut held = Vec::new();
    let mut kept = Vec::new();
    let evidence = match evidence {
        Ok(evidence) => evidence,
        Err(error) => {
            return json!({"removed":[],"held":[],"kept":[],"unverified":[],"error":error});
        }
    };
    let current = current_runtime(layout);
    let running = running_runtime(layout);
    for runtime in list_runtimes(layout) {
        let path = &runtime.path;
        if current
            .as_ref()
            .is_some_and(|r| r.sequence == runtime.sequence)
            || evidence
                .registrations
                .iter()
                .chain(&evidence.tunnels)
                .any(|p| same_path(p, path))
        {
            kept.push(path.clone());
            continue;
        }
        let pids: BTreeSet<_> = evidence
            .processes
            .iter()
            .filter(|(_, _, image)| {
                image.starts_with(path) || same_path(image, &runtime.executable())
            })
            .map(|p| p.0)
            .collect();
        if !pids.is_empty()
            || running
                .as_ref()
                .is_some_and(|r| r.sequence == runtime.sequence)
        {
            held.push(json!({"path":path,"processes":pids.len().max(1)}));
            continue;
        }
        let lock_path = runtime.usage_lock_path();
        let lock = match launch::usage_file(&lock_path) {
            Ok(file) => file,
            Err(_) => {
                kept.push(path.clone());
                continue;
            }
        };
        if lock.try_lock().is_err() {
            held.push(json!({"path":path,"processes":1}));
            continue;
        }
        // Recheck completion and newest selection while holding usage and
        // update locks. A launch cannot select an old directory concurrently.
        if current_runtime(layout).is_some_and(|r| r.sequence == runtime.sequence)
            || read_runtime(path).is_err()
        {
            kept.push(path.clone());
            continue;
        }
        // A refresh can publish an unproven spawn after the initial scan
        // and release its usage pin. Our exclusive pin now fences all new
        // users of this image, so check the current record before removal.
        if recheck_tunnels(&evidence.processes)
            .ok()
            .is_none_or(|paths| paths.iter().any(|p| same_path(p, path)))
        {
            kept.push(path.clone());
            continue;
        }
        let quarantine = layout.root.join(format!(
            "{}.removing-native-{}",
            runtime.name(),
            uuid::Uuid::new_v4()
        ));
        if fs::rename(path, &quarantine).is_err() {
            held.push(json!({"path":path,"processes":0}));
            continue;
        }
        if fs::remove_dir_all(&quarantine).is_err() {
            let restored = fs::rename(&quarantine, path).is_ok();
            held.push(json!({"path":path,"processes":0,"error":if restored {"runtime removal failed; original path restored"} else {"runtime removal failed; quarantined directory retained"}}));
        } else {
            removed.push(path.clone());
        }
    }
    // Old launcher copies may include Python launchers; never delete them as
    // part of the native migration. Reruns can safely leave these tiny files.
    json!({"removed":removed,"held":held,"kept":kept,"unverified":[],"error":null})
}

#[cfg(test)]
#[path = "prune_tests.rs"]
mod tests;
