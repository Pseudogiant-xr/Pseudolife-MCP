use super::*;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("native-config-test-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&path).unwrap();
        Self(path)
    }
    fn recovery(&self) -> PathBuf {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".client-native-backup-")
            })
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn successful_edit_retains_only_the_returned_displaced_backup() {
    let f = Fixture::new();
    let path = f.0.join("client.json");
    crate::board::state::atomic_create(&path, b"before").unwrap();
    let backup = write_config(&path, b"before", b"after").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"after");
    assert_eq!(fs::read(&backup).unwrap(), b"before");
    assert_eq!(backup.file_name().unwrap(), "previous");
    assert_eq!(fs::read_dir(backup.parent().unwrap()).unwrap().count(), 2);
    assert!(backup.parent().unwrap().join(COMPLETION).is_file());
}

#[test]
fn successful_creation_retains_the_returned_observed_backup() {
    let f = Fixture::new();
    let path = f.0.join("client.json");
    let backup = write_config(&path, b"", b"after").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"after");
    assert_eq!(fs::read(&backup).unwrap(), b"");
    assert_eq!(backup.file_name().unwrap(), "observed");
    assert_eq!(fs::read_dir(backup.parent().unwrap()).unwrap().count(), 2);
    assert!(backup.parent().unwrap().join(COMPLETION).is_file());
}

#[test]
fn four_successful_writes_keep_three_backups_per_exact_target() {
    let f = Fixture::new();
    let other = f.0.join("other.json");
    let other_backup = write_config(&other, b"", b"unrelated").unwrap();
    let path = f.0.join("client.json");
    crate::board::state::atomic_create(&path, b"0").unwrap();
    let mut backups = Vec::new();
    for index in 0..4 {
        backups.push(
            write_config(
                &path,
                index.to_string().as_bytes(),
                (index + 1).to_string().as_bytes(),
            )
            .unwrap(),
        );
    }
    assert!(!backups[0].parent().unwrap().exists());
    for (index, backup) in backups.iter().enumerate().skip(1) {
        assert_eq!(fs::read(backup).unwrap(), index.to_string().as_bytes());
    }
    assert!(other_backup.is_file());
    let target = fs::canonicalize(&path).unwrap();
    assert_eq!(
        fs::read_dir(&f.0)
            .unwrap()
            .filter_map(|entry| { completed_backup(&entry.ok()?.path(), &target) })
            .count(),
        3
    );
}

#[test]
fn a_write_that_keeps_all_copies_takes_none_away() {
    let f = Fixture::new();
    let path = f.0.join("client.json");
    crate::board::state::atomic_create(&path, b"0").unwrap();
    let kept: Vec<_> = (0..3)
        .map(|index: u8| {
            let [before, after] = [index, index + 1].map(|n| n.to_string());
            write_config(&path, before.as_bytes(), after.as_bytes()).unwrap()
        })
        .collect();
    let own = write_shared(&path, b"3", b"4", Copies::All).unwrap();
    assert!(kept.iter().chain([&own]).all(|copy| copy.is_file()));
    assert!(!own.with_file_name(COMPLETION).exists());
    write_shared(&path, b"4", b"5", Copies::Newest).unwrap();
    assert!(!kept[0].exists() && kept[1].is_file() && own.is_file());
}

#[test]
fn a_conflicted_recovery_directory_survives_later_successful_writes() {
    let f = Fixture::new();
    let path = f.0.join("client.json");
    crate::board::state::atomic_create(&path, b"before").unwrap();
    assert!(
        write_config_with(&path, b"before", b"after", || {
            fs::write(&path, b"concurrent edit").unwrap();
        })
        .is_err()
    );
    let conflict = f.recovery();
    for index in 0..4 {
        let before = fs::read(&path).unwrap();
        write_config(&path, &before, format!("successful-{index}").as_bytes()).unwrap();
    }
    assert!(!conflict.join(COMPLETION).exists());
    assert_eq!(fs::read(conflict.join("observed")).unwrap(), b"before");
    assert_eq!(
        fs::read(conflict.join("previous")).unwrap(),
        b"concurrent edit"
    );
}

#[test]
fn changed_or_unrecognized_completed_recovery_evidence_is_retained() {
    let f = Fixture::new();
    let path = f.0.join("client.json");
    let changed = write_config(&path, b"", b"one").unwrap();
    fs::write(&changed, b"changed backup").unwrap();
    let unknown = write_config(&path, b"one", b"two").unwrap();
    fs::write(
        unknown.parent().unwrap().join(COMPLETION),
        b"unrecognized completion",
    )
    .unwrap();
    for index in 0..4 {
        let before = fs::read(&path).unwrap();
        write_config(&path, &before, format!("successful-{index}").as_bytes()).unwrap();
    }
    assert_eq!(fs::read(changed).unwrap(), b"changed backup");
    assert_eq!(fs::read(unknown).unwrap(), b"one");
}

