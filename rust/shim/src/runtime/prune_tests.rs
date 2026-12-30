use super::*;

struct Fixture {
    path: PathBuf,
    layout: Layout,
}

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("native-prune-test-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&path).unwrap();
        let layout = Layout {
            root: path.join("runtimes"),
            launcher: path.join("bin").join(BINARY),
            user_bin: None,
            user_path: false,
        };
        Self { path, layout }
    }

    fn install(&self, version: &str) -> Runtime {
        let source = self.path.join(format!("fixture-{version}"));
        #[cfg(windows)]
        let header = b"MZ".as_slice();
        #[cfg(target_os = "linux")]
        let header = b"\x7fELF".as_slice();
        #[cfg(target_os = "macos")]
        let header = b"\xcf\xfa\xed\xfe".as_slice();
        let mut bytes = header.to_vec();
        bytes.extend_from_slice(version.as_bytes());
        fs::write(&source, bytes).unwrap();
        let _lock = UpdateLock::acquire(&self.layout).unwrap();
        install_binary(&self.layout, version, "fixture", None, &source).unwrap()
    }

    fn prune(&self, evidence: Result<Evidence>) -> Value {
        let _lock = UpdateLock::acquire(&self.layout).unwrap();
        remove_unused_with(&self.layout, evidence, |_| Ok(BTreeSet::new()))
    }

    fn windows_evidence(&self) -> Evidence {
        let mut processes = vec![(42, 1, self.path.join("unrelated-image"))];
        windows_snapshot_evidence(&mut processes, &[(0, 0), (4, 0), (42, 1), (88, 4)], true)
            .unwrap();
        Evidence {
            processes,
            registrations: BTreeSet::new(),
            tunnels: BTreeSet::new(),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn unopenable_windows_system_pids_allow_pruning_an_idle_runtime() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let current = f.install("1.0.1");
    let evidence = f.windows_evidence();
    assert!(
        evidence
            .processes
            .iter()
            .any(|p| p.0 == 88 && p.2.as_os_str().is_empty())
    );
    let report = f.prune(Ok(evidence));
    assert_eq!(report["removed"], json!([old.path]), "{report}");
    assert!(current.path.is_dir());
}

#[test]
fn unopenable_windows_pids_do_not_override_a_live_usage_pin() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let pin = launch::pin(&old).unwrap();
    let report = f.prune(Ok(f.windows_evidence()));
    assert_eq!(report["removed"], json!([]), "{report}");
    assert_eq!(report["held"][0]["path"], json!(old.path));
    assert!(old.path.is_dir());
    drop(pin);
    assert_eq!(
        f.prune(Ok(f.windows_evidence()))["removed"],
        json!([old.path])
    );
}

#[test]
fn readable_direct_launch_still_pins_a_runtime_without_a_usage_lock() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let mut evidence = f.windows_evidence();
    evidence.processes.push((99, 1, old.executable()));
    let report = f.prune(Ok(evidence));
    assert_eq!(report["removed"], json!([]), "{report}");
    assert_eq!(report["held"][0]["processes"], 1);
    assert!(old.path.is_dir());
}

#[test]
fn registration_still_pins_a_runtime_with_unopenable_windows_pids() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let mut evidence = f.windows_evidence();
    evidence.registrations.insert(old.path.clone());
    let report = f.prune(Ok(evidence));
    assert_eq!(report["removed"], json!([]), "{report}");
    assert!(old.path.is_dir());
}

#[test]
fn tunnel_with_an_unopenable_windows_pid_still_pins_its_runtime() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let root = f.path.join("tunnel");
    crate::board::state::private_dir(&root).unwrap();
    crate::board::state::atomic_create(
        &root.join("fixture.process.json"),
        &serde_json::to_vec(&json!({"pid":88,"runtime_path":old.path})).unwrap(),
    )
    .unwrap();
    let mut evidence = f.windows_evidence();
    evidence.tunnels = tunnel_runtimes(&f.layout, &root, &evidence.processes).unwrap();
    assert!(evidence.tunnels.contains(&old.path));
    let report = f.prune(Ok(evidence));
    assert_eq!(report["removed"], json!([]), "{report}");
    assert!(old.path.is_dir());
}

