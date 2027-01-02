//! The daily backup of this computer's bank: `--schedule`, `--unschedule`
//! and `--due` (what the scheduler runs every hour), the installer's step,
//! and what `doctor` says about it.
//!
//! `<data dir>/backup-job.json` holds whether the job is wanted and why the
//! last attempt failed; when the last good backup was, the backup folder
//! itself says. What the session briefing needs is copied into the daemon.
use std::{
    fs,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::docker_backup::{self, Report, Request};
use crate::cli::update::{
    data_dir,
    schedules::backup_job::{self as scheduler, Standing},
    seams,
};

const RECORD: &str = "backup-job.json";
/// A good backup this recent needs no new one: an hour under a day, so the
/// hourly check does not drift to a day and an hour.
const FRESH: Duration = Duration::from_secs(23 * 3600);
/// How long the job waits after a backup that failed for a reason the next
/// hour does not change, so that a bank it cannot back up is not dumped 24
/// times a day.
const PAUSE: Duration = Duration::from_secs(6 * 3600);

const TURN_OFF: &str = "pseudolife-mcp backup --unschedule";
const TURN_ON: &str = "pseudolife-mcp backup --schedule";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Wanted {
    /// Nobody has decided: a bank from before there was a job.
    #[default]
    Unset,
    /// The installer made this bank and has not reached the job yet.
    Pending,
    On,
    /// Something else on this computer already backs the bank up.
    Other,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Attempt {
    at: u64,
    reason: String,
}

/// A backup that a checkout's script made because `update` ran it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ByUpdate {
    at: u64,
    /// The script's backup from before it.
    before: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    wanted: Wanted,
    /// Since when a backup is expected here.
    since: Option<u64>,
    /// The last run failed and no later one was good.
    failed: Option<Attempt>,
    /// Not before this, after a failure the next hour does not change.
    next_try: Option<u64>,
    /// The job switched on that this user's jobs run after logout.
    linger: bool,
    /// What the bank lost, at its last backup, against those of the week
    /// before. Only said, never acted on.
    shrunk: Option<String>,
    /// An update can be cut short, or fail, after its backup: the next one
    /// must not take that backup for somebody's daily job.
    by_update: Option<ByUpdate>,
}

fn unix(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn now() -> u64 {
    unix(SystemTime::now())
}

fn path() -> PathBuf {
    data_dir().join(RECORD)
}

fn load() -> Option<Record> {
    serde_json::from_slice(&fs::read(path()).ok()?).ok()
}

/// The record under its lock: whoever changes it or the scheduler holds this,
/// so that a backup that ends, an update and the user's own command do not
/// undo each other.
struct Ledger {
    path: PathBuf,
    record: Record,
    saved: Record,
    /// What the daemon was told before.
    told: Value,
    _lock: fs::File,
}

impl Ledger {
    fn open() -> Result<Self, String> {
        Self::at(path())
    }

    fn at(path: PathBuf) -> Result<Self, String> {
        let unusable = |what: &str, error: &dyn std::fmt::Display| {
            format!(
                "{} could not be {what} ({error}); repair that file or its folder, then run this again",
                path.display()
            )
        };
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).map_err(|error| unusable("written", &error))?;
        }
        // Not opened to append: Windows locks no such file.
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))
            .and_then(|file| file.lock().map(|()| file))
            .map_err(|error| unusable("locked", &error))?;
        let record: Record = match fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|error| unusable("read", &error))?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Record::default(),
            Err(error) => return Err(unusable("read", &error)),
        };
        Ok(Self {
            saved: record.clone(),
            told: for_daemon(&record),
            record,
            path,
            _lock: lock,
        })
    }

    fn save(&mut self) -> Result<(), String> {
        if self.saved != self.record {
            let bytes = serde_json::to_vec_pretty(&self.record).expect("a record is JSON");
            seams::write_atomic(&self.path, &bytes).map_err(|error| {
                format!(
                    "{} could not be written: {}",
                    self.path.display(),
                    error.message
                )
            })?;
            self.saved = self.record.clone();
        }
        Ok(())
    }

    /// Save what the user need not hear of twice, and tell the daemon when its
    /// side changed or `always`. A daemon that is not up hears it with the
    /// next change or the next good backup.
    fn close(mut self, always: bool) {
        if let Err(why) = self.save() {
            say_error(&format!(
                "warning: {why}; doctor may show an older state of the daily backup"
            ));
        }
        let now = for_daemon(&self.saved);
        if always || now != self.told {
            docker_backup::tell(&now, RECORD);
        }
    }
}