#[test]
fn collision_preserves_the_concurrent_file_and_all_recovery_evidence() {
    let f = Fixture::new();
    let path = f.0.join("client.json");
    let error = write_config_with(&path, b"", b"after", || {
        crate::board::state::atomic_create(&path, b"concurrent creation").unwrap();
    })
    .unwrap_err();
    let recovery = f.recovery();
    assert!(error.contains("recovery files:"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), b"concurrent creation");
    assert_eq!(fs::read(recovery.join("observed")).unwrap(), b"");
    assert_eq!(fs::read(recovery.join("pending")).unwrap(), b"after");
}

#[cfg(windows)]
thread_local! {
    static MARKER_READER: std::cell::Cell<Option<fs::File>> = const { std::cell::Cell::new(None) };
}

#[cfg(windows)]
pub(super) fn release_marker_reader(error: &std::io::Error) {
    if let Some(reader) = MARKER_READER.take() {
        assert_eq!(error.raw_os_error(), Some(32), "{error}");
        drop(reader);
    }
}

#[test]
#[cfg(windows)]
fn antigravity_retries_marker_cleanup_before_restarting_publication() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let f = Fixture::new();
    let path = f.0.join("mcp_config.json");
    crate::board::state::atomic_create(&path, b"before").unwrap();
    let reader = |file: &Path| {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(file)
            .unwrap()
    };
    let config_reader = reader(&path);
    let mut opened = false;
    let error = write_checked(
        &path,
        b"before",
        b"after",
        || {
            MARKER_READER.set(Some(reader(&f.recovery().join(INTENT))));
            opened = true;
        },
        true,
    )
    .unwrap_err();
    assert!(opened);
    assert!(
        MARKER_READER.take().is_none(),
        "no marker delete denial observed"
    );
    assert!(error.contains("os error 32"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), b"before");
    assert_eq!(fs::read(f.recovery().join("pending")).unwrap(), b"after");
    assert!(!f.recovery().join("previous").exists());
    check_antigravity_recovery(&path).unwrap();
    drop(config_reader);
    write_antigravity(&path, b"before", b"after", Copies::Newest).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"after");
    check_antigravity_recovery(&path).unwrap();
}

/// A run that was stopped leaves its marker. It goes when the files beside it
/// prove that no save of Antigravity's was displaced, and stays otherwise.
#[test]
fn a_stopped_antigravity_run_is_finished_only_when_no_save_was_displaced() {
    for (active, held, finished) in [
        // Stopped before the exchange, after it, and after the backup's name.
        ("before", &[("pending", "after")][..], true),
        ("after", &[("pending", "before")], true),
        ("after", &[("previous", "before")], true),
        // Antigravity saved in that moment: under each of the names.
        ("a save", &[("pending", "after")], false),
        ("after", &[("pending", "a save")], false),
        ("after", &[("previous", "a save")], false),
        (
            "after",
            &[("previous", "before"), ("contested", "a save")],
            false,
        ),
    ] {
        let f = Fixture::new();
        let path = f.0.join("mcp_config.json");
        fs::write(&path, active).unwrap();
        let recovery = f.0.join(".client-native-backup-1");
        crate::board::state::private_dir(&recovery).unwrap();
        for (name, text) in [(INTENT, "1"), ("observed", "before")].iter().chain(held) {
            crate::board::state::atomic_create(&recovery.join(name), text.as_bytes()).unwrap();
        }
        clear_finished_antigravity(&path).unwrap();
        assert_eq!(
            check_antigravity_recovery(&path).is_ok(),
            finished,
            "{active} {held:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), active.as_bytes());
        for (name, text) in held {
            assert_eq!(fs::read(recovery.join(name)).unwrap(), text.as_bytes());
        }
    }
    // Windows stopped between its two renames: the settings have no name but
    // `previous`, and the new ones wait beside the free place, or went back to
    // `pending` when Windows refused the second one.
    const BESIDE: &str = ".client-native-pending-1";
    const PENDING: &str = ".client-native-backup-1/pending";
    for (waits, active, held, then) in [
        (Some(BESIDE), None, "before", Some("before")),
        (Some(PENDING), None, "before", Some("before")),
        // Antigravity wrote new settings since, or saved in that moment.
        (Some(BESIDE), Some("a save"), "before", None),
        (Some(PENDING), Some("a save"), "before", None),
        (Some(BESIDE), None, "a save", None),
        // Somebody took the settings away after the change was complete.
        (None, None, "before", None),
    ] {
        let f = Fixture::new();
        let path = f.0.join("mcp_config.json");
        let recovery = f.0.join(".client-native-backup-1");
        crate::board::state::private_dir(&recovery).unwrap();
        for (name, text) in [(INTENT, "1"), ("observed", "before"), ("previous", held)] {
            crate::board::state::atomic_create(&recovery.join(name), text.as_bytes()).unwrap();
        }
        if let Some(waits) = waits {
            crate::board::state::atomic_create(&f.0.join(waits), b"after").unwrap();
        }
        if let Some(active) = active {
            fs::write(&path, active).unwrap();
        }
        clear_finished_antigravity(&path).unwrap();
        let case = format!("{waits:?} {active:?} {held}");
        assert_eq!(
            check_antigravity_recovery(&path).is_ok(),
            then.is_some(),
            "{case}"
        );
        let now = fs::read_to_string(&path).ok();
        assert_eq!(now.as_deref(), then.or(active), "{case}");
        if then.is_none() {
            assert_eq!(fs::read_to_string(recovery.join("previous")).unwrap(), held);
        }
        if let Some(waits) = waits {
            assert_eq!(
                fs::read_to_string(f.0.join(waits)).unwrap(),
                "after",
                "{case}"
            );
        }
    }
    // A marker with nothing beside it belongs to a run nobody can judge.
    let f = Fixture::new();
    let recovery = f.0.join(".client-native-backup-1");
    crate::board::state::private_dir(&recovery).unwrap();
    crate::board::state::atomic_create(&recovery.join(INTENT), b"1").unwrap();
    clear_finished_antigravity(&f.0.join("mcp_config.json")).unwrap();
    assert!(check_antigravity_recovery(&f.0.join("mcp_config.json")).is_err());
}

/// An empty file counts as no settings, and is still a file: what Antigravity
/// saves into it before or during the write wins.
#[test]
fn a_save_into_an_empty_antigravity_config_is_never_replaced() {
    let f = Fixture::new();
    let path = f.0.join("mcp_config.json");
    crate::board::state::atomic_create(&path, b"").unwrap();
    let save = || fs::write(&path, b"first server").unwrap();
    let error = write_checked(&path, b"", b"after", save, true).unwrap_err();
    assert!(error.contains("Antigravity saved changes"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), b"first server");
    let error = write_antigravity(&path, b"", b"after", Copies::Newest).unwrap_err();
    assert!(error.settled() && error.why.contains("changed during the edit"));
    assert_eq!(fs::read(&path).unwrap(), b"first server");
    fs::write(&path, b"").unwrap();
    write_antigravity(&path, b"", b"after", Copies::Newest).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"after");
    check_antigravity_recovery(&path).unwrap();
}

