use super::*;
use std::collections::BTreeSet;

struct Fixture {
    path: PathBuf,
    layout: Layout,
}
impl Fixture {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("native-runtime-test-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&path).unwrap();
        let layout = Layout {
            root: path.join("runtimes"),
            launcher: path.join("bin").join(BINARY),
            user_bin: None,
            user_path: false,
        };
        Self { path, layout }
    }
    fn binary(&self, version: &str) -> PathBuf {
        let path = self.path.join(format!("fixture-{version}"));
        #[cfg(windows)]
        let header = b"MZ".as_slice();
        #[cfg(target_os = "linux")]
        let header = b"\x7fELF".as_slice();
        #[cfg(target_os = "macos")]
        let header = b"\xcf\xfa\xed\xfe".as_slice();
        let mut bytes = header.to_vec();
        bytes.extend_from_slice(version.as_bytes());
        fs::write(&path, bytes).unwrap();
        path
    }
    fn install(&self, version: &str) -> Runtime {
        let _lock = UpdateLock::acquire(&self.layout).unwrap();
        install_binary(
            &self.layout,
            version,
            &format!("pseudolife-mcp=={version}"),
            None,
            &self.binary(version),
        )
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
fn evidence() -> Evidence {
    Evidence {
        processes: vec![],
        registrations: BTreeSet::new(),
        tunnels: BTreeSet::new(),
    }
}

#[test]
fn incomplete_and_forged_markers_never_select() {
    let f = Fixture::new();
    let first = f.install("1.0.0");
    let half = f.layout.root.join("000002");
    fs::create_dir(&half).unwrap();
    fs::write(half.join(BINARY), b"incomplete").unwrap();
    assert_eq!(current_runtime(&f.layout).unwrap().sequence, 1);
    crate::board::state::atomic_create(
        &half.join(MARKER),
        br#"{"version":"999.0.0","kind":"native"}"#,
    )
    .unwrap();
    assert_eq!(current_runtime(&f.layout).unwrap().sequence, 1);
    let mut forged = first.marker.clone();
    forged.binary_sha256 = "0".repeat(64);
    crate::board::state::atomic_write(
        &first.path.join(MARKER),
        &serde_json::to_vec(&forged).unwrap(),
        None,
    )
    .unwrap();
    assert!(current_runtime(&f.layout).is_none());
}
#[test]
fn marker_cannot_select_a_modified_binary() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let new = f.install("1.0.1");
    fs::write(new.executable(), b"changed after install").unwrap();
    assert_eq!(current_runtime(&f.layout).unwrap().sequence, old.sequence);
    let (selected, _pin) = launch::select_pin_with(&f.layout, launch::pin).unwrap();
    assert_eq!(selected.sequence, old.sequence);
}
#[test]
fn legacy_python_runtime_is_never_selected_or_deleted() {
    let f = Fixture::new();
    let native = f.install("1.0.0");
    let legacy = f.layout.root.join("999999");
    fs::create_dir(&legacy).unwrap();
    crate::board::state::atomic_create(
        &legacy.join(MARKER),
        br#"{"version":"9.0.0","base_interpreter":"python"}"#,
    )
    .unwrap();
    assert_eq!(
        current_runtime(&f.layout).unwrap().sequence,
        native.sequence
    );
    remove_unused(&f.layout, Ok(evidence()));
    assert!(legacy.is_dir());
}
#[test]
fn a_checkout_build_runs_in_the_checkout_so_cargo_reads_its_config() {
    // `update -All` may start from any directory; Cargo reads the checkout's
    // `.cargo/config.toml` (aws-lc without CPU-jitter entropy, #1688) only
    // when it runs inside the checkout.
    let repo = Path::new("checkout-root");
    let command = install::checkout_build_command(Path::new("cargo"), repo, Path::new("scratch"));
    assert_eq!(command.get_current_dir(), Some(repo));
    let manifest = repo.join("rust/Cargo.toml");
    assert!(command.get_args().any(|arg| arg == manifest.as_os_str()));
}
#[test]
fn install_is_side_by_side_and_skips_incomplete_sequence() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    fs::create_dir(f.layout.root.join("000009")).unwrap();
    let new = f.install("1.0.1");
    assert_eq!(new.sequence, 10);
    assert!(old.executable().is_file());
    assert_eq!(current_runtime(&f.layout).unwrap().sequence, 10);
}
#[test]
fn invalid_archive_checksum_changes_no_runtime_or_launcher() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let launcher = fs::read(&f.layout.launcher).unwrap();
    let name = install::archive_name("1.0.1").unwrap();
    let error = install_archive(
        &f.layout,
        "1.0.1",
        "pseudolife-mcp==1.0.1",
        b"wrong archive",
        &format!("{}  {name}\n", "0".repeat(64)),
    )
    .unwrap_err();
    assert!(error.contains("checksum mismatch"));
    assert_eq!(fs::read(&f.layout.launcher).unwrap(), launcher);
    assert_eq!(current_runtime(&f.layout).unwrap().sequence, old.sequence);
}
#[test]
fn checksums_require_exact_lowercase_unique_asset_record() {
    let name = install::archive_name("1.2.3").unwrap();
    assert!(install::checksum(&format!("{}  {name}\n", "A".repeat(64)), &name).is_err());
    let line = format!("{}  {name}\n", "a".repeat(64));
    assert!(install::checksum(&format!("{line}{line}"), &name).is_err());
    assert!(install::checksum(&line, "other.tar.gz").is_err());
    assert_eq!(install::checksum(&line, &name).unwrap(), "a".repeat(64));
}
#[test]
fn checksums_take_both_standard_record_forms_and_nothing_looser() {
    // `sha256sum` under Git Bash writes the binary-mode form, `<digest> *<name>`.
    let name = install::archive_name("1.2.3").unwrap();
    let digest = "b".repeat(64);
    assert_eq!(
        install::checksum(&format!("{digest} *{name}\n"), &name).unwrap(),
        digest
    );
    assert_eq!(
        install::checksum(&format!("{digest}  {name}\n"), &name).unwrap(),
        digest
    );
    for separator in [" ", "\t", "   ", " * ", "  *", "**"] {
        assert!(
            install::checksum(&format!("{digest}{separator}{name}\n"), &name).is_err(),
            "{separator:?}"
        );
    }
}
#[test]
fn dropped_activation_restores_old_launcher() {
    let f = Fixture::new();
    f.install("1.0.0");
    let before = fs::read(&f.layout.launcher).unwrap();
    {
        let _activation = install::activate_launcher(&f.layout, &f.binary("1.0.1")).unwrap();
        assert_ne!(fs::read(&f.layout.launcher).unwrap(), before);
    }
    assert_eq!(fs::read(&f.layout.launcher).unwrap(), before);
    assert_eq!(current_runtime(&f.layout).unwrap().version, "1.0.0");
}
#[test]
fn only_a_native_launcher_without_the_python_record_is_native() {
    // The update's autostart report names the stable launcher in its
    // command only when this holds.
    let f = Fixture::new();
    assert!(!super::launcher_is_native(&f.layout), "no launcher");
    fs::create_dir_all(f.layout.launcher.parent().unwrap()).unwrap();
    fs::write(&f.layout.launcher, b"#!/bin/sh\nexec python\n").unwrap();
    assert!(!super::launcher_is_native(&f.layout), "a script launcher");
    fs::remove_file(&f.layout.launcher).unwrap();
    install::activate_launcher(&f.layout, &f.binary("1.0.1"))
        .unwrap()
        .commit();
    assert!(super::launcher_is_native(&f.layout));
    fs::write(install::python_launcher_record(&f.layout), b"{}").unwrap();
    assert!(
        !super::launcher_is_native(&f.layout),
        "the Python client's record"
    );
}