#[test]
fn supervised_refresh_pins_an_image_until_its_child_is_proven_gone() {
    let f = Fixture::new();
    let selected = f.install("1.0.0");
    f.install("1.0.1");
    let root = f.path.join("tunnel");
    crate::board::state::private_dir(&root).unwrap();
    let path = root.join("fixture.process.json");
    let mut record = json!({"native_launch":"generation", "spawn_started":true,
        "supervisor":{"pid":88}, "target":null, "refresh":{"image":{"path":selected.executable()}}});
    let save = |record: &Value| {
        crate::board::state::atomic_write(&path, record.to_string().as_bytes(), None).unwrap()
    };
    save(&record);
    assert!(
        tunnel_runtimes(&f.layout, &root, &[])
            .unwrap()
            .contains(&selected.path)
    );
    record["target"] = json!({"pid":99});
    save(&record);
    assert!(
        tunnel_runtimes(&f.layout, &root, &f.windows_evidence().processes)
            .unwrap()
            .contains(&selected.path)
    );
    assert!(tunnel_runtimes(&f.layout, &root, &[]).unwrap().is_empty());
}

#[test]
fn pruning_rechecks_for_an_uncertain_refresh_under_the_usage_pin() {
    let f = Fixture::new();
    let selected = f.install("1.0.0");
    f.install("1.0.1");
    let root = f.path.join("tunnel");
    crate::board::state::private_dir(&root).unwrap();
    let evidence = f.windows_evidence();
    let _guard = UpdateLock::acquire(&f.layout).unwrap();
    let result = remove_unused_with(&f.layout, Ok(evidence), |processes| {
        let usage = launch::usage_file(&selected.usage_lock_path()).unwrap();
        assert!(matches!(
            usage.try_lock_shared(),
            Err(fs::TryLockError::WouldBlock)
        ));
        let record = json!({"native_launch":"new-generation", "spawn_started":true,
            "supervisor":{"pid":88}, "target":null, "refresh":{"image":{"path":selected.executable()}}});
        crate::board::state::atomic_create(
            &root.join("fixture.process.json"),
            record.to_string().as_bytes(),
        )
        .unwrap();
        tunnel_runtimes(&f.layout, &root, processes)
    });
    assert!(result["removed"].as_array().unwrap().is_empty() && selected.path.is_dir());
}

#[test]
fn readable_ambiguous_windows_image_blocks_pruning() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let mut rows = vec![(42, 1, PathBuf::from("relative/pseudolife-mcp"))];
    let error = windows_snapshot_evidence(&mut rows, &[(42, 1), (88, 4)], true).unwrap_err();
    assert!(error.contains("readable process image is ambiguous"));
    let report = f.prune(Err(error));
    assert_eq!(report["removed"], json!([]), "{report}");
    assert!(old.path.is_dir());
}

#[test]
fn missing_snapshot_and_registration_evidence_block_pruning() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let error = windows_snapshot_evidence(&mut vec![], &[], true).unwrap_err();
    for error in [error, "client configuration could not be read".into()] {
        let report = f.prune(Err(error));
        assert_eq!(report["removed"], json!([]), "{report}");
        assert!(old.path.is_dir());
    }
}

#[test]
fn partial_windows_snapshot_failure_preserves_every_runtime() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let current = f.install("1.0.1");
    let mut rows = vec![(42, 1, f.path.join("unrelated-image"))];
    let before = rows.clone();
    let error = windows_snapshot_evidence(&mut rows, &[(42, 1), (88, 4)], false).unwrap_err();
    assert_eq!(rows, before);
    let report = f.prune(Err(error));
    assert_eq!(report["removed"], json!([]), "{report}");
    assert!(old.path.is_dir());
    assert!(current.path.is_dir());
}

#[test]
fn unopenable_windows_tunnel_pid_does_not_hide_a_missing_bridge() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let root = f.path.join("tunnel");
    crate::board::state::private_dir(&root).unwrap();
    crate::board::state::atomic_create(
        &root.join("fixture.process.json"),
        &serde_json::to_vec(&json!({
            "pid":88,"snapshot":{"kind":"native","digest":"a".repeat(64)}
        }))
        .unwrap(),
    )
    .unwrap();
    let evidence = f.windows_evidence();
    let error = tunnel_runtimes(&f.layout, &root, &evidence.processes).unwrap_err();
    assert!(error.contains("native tunnel snapshot is unreadable"));
    assert_eq!(f.prune(Err(error))["removed"], json!([]));
    assert!(old.path.is_dir());
}