#[test]
fn antigravity_conflict_restores_the_actual_save_without_replacing_a_later_one() {
    let f = Fixture::new();
    let path = f.0.join("mcp_config.json");
    crate::board::state::atomic_create(&path, b"before").unwrap();
    let error = write_checked(
        &path,
        b"before",
        b"after",
        || {
            assert!(check_antigravity_recovery(&path).is_err());
            fs::write(&path, b"concurrent edit").unwrap();
        },
        true,
    )
    .unwrap_err();
    assert!(error.contains("Antigravity saved changes"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), b"concurrent edit");
    check_antigravity_recovery(&path).unwrap();
    assert_eq!(fs::read(f.recovery().join("observed")).unwrap(), b"before");
    let previous = f.0.join("previous");
    fs::write(&previous, b"earlier save").unwrap();
    fs::write(&path, b"later save").unwrap();
    restore_displaced(&path, &previous, b"after").unwrap();
    assert_eq!(fs::read(path).unwrap(), b"later save");
    assert_eq!(fs::read(previous).unwrap(), b"earlier save");
}

#[test]
fn replacement_conflict_keeps_observed_and_actual_displaced_contents() {
    let f = Fixture::new();
    let path = f.0.join("client.json");
    crate::board::state::atomic_create(&path, b"before").unwrap();
    let error = write_config_with(&path, b"before", b"after", || {
        fs::write(&path, b"concurrent edit").unwrap();
    })
    .unwrap_err();
    let recovery = f.recovery();
    assert!(
        error.contains("actual displaced file was preserved"),
        "{error}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"after");
    assert_eq!(fs::read(recovery.join("observed")).unwrap(), b"before");
    assert_eq!(
        fs::read(recovery.join("previous")).unwrap(),
        b"concurrent edit"
    );
}

/// Issue #1545: umask 002 (a private group per user, Debian and Ubuntu)
/// makes client files 0664; group or other write is never a reason to refuse,
/// the target keeps its mode, and the backup is 0600.
#[cfg(unix)]
mod modes {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn edit_with(file_mode: u32, parent_mode: Option<u32>) {
        let f = Fixture::new();
        let parent = match parent_mode {
            Some(mode) => {
                let dir = f.0.join("config-dir");
                fs::create_dir(&dir).unwrap();
                fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
                dir
            }
            None => f.0.clone(),
        };
        let path = parent.join("client.json");
        fs::write(&path, b"before").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(file_mode)).unwrap();
        let backup = write_config(&path, b"before", b"after")
            .unwrap_or_else(|e| panic!("mode {file_mode:o} parent {parent_mode:?}: {e}"));
        assert_eq!(fs::read(&path).unwrap(), b"after");
        assert_eq!(
            fs::metadata(&path).unwrap().mode() & 0o7777,
            file_mode,
            "the target keeps its mode"
        );
        assert_eq!(fs::read(&backup).unwrap(), b"before");
        assert_eq!(fs::metadata(&backup).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(backup.parent().unwrap()).unwrap().mode() & 0o777,
            0o700
        );
        assert!(backup.parent().unwrap().join(COMPLETION).is_file());
        if let Some(mode) = parent_mode {
            assert_eq!(
                fs::metadata(&parent).unwrap().mode() & 0o777,
                mode,
                "parent untouched"
            );
        }
    }

    #[test]
    fn group_writable_and_private_configs_are_edited_keeping_their_mode() {
        for mode in [0o664, 0o660, 0o644, 0o600, 0o666] {
            edit_with(mode, None);
        }
    }

    #[test]
    fn a_group_writable_parent_directory_is_not_a_reason_to_refuse() {
        for mode in [0o664, 0o644, 0o600] {
            edit_with(mode, Some(0o775));
        }
    }

    #[test]
    fn another_accounts_file_is_refused_naming_the_path_and_the_fix() {
        let f = Fixture::new();
        // As root, a fixture file given to nobody (65534); as anyone else, a
        // file root owns. The owner check refuses before anything is created.
        let path = if rustix::process::getuid().as_raw() == 0 {
            let path = f.0.join("client.json");
            fs::write(&path, b"before").unwrap();
            std::os::unix::fs::chown(&path, Some(65534), Some(65534)).unwrap();
            path
        } else {
            PathBuf::from("/etc/passwd")
        };
        let content = fs::read(&path).unwrap();
        let error = write_config(&path, &content, b"after").unwrap_err();
        // As root it is sent back to the file's owner, never told to copy the
        // file as root; anyone else meets /etc, a folder outside their home,
        // and is never told to take it over: that would hand them every
        // other file in it.
        let me = rustix::process::getuid().as_raw();
        if me == 0 {
            assert!(
                error.contains("is owned by nobody")
                    && error.ends_with("run this again as nobody, without sudo"),
                "{error}"
            );
        } else {
            let name = owner_label(me);
            assert!(
                error.contains("is owned by another account (root)")
                    && error.contains(&format!("outside {name}'s home"))
                    && !error.contains("chown")
                    && !error.contains("sudo"),
                "{error}"
            );
        }
        assert_eq!(fs::read(&path).unwrap(), content);
        assert!(
            !fs::read_dir(path.parent().unwrap()).unwrap().any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".client-native-backup-")),
            "no recovery files were created"
        );
    }

    #[test]
    fn a_hard_link_is_refused_without_changing_either_name() {
        let f = Fixture::new();
        let path = f.0.join("client.json");
        fs::write(&path, b"before").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).unwrap();
        let link = f.0.join("dotfiles-copy.json");
        fs::hard_link(&path, &link).unwrap();
        let error = write_config(&path, b"before", b"after").unwrap_err();
        assert!(error.contains("another hard link"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"before");
        assert_eq!(fs::metadata(&link).unwrap().mode() & 0o777, 0o664);
    }

    #[test]
    fn the_replacement_keeps_the_original_group() {
        let f = Fixture::new();
        let path = f.0.join("client.json");
        fs::write(&path, b"before").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).unwrap();
        let gid = fs::metadata(&path).unwrap().gid();
        write_config(&path, b"before", b"after").unwrap();
        let meta = fs::metadata(&path).unwrap();
        assert_eq!((meta.gid(), meta.mode() & 0o777), (gid, 0o664));
    }
}