#[test]
fn only_another_clients_launcher_is_foreign() {
    // The update asks about extractor autostarts unless the launcher is
    // foreign; a missing one is not, since the runtime install restores it.
    let f = Fixture::new();
    assert!(!super::launcher_is_foreign(&f.layout), "no launcher");
    install::activate_launcher(&f.layout, &f.binary("1.0.1"))
        .unwrap()
        .commit();
    assert!(!super::launcher_is_foreign(&f.layout), "this client's");
    fs::write(install::python_launcher_record(&f.layout), b"{}").unwrap();
    assert!(super::launcher_is_foreign(&f.layout), "the Python record");
    fs::remove_file(install::python_launcher_record(&f.layout)).unwrap();
    fs::write(&f.layout.launcher, b"#!/bin/sh\nexec python\n").unwrap();
    assert!(super::launcher_is_foreign(&f.layout), "a script launcher");
}

#[test]
fn activation_invalidates_python_launcher_record_and_restores_it_on_rollback() {
    let f = Fixture::new();
    f.install("1.0.0");
    let mut record = f.layout.launcher.as_os_str().to_os_string();
    record.push(".json");
    let record = PathBuf::from(record);
    let cached = br#"{"root":"legacy","base_interpreter":"python","selector_sha256":"old"}"#;
    fs::write(&record, cached).unwrap();
    {
        let _activation = install::activate_launcher(&f.layout, &f.binary("1.0.1")).unwrap();
        assert!(
            !record.exists(),
            "Python must not mistake a native launcher for its cached stub"
        );
    }
    assert_eq!(fs::read(&record).unwrap(), cached);
    f.install("1.0.1");
    assert!(!record.exists());
    assert!(
        fs::read_dir(f.layout.launcher.parent().unwrap())
            .unwrap()
            .all(|e| {
                !e.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".old-native-")
            })
    );
}