#[test]
fn macos_login_shells_allow_idle_pruning_and_direct_launches_still_pin() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let mut evidence = f.windows_evidence();
    for shell in ["sh", "bash", "zsh", "ksh", "csh", "tcsh", "fish"] {
        append_macos_process_images(
            &mut evidence.processes,
            format!("123 1 -{shell}\n").as_bytes(),
        )
        .unwrap();
    }
    let mut pinned = evidence.clone();
    pinned.processes.push((99, 1, old.executable()));
    assert_eq!(f.prune(Ok(pinned))["removed"], json!([]));
    assert!(old.path.is_dir());
    assert_eq!(f.prune(Ok(evidence))["removed"], json!([old.path]));
}

#[test]
fn a_macos_comm_that_is_not_an_image_path_leaves_removal_to_the_usage_lock() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let mut evidence = f.windows_evidence();
    // Rows a hosted macos-15 runner printed: a daemon, a driver with spaces,
    // PATH-started tools of this account and a zombie.
    append_macos_process_images(
        &mut evidence.processes,
        b"   93     1 endpointsecurityd\n  248     1 Core Audio Driver (NullAudio.driver)\n  929   927 sudo\n 1288  1281 awk\n 1292  1290 <defunct>\n 1300     1 -zsh/unknown\n 1301     1 pseudolife-mcp-helper\n",
    )
    .unwrap();
    for pid in [93, 248, 929, 1288, 1292, 1300, 1301] {
        assert!(
            evidence
                .processes
                .iter()
                .any(|p| p.0 == pid && p.2.as_os_str().is_empty()),
            "{pid}: {:?}",
            evidence.processes
        );
    }
    let pin = launch::pin(&old).unwrap();
    let report = f.prune(Ok(evidence.clone()));
    assert_eq!(report["removed"], json!([]), "{report}");
    assert_eq!(report["held"][0]["path"], json!(old.path), "{report}");
    drop(pin);
    assert_eq!(f.prune(Ok(evidence))["removed"], json!([old.path]));
}

#[test]
fn a_malformed_macos_process_row_still_blocks_pruning() {
    for line in ["", "x 1 /bin/zsh", "123 /bin/zsh", "123 y /bin/zsh"] {
        assert!(
            append_macos_process_images(&mut vec![], format!("{line}\n").as_bytes()).is_err(),
            "{line:?}"
        );
    }
}

/// The macOS parser's runtime name is the one a unix build installs.
#[cfg(unix)]
#[test]
fn the_macos_runtime_name_is_the_unix_binary() {
    assert_eq!(MACOS_BINARY, BINARY);
}

/// A runtime that runs without its usage lock (a user's symlink to it found
/// through PATH, another data home) shows as the runtime's bare file name, so
/// that name, and only that name, still removes nothing.
#[test]
fn a_macos_process_named_like_the_runtime_without_a_path_blocks_pruning() {
    for line in [
        "123 1 pseudolife-mcp",
        "123 1 relative/pseudolife-mcp",
        "123 1 ./pseudolife-mcp",
    ] {
        assert!(
            append_macos_process_images(&mut vec![], format!("{line}\n").as_bytes()).is_err(),
            "{line:?}"
        );
    }
    let mut rows = vec![];
    append_macos_process_images(
        &mut rows,
        b"123 1 /Applications/runtime with spaces/pseudolife-mcp\n",
    )
    .unwrap();
    assert_eq!(
        rows[0].2,
        PathBuf::from("/Applications/runtime with spaces/pseudolife-mcp")
    );
}

