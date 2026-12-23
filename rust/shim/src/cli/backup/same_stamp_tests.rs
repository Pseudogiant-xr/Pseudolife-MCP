//! Two backups that share a stamp and an output directory (#2073): the
//! second never replaces the first's files, and no directory is left holding
//! one run's dump beside another run's state archive.
use super::{archive, private, rotate_before, write_pair};
use std::{
    fs, io,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const TS: &str = "20261204-023000";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("pl-same-stamp-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    /// A data directory whose `marker` file says which run archived it.
    fn bank(&self, run: &str) -> PathBuf {
        let bank = self.0.join(format!("bank-{run}"));
        fs::create_dir(&bank).unwrap();
        fs::write(bank.join("marker"), run).unwrap();
        bank
    }

    fn out(&self) -> PathBuf {
        let out = self.0.join("out");
        private::create_dir_all(&out).unwrap();
        out
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The `marker` an archive holds: which run's data directory it came from.
fn archived_marker(archive: &Path) -> String {
    let gzip = flate2::read::GzDecoder::new(fs::File::open(archive).unwrap());
    let mut archive = tar::Archive::new(gzip);
    for member in archive.entries().unwrap() {
        let mut member = member.unwrap();
        if member.path().unwrap().as_ref() == Path::new("marker") {
            let mut text = String::new();
            member.read_to_string(&mut text).unwrap();
            return text;
        }
    }
    panic!("no marker in the state archive")
}

#[test]
fn a_second_state_archive_with_the_same_stamp_never_replaces_the_first() {
    let scratch = Scratch::new();
    let (first_bank, second_bank, out) = (scratch.bank("a"), scratch.bank("b"), scratch.out());
    let first = archive::write(&first_bank, &out, TS).unwrap();
    let second = archive::write(&second_bank, &out, TS);
    assert!(second.is_err(), "the second archive replaced the first");
    assert_eq!(archived_marker(&first), "a");
    // The refused run leaves no partial file behind.
    assert_eq!(names(&out), [format!("pseudolife_lite_state-{TS}.tar.gz")]);
}

/// A stand-in for `dump::write` without a `pg_dump` spawn: a partial file
/// holding `run`, published under the dump name the same way.
fn fake_dump<'a>(out: &'a Path, run: &'a str) -> impl FnOnce() -> io::Result<PathBuf> + 'a {
    move || {
        let target = out.join(format!("pseudolife_lite_memory-{TS}.sql.gz"));
        let partial = private::partial_path(&target);
        fs::write(&partial, run)?;
        if let Err(error) = private::publish(&partial, &target) {
            let _ = fs::remove_file(&partial);
            return Err(error);
        }
        Ok(target)
    }
}

fn pair_names() -> [String; 2] {
    [
        format!("pseudolife_lite_memory-{TS}.sql.gz"),
        format!("pseudolife_lite_state-{TS}.tar.gz"),
    ]
}

#[test]
fn two_database_backups_with_one_stamp_leave_one_whole_pair() {
    let scratch = Scratch::new();
    let (first_bank, second_bank, out) = (scratch.bank("a"), scratch.bank("b"), scratch.out());
    let (dump, state) = write_pair(&first_bank, &out, TS, Some(fake_dump(&out, "a"))).unwrap();
    let second = write_pair(&second_bank, &out, TS, Some(fake_dump(&out, "b"))).unwrap_err();
    assert!(private::name_taken(&second), "{second}");
    assert_eq!(names(&out), pair_names());
    assert_eq!(fs::read_to_string(dump.unwrap()).unwrap(), "a");
    assert_eq!(archived_marker(&state), "a");
}

#[test]
fn a_dump_published_beside_another_backups_archive_is_taken_back() {
    // An archive-only backup takes the stamp's state name first; a database
    // backup of the same stamp publishes its dump, then finds the archive
    // name taken. Its dump must not stay beside the other run's archive.
    let scratch = Scratch::new();
    let (first_bank, second_bank, out) = (scratch.bank("a"), scratch.bank("b"), scratch.out());
    let (none, state) =
        write_pair(&first_bank, &out, TS, None::<fn() -> io::Result<PathBuf>>).unwrap();
    assert!(none.is_none());
    let second = write_pair(&second_bank, &out, TS, Some(fake_dump(&out, "b"))).unwrap_err();
    assert!(private::name_taken(&second), "{second}");
    assert_eq!(names(&out), [format!("pseudolife_lite_state-{TS}.tar.gz")]);
    assert_eq!(archived_marker(&state), "a");
}

fn unsupported(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// `publish_with` through `fallback`, once onto a free name and once onto
/// a taken one, as a filesystem without an exclusive rename would see it.
fn assert_publishes_without_replacing(fallback: impl Fn(&Path, &Path) -> io::Result<()>) {
    let scratch = Scratch::new();
    let out = scratch.out();
    let target = out.join("pseudolife_lite_state-x.tar.gz");
    let first = private::partial_path(&target);
    fs::write(&first, "first").unwrap();
    private::publish_with(&first, &target, unsupported, &fallback).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "first");
    assert!(!first.exists());
    let second = private::partial_path(&target);
    fs::write(&second, "second").unwrap();
    let error = private::publish_with(&second, &target, unsupported, &fallback).unwrap_err();
    assert!(private::name_taken(&error), "{error}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "first");
    // The caller removes its own partial file.
    assert!(second.exists());
}

#[test]
fn without_an_exclusive_rename_a_hard_link_publishes_without_replacing() {
    assert_publishes_without_replacing(|from, to| fs::hard_link(from, to));
}

#[test]
fn without_hard_links_either_an_exclusive_create_claims_the_name() {
    assert_publishes_without_replacing(unsupported);
    #[cfg(unix)]
    assert_publishes_without_replacing(|_, _| Err(io::Error::from_raw_os_error(libc::EPERM)));
}

#[test]
fn the_platform_exclusive_rename_publishes_and_refuses_a_taken_name() {
    // The path every test above reaches through `publish`, called directly,
    // so a broken exclusive rename cannot hide behind the fallbacks.
    let scratch = Scratch::new();
    let out = scratch.out();
    let target = out.join("pseudolife_lite_state-x.tar.gz");
    let first = private::partial_path(&target);
    fs::write(&first, "first").unwrap();
    private::rename_exclusive(&first, &target).unwrap();
    assert!(!first.exists());
    let second = private::partial_path(&target);
    fs::write(&second, "second").unwrap();
    let error = private::rename_exclusive(&second, &target).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{error}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "first");
}

#[cfg(unix)]
#[test]
fn a_hard_link_that_landed_despite_eexist_counts_as_published() {
    // NFS can answer a retransmitted LINK that already succeeded with EEXIST.
    let scratch = Scratch::new();
    let out = scratch.out();
    let target = out.join("pseudolife_lite_state-x.tar.gz");
    let partial = private::partial_path(&target);
    fs::write(&partial, "mine").unwrap();
    private::publish_with(&partial, &target, unsupported, |from, to| {
        fs::hard_link(from, to)?;
        Err(io::ErrorKind::AlreadyExists.into())
    })
    .unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
    assert!(!partial.exists());
}

#[cfg(unix)]
#[test]
fn a_partial_with_a_second_name_never_takes_another_backups_file() {
    // A hard-link snapshot of the backup directory (rsnapshot, `cp -al`) can
    // give this run's partial a second name; a genuine EEXIST is still a
    // taken name, and the other backup's file stays as it was.
    let scratch = Scratch::new();
    let out = scratch.out();
    let target = out.join("pseudolife_lite_memory-x.sql.gz");
    fs::write(&target, "another backup").unwrap();
    let partial = private::partial_path(&target);
    fs::write(&partial, "mine").unwrap();
    fs::hard_link(&partial, scratch.0.join("snapshot-of-partial")).unwrap();
    let error = private::publish_with(&partial, &target, unsupported, |from, to| {
        fs::hard_link(from, to)
    })
    .unwrap_err();
    assert!(private::name_taken(&error), "{error}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "another backup");
    assert!(partial.exists());
}

#[cfg(unix)]
#[test]
fn einval_from_the_exclusive_rename_falls_back_to_a_hard_link() {
    // Linux NFS and CIFS refuse RENAME_NOREPLACE with EINVAL; that is a
    // missing feature, never a reason to fail the backup.
    let scratch = Scratch::new();
    let out = scratch.out();
    let target = out.join("pseudolife_lite_state-x.tar.gz");
    let einval = |_: &Path, _: &Path| Err(io::Error::from_raw_os_error(libc::EINVAL));
    let first = private::partial_path(&target);
    fs::write(&first, "first").unwrap();
    private::publish_with(&first, &target, einval, |from, to| fs::hard_link(from, to)).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "first");
    assert!(!first.exists());
    let second = private::partial_path(&target);
    fs::write(&second, "second").unwrap();
    let error = private::publish_with(&second, &target, einval, |from, to| fs::hard_link(from, to))
        .unwrap_err();
    assert!(private::name_taken(&error), "{error}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "first");
}

#[test]
fn a_failure_that_is_not_a_taken_name_is_reported_as_itself() {
    let scratch = Scratch::new();
    let out = scratch.out();
    let target = out.join("t");
    let partial = private::partial_path(&target);
    fs::write(&partial, "x").unwrap();
    let error = private::publish_with(
        &partial,
        &target,
        |_, _| Err(io::ErrorKind::PermissionDenied.into()),
        |_, _| unreachable!("a refusal that is not 'unsupported' never falls back"),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(!private::name_taken(&error));
    assert!(!target.exists());
}

#[test]
fn a_backup_directory_written_by_0_27_0_still_rotates_beside_new_backups() {
    // 0.27.0 named its files exactly as this release does; an old pair
    // rotates out and a new pair publishes beside it.
    let scratch = Scratch::new();
    let (bank, out) = (scratch.bank("new"), scratch.out());
    let old = [
        "pseudolife_lite_memory-20261101-030000.sql.gz",
        "pseudolife_lite_state-20261101-030000.tar.gz",
    ];
    let month_ago = SystemTime::now() - Duration::from_secs(30 * 86400);
    for name in old {
        let file = fs::File::create(out.join(name)).unwrap();
        file.set_modified(month_ago).unwrap();
    }
    let (dump, state) = write_pair(&bank, &out, TS, Some(fake_dump(&out, "new"))).unwrap();
    let mut all: Vec<String> = old.iter().map(|name| (*name).to_owned()).collect();
    all.extend(pair_names());
    all.sort();
    assert_eq!(names(&out), all);
    let cutoff = super::now_seconds() - 7.0 * 86400.0;
    let pruned = rotate_before(&out, cutoff, true, TS).unwrap();
    assert_eq!(pruned, old.map(|name| super::args::join(&out, name)));
    assert_eq!(names(&out), pair_names());
    // Even a cutoff in the future (`--keep-days` below 0) spares this run's
    // pair; the next run's stamp no longer does.
    let cutoff = super::now_seconds() + 86400.0;
    assert!(rotate_before(&out, cutoff, true, TS).unwrap().is_empty());
    assert_eq!(names(&out), pair_names());
    assert_eq!(fs::read_to_string(dump.unwrap()).unwrap(), "new");
    assert_eq!(archived_marker(&state), "new");
    let pruned = rotate_before(&out, cutoff, true, "20261204-023001").unwrap();
    assert_eq!(
        pruned,
        pair_names().map(|name| super::args::join(&out, &name))
    );
}
