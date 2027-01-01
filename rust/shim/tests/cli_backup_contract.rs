#![forbid(unsafe_code)]
//! Backup without a database: help, refusals, file mode and every deferral.
//! Explicit-DSN dumps are proven against the Python oracle by the CLI harness
//! (`rust/cli_harness --row backup`), which needs a disposable PostgreSQL.
#[path = "common/cli.rs"]
mod cli;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// Every refusal before an effect ends with this, on stderr, exit 2.
const NOTHING: &str = "No backup was written";
const SKIPPED: &str =
    "bank dump:     skipped (no database configured — file-mode state archived only)\n";

#[cfg(any(windows, target_os = "linux"))]
fn in_ci() -> bool {
    std::env::var_os("CI").is_some() || std::env::var_os("GITHUB_ACTIONS").is_some()
}

#[cfg(windows)]
fn symlink_created(result: std::io::Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(error) if error.raw_os_error() == Some(1314) && !in_ci() => {
            eprintln!("Windows symlink fixture unverified locally: privilege unavailable (1314)");
            false
        }
        Err(error) => panic!("Windows symlink fixture failed: {error}"),
    }
}

struct Home(PathBuf);

impl Home {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("backup-{label}-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn listing(&self) -> Vec<String> {
        let mut names = Vec::new();
        collect(&self.0, &self.0, &mut names);
        names.sort();
        names
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn collect(root: &Path, dir: &Path, names: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        names.push(path.strip_prefix(root).unwrap().display().to_string());
        if path.is_dir() && !path.is_symlink() {
            collect(root, &path, names);
        }
    }
}

fn command(home: &Path) -> Command {
    let mut command = cli::cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")));
    command
        .arg("backup")
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("COLUMNS", "80")
        // Never a Docker bank on this host: a program that does not exist.
        .env("PSEUDOLIFE_DOCKER", home.join("no-docker"));
    command
}

fn run(home: &Path, arguments: &[&str]) -> Output {
    command(home).args(arguments).output().unwrap()
}

/// `backup failed: <cause>. No backup was written`, exit 2, nothing written.
fn assert_refusal(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert!(stderr.starts_with("backup failed: "), "{stderr}");
    assert!(stderr.trim_end().ends_with(NOTHING), "{stderr}");
    stderr
}

/// The shared lite-tier refusal as backup prints it.
fn lite_refusal(bank: &Path) -> String {
    format!(
        "backup failed: {} {NOTHING}",
        pseudolife_stdio::cli::retired::lite_bank_refusal(bank)
    )
}

fn assert_refused_before_effects(home: &Home, arguments: &[&str]) -> String {
    let before = home.listing();
    let output = run(home.path(), arguments);
    let stderr = assert_refusal(&output);
    assert_eq!(home.listing(), before, "{arguments:?} changed the home");
    stderr
}

fn assert_refused(home: &Home, argument: &str) {
    let before = home.listing();
    let output = run(home.path(), &["--data-dir", argument]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        cli::native_text(&format!(
            "data dir {argument} does not exist — nothing to back up. \
             If this is a Docker install, Docker or its bank containers may be unavailable; \
             start Docker and retry, or pass --container <postgres>.\n"
        ))
    );
    assert_eq!(home.listing(), before);
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

#[test]
fn captured_public_help_precedes_bank_resolution() {
    let home = Home::new("help");
    let output = run(home.path(), &["--help"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        output.stdout,
        cli::native_text(include_str!("../src/cli/backup_help.txt"))
    );
    assert!(output.stderr.is_empty());
    assert!(home.listing().is_empty());
}

#[test]
fn help_accepts_default_and_wide_columns() {
    let home = Home::new("width");
    for columns in [Some("120"), None] {
        let mut command = command(home.path());
        match columns {
            Some(value) => command.env("COLUMNS", value),
            None => command.env_remove("COLUMNS"),
        };
        let output = command.arg("--help").output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("Back up the memory bank")
        );
    }
    assert!(home.listing().is_empty());
}

#[test]
fn argparse_spellings_and_parent_paths_archive_the_selected_tree() {
    let separator = std::path::MAIN_SEPARATOR;
    let parent = format!("bank{separator}sub{separator}..{separator}.");
    for arguments in [
        vec![format!("--data-dir={parent}"), "--out=backup".into()],
        vec![
            "--data-dir=absent".into(),
            "--data".into(),
            parent.clone(),
            "--o".into(),
            "backup".into(),
        ],
        vec![
            "--data-dir".into(),
            parent,
            "--out".into(),
            format!("bank{separator}sub{separator}..{separator}backups"),
            "--keep=1e3".into(),
        ],
    ] {
        // Each spelling needs a fresh output: Python's Windows rename refuses
        // an archive with the same second's timestamp from a preceding run.
        let home = Home::new("argv");
        let bank = home.path().join("bank");
        fs::create_dir_all(bank.join("sub")).unwrap();
        fs::write(bank.join("state.json"), "state").unwrap();
        let output = command(home.path()).args(&arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{arguments:?}: {output:?}");
        assert!(output.stderr.is_empty());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let state = stdout
            .lines()
            .find_map(|line| line.strip_prefix("state archive: "))
            .unwrap();
        assert!(
            members(&home.path().join(state))
                .iter()
                .any(|(name, data)| name == "state.json" && data == b"state")
        );
    }
}

#[test]
fn missing_canonical_paths_are_refused_verbatim() {
    let home = Home::new("missing");
    fs::create_dir(home.path().join("anchor")).unwrap();
    assert_refused(&home, &text(&home.path().join("missing-bank")));
    assert_refused(
        &home,
        &text(&home.path().join("anchor").join("..").join("missing.µ")),
    );
    assert_refused(&home, "relative-missing-µ");
}

#[test]
fn invalid_argv_reports_argparse_usage_without_effects() {
    let home = Home::new("invalid-argv");
    for arguments in [
        vec!["--out"],
        vec!["--out", "-x"],
        vec!["extra"],
        vec!["--keep=oops"],
        vec!["-h=hh"],
    ] {
        let output = run(home.path(), &arguments);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("pseudolife-mcp backup: error:")
        );
        assert!(home.listing().is_empty());
    }
}

#[test]
fn the_embedded_tier_is_refused_before_any_effect() {
    let home = Home::new("embedded");
    let pgdata = home.path().join("bank").join("embedded_pg");
    fs::create_dir_all(&pgdata).unwrap();
    fs::write(pgdata.join("PG_VERSION"), "18\n").unwrap();
    let bank = home.path().join("bank");
    let stderr = assert_refused_before_effects(&home, &["--data-dir", &text(&bank)]);
    assert_eq!(stderr.trim_end(), lite_refusal(&bank), "{stderr}");
    // No argument and the per-user lite directory: alone (it also holds the
    // installed client) it is no bank, and ./data is backed up.
    let lite = if cfg!(windows) {
        home.path()
            .join("AppData")
            .join("Local")
            .join("pseudolife-mcp")
    } else if cfg!(target_os = "macos") {
        home.path()
            .join("Library")
            .join("Application Support")
            .join("pseudolife-mcp")
    } else {
        home.path()
            .join(".local")
            .join("share")
            .join("pseudolife-mcp")
    };
    fs::create_dir_all(&lite).unwrap();
    assert_refused(&home, "data");
    let output = run(home.path(), &[]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    // With a lite bank in it, the refusal names it.
    fs::create_dir_all(lite.join("embedded_pg")).unwrap();
    fs::write(lite.join("embedded_pg").join("PG_VERSION"), "18\n").unwrap();
    let stderr = assert_refused_before_effects(&home, &[]);
    assert_eq!(stderr.trim_end(), lite_refusal(&lite), "{stderr}");
}

#[test]
fn outputs_that_would_archive_themselves_are_refused() {
    let home = Home::new("nested");
    let bank = home.path().join("bank");
    fs::create_dir_all(bank.join("sub")).unwrap();
    fs::write(bank.join("config.yaml"), "x").unwrap();
    let bank_text = text(&bank);
    let parent = text(&bank.join("sub").join("..").join("sub"));
    for out in [
        bank_text.clone(),
        text(&bank.join("sub").join("bk")),
        text(&bank.join("new-child").join("bk")),
        text(&bank.join("sub").join("..").join("new-child").join("bk")),
    ] {
        assert_refused_before_effects(&home, &["--data-dir", &bank_text, "--out", &out]);
    }
    let output = run(home.path(), &["--data-dir", &parent]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

#[cfg(unix)]
#[test]
fn parent_after_missing_component_still_resolves_later_symlinks() {
    let home = Home::new("parent-symlink");
    let bank = home.path().join("bank");
    fs::create_dir_all(bank.join("sub")).unwrap();
    fs::write(bank.join("state"), "state").unwrap();
    std::os::unix::fs::symlink(bank.join("sub"), home.path().join("alias")).unwrap();
    let out = home.path().join("missing/../alias/bk");
    assert_refused_before_effects(&home, &["--data-dir", &text(&bank), "--out", &text(&out)]);
    // Creating the missing ancestor could also make a currently broken
    // symlink resolve into the tree after admission.
    fs::remove_file(home.path().join("alias")).unwrap();
    std::os::unix::fs::symlink("missing/../bank/sub", home.path().join("alias")).unwrap();
    assert_refused_before_effects(&home, &["--data-dir", &text(&bank), "--out", &text(&out)]);
}

#[test]
fn hard_links_in_the_tree_are_archived() {
    let home = Home::new("hardlink");
    let bank = home.path().join("bank");
    fs::create_dir_all(bank.join("sub")).unwrap();
    fs::write(bank.join("sub").join("a"), "x").unwrap();
    fs::hard_link(bank.join("sub").join("a"), bank.join("b")).unwrap();
    let output = run(home.path(), &["--data-dir", &text(&bank)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let archive = fs::read_dir(bank.join("backups"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let reader = fs::File::open(archive).unwrap();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(reader));
    let kinds: Vec<_> = archive
        .entries()
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.path().unwrap().into_owned(),
                entry.header().entry_type(),
                entry.link_name().unwrap().map(|name| name.into_owned()),
            )
        })
        .collect();
    assert_eq!(
        kinds
            .iter()
            .filter(|(_, kind, _)| *kind == tar::EntryType::Regular)
            .count(),
        1
    );
    assert_eq!(
        kinds
            .iter()
            .filter(|(_, kind, _)| *kind == tar::EntryType::Link)
            .count(),
        1
    );
    assert!(
        kinds
            .iter()
            .any(|(name, kind, link)| name == Path::new("sub/a")
                && *kind == tar::EntryType::Link
                && link.as_deref() == Some(Path::new("b")))
    );
}

#[cfg(unix)]
#[test]
fn symlink_loops_and_aliased_outputs_are_refused() {
    let home = Home::new("symlink");
    let bank = home.path().join("bank");
    fs::create_dir_all(bank.join("sub")).unwrap();
    std::os::unix::fs::symlink("loop", bank.join("loop")).unwrap();
    assert_refused_before_effects(&home, &["--data-dir", &text(&bank)]);
    fs::remove_file(bank.join("loop")).unwrap();
    // An output reached through an outside alias of an archived child.
    std::os::unix::fs::symlink(bank.join("sub"), home.path().join("alias")).unwrap();
    let out = text(&home.path().join("alias").join("bk"));
    assert_refused_before_effects(&home, &["--data-dir", &text(&bank), "--out", &out]);
}

#[cfg(windows)]
fn python() -> PathBuf {
    std::env::var_os("PSEUDOLIFE_MCP_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("python"))
}

#[cfg(windows)]
#[test]
fn tz_overrides_match_python_crt_timestamp_names() {
    for tz in [
        "",
        "UTC0",
        "GMT0",
        "JST-9",
        "IST-5:30",
        "PST8PDT",
        "Europe/Paris",
        "nonsense",
    ] {
        let home = Home::new("tz");
        let bank = home.path().join("bank");
        fs::create_dir(&bank).unwrap();
        let stamp = || {
            let output = Command::new(python())
                .env("TZ", tz)
                .args(["-c", "import time; print(time.strftime('%Y%m%d-%H%M%S'))"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let before = stamp();
        let output = command(home.path())
            .env("TZ", tz)
            .args(["--data-dir", &text(&bank)])
            .output()
            .unwrap();
        let after = stamp();
        assert_eq!(output.status.code(), Some(0), "TZ={tz:?} {output:?}");
        let name = fs::read_dir(bank.join("backups"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name()
            .into_string()
            .unwrap();
        let actual = name
            .strip_prefix("pseudolife_lite_state-")
            .unwrap()
            .strip_suffix(".tar.gz")
            .unwrap();
        assert!(
            actual >= before.as_str() && actual <= after.as_str(),
            "TZ={tz:?}: {before} <= {actual} <= {after}"
        );
    }
}

#[cfg(windows)]
#[test]
fn unicode_rotation_matches_python_and_preserves_unrelated_files() {
    let home = Home::new("glob");
    let bank = home.path().join("bank");
    let backups = bank.join("backups");
    fs::create_dir_all(&backups).unwrap();
    let matched = [
        "pseudolıfe_lite_state-old.tar.gz",
        "pseudolİfe_lite_state-old.tar.gz",
        "pſeudolife_lite_state-old.tar.gz",
        "PSEUDOLIFE_LITE_STATE-old.TAR.GZ",
    ];
    for name in matched
        .into_iter()
        .chain(["注意.txt", "pseudolife_lite_state-old.tar.gż"])
    {
        let path = backups.join(name);
        fs::write(&path, "x").unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH))
            .unwrap();
    }
    let output = run(home.path(), &["--data-dir", &text(&bank)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    for name in matched {
        assert!(!backups.join(name).exists(), "{name}");
    }
    for name in ["注意.txt", "pseudolife_lite_state-old.tar.gż"] {
        assert_eq!(fs::read(backups.join(name)).unwrap(), b"x");
    }
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let output = Command::new("cmd")
        .args(["/C", "mklink", "/J", &text(link), &text(target)])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[cfg(windows)]
#[test]
fn internal_junctions_roundtrip_as_python_directories() {
    let home = Home::new("junction");
    let bank = home.path().join("bank");
    fs::create_dir_all(bank.join("directory")).unwrap();
    fs::write(bank.join("directory/regular"), b"durable state").unwrap();
    fs::hard_link(bank.join("directory/regular"), bank.join("hardlink")).unwrap();
    junction(&bank.join("junction"), &bank.join("directory"));
    let output = run(home.path(), &["--data-dir", &text(&bank)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let archive = fs::read_dir(bank.join("backups"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let restored = home.path().join("restored");
    let output = Command::new(python()).args(["-c", r#"
import os, stat, sys, tarfile
from pathlib import Path
source, archive, restored = map(Path, sys.argv[1:])
with tarfile.open(archive) as tar:
    junction = tar.getmember('junction')
    assert junction.isdir(), junction
    tar.extractall(restored, filter='fully_trusted')
for name in ('directory', 'directory/regular', 'hardlink', 'junction', 'junction/regular'):
    a, b = os.lstat(source / name), os.lstat(restored / name)
    assert (stat.S_IFMT(a.st_mode), stat.S_IMODE(a.st_mode), a.st_uid, a.st_gid) == (stat.S_IFMT(b.st_mode), stat.S_IMODE(b.st_mode), b.st_uid, b.st_gid), name
    if stat.S_ISREG(a.st_mode):
        assert (source / name).read_bytes() == (restored / name).read_bytes(), name
assert os.path.samefile(restored / 'directory/regular', restored / 'hardlink')
assert os.path.samefile(restored / 'directory/regular', restored / 'junction/regular')
"#, &text(&bank), &text(&archive), &text(&restored)]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    fs::remove_dir(bank.join("junction")).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_symlinks_roundtrip_without_following_external_targets() {
    let home = Home::new("windows-links");
    let bank = home.path().join("bank");
    fs::create_dir(&bank).unwrap();
    fs::write(home.path().join("outside"), b"outside state").unwrap();
    if !symlink_created(std::os::windows::fs::symlink_file(
        home.path().join("outside"),
        bank.join("file-link"),
    )) {
        return;
    }
    if !symlink_created(std::os::windows::fs::symlink_file(
        "absent",
        bank.join("dangling"),
    )) || !symlink_created(std::os::windows::fs::symlink_dir(
        home.path(),
        bank.join("directory-link"),
    )) {
        return;
    }
    let output = run(home.path(), &["--data-dir", &text(&bank)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let archive = fs::read_dir(bank.join("backups"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let restored = home.path().join("restored");
    let output = Command::new(python()).args(["-c", r#"
import os, stat, sys, tarfile
from pathlib import Path
source, archive, restored = map(Path, sys.argv[1:])
with tarfile.open(archive) as tar:
    assert all(member.issym() for member in tar.getmembers())
    tar.extractall(restored, filter='fully_trusted')
for name in ('file-link', 'dangling', 'directory-link'):
    a, b = os.lstat(source / name), os.lstat(restored / name)
    assert (stat.S_IFMT(a.st_mode), stat.S_IMODE(a.st_mode), a.st_uid, a.st_gid) == (stat.S_IFMT(b.st_mode), stat.S_IMODE(b.st_mode), b.st_uid, b.st_gid), name
    assert os.readlink(source / name) == os.readlink(restored / name), name
"#, &text(&bank), &text(&archive), &text(&restored)]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[cfg(windows)]
#[test]
fn external_and_cyclic_junctions_refuse_before_effects() {
    let home = Home::new("junction-boundary");
    let bank = home.path().join("bank");
    let outside = home.path().join("outside");
    fs::create_dir(&bank).unwrap();
    fs::create_dir(&outside).unwrap();
    for target in [&outside, &bank] {
        junction(&bank.join("junction"), target);
        let output = run(home.path(), &["--data-dir", &text(&bank)]);
        assert_refusal(&output);
        assert!(!bank.join("backups").exists());
        fs::remove_dir(bank.join("junction")).unwrap();
    }
}

fn members(archive: &Path) -> Vec<(String, Vec<u8>)> {
    let file = fs::File::open(archive).unwrap();
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut members = Vec::new();
    for entry in tar.entries().unwrap() {
        let mut entry = entry.unwrap();
        let name = entry
            .path()
            .unwrap()
            .display()
            .to_string()
            .replace('\\', "/");
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        members.push((name, data));
    }
    members
}

#[test]
fn a_stamp_another_backup_already_holds_is_refused_and_left_alone() {
    // #2073: a backup never replaces another's files. Another backup's state
    // archive holds every stamp this run could start in.
    let home = Home::new("same-stamp");
    let bank = home.path().join("bank");
    let backups = bank.join("backups");
    fs::create_dir_all(&backups).unwrap();
    fs::write(
        bank.join("config.yaml"),
        "name: x
",
    )
    .unwrap();
    let now = chrono::Local::now();
    let mut names: Vec<String> = (-2..120)
        .map(|offset| {
            let stamp = now + chrono::Duration::seconds(offset);
            format!(
                "pseudolife_lite_state-{}.tar.gz",
                stamp.format("%Y%m%d-%H%M%S")
            )
        })
        .collect();
    for name in &names {
        fs::write(backups.join(name), "another backup").unwrap();
    }
    let mut backup = command(home.path());
    // Derive the child's stamp in the zone used for the occupied names.
    if let Some(zone) = std::env::var_os("TZ") {
        backup.env("TZ", zone);
    }
    let output = backup.args(["--data-dir", &text(&bank)]).output().unwrap();
    let stderr = assert_refusal(&output);
    assert!(
        stderr.contains(&format!("already exists in {}", backups.display()))
            && stderr.contains("a backup never replaces another's files"),
        "{stderr}"
    );
    let mut left: Vec<String> = fs::read_dir(&backups)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    names.sort();
    assert_eq!(left, names);
    for name in &names {
        assert_eq!(
            fs::read_to_string(backups.join(name)).unwrap(),
            "another backup"
        );
    }
}

#[test]
fn file_mode_archives_state_and_rotates_only_its_own_state_files() {
    let home = Home::new("file");
    let bank = home.path().join("bank");
    let backups = bank.join("backups");
    fs::create_dir_all(bank.join("notes-ü")).unwrap();
    fs::create_dir_all(bank.join("embedded_pg")).unwrap();
    fs::create_dir_all(&backups).unwrap();
    fs::write(bank.join("config.yaml"), "name: ✓\n").unwrap();
    fs::write(bank.join("B-top.txt"), "B").unwrap();
    fs::write(bank.join("a-top.txt"), "a").unwrap();
    fs::write(bank.join("notes-ü").join("a.txt"), "a").unwrap();
    fs::write(bank.join("notes-ü").join("B.txt"), "B").unwrap();
    fs::write(bank.join("embedded_pg").join("postmaster.opts"), "x").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
    for name in [
        "pseudolife_lite_state-20200101-000000.tar.gz",
        "pseudolife_lite_memory-20200101-000000.sql.gz",
        "pseudolife_memory-20200101-000000.sql.gz",
    ] {
        let file = fs::File::create(backups.join(name)).unwrap();
        file.set_modified(old).unwrap();
    }
    let output = run(home.path(), &["--data-dir", &text(&bank)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout)
        .unwrap()
        .replace("\r\n", "\n");
    let mut lines = stdout.lines();
    assert_eq!(format!("{}\n", lines.next().unwrap()), SKIPPED);
    let state = lines
        .next()
        .unwrap()
        .strip_prefix("state archive: ")
        .unwrap()
        .to_owned();
    let rotated = backups.join("pseudolife_lite_state-20200101-000000.tar.gz");
    assert_eq!(
        lines.next(),
        Some(format!("rotated out:   {}", text(&rotated)).as_str())
    );
    assert_eq!(lines.next(), None);
    let name = Path::new(&state).file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("pseudolife_lite_state-") && name.ends_with(".tar.gz"));
    assert_eq!(Path::new(&state).parent(), Some(backups.as_path()));
    assert!(!rotated.exists());
    assert!(
        backups
            .join("pseudolife_lite_memory-20200101-000000.sql.gz")
            .exists()
    );
    assert!(
        backups
            .join("pseudolife_memory-20200101-000000.sql.gz")
            .exists()
    );
    let names: Vec<_> = members(Path::new(&state))
        .into_iter()
        .map(|(name, data)| (name, String::from_utf8(data).unwrap()))
        .collect();
    // Top level sorts as Python sorts Path objects (case-folded on Windows);
    // inside a directory, sorted(os.listdir()) is code-point order everywhere.
    let top: [(&str, &str); 2] = if cfg!(windows) {
        [("a-top.txt", "a"), ("B-top.txt", "B")]
    } else {
        [("B-top.txt", "B"), ("a-top.txt", "a")]
    };
    let expected = [
        top[0],
        top[1],
        ("config.yaml", "name: ✓\n"),
        ("notes-ü/", ""),
        ("notes-ü/B.txt", "B"),
        ("notes-ü/a.txt", "a"),
    ];
    let names: Vec<(&str, &str)> = names
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_str()))
        .collect();
    assert_eq!(names, expected);
}

/// Back up `bank` with `--keep-days <days>` beside a pair from 30 days ago
/// and one from an hour ago. A run that prints a file as written still has
/// it, never prints it as rotated out, and removes exactly `rotated`.
fn assert_keep_days(label: &str, database: Option<&Path>, days: &str, rotated: &[&str]) {
    let home = Home::new(label);
    let bank = home.path().join("bank");
    let backups = bank.join("backups");
    fs::create_dir_all(&backups).unwrap();
    fs::write(bank.join("config.yaml"), "name: x\n").unwrap();
    let mut earlier = Vec::new();
    for (stamp, age) in [("20200101-000000", 30 * 86400), ("20200102-000000", 3600)] {
        for name in [
            format!("pseudolife_lite_memory-{stamp}.sql.gz"),
            format!("pseudolife_lite_state-{stamp}.tar.gz"),
        ] {
            fs::File::create(backups.join(&name))
                .unwrap()
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age))
                .unwrap();
            earlier.push(name);
        }
    }
    let mut command = command(home.path());
    if let Some(bin) = database {
        command
            .env("PATH", bin)
            .env("PSEUDOLIFE_MCP_DATABASE_URL", "postgresql://127.0.0.1:9/x");
    }
    let output = command
        .args(["--data-dir", &text(&bank), &format!("--keep-days={days}")])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let printed = |prefix: &str| -> Vec<PathBuf> {
        stdout
            .lines()
            .filter_map(|line| line.strip_prefix(prefix))
            .filter(|path| !path.starts_with("skipped"))
            .map(PathBuf::from)
            .collect()
    };
    let mut written = printed("bank dump:     ");
    written.extend(printed("state archive: "));
    assert_eq!(written.len(), 1 + usize::from(database.is_some()));
    let removed = printed("rotated out:   ");
    for path in &written {
        assert!(
            path.exists(),
            "keep {days}: this run's file is gone\n{stdout}"
        );
        assert!(!removed.contains(path), "keep {days}:\n{stdout}");
    }
    let expected: Vec<_> = rotated.iter().map(|name| backups.join(name)).collect();
    assert_eq!(removed, expected, "keep {days}:\n{stdout}");
    for name in &earlier {
        assert_eq!(
            backups.join(name).exists(),
            !rotated.contains(&name.as_str()),
            "keep {days}: {name}\n{stdout}"
        );
    }
}

const OLD_DUMP: &str = "pseudolife_lite_memory-20200101-000000.sql.gz";
const OLD_STATE: &str = "pseudolife_lite_state-20200101-000000.tar.gz";
const RECENT_DUMP: &str = "pseudolife_lite_memory-20200102-000000.sql.gz";
const RECENT_STATE: &str = "pseudolife_lite_state-20200102-000000.tar.gz";

#[test]
fn a_data_directory_backup_never_rotates_out_its_own_archive() {
    for days in ["0", "-0"] {
        assert_keep_days("own-state", None, days, &[OLD_STATE, RECENT_STATE]);
    }
    for days in ["1", "0.5"] {
        assert_keep_days("own-state", None, days, &[OLD_STATE]);
    }
}

/// `--keep-days -7`, typed for 7, removed every earlier backup.
#[test]
fn a_keep_days_below_zero_is_refused_before_anything_changes() {
    let home = Home::new("keep-below-zero");
    let bank = home.path().join("bank");
    let backups = bank.join("backups");
    fs::create_dir_all(&backups).unwrap();
    let month_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400);
    for name in [OLD_DUMP, OLD_STATE, RECENT_DUMP, RECENT_STATE] {
        let file = fs::File::create(backups.join(name)).unwrap();
        file.set_modified(month_ago).unwrap();
    }
    for (keep, value) in [
        (&["--keep-days", "-7"][..], "-7"),
        (&["--keep-days=-7"], "-7"),
        (&["--container", "bank", "--keep-days=-7"], "-7"),
        (&["--keep-days=-inf"], "-inf"),
        (&["--keep-days=nan"], "nan"),
    ] {
        let output = run(home.path(), &[&["--data-dir", &text(&bank)], keep].concat());
        assert_eq!(output.status.code(), Some(2), "{keep:?}: {output:?}");
        let said = String::from_utf8(output.stderr).unwrap();
        let expected = format!("argument --keep-days: must be 0 or more: '{value}'");
        assert!(said.contains(&expected), "{keep:?}: {said}");
        assert_eq!(fs::read_dir(&backups).unwrap().count(), 4, "{keep:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_database_backup_never_rotates_out_its_own_pair() {
    use std::os::unix::fs::PermissionsExt;
    let tools = Home::new("fake-pg-dump");
    let fake = tools.path().join("pg_dump");
    fs::write(&fake, "#!/bin/sh\necho 'SELECT 1;'\n").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let database = Some(tools.path());
    let rotated = [OLD_DUMP, RECENT_DUMP, OLD_STATE, RECENT_STATE];
    assert_keep_days("own-pair", database, "0", &rotated);
    assert_keep_days("own-pair", database, "1", &[OLD_DUMP, OLD_STATE]);
}

#[cfg(unix)]
#[test]
fn unix_archive_records_resolved_owner_names() {
    let home = Home::new("owners");
    let bank = home.path().join("bank");
    fs::create_dir(&bank).unwrap();
    fs::write(bank.join("state.json"), "state").unwrap();
    let output = run(home.path(), &["--data-dir", &text(&bank)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let archive = fs::read_dir(bank.join("backups"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let python = std::env::var_os("PSEUDOLIFE_MCP_PYTHON").unwrap_or_else(|| "python3".into());
    let output = Command::new(python)
        .args([
            "-c",
            r#"
import grp, pwd, sys, tarfile
with tarfile.open(sys.argv[1]) as archive:
    for member in archive.getmembers():
        try:
            uname = pwd.getpwuid(member.uid).pw_name
        except KeyError:
            uname = ''
        try:
            gname = grp.getgrgid(member.gid).gr_name
        except KeyError:
            gname = ''
        assert (member.uname, member.gname) == (uname, gname)
"#,
            &text(&archive),
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[cfg(windows)]
#[test]
fn windows_relative_outputs_cannot_hide_inside_the_source() {
    use std::path::{Component, Prefix};
    for label in ["dot", "nested-dot", "new-child", "drive-relative"] {
        let home = Home::new(label);
        let bank = home.path().join("bank");
        fs::create_dir_all(bank.join("sub/deeper")).unwrap();
        fs::write(bank.join("state"), "state").unwrap();
        let (cwd, out) = match label {
            "dot" => (bank.clone(), ".".to_owned()),
            "nested-dot" => (bank.join("sub/deeper"), ".".to_owned()),
            "new-child" => (bank.clone(), "new-child\\bk".to_owned()),
            _ => {
                let drive = match bank.components().next().unwrap() {
                    Component::Prefix(prefix) => match prefix.kind() {
                        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
                        _ => panic!("fixture requires a local drive"),
                    },
                    _ => panic!("fixture requires an absolute path"),
                };
                (bank.clone(), format!("{}:new-child\\bk", char::from(drive)))
            }
        };
        let data = if label == "dot" {
            ".".to_owned()
        } else {
            text(&bank)
        };
        let before = home.listing();
        let output = command(home.path())
            .current_dir(cwd)
            .args(["--data-dir", &data, "--out", &out])
            .output()
            .unwrap();
        assert_refusal(&output);
        assert!(output.stdout.is_empty());
        assert_eq!(home.listing(), before);
    }
}

#[cfg(windows)]
#[test]
fn windows_junction_parent_paths_cannot_bypass_output_containment() {
    let home = Home::new("junction-parent");
    let bank = home.path().join("bank");
    fs::create_dir_all(bank.join("sub")).unwrap();
    let target = home.path().join("x").join("y");
    fs::create_dir_all(&target).unwrap();
    let link = home.path().join("j");
    let output = Command::new("cmd")
        .args(["/C", "mklink", "/J", &text(&link), &text(&target)])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let out = link.join("..").join("bank/sub/bk");
    assert_refused_before_effects(&home, &["--data-dir", &text(&bank), "--out", &text(&out)]);
    fs::remove_dir(link).unwrap();
}

#[cfg(windows)]
#[test]
fn local_unc_output_alias_cannot_archive_its_own_partial_file() {
    use std::path::{Component, Prefix};
    let home = Home::new("unc-output-alias");
    let bank = home.path().join("bank");
    fs::create_dir_all(bank.join("sub")).unwrap();
    let canonical = fs::canonicalize(&bank).unwrap();
    let drive = match canonical.components().next().unwrap() {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
            _ => panic!("fixture requires a local drive"),
        },
        _ => panic!("fixture requires an absolute directory"),
    };
    let mut alias = PathBuf::from(format!(r"\\localhost\{}$", char::from(drive)));
    for component in canonical.components().skip(2) {
        alias.push(component.as_os_str());
    }
    if !alias.try_exists().unwrap_or(false) {
        assert!(
            std::env::var_os("CI").is_none() && std::env::var_os("GITHUB_ACTIONS").is_none(),
            "CI UNC alias fixture requires the local administrative share"
        );
        eprintln!("UNC alias fixture unverified locally: administrative share unavailable");
        return;
    }
    let out = alias.join("sub").join("bk");
    assert_refused_before_effects(&home, &["--data-dir", &text(&bank), "--out", &text(&out)]);
}

#[cfg(windows)]
#[test]
fn unc_share_rooted_in_archived_child_cannot_include_partial_file() {
    struct Share(String);
    impl Share {
        fn remove(&self) -> Output {
            Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command",
                    "$ErrorActionPreference='Stop'; Remove-SmbShare -Name $env:PSEUDOLIFE_TEST_SHARE_NAME -Force"])
                .env("PSEUDOLIFE_TEST_SHARE_NAME", &self.0)
                .output().unwrap()
        }
    }
    impl Drop for Share {
        fn drop(&mut self) {
            if !self.0.is_empty() {
                let _ = self.remove();
            }
        }
    }
    let home = Home::new("unc-child-share");
    let bank = home.path().join("bank");
    let child = bank.join("sub").join("nested");
    fs::create_dir_all(&child).unwrap();
    let name = format!("pseudolife-backup-{}", uuid::Uuid::new_v4());
    let creation = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command",
            "$ErrorActionPreference='Stop'; $sid=[System.Security.Principal.SecurityIdentifier]::new('S-1-1-0'); $account=$sid.Translate([System.Security.Principal.NTAccount]).Value; New-SmbShare -Name $env:PSEUDOLIFE_TEST_SHARE_NAME -Path $env:PSEUDOLIFE_TEST_SHARE_PATH -FullAccess $account | Out-Null"])
        .env("PSEUDOLIFE_TEST_SHARE_NAME", &name)
        .env("PSEUDOLIFE_TEST_SHARE_PATH", &child)
        .output().unwrap();
    if !creation.status.success() {
        assert!(
            std::env::var_os("CI").is_none() && std::env::var_os("GITHUB_ACTIONS").is_none(),
            "CI child-share fixture must be available: {creation:?}"
        );
        eprintln!("UNC child-share fixture unverified locally: SMB share creation unavailable");
        return;
    }
    let mut share = Share(name);
    let alias = PathBuf::from(format!(r"\\localhost\{}", share.0));
    let probe = alias.join("write-probe");
    fs::create_dir(&probe).unwrap();
    fs::remove_dir(&probe).unwrap();
    let out = alias.join("bk");
    assert_refused_before_effects(&home, &["--data-dir", &text(&bank), "--out", &text(&out)]);
    let removal = share.remove();
    assert!(removal.status.success(), "{removal:?}");
    share.0.clear();
}

#[cfg(unix)]
#[test]
fn non_utf8_discovery_paths_refuse_before_output_creation() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let home = Home::new("raw-discovery");
    let bank = home.path().join("bank");
    fs::create_dir(&bank).unwrap();
    fs::create_dir_all(
        home.path()
            .join(".pg0")
            .join("installation")
            .join(OsString::from_vec(b"version-\xff".to_vec())),
    )
    .unwrap();
    let before = home.listing();
    let output = command(home.path())
        .env(
            "PSEUDOLIFE_MCP_DATABASE_URL",
            "postgresql://unused@127.0.0.1:9/unused",
        )
        .env("PATH", home.path().join("no-bin"))
        .args(["--data-dir", &text(&bank)])
        .output()
        .unwrap();
    assert_refusal(&output);
    assert!(!bank.join("backups").exists());
    assert_eq!(home.listing(), before);
}

#[test]
fn columns_beyond_python_integer_limit_still_print_help() {
    let home = Home::new("long-columns");
    let before = home.listing();
    let output = command(home.path())
        .env("COLUMNS", "9".repeat(4301))
        .arg("--help")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("usage: pseudolife-mcp backup"));
    assert_eq!(home.listing(), before);
}

#[test]
fn malformed_columns_with_multiple_signs_keep_fallback_help() {
    let home = Home::new("malformed-columns");
    let ordinary = command(home.path()).arg("--help").output().unwrap();
    let malformed = command(home.path())
        .env("COLUMNS", format!("++{}", "9".repeat(4301)))
        .arg("--help")
        .output()
        .unwrap();
    assert_eq!(malformed.status.code(), ordinary.status.code());
    assert_eq!(malformed.stdout, ordinary.stdout);
    assert_eq!(malformed.stderr, ordinary.stderr);
}

#[cfg(unix)]
#[test]
fn non_utf8_path_discovery_are_refused_before_output_creation() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let home = Home::new("raw-path-discovery");
    let bank = home.path().join("bank");
    fs::create_dir(&bank).unwrap();
    let before = home.listing();
    let raw_path = home.path().join(OsString::from_vec(b"bin-\xff".to_vec()));
    let output = command(home.path())
        .env(
            "PSEUDOLIFE_MCP_DATABASE_URL",
            "postgresql://unused@127.0.0.1:9/unused",
        )
        .env("PATH", raw_path)
        .args(["--data-dir", &text(&bank)])
        .output()
        .unwrap();
    assert_refusal(&output);
    assert!(!bank.join("backups").exists());
    assert_eq!(home.listing(), before);
}

#[cfg(unix)]
#[test]
fn discovery_permission_errors_preserve_python_diagnostic_and_effects() {
    use std::os::unix::fs::PermissionsExt;
    for metadata_error in [false, true] {
        let home = Home::new("discovery");
        let bank = home.path().join("bank");
        let installation = home.path().join(".pg0").join("installation");
        fs::create_dir_all(&installation).unwrap();
        fs::create_dir(&bank).unwrap();
        let denied = if metadata_error {
            installation.parent().unwrap()
        } else {
            &installation
        };
        fs::set_permissions(denied, fs::Permissions::from_mode(0o0)).unwrap();
        let output = command(home.path())
            .env("PSEUDOLIFE_MCP_DATABASE_URL", "postgresql://unused")
            .args(["--data-dir", &text(&bank)])
            .output()
            .unwrap();
        fs::set_permissions(denied, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(
            output.stderr,
            format!(
                "PermissionError: [Errno 13] Permission denied: '{}'\n",
                installation.display()
            )
            .as_bytes()
        );
        assert!(bank.join("backups").is_dir());
        assert_eq!(fs::read_dir(bank.join("backups")).unwrap().count(), 0);
    }
}

#[cfg(unix)]
#[test]
fn raw_names_and_symlink_targets_are_preserved() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let home = Home::new("raw-names");
    let bank = home.path().join("bank");
    fs::create_dir(&bank).unwrap();
    let raw = OsString::from_vec(b"sort-\xff".to_vec());
    fs::write(bank.join(&raw), b"raw state").unwrap();
    fs::write(bank.join("sort-🚀"), b"unicode state").unwrap();
    std::os::unix::fs::symlink(&raw, bank.join("raw-target")).unwrap();
    let output = run(home.path(), &["--data-dir", &text(&bank)]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let archive = fs::read_dir(bank.join("backups"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let file = fs::File::open(archive).unwrap();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let names: Vec<_> = archive
        .entries()
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            if entry.header().entry_type() == tar::EntryType::Symlink {
                assert_eq!(entry.link_name_bytes().unwrap().as_ref(), b"sort-\xff");
            }
            entry.path_bytes().into_owned()
        })
        .collect();
    assert_eq!(
        names,
        [
            b"raw-target".to_vec(),
            b"sort-\xff".to_vec(),
            "sort-🚀".as_bytes().to_vec()
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn device_members_roundtrip_when_mknod_is_permitted() {
    let python = std::env::var_os("PSEUDOLIFE_MCP_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("python3"));
    let home = Home::new("devices");
    let output = Command::new(&python).args(["-c", r#"
import errno, os, shutil, stat, subprocess, sys, tarfile
from pathlib import Path
home, executable = map(Path, sys.argv[1:])
bank = home / 'bank'
bank.mkdir()
# This disposable bank contains no database and never opens either device.
worker = r'''
import errno, os, shutil, stat, sys, tarfile
from pathlib import Path
bank, restored = map(Path, sys.argv[2:])
if sys.argv[1] == 'create':
    try:
        os.mknod(bank / 'character', stat.S_IFCHR | 0o640, os.makedev(1, 3))
        os.mknod(bank / 'block', stat.S_IFBLK | 0o600, os.makedev(7, 0))
    except OSError as error:
        for name in ('character', 'block'):
            (bank / name).unlink(missing_ok=True)
        if error.errno in (errno.EPERM, errno.EACCES):
            sys.exit(77)
        raise
elif sys.argv[1] == 'restore':
    try:
        archive = next((bank / 'backups').glob('*.tar.gz'))
        with tarfile.open(archive) as tar:
            members = {member.name: member for member in tar.getmembers()}
            assert members['character'].ischr() and members['block'].isblk()
            tar.extractall(restored, filter='fully_trusted')
        for name in ('character', 'block'):
            a, b = os.lstat(bank / name), os.lstat(restored / name)
            assert (a.st_mode, a.st_uid, a.st_gid, a.st_rdev) == (b.st_mode, b.st_uid, b.st_gid, b.st_rdev), name
    finally:
        shutil.rmtree(restored, ignore_errors=True)
elif sys.argv[1] == 'cleanup':
    for name in ('character', 'block'):
        (bank / name).unlink(missing_ok=True)
'''
restored = home / 'restored'
def unavailable(reason):
    if 'CI' in os.environ or 'GITHUB_ACTIONS' in os.environ:
        raise RuntimeError('CI device round-trip requires ' + reason)
    print('device restore unverified locally: ' + reason)
    sys.exit(77)
if os.geteuid() == 0:
    prefix = [sys.executable]
else:
    sudo = shutil.which('sudo')
    if sudo is None:
        unavailable('sudo availability')
    prefix = [sudo, '-n', sys.executable]
    probe = subprocess.run([*prefix, '-c', 'pass'], capture_output=True)
    if probe.returncode:
        unavailable('non-interactive sudo permission')
def run(action):
    return subprocess.run([*prefix, '-c', worker, action, str(bank), str(restored)])
created = run('create')
if created.returncode == 77:
    unavailable('mknod permission')
created.check_returncode()
try:
    subprocess.run([str(executable), 'backup', '--data-dir', str(bank)], cwd=home,
        env={'HOME': str(home), 'COLUMNS': '80'}, check=True)
    run('restore').check_returncode()
finally:
    run('cleanup').check_returncode()
"#, &text(home.path()), env!("CARGO_BIN_EXE_pseudolife-stdio")]).output().unwrap();
    if output.status.code() == Some(77) && !in_ci() {
        eprintln!("{}", String::from_utf8_lossy(&output.stdout));
        return;
    }
    assert!(output.status.success(), "{output:?}");
    if !output.stdout.is_empty() {
        eprintln!("{}", String::from_utf8_lossy(&output.stdout));
    }
}

#[cfg(unix)]
#[test]
fn matching_raw_rotation_names_are_left_alone() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let home = Home::new("raw-rotation-output");
    let bank = home.path().join("bank");
    let backups = bank.join("backups");
    fs::create_dir_all(&backups).unwrap();
    let raw = OsString::from_vec(b"pseudolife_lite_state-old-\xff.tar.gz".to_vec());
    fs::write(backups.join(&raw), b"old state").unwrap();
    // Old enough to rotate, were its name readable.
    fs::File::options()
        .write(true)
        .open(backups.join(&raw))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 86400))
        .unwrap();
    // The backup is written, rotation never touches a name it cannot read,
    // and nothing undecodable is printed.
    let output = run(
        home.path(),
        &["--data-dir", &text(&bank), "--keep-days", "7"],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(backups.join(&raw).exists());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("rotated out"));
}

#[cfg(windows)]
#[test]
fn windows_symlink_flags_that_python_cannot_restore_refuse_before_effects() {
    use std::os::windows::ffi::OsStrExt;
    let home = Home::new("link-flags");
    let bank = home.path().join("bank");
    fs::create_dir(&bank).unwrap();
    let link = bank.join("link");
    if !symlink_created(std::os::windows::fs::symlink_dir("absent", &link)) {
        return;
    }
    let output = run(home.path(), &["--data-dir", &text(&bank)]);
    assert_refusal(&output);
    assert!(!bank.join("backups").exists());
    fs::remove_dir(&link).unwrap();
    fs::create_dir(bank.join("z-directory")).unwrap();
    if !symlink_created(std::os::windows::fs::symlink_dir("z-directory", &link)) {
        return;
    }
    let output = run(home.path(), &["--data-dir", &text(&bank)]);
    assert_refusal(&output);
    assert!(!bank.join("backups").exists());
    fs::remove_dir(&link).unwrap();
    let mut long_target = home.path().join("long-target");
    while long_target.as_os_str().encode_wide().count() < 280 {
        long_target.push("directory-component");
    }
    fs::create_dir_all(&long_target).unwrap();
    let long_target = fs::canonicalize(long_target).unwrap();
    if !symlink_created(std::os::windows::fs::symlink_dir(&long_target, &link)) {
        return;
    }
    let output = run(home.path(), &["--data-dir", &text(&bank)]);
    assert_refusal(&output);
    assert!(!bank.join("backups").exists());
    fs::remove_dir(&link).unwrap();
}

#[cfg(windows)]
#[test]
fn nested_self_junction_cycle_is_refused_with_output_outside_the_bank() {
    let home = Home::new("nested-cycle");
    let bank = home.path().join("bank");
    let directory = bank.join("a");
    let out = home.path().join("outside-backups");
    fs::create_dir_all(&directory).unwrap();
    let link = directory.join("j");
    junction(&link, &directory);
    assert_refused_before_effects(&home, &["--data-dir", &text(&bank), "--out", &text(&out)]);
    assert!(!out.exists());
    fs::remove_dir(link).unwrap();
}

#[test]
fn a_held_update_lock_refuses_a_docker_backup_naming_every_holder() {
    let home = Home::new("lock-busy");
    let data = home.path().join(".pseudolife-mcp");
    fs::create_dir(&data).unwrap();
    // Another update, restore, backup or move holds the update lock.
    let lock = fs::File::create(data.join("update.lock")).unwrap();
    lock.try_lock().unwrap();
    fs::write(data.join("update.lock.pid"), "4242\n").unwrap();
    let before = home.listing();
    let output = run(home.path(), &["--container", "pseudolife-mcp-postgres"]);
    drop(lock);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&cli::native_text(
            "backup failed: another pseudolife-mcp update, restore, backup or move is running (pid 4242); nothing was changed. Run this again when it has finished\n"
        ))
    );
    assert_eq!(home.listing(), before);
}

#[test]
fn docker_that_cannot_be_asked_never_becomes_a_backup_without_its_database() {
    let home = Home::new("docker-unknown");
    fs::create_dir(home.path().join("data")).unwrap();
    fs::write(home.path().join("data").join("config.yaml"), "x").unwrap();
    // A docker that is there but cannot run, as an engine that cannot be
    // reached answers no listing.
    let docker = home.path().join(if cfg!(windows) {
        "docker.exe"
    } else {
        "docker"
    });
    fs::write(&docker, b"not a program").unwrap();
    let before = home.listing();
    let output = command(home.path())
        .env("PSEUDOLIFE_DOCKER", &docker)
        .output()
        .unwrap();
    let stderr = assert_refusal(&output);
    assert!(
        stderr.starts_with(
            "backup failed: Docker is installed but could not be asked whether this host runs a Docker bank (docker ps -a failed: "
        ) && stderr.contains("cannot be started"),
        "{stderr}"
    );
    assert!(stderr.contains("pass --data-dir <directory>"), "{stderr}");
    assert_eq!(home.listing(), before);
    // Naming the data directory chooses the file tier.
    let output = command(home.path())
        .env("PSEUDOLIFE_DOCKER", &docker)
        .args(["--data-dir", "data"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .replace("\r\n", "\n")
            .starts_with(SKIPPED),
        "{output:?}"
    );
}

/// pg_dump finds the password in its own environment, never in argv (which
/// any account on the host can read), and a dump run leaves nothing another
/// account can read even under a permissive umask.
#[cfg(unix)]
#[test]
fn explicit_dsn_dump_keeps_the_password_out_of_argv_and_outputs_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new("private-dump");
    let bank = home.path().join("bank");
    fs::create_dir(&bank).unwrap();
    fs::write(bank.join("state.txt"), b"state").unwrap();
    let bin = home.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let record = home.path().join("record.txt");
    let fake = bin.join("pg_dump");
    let script = [
        "#!/bin/sh",
        "printf 'arg=%s\\n' \"$@\" > \"$RECORD\"",
        "printf 'PGPASSWORD=%s\\n' \"${PGPASSWORD-unset}\" >> \"$RECORD\"",
        "echo 'SELECT 1;'",
        "",
    ];
    fs::write(&fake, script.join("\n")).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    // umask 022 is the common default that leaves new files world-readable.
    let backup_with = |dsn: &str, extra: &[(&str, &str)]| {
        cli::cleared_command(Path::new("/bin/sh"))
            .args(["-c", "umask 022; exec \"$0\" \"$@\""])
            .arg(env!("CARGO_BIN_EXE_pseudolife-stdio"))
            .args(["backup", "--data-dir", &text(&bank)])
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("COLUMNS", "80")
            .env("PSEUDOLIFE_DOCKER", home.path().join("no-docker"))
            .env("PATH", &bin)
            .env("RECORD", &record)
            .env("PSEUDOLIFE_MCP_DATABASE_URL", dsn)
            .envs(extra.iter().copied())
            .output()
            .unwrap()
    };
    let backup = |dsn: &str| backup_with(dsn, &[]);
    // Secrets that only argv could carry, and a password a service would
    // displace, are refused before pg_dump starts.
    let service = "in that service's entry instead";
    for (dsn, extra, fix) in [
        ("host=127.0.0.1 sslpassword=key", &[][..], "service=<name>"),
        ("host=127.0.0.1 service=mine password=pw", &[], service),
        (
            "postgresql://owner:pw@127.0.0.1:9/bank",
            &[("PGSERVICE", "mine")],
            service,
        ),
    ] {
        let output = backup_with(dsn, extra);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.starts_with("backup failed: PSEUDOLIFE_MCP_DATABASE_URL carries")
                && stderr.contains(fix)
                && stderr.contains(NOTHING),
            "{stderr}"
        );
        assert!(!record.exists(), "pg_dump ran for {dsn}");
    }
    for (dsn, argv) in [
        (
            "postgresql://owner:s3cret%21@127.0.0.1:9/bank?sslmode=disable",
            "arg=--dbname\narg=postgresql://owner@127.0.0.1:9/bank?sslmode=disable\n",
        ),
        (
            "host=127.0.0.1 port=9 password='s3cret!' dbname=bank",
            "arg=--dbname\narg=host=127.0.0.1 port=9  dbname=bank\n",
        ),
        // Nothing but the password: libpq takes the rest from its defaults.
        ("password=s3cret!", ""),
    ] {
        let _ = fs::remove_dir_all(bank.join("backups"));
        let output = backup(dsn);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let recorded = fs::read_to_string(&record).unwrap();
        assert_eq!(
            recorded,
            format!("arg=--no-owner\narg=--no-acl\n{argv}PGPASSWORD=s3cret!\n"),
            "{dsn}"
        );
        let backups = bank.join("backups");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&backups), 0o700, "{dsn}");
        let mut written: Vec<_> = fs::read_dir(&backups)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        written.sort();
        assert_eq!(written.len(), 2, "{written:?}");
        for path in &written {
            assert_eq!(mode(path), 0o600, "{}", path.display());
        }
        let dump = written
            .iter()
            .find(|path| path.to_string_lossy().ends_with(".sql.gz"))
            .unwrap();
        let mut sql = String::new();
        flate2::read::GzDecoder::new(fs::File::open(dump).unwrap())
            .read_to_string(&mut sql)
            .unwrap();
        assert_eq!(sql, "SELECT 1;\n");
    }
    // A string without a password leaves an inherited PGPASSWORD alone.
    let _ = fs::remove_dir_all(bank.join("backups"));
    let output = backup_with(
        "postgresql://owner@127.0.0.1:9/bank",
        &[("PGPASSWORD", "inherited")],
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        fs::read_to_string(&record).unwrap(),
        "arg=--no-owner\narg=--no-acl\narg=--dbname\narg=postgresql://owner@127.0.0.1:9/bank\nPGPASSWORD=inherited\n"
    );
}
