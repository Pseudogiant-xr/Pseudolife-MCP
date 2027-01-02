//! An update that was cut short, and the next run that puts it right
//! (issue #2740).
//!
//! Compose replaces a container in steps: it creates the new one under
//! `<first 12 of the old id>_<name>`, stops and removes the old one, renames
//! the new one and starts it. A run killed between them (Ctrl-C twice, a
//! closed window, a power cut) leaves a stopped server, a container under a
//! temporary name, or a new server nobody checked. So a release update writes
//! a [`Note`] before it replaces the first container, and the next run
//! settles what it finds before it does anything else: the previous server
//! runs again and the update starts over, or the new one is checked, accepted
//! and the update finishes. When neither holds, the refusal prints the way
//! back, which the note carries.
//!
//! The settling never runs `docker compose`: it starts, stops, renames and
//! removes only containers the note identifies, and never their volumes. So
//! it cannot create a second server, and it leaves alone a container somebody
//! else put in place meanwhile (a rollback by hand, the installer). It asks
//! the server inside its own container, so the answer is that server's.
//!
//! One note per Docker engine (the file name carries a hash of the engine's
//! ID), because the containers live there: another Docker context, or another
//! computer that shares the data directory, never reads this one's.
use super::*;
use sha2::{Digest, Sha256};

const PREFIX: &str = "update-in-progress-";
pub(super) const FORMAT: u64 = 1;
/// The file name of a replacement's daemon overlay is this, the activation
/// and `.json`.
pub(super) const CANDIDATE: &str = "docker-compose.engine-candidate-";
/// The daemon's stop budget in seconds, as a string for `docker stop -t`.
const DAEMON_STOP_TIMEOUT: &str = "30";
/// The question of [`Update::ask_inside`] for an image without curl, the
/// retired Python server's: it reads [`python_question`] and prints what curl
/// does, the body and the status on a line of its own.
const PYTHON_ASKS: &str = r#"import http.client, json, sys
ask = json.load(sys.stdin)
server = http.client.HTTPConnection("127.0.0.1", 8765, timeout=10)
server.request("GET", ask["path"], headers=ask["headers"])
answer = server.getresponse()
sys.stdout.buffer.write(answer.read() + b"\n%d" % answer.status)
"#;

fn python_question(path: &str, token: Option<&str>) -> String {
    let mut headers = serde_json::Map::new();
    if let Some(token) = token {
        headers.insert("Authorization".into(), json!(format!("Bearer {token}")));
    }
    json!({"path": path, "headers": headers}).to_string()
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    /// PostgreSQL is being replaced; the daemon is still the previous one.
    Postgres,
    /// The daemon is being replaced, or waits for its health check.
    Daemon,
    /// The new daemon is accepted; this computer's apps are being updated.
    Clients,
}

/// PostgreSQL's replacement.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct PostgresSwap {
    /// The container being replaced.
    pub old: String,
    /// The Compose hash of the definition that replaces it.
    pub new_hash: Option<String>,
    pub pgdata: String,
    pub identity: String,
    /// The printed command that brings the previous container back.
    pub restore: String,
}

/// What the next run needs to put an interrupted update right. It holds no
/// credential: the bearer is read from the container that runs.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Note {
    pub format: u64,
    pub phase: Phase,
    /// The process that replaces the containers. A handed-off updater is not
    /// the one the update lock names.
    #[serde(default)]
    pub updater: u32,
    /// The release the update moves to, and the one it left.
    pub target: String,
    pub previous: Option<String>,
    /// The Compose project both containers belong to.
    pub project: String,
    /// The daemon container the update started from.
    pub old_daemon: String,
    /// The new daemon's service: its image and its activation labels.
    pub service: Option<Value>,
    /// The schema the new release's image brings, and the bank's before it.
    pub schema: Option<i64>,
    pub schema_before: Option<i64>,
    pub postgres: Option<PostgresSwap>,
    /// The run leaves this computer's apps alone (`--daemon-only`).
    pub daemon_only: bool,
    /// The way back as the update prints it.
    pub go_back: Vec<String>,
}

impl PostgresSwap {
    /// This container is the new PostgreSQL.
    fn is_new(&self, container: &Value) -> bool {
        self.new_hash.as_deref().is_none_or(|hash| {
            container["Config"]["Labels"]["com.docker.compose.config-hash"] == hash
        })
    }
}

