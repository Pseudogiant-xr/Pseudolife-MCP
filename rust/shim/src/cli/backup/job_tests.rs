use super::*;

const DAY: u64 = 86_400;
const AT: u64 = 1_796_000_000;

fn failed(reason: &str, soon: bool) -> Report {
    Report {
        code: 2,
        complete: false,
        reason: Some(reason.to_owned()),
        soon,
        ..Report::default()
    }
}

#[test]
fn a_backup_is_due_a_day_after_the_last_good_one() {
    let due = |good, at| super::due(good, &Record::default(), at);
    assert!(due(None, AT), "there was none yet");
    assert!(!due(Some(AT), AT + 22 * 3600));
    assert!(due(Some(AT), AT + 23 * 3600));
    // A week off: made up at the first check.
    assert!(due(Some(AT), AT + 7 * DAY));
    // The clock was ahead when the last one ran.
    assert!(due(Some(AT + 30 * DAY), AT));
}

#[test]
fn a_job_that_outlived_its_switching_off_does_nothing() {
    // `--unschedule` saves the word first and was killed before the rest.
    let mut record = Record {
        wanted: Wanted::Off,
        ..Record::default()
    };
    assert!(!due(None, &record, AT));
    assert!(!due(Some(AT), &record, AT + 7 * DAY));
    for wanted in [Wanted::Unset, Wanted::Pending, Wanted::On, Wanted::Other] {
        record.wanted = wanted;
        assert!(due(None, &record, AT), "{wanted:?}");
    }
}

#[test]
fn a_failure_waits_six_hours_and_a_busy_lock_does_not() {
    let mut record = Record::default();
    settle(&mut record, &failed("less than 3 GiB is free", false), AT);
    assert!(!due(None, &record, AT + 5 * 3600));
    assert!(due(None, &record, AT + 6 * 3600));
    settle(&mut record, &failed("another one is running", true), AT);
    assert!(due(None, &record, AT + 3600));
    let good = Report {
        complete: true,
        shrunk: Some("notes 50 to 1".into()),
        ..Report::default()
    };
    settle(&mut record, &good, AT + DAY);
    assert_eq!((record.failed.clone(), record.next_try), (None, None));
    assert_eq!(for_daemon(&record)["shrunk"], "notes 50 to 1");
    // The next one that finds nothing lost ends that line; a failed one does
    // not.
    settle(
        &mut record,
        &failed("Docker went away", false),
        AT + 2 * DAY,
    );
    assert!(record.shrunk.is_some());
    settle(
        &mut record,
        &Report {
            complete: true,
            ..Report::default()
        },
        AT + 3 * DAY,
    );
    assert_eq!(record.shrunk, None);
}

#[test]
fn the_daemon_is_told_the_reason_of_a_failure() {
    let mut record = Record {
        wanted: Wanted::On,
        since: Some(AT),
        ..Record::default()
    };
    settle(&mut record, &failed("less than 3 GiB is free", false), AT);
    let told = for_daemon(&record);
    assert_eq!(told["wanted"], "on");
    assert_eq!(told["failed"]["reason"], "less than 3 GiB is free");
    assert_eq!(told["since"], "2026-11-30T00:53:20Z");
}

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pl-job-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn open(&self) -> Result<Ledger, String> {
        Ledger::at(self.0.join("record.json"))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_backup_that_ends_while_the_job_is_switched_off_leaves_it_off() {
    let folder = Folder::new();
    let (begun, begins) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        // The user's command has read the record; the backup ends now.
        let mut user = folder.open().unwrap();
        let end = threads.spawn(|| {
            begun.send(()).unwrap();
            let mut ledger = folder.open().unwrap();
            settle(&mut ledger.record, &failed("the disk is full", false), AT);
            ledger.save().unwrap();
        });
        begins.recv().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!end.is_finished(), "it waits for the lock");
        user.record.wanted = Wanted::Off;
        user.save().unwrap();
        drop(user);
        end.join().unwrap();
    });
    let record = folder.open().unwrap().record;
    assert_eq!(record.wanted, Wanted::Off);
    assert!(record.failed.is_some());
}