#[cfg(windows)]
#[test]
fn a_record_whose_name_differs_only_in_case_still_pins_its_runtime() {
    // Windows opens `fixture.PROCESS.JSON` for `fixture.process.json`, and
    // `tunnel status` reads it as the profile's record: pruning reads it too.
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let root = f.path.join("tunnel");
    crate::board::state::private_dir(&root).unwrap();
    crate::board::state::atomic_create(
        &root.join("fixture.PROCESS.JSON"),
        &serde_json::to_vec(&json!({"pid":88,"runtime_path":old.path})).unwrap(),
    )
    .unwrap();
    let evidence = f.windows_evidence();
    let pinned = tunnel_runtimes(&f.layout, &root, &evidence.processes).unwrap();
    assert!(pinned.contains(&old.path), "{pinned:?}");
}

/// Set by [`linux_nondumpable_child`]'s parent: run as the helper process.
#[cfg(target_os = "linux")]
const NONDUMPABLE_CHILD: &str = "PSEUDOLIFE_PRUNE_TEST_NONDUMPABLE_CHILD";

/// The helper half of the non-dumpable tests: a same-account process that
/// makes itself non-dumpable, as ssh-agent does, says so on stdout and waits
/// for its parent to close stdin. A no-op in an ordinary test run.
#[cfg(target_os = "linux")]
#[test]
fn linux_nondumpable_child() {
    if std::env::var_os(NONDUMPABLE_CHILD).is_none() {
        return;
    }
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable).unwrap();
    println!("{NONDUMPABLE_READY}");
    let _ = io::Read::read(&mut io::stdin(), &mut [0u8; 1]);
}

/// What [`linux_nondumpable_child`] prints once it is non-dumpable.
#[cfg(target_os = "linux")]
const NONDUMPABLE_READY: &str = "pseudolife-prune-test-nondumpable-ready";

/// A same-account non-dumpable process whose `exe` link refuses this account,
/// stopped and reaped on drop.
#[cfg(target_os = "linux")]
struct Nondumpable(std::process::Child);

#[cfg(target_os = "linux")]
impl Nondumpable {
    /// The helper, or `None` where this account may read a non-dumpable
    /// process's `exe` link anyway (root, or `CAP_SYS_PTRACE`), so the case
    /// under test cannot arise here.
    fn spawn() -> Option<Self> {
        use std::io::BufRead;
        let mut child = Self(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runtime::prune::tests::linux_nondumpable_child",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env(NONDUMPABLE_CHILD, "1")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = child.0.stdout.take().unwrap();
        // libtest prints the helper's `test <name> ... ` on the marker's own
        // line, so the marker is found within a line; a reader thread keeps a
        // helper that never prints it from hanging the test.
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let ready = io::BufReader::new(stdout)
                .lines()
                .map_while(std::result::Result::ok)
                .any(|line| line.contains(NONDUMPABLE_READY));
            let _ = ready_tx.send(ready);
        });
        let ready = ready_rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap_or(false);
        assert!(ready, "the helper never said it became non-dumpable");
        let exe = Path::new("/proc").join(child.pid().to_string()).join("exe");
        match fs::read_link(&exe) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Some(child),
            other => {
                eprintln!(
                    "skipped: this account reads a non-dumpable process's exe link ({other:?})"
                );
                None
            }
        }
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

/// The live table as pruning reads it, other tests' exiting children included.
#[cfg(target_os = "linux")]
fn live_linux_rows() -> Result<Vec<Process>> {
    let mut rows = vec![];
    verify_process_evidence(&mut rows).map(|()| rows)
}

#[cfg(target_os = "linux")]
impl Drop for Nondumpable {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_nondumpable_linux_process_is_liveness_evidence_not_a_refusal() {
    let Some(child) = Nondumpable::spawn() else {
        return;
    };
    let rows = live_linux_rows().expect("a non-dumpable process must not stop pruning");
    assert!(
        rows.iter()
            .any(|(pid, _, image)| *pid == child.pid() && image.as_os_str().is_empty()),
        "the non-dumpable pid is kept, with no image: {rows:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_nondumpable_linux_process_leaves_removal_to_the_usage_lock() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let current = f.install("1.0.1");
    let Some(_child) = Nondumpable::spawn() else {
        return;
    };
    let evidence = || Evidence {
        processes: live_linux_rows().unwrap(),
        registrations: BTreeSet::new(),
        tunnels: BTreeSet::new(),
    };
    let pin = launch::pin(&old).unwrap();
    let report = f.prune(Ok(evidence()));
    assert_eq!(report["removed"], json!([]), "{report}");
    assert_eq!(report["held"][0]["path"], json!(old.path), "{report}");
    assert!(old.path.is_dir());
    drop(pin);
    let report = f.prune(Ok(evidence()));
    assert_eq!(report["removed"], json!([old.path]), "{report}");
    assert!(current.path.is_dir());
}

/// A `/proc` of plain files, read by the real scan. A test changes it in the
/// pause between two scans, as the kernel does.
#[cfg(target_os = "linux")]
struct FakeProc(PathBuf);

#[cfg(target_os = "linux")]
impl FakeProc {
    fn new(f: &Fixture) -> Self {
        let path = f.path.join("proc");
        fs::create_dir(&path).unwrap();
        // Not a process, and never read as one.
        fs::create_dir(path.join("self")).unwrap();
        Self(path)
    }