impl Note {
    fn activation(&self) -> Option<&str> {
        self.service.as_ref()?["labels"][engine::ACTIVATION_LABEL].as_str()
    }
    /// This container is the new daemon.
    fn is_new_daemon(&self, container: &Value) -> bool {
        self.activation().is_some()
            && container["Config"]["Labels"][engine::ACTIVATION_LABEL].as_str() == self.activation()
    }
    fn previous(&self) -> String {
        self.previous
            .as_ref()
            .map_or_else(|| "the previous server".into(), |v| format!("release {v}"))
    }
}

/// The way back the note keeps: the update's own lines, and where the
/// backup is that they ask for.
pub(super) fn way_back(lines: &[String], backup: &Value) -> Vec<String> {
    let mut lines = lines.to_vec();
    if let Some(dump) = backup["dump"].as_str() {
        let state = backup["state_archive"].as_str();
        lines.push(format!(
            "      The backup taken before this update: {dump}{}",
            state.map_or_else(String::new, |state| format!(" (state archive: {state})"))
        ));
    }
    lines
}

/// What a note file holds.
enum Read {
    Note(Box<Note>),
    /// Written by a newer release in a format this one does not know: its
    /// target and its way back.
    Newer(String, Vec<String>),
    Unreadable,
}

fn read(path: &Path) -> std::io::Result<Read> {
    let bytes = fs::read(path)?;
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(Read::Unreadable);
    };
    if value["format"].as_u64().is_some_and(|f| f > FORMAT) {
        return Ok(Read::Newer(
            value["target"].as_str().unwrap_or("a release").to_owned(),
            value["go_back"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|line| line.as_str().map(str::to_owned))
                .collect(),
        ));
    }
    Ok(serde_json::from_value(value).map_or(Read::Unreadable, |note| Read::Note(Box::new(note))))
}

/// The files of an engine folder whose names start with `prefix`.
pub(super) fn files(directory: &Path, prefix: &str) -> Vec<PathBuf> {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
        .map(|entry| entry.path())
        .collect()
}

/// The release an interrupted update on this Docker was moving to: `None`
/// when none waits, and while an update runs. Read-only; Docker is asked only
/// when a note exists.
pub(crate) fn unfinished() -> Option<String> {
    let target = Update::new(Options::default()).unfinished_update()?;
    let running = os_lock::probe(&data_dir().join("update.lock"));
    (!matches!(running, Ok(Some(true)))).then_some(target)
}

/// Drops this Docker's note: something else (the installer, an uninstall)
/// settled what the interrupted update left. Takes the update lock, and
/// leaves the note alone while an update holds it: then it is that run's.
pub(crate) fn forget() {
    Update::new(Options::default()).interrupted_forget();
}

/// Whether the update lock in `directory` is held for a replacement whose
/// updater is gone: by a Docker command that it or a killed repair started.
#[cfg(unix)]
pub(super) fn left_behind(directory: &Path) -> bool {
    files(&directory.join("update-engine"), PREFIX)
        .iter()
        .any(|path| {
            matches!(read(path), Ok(Read::Note(note))
                if note.phase != Phase::Clients
                    && note.updater > 1
                    && !crate::cli::lease::pid_alive(note.updater))
        })
}

/// How the container of one service stands after the cut.
#[derive(Debug, PartialEq)]
pub(super) enum Standing {
    /// The one from before the update runs.
    Old,
    /// The replacement runs, under this ID.
    New(String),
    /// Another container has the name: somebody settled this already.
    Other,
    /// No container of the service that the note can identify.
    Gone,
}

/// One service's replacement as the note records it.
struct Swap<'a> {
    name: &'a str,
    service: &'a str,
    old: &'a str,
    project: &'a str,
    stop_timeout: &'a str,
}

impl Update {
    pub(super) fn data(&self) -> PathBuf {
        #[cfg(test)]
        if let Some(data) = &self.data_override {
            return data.clone();
        }
        data_dir()
    }

    pub(super) fn engine_dir(&self) -> PathBuf {
        self.data().join("update-engine")
    }

    pub(super) fn own_lock(&self) -> Result<UpdateLock> {
        UpdateLock::acquire_in(&self.data(), self.o.handoff.from.as_deref())
    }

    fn ask_engine(&self, seconds: u64) -> Option<String> {
        let args = ["info", "--format", "{{.ID}}"].map(str::to_owned);
        let (code, id) = self.command(&args, None, seconds, false);
        let id = id.trim();
        (code == 0 && !id.is_empty())
            .then(|| format!("{:x}", Sha256::digest(id.as_bytes()))[..12].to_owned())
    }