#[test]
fn committed_activation_removes_displaced_launcher_copy() {
    let f = Fixture::new();
    f.install("1.0.0");
    f.install("1.0.1");
    assert_eq!(
        fs::read_dir(f.layout.launcher.parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}
#[test]
fn failed_activation_publishes_no_completion_marker() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let mut broken = f.layout.clone();
    broken.launcher = f.path.join("occupied");
    fs::create_dir(&broken.launcher).unwrap();
    assert!(install_binary(&broken, "1.0.1", "fixture", None, &f.binary("1.0.1")).is_err());
    assert_eq!(current_runtime(&f.layout).unwrap().sequence, old.sequence);
    assert!(!f.layout.root.join("000002").exists());
}
#[test]
fn unknown_process_registration_or_tunnel_evidence_prunes_nothing() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    for reason in [
        "process table unreadable",
        "registration unreadable",
        "tunnel snapshot unreadable",
    ] {
        let report = remove_unused(&f.layout, Err(reason.into()));
        assert_eq!(report["removed"], json!([]));
        assert_eq!(report["error"], reason);
        assert!(old.path.is_dir());
    }
}
#[test]
fn running_registered_and_tunnel_pins_survive_until_idle() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let new = f.install("1.0.1");
    let mut e = evidence();
    e.processes.push((42, 1, old.executable()));
    assert_eq!(remove_unused(&f.layout, Ok(e))["held"][0]["processes"], 1);
    let mut e = evidence();
    e.registrations.insert(old.path.clone());
    remove_unused(&f.layout, Ok(e));
    assert!(old.path.is_dir());
    let mut e = evidence();
    e.tunnels.insert(old.path.clone());
    remove_unused(&f.layout, Ok(e));
    assert!(old.path.is_dir());
    let report = remove_unused(&f.layout, Ok(evidence()));
    assert_eq!(report["removed"], json!([old.path]), "{report}");
    assert!(new.path.is_dir());
}
#[test]
fn usage_lock_protects_runtime_even_with_stale_process_evidence() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let lock = crate::board::state::create(&old.usage_lock_path()).unwrap();
    lock.file.lock_shared().unwrap();
    assert!(
        remove_unused(&f.layout, Ok(evidence()))["removed"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(old.path.is_dir());
    drop(lock);
    let report = remove_unused(&f.layout, Ok(evidence()));
    assert_eq!(report["removed"], json!([old.path]), "{report}");
}
#[test]
fn update_lock_excludes_competing_installers_and_recovers_on_drop() {
    let f = Fixture::new();
    let lock = UpdateLock::acquire(&f.layout).unwrap();
    assert!(UpdateLock::acquire(&f.layout).is_err());
    drop(lock);
    assert!(UpdateLock::acquire(&f.layout).is_ok());
}
#[test]
fn legacy_frozen_bridge_pins_its_runtime_and_malformed_evidence_refuses() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    f.install("1.0.1");
    let root = f.path.join("tunnel");
    let digest = "a".repeat(64);
    let bridge = root.join(".bridges").join(&digest);
    crate::board::state::private_dir(&bridge).unwrap();
    let dependency = old.path.join("lib/site-packages");
    let line = format!(
        "sys.path[1:1]=[{}]\n",
        serde_json::to_string(&dependency).unwrap()
    );
    crate::board::state::atomic_create(&bridge.join("launch.py"), line.as_bytes()).unwrap();
    let record = json!({"pid":42,"snapshot":{"digest":digest,"interpreter":"legacy"}});
    crate::board::state::atomic_create(
        &root.join("fixture.process.json"),
        &serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    assert!(
        prune::tunnel_runtimes(&f.layout, &root, &[(42, 1, f.path.join("other"))])
            .unwrap()
            .contains(&old.path)
    );
    assert!(
        prune::tunnel_runtimes(&f.layout, &root, &[])
            .unwrap()
            .is_empty()
    );
    crate::board::state::atomic_write(
        &bridge.join("launch.py"),
        b"sys.path[1:1]=__import__('os')",
        None,
    )
    .unwrap();
    assert!(prune::tunnel_runtimes(&f.layout, &root, &[(42, 1, f.path.join("other"))]).is_err());
}
#[test]
fn registration_edit_preserves_unicode_unrelated_data_and_module_tail() {
    let f = Fixture::new();
    let path = f.path.join("client.json");
    let before = json!({"theme":"日本語","mcpServers":{"other":{"command":"other"},registrations::SERVER:{"command":f.layout.root.join("000001/python"),"args":["-m","pseudolife_memory.cli","channel"],"cwd":"old","env":{"PSEUDOLIFE_MCP_NO_SPAWN":"1","fixture":"unchanged"}}}});
    crate::board::state::atomic_create(&path, &serde_json::to_vec(&before).unwrap()).unwrap();
    let r = registrations::Registration {
        client: "gemini".into(),
        file: path.clone(),
        key: registrations::SERVER.into(),
        command: f.layout.root.join("000001/python").to_string_lossy().into(),
        args: vec![
            "-m".into(),
            "pseudolife_memory.cli".into(),
            "channel".into(),
        ],
        cwd: Some("old".into()),
        env: before["mcpServers"][registrations::SERVER]["env"].clone(),
    };
    let report = registrations::migrate(&r, &f.layout);
    assert_eq!(report["state"], "migrated");
    let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(after["theme"], before["theme"]);
    assert_eq!(after["mcpServers"]["other"], before["mcpServers"]["other"]);
    assert_eq!(
        after["mcpServers"][registrations::SERVER]["args"],
        json!(["channel"])
    );
    assert_eq!(
        after["mcpServers"][registrations::SERVER]["env"],
        before["mcpServers"][registrations::SERVER]["env"]
    );
    assert!(
        !after["mcpServers"][registrations::SERVER]
            .as_object()
            .unwrap()
            .contains_key("cwd")
    );
}
#[test]
fn changed_registration_fields_are_not_overwritten_by_a_stale_discovery() {
    let f = Fixture::new();
    for client in ["gemini", "codex"] {
        for field in ["command", "args", "cwd", "env"] {
            let path = f.path.join(format!("{client}-{field}.config"));
            let old =
                json!({"command":"old", "args":["shim"], "cwd":"old", "env":{"setting":"old"}});
            let mut new = old.clone();
            new[field] = match field {
                "args" => json!(["channel"]),
                "env" => json!({"setting":"new"}),
                _ => json!("new"),
            };
            let bytes = if client == "codex" {
                format!("[mcp_servers.pseudolife-memory]\ncommand = {}\nargs = {}\ncwd = {}\n[mcp_servers.pseudolife-memory.env]\nsetting = {}\n",
                    new["command"], new["args"], new["cwd"], new["env"]["setting"]).into_bytes()
            } else {
                serde_json::to_vec(&json!({"mcpServers":{registrations::SERVER:new}})).unwrap()
            };
            crate::board::state::atomic_create(&path, &bytes).unwrap();
            let registration = registrations::Registration {
                client: client.into(),
                file: path.clone(),
                key: registrations::SERVER.into(),
                command: "old".into(),
                args: vec!["shim".into()],
                cwd: Some("old".into()),
                env: old["env"].clone(),
            };
            let report = registrations::migrate(&registration, &f.layout);
            assert_eq!(report["state"], "failed", "{client} {field}: {report}");
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }
}
#[test]
fn concurrent_config_change_is_preserved_with_private_backup() {
    let f = Fixture::new();
    let path = f.path.join("config.json");
    crate::board::state::atomic_create(&path, b"new writer content").unwrap();
    assert!(registrations::write_config(&path, b"old content", b"replacement").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"new writer content");
}
#[test]
fn half_set_layout_override_is_an_error_and_custom_layout_exposes_nothing() {
    let f = Fixture::new();
    assert!(
        layout_from(|k| (k == "PSEUDOLIFE_SHIM_RUNTIMES").then(|| f.layout.root.clone())).is_err()
    );
    let layout = layout_from(|k| match k {
        "PSEUDOLIFE_SHIM_RUNTIMES" => Some(f.layout.root.clone()),
        "PSEUDOLIFE_SHIM_LAUNCHER" => Some(f.layout.launcher.clone()),
        _ => None,
    })
    .unwrap();
    assert!(layout.user_bin.is_none());
    assert!(!layout.user_path);
}

/// One raw tar entry: name, type, mode, stated size, body.
type Raw<'a> = (&'a str, tar::EntryType, u32, u64, &'a [u8]);
fn raw<'a>(name: &'a str, kind: tar::EntryType, mode: u32, size: u64, body: &'a [u8]) -> Raw<'a> {
    (name, kind, mode, size, body)
}
/// A tar.gz of raw headers: `tar::Builder`'s own path admission is bypassed,
/// and a header may state a size its body does not have.
fn tar_gz(entries: &[Raw]) -> Vec<u8> {
    use std::io::Write;
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut archive = tar::Builder::new(encoder);
    for (name, kind, mode, size, body) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(*kind);
        header.set_mode(*mode);
        header.set_size(*size);
        if kind.is_symlink() || kind.is_hard_link() {
            header.set_link_name("/etc/\u{1b}passwd").unwrap();
        }
        header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        let out = archive.get_mut();
        out.write_all(header.as_bytes()).unwrap();
        out.write_all(body).unwrap();
        let padding = body.len().next_multiple_of(512) - body.len();
        out.write_all(&vec![0; padding]).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap()
}
fn zip_of(add: impl FnOnce(&mut zip::ZipWriter<std::io::Cursor<Vec<u8>>>)) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    add(&mut writer);
    writer.finish().unwrap().into_inner()
}
#[test]
fn a_refused_archive_names_the_one_cause_it_found() {
    use std::io::Write;
    use tar::EntryType::{Directory, Fifo, Link, Regular, Symlink};
    const LIMIT: u64 = 2 * 1024 * 1024;
    let over = LIMIT + 1;
    let nested = format!("pkg/{BINARY}");
    let dotted = format!("./{BINARY}");
    let long = "x".repeat(200);
    let client = raw(BINARY, Regular, 0o755, 3, b"ELF");
    for (entries, cause) in [
        (
            vec![raw(BINARY, Symlink, 0o755, 0, b"")],
            format!(r#"its entry "{BINARY}" is a link to "/etc/\u{{1b}}passwd""#),
        ),
        (
            vec![raw(BINARY, Link, 0o755, 0, b"")],
            format!(r#"its entry "{BINARY}" is a link to "/etc/\u{{1b}}passwd""#),
        ),
        (
            vec![raw("pkg/", Directory, 0o755, 0, b"")],
            r#"its entry "pkg/" is a folder"#.into(),
        ),
        (
            vec![raw(BINARY, Fifo, 0o755, 0, b"")],
            format!(r#"its entry "{BINARY}" is not a regular file"#),
        ),
        (
            vec![raw(&nested, Regular, 0o755, 3, b"ELF")],
            format!(
                r#"its entry "pkg/{BINARY}" has a path; the entry must be named {BINARY} alone"#
            ),
        ),
        (
            vec![raw(&dotted, Regular, 0o755, 3, b"ELF")],
            format!(r#"its entry "./{BINARY}" has a path; the entry must be named {BINARY} alone"#),
        ),
        (
            vec![raw("README.md", Regular, 0o644, 2, b"hi"), client],
            format!(r#"its entry "README.md" is not {BINARY}"#),
        ),
        (
            vec![client, raw("README.md", Regular, 0o644, 2, b"hi")],
            r#"it holds an additional entry "README.md""#.into(),
        ),
        (
            vec![client, client],
            format!(r#"it holds an additional entry "{BINARY}""#),
        ),
        (
            vec![raw(BINARY, Regular, 0o4755, 3, b"ELF")],
            format!(
                r#"its entry "{BINARY}" asks for setuid, setgid or sticky permissions (mode bits 4000)"#
            ),
        ),
        (
            vec![raw(BINARY, Regular, 0o755, over, b"")],
            format!(
                r#"its entry "{BINARY}" is 2097153 bytes, over the limit of 2097152 bytes (2 MiB) for the client; a debug build can be that large, a release build is not"#
            ),
        ),
        (
            vec![raw(BINARY, Regular, 0o755, 0, b"")],
            format!(r#"its entry "{BINARY}" is empty"#),
        ),
        (vec![], "it holds no entry".into()),
    ] {
        assert_eq!(
            install::unpack_tar(&tar_gz(&entries), LIMIT).unwrap_err(),
            cause
        );
    }
    assert!(
        install::unpack_tar(b"not an archive", LIMIT)
            .unwrap_err()
            .starts_with("it is not a readable tar.gz archive (")
    );
    // The reader's own error repeats the entry's name: it is escaped too.
    let mut header = tar::Header::new_gnu();
    header.as_mut_bytes()[..5].copy_from_slice(b"\x1bname");
    header.set_entry_type(Regular);
    header.set_size(0);
    header.as_mut_bytes()[100..108].copy_from_slice(b"no mode\0");
    header.set_cksum();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(header.as_bytes()).unwrap();
    encoder.write_all(&[0; 1024]).unwrap();
    let error = install::unpack_tar(&encoder.finish().unwrap(), LIMIT).unwrap_err();
    assert!(
        error.starts_with("it is not a readable tar.gz archive (\"") && !error.contains('\x1b'),
        "{error:?}"
    );

    let options = zip::write::SimpleFileOptions::default();
    let body = vec![7; over as usize];
    let name = |name: &str| {
        let name = name.to_owned();
        zip_of(move |zip| {
            zip.start_file(name, options).unwrap();
            zip.write_all(b"MZ").unwrap();
        })
    };
    for (bytes, cause) in [
        (
            zip_of(|zip| zip.add_symlink(BINARY, "elsewhere", options).unwrap()),
            format!(r#"its entry "{BINARY}" is a link"#),
        ),
        (
            zip_of(|zip| zip.add_directory("pkg/", options).unwrap()),
            r#"its entry "pkg/" is a folder"#.into(),
        ),
        (
            name(&nested),
            format!(
                r#"its entry "pkg/{BINARY}" has a path; the entry must be named {BINARY} alone"#
            ),
        ),
        (
            name("README.md"),
            format!(r#"its entry "README.md" is not {BINARY}"#),
        ),
        (
            name(&long),
            format!(r#"its entry "{}..." is not {BINARY}"#, &long[..120]),
        ),
        // The directory names an extra entry in any place, before a body is
        // read: the client beside it is over the limit here.
        (
            zip_of(|zip| {
                zip.start_file(BINARY, options).unwrap();
                zip.write_all(&body).unwrap();
                zip.start_file("README.md", options).unwrap();
            }),
            r#"it holds an additional entry "README.md""#.into(),
        ),
        (
            zip_of(|zip| {
                for name in ["README.md", BINARY] {
                    zip.start_file(name, options).unwrap();
                    zip.write_all(b"MZ").unwrap();
                }
            }),
            r#"it holds an additional entry "README.md""#.into(),
        ),
        (
            zip_of(|zip| {
                zip.start_file(BINARY, options).unwrap();
                zip.write_all(&body).unwrap();
            }),
            format!(
                r#"its entry "{BINARY}" is 2097153 bytes, over the limit of 2097152 bytes (2 MiB) for the client; a debug build can be that large, a release build is not"#
            ),
        ),
        (zip_of(|_| {}), "it holds no entry".into()),
    ] {
        assert_eq!(install::unpack_zip(&bytes, LIMIT).unwrap_err(), cause);
    }
    assert!(
        install::unpack_zip(b"not an archive", LIMIT)
            .unwrap_err()
            .starts_with("it is not a readable zip archive (")
    );
}
#[test]
fn an_archive_at_the_limit_still_unpacks() {
    use std::io::Write;
    const LIMIT: u64 = 2 * 1024 * 1024;
    let body = vec![7; LIMIT as usize];
    let tar = tar_gz(&[(BINARY, tar::EntryType::Regular, 0o755, LIMIT, &body)]);
    assert!(install::unpack_tar(&tar, LIMIT).unwrap() == body);
    let zip = zip_of(|zip| {
        zip.start_file(BINARY, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&body).unwrap();
    });
    assert!(install::unpack_zip(&zip, LIMIT).unwrap() == body);
}

#[cfg(not(windows))]
#[test]
fn archive_links_traversal_extra_files_and_bombs_are_rejected() {
    use tar::EntryType::{Regular, Symlink};
    let f = Fixture::new();
    for (name, kind, size, cause) in [
        (BINARY, Symlink, 0, "is a link to"),
        (
            "../pseudolife-mcp",
            Regular,
            0,
            "has a path; the entry must be named",
        ),
        (
            BINARY,
            Regular,
            300 * 1024 * 1024,
            "is 314572800 bytes, over the limit of 268435456 bytes (256 MiB)",
        ),
    ] {
        let bytes = tar_gz(&[(name, kind, 0o755, size, b"")]);
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let asset = install::archive_name("1.0.0").unwrap();
        let refused = |from| {
            install::install_archive_from(
                &f.layout,
                "1.0.0",
                "fixture",
                from,
                &bytes,
                &format!("{digest}  {asset}\n"),
            )
            .unwrap_err()
        };
        let error = refused(None);
        assert!(!error.contains("It came from"), "{error}");
        let from = format!("https://github.com/x/{asset}");
        assert_eq!(
            refused(Some(&from)),
            error.replace(
                ". The archive of",
                &format!(". It came from {from}. The archive of")
            )
        );
        assert!(
            error.starts_with(&format!(
                "release archive refused, nothing was installed: its entry \"{name}\" {cause}"
            )),
            "{error}"
        );
        assert!(error.contains("The archive of release 1.0.0 must hold one regular file"));
        assert!(error.contains("docs/dev/release-assets.md"));
    }
    assert!(current_runtime(&f.layout).is_none());
}

#[cfg(windows)]
#[test]
fn locked_windows_launcher_keeps_old_runtime_and_allows_next_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let before = fs::read(&f.layout.launcher).unwrap();
    let handle = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&f.layout.launcher)
        .unwrap();
    assert!(install_binary(&f.layout, "1.0.1", "fixture", None, &f.binary("1.0.1")).is_err());
    drop(handle);
    assert_eq!(fs::read(&f.layout.launcher).unwrap(), before);
    assert_eq!(current_runtime(&f.layout).unwrap().sequence, old.sequence);
    assert_eq!(f.install("1.0.1").version, "1.0.1");
}

#[test]
fn another_first_launcher_can_create_the_usage_file_before_our_create() {
    let f = Fixture::new();
    let runtime = f.install("1.0.0");
    let path = runtime.usage_lock_path();
    let lock = launch::usage_file_with(&path, || {
        drop(crate::board::state::create(&path).unwrap());
        crate::board::state::create(&path)
    })
    .unwrap();
    lock.lock_shared().unwrap();
}

#[test]
fn selection_retries_when_an_update_prunes_before_the_usage_pin() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let mut calls = 0;
    let (selected, _pin) = launch::select_pin_with(&f.layout, |runtime| {
        calls += 1;
        if calls == 1 {
            f.install("1.0.1");
            let _update = UpdateLock::acquire(&f.layout).unwrap();
            remove_unused(&f.layout, Ok(evidence()));
            assert!(!old.path.exists());
        }
        launch::pin(runtime)
    })
    .unwrap();
    assert_eq!(selected.version, "1.0.1");
    assert_eq!(calls, 2);
}

#[test]
fn replacement_preserves_the_actual_file_changed_after_the_last_comparison() {
    let f = Fixture::new();
    let path = f.path.join("client.json");
    crate::board::state::atomic_create(&path, b"old content").unwrap();
    let error = config_file::write_config_with(&path, b"old content", b"replacement", || {
        fs::write(&path, b"concurrent writer content").unwrap();
    })
    .unwrap_err();
    assert!(
        error.contains("actual displaced file was preserved"),
        "{error}"
    );
    let recovery = fs::read_dir(&f.path)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".client-native-backup-")
        })
        .unwrap()
        .path();
    assert_eq!(
        fs::read(recovery.join("previous")).unwrap(),
        b"concurrent writer content"
    );
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
}

#[cfg(unix)]
#[test]
fn an_inaccessible_tunnel_parent_is_unknown_evidence() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let parent = f.path.join("inaccessible");
    fs::create_dir(&parent).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o000)).unwrap();
    let observed = prune::tunnel_runtimes(&f.layout, &parent.join("tunnel"), &[]);
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        observed.is_err(),
        "unreadable tunnel root was treated as absent"
    );
}

#[cfg(unix)]
#[test]
fn redirected_tunnel_roots_and_missing_children_are_unknown_evidence() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let real = f.path.join("real");
    fs::create_dir(&real).unwrap();
    // A link another account could replace: in a folder others may write.
    let shared = f.path.join("shared");
    fs::create_dir(&shared).unwrap();
    let redirected = shared.join("redirected");
    std::os::unix::fs::symlink(&real, &redirected).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
    for root in [&redirected, &redirected.join("absent")] {
        assert!(prune::tunnel_runtimes(&f.layout, root, &[]).is_err());
    }
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o700)).unwrap();
    // A tunnel root that is itself a link is still unknown evidence; a
    // missing child below a link only this user can change is just missing
    // (the private-path rule, #1639).
    // Only this user may write the folder holding it, whatever the umask.
    fs::set_permissions(&f.path, fs::Permissions::from_mode(0o700)).unwrap();
    let trusted = f.path.join("trusted");
    std::os::unix::fs::symlink(&real, &trusted).unwrap();
    assert!(prune::tunnel_runtimes(&f.layout, &trusted, &[]).is_err());
    assert!(prune::tunnel_runtimes(&f.layout, &trusted.join("absent"), &[]).is_ok());
}

