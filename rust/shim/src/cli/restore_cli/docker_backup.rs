//! `pseudolife-mcp backup` of a Docker bank: the same verified backup
//! restore takes before it replaces a bank (`safety::backup`), written under
//! the backup names and rotated. The daemon keeps serving: nothing is
//! stopped. The pair a run reports exists, is complete and was read back
//! (the dump's completion marker, the archive's full read and path checks)
//! before its rename; a failed or interrupted run leaves no file under a
//! backup name.
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use super::{
    bank::{self, Bank, Selectors, Stop},
    docker::{self, Docker},
    execute::Host,
    interrupt, ownership_steps, pathlib, retention,
    safety::{self, BACKUP_PREFIX, Target},
};

/// What `backup` was asked for on a Docker bank.
#[derive(Debug, Clone, Default)]
pub(in crate::cli) struct Request {
    pub container: Option<String>,
    pub daemon_container: Option<String>,
    pub db: Option<String>,
    pub user: Option<String>,
    pub db_port: Option<i128>,
    /// `--out`; else `<data dir>/backups`.
    pub out: Option<PathBuf>,
    /// `--keep-days`: rotate this tool's files older than this.
    pub keep_days: f64,
    /// Beyond those days, whether pairs weeks and months old stay too.
    pub thin: bool,
}

impl Request {
    /// Whether it names a bank instead of taking this computer's.
    pub(in crate::cli) fn names_a_bank(&self) -> bool {
        self.container.is_some()
            || self.daemon_container.is_some()
            || self.db.is_some()
            || self.user.is_some()
            || self.db_port.is_some()
    }

    fn selectors(&self) -> Selectors {
        Selectors {
            container: self.container.clone(),
            daemon_container: self.daemon_container.clone(),
            db: self.db.clone(),
            user: self.user.clone(),
            db_port: self.db_port,
        }
    }
}

const NOTHING: &str = "No backup was written";
/// The backup folder in the data directory.
const FOLDER: &str = "backups";

const FAILED: &str = "backup failed: ";

/// The daemon's record of the last backup, in `/data`.
const LAST_BACKUP: &str = "last-backup.json";

/// Output for this command: `backup failed: ...` on stderr.
fn failed(host: &mut impl Host, message: &str) {
    host.error(&format!("{FAILED}{message}"));
}

/// A refusal text from the shared checks, with this command's ending; a
/// message naming a file left under its final name keeps its own ending.
fn ours(message: &str) -> String {
    let message = message
        .replace("the bank you are restoring", "the bank")
        .replace("Nothing was restored", NOTHING)
        .replace("Nothing was changed", NOTHING);
    if message.ends_with(NOTHING) || message.contains(safety::LEFT_BEHIND) {
        message
    } else {
        format!("{message}. {NOTHING}")
    }
}

/// Whether this host runs a Docker bank, as `configured` found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::cli) enum Configured {
    /// The daemon or PostgreSQL container exists.
    Yes,
    /// No `docker` program, or Docker answered and neither container exists.
    No,
    /// `docker` resolves but could not be asked (an engine that is stopped
    /// or starting, a listing over 10 seconds): the reason.
    Unknown(String),
}