    /// This Docker engine in the record's name. The record asks long before
    /// the note does, so a Docker that did not answer then says nothing about
    /// the note: that one asks again.
    pub(super) fn record_engine(&self, seconds: u64) -> Option<&str> {
        self.record_engine
            .get_or_init(|| match self.docker_engine.get() {
                Some(asked) => asked.clone(),
                None => self.ask_engine(seconds),
            })
            .as_deref()
    }

    /// This Docker's note file. `None` when the engine does not say which one
    /// it is (a socket proxy may refuse `docker info`): then a note could be
    /// another engine's, so none is written and none is read.
    fn note_path(&self) -> Option<PathBuf> {
        let engine = self.docker_engine.get_or_init(|| {
            let known = self.record_engine.get().cloned().flatten();
            known.or_else(|| self.ask_engine(60))
        });
        engine
            .as_ref()
            .map(|engine| self.engine_dir().join(format!("{PREFIX}{engine}.json")))
    }

    fn interrupted_forget(&mut self) {
        if files(&self.engine_dir(), PREFIX).is_empty() {
            return;
        }
        if let Ok(_lock) = self.own_lock() {
            self.interrupted_clear();
        }
    }

    pub(super) fn unfinished_update(&self) -> Option<String> {
        if files(&self.engine_dir(), PREFIX).is_empty() {
            return None;
        }
        match read(&self.note_path()?).ok()? {
            Read::Note(note) => (!self.replaced_since(&note)).then_some(note.target),
            Read::Newer(target, _) => Some(target),
            Read::Unreadable => None,
        }
    }

    /// Whether somebody put another container in place since the cut (the way
    /// back by hand, the installer), so that nothing of the update is left to
    /// repair: the next run only drops the note. Read-only; a Docker that
    /// does not answer says no.
    fn replaced_since(&self, note: &Note) -> bool {
        // Whether it is neither the old container nor the new one, and runs.
        let look = |name: &str, old: &str, is_new: &dyn Fn(&Value) -> bool| {
            let found = self.container_named(name).ok().flatten()?;
            let old = found["Id"] == old;
            Some((old, !old && !is_new(&found), status(&found) == "running"))
        };
        let daemon = look(DAEMON_CONTAINER, &note.old_daemon, &|c| {
            note.is_new_daemon(c)
        });
        let Some((_, daemon_theirs, daemon_runs)) = daemon else {
            return false;
        };
        match &note.postgres {
            // The apps' step does not look at PostgreSQL.
            Some(swap) if note.phase != Phase::Clients => {
                let postgres = look(PG_CONTAINER, &swap.old, &|c| swap.is_new(c));
                postgres.is_some_and(|(old, theirs, runs)| {
                    let settled =
                        daemon_theirs || note.phase == Phase::Postgres && theirs && daemon_runs;
                    settled && runs && !old
                })
            }
            _ => daemon_theirs,
        }
    }

    /// Writes the run's note, in `phase`, before the step it covers. An error
    /// means that nothing may be replaced: a cut would have no way back.
    pub(super) fn interrupted_save(&mut self, phase: Phase) -> Result<bool> {
        if self.interrupted.is_none() {
            return Ok(false);
        }
        let Some(path) = self.note_path() else {
            self.interrupted = None;
            self.warn("Docker does not say which engine it is (docker info), so if this update is interrupted, the next run cannot finish it");
            return Ok(false);
        };
        let Some(note) = self.interrupted.as_mut() else {
            return Ok(false);
        };
        note.phase = phase;
        note.updater = std::process::id();
        let body = serde_json::to_vec_pretty(note).expect("a note");
        seams::write_atomic(&path, &body).map_err(|_| {
            UpdateError::new(format!(
                "cannot write {}, which lets the next run finish an interrupted update; free disk space or restore write access there and retry",
                path.display()
            ))
        })?;
        if phase != Phase::Clients && !self.interrupted_said {
            self.interrupted_said = true;
            self.step("If this is interrupted, run `pseudolife-mcp update` again.");
        }
        Ok(true)
    }

    /// Notes PostgreSQL's replacement; `false` when this run keeps no note
    /// (the installer's).
    pub(super) fn interrupted_postgres(&mut self, swap: PostgresSwap) -> Result<bool> {
        let Some(note) = self.interrupted.as_mut() else {
            return Ok(false);
        };
        if note.go_back.is_empty() {
            note.go_back = vec![format!("      {}", swap.restore)];
        }
        note.postgres = Some(swap);
        self.interrupted_save(Phase::Postgres)
    }