/// The `private_path` rule for the folders on the way, as the path names
/// them: a link there is followed only when no other account can change it.
#[cfg(unix)]
mod links {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn private(path: &Path) {
        fs::create_dir(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn a_linked_folder_another_account_can_change_is_refused_before_resolving() {
        let f = Fixture::new();
        let real = f.0.join("real");
        let shared = f.0.join("shared");
        private(&real);
        private(&shared);
        fs::write(real.join("client.json"), b"before").unwrap();
        symlink(&real, shared.join("config")).unwrap();
        // Any account may now swap `config` for a link of its own.
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        let result = write_config(&shared.join("config/client.json"), b"before", b"after");
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o700)).unwrap();
        // The refusal names the link, the folder and the fix.
        let error = result.unwrap_err();
        assert!(
            error.contains(&shared.join("config").display().to_string()),
            "{error}"
        );
        assert!(
            error.contains(&format!("fix: chmod go-w '{}'", shared.display())),
            "{error}"
        );
        assert_eq!(fs::read(real.join("client.json")).unwrap(), b"before");
        assert_eq!(fs::read_dir(&real).unwrap().count(), 1, "no backup written");
    }

    #[test]
    fn a_linked_config_file_is_checked_along_its_own_links_too() {
        let f = Fixture::new();
        let real = f.0.join("real");
        let shared = f.0.join("shared");
        private(&real);
        private(&shared);
        fs::write(real.join("client.json"), b"before").unwrap();
        symlink(&real, shared.join("dir")).unwrap();
        // The config is the user's own link, into a folder reached through a
        // link another account could swap.
        // A relative target, resolved against the link's own folder.
        let link = f.0.join("client.json");
        symlink("shared/dir/client.json", &link).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        let result = write_config(&link, b"before", b"after");
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o700)).unwrap();
        let error = result.unwrap_err();
        assert!(
            error.contains(&shared.join("dir").display().to_string()),
            "{error}"
        );
        assert!(
            error.contains(&format!("fix: chmod go-w '{}'", shared.display())),
            "{error}"
        );
        assert_eq!(fs::read(real.join("client.json")).unwrap(), b"before");
    }

    #[test]
    fn the_users_own_linked_folder_and_linked_file_are_still_edited() {
        let f = Fixture::new();
        let real = f.0.join("real");
        private(&real);
        fs::write(real.join("client.json"), b"before").unwrap();
        // A config folder behind the user's own link.
        symlink(&real, f.0.join("config")).unwrap();
        write_config(&f.0.join("config/client.json"), b"before", b"after").unwrap();
        assert_eq!(fs::read(real.join("client.json")).unwrap(), b"after");
        // A config file that is itself a link into the user's dotfiles.
        let dotfiles = f.0.join("dotfiles");
        private(&dotfiles);
        fs::write(dotfiles.join("client.json"), b"one").unwrap();
        let link = f.0.join("client.json");
        symlink(dotfiles.join("client.json"), &link).unwrap();
        write_config(&link, b"one", b"two").unwrap();
        assert_eq!(fs::read(dotfiles.join("client.json")).unwrap(), b"two");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use super::*;
    use std::{
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{HANDLE, LocalFree},
        Security::{
            self,
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SE_FILE_OBJECT,
                SetSecurityInfo,
            },
        },
        Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, WRITE_DAC,
            WRITE_OWNER,
        },
    };

    struct Descriptor(*mut std::ffi::c_void);
    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: this guard owns one LocalAlloc security descriptor.
            unsafe { LocalFree(self.0) };
        }
    }
    fn opened(path: &Path, directory: bool) -> fs::File {
        fs::OpenOptions::new()
            .read(true)
            .access_mode(FILE_GENERIC_READ | WRITE_DAC | WRITE_OWNER)
            .custom_flags(
                FILE_FLAG_OPEN_REPARSE_POINT
                    | if directory {
                        FILE_FLAG_BACKUP_SEMANTICS
                    } else {
                        0
                    },
            )
            .open(path)
            .unwrap()
    }
    fn set_acl(file: &fs::File, sddl: &str) {
        // SAFETY: fixture SDDL and its descriptor remain live through the
        // handle-based setter; no real user configuration is accessed.
        unsafe {
            let text: Vec<_> = sddl.encode_utf16().chain([0]).collect();
            let mut descriptor = ptr::null_mut();
            assert_ne!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    text.as_ptr(),
                    1,
                    &mut descriptor,
                    ptr::null_mut()
                ),
                0
            );
            let _descriptor = Descriptor(descriptor);
            let mut present = 0;
            let mut defaulted = 0;
            let mut dacl = ptr::null_mut();
            assert_ne!(
                Security::GetSecurityDescriptorDacl(
                    descriptor,
                    &mut present,
                    &mut dacl,
                    &mut defaulted
                ),
                0
            );
            assert!(present != 0 && !dacl.is_null());
            assert_eq!(
                SetSecurityInfo(
                    file.as_raw_handle() as HANDLE,
                    SE_FILE_OBJECT,
                    Security::DACL_SECURITY_INFORMATION
                        | Security::PROTECTED_DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    dacl,
                    ptr::null()
                ),
                0
            );
        }
    }

    #[test]
    fn locked_pending_refuses_before_publication_and_retry_has_one_link() {
        let f = Fixture::new();
        let target = f.0.join("client.json");
        let recovery = f.0.join(".client-native-backup-1");
        crate::board::state::private_dir(&recovery).unwrap();
        let (pending, previous) = (recovery.join("pending"), recovery.join("previous"));
        crate::board::state::atomic_create(&target, b"before").unwrap();
        crate::board::state::atomic_create(&pending, b"after").unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&pending)
            .unwrap();
        assert!(replace_preserving(&target, &pending, &previous).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"before");
        assert!(!previous.exists());
        assert_eq!(fs::read_dir(&f.0).unwrap().count(), 2);
        drop(held);
        assert_eq!(fs::read(&pending).unwrap(), b"after");
        replace_preserving(&target, &pending, &previous).unwrap();
        assert!(!pending.exists());
        assert_eq!(read_optional(&target).unwrap().unwrap(), b"after");
        windows_config_security::validate(&fs::File::open(&target).unwrap(), false).unwrap();
        assert_eq!(fs::read(&previous).unwrap(), b"before");
        assert_eq!(fs::read_dir(&f.0).unwrap().count(), 2);
    }

    #[test]
    fn ordinary_client_created_file_keeps_its_default_owner() {
        // Isolate from host-specific Temp ACLs that may grant other accounts
        // write access; the client file itself still uses fs::write defaults.
        let f = Fixture::new();
        let path = f.0.join("client.json");
        // Match client applications: inherit the normal parent ACL and token
        // default owner, including Administrators for an elevated process.
        fs::write(&path, b"before").unwrap();
        let backup = write_config(&path, b"before", b"after").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"after");
        assert_eq!(fs::read(&backup).unwrap(), b"before");
    }

    #[test]
    fn ordinary_inherited_system_and_administrator_acl_is_accepted() {
        let f = Fixture::new();
        let directory = opened(&f.0, true);
        set_acl(
            &directory,
            "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
        );
        let path = f.0.join("client.json");
        fs::write(&path, b"before").unwrap();
        let file = opened(&path, false);
        // Leave the client-created file's token-default ownership untouched.
        assert!(crate::credentials::windows_security::validate(&file).is_err());
        drop(file);
        let backup = write_config(&path, b"before", b"after").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"after");
        assert_eq!(fs::read(&backup).unwrap(), b"before");
    }

    #[test]
    fn a_file_other_accounts_may_write_is_edited_keeping_its_acl_with_a_private_backup() {
        // Issue #1545: the client already trusts this file as it is; the
        // edit keeps its ACL (never loosened, never changed) and the backup
        // of the displaced file is this user's alone.
        let f = Fixture::new();
        let path = f.0.join("client.json");
        crate::board::state::atomic_create(&path, b"before").unwrap();
        set_acl(&opened(&path, false), "D:P(A;;FA;;;OW)(A;;FW;;;WD)");
        let backup = write_config(&path, b"before", b"after").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"after");
        assert_eq!(fs::read(&backup).unwrap(), b"before");
        // The target still grants Everyone write, exactly as before.
        assert!(windows_config_security::validate(&fs::File::open(&path).unwrap(), false).is_err());
        windows_config_security::validate(&fs::File::open(&path).unwrap(), true).unwrap();
        // The backup is private, so its completion is recorded and pruning works.
        windows_config_security::validate(&fs::File::open(&backup).unwrap(), false).unwrap();
        assert!(backup.parent().unwrap().join(COMPLETION).is_file());
    }

    #[test]
    fn a_store_desktop_config_with_an_inherited_package_capability_ace_is_edited() {
        // The Store (MSIX) Claude Desktop folder grants a package capability
        // SID (S-1-15-3-*) full control by inheritance, so the config Desktop
        // creates there carries it; that file is the client's own.
        let f = Fixture::new();
        let directory = opened(&f.0, true);
        set_acl(
            &directory,
            "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-15-3-1024-1065365936-1281604716-3511738428-1654721687-432734479-3232135806-4053264122-3456934681)",
        );
        let path = f.0.join("claude_desktop_config.json");
        fs::write(&path, b"before").unwrap();
        // The inherited capability ACE is really there: the strict check sees it.
        let strict =
            || windows_config_security::validate(&fs::File::open(&path).unwrap(), false).is_err();
        assert!(strict());
        let backup = write_config(&path, b"before", b"after").unwrap();
        assert!(strict(), "the target keeps its ACL");
        assert_eq!(fs::read(&path).unwrap(), b"after");
        assert_eq!(fs::read(&backup).unwrap(), b"before");
        windows_config_security::validate(&fs::File::open(&backup).unwrap(), false).unwrap();
    }

    #[test]
    fn another_principals_read_only_acl_does_not_prevent_editing() {
        let f = Fixture::new();
        let path = f.0.join("client.json");
        crate::board::state::atomic_create(&path, b"before").unwrap();
        set_acl(&opened(&path, false), "D:P(A;;FA;;;OW)(A;;FR;;;WD)");
        let backup = write_config(&path, b"before", b"after").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"after");
        assert_eq!(fs::read(&backup).unwrap(), b"before");
    }

    #[test]
    fn a_hard_link_is_rejected_without_changing_either_name() {
        let f = Fixture::new();
        let path = f.0.join("client.json");
        crate::board::state::atomic_create(&path, b"before").unwrap();
        let link = f.0.join("other.json");
        fs::hard_link(&path, &link).unwrap();
        assert!(write_config(&path, b"before", b"after").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"before");
        assert_eq!(fs::read(&link).unwrap(), b"before");
    }
}