/// Whether a Docker bank is configured on this host: `docker` resolves and
/// `docker ps -a` lists the daemon or PostgreSQL container. The listing's
/// exit is the signal: 0 with neither name is no Docker bank, and a listing
/// that fails or never finishes leaves it unknown.
pub(in crate::cli) fn configured() -> Configured {
    let Ok(program) = docker::program() else {
        return Configured::No;
    };
    let mut runner = docker::Real {
        program,
        interruptible: false,
    };
    let args: Vec<String> = ["ps", "-a", "--format", "{{.Names}}"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let ran = runner.run(&args, Duration::from_secs(10));
    listed(&ran)
}

/// `configured`'s reading of `docker ps -a --format {{.Names}}`.
fn listed(ran: &docker::Ran) -> Configured {
    if ran.failed {
        return Configured::Unknown(format!(
            "docker ps -a failed: {}",
            ran.fault.as_deref().unwrap_or("it did not run")
        ));
    }
    if ran.code != 0 {
        let said = crate::pg::resolution::plain_cause(&String::from_utf8_lossy(&ran.stderr))
            .map_or_else(String::new, |said| format!(": {said}"));
        return Configured::Unknown(format!("docker ps -a exited {}{said}", ran.code));
    }
    let names = String::from_utf8_lossy(&ran.stdout).into_owned();
    if names
        .lines()
        .map(str::trim)
        .any(|name| name == bank::DAEMON_CONTAINER || name == bank::PG_CONTAINER)
    {
        Configured::Yes
    } else {
        Configured::No
    }
}

/// How one run ended.
#[derive(Debug, Default)]
pub(in crate::cli) struct Report {
    pub code: u8,
    /// A verified pair was written, whatever came after it.
    pub complete: bool,
    /// The last failure this run named.
    pub reason: Option<String>,
    /// Another command held the lock or a container of the bank was not
    /// there, so the next try can be soon.
    pub soon: bool,
    /// What the bank lost against the pairs of the last week.
    pub shrunk: Option<String>,
}

/// Run the backup under the update lock.
pub(in crate::cli) fn run(request: &Request) -> Report {
    run_reporting(request, false)
}

/// The same backup for a command whose standard output carries its own
/// answer (the installer's `engine prepare`): every line goes to stderr.
pub(in crate::cli) fn run_on_stderr(request: &Request) -> u8 {
    run_reporting(request, true).code
}

fn run_reporting(request: &Request, on_stderr: bool) -> Report {
    let mut host = Reporting {
        inner: super::RealHost,
        on_stderr,
        report: Report::default(),
    };
    let code = run_with(request, &mut host);
    Report {
        code,
        ..host.report
    }
}

/// The docker program's full path, when there is one.
pub(in crate::cli) fn program() -> Option<PathBuf> {
    docker::program().ok()
}

/// Whether the bank can be backed up now, or why not: Docker is not up, or
/// the stack is down.
pub(in crate::cli) fn bank_is_up(request: &Request) -> Result<(), String> {
    let program = docker::program()
        .map_err(|_| "no docker program was found where the job looks for it".to_owned())?;
    let (pg, _) = bank::containers(&request.selectors());
    let mut runner = docker::Real {
        program,
        interruptible: false,
    };
    let args = ["inspect", "--format", "{{.State.Running}}", &pg].map(str::to_owned);
    let ran = runner.run(&args, Duration::from_secs(30));
    if ran.ok() {
        return match ran.stdout.trim_ascii() {
            b"true" => Ok(()),
            _ => Err(format!("the bank's container {pg} is stopped")),
        };
    }
    Err(match bank::absence(&ran) {
        bank::Absence::NoContainer => format!("the bank's container {pg} does not exist"),
        _ => "Docker does not answer; is it running?".to_owned(),
    })
}

/// This computer's bank as the pairs in its default folder name it, and
/// whether the computer has its mark.
fn own_bank(data_dir: &Path) -> (retention::Bank, bool) {
    let computer = retention::known_computer(data_dir).ok().flatten();
    let marked = computer.is_some();
    let bank = retention::Bank {
        computer: computer.unwrap_or_default(),
        container: String::new(),
        database: String::new(),
        named: false,
    };
    (bank, marked)
}

/// When this computer's bank was last backed up into its own folder: the
/// newest whole pair there, not counting one from a clock that was ahead. A
/// pair gets its names only once it is verified.
pub(in crate::cli) fn last_good() -> Option<SystemTime> {
    let data_dir = super::data_dir()?;
    last_good_in(&data_dir)
}

fn last_good_in(data_dir: &Path) -> Option<SystemTime> {
    let (bank, marked) = own_bank(data_dir);
    let folder = retention::scan(&data_dir.join(FOLDER), &bank).ok()?;
    let now = SystemTime::now();
    let made = folder.own.iter().filter_map(|pair| pair.complete);
    // Before the first run, and while the mark cannot be read or written, a
    // pair that names nobody is most likely this bank's.
    let unnamed = folder.unnamed.into_iter().filter(|_| !marked);
    made.chain(unnamed).filter(|at| *at <= now).max()
}

/// How many backups in this computer's own folder do not say whose they are,
/// so that nothing will remove them; and the folder.
pub(in crate::cli) fn unnamed() -> Option<(usize, PathBuf)> {
    let data_dir = super::data_dir()?;
    let folder = data_dir.join(FOLDER);
    let there = retention::scan(&folder, &own_bank(&data_dir).0).ok()?;
    let count = there.unnamed.len();
    (count > 0).then_some((count, folder))
}

/// A restore brings back `/data` as it was, and with it an old record of the
/// last backup. Put this computer's newest one there again, unless the
/// daemon knows of a later one.
pub(in crate::cli) fn retell_last() {
    let (Ok(program), Some(directory)) = (docker::program(), super::data_dir()) else {
        return;
    };
    let Some(newest) = newest_manifest(&directory) else {
        return;
    };
    let mut runner = docker::Real {
        program,
        interruptible: false,
    };
    let (pg, daemon) = bank::containers(&Selectors::default());
    let mut bank = Bank {
        docker: &mut runner,
        pg,
        daemon,
    };
    retell_through(&mut bank, &directory, newest);
}

/// The manifest of this computer's newest whole pair in its own folder.
fn newest_manifest(data_dir: &Path) -> Option<serde_json::Value> {
    let folder = data_dir.join(FOLDER);
    let own = retention::scan(&folder, &own_bank(data_dir).0).ok()?.own;
    let now = SystemTime::now();
    let made = own
        .iter()
        .filter_map(|pair| Some((pair.complete.filter(|at| *at <= now)?, &pair.stamp)));
    retention::read_manifest(&folder, made.max()?.1)
}

fn retell_through<D: Docker>(bank: &mut Bank<'_, D>, directory: &Path, newest: serde_json::Value) {
    let daemon = bank.daemon.clone();
    let last = asked_of(bank.docker, &daemon, LAST_BACKUP);
    // Both are written the same way, so the text orders them.
    let at = |of: &serde_json::Value| of["created_at"].as_str().map(str::to_owned);
    if last.as_ref().and_then(at) < at(&newest) {
        record(bank, directory, last, newest);
    }
}

/// Put `value` as `/data/<name>` into the daemon, if it is up.
pub(in crate::cli) fn tell(value: &serde_json::Value, name: &str) -> bool {
    let (Ok(program), Some(directory)) = (docker::program(), super::data_dir()) else {
        return false;
    };
    let mut runner = docker::Real {
        program,
        interruptible: false,
    };
    let (pg, daemon) = bank::containers(&Selectors::default());
    let mut bank = Bank {
        docker: &mut runner,
        pg,
        daemon,
    };
    tell_through(&mut bank, &directory, value, name)
}

/// [`tell`] in a daemon already chosen; the file it reads from is written to
/// `directory`.
fn tell_through<D: Docker>(
    bank: &mut Bank<'_, D>,
    directory: &Path,
    value: &serde_json::Value,
    name: &str,
) -> bool {
    let part = directory.join(format!(".{name}-{}", uuid::Uuid::new_v4().simple()));
    let told = fs::write(&part, value.to_string()).is_ok() && tell_daemon(bank, &part, name);
    let _ = fs::remove_file(&part);
    told
}

/// What `/data/<name>` in the daemon holds, if it is up and has that file.
pub(in crate::cli) fn asked(name: &str) -> Option<serde_json::Value> {
    let mut runner = docker::Real {
        program: docker::program().ok()?,
        interruptible: false,
    };
    let (_, daemon) = bank::containers(&Selectors::default());
    asked_of(&mut runner, &daemon, name)
}

fn asked_of(docker: &mut impl Docker, daemon: &str, name: &str) -> Option<serde_json::Value> {
    let path = format!("/data/{name}");
    let args = ["exec", daemon, "cat", &path].map(str::to_owned);
    let ran = docker.run(&args, Duration::from_secs(30));
    ran.ok()
        .then(|| serde_json::from_slice(&ran.stdout).ok())
        .flatten()
}

/// The last backup by one of the checkout's scripts, as the daemon's record
/// of the last backup tells it. This command's own record names the container
/// it is of, which the scripts' never does, and carries the time of the
/// script's that it replaced.
pub(in crate::cli) fn by_script(last: &serde_json::Value) -> Option<&str> {
    let key = match last.get("container") {
        None => "created_at",
        Some(_) => "script_at",
    };
    last[key].as_str()
}

struct Reporting<H: Host> {
    inner: H,
    on_stderr: bool,
    report: Report,
}

impl<H: Host> Host for Reporting<H> {
    fn info(&mut self, line: &str) {
        if self.on_stderr {
            self.inner.error(line);
        } else {
            self.inner.info(line);
        }
    }
    fn error(&mut self, line: &str) {
        if let Some(reason) = line.strip_prefix(FAILED) {
            self.report.reason = Some(reason.to_owned());
        }
        self.inner.error(line);
    }
    fn completed(&mut self) {
        self.report.complete = true;
    }
    fn shrunk(&mut self, lost: String) {
        self.report.shrunk = Some(lost);
    }
    fn soon(&mut self) {
        self.report.soon = true;
    }
    fn health(&mut self, url: &str) -> Option<serde_json::Value> {
        self.inner.health(url)
    }
    fn sleep(&mut self, duration: Duration) {
        self.inner.sleep(duration);
    }
    fn stamp(&mut self) -> String {
        self.inner.stamp()
    }
    fn run_tag(&mut self) -> String {
        self.inner.run_tag()
    }
    fn now(&mut self) -> String {
        self.inner.now()
    }
    fn host_space(&mut self, directory: &str, floor: u128) -> bank::Step<()> {
        self.inner.host_space(directory, floor)
    }
}

fn run_with(request: &Request, host: &mut impl Host) -> u8 {
    let Some(directory) = super::data_dir() else {
        failed(
            host,
            "cannot find your home directory for the update lock and the default backup directory; set HOME (USERPROFILE on Windows) or PSEUDOLIFE_MCP_DATA_DIR, then retry. No backup was written",
        );
        return 2;
    };
    let result = super::with_update_lock(&directory, || match docker::program() {
        Err(message) => {
            failed(host, &ours(message));
            2
        }
        Ok(program) => {
            let _guard = interrupt::Guard::install();
            let mut runner = docker::Real {
                program,
                interruptible: true,
            };
            let code = backup(&mut runner, host, request, &directory);
            if code != 0 && interrupt::requested() && code != 130 {
                130
            } else {
                code
            }
        }
    });
    match result {
        Ok(code) => code,
        Err(super::LockRefusal::Busy(pid)) => {
            host.soon();
            failed(
                host,
                &format!(
                    "another pseudolife-mcp update, restore or backup is running (pid {pid}); nothing was changed. Run this again when it has finished"
                ),
            );
            2
        }
        Err(super::LockRefusal::Unavailable(error)) => {
            failed(
                host,
                &format!(
                    "cannot take the update lock in {} ({error}); make that directory writable, then retry. No backup was written",
                    directory.display()
                ),
            );
            2
        }
    }
}

/// The backup itself, once the lock is held: select, check, write, rotate.
pub(super) fn backup<D: Docker, H: Host>(
    docker: &mut D,
    host: &mut H,
    request: &Request,
    data_dir: &Path,
) -> u8 {
    let refusal = |host: &mut H, Stop(message, code): Stop| {
        if (code == 130 || interrupt::requested()) && !message.contains(safety::LEFT_BEHIND) {
            failed(
                host,
                "the backup was interrupted. No backup was written (a partial file it could not remove is removed by a later backup)",
            );
        } else {
            failed(host, &ours(&message));
        }
        code
    };
    let selectors = request.selectors();
    let (pg, daemon) = bank::containers(&selectors);
    let mut bank = Bank { docker, pg, daemon };
    let chosen = match bank::select(&mut bank, &selectors) {
        Ok(chosen) => chosen,
        Err(stop) => {
            // Somebody may be putting a new one in its place.
            let gone = |name| {
                stop.0
                    .starts_with(&format!("the container {name} does not exist"))
            };
            if gone(&bank.pg) || gone(&bank.daemon) {
                host.soon();
            }
            return refusal(host, stop);
        }
    };
    match bank::database_exists(&mut bank, &chosen) {
        Ok(true) => {}
        Ok(false) => {
            failed(
                host,
                &format!(
                    "the database {} does not exist in {}; name the bank's database with --db <database>, then retry. No backup was written",
                    chosen.db, chosen.pg
                ),
            );
            return 2;
        }
        Err(stop) => return refusal(host, stop),
    }
    let out = match &request.out {
        Some(out) => out.clone(),
        None => data_dir.join(FOLDER),
    };
    let out = std::path::absolute(&out).unwrap_or(out);
    let shown = out.to_string_lossy().into_owned();
    let Some(resolved) = pathlib::resolve(&out) else {
        failed(
            host,
            &format!(
                "cannot resolve the backup directory {shown}; make it and its parents readable (no symlink loop), or choose another --out, then retry. No backup was written"
            ),
        );
        return 2;
    };
    if let Ok(meta) = fs::metadata(&resolved)
        && !meta.is_dir()
    {
        failed(
            host,
            &format!(
                "--out names {resolved}, which is not a directory; name a directory with --out <directory>, then retry. No backup was written"
            ),
        );
        return 2;
    }
    match bank::inside_state_mount(&chosen, &resolved) {
        Ok(false) => {}
        Ok(true) => {
            failed(
                host,
                &format!(
                    "the backup directory {resolved} is inside the daemon's /data volume, which the backup archives; choose --out <directory outside it>, then retry. No backup was written"
                ),
            );
            return 2;
        }
        Err(stop) => return refusal(host, stop),
    }
    let folder = Path::new(&resolved);
    for (path, outcome) in sweep_parts(folder, SystemTime::now()) {
        match outcome {
            Ok(()) => host.info(&format!(
                "removed partial file an interrupted backup left: {}",
                path.display()
            )),
            Err(error) => host.error(&format!(
                "warning: could not remove {}, a partial file an interrupted backup left ({error}); delete it yourself",
                path.display()
            )),
        }
    }
    let run_tag = host.run_tag();
    let database = bank::database_size(&mut bank, &chosen);
    let floor = room(database, bank::state_size(&mut bank));
    let checks = host
        .host_space(&resolved, floor)
        .map_err(|stop| {
            let known = host.host_space(&resolved, 0).is_ok();
            short_of_room(stop, if known { taken(folder) } else { 0 })
        })
        .and_then(|()| bank.storage_space(&chosen.image, &run_tag, floor));
    if let Err(stop) = checks {
        return refusal(host, stop);
    }
    let stamp = host.stamp();
    // Before anything is written: can the daemon account use its volumes?
    // A model cache it cannot use is repaired now; the state after its pair.
    // A check that cannot run never costs the backup itself: the pair is
    // written, and the cause is reported with it.
    let mut unchecked = None;
    let ownership = match ownership_steps::preflight(&mut bank, &chosen.running, data_dir, &stamp) {
        Ok(checked) => checked,
        Err(Stop(_, 130)) => return refusal(host, Stop("interrupted".into(), 130)),
        Err(Stop(message, _)) => {
            unchecked = Some(message);
            None
        }
    };
    if let Some(models) = ownership.as_ref().and_then(|c| c.models.as_ref()) {
        host.info(&models.line());
    }
    let target = Target {
        pg: chosen.pg.clone(),
        port: chosen.port,
        user: chosen.user.clone(),
        db: chosen.db.clone(),
        image: chosen.image.clone(),
        directory: resolved.clone(),
        include_database: true,
        prefix: BACKUP_PREFIX,
    };
    let pair = match safety::backup(&mut bank, &target, &stamp) {
        Ok(pair) => pair,
        Err(_) if bank.docker.interrupted() => {
            return refusal(host, Stop("interrupted".into(), 130));
        }
        Err(stop) => return refusal(host, stop),
    };
    let dump = pair.dump.clone().expect("the database is included");
    let published = [dump.as_path(), pair.state.as_path()];
    // A Ctrl-C after the pair was published still cancels the backup: its
    // files go and nothing is rotated.
    if bank.docker.interrupted() {
        let left = safety::unpublish(&published);
        if left.is_empty() {
            return refusal(host, Stop("interrupted".into(), 130));
        }
        failed(
            host,
            &safety::with_leftovers(
                "the backup was interrupted after its pair was written".into(),
                &left,
            ),
        );
        return 130;
    }
    // The files reported are the files on disk.
    for path in published {
        if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
            let left = safety::unpublish(&published);
            let message = format!(
                "{} is missing after it was written; check the backup directory's filesystem, then retry",
                path.display()
            );
            if left.is_empty() {
                failed(host, &format!("{message}. {NOTHING}"));
            } else {
                failed(host, &safety::with_leftovers(message, &left));
            }
            return 1;
        }
    }
    host.completed();
    host.info(&format!("bank dump:     {}", dump.display()));
    host.info(&format!("state archive: {}", pair.state.display()));
    if let Some(message) = unchecked {
        host.error(&format!(
            "warning: the backup above is complete, but {message}"
        ));
    }
    // The state's repair waits for the verified pair that holds it as it
    // was. A failed one is reported, but rotation still runs: a scheduled
    // backup on such a host must not pile up pairs.
    let mut repair_failed = 0;
    if let Some(checked) = ownership.as_ref().filter(|c| !c.state_usable()) {
        match ownership_steps::repair_state(&mut bank, checked, data_dir, &stamp) {
            Ok(repaired) => host.info(&repaired.line()),
            // An interrupt stops here: nothing is rotated after a Ctrl-C.
            Err(Stop(message, 130)) => {
                failed(
                    host,
                    &format!(
                        "the backup above is complete, but its ownership repair was {message}; nothing was rotated. Run the backup again to finish the repair"
                    ),
                );
                return 130;
            }
            Err(Stop(message, code)) => {
                failed(
                    host,
                    &format!("the backup above is complete, but {message}"),
                );
                repair_failed = code.max(1);
            }
        }
    }
    if !pair.archive_retries.is_empty() {
        host.info(&format!(
            "state archive taken on attempt {}: tar reported a file in /data changing while it read the earlier attempts ({})",
            pair.archive_retries.len() + 1,
            pair.archive_retries.join("; ")
        ));
    }
    let keep: HashSet<PathBuf> = [dump, pair.state.clone()].into_iter().collect();
    let protected = match journal_files(data_dir) {
        Ok(protected) => protected,
        Err(reason) => {
            host.error(&format!(
                "warning: rotation was skipped: {reason}, so the files a restore journal names are unknown and nothing was rotated (the new backup is complete)"
            ));
            return repair_failed;
        }
    };
    let own = own_pairs(
        &mut bank,
        host,
        &Finished {
            folder,
            data_dir,
            stamp: &stamp,
            counts: &pair.counts,
            container: &chosen.pg,
            database: &chosen.db,
            named: request.names_a_bank(),
        },
    );
    // From here on earlier backups go, never after a Ctrl-C.
    if bank.docker.interrupted() {
        failed(
            host,
            "the backup above is complete, but the run was interrupted before the earlier ones were rotated; none was removed",
        );
        return 130;
    }
    let Some(own) = own else {
        return repair_failed;
    };
    let rotation = rotate(
        folder,
        request.keep_days,
        request.thin,
        &keep,
        &protected,
        &own,
        SystemTime::now(),
    );
    retention::sweep_manifests(folder, &rotation.removed);
    for path in &rotation.removed {
        host.info(&format!("rotated out:   {}", path.display()));
    }
    for (path, error, partner_removed) in &rotation.failed {
        if *partner_removed {
            host.error(&format!(
                "warning: could not rotate out {} ({error}) after the other half of its pair was removed; it is left on its own, so delete it yourself (the new backup is complete)",
                path.display()
            ));
        } else {
            host.error(&format!(
                "warning: could not rotate out {} ({error}); its pair was kept whole (the new backup is complete)",
                path.display()
            ));
        }
    }
    for path in &rotation.unpaired {
        host.info(&format!(
            "kept unpaired: {} (the other half of its pair is missing; rotation removes only whole pairs, so delete it yourself if you do not need it)",
            path.display()
        ));
    }
    repair_failed
}

/// The room to ask for, by the bank's size now and not by an earlier copy's:
/// one and a half times the database and `/data`, and 2 GiB for everything
/// else. A copy is compressed; measured ones took 55 to 70% of the bank. A
/// half that nobody can measure (`/data`, while the daemon is stopped) counts
/// as the rest of a restore's floor.
fn room(database: Option<u128>, state: Option<u128>) -> u128 {
    let size = database.unwrap_or(0).saturating_add(state.unwrap_or(0));
    let rest = if database.is_some() && state.is_some() {
        bank::BACKUP_FREE
    } else {
        bank::MIN_FREE
    };
    rest.saturating_add(size.saturating_add(size / 2))
}