    /// Notes the daemon's replacement, just before it.
    pub(super) fn interrupted_daemon(&mut self) -> Result<()> {
        if let Some(note) = self.interrupted.as_mut()
            && let Some(swap) = &note.postgres
        {
            note.go_back.extend([
                "      PostgreSQL's previous container, if it is wanted back too:".into(),
                format!("      {}", swap.restore),
            ]);
        }
        self.interrupted_save(Phase::Daemon).map(|_| ())
    }

    /// The run itself is about to put the previous PostgreSQL back: now that
    /// container is the replacement. Best effort: the cut this covers is one
    /// inside the run's own recovery.
    pub(super) fn interrupted_postgres_back(
        &mut self,
        replaced: &str,
        args: &[String],
        env: &Environment,
    ) {
        if self
            .interrupted
            .as_ref()
            .is_none_or(|n| n.postgres.is_none())
        {
            return;
        }
        let new_hash = self.postgres_hash(args, env);
        if let Some(swap) = self.interrupted.as_mut().and_then(|n| n.postgres.as_mut()) {
            swap.old = replaced.to_owned();
            swap.new_hash = new_hash;
        }
        let _ = self.interrupted_save(Phase::Postgres);
    }

    /// The PostgreSQL step ended this run with an error it handled: the note
    /// goes when both servers answer as before, and stays when they may not.
    pub(super) fn interrupted_postgres_ended(&mut self) {
        if self.interrupted.is_none() {
            return;
        }
        if !self.postgres_unsettled() {
            self.interrupted_clear();
        }
    }

    /// The PostgreSQL step may have left one of the two servers down.
    pub(super) fn postgres_unsettled(&self) -> bool {
        self.report.postgres.as_ref().is_some_and(|report| {
            report["state"]
                .as_str()
                .is_some_and(|state| state.starts_with("restore_"))
                || matches!(report["daemon"].as_str(), Some("interrupted" | "unhealthy"))
        })
    }

    /// The new daemon is accepted: the apps are left, or nothing is.
    pub(super) fn interrupted_accepted(&mut self) {
        let Some(note) = &self.interrupted else {
            return;
        };
        if note.daemon_only {
            self.interrupted_clear();
        } else if self.interrupted_save(Phase::Clients).is_err() {
            // The note still says that the daemon waits for its check, which
            // a next run repeats.
            self.warn("could not record that the server step is done; if this run is interrupted, the next one checks the server once more");
        }
    }

    /// Removes the note and the files a cut left beside it.
    pub(super) fn interrupted_clear(&mut self) {
        if let Some(path) = self.note_path()
            && path.exists()
            && fs::remove_file(&path).is_err()
        {
            self.warn(format!(
                "could not remove {}; the next update looks at it once more",
                path.display()
            ));
        }
        self.interrupted_sweep(None);
        self.interrupted = None;
    }