#[test]
fn a_foreign_owned_config_names_the_least_privilege_fix_for_its_folder() {
    let file = "/home/u/.codex/config.toml";
    let folder = "/home/u/.codex";
    let replace = "copy=$(mktemp '/home/u/.codex/config.toml.XXXXXX') && cp '/home/u/.codex/config.toml' \"$copy\" && mv -f \"$copy\" '/home/u/.codex/config.toml'";
    let line = |case| foreign_owner_refusal(file, file, folder, case, "u", "root");
    // A folder this user can write: a copy it owns replaces the file.
    let writable = line(ForeignOwner::Writable);
    assert!(
        writable.ends_with(&format!("(no root needed): {replace}")),
        "{writable}"
    );
    // A folder it owns but cannot write: it makes it writable first.
    let read_only = line(ForeignOwner::OwnedNotWritable);
    assert!(
        read_only.ends_with(&format!(
            "(no root needed): chmod u+wx '{folder}' && {replace}"
        )),
        "{read_only}"
    );
    for line in [&writable, &read_only] {
        assert!(!line.contains("sudo"), "{line}");
    }
    // Only root can change who owns a file. The command is for an
    // administrator, so it names this account, never `$USER` (which would be
    // the administrator in their shell): in a shared sticky folder the file
    // alone, otherwise the folder too, where the write makes its recovery
    // files; and the line says why root is needed.
    let shared = line(ForeignOwner::SharedSticky);
    assert!(
        shared.contains("only root can change who owns a file")
            && shared.ends_with(&format!("sudo chown 'u' '{file}'")),
        "{shared}"
    );
    let foreign = line(ForeignOwner::Foreign);
    assert!(
        foreign.contains("only root can change who owns them")
            && foreign.contains("inside u's home")
            && foreign.ends_with(&format!("sudo chown 'u' '{folder}' '{file}'")),
        "{foreign}"
    );
    // A folder outside the home (a system folder such as /etc): taking it
    // over would hand this user everything in it, so no command is offered.
    let system = foreign_owner_refusal(
        "/etc/x/config.toml",
        "/etc/x/config.toml",
        "/etc/x",
        ForeignOwner::ForeignOutsideHome,
        "u",
        "root",
    );
    assert!(
        system.contains("outside u's home")
            && system.contains("every other file in it")
            && !system.contains("chown")
            && !system.contains("sudo"),
        "{system}"
    );
    // A run as root is sent back to the file's owner: a copy made as root
    // would leave that account's config owned by root.
    let as_root = foreign_owner_refusal(file, file, folder, ForeignOwner::RunAsRoot, "root", "u");
    assert!(
        as_root.ends_with("run this again as u, without sudo") && !as_root.contains("cp '"),
        "{as_root}"
    );
    for line in [&writable, &read_only, &shared, &foreign, &system, &as_root] {
        assert!(!line.contains("$USER"), "{line}");
        assert!(!line.contains("run this as its owner"), "{line}");
    }
    // An account name with a quote is escaped for the shell.
    let odd = foreign_owner_refusal(file, file, folder, ForeignOwner::Foreign, "o'k", "root");
    assert!(odd.contains("sudo chown 'o'\\''k' "), "{odd}");
}