#[test]
fn downloads_from_an_https_base_stay_on_https() {
    use super::install::{https_only_for, release_base};
    // The default and an HTTPS mirror: a redirect may not downgrade them.
    assert!(https_only_for(&release_base(None, "1.2.3").unwrap()));
    assert!(https_only_for("https://mirror.example.com/v1.2.3"));
    assert!(https_only_for("HTTPS://Mirror.Example.com/dir"));
    // The near miss: only an explicit plain-HTTP override fetches over HTTP.
    assert!(!https_only_for(
        &release_base(Some("http://127.0.0.1:8000/assets/"), "1.2.3").unwrap()
    ));
    assert!(!https_only_for("HTTP://10.0.0.5/assets"));
    // An override the updater accepts with surrounding spaces still fetches.
    assert!(!https_only_for(" http://127.0.0.1:8000/assets"));
    assert!(https_only_for("not a url"));
}

#[test]
fn release_base_defaults_to_the_github_release_and_honours_an_http_override() {
    use super::install::release_base;
    assert_eq!(
        release_base(None, "1.2.3").unwrap(),
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP/releases/download/v1.2.3"
    );
    assert_eq!(
        release_base(Some("  "), "1.2.3").unwrap(),
        release_base(None, "1.2.3").unwrap()
    );
    assert_eq!(
        release_base(Some("http://127.0.0.1:8000/assets/"), "1.2.3").unwrap(),
        "http://127.0.0.1:8000/assets"
    );
    assert_eq!(
        release_base(Some("https://mirror.example.com/v1.2.3"), "1.2.3").unwrap(),
        "https://mirror.example.com/v1.2.3"
    );
    assert_eq!(
        release_base(Some("HTTPS://Mirror.Example.com/dir"), "1.2.3").unwrap(),
        "https://mirror.example.com/dir"
    );
    for refused in [
        "/srv/assets",
        "file:///srv/assets",
        "ftp://example.com/x",
        "http://",
        "https://host/dir?sig=abc",
        "https://host/dir#part",
        "https://user:secret@host/dir",
        "https://user@host/dir",
    ] {
        let error = release_base(Some(refused), "1.2.3").unwrap_err();
        assert!(error.contains("PSEUDOLIFE_NATIVE_ARCHIVE_URL"), "{error}");
        assert!(error.contains("nothing was downloaded"), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }
}

#[test]
fn download_errors_name_the_archive_url_override_only_when_it_is_set() {
    use super::install::{archive_address, override_note};
    // A refused archive names its address once: here, or in the note.
    assert_eq!(
        archive_address("https://github.com/x", "a.zip", false).as_deref(),
        Some("https://github.com/x/a.zip")
    );
    assert_eq!(
        archive_address("http://127.0.0.1:8000", "a.zip", true),
        None
    );
    let detail = "native release download returned 404".to_owned();
    assert_eq!(
        override_note(detail.clone(), "https://github.com/x", false),
        detail
    );
    let noted = override_note(detail, "http://127.0.0.1:8000", true);
    assert!(noted.starts_with("native release download returned 404 (from PSEUDOLIFE_NATIVE_ARCHIVE_URL=http://127.0.0.1:8000;"), "{noted}");
    assert!(
        noted.contains("unset it to use the GitHub release"),
        "{noted}"
    );
}

// Unix only: a windows-latest test resting on real file locks needs the
// 10-run hosted stress loop first (CLAUDE.md "Dev machines").
#[cfg(unix)]
#[test]
fn the_pin_a_hook_mode_takes_never_waits_for_an_update() {
    // private-path-check runs under a hook's time budget: a runtime an
    // update holds exclusively is "busy" at once, never a wait (#1644 S3).
    let f = Fixture::new();
    let path = f.path.join("usage.lock");
    fs::write(&path, b"").unwrap();
    let update = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let hook = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    update.lock().unwrap();
    let started = std::time::Instant::now();
    let error = super::launch::try_shared(&hook).unwrap_err();
    assert_eq!(error, super::launch::BUSY);
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    update.unlock().unwrap();
    super::launch::try_shared(&hook).unwrap();
}

#[test]
fn the_hooks_questions_never_wait_for_an_update() {
    for mode in ["private-path-check", "token-address-check"] {
        assert!(super::launch::asked_by_a_hook(mode.as_ref()), "{mode}");
        let hooks = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../plugin/hooks/session-end.sh"
        );
        let hook = fs::read_to_string(hooks).unwrap();
        assert!(hook.contains(&format!("\"$launcher\" {mode} ")), "{mode}");
    }
    for mode in ["shim", "update", "private-path-checks", ""] {
        assert!(!super::launch::asked_by_a_hook(mode.as_ref()), "{mode}");
    }
}