fn say(line: &str) {
    let _ = super::write_stream(true, &format!("{line}\n"));
}

fn say_error(line: &str) {
    let _ = super::write_stream(false, &format!("{line}\n"));
}

fn utc(at: u64) -> Option<String> {
    let at = chrono::DateTime::<chrono::Utc>::from_timestamp(i64::try_from(at).ok()?, 0)?;
    Some(at.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// What the daemon's session briefing reads.
fn for_daemon(record: &Record) -> Value {
    json!({
        "wanted": record.wanted,
        "since": record.since.and_then(utc),
        "failed": record.failed.as_ref().map(|failed| json!({
            "at": utc(failed.at),
            "reason": failed.reason,
        })),
        "shrunk": record.shrunk,
    })
}

/// A run's outcome in the record: every finished backup counts, however it
/// was started.
fn settle(record: &mut Record, report: &Report, at: u64) {
    if report.complete {
        record.failed = None;
        record.next_try = None;
        record.shrunk = report.shrunk.clone();
    } else {
        record.failed = Some(Attempt {
            at,
            reason: report
                .reason
                .clone()
                .unwrap_or_else(|| "the backup did not finish".to_owned()),
        });
        record.next_try = (!report.soon).then(|| at + PAUSE.as_secs());
    }
}

/// Edit the record of a run that has ended; the backup itself does not
/// depend on it.
fn note(always: bool, edit: impl FnOnce(&mut Record)) {
    match Ledger::open() {
        Ok(mut ledger) => {
            edit(&mut ledger.record);
            ledger.close(always);
        }
        Err(why) => say_error(&format!(
            "warning: {why}; doctor may show an older state of the daily backup"
        )),
    }
}

/// `backup` as a person or a script runs it.
pub(super) fn back_up(request: &Request) -> u8 {
    // One that names containers or a database may be of another bank than the
    // job's.
    if request.names_a_bank() {
        return docker_backup::run(request).code;
    }
    // A run by hand that fails says so itself; only the job's own failures
    // are kept for later.
    let report = docker_backup::run(request);
    if report.complete {
        note(false, |record| settle(record, &report, now()));
    }
    report.code
}

/// Whether the hourly check has work to do. Times in the future come from a
/// clock that was wrong, so they hold nothing up.
fn due(last_good: Option<u64>, record: &Record, at: u64) -> bool {
    // The job can outlive the user's word for a moment, or for good when
    // `--unschedule` was cut off or the scheduler refused.
    if record.wanted == Wanted::Off {
        return false;
    }
    if last_good.is_some_and(|good| good <= at && at - good < FRESH.as_secs()) {
        return false;
    }
    !record
        .next_try
        .is_some_and(|next| at < next && next - at <= PAUSE.as_secs())
}

/// `backup --due`.
pub(super) fn run_due() -> u8 {
    let last_good = docker_backup::last_good().map(unix);
    if !due(last_good, &load().unwrap_or_default(), now()) {
        return 0;
    }
    let request = Request {
        keep_days: super::KEEP_DAYS,
        thin: true,
        ..Request::default()
    };
    // Docker that is not up yet, or a stack that is down, is no failure of
    // the backup: the next hour looks again.
    if let Err(reason) = docker_backup::bank_is_up(&request) {
        say_error(&format!("no backup now: {reason}"));
        note(false, |record| {
            record.failed = Some(Attempt { at: now(), reason });
            record.next_try = None;
        });
        return 0;
    }
    let report = docker_backup::run(&request);
    note(report.complete, |record| settle(record, &report, now()));
    if report.soon { 0 } else { report.code }
}

/// Put the job into the scheduler. That it is wanted is saved first: a job
/// nobody can note down could not be switched off for good either.
fn schedule(ledger: &mut Ledger) -> Result<String, String> {
    let docker = docker_backup::program();
    let before = ledger.record.wanted;
    ledger.record.wanted = Wanted::On;
    ledger.record.since = ledger.record.since.or(Some(now()));
    ledger
        .save()
        .map_err(|why| format!("{why}. Nothing was scheduled"))?;
    let installed = scheduler::install(docker.as_deref()).map_err(|error| {
        ledger.record.wanted = before;
        error.message
    })?;
    let record = &mut ledger.record;
    record.failed = None;
    record.next_try = None;
    record.linger |= installed.linger_enabled;
    let mut line = format!(
        "Daily backup: on ({}). Backups go to {}. To switch it off: {TURN_OFF}",
        installed.place,
        data_dir().join("backups").display()
    );
    if installed.linger_enabled {
        line.push_str(
            "\nDaily backup: it also runs while you are logged out; for that, background jobs of your user were switched on (loginctl enable-linger)",
        );
    }
    if let Some(caveat) = installed.caveat {
        line.push_str(&format!("\nDaily backup: {caveat}"));
    }
    if let Some((count, folder)) = docker_backup::unnamed() {
        line.push_str(&format!(
            "\nDaily backup: {count} earlier {} in {} {} not say whose {}, so no job ever removes {}; delete them yourself when you no longer need them",
            if count == 1 { "backup" } else { "backups" },
            folder.display(),
            if count == 1 { "does" } else { "do" },
            if count == 1 { "it is" } else { "they are" },
            if count == 1 { "it" } else { "them" },
        ));
    }
    Ok(line)
}

/// `backup --schedule`: the user asked for it, so it is set up beside
/// whatever else runs.
pub(super) fn run_schedule() -> u8 {
    match docker_backup::configured() {
        docker_backup::Configured::Yes => {}
        docker_backup::Configured::No => {
            return super::refused(
                "this computer runs no Pseudolife bank in Docker, so there is nothing to back up here; run --schedule on the computer that runs the bank. Nothing was scheduled",
            );
        }
        docker_backup::Configured::Unknown(cause) => {
            return super::refused(&format!(
                "Docker could not be asked whether this computer runs the bank ({cause}); start Docker, then run --schedule again. Nothing was scheduled"
            ));
        }
    }
    let mut ledger = match Ledger::open() {
        Ok(ledger) => ledger,
        Err(why) => return super::refused(&format!("{why}. Nothing was scheduled")),
    };
    let done = schedule(&mut ledger);
    ledger.close(done.is_ok());
    match done {
        Ok(line) => {
            say(&line);
            0
        }
        Err(message) => super::refused(&message),
    }
}

/// `backup --unschedule`. The answer is saved before the job goes: an update
/// that found neither would set the job up again.
pub(super) fn run_unschedule() -> u8 {
    let saved = Ledger::open().and_then(|mut ledger| {
        ledger.record.wanted = Wanted::Off;
        ledger.record.failed = None;
        ledger.record.next_try = None;
        ledger.save().map(|()| ledger)
    });
    let mut ledger = match saved {
        Ok(ledger) => ledger,
        Err(why) => {
            return super::refused(&format!("{why}. The daily backup was not switched off"));
        }
    };
    let done = scheduler::remove(ledger.record.linger);
    if done.is_ok() {
        ledger.record.linger = false;
    }
    ledger.close(true);
    match done {
        Ok(removed) => {
            let other = scheduler::foreign().map_or_else(String::new, |place| {
                format!("; {place} was not made by Pseudolife and stays")
            });
            say(&format!(
                "Daily backup: {}{other}. Your backups stay in {}. To switch it on again: {TURN_ON}",
                if removed { "off" } else { "was not on" },
                data_dir().join("backups").display()
            ));
            0
        }
        Err(error) => super::refused(&error.message),
    }
}

/// Whether the job switched on that this user's jobs run after logout.
pub(in crate::cli) fn switched_on_linger() -> bool {
    load().is_some_and(|record| record.linger)
}

/// The bank has moved to another computer: this one has nothing to back up.
pub(in crate::cli) fn retire() -> Result<(), String> {
    if !path().exists() {
        return Ok(());
    }
    let mut ledger = Ledger::open()?;
    scheduler::remove(ledger.record.linger).map_err(|error| error.message)?;
    ledger.record = Record::default();
    ledger.save()
}

/// After a restore, which brought back what the daemon knew when the backup
/// was made: tell it how backups stand on this computer now.
pub(in crate::cli) fn retell() {
    docker_backup::retell_last();
    if let Some(record) = load() {
        docker_backup::tell(&for_daemon(&record), RECORD);
    }
}

/// The installer's `backup-job new-bank`: it just made the bank's volume, so
/// this bank gets a job even if an earlier one here had it switched off, and
/// even if this install is interrupted and run again.
pub(in crate::cli) fn new_bank() -> u8 {
    let noted = Ledger::open().and_then(|mut ledger| {
        ledger.record = Record {
            wanted: Wanted::Pending,
            linger: ledger.record.linger,
            ..Record::default()
        };
        ledger.save()
    });
    match noted {
        Ok(()) => 0,
        Err(why) => {
            say_error(&format!(
                "warning: {why}. If an earlier bank here had its daily backup switched off, this one gets none"
            ));
            1
        }
    }
}

/// Set to `off`, installers and updates leave the scheduler alone, for an
/// image build or a test run on a computer that is not the bank's.
const SETTING: &str = "PSEUDOLIFE_BACKUP_JOB";

pub(in crate::cli) fn left_alone() -> bool {
    std::env::var(SETTING).is_ok_and(|value| value.trim().eq_ignore_ascii_case("off"))
}

/// What the installer or `update` did about the job.
pub(in crate::cli) struct SetUp {
    /// For the user, one sentence a line; empty when [`SETTING`] is off.
    pub text: String,
    pub failed: bool,
}

impl SetUp {
    pub fn none() -> Self {
        Self {
            text: String::new(),
            failed: false,
        }
    }
}

/// How a bank stands with its job, and so what is to be done.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    SwitchedOff,
    AlreadyOn,
    /// The user disabled the job where the scheduler keeps it.
    Disabled,
    /// The job is there, and this login cannot ask whether it runs.
    Unseen,
    /// Somebody else's entry has the job's name.
    NameTaken,
    /// Something this user can see runs a backup of ours: where.
    Other(String),
    /// One of the checkout's scripts backed the bank up at this time.
    Script(u64),
    Schedule,
}

fn plan(
    wanted: Wanted,
    script: Option<u64>,
    standing: impl FnOnce() -> Standing,
    other: impl FnOnce() -> Option<String>,
) -> Plan {
    if wanted == Wanted::Off {
        return Plan::SwitchedOff;
    }
    let standing = standing();
    match wanted {
        _ if standing == Standing::Foreign => return Plan::NameTaken,
        _ if standing == Standing::Unseen => return Plan::Unseen,
        Wanted::On | Wanted::Unset if standing == Standing::Active => return Plan::AlreadyOn,
        Wanted::On if standing == Standing::Disabled => return Plan::Disabled,
        // Missing from the scheduler, or on a client that has moved.
        Wanted::On => return Plan::Schedule,
        _ => {}
    }
    if let Some(place) = other() {
        return Plan::Other(place);
    }
    match script {
        Some(at) => Plan::Script(at),
        None => Plan::Schedule,
    }
}

const UNSEEN: &str = "its timer is there, but whether it runs could not be checked, because systemctl --user does not answer in this login, as after su or sudo";

const NOT_SET_UP: &str = "the daily job could not be set up: ";

/// A script's backup this recent may be a daily job that this user cannot
/// see, such as a line in root's crontab: a day, and time for the run.
const SCRIPT_DAY: Duration = Duration::from_secs(26 * 3600);

/// When one of the checkout's scripts last backed the bank up, if that was
/// within a day. `update` asks before it starts, because it may run the
/// script itself.
pub(in crate::cli) fn script_backup() -> Option<u64> {
    let record = load().unwrap_or_default();
    if left_alone() || !undecided(&record) {
        return None;
    }
    let at = now();
    not_by_update(
        &record,
        by_script(&docker_backup::asked("last-backup.json")?, at)?,
        at,
    )
    .filter(|made| speaks_against(&record, *made))
}

/// `update` ran the checkout's backup script. `before`: what
/// [`script_backup`] said just before that.
// Tests have a stand-in for it (`update::BackupJob`).
#[cfg_attr(test, allow(dead_code))]
pub(in crate::cli) fn script_ran(before: Option<u64>) {
    if left_alone() || !undecided(&load().unwrap_or_default()) {
        return;
    }
    let last = docker_backup::asked("last-backup.json").and_then(|last| by_script(&last, now()));
    if let Some(own) = made_by_update(last, before) {
        note(false, |record| record.by_update = Some(own));
    }
}

/// The backup that the script made just now, if it got as far as its record.
fn made_by_update(last: Option<u64>, before: Option<u64>) -> Option<ByUpdate> {
    last.filter(|at| Some(*at) != before)
        .map(|at| ByUpdate { at, before })
}

/// Whether a script's backup has a say in what happens to the job.
fn undecided(record: &Record) -> bool {
    matches!(record.wanted, Wanted::Unset | Wanted::Other)
}

/// The script's backup `made`, or the one from before it when an update made
/// that one.
fn not_by_update(record: &Record, made: u64, at: u64) -> Option<u64> {
    match &record.by_update {
        Some(own) if own.at == made => own.before.filter(|before| lately(*before, at)),
        _ => Some(made),
    }
}

/// The script's backup that speaks against a job. A set-up that failed had
/// looked and found none, so one from before that try is the one that the
/// same update made.
fn speaks_against(record: &Record, made: u64) -> bool {
    !record
        .failed
        .as_ref()
        .is_some_and(|failed| failed.reason.starts_with(NOT_SET_UP) && made <= failed.at)
}

fn by_script(last: &Value, at: u64) -> Option<u64> {
    let made = docker_backup::by_script(last)?;
    let made = chrono::NaiveDateTime::parse_from_str(made, "%Y-%m-%dT%H:%M:%SZ").ok()?;
    let made = u64::try_from(made.and_utc().timestamp()).ok()?;
    lately(made, at).then_some(made)
}

fn lately(made: u64, at: u64) -> bool {
    made <= at && at - made < SCRIPT_DAY.as_secs()
}

/// Give this computer's bank its daily backup, unless it has one or the user
/// switched it off. `script`: what [`script_backup`] said.
pub(in crate::cli) fn set_up(script: Option<u64>) -> SetUp {
    if left_alone() {
        return SetUp::none();
    }
    match Ledger::open() {
        Ok(mut ledger) => {
            let done = give(&mut ledger, script);
            ledger.close(false);
            done
        }
        Err(why) => SetUp {
            text: format!("Daily backup: NOT set up: {why}"),
            failed: true,
        },
    }
}

fn give(ledger: &mut Ledger, script: Option<u64>) -> SetUp {
    let said = |text: String| SetUp {
        text,
        failed: false,
    };
    let record = &mut ledger.record;
    match plan(record.wanted, script, scheduler::standing, scheduler::other) {
        Plan::SwitchedOff => said(format!(
            "Daily backup: switched off here; nothing changed. To switch it on: {TURN_ON}"
        )),
        Plan::Disabled => said(format!(
            "Daily backup: disabled in this computer's scheduler; nothing changed. To switch it on again: {TURN_ON}. To keep it off, without the reminder that backups have stopped: {TURN_OFF}"
        )),
        Plan::Unseen => unseen(
            docker_backup::last_good()
                .map(unix)
                .filter(|made| lately(*made, now())),
        ),
        Plan::AlreadyOn => {
            record.wanted = Wanted::On;
            said("Daily backup: already on; nothing changed".to_owned())
        }
        Plan::NameTaken => {
            record.wanted = Wanted::Other;
            record.since = record.since.or(Some(now()));
            let place = scheduler::foreign().unwrap_or_else(|| "an entry of that name".to_owned());
            said(format!(
                "Daily backup: {place} was not made by Pseudolife, so it stays and nothing changed. If it does not back this bank up every day, give it another name, then run: {TURN_ON}"
            ))
        }
        Plan::Other(place) => {
            record.wanted = Wanted::Other;
            record.since = record.since.or(Some(now()));
            said(format!(
                "Daily backup: {place} already does it; nothing changed"
            ))
        }
        // Not remembered: a script run by hand is no schedule, and the next
        // update looks again.
        Plan::Script(at) => said(format!(
            "Daily backup: a backup script of a checkout backed this bank up {}, which may be another user's daily job, so none was added. If nothing does it every day, run: {TURN_ON}",
            ago(now().saturating_sub(at) / 3600)
        )),
        Plan::Schedule => match schedule(ledger) {
            Ok(text) => said(text),
            Err(message) => {
                // No job will ever report this, so the sessions hear of it
                // when there is still no backup in two days.
                ledger.record.failed = Some(Attempt {
                    at: now(),
                    reason: format!("{NOT_SET_UP}{message}"),
                });
                SetUp {
                    text: format!(
                        "Daily backup: NOT set up: {message}. Then run: {TURN_ON}. Until then, back up by hand or from a scheduler of your own: pseudolife-mcp backup. To do without a daily backup for good: {TURN_OFF}"
                    ),
                    failed: true,
                }
            }
        },
    }
}

/// `UNSEEN` and what the backups themselves say. `good`: the last good one,
/// if it is from the last day.
fn unseen(good: Option<u64>) -> SetUp {
    match good {
        Some(made) => SetUp {
            text: format!(
                "Daily backup: {UNSEEN}; nothing changed. The last good backup was made {}",
                ago(now().saturating_sub(made) / 3600)
            ),
            failed: false,
        },
        None => SetUp {
            text: format!(
                "Daily backup: NOT checked: {UNSEEN}, and there is no good backup from the last day. Log in to this computer directly, then run: {TURN_ON}"
            ),
            failed: true,
        },
    }
}

/// The installer's `backup-job ensure`, once the bank is up.
pub(in crate::cli) fn ensure() -> u8 {
    let done = set_up(script_backup());
    if !done.text.is_empty() {
        say(&done.text);
    }
    u8::from(done.failed)
}

fn ago(hours: u64) -> String {
    match hours {
        0 => "less than an hour ago".to_owned(),
        1 => "1 hour ago".to_owned(),
        _ => format!("{hours} hours ago"),
    }
}

/// `doctor`'s line: `/health`'s `last_backup`, and the reason this computer
/// knows when there is none lately.
pub(in crate::cli) fn doctor_line(last_backup: Option<&Value>) -> String {
    line(last_backup, load().as_ref(), scheduler::standing)
}

fn line(
    last_backup: Option<&Value>,
    record: Option<&Record>,
    standing: impl FnOnce() -> Standing,
) -> String {
    const LATE_HOURS: f64 = 48.0;
    let age = last_backup.and_then(|last| last["age_hours"].as_f64());
    let mut said = match age {
        Some(hours) if hours <= LATE_HOURS => {
            format!("last good backup {}", ago(hours.max(0.0) as u64))
        }
        Some(hours) => format!(
            "NO good backup for {:.0} days; run on the bank's computer: pseudolife-mcp backup",
            hours / 24.0
        ),
        None => format!(
            "the daemon knows of no backup of this bank; to back it up every day, run on the bank's computer: {TURN_ON}"
        ),
    };
    let Some(record) = record else {
        return said;
    };
    match record.wanted {
        Wanted::Off => said.push_str("; the daily job is switched off here"),
        Wanted::On => match standing() {
            Standing::Active => {}
            Standing::Unseen => said.push_str(&format!("; the daily job: {UNSEEN}")),
            _ => said.push_str(&format!(
                "; the daily job is missing or switched off in this computer's scheduler; to put it back: {TURN_ON}"
            )),
        },
        _ => {}
    }
    if let Some(lost) = &record.shrunk
        && age.is_some_and(|hours| hours <= LATE_HOURS)
    {
        said.push_str(&format!(
            "; at that backup the bank held far less than within the week before ({lost})"
        ));
    }
    if let Some(failed) = &record.failed {
        said.push_str(&format!("; the last try failed: {}", failed.reason));
    }
    said
}

#[cfg(test)]
#[path = "job_tests.rs"]
mod tests;