#[test]
fn only_a_folder_in_a_real_home_may_be_given_to_this_user() {
    let home = Path::new("/home/u");
    assert!(inside_home(Path::new("/home/u/.codex"), Some(home)));
    assert!(inside_home(Path::new("/home/u"), Some(home)));
    // Near misses: a sibling whose name starts the same, a system folder,
    // an account whose home is `/`, and one with no home at all.
    assert!(!inside_home(Path::new("/home/user2/.codex"), Some(home)));
    assert!(!inside_home(Path::new("/etc"), Some(home)));
    assert!(!inside_home(Path::new("/etc"), Some(Path::new("/"))));
    assert!(!inside_home(Path::new("/home/u/.codex"), None));
}

#[cfg(unix)]
#[test]
fn a_home_folder_comes_from_the_passwd_entry() {
    assert!(home_of(0).is_some_and(|home| home.is_absolute()));
    assert_eq!(home_of(3_999_999_999), None);
}

#[cfg(unix)]
#[test]
fn owner_labels_resolve_and_fall_back_to_the_number() {
    assert_eq!(owner_label(0), "root");
    // A uid with no account (not -2, 4294967294, which macOS gives nobody).
    assert_eq!(owner_label(3_999_999_999), "3999999999");
}

/// The app saves between the last comparison and the exchange: nobody may
/// conclude anything from the file, and the error says where the save is and
/// what to do with it.
#[test]
fn a_save_in_the_same_moment_is_kept_and_named() {
    let f = Fixture::new();
    let path = f.0.join("settings.json");
    crate::board::state::atomic_create(&path, b"before").unwrap();
    let error = write_raced(
        &path,
        b"before",
        b"after",
        || fs::write(&path, b"their save").unwrap(),
        Raced::Shared,
    )
    .unwrap_err();
    assert_eq!(error.left, Left::Uncertain, "{error:?}");
    assert_eq!(fs::read(&path).unwrap(), b"after");
    let kept = f.recovery().join("previous");
    assert_eq!(fs::read(&kept).unwrap(), b"their save");
    let real = |path: &Path| display_path(&fs::canonicalize(path).unwrap());
    assert_eq!(
        error.why,
        format!(
            "the app saved its settings at the same moment, and this change replaced that save. The settings from before the change are kept as {}. If the app shows the right settings after a restart, nothing else is needed; if something is missing, it is in that file",
            real(&kept)
        )
    );
}