#[test]
fn a_runtime_that_cannot_pin_itself_gives_its_advice_once() {
    // The busy refusal says "retry shortly" itself; adding "retry after the
    // update finishes" gave two pieces of advice (#1644 verifier, N-e).
    let busy = super::launch::pin_failure_line(super::launch::BUSY);
    assert_eq!(busy.matches("retry").count(), 1, "{busy}");
    let other = super::launch::pin_failure_line("could not open the usage lock");
    assert_eq!(
        other,
        "pseudolife-mcp: could not open the usage lock; retry after the update finishes"
    );
}

#[test]
fn the_shim_step_installs_for_an_extractor_autostart_and_only_asks_when_needed() {
    let install = (ShimTarget::Install, None);
    // A managed MCP registration installs without asking about autostarts.
    assert_eq!(shim_target(true, true, || panic!("asked")), install);
    // A host whose only registration is an extractor autostart on the
    // launcher installs, whether or not unmanaged MCP registrations exist.
    assert_eq!(shim_target(false, false, || Ok(true)), install);
    assert_eq!(shim_target(true, false, || Ok(true)), install);
    // Near misses: nothing registered installs nothing; unmanaged
    // registrations alone are left as they are.
    assert_eq!(
        shim_target(false, false, || Ok(false)),
        (ShimTarget::NotRegistered, None)
    );
    assert_eq!(
        shim_target(true, false, || Ok(false)),
        (ShimTarget::Unmanaged, None)
    );
    // An unanswered question installs nothing and keeps its cause.
    assert_eq!(
        shim_target(false, false, || Err("timed out".into())),
        (ShimTarget::NotRegistered, Some("timed out".into()))
    );
}