/// The refusal of a folder without room, with what the backups there take: on
/// a small disk they are what fills it.
fn short_of_room(Stop(message, code): Stop, taken: u128) -> Stop {
    if taken == 0 {
        return Stop(message, code);
    }
    let message = message.replace(". Nothing was changed", "");
    Stop(
        format!(
            "{message}. The backups there take {}; if you do not need the oldest ones, delete them",
            bank::gib(taken)
        ),
        code,
    )
}

/// The bytes that this command's files in `folder` take.
fn taken(folder: &Path) -> u128 {
    fs::read_dir(folder).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|entry| entry.file_name().to_str().and_then(rotation_name).is_some())
            .filter_map(|entry| Some(u128::from(entry.metadata().ok()?.len())))
            .sum()
    })
}

/// The pair one run just wrote, and of which bank.
struct Finished<'a> {
    folder: &'a Path,
    data_dir: &'a Path,
    stamp: &'a str,
    counts: &'a retention::Counts,
    container: &'a str,
    database: &'a str,
    named: bool,
}

/// Say whose the new pair is, there and to the daemon, and which pairs in the
/// folder are the same bank's: rotation touches no other. `None`, with the
/// reason said, when nobody can tell.
fn own_pairs<D: Docker, H: Host>(
    bank: &mut Bank<'_, D>,
    host: &mut H,
    of: &Finished<'_>,
) -> Option<HashSet<String>> {
    let Finished { folder, .. } = *of;
    let computer = match retention::computer(of.data_dir) {
        Ok(computer) => computer,
        Err(error) => {
            host.error(&format!(
                "warning: the backup is complete, but this computer's mark in {} could not be read or written ({error}), so nobody can tell which earlier backups are its own and none was removed; make that folder writable",
                of.data_dir.display()
            ));
            return None;
        }
    };
    let whose = retention::Bank {
        computer,
        container: of.container.to_owned(),
        database: of.database.to_owned(),
        named: of.named,
    };
    let now = SystemTime::now();
    let manifest = retention::manifest(of.stamp, &whose, of.counts, now);
    if let Err(error) = retention::write_manifest(folder, of.stamp, &manifest) {
        host.error(&format!(
            "warning: the backup is complete, but the note that says whose it is could not be written to {} ({error}), so no later backup removes it; make that folder writable",
            folder.display()
        ));
    }
    // A bank named in the options may not be the one this daemon serves.
    if !of.named {
        let daemon = bank.daemon.clone();
        let last = asked_of(bank.docker, &daemon, LAST_BACKUP);
        if !record(bank, of.data_dir, last, manifest.clone()) {
            host.error(&format!(
                "warning: the backup is complete, but the daemon in {daemon} could not be told, so /health and the session briefing may show an older one until the next backup"
            ));
        }
    }
    let pairs = match retention::scan(folder, &whose) {
        Ok(pairs) => pairs,
        Err(error) => {
            host.error(&format!(
                "warning: the backup is complete, but the earlier ones in {} could not be looked through ({error}), so none was removed; make that folder readable",
                folder.display()
            ));
            return None;
        }
    };
    if !pairs.unnamed.is_empty() {
        host.info(&format!(
            "earlier backups in {} that do not say which bank they are of: {}. They stay; delete them yourself if you do not need them",
            folder.display(),
            pairs.unnamed.len()
        ));
    }
    if let Some(lost) = retention::shrunk(&pairs.own, now, &manifest) {
        host.shrunk(lost);
    }
    Some(pairs.own.into_iter().map(|pair| pair.stamp).collect())
}

const WEEK: i32 = 7;
/// Seven days hold this many daily pairs. As many stay after days without a
/// backup, or three new ones would push out the last from before a loss.
const DAILY: usize = 8;
/// How many weekly pairs stay beyond the daily ones, and how many monthly
/// ones beyond those.
const WEEKS: usize = 4;
const MONTHS: usize = 6;
/// A month here is four weeks, so that it begins where a week does.
const MONTH: i32 = 4 * WEEK;

/// Which of these stamps (all past `--keep-days`) stay: the first of each of
/// the newest weeks, and before those the first of each of the newest months.
/// Weeks and months have fixed beginnings, so a pair kept today is not
/// dropped tomorrow for another one of the same week, and the first of a
/// month was the first of its week.
fn thinned<'a>(old: impl Iterator<Item = &'a str>) -> HashSet<String> {
    use chrono::Datelike;
    let day = |stamp: &str| {
        chrono::NaiveDate::parse_from_str(&stamp[..8], "%Y%m%d")
            .map_or(0, |day| day.num_days_from_ce())
    };
    let mut weeks: BTreeMap<i32, &str> = BTreeMap::new();
    for stamp in old {
        let first = weeks.entry(day(stamp) / WEEK).or_insert(stamp);
        *first = (*first).min(stamp);
    }
    let firsts: Vec<&str> = weeks.into_values().collect();
    let (before, weekly) = firsts.split_at(firsts.len().saturating_sub(WEEKS));
    let mut months: BTreeMap<i32, &str> = BTreeMap::new();
    for stamp in before {
        months.entry(day(stamp) / MONTH).or_insert(stamp);
    }
    let monthly = months.into_values().rev().take(MONTHS);
    weekly
        .iter()
        .copied()
        .chain(monthly)
        .map(str::to_owned)
        .collect()
}

/// Write `manifest` as `/data/last-backup.json` in the running daemon, for
/// `/health` and the session briefing. Written as the owner of `/data`, the
/// daemon's account: it cannot read a private file `docker cp` brings in, and
/// the installer and the next backup repair or refuse a file it cannot write.
/// The backup is complete either way, so a failure is only said.
fn record<D: Docker>(
    bank: &mut Bank<'_, D>,
    data_dir: &Path,
    last: Option<serde_json::Value>,
    mut manifest: serde_json::Value,
) -> bool {
    // `update` must still see that a checkout's script backs this bank up.
    if let Some(at) = last.as_ref().and_then(by_script) {
        manifest["script_at"] = at.into();
    }
    tell_through(bank, data_dir, &manifest, LAST_BACKUP)
}

fn tell_daemon<D: Docker>(bank: &mut Bank<'_, D>, path: &Path, name: &str) -> bool {
    const OWNER: &str = "stat -c %u:%g /data";
    const WRITE: &str = r#"cat > "/data/.$1.part" && mv -f "/data/.$1.part" "/data/$1""#;
    let daemon = bank.daemon.clone();
    let argv = |args: &[&str]| args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let asked = bank.docker.run_io(
        &argv(&["exec", &daemon, "sh", "-c", OWNER]),
        bank::MINUTE,
        docker::Input::Null,
        docker::Output::Capture,
    );
    let owner = String::from_utf8_lossy(&asked.stdout).trim().to_owned();
    if !asked.ok() || owner.is_empty() || !owner.bytes().all(|b| b.is_ascii_digit() || b == b':') {
        return false;
    }
    bank.docker
        .run_io(
            &argv(&[
                "exec", "-i", "-u", &owner, &daemon, "sh", "-c", WRITE, "_", name,
            ]),
            bank::MINUTE,
            docker::Input::File(path),
            docker::Output::Capture,
        )
        .ok()
}

/// A killed backup's partial files stop changing; one changed this recently
/// may still be written by a backup that takes no update lock (a 0.23.x
/// client), so it is left alone.
const PART_IDLE: Duration = Duration::from_secs(600);

/// Remove the partial files killed backups left in `directory`: this
/// command's exact names plus `.part`, regular files only, unchanged for
/// [`PART_IDLE`]. Runs under the update lock, so no native backup owns one.
fn sweep_parts(directory: &Path, now: SystemTime) -> Vec<(PathBuf, std::io::Result<()>)> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?.strip_suffix(".part")?;
            if rotation_name(name).is_none() && retention::manifest_stamp(name).is_none() {
                return None;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() {
                return None;
            }
            let idle = now.duration_since(meta.modified().ok()?).ok()?;
            (idle >= PART_IDLE).then(|| {
                let outcome = fs::remove_file(&path);
                (path, outcome)
            })
        })
        .collect()
}

/// The stamp of a restore's recovery note, `pseudolife_restore-<stamp>.txt`:
/// a native restore before the safety prefix wrote its safety pair under
/// the backup names with this stamp, so that pair is never rotated.
fn note_stamp(name: &str) -> Option<&str> {
    let stamp = name
        .strip_prefix("pseudolife_restore-")?
        .strip_suffix(".txt")?;
    stamp_shape(stamp).then_some(stamp)
}

/// `YYYYmmdd-HHMMSS-<8 lowercase hex>`.
pub(super) fn stamp_shape(stamp: &str) -> bool {
    let bytes = stamp.as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    let hex = |range: std::ops::Range<usize>| {
        bytes[range]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    };
    bytes.len() == 24
        && digits(0..8)
        && bytes[8] == b'-'
        && digits(9..15)
        && bytes[15] == b'-'
        && hex(16..24)
}

/// Which half of a pair one of this command's names is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Half {
    Dump = 0,
    State = 1,
}

/// `pseudolife_memory-YYYYmmdd-HHMMSS-<8 hex>.sql.gz` or
/// `pseudolife_state-...tgz`: this command's own names, nothing else; the
/// half and the stamp.
pub(super) fn rotation_name(name: &str) -> Option<(Half, &str)> {
    let (half, stamp) = if let Some(stamp) = name
        .strip_prefix("pseudolife_memory-")
        .and_then(|rest| rest.strip_suffix(".sql.gz"))
    {
        (Half::Dump, stamp)
    } else {
        let stamp = name
            .strip_prefix("pseudolife_state-")
            .and_then(|rest| rest.strip_suffix(".tgz"))?;
        (Half::State, stamp)
    };
    stamp_shape(stamp).then_some((half, stamp))
}

/// The files every restore journal in `data_dir` names: never rotated. An
/// error when the directory cannot be listed or a journal cannot be read:
/// its files are then unknown. A journal from before `state_archive` was
/// recorded protects the state archive named like its backup file too.
pub(super) fn journal_files(data_dir: &Path) -> Result<HashSet<PathBuf>, String> {
    let unlisted = |error: std::io::Error| {
        format!(
            "the data directory {} cannot be listed ({error})",
            data_dir.display()
        )
    };
    let mut files = HashSet::new();
    let entries = match fs::read_dir(data_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(files),
        Err(error) => return Err(unlisted(error)),
    };
    for entry in entries {
        let entry = entry.map_err(unlisted)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("restore-in-progress") || !name.ends_with(".json") {
            continue;
        }
        let path = entry.path();
        let bytes = fs::read(&path).map_err(|error| {
            format!(
                "the restore journal {} cannot be read ({error})",
                path.display()
            )
        })?;
        let value = serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|error| {
            format!(
                "the restore journal {} is not valid JSON ({error})",
                path.display()
            )
        })?;
        for key in [
            "safety_dump",
            "safety_state",
            "backup_file",
            "state_archive",
        ] {
            if let Some(path) = value[key].as_str() {
                files.insert(PathBuf::from(path));
            }
        }
        // The state archive a restore would finish with, named like its
        // backup file (a journal without `state_archive`).
        if let Some(backup) = value["backup_file"].as_str() {
            let backup = Path::new(backup);
            if let Some((_, stamp)) = backup
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(rotation_name)
            {
                files.insert(backup.with_file_name(format!("pseudolife_state-{stamp}.tgz")));
            }
        }
    }
    Ok(files)
}

pub(super) fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

/// What one rotation did.
#[derive(Debug, Default)]
pub(super) struct Rotation {
    /// Removed files, each pair's archive before its dump.
    pub removed: Vec<PathBuf>,
    /// A file whose removal failed, why, and whether the other half of its
    /// pair was already removed.
    pub failed: Vec<(PathBuf, std::io::Error, bool)>,
    /// Halves whose partner is missing: never removed, listed instead.
    pub unpaired: Vec<PathBuf>,
}