    /// The process `pid` in `state`, with `image` or, as while it exits, none.
    fn set(&self, pid: u32, state: char, image: Option<&Path>) {
        self.remove(pid);
        let path = self.0.join(pid.to_string());
        fs::create_dir(&path).unwrap();
        fs::write(
            path.join("stat"),
            format!("{pid} (a name) R) {state} 1 2 3"),
        )
        .unwrap();
        if let Some(image) = image {
            std::os::unix::fs::symlink(image, path.join("exe")).unwrap();
        }
    }

    fn remove(&self, pid: u32) {
        let path = self.0.join(pid.to_string());
        if path.is_symlink() {
            fs::remove_file(&path).unwrap();
        } else if path.exists() {
            fs::remove_dir_all(&path).unwrap();
        }
    }

    /// The scan's answer and how often it paused; `change` runs in each pause,
    /// with the number of that pause.
    fn scan(&self, change: impl Fn(u32)) -> (Result<Vec<Process>>, u32) {
        let mut pauses = 0;
        let mut rows = vec![];
        let result = linux_process_images(&self.0, &mut rows, || {
            pauses += 1;
            change(pauses);
            Ok(vec![])
        });
        (result.map(|()| rows), pauses)
    }
}

#[cfg(target_os = "linux")]
fn only_processes(processes: Vec<Process>) -> Result<Evidence> {
    Ok(Evidence {
        processes,
        registrations: BTreeSet::new(),
        tunnels: BTreeSet::new(),
    })
}

#[cfg(target_os = "linux")]
#[test]
fn a_linux_process_that_exits_during_the_scan_does_not_stop_pruning() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let proc = FakeProc::new(&f);
    let image = Path::new("/usr/bin/unrelated");
    type End<'a> = (&'a str, &'a dyn Fn());
    let ends: [End; 2] = [
        ("gone", &|| proc.remove(7)),
        ("a zombie", &|| proc.set(7, 'Z', None)),
    ];
    for (state, (end, exit)) in ['R', 'X'].into_iter().flat_map(|s| ends.map(|e| (s, e))) {
        proc.set(5, 'S', Some(image));
        proc.set(7, state, None);
        // The image is missing in the first two scans.
        let (rows, pauses) = proc.scan(|pause| {
            if pause == 2 {
                exit();
            }
        });
        assert_eq!(rows.unwrap(), [(5, 0, image.to_owned())], "{state} {end}");
        assert_eq!(pauses, 2, "{state} {end}");
    }
    // One that has exited already needs no second scan.
    proc.set(7, 'Z', None);
    let (rows, pauses) = proc.scan(|_| ());
    assert_eq!((rows.unwrap().len(), pauses), (1, 0));
    // The kernel cuts a name at 15 bytes, here within its last character.
    fs::write(proc.0.join("7/stat"), b"7 (fifteen bytes \xc3) Z 1 2 3").unwrap();
    let (rows, pauses) = proc.scan(|_| ());
    assert_eq!((rows.unwrap().len(), pauses), (1, 0));
    let report = f.prune(proc.scan(|_| ()).0.and_then(only_processes));
    assert_eq!(report["removed"], json!([old.path]), "{report}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_linux_image_that_stays_unreadable_still_blocks_pruning() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let proc = FakeProc::new(&f);
    // One bound for the whole scan, however many processes have no image.
    for pid in 1..=40 {
        proc.set(pid, ['R', 'S', 'D', 'X'][pid as usize % 4], None);
    }
    let (rows, pauses) = proc.scan(|_| ());
    assert_eq!(pauses, LINUX_SCANS_AGAIN);
    assert!(LINUX_SCAN_PAUSE * LINUX_SCANS_AGAIN <= std::time::Duration::from_millis(500));
    let report = f.prune(rows.and_then(only_processes));
    assert_eq!(
        report["error"],
        json!("a live process image is unreadable; no runtime was removed")
    );
    assert_eq!(report["removed"], json!([]), "{report}");
    assert!(old.path.is_dir());
    // Nor does a state that cannot be read say that the process has exited.
    for pid in 1..=40 {
        proc.remove(pid);
    }
    for stat in ["", "7 (cut off"] {
        proc.set(7, 'Z', None);
        fs::write(proc.0.join("7/stat"), stat).unwrap();
        assert!(proc.scan(|_| ()).0.is_err(), "{stat:?}");
    }
    proc.set(7, 'Z', None);
    fs::remove_file(proc.0.join("7/stat")).unwrap();
    fs::create_dir(proc.0.join("7/stat")).unwrap();
    assert!(proc.scan(|_| ()).0.is_err(), "an unreadable stat");
}

#[cfg(target_os = "linux")]
#[test]
fn a_linux_pid_reused_during_the_scan_is_read_as_the_new_process() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let proc = FakeProc::new(&f);
    // The new owner of the number runs from the old runtime.
    proc.set(7, 'R', None);
    let (rows, _) = proc.scan(|_| proc.set(7, 'S', Some(&old.executable())));
    let report = f.prune(rows.and_then(only_processes));
    assert_eq!(report["removed"], json!([]), "{report}");
    assert_eq!(report["held"][0]["path"], json!(old.path), "{report}");
    assert!(old.path.is_dir());
    // One that is exiting itself starts from nothing too.
    proc.set(7, 'R', None);
    let (rows, _) = proc.scan(|pause| match pause {
        1 => proc.set(7, 'D', None),
        _ => proc.set(7, 'S', Some(&old.executable())),
    });
    assert_eq!(rows.unwrap(), [(7, 0, old.executable())]);
    // `X` can be a live process whose other thread is running a new image.
    proc.set(7, 'X', None);
    let (rows, _) = proc.scan(|_| proc.set(7, 'S', Some(&old.executable())));
    assert_eq!(rows.unwrap(), [(7, 0, old.executable())]);
    // Another account's process is no evidence, as in a first scan. The first
    // process belongs to root, except where the tests run in their own container.
    let first = Path::new("/proc/1");
    let ours = rustix::process::getuid().as_raw();
    if fs::metadata(first).is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == ours) {
        return;
    }
    proc.set(7, 'R', None);
    let (rows, _) = proc.scan(|_| {
        proc.remove(7);
        std::os::unix::fs::symlink(first, proc.0.join("7")).unwrap();
    });
    assert_eq!(rows.unwrap(), []);
}