/// What was replaced cannot be read right after the exchange: ours is in
/// place by then, so the error never says that nothing was changed.
#[test]
fn a_file_that_cannot_be_read_after_the_exchange_is_kept_and_named() {
    #[cfg(unix)]
    if rustix::process::getuid().is_root() {
        return; // It reads every file.
    }
    let f = Fixture::new();
    let path = f.0.join("settings.json");
    crate::board::state::atomic_create(&path, b"before").unwrap();
    let mut held = None;
    let error = write_raced_with(
        &path,
        b"before",
        b"after",
        || {},
        || held = Some(unreadable(&f.recovery().join("previous"))),
        Raced::Shared,
        Copies::Newest,
    )
    .unwrap_err();
    drop(held);
    assert_eq!(error.left, Left::Uncertain, "{error:?}");
    assert_eq!(fs::read(&path).unwrap(), b"after");
    assert!(error.why.contains("previous. If the app"), "{error:?}");
    assert!(!error.why.contains("nothing was changed"), "{error:?}");
}

/// Nobody can open the file until the result is dropped.
#[cfg(unix)]
fn unreadable(path: &Path) -> fs::File {
    use std::os::unix::fs::PermissionsExt;
    let file = fs::File::open(path).unwrap();
    file.set_permissions(fs::Permissions::from_mode(0o000))
        .unwrap();
    file
}
#[cfg(windows)]
fn unreadable(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    // A scanner may hold a file that has just been written.
    for _ in 0..100 {
        match fs::OpenOptions::new().read(true).share_mode(0).open(path) {
            Ok(file) => return file,
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    }
    panic!("{} stays in use", path.display());
}

/// A program that reads the replaced file for a moment delays the write and
/// does not fail it.
#[cfg(windows)]
#[test]
fn a_file_in_use_right_after_the_exchange_is_waited_for() {
    let f = Fixture::new();
    let path = f.0.join("settings.json");
    crate::board::state::atomic_create(&path, b"before").unwrap();
    let kept = write_raced_with(
        &path,
        b"before",
        b"after",
        || {},
        // It lets go when the first read has been refused, not before.
        || MARKER_READER.set(Some(unreadable(&f.recovery().join("previous")))),
        Raced::Shared,
        Copies::Newest,
    )
    .unwrap();
    assert!(MARKER_READER.take().is_none(), "no read was refused");
    assert_eq!(fs::read(&path).unwrap(), b"after");
    assert_eq!(fs::read(kept).unwrap(), b"before");
}

#[test]
fn a_shared_file_that_is_missing_is_created_and_never_replaced() {
    let f = Fixture::new();
    let path = f.0.join("settings.json");
    write_shared(&path, b"", b"after", Copies::Newest).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"after");
    let error = write_shared(&path, b"", b"again", Copies::Newest).unwrap_err();
    assert_eq!(error.left, Left::Untouched, "{error:?}");
    assert_eq!(fs::read(&path).unwrap(), b"after");
}