/// #2217: a stopped extractor autostart that runs a numbered runtime
/// directly keeps that runtime through the prune, or it never starts again;
/// an unanswered question about the autostarts removes nothing.
#[test]
fn a_runtime_an_extractor_autostart_runs_survives_the_prune() {
    let f = Fixture::new();
    let old = f.install("1.0.0");
    let new = f.install("1.0.1");
    let pins: BTreeSet<_> = [old.path.clone()].into();
    let report = remove_unused(
        &f.layout,
        with_autostart_runtimes(Ok(evidence()), || Ok(pins.clone())),
    );
    assert!(old.path.is_dir(), "{report}");
    assert_eq!(report["removed"], json!([]), "{report}");
    let report = remove_unused(
        &f.layout,
        with_autostart_runtimes(Ok(evidence()), || {
            Err("schtasks did not answer; no runtime was removed".into())
        }),
    );
    assert_eq!(report["removed"], json!([]), "{report}");
    assert!(
        report["error"].as_str().unwrap().contains("schtasks"),
        "{report}"
    );
    assert!(old.path.is_dir());
    // Unknown process evidence is not overridden by an autostart answer.
    let report = remove_unused(
        &f.layout,
        with_autostart_runtimes(Err("process table unreadable".into()), || {
            panic!("asked after the evidence failed")
        }),
    );
    assert_eq!(report["error"], "process table unreadable");
    // No autostart pin: the old runtime goes, the current one stays.
    let report = remove_unused(
        &f.layout,
        with_autostart_runtimes(Ok(evidence()), || Ok(BTreeSet::new())),
    );
    assert_eq!(report["removed"], json!([old.path]), "{report}");
    assert!(new.path.is_dir());
}