    /// Temporary files an earlier cut left in the engine folder: replacement
    /// overlays and half-written files. Only under the update lock, whose
    /// holder is the one that writes them.
    pub(super) fn interrupted_sweep(&self, keep: Option<&Path>) {
        let directory = self.engine_dir();
        for prefix in [CANDIDATE, ".engine-overlay-", ".agent-state-"] {
            for path in files(&directory, prefix) {
                if keep != Some(path.as_path()) {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    /// The apps' step of an interrupted update to `target` is still to do.
    pub(super) fn interrupted_clients(&self, target: &str) -> bool {
        self.interrupted
            .as_ref()
            .is_some_and(|note| note.phase == Phase::Clients && note.target == target)
    }

    /// Settles what an interrupted update left, before this run reads
    /// anything else. `true` when the run is answered with that (`--check`).
    pub(super) fn settle_interrupted(&mut self) -> Result<bool> {
        if files(&self.engine_dir(), PREFIX).is_empty()
            || (self.docker == "docker"
                && crate::cli::program_lookup::find_program_path("docker").is_none())
        {
            return Ok(false);
        }
        // The apps' step an updater hands on belongs to a run in progress.
        if self.o.clients_only && self.o.handoff.from.is_some() {
            return Ok(false);
        }
        let Some(path) = self.note_path() else {
            if self.daemon_present().is_ok() {
                self.step("an unfinished update waits, but Docker does not say which engine it is (docker info), so this run leaves it alone");
            }
            return Ok(false);
        };
        if !path.exists() {
            if matches!(self.daemon_present(), Ok(false)) {
                self.step("an unfinished update waits on another Docker than the one in use here (or on another computer that shares this folder). If it is this computer's, switch Docker back (docker context ls lists the others) and run pseudolife-mcp update again");
            }
            return Ok(false);
        }
        if self.o.check || self.o.clients_only {
            let Some(target) = self.unfinished_update() else {
                return Ok(false);
            };
            // A run that holds the lock is no interrupted one.
            if let Err(running) = self.own_lock() {
                if self.o.check {
                    self.step(running.message);
                }
                return Ok(self.o.check);
            }
            self.step(format!(
                "an unfinished update to {target} waits: run pseudolife-mcp update"
            ));
            if self.o.check && self.way_back_line(None).is_some() {
                let health = self.daemon_health();
                let running = health.as_ref().and_then(|h| h["version"].as_str());
                if let Some(line) = self.way_back_line(running) {
                    self.step(line);
                }
            }
            return Ok(self.o.check);
        }
        self.lock = match self.own_lock() {
            Ok(lock) => Some(lock),
            // The scheduled run holds off on a busy lock in its own words.
            Err(error) if self.o.unattended && unattended::busy(&error) => return Ok(false),
            Err(error) => return Err(error),
        };
        let settled = self.settle_locked(&path);
        if let Err(error) = &settled {
            self.record_failed(error);
        }
        self.lock = None;
        settled.map(|()| false)
    }

    fn settle_locked(&mut self, path: &Path) -> Result<()> {
        // An interrupt is recorded until this step has said what it did.
        #[cfg(unix)]
        let _signals = signals::Guard::new()?;
        let note = match read(path) {
            Ok(Read::Note(note)) => *note,
            Ok(Read::Newer(target, go_back)) => {
                return Err(UpdateError::new(format!(
                    "an update to {target} did not finish, and that release's updater left a note this older one cannot read; nothing was changed. Rerun the installer to finish it. To go back instead:\n{}",
                    go_back.join("\n")
                )));
            }
            Ok(Read::Unreadable) => {
                self.warn(format!(
                    "{} cannot be read, so it is removed; this run checks the server as it is",
                    path.display()
                ));
                self.interrupted_clear();
                return Ok(());
            }
            // The run that held the lock finished meanwhile.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => {
                return Err(UpdateError::usage(format!(
                    "cannot read {}, the note of an unfinished update; restore read access to it and retry. Nothing was changed",
                    path.display()
                )));
            }
        };
        let own_schema = self.schema_before.take();
        self.schema_before = note.schema_before;
        let settled = self.settle(note);
        self.schema_before = own_schema;
        self.rollback_lines.clear();
        settled
    }

    fn settle(&mut self, note: Note) -> Result<()> {
        let target = note.target.clone();
        if note.phase == Phase::Clients {
            let running = self.container_named(DAEMON_CONTAINER)?;
            let same = running.is_some_and(|c| {
                c["Config"]["Labels"][engine::ACTIVATION_LABEL].as_str() == note.activation()
            });
            if same {
                self.interrupted = Some(note);
            } else {
                self.interrupted_clear();
            }
            return Ok(());
        }
        self.record_settle(&note);
        self.step(format!(
            "an update to {target} did not finish; putting that right first..."
        ));
        if let Some(swap) = &note.postgres {
            self.settle_postgres(&note, swap)?;
        }
        let standing = self
            .stand(
                &Swap {
                    name: DAEMON_CONTAINER,
                    service: DAEMON_SERVICE,
                    old: &note.old_daemon,
                    project: &note.project,
                    stop_timeout: DAEMON_STOP_TIMEOUT,
                },
                &|c| note.is_new_daemon(c),
            )
            .map_err(|error| match error.exit_code {
                unattended::HELD_OFF => error,
                _ => self.no_way_forward(&note, &error.message),
            })?;
        match standing {
            Standing::Old => {
                self.step("waiting for the previous server to answer...");
                if let Err(why) = self.previous_answers(&note.old_daemon) {
                    return Err(self.no_way_forward(
                        &note,
                        &format!(
                            "the previous server runs but fails its health check: {why} (docker logs {DAEMON_CONTAINER} shows why)"
                        ),
                    ));
                }
                self.interrupted_clear();
                self.step(if note.service.is_some() {
                    format!(
                        "the unfinished update to {target} is undone: {} runs again. The update starts over",
                        note.previous()
                    )
                } else {
                    // Only PostgreSQL was being replaced, at the same release.
                    "the unfinished PostgreSQL step is settled: PostgreSQL and the server answer".into()
                });
                self.record_settled(&note, &Standing::Old);
            }
            Standing::New(server) => {
                self.accept_interrupted(note.clone(), &server)?;
                self.record_settled(&note, &Standing::New(server));
            }
            Standing::Other => {
                self.interrupted_clear();
                self.record_settled(&note, &Standing::Other);
                self.step(format!(
                    "the server was replaced since the unfinished update to {target}, so nothing of it is left to finish"
                ));
            }
            Standing::Gone => {
                return Err(self.no_way_forward(
                    &note,
                    &format!(
                        "this Docker has no container of the server any more; nothing was changed. If you removed it on purpose, delete {}",
                        self.note_path().unwrap_or_default().display()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// PostgreSQL first: the daemon needs it.
    fn settle_postgres(&mut self, note: &Note, swap: &PostgresSwap) -> Result<()> {
        let refuse = |why: &str| {
            UpdateError::new(format!(
                "the update to {} stopped while it replaced PostgreSQL, and {why}. The bank's volume was not touched. pseudolife-mcp update tries this again; to bring the previous PostgreSQL container back by hand:\n      {}",
                note.target, swap.restore
            ))
        };
        let standing = self
            .stand(
                &Swap {
                    name: PG_CONTAINER,
                    service: postgres::PG_SERVICE,
                    old: &swap.old,
                    project: &note.project,
                    stop_timeout: postgres::PG_STOP_TIMEOUT,
                },
                &|c| swap.is_new(c),
            )
            .map_err(|error| match error.exit_code {
                unattended::HELD_OFF => error,
                _ => refuse(&error.message),
            })?;
        match standing {
            Standing::Other => return Ok(()),
            Standing::Gone => {
                return Err(refuse(&format!(
                    "this Docker has no container of it any more; nothing was changed. If you removed it on purpose, delete {}",
                    self.note_path().unwrap_or_default().display()
                )));
            }
            Standing::Old | Standing::New(_) => {}
        }
        if let Some(why) = self
            .postgres_wait_healthy("")
            .or_else(|| self.postgres_verify_cluster(&swap.pgdata, &swap.identity))
        {
            return Err(refuse(&format!("it did not come back: {why}")));
        }
        Ok(())
    }

    /// The new daemon runs but the cut run never accepted it: the health
    /// check that run was in, then its acceptance.
    fn accept_interrupted(&mut self, note: Note, server: &str) -> Result<()> {
        let Some(token) = self.bearer_of(server)? else {
            return Err(self.no_way_forward(&note, "its server runs without a bearer token"));
        };
        self.record_step(record::step::CHECK);
        self.step("waiting for the new server to answer...");
        let expected = Some((note.target.as_str(), note.schema));
        let health = match self.passes_inside(server, Some(&token), expected) {
            Ok(health) => health,
            Err((why, _)) => {
                return Err(self.no_way_forward(
                    &note,
                    &format!(
                        "the new server fails its health check: {why} (docker logs {DAEMON_CONTAINER} shows why)"
                    ),
                ));
            }
        };
        self.rollback_lines = note.go_back.clone();
        self.healthy(&health);
        let service = note.service.clone().expect("an activation has a service");
        engine::write_overlay(
            &self
                .engine_dir()
                .join(engine::release_accepted().file_name().expect("a file")),
            &service,
        )?;
        self.step(format!(
            "finished the server step of the unfinished update to {}: the new server is healthy",
            note.target
        ));
        self.record_accepted(&health);
        self.interrupted = Some(note);
        self.interrupted_accepted();
        self.interrupted_sweep(None);
        Ok(())
    }

    /// The refusal of a state this run cannot heal, with the whole way back.
    fn no_way_forward(&self, note: &Note, why: &str) -> UpdateError {
        // Until the daemon's step only PostgreSQL has moved.
        let (previous, go_back) = match &note.postgres {
            Some(swap) if note.phase == Phase::Postgres => (
                "the previous PostgreSQL container".to_owned(),
                format!("      {}", swap.restore),
            ),
            _ => (note.previous(), note.go_back.join("\n")),
        };
        UpdateError::new(format!(
            "the update to {} did not finish, and {}\nRunning pseudolife-mcp update again looks at it once more. To go back to {previous} instead:\n{go_back}",
            note.target,
            why.trim_end(),
        ))
    }

    /// The previous server answers healthy and reads its bank, or why not. If
    /// it does not say `ok` at all it is restarted once (it may have lost
    /// PostgreSQL meanwhile), but never by a scheduled run.
    fn previous_answers(&self, server: &str) -> std::result::Result<(), String> {
        let token = self.bearer_of(server).map_err(|error| error.message)?;
        let mut restarted = self.o.unattended;
        loop {
            let (why, ok) = match self.passes_inside(server, token.as_deref(), None) {
                Ok(_) => return Ok(()),
                Err(failed) => failed,
            };
            if ok
                || restarted
                || self.postgres_interrupted()
                || self
                    .docker_run(&["restart", "-t", DAEMON_STOP_TIMEOUT, server])
                    .is_err()
            {
                return Err(why);
            }
            restarted = true;
        }
    }

    /// The bearer the container `server` runs with.
    fn bearer_of(&self, server: &str) -> Result<Option<String>> {
        let running = self.container_named(server)?.unwrap_or(Value::Null);
        Ok(engine::daemon_token(&release::running_config(&running)).ok())
    }

    /// Waits until the server in this container is healthy, at the `expected`
    /// release and schema, and reads its bank: one that just started says `ok`
    /// while it still loads its models. An error is why not, and whether it
    /// said `ok`.
    fn passes_inside(
        &self,
        server: &str,
        token: Option<&str>,
        expected: Option<(&str, Option<i64>)>,
    ) -> std::result::Result<Value, (String, bool)> {
        let (version, schema) = expected.unzip();
        let mut last = ("/health did not answer".to_owned(), false);
        for retry in 0..self.o.health_retries {
            if self.postgres_interrupted() {
                return Err(("the check was interrupted".into(), last.1));
            }
            let health = self.ask_inside(server, "/health", None);
            let ready = health.as_ref().is_some_and(|h| h["ready"] != false);
            let failed = release::gate_failure(
                health.as_ref(),
                version,
                schema.flatten(),
                expected.is_some(),
                || match token {
                    Some(_) => self
                        .ask_inside(server, "/api/facts?limit=1", token)
                        .is_some_and(|answer| seams::is_facts(&answer)),
                    None => ready,
                },
            );
            let health = health.unwrap_or(Value::Null);
            let Some(why) = failed else {
                return Ok(health);
            };
            last = (why, health["status"] == "ok");
            if retry + 1 < self.o.health_retries {
                self.postgres_sleep();
            }
        }
        Err(last)
    }

    /// Asks the server inside its own container, with the curl of its image
    /// or, where that has none, its Python: what answers is this server. The
    /// bearer goes in on stdin, so that no process list and no Docker event
    /// shows it.
    fn ask_inside(&self, server: &str, path: &str, token: Option<&str>) -> Option<Value> {
        let mut request = format!(
            "silent\nmax-time = 10\nnoproxy = \"*\"\nurl = \"http://127.0.0.1:8765{path}\"\nwrite-out = \"\\n%{{http_code}}\"\n"
        );
        if let Some(token) = token {
            let token = token.replace('\\', "\\\\").replace('"', "\\\"");
            request += &format!("header = \"Authorization: Bearer {token}\"\n");
        }
        let (mut code, mut answer) = self.command_input(
            &["exec", "-i", server, "curl", "-q", "-K", "-"],
            &request,
            20,
        );
        // Docker's codes for a program it cannot start; curl has neither.
        if matches!(code, 126 | 127) {
            (code, answer) = self.command_input(
                &["exec", "-i", server, "python3", "-I", "-c", PYTHON_ASKS],
                &python_question(path, token),
                20,
            );
        }
        let (body, status) = answer.trim_end().rsplit_once('\n')?;
        if code != 0 || !status.starts_with('2') {
            return None;
        }
        serde_json::from_str(body).ok()
    }

    /// The note this run settled is still the one on disk, read under the
    /// lock of the apps' step: between that lock and the repair's another
    /// update may have started and been cut, and its note is the next run's.
    /// One that is gone by now was finished by its run.
    pub(super) fn interrupted_still_ours(&self, target: &str) -> Result<()> {
        let Some(path) = self.note_path() else {
            return Ok(());
        };
        match read(&path) {
            Ok(Read::Note(note)) if note.phase == Phase::Clients && note.target == target => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            _ => Err(UpdateError::new(
                "another update was started and cut short meanwhile; nothing more was changed. To put that right, run pseudolife-mcp update again",
            )),
        }
    }

    /// The apps' step is over: a failed one stays for the next run.
    pub(super) fn interrupted_clients_ended(&mut self) {
        if self.interrupted.is_some() && self.report.exit_code == 0 {
            self.interrupted_clear();
        }
    }

    /// `--clients-only` did the apps' step that an interrupted update left.
    pub(super) fn interrupted_clients_by_hand(&mut self, target: &str) {
        if self.o.handoff.from.is_none()
            && self.report.exit_code == 0
            && !files(&self.engine_dir(), PREFIX).is_empty()
            && let Some(Ok(Read::Note(note))) = self.note_path().map(|path| read(&path))
            && note.phase == Phase::Clients
            && note.target == target
        {
            self.interrupted_clear();
        }
    }

    fn container_named(&self, name: &str) -> Result<Option<Value>> {
        let (code, out) = self.docker_call(&["inspect", name]);
        if code == 0
            && let Some(container) = serde_json::from_str::<Value>(&out)
                .ok()
                .and_then(|v| v.as_array().and_then(|a| a.first()).cloned())
                .filter(Value::is_object)
        {
            return Ok(Some(container));
        }
        if code != 0 && seams::says_no_container(&out) {
            return Ok(None);
        }
        Err(UpdateError::usage(
            "docker did not answer: start Docker and retry",
        ))
    }

    fn docker_run(&self, args: &[&str]) -> Result<()> {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        // Under the update lock, as a `docker compose up` is: a stop that
        // outlives this run may not reach what the next one started.
        if self.command_holding_lock(&args, None, 300, false).0 == 0 {
            return Ok(());
        }
        Err(UpdateError::new(format!(
            "docker {} failed",
            args.join(" ")
        )))
    }

    /// Stops a container of an interrupted replacement to the end. A scheduled
    /// run never stops one that is not down: somebody may be using it, and no
    /// question to it or to the board says for certain that nobody is.
    fn halt(&self, container: &Value, id: &str, timeout: &str) -> Result<()> {
        if matches!(status(container), "created" | "exited" | "dead") {
            return Ok(());
        }
        if self.o.unattended {
            return Err(UpdateError {
                message: "an unfinished update waits. Putting it right restarts a server that runs, which a scheduled run never does: run pseudolife-mcp update yourself to finish it".into(),
                exit_code: unattended::HELD_OFF,
                attended_required: false,
            });
        }
        self.docker_run(&["stop", "-t", timeout, id])
    }

    /// Brings one service back to exactly one running container under its own
    /// name, and says which. Every step removes the sign it acts on last, so
    /// that a second cut is settled the same way.
    fn stand(&mut self, swap: &Swap, is_new: &dyn Fn(&Value) -> bool) -> Result<Standing> {
        let mut real = self.container_named(swap.name)?;
        // The engine finishes a removal it was asked for, and calls the
        // container `dead` towards its end.
        for _ in 0..20 {
            if !matches!(real.as_ref().map(status), Some("removing" | "dead")) {
                break;
            }
            self.postgres_sleep();
            real = self.container_named(swap.name)?;
        }
        // Compose's temporary name, and its labels: a user's own container
        // may be called something like it.
        let temporary = match swap.old.get(..12) {
            Some(short) => {
                let name = format!("{short}_{}", swap.name);
                self.container_named(&name)?.filter(|c| {
                    let labels = &c["Config"]["Labels"];
                    labels["com.docker.compose.service"] == swap.service
                        && labels["com.docker.compose.project"] == swap.project
                })
            }
            None => None,
        };
        let id = |c: &Value| c["Id"].as_str().unwrap_or_default().to_owned();
        // A power cut in the middle of the removal leaves it `dead` for good:
        // Docker never starts it again, and it holds the name.
        if temporary.as_ref().is_some_and(is_new)
            && real
                .as_ref()
                .is_some_and(|c| status(c) == "dead" && id(c) == swap.old)
        {
            self.docker_run(&["rm", swap.old])?;
            real = None;
        }
        let Some(real) = real else {
            let Some(new) = temporary.filter(|c| is_new(c)) else {
                return Ok(Standing::Gone);
            };
            self.docker_run(&["rename", &id(&new), swap.name])?;
            if status(&new) != "running" {
                self.docker_run(&["start", &id(&new)])?;
            }
            return Ok(Standing::New(id(&new)));
        };
        if id(&real) == swap.old {
            if let Some(new) = temporary {
                // The engine goes on stopping a container after the client
                // that asked is gone, so "running" may be about to end: stop
                // it to the end, then start it. The replacement goes last,
                // and never runs beside it.
                self.halt(&new, &id(&new), swap.stop_timeout)?;
                self.halt(&real, swap.old, swap.stop_timeout)?;
                self.docker_run(&["start", swap.old])?;
                self.docker_run(&["rm", &id(&new)])?;
            } else if status(&real) != "running" {
                self.docker_run(&["start", swap.old])?;
            }
            return Ok(Standing::Old);
        }
        if !is_new(&real) {
            return Ok(Standing::Other);
        }
        if status(&real) != "running" {
            self.docker_run(&["start", &id(&real)])?;
        }
        Ok(Standing::New(id(&real)))
    }
}

fn status(container: &Value) -> &str {
    container["State"]["Status"].as_str().unwrap_or_default()
}

#[cfg(test)]
#[path = "interrupted_tests.rs"]
mod tests;