#[cfg(target_os = "linux")]
#[test]
fn a_linux_runtime_started_while_the_scan_waits_is_evidence() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let proc = FakeProc::new(&f);
    // In the first scan 5 runs another program, 7 has exited and 9 is not
    // there. That scan ends at `exiting`, and file systems list a directory by
    // name, by age or by a hash, so names from both sides and of both ages let
    // some of these scans read 5 and 7 before it (a hash can rarely miss).
    for (pid, exiting) in [5, 7, 9]
        .into_iter()
        .flat_map(|pid| (10..22).chain(80..92).map(move |exiting| (pid, exiting)))
    {
        let older = exiting % 2 == 0;
        if older {
            proc.set(exiting, 'R', None);
        }
        proc.set(5, 'S', Some(Path::new("/bin/sh")));
        proc.set(7, 'Z', None);
        proc.remove(9);
        if !older {
            proc.set(exiting, 'R', None);
        }
        let (rows, _) = proc.scan(|_| {
            proc.remove(exiting);
            proc.set(pid, 'S', Some(&old.executable()));
        });
        let report = f.prune(rows.and_then(only_processes));
        assert_eq!(report["removed"], json!([]), "{pid}: {report}");
        assert_eq!(
            report["held"][0]["path"],
            json!(old.path),
            "{pid}: {report}"
        );
    }
}

