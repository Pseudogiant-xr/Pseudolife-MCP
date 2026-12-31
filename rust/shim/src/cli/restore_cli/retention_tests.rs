use super::*;
use crate::cli::restore_cli::execute_tests::Dir;

const HOUR: u64 = 3600;

fn rows(entries: i64, facts: i64, lessons: i64) -> Counts {
    TABLES
        .iter()
        .map(|(table, _)| (*table).to_owned())
        .zip([entries, facts, lessons])
        .collect()
}

fn bank() -> Bank {
    Bank {
        computer: "here".into(),
        container: "pg".into(),
        database: "bank".into(),
        named: false,
    }
}

fn now() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_000_000)
}

fn of(entries: i64, facts: i64, lessons: i64) -> Value {
    manifest(
        "20261201-030000-00000001",
        &bank(),
        &rows(entries, facts, lessons),
        now(),
    )
}

/// Pairs that hold so many notes, each so many hours old.
fn pairs(held: &[(i64, u64)]) -> Vec<Pair> {
    held.iter()
        .map(|(entries, hours)| Pair {
            stamp: String::new(),
            complete: Some(now() - Duration::from_secs(hours * HOUR)),
            counts: Some(rows(*entries, 0, 0)),
        })
        .collect()
}

#[test]
fn a_bank_that_lost_much_is_said_and_a_few_deleted_notes_are_not() {
    for (was, is, said) in [
        (400, 300, None),
        (400, 299, Some("notes 400 to 299")),
        // Few in number, whatever the share.
        (10, 3, None),
        (4, 0, None),
        (5, 0, Some("notes 5 to 0")),
        (100, 400, None),
    ] {
        assert_eq!(
            shrunk(&pairs(&[(was, 24)]), now(), &of(is, 0, 0)).as_deref(),
            said,
            "{was} {is}"
        );
    }
    let before = [Pair {
        counts: Some(rows(100, 60, 40)),
        ..pairs(&[(0, 24)]).remove(0)
    }];
    assert_eq!(
        shrunk(&before, now(), &of(10, 60, 0)).as_deref(),
        Some("notes 100 to 10, lessons 40 to 0")
    );
}

#[test]
fn a_loss_is_said_for_a_week_and_then_no_more() {
    // The day after, last night's backup is as small as the bank.
    let mut held = vec![(1200, 30), (300, 6)];
    let said = shrunk(&pairs(&held), now(), &of(290, 0, 0));
    assert_eq!(said.as_deref(), Some("notes 1200 to 290"));
    held[0].1 = 7 * 24 + 1;
    assert_eq!(shrunk(&pairs(&held), now(), &of(290, 0, 0)), None);
    // A pair nobody counted, or one that is not whole, says nothing.
    let mut bare = pairs(&[(1200, 5), (1200, 5)]);
    bare[0].counts = None;
    bare[1].complete = None;
    assert_eq!(shrunk(&bare, now(), &of(290, 0, 0)), None);
}

fn pair(directory: &Path, stamp: &str, of: Option<&Bank>) {
    for name in [
        format!("pseudolife_memory-{stamp}.sql.gz"),
        format!("pseudolife_state-{stamp}.tgz"),
    ] {
        fs::write(directory.join(name), b"x").unwrap();
    }
    if let Some(bank) = of {
        let manifest = manifest(stamp, bank, &rows(1, 2, 3), now());
        write_manifest(directory, stamp, &manifest).unwrap();
    }
}

#[test]
fn a_pair_is_only_its_own_banks() {
    let dir = Dir::new();
    let another_computer = Bank {
        computer: "there".into(),
        ..bank()
    };
    let by_name = Bank {
        named: true,
        ..bank()
    };
    let its_other_database = Bank {
        database: "other".into(),
        ..by_name.clone()
    };
    // This computer's own bank, after its container got another name.
    let renamed = Bank {
        container: "pg-2".into(),
        ..bank()
    };
    let stamps: Vec<String> = (1..=6)
        .map(|n| format!("20261201-030000-0000000{n}"))
        .collect();
    pair(&dir.0, &stamps[0], Some(&bank()));
    pair(&dir.0, &stamps[1], Some(&another_computer));
    pair(&dir.0, &stamps[2], Some(&by_name));
    pair(&dir.0, &stamps[3], Some(&its_other_database));
    pair(&dir.0, &stamps[4], Some(&renamed));
    pair(&dir.0, &stamps[5], None);
    let own = |bank: &Bank| -> (Vec<usize>, usize) {
        let folder = scan(&dir.0, bank).unwrap();
        let index = |pair: &Pair| {
            1 + stamps
                .iter()
                .position(|stamp| *stamp == pair.stamp)
                .unwrap()
        };
        (folder.own.iter().map(index).collect(), folder.unnamed.len())
    };
    assert_eq!(own(&bank()), (vec![1, 5], 1));
    assert_eq!(own(&another_computer), (vec![2], 1));
    assert_eq!(own(&by_name), (vec![3], 1));
    // A manifest that says nothing readable is no word that it is ours.
    fs::write(dir.0.join(manifest_name(&stamps[5])), b"{").unwrap();
    assert_eq!(own(&bank()), (vec![1, 5], 0));
}

#[test]
fn a_computer_keeps_its_mark() {
    let (dir, other) = (Dir::new(), Dir::new());
    assert_eq!(known_computer(&dir.0).unwrap(), None);
    let mark = computer(&dir.0).unwrap();
    assert_eq!(computer(&dir.0).unwrap(), mark);
    assert_eq!(known_computer(&dir.0).unwrap().as_ref(), Some(&mark));
    assert_ne!(computer(&other.0).unwrap(), mark);
}

#[cfg(unix)]
#[test]
fn what_is_written_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new();
    pair(&dir.0, "20261201-030000-00000001", Some(&bank()));
    let path = dir.0.join(manifest_name("20261201-030000-00000001"));
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