#[test]
fn a_record_that_cannot_be_locked_read_or_written_is_an_error() {
    let folder = Folder::new();
    let path = folder.0.join("record.json");
    // A folder in its place stands for a disk or a permission that refuses.
    fs::create_dir(&path).unwrap();
    let why = folder.open().err().unwrap();
    assert!(why.contains("record.json could not be read ("), "{why}");
    fs::remove_dir(&path).unwrap();
    // Not taken for a record that says nothing: it may have said "off".
    fs::write(&path, b"{").unwrap();
    assert!(folder.open().is_err());
    fs::remove_file(&path).unwrap();

    let mut ledger = folder.open().unwrap();
    ledger.record.wanted = Wanted::Off;
    fs::create_dir(&path).unwrap();
    let why = ledger.save().unwrap_err();
    assert!(why.contains("record.json could not be written"), "{why}");
    drop(ledger);
    fs::remove_dir(&path).unwrap();

    fs::remove_file(path.with_extension("lock")).unwrap();
    fs::create_dir(path.with_extension("lock")).unwrap();
    let why = folder.open().err().unwrap();
    assert!(why.contains("record.json could not be locked ("), "{why}");
}

#[test]
fn a_record_of_another_release_still_reads() {
    let record: Record = serde_json::from_str(r#"{"wanted":"off","something_new":1}"#).unwrap();
    assert_eq!(record.wanted, Wanted::Off);
}

#[test]
fn doctor_says_when_backups_stopped_and_why() {
    let last = |hours: f64| json!({"age_hours": hours, "rotation": "ok"});
    let line = |last: Option<&Value>, record: Option<&Record>| {
        super::line(last, record, || unreachable!("the job is not wanted here"))
    };
    let fresh = line(Some(&last(5.2)), None);
    assert_eq!(fresh, "last good backup 5 hours ago");
    for (hours, said) in [(0.4, "less than an hour ago"), (1.2, "1 hour ago")] {
        let text = line(Some(&last(hours)), None);
        assert_eq!(text, format!("last good backup {said}"));
    }
    let record = Record {
        failed: Some(Attempt {
            at: AT,
            reason: "less than 3 GiB is free on the disk".into(),
        }),
        ..Record::default()
    };
    let late = line(Some(&last(96.0)), Some(&record));
    assert!(late.starts_with("NO good backup for 4 days"), "{late}");
    assert!(late.ends_with("the last try failed: less than 3 GiB is free on the disk"));
    let less = Record {
        shrunk: Some("notes 1200 to 300".into()),
        ..Record::default()
    };
    assert_eq!(
        line(Some(&last(5.0)), Some(&less)),
        "last good backup 5 hours ago; at that backup the bank held far less than within the week before (notes 1200 to 300)"
    );
    assert!(!line(Some(&last(96.0)), Some(&less)).contains("1200"));
    assert!(line(None, None).contains(TURN_ON));
}

#[test]
fn doctor_tells_a_missing_job_from_one_it_cannot_ask_for() {
    let record = Record {
        wanted: Wanted::On,
        ..Record::default()
    };
    let last = json!({"age_hours": 5.0, "rotation": "ok"});
    let said = |standing| line(Some(&last), Some(&record), move || standing);
    assert_eq!(said(Standing::Active), "last good backup 5 hours ago");
    for gone in [Standing::Absent, Standing::Stale, Standing::Disabled] {
        let text = said(gone);
        assert!(text.contains("is missing or switched off"), "{text}");
        assert!(text.ends_with(TURN_ON), "{text}");
    }
    let unseen = said(Standing::Unseen);
    assert!(unseen.contains("could not be checked"), "{unseen}");
    assert!(
        !unseen.contains("missing") && !unseen.contains("pseudolife-mcp backup"),
        "{unseen}"
    );
}

#[test]
fn an_older_bank_gets_a_job_unless_one_runs_or_it_was_switched_off() {
    let ask = |wanted, script, standing, other: Option<&str>| {
        let other = other.map(str::to_owned);
        plan(wanted, script, move || standing, move || other)
    };
    use Standing::{Absent, Active, Disabled, Foreign, Stale, Unseen};
    for wanted in [Wanted::Unset, Wanted::Pending, Wanted::On, Wanted::Other] {
        assert_eq!(
            ask(wanted, None, Absent, None),
            Plan::Schedule,
            "{wanted:?}"
        );
    }
    // Switched off stays off, whatever else is there.
    assert_eq!(ask(Wanted::Off, None, Absent, None), Plan::SwitchedOff);
    assert_eq!(ask(Wanted::Off, None, Active, None), Plan::SwitchedOff);
    // A second update.
    assert_eq!(ask(Wanted::On, None, Active, None), Plan::AlreadyOn);
    assert_eq!(ask(Wanted::Unset, None, Active, None), Plan::AlreadyOn);
    assert_eq!(ask(Wanted::On, None, Stale, None), Plan::Schedule);
    // Disabled where the scheduler keeps it: the user's word, not a fault.
    assert_eq!(ask(Wanted::On, None, Disabled, None), Plan::Disabled);
    // There, and this login cannot ask for it: never replaced or called missing.
    for wanted in [Wanted::Unset, Wanted::Pending, Wanted::On, Wanted::Other] {
        assert_eq!(ask(wanted, None, Unseen, None), Plan::Unseen, "{wanted:?}");
    }
    assert_eq!(ask(Wanted::Off, None, Unseen, None), Plan::SwitchedOff);
    // Somebody else's entry of the same name is never replaced.
    for wanted in [Wanted::Unset, Wanted::Pending, Wanted::On, Wanted::Other] {
        assert_eq!(ask(wanted, None, Foreign, None), Plan::NameTaken);
    }
    assert_eq!(ask(Wanted::Off, None, Foreign, None), Plan::SwitchedOff);
    // Somebody's crontab, seen or known only by what it did.
    let place = "a line in your crontab";
    for wanted in [Wanted::Unset, Wanted::Pending, Wanted::Other] {
        assert_eq!(
            ask(wanted, None, Absent, Some(place)),
            Plan::Other(place.to_owned())
        );
        assert_eq!(ask(wanted, Some(AT), Absent, None), Plan::Script(AT));
    }
}

#[test]
fn only_a_scripts_backup_of_the_last_day_may_be_a_job_nobody_can_see() {
    // 2026-11-30T00:53:20Z is AT.
    let script = json!({"dump": "pseudolife_memory-20261130-005320.sql.gz",
        "created_at": "2026-11-30T00:53:20Z", "rotation": "ok", "tables": {}});
    assert_eq!(by_script(&script, AT + 20 * 3600), Some(AT));
    assert_eq!(by_script(&script, AT + 25 * 3600), Some(AT));
    assert_eq!(by_script(&script, AT + 27 * 3600), None);
    assert_eq!(by_script(&script, AT - 60), None, "a wrong clock");
    // This command's own backup says nothing about anybody else.
    let mut own = script;
    own["container"] = json!("pseudolife-mcp-postgres");
    assert_eq!(by_script(&own, AT + 3600), None);
    // One it replaced is still told.
    own["script_at"] = json!("2026-11-30T00:53:20Z");
    assert_eq!(by_script(&own, AT + 3600), Some(AT));
    assert_eq!(by_script(&json!({}), AT), None);
}

#[test]
fn the_backup_an_update_made_before_its_failed_set_up_is_no_other_job() {
    let mut record = Record::default();
    assert!(speaks_against(&record, AT));
    let failed = |reason: &str| {
        Some(Attempt {
            at: AT,
            reason: reason.to_owned(),
        })
    };
    record.failed = failed("the daily job could not be set up: the client is older");
    assert!(!speaks_against(&record, AT - 60));
    // Another user's daily job, which ran since.
    assert!(speaks_against(&record, AT + 3600));
    // A backup by hand that failed says nothing about other jobs.
    record.failed = failed("the disk is full");
    assert!(speaks_against(&record, AT - 60));
}

#[test]
fn the_backup_of_an_update_that_was_cut_short_is_no_other_job() {
    let mut record = Record::default();
    let ask = |record: &Record, made, at| not_by_update(record, made, at);
    assert_eq!(ask(&record, AT, AT + 60), Some(AT));
    record.by_update = Some(ByUpdate {
        at: AT,
        before: None,
    });
    assert_eq!(ask(&record, AT, AT + 60), None, "the update's own");
    // A script that ran since: another user's daily job.
    assert_eq!(ask(&record, AT + 60, AT + 120), Some(AT + 60));
    // One ran in the day before the update: that one still counts, until it
    // is too old to be a daily job.
    record.by_update = Some(ByUpdate {
        at: AT,
        before: Some(AT - 3600),
    });
    assert_eq!(ask(&record, AT, AT + 60), Some(AT - 3600));
    assert_eq!(ask(&record, AT, AT + 26 * 3600), None);
}

#[test]
fn a_script_that_failed_before_its_record_claims_no_other_backup() {
    let theirs = Some(AT - 3600);
    assert_eq!(made_by_update(theirs, theirs), None);
    assert_eq!(made_by_update(None, None), None);
    let own = made_by_update(Some(AT), theirs);
    assert_eq!(
        own,
        Some(ByUpdate {
            at: AT,
            before: theirs
        })
    );
}