/// Rotate by pair: this command's files are grouped by stamp, and a pair
/// (a dump and an archive of one stamp) is kept or removed whole. The newest
/// three complete pairs, this run's files and every file a restore journal
/// names are kept; an older pair goes once both halves are older than
/// `keep_days`, except with `thin` those [`thinned`] picks. A half without
/// its partner (a state-only pair of a 0.23.x restore, a hand-deleted half, a
/// run killed between its renames) never counts as a pair and is never
/// removed, only listed. Runs only after this run's pair was written. Pairs
/// that are not in `own` are neither counted nor removed. A NaN or `+inf`
/// `keep_days` removes nothing; a negative one (`-inf` too) keeps only the
/// newest three pairs. With `thin` the newest [`DAILY`] pairs stay whatever
/// their age.
pub(super) fn rotate(
    directory: &Path,
    keep_days: f64,
    thin: bool,
    keep: &HashSet<PathBuf>,
    protected: &HashSet<PathBuf>,
    own: &HashSet<String>,
    now: SystemTime,
) -> Rotation {
    let mut rotation = Rotation::default();
    let Ok(entries) = fs::read_dir(directory) else {
        return rotation;
    };
    let entries: Vec<_> = entries.flatten().collect();
    let noted: HashSet<String> = entries
        .iter()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(note_stamp)
                .map(str::to_owned)
        })
        .collect();
    let mut pairs: BTreeMap<String, [Option<PathBuf>; 2]> = BTreeMap::new();
    for entry in entries {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some((half, stamp)) = rotation_name(&name) else {
            continue;
        };
        // A restore's safety pair under the backup names, kept by its note.
        if noted.contains(stamp) || !own.contains(stamp) {
            continue;
        }
        let path = entry.path();
        // Regular files only: never a link or a directory.
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        pairs.entry(stamp.to_owned()).or_default()[half as usize] = Some(path);
    }
    let seconds = |time: SystemTime| {
        time.duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
    };
    let cutoff = seconds(now) - keep_days * 86400.0;
    // NaN compares false: nothing is old enough.
    let old = |path: &Path| {
        fs::metadata(path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| seconds(modified) < cutoff)
    };
    let held = |path: &Path| {
        keep.iter().any(|k| same_file(k, path)) || protected.iter().any(|p| same_file(p, path))
    };
    let thinned = if thin {
        thinned(pairs.iter().filter_map(|(stamp, [dump, state])| {
            (old(dump.as_ref()?) && old(state.as_ref()?)).then_some(stamp.as_str())
        }))
    } else {
        HashSet::new()
    };
    let mut complete = 0;
    let newest = if thin { DAILY } else { 3 };
    // Newest stamp first.
    for (stamp, [dump, state]) in pairs.into_iter().rev() {
        let (Some(dump), Some(state)) = (dump.clone(), state.clone()) else {
            rotation
                .unpaired
                .extend(dump.or(state).filter(|path| !held(path)));
            continue;
        };
        complete += 1;
        if complete <= newest
            || thinned.contains(&stamp)
            || held(&dump)
            || held(&state)
            || !(old(&dump) && old(&state))
        {
            continue;
        }
        // The archive goes first; when it cannot, the pair stays whole.
        match fs::remove_file(&state) {
            Err(error) => rotation.failed.push((state, error, false)),
            Ok(()) => {
                rotation.removed.push(state);
                match fs::remove_file(&dump) {
                    Ok(()) => rotation.removed.push(dump),
                    Err(error) => rotation.failed.push((dump, error, true)),
                }
            }
        }
    }
    rotation
}

#[cfg(test)]
mod tests {
    use super::super::execute_tests::{Dir, Fake, FakeHost, STAMP, label, ready_host};
    use super::*;
    use serde_json::json;

    fn request(out: &Path) -> Request {
        Request {
            container: Some("p".into()),
            daemon_container: Some("d".into()),
            db: Some("db".into()),
            user: Some("u".into()),
            db_port: Some(5432),
            out: Some(out.to_path_buf()),
            keep_days: 7.0,
            thin: false,
        }
    }

    fn fake(mount_source: &str) -> Fake {
        let daemon = json!([{
            "Image": "img",
            "State": {"Running": true},
            "Mounts": [{"Destination": "/data", "Source": mount_source}],
        }])
        .to_string();
        let pg = json!([{"State": {"Running": true}}]).to_string();
        Fake {
            docs: [("d".to_owned(), daemon), ("p".to_owned(), pg)]
                .into_iter()
                .collect(),
            ..Fake::default()
        }
    }

    /// The backup directory as the product resolves it before it prints a
    /// path (a Windows short name such as the hosted runner's `RUNNER~1`
    /// reads as its long name there).
    fn shown(out: &Path) -> PathBuf {
        PathBuf::from(pathlib::resolve(out).expect("the backup directory resolves"))
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    /// The containers of an ordinary install, for a request that names none.
    fn named_as_installed() -> Fake {
        let url = "PSEUDOLIFE_MCP_DATABASE_URL=postgresql://u:x@pseudolife-pg:5432/bank";
        let daemon = json!([{
            "Image": "img",
            "State": {"Running": true},
            "Config": {"Env": [url, "PATH=/bin"], "User": "pseudolife"},
            "NetworkSettings": {"Networks": {"stack": {"IPAddress": "10.0.0.3"}}},
            "Mounts": [{"Destination": "/data", "Source": ""}],
        }]);
        let pg = json!([{
            "State": {"Running": true},
            "Config": {"Env": ["PATH=/bin"]},
            "NetworkSettings": {"Networks": {"stack": {"Aliases": ["pseudolife-pg"], "IPAddress": "10.0.0.2"}}},
        }]);
        Fake {
            docs: [
                (bank::DAEMON_CONTAINER.to_owned(), daemon.to_string()),
                (bank::PG_CONTAINER.to_owned(), pg.to_string()),
            ]
            .into_iter()
            .collect(),
            ..Fake::default()
        }
    }

    fn volume_fake() -> Fake {
        let pg = json!([{"State": {"Running": true}}]).to_string();
        Fake {
            docs: [
                (
                    "d".to_owned(),
                    json!([super::super::execute_tests::volume_daemon()]).to_string(),
                ),
                ("p".to_owned(), pg),
            ]
            .into_iter()
            .collect(),
            ..Fake::default()
        }
    }

    #[test]
    fn an_unusable_state_volume_is_repaired_only_after_its_verified_pair() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        let mut docker = volume_fake();
        docker.unusable = vec![("0", "/data/old")];
        let mut host = ready_host();
        let code = backup(&mut docker, &mut host, &request(&out), &dir.0);
        assert_eq!(code, 0, "{:?}", host.errors);
        let labels: Vec<String> = docker.calls.iter().map(|c| label(c)).collect();
        let at = |wanted: &str| {
            labels
                .iter()
                .position(|l| l == wanted)
                .unwrap_or(usize::MAX)
        };
        assert!(at("probe") < at("safety-dump"), "{labels:?}");
        assert!(
            at("create safety-helper") < at("repair /data"),
            "{labels:?}"
        );
        assert_eq!(labels[at("repair /data") + 1], "probe", "{labels:?}");
        // Named by the run's stamp, a unique token and the part.
        let logs: Vec<PathBuf> = fs::read_dir(dir.0.join("ownership-repair"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(logs.len(), 1, "{logs:?}");
        let log = logs[0].clone();
        let name = log.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with(&format!("ownership-repair-{STAMP}-")) && name.ends_with("-state.log"),
            "{name}"
        );
        assert!(
            fs::read_to_string(&log)
                .unwrap()
                .ends_with("0:0\t/data/old\n")
        );
        assert!(
            host.info
                .iter()
                .any(|l| l.contains(&log.display().to_string())),
            "{:?}",
            host.info
        );
    }

    #[test]
    fn an_interrupted_state_repair_rotates_nothing() {
        // Where the repair falls in the calls, from one uninterrupted run.
        let at = {
            let dir = Dir::new();
            let mut docker = volume_fake();
            docker.unusable = vec![("0", "/data/old")];
            backup(
                &mut docker,
                &mut ready_host(),
                &request(&dir.0.join("b")),
                &dir.0,
            );
            docker
                .calls
                .iter()
                .position(|c| label(c) == "repair /data")
                .unwrap()
        };
        let dir = Dir::new();
        let out = dir.0.join("backups");
        fs::create_dir_all(&out).unwrap();
        for day in 1..=4 {
            own_pair(&out, day, 30);
        }
        let before = names(&out).len();
        let mut docker = volume_fake();
        docker.unusable = vec![("0", "/data/old")];
        docker.interrupt_at = Some(at);
        docker.interruptible = true;
        let mut host = ready_host();
        let code = backup(&mut docker, &mut host, &request(&out), &dir.0);
        assert_eq!(code, 130, "{:?}", host.errors);
        assert!(
            !host.info.iter().any(|l| l.starts_with("rotated out:")),
            "{:?}",
            host.info
        );
        // It names the undo list it wrote before the change, and the step left.
        let errors = host.errors.join("\n");
        let logs: Vec<_> = fs::read_dir(dir.0.join("ownership-repair"))
            .unwrap()
            .collect();
        assert_eq!(logs.len(), 1);
        let log = logs[0].as_ref().unwrap().path();
        assert!(errors.contains(&log.display().to_string()), "{errors}");
        assert!(
            errors.contains("Run the backup again to finish the repair"),
            "{errors}"
        );
        assert_eq!(
            names(&out).len(),
            before + 2,
            "the old pairs stay, the new pair too"
        );
    }

    #[test]
    fn a_healthy_backup_runs_one_probe_and_no_repair_helper() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        let mut docker = volume_fake();
        let mut host = ready_host();
        assert_eq!(
            backup(&mut docker, &mut host, &request(&out), &dir.0),
            0,
            "{:?}",
            host.errors
        );
        let labels: Vec<String> = docker.calls.iter().map(|c| label(c)).collect();
        assert_eq!(
            labels.iter().filter(|l| *l == "probe").count(),
            1,
            "{labels:?}"
        );
        assert!(
            !docker
                .calls
                .iter()
                .any(|c| c.iter().any(|a| a == "--cap-add"))
        );
        assert!(!dir.0.join("ownership-repair").exists());
    }