/// A missing file gets its second name only where the file system has no
/// exclusive rename, never after a refusal of this file.
#[cfg(unix)]
#[test]
fn a_missing_operation_is_told_from_a_refused_file() {
    let error = std::io::Error::from_raw_os_error;
    for code in [libc::EINVAL, libc::ENOSYS, libc::ENOTSUP, libc::EOPNOTSUPP] {
        assert!(crate::setup::files::unsupported(&error(code)), "{code}");
    }
    for code in [libc::EEXIST, libc::EACCES, libc::EPERM, libc::ENOENT] {
        assert!(!crate::setup::files::unsupported(&error(code)), "{code}");
    }
}

/// What a write says it left behind, for everything that can happen to the
/// file right after ours was put in place. Only a file that is there and is
/// not ours proves that the app saved it.
#[test]
fn a_write_says_what_it_left_behind() {
    for existed in [true, false] {
        for (then, left) in [(Some("their save"), Left::Theirs), (None, Left::Uncertain)] {
            let f = Fixture::new();
            let path = f.0.join("settings.json");
            let before: &[u8] = if existed { b"before" } else { b"" };
            if existed {
                crate::board::state::atomic_create(&path, before).unwrap();
            }
            let error = write_raced_with(
                &path,
                before,
                b"after",
                || {},
                || match then {
                    Some(text) => fs::write(&path, text).unwrap(),
                    None => fs::remove_file(&path).unwrap(),
                },
                Raced::Shared,
                Copies::Newest,
            )
            .unwrap_err();
            assert_eq!(error.left, left, "{existed} {then:?} {error:?}");
            let newer = error.why.contains("newer content was preserved");
            assert_eq!(newer, then.is_some(), "{error:?}");
            assert_eq!(
                fs::read_to_string(&path).ok().as_deref(),
                then,
                "{existed} {error:?}"
            );
            // The earlier file is kept, and named, whatever happened.
            if existed {
                let recovery = f.recovery();
                let shown = display_path(&fs::canonicalize(&recovery).unwrap());
                assert!(error.why.contains(&shown), "{error:?}");
                assert_eq!(fs::read(recovery.join("previous")).unwrap(), before);
            }
        }
    }
}