/// Issue #2752: T3 Code brings its own Antigravity, which never makes
/// `~/.gemini/config`.
#[test]
fn an_antigravity_without_an_entry_is_named_wherever_it_came_from() {
    let fixture = Fixture::new();
    let home = &fixture.path;
    let found = || registrations::antigravity_unconnected(home);
    // As the system writes a path: the messages are compared with these.
    let under = |parts: &[&str]| home.join(parts.iter().collect::<PathBuf>());
    let copies = [".t3", "userdata", "providers", "antigravity"];
    let provider = under(&copies).join("0123").join("config");
    fs::create_dir_all(&provider).unwrap();
    assert_eq!(found(), None, "T3 Code, whose Antigravity never started");
    let own = provider.join("mcp_config.json");
    fs::write(&own, "{}").unwrap();
    let said = found().unwrap();
    assert!(
        said.contains("here, in T3 Code") && said.contains("no thread titles"),
        "{said}"
    );
    // An entry in T3 Code's own file works without the other folder.
    let entry = r#"{"mcpServers":{"pseudolife-memory":{"command":"x"}}}"#;
    fs::write(&own, entry).unwrap();
    assert_eq!(found(), None);
    // With two of them, the one without is named.
    let second = under(&copies).join("4567").join("config");
    fs::create_dir_all(&second).unwrap();
    fs::write(second.join("mcp_config.json"), "{}").unwrap();
    assert!(found().unwrap().contains("here, in T3 Code"));

    let config = under(&[".gemini", "config"]);
    fs::create_dir_all(&config).unwrap();
    assert!(
        found()
            .unwrap()
            .contains("--transport shim --client claude,codex,antigravity")
    );
    // T3 Code takes the entry over, but not into a file with other contents.
    let file = config.join("mcp_config.json");
    let other = r#"{"mcpServers":{"other":{"command":"x"}}}"#;
    fs::write(&file, entry).unwrap();
    fs::write(&own, other).unwrap();
    fs::remove_dir_all(second.parent().unwrap()).unwrap();
    let said = found().unwrap();
    for path in [&own, &file] {
        assert!(said.contains(&path.display().to_string()), "{said}");
    }
    fs::write(&file, "{").unwrap();
    assert_eq!(found(), None, "no advice to copy from a broken file");
    fs::write(&file, entry).unwrap();
    fs::write(&own, "").unwrap();
    assert_eq!(found(), None, "an empty file takes the entry over");
    fs::remove_file(&file).unwrap();
    fs::remove_dir_all(home.join(".t3")).unwrap();
    assert!(
        !found().unwrap().contains("T3 Code"),
        "nothing about it without it"
    );

    fs::write(&file, other).unwrap();
    assert!(found().is_some());
    fs::write(&file, "{").unwrap();
    assert_eq!(found(), None, "a file that cannot be read is no finding");
    fs::write(&file, entry).unwrap();
    assert_eq!(found(), None);
}