    #[test]
    fn a_state_the_repair_cannot_fix_fails_after_naming_the_complete_backup() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        let mut docker = volume_fake();
        docker.unusable = vec![("999", "/data/theirs")];
        // A scheduled backup on such a host must still rotate.
        fs::create_dir_all(&out).unwrap();
        for day in 1..=4 {
            own_pair(&out, day, 30);
        }
        let mut host = ready_host();
        let code = backup(&mut docker, &mut host, &request(&out), &dir.0);
        assert_ne!(code, 0);
        assert!(
            host.info.iter().any(|l| l.starts_with("rotated out:")),
            "{:?}",
            host.info
        );
        let errors = host.errors.join("\n");
        assert!(
            errors.contains("the backup above is complete, but"),
            "{errors}"
        );
        assert!(
            errors.contains("/data/theirs") && errors.contains("Give it to 10001:10001"),
            "{errors}"
        );
        assert!(
            names(&out).contains(&format!("pseudolife_state-{STAMP}.tgz")),
            "the pair stays"
        );
    }

    #[test]
    fn a_backup_writes_a_verified_pair_and_never_stops_the_daemon() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        let mut docker = fake("");
        let mut host = ready_host();
        let code = backup(&mut docker, &mut host, &request(&out), &dir.0);
        assert_eq!(code, 0, "{:?}", host.errors);
        let dump = shown(&out).join(format!("pseudolife_memory-{STAMP}.sql.gz"));
        let state = shown(&out).join(format!("pseudolife_state-{STAMP}.tgz"));
        assert_eq!(
            names(&out),
            [
                format!("pseudolife_backup-{STAMP}.json"),
                format!("pseudolife_memory-{STAMP}.sql.gz"),
                format!("pseudolife_state-{STAMP}.tgz")
            ]
        );
        assert_eq!(
            host.info[..2],
            [
                format!("bank dump:     {}", dump.display()),
                format!("state archive: {}", state.display()),
            ]
        );
        let labels: Vec<String> = docker.calls.iter().map(|c| label(c)).collect();
        assert!(
            !labels
                .iter()
                .any(|l| l.starts_with("stop") || l == "start d"),
            "{labels:?}"
        );
        // Only a read-only helper over the daemon's volumes, never logged.
        let create = docker
            .calls
            .iter()
            .find(|c| c[0] == "create" && c.iter().any(|a| a == "--volumes-from"))
            .unwrap();
        assert!(create.iter().any(|a| a == "d:ro"), "{create:?}");
        assert!(
            create
                .windows(2)
                .any(|w| w[0] == "--log-driver" && w[1] == "none"),
            "{create:?}"
        );
    }

    #[test]
    fn a_failed_or_interrupted_backup_leaves_no_file_under_a_backup_name() {
        for (step, interrupt, code) in [
            ("safety-dump", false, 1),
            ("start-a helper1", false, 1),
            ("safety-dump", true, 130),
        ] {
            let dir = Dir::new();
            let out = dir.0.join("backups");
            let mut docker = fake("");
            if interrupt {
                // inspect, inspect, the exists probe, Docker storage's df,
                // then the dump.
                docker.interrupt_at = Some(4);
            } else {
                docker.fail_on = Some(step);
            }
            let mut host = ready_host();
            assert_eq!(
                backup(&mut docker, &mut host, &request(&out), &dir.0),
                code,
                "{step} {:?}",
                host.errors
            );
            assert!(names(&out).is_empty(), "{step}: {:?}", names(&out));
            let text = host.errors.join("\n");
            assert!(text.starts_with("backup failed: "), "{text}");
            assert!(text.contains("No backup was written"), "{text}");
            // Backup's own words, never restore's safety backup's.
            assert!(!text.contains("safety"), "{text}");
            if step == "start-a helper1" && !interrupt {
                // tar's own words, and no retry for an error that is not a
                // changed file.
                assert!(
                    text.starts_with("backup failed: the archive of the state volume failed: tar or Docker exited 1 and it said: boom;"),
                    "{text}"
                );
            }
        }
    }

    /// Gone while somebody puts a new one in its place, or for good: the job
    /// looks again at the next hour, and the reason says what to do.
    #[test]
    fn a_missing_container_does_not_make_the_job_pause() {
        struct Without(Fake, &'static str);
        impl Docker for Without {
            fn run_io(
                &mut self,
                args: &[String],
                time: Duration,
                input: docker::Input<'_>,
                output: docker::Output<'_>,
            ) -> docker::Ran {
                if args == ["inspect", self.1] {
                    return docker::Ran {
                        code: 1,
                        stderr: format!("Error: No such object: {}", self.1).into_bytes(),
                        ..docker::Ran::default()
                    };
                }
                self.0.run_io(args, time, input, output)
            }
        }
        let dir = Dir::new();
        let out = dir.0.join("backups");
        let run = |docker: &mut Without| {
            let mut host = Reporting {
                inner: ready_host(),
                on_stderr: false,
                report: Report::default(),
            };
            assert_eq!(backup(docker, &mut host, &request(&out), &dir.0), 2);
            host.report
        };
        for gone in ["p", "d"] {
            let report = run(&mut Without(fake(""), gone));
            let reason = report.reason.unwrap();
            assert!(report.soon && !report.complete, "{reason}");
            assert!(
                reason.starts_with(&format!("the container {gone} does not exist; recreate it")),
                "{reason}"
            );
        }
        let no_database = Fake {
            absent_db: true,
            ..fake("")
        };
        assert!(!run(&mut Without(no_database, "")).soon);
        assert!(!out.exists());
    }

    #[test]
    fn refusals_name_the_cause_and_write_nothing() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        // An absent database.
        let mut docker = Fake {
            absent_db: true,
            ..fake("")
        };
        let mut host = ready_host();
        assert_eq!(backup(&mut docker, &mut host, &request(&out), &dir.0), 2);
        assert!(
            host.errors[0].contains("the database db does not exist in p; name the bank"),
            "{:?}",
            host.errors
        );
        // Too little space where the backup goes.
        let mut docker = fake("");
        let mut host = FakeHost {
            no_space: true,
            ..ready_host()
        };
        assert_eq!(backup(&mut docker, &mut host, &request(&out), &dir.0), 2);
        assert!(
            host.errors[0].contains("less than 8 GiB is free on"),
            "{:?}",
            host.errors
        );
        assert!(
            host.errors[0].ends_with("No backup was written"),
            "{:?}",
            host.errors
        );
        // The backup directory inside the volume it archives.
        let mut docker = fake(&dir.0.to_string_lossy());
        let mut host = ready_host();
        assert_eq!(backup(&mut docker, &mut host, &request(&out), &dir.0), 2);
        assert!(
            host.errors[0].contains("is inside the daemon's /data volume"),
            "{:?}",
            host.errors
        );
        // --out naming a file.
        let file = dir.0.join("a-file");
        fs::write(&file, b"x").unwrap();
        let mut docker = fake("");
        let mut host = ready_host();
        assert_eq!(backup(&mut docker, &mut host, &request(&file), &dir.0), 2);
        assert!(
            host.errors[0].contains("which is not a directory"),
            "{:?}",
            host.errors
        );
        assert!(!out.exists());
    }

    #[test]
    fn a_ctrl_c_after_the_archive_was_read_publishes_nothing() {
        let dir = Dir::new();
        // Where the archive helper's start falls in a clean run.
        let mut clean = fake("");
        let mut host = ready_host();
        assert_eq!(
            backup(
                &mut clean,
                &mut host,
                &request(&dir.0.join("first")),
                &dir.0
            ),
            0
        );
        let at = clean
            .calls
            .iter()
            .position(|c| label(c) == "start-a helper1")
            .unwrap();
        // The interrupt lands as that call ends: the read-back that follows
        // runs no Docker call, so only the check before publishing sees it.
        let out = dir.0.join("backups");
        let mut docker = Fake {
            interrupt_after: Some(at),
            ..fake("")
        };
        let mut host = ready_host();
        assert_eq!(backup(&mut docker, &mut host, &request(&out), &dir.0), 130);
        assert!(names(&out).is_empty(), "{:?}", names(&out));
        let text = host.errors.join(
            "
",
        );
        assert!(
            text.contains("the backup was interrupted. No backup was written"),
            "{text}"
        );
    }

    #[test]
    fn a_pair_whose_archive_cannot_be_renamed_leaves_no_dump() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        // A directory stands where the archive is renamed to.
        fs::create_dir_all(out.join(format!("pseudolife_state-{STAMP}.tgz"))).unwrap();
        let mut docker = fake("");
        let mut host = ready_host();
        assert_eq!(backup(&mut docker, &mut host, &request(&out), &dir.0), 1);
        assert!(
            !out.join(format!("pseudolife_memory-{STAMP}.sql.gz"))
                .exists(),
            "{:?}",
            names(&out)
        );
        assert_eq!(names(&out), [format!("pseudolife_state-{STAMP}.tgz")]);
        let text = host.errors.join(
            "
",
        );
        assert!(
            text.contains("the backup could not be written to disk in"),
            "{text}"
        );
        assert!(text.contains("No backup was written"), "{text}");
    }

    fn aged(path: &Path, days: u64) {
        fs::write(path, b"x").unwrap();
        let when = SystemTime::now() - Duration::from_secs(days * 86400);
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    /// `pseudolife_{memory,state}-2026110<day>-<hh>0000-0000000<day>`, aged.
    fn pair(d: &Path, day: u32, hour: u32, days_old: u64) -> [PathBuf; 2] {
        let stamp = format!("2026110{day}-{hour:02}0000-0000000{day}");
        let dump = d.join(format!("pseudolife_memory-{stamp}.sql.gz"));
        let state = d.join(format!("pseudolife_state-{stamp}.tgz"));
        aged(&dump, days_old);
        aged(&state, days_old);
        // A dump whose rows can be counted, as every real one's can.
        let old = fs::metadata(&dump).unwrap().modified().unwrap();
        fs::write(
            &dump,
            super::super::execute_tests::gz(b"SELECT 1;\n-- PostgreSQL database dump complete\n"),
        )
        .unwrap();
        let file = fs::File::options().write(true).open(&dump).unwrap();
        file.set_modified(old).unwrap();
        [dump, state]
    }

    /// The same, of the bank `request` names.
    fn own_pair(d: &Path, day: u32, days_old: u64) -> [PathBuf; 2] {
        let bank = retention::Bank {
            computer: retention::computer(d.parent().unwrap()).unwrap(),
            container: "p".into(),
            database: "db".into(),
            named: true,
        };
        let stamp = format!("2026110{day}-000000-0000000{day}");
        let manifest = retention::manifest(&stamp, &bank, &Default::default(), SystemTime::now());
        retention::write_manifest(d, &stamp, &manifest).unwrap();
        pair(d, day, 0, days_old)
    }

    /// Rotate a folder whose pairs are all this bank's.
    fn rotate_all(
        d: &Path,
        keep_days: f64,
        thin: bool,
        keep: &HashSet<PathBuf>,
        protected: &HashSet<PathBuf>,
        now: SystemTime,
    ) -> Rotation {
        let own = names(d)
            .iter()
            .filter_map(|name| Some(rotation_name(name)?.1.to_owned()))
            .collect();
        rotate(d, keep_days, thin, keep, protected, &own, now)
    }

    fn sorted(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
        paths.sort();
        paths
    }

    /// Two years of a backup a day, whatever weekday the first one fell on.
    #[test]
    fn a_daily_backup_keeps_a_week_then_four_weekly_and_six_monthly_pairs() {
        for start in [0, 3, 6, 17] {
            let dir = Dir::new();
            let first =
                chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap() + chrono::Days::new(start);
            let none = HashSet::new();
            for day in 0..500_u64 {
                let date = first + chrono::Days::new(day);
                let at = date.and_hms_opt(3, 0, 0).unwrap().and_utc();
                let now = SystemTime::from(at);
                let stamp = format!("{}-030000-{day:08x}", date.format("%Y%m%d"));
                for name in [
                    format!("pseudolife_memory-{stamp}.sql.gz"),
                    format!("pseudolife_state-{stamp}.tgz"),
                ] {
                    fs::File::create(dir.0.join(name))
                        .unwrap()
                        .set_modified(now)
                        .unwrap();
                }
                rotate_all(&dir.0, 7.0, true, &none, &none, now);
                if day < 220 {
                    continue;
                }
                let mut ages: Vec<u64> = names(&dir.0)
                    .iter()
                    .filter_map(|name| rotation_name(name))
                    .filter(|(half, _)| *half == Half::Dump)
                    .map(|(_, stamp)| day - u64::from_str_radix(&stamp[16..], 16).unwrap())
                    .collect();
                ages.sort_unstable();
                let (daily, older) = ages.split_at(8);
                assert_eq!(daily, [0, 1, 2, 3, 4, 5, 6, 7], "{start} {day}");
                assert_eq!(older.len(), 4 + 6, "{start} {day}: {older:?}");
                assert!((8..=14).contains(&older[0]), "{start} {day}: {older:?}");
                let gaps: Vec<u64> = older.windows(2).map(|pair| pair[1] - pair[0]).collect();
                assert_eq!(gaps[..3], [7, 7, 7], "{start} {day}");
                assert!((7..=28).contains(&gaps[3]), "{start} {day}: {gaps:?}");
                assert_eq!(gaps[4..], [28; 5], "{start} {day}");
            }
        }
    }

    /// The job's run on this day after 1 December 2026: its new pair.
    fn daily_run(dir: &Dir, day: u64) -> [PathBuf; 2] {
        let none = HashSet::new();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap() + chrono::Days::new(day);
        let now = SystemTime::from(date.and_hms_opt(3, 0, 0).unwrap().and_utc());
        let stamp = format!("{}-030000-{day:08x}", date.format("%Y%m%d"));
        let made = [
            format!("pseudolife_memory-{stamp}.sql.gz"),
            format!("pseudolife_state-{stamp}.tgz"),
        ]
        .map(|name| dir.0.join(name));
        for path in &made {
            let file = fs::File::create(path).unwrap();
            file.set_modified(now).unwrap();
        }
        rotate_all(&dir.0, 7.0, true, &none, &none, now);
        made
    }

    /// The computer was off, then the bank was lost and began again empty.
    /// Whoever notices within a week still has the last backup before that.
    #[test]
    fn after_days_without_a_backup_the_last_one_stays_for_a_week_of_new_ones() {
        for (start, off) in (0..7).flat_map(|start| [0, 3, 5, 9, 30].map(|off| (start, off))) {
            let dir = Dir::new();
            let made: Vec<_> = (start..start + 40)
                .map(|day| daily_run(&dir, day))
                .collect();
            let last = made.last().unwrap();
            for new in 0..7 {
                daily_run(&dir, start + 40 + off + new);
                assert!(last.iter().all(|path| path.exists()), "{start} {off} {new}");
            }
        }
    }

    /// To a run three years ahead every backup is old.
    #[test]
    fn a_clock_far_ahead_for_one_run_leaves_the_last_seven_days() {
        for start in 0..7 {
            let dir = Dir::new();
            let made: Vec<_> = (start..start + 60)
                .map(|day| daily_run(&dir, day))
                .collect();
            daily_run(&dir, start + 60 + 1095);
            let mut week = made.iter().rev().take(7).flatten();
            assert!(week.all(|path| path.exists()), "{start}");
        }
    }

    #[test]
    fn rotation_removes_only_whole_old_pairs_and_keeps_the_newest_three() {
        let dir = Dir::new();
        let d = &dir.0;
        let pairs: Vec<[PathBuf; 2]> = (1..=6).map(|day| pair(d, day, 0, 30)).collect();
        // Never this command's to rotate: restore's safety pairs, the
        // updater's names (no nonce), partial files, other spellings.
        let others = [
            "pseudolife_safety_memory-20261101-000000-00000001.sql.gz",
            "pseudolife_memory-20261101-000000.sql.gz",
            "pseudolife_memory-20261101-000000-00000001.sql.gz.part",
            "pseudolife_memory-20261101-000000-0000000G.sql.gz",
            "pseudolife_lite_memory-20261101-000000.sql.gz",
        ];
        for name in others {
            aged(&d.join(name), 30);
        }
        // A native restore before the safety prefix wrote its pair under the
        // backup names, beside a note of the same stamp (day 3): kept. A
        // file that only looks like a note (day 2) protects nothing.
        fs::write(
            d.join("pseudolife_restore-20261103-000000-00000003.txt"),
            b"note",
        )
        .unwrap();
        fs::write(
            d.join("pseudolife_restore-20261102-000000-00000002.txt.bak"),
            b"x",
        )
        .unwrap();
        let keep: HashSet<PathBuf> = pairs[5].iter().cloned().collect();
        // A restore journal names the oldest pair's dump only: the pair is
        // kept whole.
        let protected: HashSet<PathBuf> = [pairs[0][0].clone()].into_iter().collect();
        let now = SystemTime::now();
        for keep_days in [f64::NAN, f64::INFINITY, 365.0] {
            let rotation = rotate_all(d, keep_days, false, &keep, &protected, now);
            assert!(rotation.removed.is_empty(), "{keep_days}: {rotation:?}");
        }
        let rotation = rotate_all(d, 7.0, false, &keep, &protected, now);
        // Newest three pairs kept (6, 5, 4); 1 is protected by the journal
        // and 3 by its restore note; only pair 2 goes, archive first.
        assert_eq!(
            rotation.removed,
            [pairs[1][1].clone(), pairs[1][0].clone()],
            "{rotation:?}"
        );
        assert!(rotation.failed.is_empty() && rotation.unpaired.is_empty());
        for name in others {
            assert!(d.join(name).exists(), "{name}");
        }
        for (index, [dump, state]) in pairs.iter().enumerate() {
            assert_eq!(dump.exists(), index != 1, "{}", dump.display());
            assert_eq!(state.exists(), index != 1, "{}", state.display());
        }
        // A negative keep has nothing further to remove.
        assert!(
            rotate_all(d, -1.0, false, &keep, &protected, now)
                .removed
                .is_empty()
        );
    }

    #[test]
    fn rotation_leaves_another_banks_pairs_alone_and_does_not_count_them() {
        let dir = Dir::new();
        let d = &dir.0;
        let none = HashSet::new();
        // Ours are the older ones: were the others counted, they would be the
        // newest three and the weekly pairs, and all of ours would go.
        let ours: Vec<_> = (1..=5u32)
            .map(|day| pair(d, day, 1, 60 - u64::from(day)))
            .collect();
        let theirs: Vec<_> = (6..=9u32)
            .map(|day| pair(d, day, 1, 60 - u64::from(day)))
            .collect();
        let own: HashSet<String> = ours
            .iter()
            .filter_map(|[dump, _]| rotation_name(dump.file_name()?.to_str()?))
            .map(|(_, stamp)| stamp.to_owned())
            .collect();
        assert_eq!(own.len(), 5);
        let rotation = rotate(d, 7.0, false, &none, &none, &own, SystemTime::now());
        assert_eq!(sorted(rotation.removed), sorted(ours[..2].concat()));
        assert!(theirs.iter().flatten().all(|path| path.exists()));
    }

    #[test]
    fn rotation_never_splits_a_pair_and_keeps_every_unpaired_half() {
        // The review's case: five backups and a 0.23.x restore's state-only
        // safety archive stamped between the second and third; then an
        // orphan dump (a run killed between its renames) and a pair whose
        // archive a user deleted.
        let dir = Dir::new();
        let d = &dir.0;
        let pairs: Vec<[PathBuf; 2]> = (1..=5).map(|day| pair(d, day, 0, 30)).collect();
        let lone_state = d.join("pseudolife_state-20261102-120000-0000000a.tgz");
        aged(&lone_state, 30);
        let lone_dump = d.join("pseudolife_memory-20261101-120000-0000000b.sql.gz");
        aged(&lone_dump, 30);
        let [bare_dump, gone_state] = pair(d, 4, 12, 30);
        fs::remove_file(&gone_state).unwrap();
        let rotation = rotate_all(
            d,
            7.0,
            false,
            &HashSet::new(),
            &HashSet::new(),
            SystemTime::now(),
        );
        // The newest three complete pairs (5, 4, 3) stay; 2 and 1 go whole.
        assert_eq!(
            sorted(rotation.removed.clone()),
            sorted(pairs[..2].iter().flatten().cloned().collect()),
            "{rotation:?}"
        );
        for [dump, state] in &pairs[2..] {
            assert!(dump.exists() && state.exists(), "{}", dump.display());
        }
        // No half is removed and every one is listed, newest first.
        assert_eq!(
            rotation.unpaired,
            [bare_dump.clone(), lone_state.clone(), lone_dump.clone()]
        );
        for path in [&bare_dump, &lone_state, &lone_dump] {
            assert!(path.exists(), "{}", path.display());
        }
        // Every remaining dump has its archive, except the listed halves.
        for name in names(d) {
            if let Some((Half::Dump, stamp)) = rotation_name(&name) {
                let state = d.join(format!("pseudolife_state-{stamp}.tgz"));
                assert!(
                    state.exists() || rotation.unpaired.contains(&d.join(&name)),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn rotation_waits_for_both_halves_to_age_and_keeps_this_runs_pair_whatever_its_name() {
        let dir = Dir::new();
        let d = &dir.0;
        let pairs: Vec<[PathBuf; 2]> = (1..=5).map(|day| pair(d, day, 0, 30)).collect();
        // Pair 2's archive was written recently: the pair waits whole.
        aged(&pairs[1][1], 0);
        // This run's pair carries the oldest stamp (a clock set back): still
        // kept, though outside the newest three by name.
        let keep: HashSet<PathBuf> = pairs[0].iter().cloned().collect();
        let rotation = rotate_all(d, 7.0, false, &keep, &HashSet::new(), SystemTime::now());
        assert!(rotation.removed.is_empty(), "{rotation:?}");
        aged(&pairs[1][1], 30);
        let rotation = rotate_all(d, 7.0, false, &keep, &HashSet::new(), SystemTime::now());
        assert_eq!(rotation.removed, [pairs[1][1].clone(), pairs[1][0].clone()]);
        assert!(pairs[0].iter().all(|path| path.exists()));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_with_a_backup_name_is_never_rotated() {
        let dir = Dir::new();
        let d = &dir.0;
        let target = d.join("elsewhere.sql.gz");
        aged(&target, 30);
        for day in 1..=4 {
            pair(d, day, 0, 30);
        }
        // The oldest stamp's dump is a symlink: no file of this command's,
        // so its archive is a half, and neither is removed.
        let link = d.join("pseudolife_memory-20261001-000000-00000001.sql.gz");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let state = d.join("pseudolife_state-20261001-000000-00000001.tgz");
        aged(&state, 30);
        let rotation = rotate_all(
            d,
            7.0,
            false,
            &HashSet::new(),
            &HashSet::new(),
            SystemTime::now(),
        );
        assert_eq!(
            rotation.removed,
            [
                d.join("pseudolife_state-20261101-000000-00000001.tgz"),
                d.join("pseudolife_memory-20261101-000000-00000001.sql.gz"),
            ]
        );
        assert_eq!(rotation.unpaired, std::slice::from_ref(&state));
        assert!(fs::symlink_metadata(&link).is_ok());
        assert!(target.exists() && state.exists());
    }

    #[test]
    fn journals_protect_their_files() {
        let dir = Dir::new();
        // A journal before `state_archive` was recorded: its backup file's
        // stamp names the state archive a finishing restore would read.
        fs::write(
            dir.0.join("restore-in-progress-0011223344556677.json"),
            json!({
                "safety_dump": "/x/a.sql.gz",
                "safety_state": "/x/a.tgz",
                "backup_file": "/x/pseudolife_memory-20261101-000000-0a1b2c3d.sql.gz",
            })
            .to_string(),
        )
        .unwrap();
        // One that records it.
        fs::write(
            dir.0.join("restore-in-progress-8899aabbccddeeff.json"),
            json!({"safety_state": "/y/b.tgz", "backup_file": "/y/b.sql.gz", "state_archive": "/y/state.tgz"})
                .to_string(),
        )
        .unwrap();
        let files = journal_files(&dir.0).unwrap();
        for path in [
            "/x/a.sql.gz",
            "/x/a.tgz",
            "/x/pseudolife_memory-20261101-000000-0a1b2c3d.sql.gz",
            "/x/pseudolife_state-20261101-000000-0a1b2c3d.tgz",
            "/y/b.sql.gz",
            "/y/state.tgz",
        ] {
            assert!(files.contains(Path::new(path)), "{path}: {files:?}");
        }
        // No data directory yet: no journal.
        assert_eq!(journal_files(&dir.0.join("absent")), Ok(HashSet::new()));
        // A data directory that cannot be listed (here a file): unknown.
        let file = dir.0.join("a-file");
        fs::write(&file, b"x").unwrap();
        let reason = journal_files(&file).unwrap_err();
        assert!(reason.contains("cannot be listed"), "{reason}");
        // An unreadable journal: its files are unknown, so nothing is known
        // to be safe to rotate.
        fs::write(
            dir.0.join("restore-in-progress-0000000000000000.json"),
            b"{not json",
        )
        .unwrap();
        let reason = journal_files(&dir.0).unwrap_err();
        assert!(
            reason.contains("restore-in-progress-0000000000000000.json is not valid JSON"),
            "{reason}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_data_directory_that_cannot_be_listed_protects_nothing_known() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let data = dir.0.join("data");
        fs::create_dir(&data).unwrap();
        // Enterable, not listable.
        fs::set_permissions(&data, fs::Permissions::from_mode(0o300)).unwrap();
        let listable = fs::read_dir(&data).is_ok();
        let result = journal_files(&data);
        fs::set_permissions(&data, fs::Permissions::from_mode(0o700)).unwrap();
        if listable {
            eprintln!("running as root: a 0300 directory stays listable");
            return;
        }
        assert!(result.unwrap_err().contains("cannot be listed"));
    }

    #[test]
    fn rotation_names_match_exactly() {
        assert_eq!(
            rotation_name("pseudolife_memory-20261114-010203-0a1b2c3d.sql.gz"),
            Some((Half::Dump, "20261114-010203-0a1b2c3d"))
        );
        assert_eq!(
            rotation_name("pseudolife_state-20261114-010203-0a1b2c3d.tgz"),
            Some((Half::State, "20261114-010203-0a1b2c3d"))
        );
        for name in [
            "pseudolife_memory-20261114-010203-0A1B2C3D.sql.gz",
            "pseudolife_memory-20261114-010203.sql.gz",
            "pseudolife_memory-20261114-010203-0a1b2c3d.sql.gz.part",
            "pseudolife_safety_memory-20261114-010203-0a1b2c3d.sql.gz",
            "pseudolife_state-20261114-010203-0a1b2c3d.tar.gz",
            "xpseudolife_memory-20261114-010203-0a1b2c3d.sql.gz",
        ] {
            assert_eq!(rotation_name(name), None, "{name}");
        }
    }

    /// Five complete pairs a month old in `out`.
    fn old_backups(out: &Path) -> Vec<PathBuf> {
        fs::create_dir_all(out).unwrap();
        (1..=5).flat_map(|day| own_pair(out, day, 30)).collect()
    }

    #[test]
    fn a_failed_backup_never_rotates_old_backups() {
        for step in ["refused", "safety-dump", "start-a helper1"] {
            let dir = Dir::new();
            let out = dir.0.join("backups");
            let old = old_backups(&out);
            let mut docker = if step == "refused" {
                Fake {
                    absent_db: true,
                    ..fake("")
                }
            } else {
                Fake {
                    fail_on: Some(step),
                    ..fake("")
                }
            };
            let mut host = ready_host();
            assert_ne!(backup(&mut docker, &mut host, &request(&out), &dir.0), 0);
            assert!(
                old.iter().all(|path| path.exists()),
                "{step}: {:?}",
                names(&out)
            );
            assert!(
                !host.info.iter().any(|l| l.starts_with("rotated out")),
                "{step}"
            );
        }
    }

    /// What the job and a user without options ask for.
    fn plain_request(out: &Path) -> Request {
        Request {
            out: Some(out.to_path_buf()),
            keep_days: 7.0,
            thin: true,
            ..Request::default()
        }
    }

    /// A pair of the bank of an ordinary install, in its default folder.
    fn installed_pair(dir: &Dir, day: u32, days_old: u64) -> [PathBuf; 2] {
        let out = dir.0.join(FOLDER);
        fs::create_dir_all(&out).unwrap();
        let bank = retention::Bank {
            computer: retention::computer(&dir.0).unwrap(),
            container: bank::PG_CONTAINER.into(),
            database: "bank".into(),
            named: false,
        };
        let made = pair(&out, day, 0, days_old);
        let stamp = format!("2026110{day}-000000-0000000{day}");
        let at = SystemTime::now() - Duration::from_secs(days_old * 86_400);
        let of = retention::manifest(&stamp, &bank, &Default::default(), at);
        retention::write_manifest(&out, &stamp, &of).unwrap();
        made
    }

    /// The backups of an earlier release, which a user may have kept on
    /// purpose, and one of another computer that was killed before it said
    /// whose it is.
    #[test]
    fn a_backup_that_does_not_say_whose_it_is_is_never_removed() {
        for thin in [true, false] {
            let dir = Dir::new();
            let out = dir.0.join(FOLDER);
            fs::create_dir_all(&out).unwrap();
            let unnamed: Vec<PathBuf> = (1..=9).flat_map(|day| pair(&out, day, 7, 400)).collect();
            let own: Vec<PathBuf> = (1..=9)
                .flat_map(|day| installed_pair(&dir, day, 60))
                .collect();
            let mut host = ready_host();
            let asked = Request {
                out: None,
                thin,
                ..plain_request(&out)
            };
            let code = backup(&mut named_as_installed(), &mut host, &asked, &dir.0);
            assert_eq!(code, 0, "{:?}", host.errors);
            assert!(unnamed.iter().all(|path| path.exists()), "{thin}");
            assert!(own.iter().any(|path| !path.exists()), "{thin}");
            assert!(
                host.info
                    .iter()
                    .any(|line| line.contains("which bank they are of: 9. They stay")),
                "{:?}",
                host.info
            );
        }
    }

    #[test]
    fn a_ctrl_c_while_the_daemon_is_told_removes_no_earlier_backup() {
        let run = |interrupt_after| {
            let dir = Dir::new();
            let out = dir.0.join("backups");
            fs::create_dir_all(&out).unwrap();
            let old: Vec<PathBuf> = (1..=9)
                .flat_map(|day| installed_pair(&dir, day, 30))
                .collect();
            let mut docker = Fake {
                interrupt_after,
                ..named_as_installed()
            };
            let mut host = ready_host();
            let code = backup(&mut docker, &mut host, &plain_request(&out), &dir.0);
            let last = |call: &Vec<String>| call.last().is_some_and(|a| a == "last-backup.json");
            let told = docker.calls.iter().position(last);
            let left = old.iter().filter(|path| path.exists()).count();
            (code, left, told, host.errors.join("\n"))
        };
        // The newest seven beside the new one, and the first of its week.
        let (code, left, told, _) = run(None);
        assert_eq!((code, left), (0, 16));
        assert!(told.is_some());
        let (code, left, _, said) = run(told);
        assert_eq!((code, left), (130, 18));
        assert!(
            said.contains("the backup above is complete, but the run was interrupted"),
            "{said}"
        );
    }

    #[test]
    fn a_full_disk_says_what_the_backups_there_take_and_removes_none() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        let mut host = FakeHost {
            disk: Some((bank::MIN_FREE, out.clone())),
            ..ready_host()
        };
        let old = old_backups(&out);
        fs::write(&old[0], vec![0; 1024 * 1024]).unwrap();
        assert_eq!(backup(&mut fake(""), &mut host, &request(&out), &dir.0), 2);
        let said = host.errors.join("\n");
        assert!(
            said.contains("The backups there take 0.1 GiB; if you do not need the oldest ones, delete them. No backup was written"),
            "{said}"
        );
        assert!(old.iter().all(|path| path.exists()));

        // Without any there, and where nobody can tell the free space, there
        // is nothing to add.
        fs::remove_dir_all(&out).unwrap();
        for no_space in [false, true] {
            let mut host = FakeHost {
                disk: Some((1, out.clone())),
                no_space,
                ..ready_host()
            };
            if no_space {
                old_backups(&out);
            }
            assert_eq!(backup(&mut fake(""), &mut host, &request(&out), &dir.0), 2);
            assert!(!host.errors[0].contains("The backups there"), "{no_space}");
        }
    }

    #[test]
    fn a_backup_asks_for_the_room_of_the_bank_as_it_is_now() {
        // `du` in KiB, the free space, and whether that is enough.
        let gib = bank::BACKUP_FREE / 2;
        for (packs, free, code) in [
            (Some(4 * 1024 * 1024), 7 * gib, 2),
            (Some(4 * 1024 * 1024), 9 * gib, 0),
            (Some(100), 3 * gib, 0),
            // Nobody can say: the floor of a restore.
            (None, 7 * gib, 2),
            (None, 9 * gib, 0),
        ] {
            let dir = Dir::new();
            let out = dir.0.join("backups");
            // Small ones from before the bank grew say nothing.
            old_backups(&out);
            let mut docker = Fake {
                state_kib: packs,
                ..fake("")
            };
            let mut host = FakeHost {
                disk: Some((free, out.clone())),
                ..ready_host()
            };
            let ended = backup(&mut docker, &mut host, &request(&out), &dir.0);
            assert_eq!(ended, code, "{packs:?} {free}: {:?}", host.errors);
        }
    }

    #[test]
    fn a_big_database_asks_for_its_room_also_while_the_daemon_is_stopped() {
        let gib = bank::BACKUP_FREE / 2;
        assert_eq!(room(Some(20 * gib), Some(4 * gib)), 38 * gib);
        assert_eq!(room(Some(20 * gib), None), 38 * gib);
        assert_eq!(room(None, Some(20 * gib)), 38 * gib);
        assert_eq!(room(None, None), bank::MIN_FREE);
        assert_eq!(room(Some(u128::MAX), None), u128::MAX);
    }

    #[test]
    fn the_daemon_hears_only_of_its_own_banks_backup() {
        let told = |request: &Request, dir: &Dir| {
            let mut docker = named_as_installed();
            let mut host = ready_host();
            assert_eq!(
                backup(&mut docker, &mut host, request, &dir.0),
                0,
                "{:?}",
                host.errors
            );
            // In a file of its own account's: one of root's would stop the
            // next installer run.
            docker.calls.iter().any(|call| {
                call.join(" ")
                    .starts_with("exec -i -u 10001:10001 pseudolife-mcp-daemon ")
                    && call.last().is_some_and(|name| name == "last-backup.json")
            })
        };
        let dir = Dir::new();
        let mut asked = plain_request(&dir.0.join("backups"));
        assert!(told(&asked, &dir));
        asked.db = Some("other".into());
        assert!(!told(&asked, &dir));
    }

    #[test]
    fn a_backup_by_hand_does_not_hide_the_scripts_one_from_update() {
        let dir = Dir::new();
        let asked = plain_request(&dir.0.join("backups"));
        let mut docker = named_as_installed();
        docker.last_backup = Some(r#"{"created_at": "2026-12-30T16:17:00Z"}"#.into());
        // The second run finds the first one's record.
        for run in 0..2 {
            let mut host = FakeHost {
                run,
                ..ready_host()
            };
            assert_eq!(backup(&mut docker, &mut host, &asked, &dir.0), 0);
            let told: serde_json::Value =
                serde_json::from_str(docker.last_backup.as_ref().unwrap()).unwrap();
            assert_eq!(told["container"], bank::PG_CONTAINER, "{told}");
            assert_eq!(by_script(&told), Some("2026-12-30T16:17:00Z"), "{told}");
        }
    }

    #[test]
    fn the_job_goes_by_the_newest_whole_pair_of_its_own_bank() {
        let dir = Dir::new();
        assert_eq!(last_good_in(&dir.0), None);
        let out = dir.0.join("backups");
        fs::create_dir(&out).unwrap();
        // A bank named by hand, and half a pair, are no backup of this one.
        own_pair(&out, 9, 0);
        let [_, state] = pair(&out, 8, 0, 1);
        fs::remove_file(state).unwrap();
        assert_eq!(last_good_in(&dir.0), None);
        let mut host = ready_host();
        let asked = Request {
            out: None,
            ..plain_request(&out)
        };
        assert_eq!(
            backup(&mut named_as_installed(), &mut host, &asked, &dir.0),
            0,
            "{:?}",
            host.errors
        );
        let age = last_good_in(&dir.0).unwrap().elapsed().unwrap();
        assert!(age < Duration::from_secs(60), "{age:?}");
        // One from a clock that was ahead would hide it, and the job would
        // back up every hour.
        for ahead in installed_pair(&dir, 7, 0) {
            fs::File::options()
                .write(true)
                .open(ahead)
                .unwrap()
                .set_modified(SystemTime::now() + Duration::from_secs(86_400))
                .unwrap();
        }
        assert!(last_good_in(&dir.0).unwrap() <= SystemTime::now());
    }

    #[test]
    fn a_backup_from_before_the_job_holds_only_the_first_one_up() {
        let dir = Dir::new();
        let out = dir.0.join(FOLDER);
        fs::create_dir(&out).unwrap();
        // By this morning's update, which left it without a word whose it is.
        pair(&out, 9, 0, 0);
        assert!(last_good_in(&dir.0).is_some());
        // Later such a pair is another computer's, or one of a killed run.
        installed_pair(&dir, 1, 3);
        let age = last_good_in(&dir.0).unwrap().elapsed().unwrap();
        assert!(age > Duration::from_secs(2 * 86_400), "{age:?}");
    }

    #[test]
    fn after_a_restore_the_daemon_hears_of_the_newest_backup_again() {
        let dir = Dir::new();
        assert!(newest_manifest(&dir.0).is_none());
        installed_pair(&dir, 1, 9);
        installed_pair(&dir, 2, 1);
        pair(&dir.0.join(FOLDER), 3, 7, 0);
        let newest = newest_manifest(&dir.0).unwrap();
        assert!(newest["dump"].as_str().unwrap().contains("20261102"));
        let knows = |last: Option<&str>| {
            let mut docker = named_as_installed();
            docker.last_backup = last.map(str::to_owned);
            let mut bank = Bank {
                docker: &mut docker,
                pg: bank::PG_CONTAINER.into(),
                daemon: bank::DAEMON_CONTAINER.into(),
            };
            retell_through(&mut bank, &dir.0, newest.clone());
            serde_json::from_str::<serde_json::Value>(&docker.last_backup.unwrap()).unwrap()
        };
        // Nothing, or the record that came back with the restored `/data`.
        let old = r#"{"created_at": "2026-01-01T00:00:00Z", "container": "x"}"#;
        for last in [None, Some(old)] {
            assert_eq!(knows(last)["created_at"], newest["created_at"], "{last:?}");
        }
        // A later one, by the checkout's script, stays.
        let later = r#"{"created_at": "2999-01-01T00:00:00Z"}"#;
        assert_eq!(knows(Some(later))["created_at"], "2999-01-01T00:00:00Z");
    }

    #[test]
    fn a_mark_nobody_can_read_brings_no_backup_every_hour() {
        let dir = Dir::new();
        fs::create_dir(dir.0.join("backup-computer.json")).unwrap();
        let mut host = ready_host();
        let asked = Request {
            out: None,
            ..plain_request(&dir.0)
        };
        assert_eq!(
            backup(&mut named_as_installed(), &mut host, &asked, &dir.0),
            0
        );
        assert!(
            host.errors.join("\n").contains("this computer's mark"),
            "{:?}",
            host.errors
        );
        assert!(last_good_in(&dir.0).is_some());
    }

    #[test]
    fn two_computers_that_share_a_folder_never_touch_each_others_backups() {
        let shared = Dir::new();
        let day = |stamp: &str| stamp[..8].to_owned();
        let left = |dir: &Dir| -> HashSet<String> {
            names(&dir.0)
                .iter()
                .filter_map(|name| Some(day(rotation_name(name)?.1)))
                .collect()
        };
        // Both have the containers of an ordinary install. The first one is
        // off for a year; the other goes on.
        let (first, second) = (Dir::new(), Dir::new());
        for (dir, days) in [(&first, 1..=4_u32), (&second, 5..=9)] {
            let bank = retention::Bank {
                computer: retention::computer(&dir.0).unwrap(),
                container: bank::PG_CONTAINER.into(),
                database: "bank".into(),
                named: false,
            };
            for day in days {
                pair(&shared.0, day, 0, 400);
                let stamp = format!("2026110{day}-000000-0000000{day}");
                let of = retention::manifest(&stamp, &bank, &Default::default(), SystemTime::now());
                retention::write_manifest(&shared.0, &stamp, &of).unwrap();
            }
        }
        // And one of an older release that names nobody.
        pair(&shared.0, 1, 7, 400);
        let mut host = ready_host();
        let asked = Request {
            thin: false,
            ..plain_request(&shared.0)
        };
        assert_eq!(
            backup(&mut named_as_installed(), &mut host, &asked, &second.0),
            0
        );
        let mut there: Vec<String> = left(&shared).into_iter().collect();
        there.sort();
        // Of its own five the newest two and the new one.
        let days = ["01", "02", "03", "04", "08", "09"].map(|day| format!("202611{day}"));
        assert_eq!(there[..6], days, "{there:?}");
        assert_eq!(there.len(), 7, "{there:?}");
        assert!(
            shared
                .0
                .join("pseudolife_memory-20261101-070000-00000001.sql.gz")
                .exists()
        );
        assert!(
            host.info
                .iter()
                .any(|line| line.contains("which bank they are of: 1. They stay")),
            "{:?}",
            host.info
        );
    }

    #[test]
    fn a_request_names_a_bank_with_any_of_its_options() {
        assert!(request(Path::new("x")).names_a_bank());
        let mut plain = Request {
            out: Some("x".into()),
            ..Request::default()
        };
        assert!(!plain.names_a_bank());
        plain.db = Some("other".into());
        assert!(plain.names_a_bank());
    }

    #[test]
    fn a_backup_rotates_around_what_a_restore_journal_names() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        let old = old_backups(&out);
        // A journal in the data directory names day 1's dump.
        fs::write(
            dir.0.join("restore-in-progress-0011223344556677.json"),
            json!({"backup_file": old[0].to_string_lossy()}).to_string(),
        )
        .unwrap();
        let mut docker = fake("");
        let mut host = ready_host();
        assert_eq!(
            backup(&mut docker, &mut host, &request(&out), &dir.0),
            0,
            "{:?}",
            host.errors
        );
        // Kept: this run's pair, days 5 and 4, and day 1 (the journal's,
        // with the archive named like it). Days 3 and 2 go.
        let rotated: Vec<&String> = host
            .info
            .iter()
            .filter(|l| l.starts_with("rotated out:   "))
            .collect();
        assert_eq!(rotated.len(), 4, "{:?}", host.info);
        for (index, path) in old.iter().enumerate() {
            assert_eq!(
                path.exists(),
                !(2..6).contains(&index),
                "{}",
                path.display()
            );
        }
    }

    #[test]
    fn a_journal_that_cannot_be_read_skips_rotation_and_the_backup_succeeds() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        let old = old_backups(&out);
        fs::write(
            dir.0.join("restore-in-progress-0000000000000000.json"),
            b"{not json",
        )
        .unwrap();
        let mut docker = fake("");
        let mut host = ready_host();
        assert_eq!(backup(&mut docker, &mut host, &request(&out), &dir.0), 0);
        assert!(old.iter().all(|path| path.exists()));
        assert!(out.join(format!("pseudolife_state-{STAMP}.tgz")).exists());
        let text = host.errors.join("\n");
        assert!(
            text.starts_with("warning: rotation was skipped: the restore journal ")
                && text.contains("is not valid JSON")
                && text.ends_with("nothing was rotated (the new backup is complete)"),
            "{text}"
        );
        // A data directory that cannot be listed (here a file) alike.
        let file = dir.0.join("a-file");
        fs::write(&file, b"x").unwrap();
        let mut docker = fake("");
        let mut host = FakeHost {
            run: 1,
            ..ready_host()
        };
        assert_eq!(backup(&mut docker, &mut host, &request(&out), &file), 0);
        assert!(old.iter().all(|path| path.exists()));
        assert!(
            host.errors.join("\n").contains("the data directory")
                && host.errors.join("\n").contains("cannot be listed"),
            "{:?}",
            host.errors
        );
    }

    #[test]
    fn a_changed_file_is_retried_and_the_kept_attempt_is_reported() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        let mut docker = Fake {
            archive_failures: vec!["tar: ./graph_snapshots/g.json: file changed as we read it"],
            ..fake("")
        };
        let mut host = ready_host();
        assert_eq!(
            backup(&mut docker, &mut host, &request(&out), &dir.0),
            0,
            "{:?}",
            host.errors
        );
        assert_eq!(
            names(&out),
            [
                format!("pseudolife_backup-{STAMP}.json"),
                format!("pseudolife_memory-{STAMP}.sql.gz"),
                format!("pseudolife_state-{STAMP}.tgz")
            ]
        );
        // One dump, two archive helpers: the verified dump is kept.
        let labels: Vec<String> = docker.calls.iter().map(|c| label(c)).collect();
        assert_eq!(
            labels.iter().filter(|l| *l == "safety-dump").count(),
            1,
            "{labels:?}"
        );
        assert_eq!(
            labels
                .iter()
                .filter(|l| *l == "create safety-helper")
                .count(),
            2,
            "{labels:?}"
        );
        assert!(
            host.info.contains(&"state archive taken on attempt 2: tar reported a file in /data changing while it read the earlier attempts (it said: tar: ./graph_snapshots/g.json: file changed as we read it)".to_owned()),
            "{:?}",
            host.info
        );
    }

    #[test]
    fn a_file_that_keeps_changing_fails_with_tars_text_after_three_attempts() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        let changed = "tar: ./graph_snapshots/g.json: file changed as we read it";
        let mut docker = Fake {
            archive_failures: vec![changed, "tar: ./x: file removed before we read it", changed],
            ..fake("")
        };
        let mut host = ready_host();
        assert_eq!(backup(&mut docker, &mut host, &request(&out), &dir.0), 1);
        assert!(names(&out).is_empty(), "{:?}", names(&out));
        let text = host.errors.join("\n");
        assert!(
            text.starts_with(&format!("backup failed: the archive of the state volume failed on attempt 3 of 3: tar or Docker exited 1 and it said: {changed};")),
            "{text}"
        );
        // The next step is the one a changing file needs.
        assert!(
            text.ends_with("; a file in /data kept changing while it was archived; retry when the daemon is quieter, or stop the daemon for the backup. No backup was written"),
            "{text}"
        );
        // Another tar error is not retried, and names the volume and space.
        let mut docker = Fake {
            archive_failures: vec!["tar: ./x: Cannot open: Permission denied"],
            ..fake("")
        };
        let mut host = ready_host();
        assert_eq!(backup(&mut docker, &mut host, &request(&out), &dir.0), 1);
        let text = host.errors.join("\n");
        assert!(
            text.starts_with("backup failed: the archive of the state volume failed: tar or Docker exited 1 and it said: tar: ./x: Cannot open: Permission denied; check the daemon's /data volume and the free space on"),
            "{text}"
        );
        let labels: Vec<String> = docker.calls.iter().map(|c| label(c)).collect();
        assert_eq!(
            labels
                .iter()
                .filter(|l| *l == "create safety-helper")
                .count(),
            1
        );
    }

    #[test]
    fn a_step_that_never_ran_names_its_true_cause() {
        for (step, fault, words) in [
            (
                "safety-dump",
                "/out/x.part cannot be created (Permission denied)",
                "the dump of the current database could not be taken: /out/x.part cannot be created (Permission denied); fix that, then retry. No backup was written",
            ),
            (
                "start-a helper1",
                "it did not finish within 360 minutes",
                "the archive of the state volume could not be taken: it did not finish within 360 minutes; fix that, then retry. No backup was written",
            ),
        ] {
            let dir = Dir::new();
            let out = dir.0.join("backups");
            let mut docker = Fake {
                fault_on: Some((step, fault)),
                ..fake("")
            };
            let mut host = ready_host();
            assert_eq!(backup(&mut docker, &mut host, &request(&out), &dir.0), 1);
            assert_eq!(host.errors, [format!("backup failed: {words}")], "{step}");
            assert!(names(&out).is_empty(), "{step}");
        }
    }

    #[test]
    fn leftover_partial_files_of_killed_runs_are_removed_and_near_misses_kept() {
        let dir = Dir::new();
        let out = dir.0.join("backups");
        fs::create_dir_all(&out).unwrap();
        let killed = [
            out.join("pseudolife_memory-20261101-000000-00000001.sql.gz.part"),
            out.join("pseudolife_state-20261101-000000-00000001.tgz.part"),
        ];
        for path in &killed {
            aged(path, 1);
        }
        let kept = [
            "pseudolife_memory-20261101-000000-00000001.sql.gz.part.bak",
            "pseudolife_safety_memory-20261101-000000-00000001.sql.gz.part",
            "pseudolife_memory-20261101-000000.sql.gz.part",
            "pseudolife_state-20261101-000000-00000001.tar.gz.part",
            "pseudolife_state-20261101-000000-0000000G.tgz.part",
        ];
        for name in kept {
            aged(&out.join(name), 1);
        }
        // One still being written by a backup that takes no lock.
        let fresh = out.join("pseudolife_memory-20261102-000000-00000002.sql.gz.part");
        fs::write(&fresh, b"x").unwrap();
        let mut docker = fake("");
        let mut host = ready_host();
        assert_eq!(
            backup(&mut docker, &mut host, &request(&out), &dir.0),
            0,
            "{:?}",
            host.errors
        );
        for path in &killed {
            assert!(!path.exists(), "{}", path.display());
            assert!(
                host.info.contains(&format!(
                    "removed partial file an interrupted backup left: {}",
                    shown(&out).join(path.file_name().unwrap()).display()
                )),
                "{:?}",
                host.info
            );
        }
        for name in kept {
            assert!(out.join(name).exists(), "{name}");
        }
        assert!(fresh.exists());
    }

    #[test]
    fn a_published_file_that_cannot_be_removed_is_named_never_denied() {
        let dir = Dir::new();
        // A directory with content stands where a published file was: its
        // removal fails, as a file held open on Windows would.
        let held = dir
            .0
            .join("pseudolife_memory-20261114-000000-abcdef01.sql.gz");
        fs::create_dir_all(held.join("inside")).unwrap();
        let gone = dir.0.join("pseudolife_state-20261114-000000-abcdef01.tgz");
        fs::write(&gone, b"x").unwrap();
        let left = safety::unpublish(&[held.as_path(), gone.as_path()]);
        assert!(!gone.exists());
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].starts_with(&held.display().to_string()), "{left:?}");
        let message = ours(&safety::with_leftovers(
            "the backup could not be written to disk".into(),
            &left,
        ));
        assert!(message.contains(safety::LEFT_BEHIND), "{message}");
        assert!(
            message.ends_with("This run reports no backup, so delete it"),
            "{message}"
        );
        assert!(!message.contains(NOTHING), "{message}");
        // Nothing left: the ordinary ending.
        assert!(ours(&safety::with_leftovers("x".into(), &[])).ends_with(NOTHING));
        // The question to Docker is restore's, and so were its words.
        assert_eq!(
            ours(
                "switch to the Docker that holds the bank you are restoring, then retry. Nothing was restored"
            ),
            "switch to the Docker that holds the bank, then retry. No backup was written"
        );
    }

    #[test]
    fn docker_that_cannot_be_asked_is_unknown_and_an_empty_listing_is_no_bank() {
        use docker::Ran;
        let listing = |names: &str| Ran {
            code: 0,
            stdout: names.as_bytes().to_vec(),
            ..Ran::default()
        };
        assert_eq!(
            listed(&listing(&format!("other\n{}\n", bank::DAEMON_CONTAINER))),
            Configured::Yes
        );
        assert_eq!(
            listed(&listing(&format!("{}\r\n", bank::PG_CONTAINER))),
            Configured::Yes
        );
        // Near misses name no bank.
        assert_eq!(
            listed(&listing(&format!(
                "{}-old\nx{}\n",
                bank::DAEMON_CONTAINER,
                bank::PG_CONTAINER
            ))),
            Configured::No
        );
        assert_eq!(listed(&listing("")), Configured::No);
        let down = Ran {
            code: 1,
            stderr: b"Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?\n".to_vec(),
            ..Ran::default()
        };
        assert_eq!(
            listed(&down),
            Configured::Unknown(
                "docker ps -a exited 1: Cannot connect to the Docker daemon at ...; docker version shows the rest".into()
            )
        );
        let slow = Ran {
            code: 1,
            failed: true,
            fault: Some("it did not finish within 10 seconds".into()),
            ..Ran::default()
        };
        assert_eq!(
            listed(&slow),
            Configured::Unknown("docker ps -a failed: it did not finish within 10 seconds".into())
        );
    }
}