/// Only the table shows another account's processes, so it is read again too.
#[cfg(target_os = "linux")]
#[test]
fn the_linux_process_table_is_read_again_after_a_pause() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let proc = FakeProc::new(&f);
    proc.set(7, 'R', None);
    let mut rows = vec![(3, 1, PathBuf::from("/bin/gone"))];
    linux_process_images(&proc.0, &mut rows, || {
        proc.set(7, 'Z', None);
        Ok(vec![(4, 1, old.executable())])
    })
    .unwrap();
    assert_eq!(rows, [(4, 1, old.executable())]);
    let report = f.prune(only_processes(rows));
    assert_eq!(report["held"][0]["path"], json!(old.path), "{report}");
    // A table that cannot be read refuses, as at the start.
    proc.set(7, 'R', None);
    let refused = linux_process_images(&proc.0, &mut vec![], || {
        proc.set(7, 'Z', None);
        Err("unreadable".into())
    });
    assert!(refused.is_err());
}

/// The live table of this Mac, as `ps` prints it to this account, is
/// evidence pruning can act on: no row of an ordinary host refuses it.
#[cfg(target_os = "macos")]
#[test]
fn the_live_macos_process_table_is_pruning_evidence() {
    let output = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,comm="])
        .output()
        .unwrap();
    let mut rows = vec![];
    let verdict = verify_process_evidence(&mut rows);
    let refused: Vec<_> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| {
            append_macos_process_images(&mut vec![], format!("{line}\n").as_bytes()).is_err()
        })
        .map(str::to_owned)
        .collect();
    assert!(
        verdict.is_ok(),
        "{verdict:?}; rows it refuses: {refused:#?}"
    );
}

/// Gemini CLI has two settings files when `GEMINI_CLI_HOME` is set: the one
/// under it and the one in the home folder, which it reads without it. Both
/// come from the environment, so this test runs itself in a process of its own
/// for each case.
#[test]
fn a_runtime_that_either_gemini_settings_file_names_is_kept() {
    if let Ok(case) = std::env::var("PSEUDOLIFE_PRUNE_CASE") {
        return check_gemini_settings(&case);
    }
    for case in ["neither", "home", "other", "home broken", "other broken"] {
        let f = Fixture::new();
        let home = f.path.join("home");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runtime::prune::tests::a_runtime_that_either_gemini_settings_file_names_is_kept",
                "--nocapture",
            ])
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("LOCALAPPDATA", &home)
            .env("APPDATA", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("CODEX_HOME", &home)
            .env("CLAUDE_CONFIG_DIR", &home)
            .env("GEMINI_CLI_HOME", f.path.join("other"))
            .env("PSEUDOLIFE_PRUNE_CASE", case)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && text.contains("1 passed"),
            "{case}: {text}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn check_gemini_settings(case: &str) {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let current = f.install("1.0.1");
    let entry = |command: PathBuf| {
        json!({"mcpServers": {registrations::SERVER: {"command": command}}}).to_string()
    };
    for (file, variable) in [("home", "HOME"), ("other", "GEMINI_CLI_HOME")] {
        let folder = PathBuf::from(std::env::var_os(variable).unwrap()).join(".gemini");
        fs::create_dir_all(&folder).unwrap();
        let text = if case == file {
            entry(old.executable())
        } else if case.strip_suffix(" broken") == Some(file) {
            "{\"mcpServers\": ".into()
        } else {
            entry(f.layout.launcher.clone())
        };
        fs::write(folder.join("settings.json"), text).unwrap();
    }
    let evidence = registrations::find_registrations().map(|found| Evidence {
        registrations: registrations::pinned(&f.layout, &found),
        ..f.windows_evidence()
    });
    let report = f.prune(evidence);
    let expected = if case == "neither" {
        json!([old.path])
    } else {
        json!([])
    };
    assert_eq!(report["removed"], expected, "{case}: {report}");
    assert_eq!(old.path.is_dir(), case != "neither", "{case}");
    assert!(current.path.is_dir());
}
