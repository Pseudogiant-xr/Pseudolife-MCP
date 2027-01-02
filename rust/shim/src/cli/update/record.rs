//! What the last update of this computer's server did, and the way back from
//! it, on disk (issues #2962 and #2956).
//!
//! `update-engine/update-run-<engine>.json` in the data directory, one per
//! Docker engine like the note of [`interrupted`], holds two parts:
//! - `run`: the run's steps and its end. It may be shown to people, so it
//!   holds no folder, no address, no credential and nothing that Docker said.
//! - `way_back`: the commands that bring the previous server back. They hold
//!   full paths, so this part stays on this computer. It outlives its run:
//!   only a run that replaces a container itself writes another one.
//!   `way-back-<engine>.txt` beside the record is its copy for people,
//!   because JSON escapes what a shell has to read. It carries a mark that is
//!   made from `way_back` (`WayBack::mark`), and is named only when it is the
//!   copy of what the record holds.
//!
//! The run that holds the update lock writes it, before each step; a scheduled
//! run that may still hold off, from its first replacement on. So a run whose
//! `ended_at` is null while the lock is free was cut off. A record that cannot
//! be written costs one line and never changes what the update does,
//! and no repair reads it: that is the note's part.
//!
//! **The format is a contract between releases:** an older updater starts a
//! newer one, and either can find the other's file. A later release may add
//! fields, and values of `step`, `started_by`, `server`, `outcome` and a
//! todo's `code`; a reader ignores a field and shows a value that it does not
//! know as neither success nor failure. To change what a field or a value
//! means, to change its type or to drop it, raise [`FORMAT`]: a program that
//! finds another format than its own does not read the file, and its next run
//! writes a new one in its place.
use super::*;
use serde_json::Map;
use sha2::{Digest, Sha256};

const PREFIX: &str = "update-run-";
const TEXT_PREFIX: &str = "way-back-";
const FORMAT: u64 = 1;
/// More than any record; what is larger is not ours.
const LIMIT: usize = 256 * 1024;
const MESSAGE_LIMIT: usize = 500;
const TODO_LIMIT: usize = 2000;

pub(super) mod step {
    pub const PREPARE: &str = "prepare";
    pub const BACKUP: &str = "backup";
    pub const POSTGRES: &str = "postgres";
    pub const SERVER: &str = "server";
    pub const CHECK: &str = "check";
    pub const APPS: &str = "apps";
}

/// What became of the containers that run the bank.
mod server {
    /// No container was replaced.
    pub const UNCHANGED: &str = "unchanged";
    /// One is being replaced. At the end of a run: it was replaced, and what
    /// runs now did not pass its check.
    pub const REPLACING: &str = "replacing";
    /// What was replaced passed its check.
    pub const ACCEPTED: &str = "accepted";
    /// The run itself put the previous one back.
    pub const RESTORED: &str = "restored";
}

mod outcome {
    pub const UPDATED: &str = "updated";
    /// There was nothing to do.
    pub const CURRENT: &str = "current";
    /// It stopped before it changed anything.
    pub const REFUSED: &str = "refused";
    pub const NEEDS_PERSON: &str = "needs_person";
    pub const FAILED: &str = "failed";
    /// The server is done; an app on this computer is not.
    pub const APPS_FAILED: &str = "apps_failed";
    /// An earlier run was cut off, and this one put the previous server back.
    pub const UNDONE: &str = "undone";
    /// An earlier run was cut off, and its apps are still to do.
    pub const UNFINISHED: &str = "unfinished";
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Step {
    name: String,
    at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Run {
    /// Random, one per run. An updater started by another one keeps its.
    id: String,
    /// `command` or `schedule`.
    started_by: String,
    /// For a later release: the request of the Console that this run answers.
    request: Option<String>,
    /// `release` or `checkout`.
    deploy: String,
    from: Option<String>,
    to: Option<String>,
    started_at: i64,
    ended_at: Option<i64>,
    step: String,
    steps: Vec<Step>,
    server: String,
    /// The backup's file name, without its folder.
    backup: Option<Value>,
    outcome: Option<String>,
    /// Null also when a run only settled an earlier one that was cut off.
    exit_code: Option<i32>,
    message: Option<String>,
    /// What is left for a person: `code` and `text`.
    todo: Vec<Value>,
    #[serde(flatten)]
    more: Map<String, Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct WayBack {
    /// The run that replaced the server.
    run: String,
    /// The release it brings back, and the one that runs while it applies.
    from: Option<String>,
    to: Option<String>,
    at: i64,
    schema_moved: Option<bool>,
    /// The server's commands, then the bank's restore if it needs one.
    lines: Vec<String>,
    /// The command for PostgreSQL's previous container.
    postgres: Vec<String>,
    /// The way back from before this replacement, until the new server has
    /// passed its check: it applies again if the replacement is undone.
    #[serde(skip_serializing_if = "Option::is_none")]
    earlier: Option<Box<WayBack>>,
    #[serde(flatten)]
    more: Map<String, Value>,
}

/// The file's content. Its parts are read one by one, so that one that cannot
/// be read does not lose the other.
#[derive(Clone, Debug, Default)]
struct Record {
    seq: u64,
    run: Run,
    way_back: Option<WayBack>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub(super) fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// An ID as [`new_id`] makes them: what another updater hands over becomes
/// part of a file.
pub(super) fn is_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Opening a pipe that stands in the file's place would wait for ever.
fn replaceable(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(found) => found.is_file(),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

fn load(path: &Path) -> Option<Record> {
    if !replaceable(path) {
        return None;
    }
    let bytes = crate::board::state::read(path, LIMIT).ok()?;
    let mut value: Value = serde_json::from_slice(&bytes).ok()?;
    (value["format"] == FORMAT).then(|| Record {
        seq: value["seq"].as_u64().unwrap_or(0),
        run: serde_json::from_value(value["run"].take()).unwrap_or_default(),
        way_back: serde_json::from_value(value["way_back"].take()).ok(),
    })
}

fn write(path: &Path, bytes: &[u8]) -> bool {
    // Windows refuses to replace a file that somebody reads just then.
    let tries = if cfg!(windows) { 5 } else { 1 };
    for attempt in 1..=tries {
        if replaceable(path) && seams::write_atomic(path, bytes).is_ok() {
            crate::fault::point();
            return true;
        }
        if attempt < tries {
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    }
    false
}

/// What the way back of a run is made of.
pub(super) struct Back {
    pub from: Option<String>,
    pub to: String,
    /// The printed commands.
    pub commands: Vec<String>,
    /// `commands` say all there is to say about the bank (a legacy import).
    pub complete: bool,
    /// What the backup step returned; empty with `--no-backup`.
    pub backup: Value,
    /// The options that lead `restore` to the bank that was backed up.
    /// `None` when its containers have no name to give.
    pub bank: Option<String>,
    pub schema_before: Option<i64>,
    pub schema: Option<i64>,
}

/// The printed way back as lines that a shell takes: what is no command
/// becomes a comment, in `sh` and in PowerShell alike.
fn shell_lines(printed: &[String]) -> Vec<String> {
    const COMMANDS: [&str; 8] = [
        "docker ",
        "unset ",
        "if [ ",
        "if (",
        "PSEUDOLIFE_IMAGE_TAG=",
        "$env:",
        "Remove-Item ",
        "pseudolife-mcp ",
    ];
    printed
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        // Replacing the bank is asked about when the line is run.
        .map(|line| match line.strip_suffix(" --yes") {
            Some(restore) if restore.starts_with("pseudolife-mcp restore ") => restore,
            _ => line,
        })
        .map(|line| {
            // `<dump>` and the like stand for something else.
            if COMMANDS.iter().any(|start| line.starts_with(start)) && !line.contains(" <") {
                line.to_owned()
            } else {
                format!("# {line}")
            }
        })
        .collect()
}

impl Back {
    fn schema_moved(&self) -> Option<bool> {
        self.schema_before.zip(self.schema).map(|(a, b)| b > a)
    }

    /// The server first: the restore starts it again when it is done.
    fn lines(&self) -> Vec<String> {
        let mut lines = shell_lines(&self.commands);
        if self.complete {
            return lines;
        }
        let moved = self.schema_moved();
        if moved == Some(false) {
            lines.push(
                "# The bank itself needs no restore: the update did not change how it is stored."
                    .into(),
            );
            return lines;
        }
        let Some(dump) = self.backup["dump"].as_str() else {
            lines.push("# The older server may refuse the bank as it is now, and this update took no backup (--no-backup). Then restore one from before it:".into());
            lines.push("# pseudolife-mcp restore --backup-file <dump>".into());
            return lines;
        };
        lines.push(
            if moved == Some(true) {
                "# Then the bank, only after every line above worked: the older server cannot open it as it is now. This command asks first. What was stored since the update is afterwards only in the safety backup that it makes."
            } else {
                "# Then the bank, only after every line above worked, and only if the older server says that the bank's schema is newer than its own. This command asks first. What was stored since the update is afterwards only in the safety backup that it makes."
            }
            .into(),
        );
        let state = self.backup["state_archive"].as_str().map(Path::new);
        let restore = backup::restore_advice(Path::new(dump), state);
        lines.push(match &self.bank {
            Some(bank) => format!("{restore}{bank}"),
            None => {
                format!("# {restore} --container <PostgreSQL's> --daemon-container <the server's>")
            }
        });
        lines.push("# (Backups are kept for 7 days at least, and removed some time after.)".into());
        lines
    }
}

/// A release as it may stand in the files. A server's own answer is not taken
/// as it comes: the text beside the record is made to be run.
fn release(name: Option<String>) -> Option<String> {
    name.filter(|name| {
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-+".contains(&b))
    })
}

impl WayBack {
    /// Every command stays on its own line, whatever it was made of.
    fn checked(mut self) -> Self {
        self.from = release(self.from);
        self.to = release(self.to);
        for line in self.lines.iter_mut().chain(&mut self.postgres) {
            if line.contains(char::is_control) {
                let plain = line.replace(char::is_control, " ");
                *line = format!("# {}", plain.trim_start_matches(['#', ' ']));
            }
        }
        self.earlier = self.earlier.map(|way| Box::new(way.checked()));
        self
    }

    /// There is nothing to run.
    fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.postgres.is_empty()
    }

    /// What ties the text to the record: a write that failed or was cut off
    /// can leave the text of another way back. A later release computes it
    /// the same way.
    fn mark(&self) -> String {
        let of = json!([
            self.run,
            self.from,
            self.to,
            self.at,
            self.lines,
            self.postgres
        ]);
        let hash = format!("{:x}", Sha256::digest(of.to_string().as_bytes()));
        format!("# (way back {})", &hash[..12])
    }

    fn text(&self) -> String {
        let at = chrono::DateTime::from_timestamp(self.at, 0)
            .map(|at| at.with_timezone(&chrono::Local))
            .map(|at| at.format(", %-d %B %Y %H:%M").to_string())
            .unwrap_or_default();
        let what = match (&self.from, &self.to) {
            (Some(from), Some(to)) if from != to => {
                format!("The way back from release {to} to {from}")
            }
            _ => "The way back from the last change of this computer's server".into(),
        };
        let mut lines = vec![
            format!("# {what} (written by pseudolife-mcp update{at})."),
            format!(
                "# Run the lines without # one after the other on this computer, in {}, and stop if one fails.",
                if cfg!(windows) {
                    "PowerShell"
                } else {
                    "a shell"
                }
            ),
            self.mark(),
            String::new(),
        ];
        lines.extend(self.lines.iter().cloned());
        if !self.postgres.is_empty() {
            lines.extend([
                String::new(),
                "# PostgreSQL's previous container, only if it is wanted back too:".into(),
            ]);
            lines.extend(self.postgres.iter().cloned());
        }
        lines.push(String::new());
        lines.join("\n")
    }

    /// What is left of a replacement whose server never moved: the way back
    /// from before it, with PostgreSQL's own line.
    fn postgres_alone(self, run: &Run) -> Self {
        let mut way = self.earlier.map_or_else(
            || Self {
                run: run.id.clone(),
                from: run.from.clone(),
                to: run.from.clone(),
                at: self.at,
                ..Self::default()
            },
            |earlier| *earlier,
        );
        way.postgres = self.postgres;
        way
    }
}

/// The options that lead `restore` to the bank of these two containers, which
/// Docker answers with their names: an ID is another one after the update.
fn bank_options(postgres: &Value, daemon: &Value) -> Option<String> {
    let mut options = String::new();
    for (container, option, own) in [
        (postgres, "--container", PG_CONTAINER),
        (daemon, "--daemon-container", DAEMON_CONTAINER),
    ] {
        let name = container["Name"].as_str()?.trim_start_matches('/');
        if name.is_empty() {
            return None;
        }
        if name != own {
            options.push_str(&format!(" {option} {}", seams::quote(name)));
        }
    }
    Some(options)
}

/// `text` for the `run` part: without folders, addresses and secrets, and not
/// longer than `limit`. `places` are the folders that may hold a space.
fn public(text: &str, places: &[PathBuf], limit: usize) -> String {
    let mut text = text.to_owned();
    for place in places.iter().filter(|place| place.file_name().is_some()) {
        let place = place.to_string_lossy();
        text = text.replace(&*place, "~");
        if cfg!(windows) {
            text = text.replace(&place.replace('\\', "/"), "~");
        }
    }
    let word = |word: &str| -> String {
        let core = word
            .trim_start_matches(['(', '\'', '"', '`'])
            .trim_end_matches([')', '\'', '"', '`', ',', ';', ':', '.', '?']);
        let lower = core.to_ascii_lowercase();
        let absolute = |path: &str| {
            path.starts_with('~')
                || path.contains('\\')
                || path.strip_prefix('/').is_some_and(|p| p.contains('/'))
                || path.get(1..3) == Some(":/")
        };
        let host = core.rsplit_once(':').filter(|(host, port)| {
            (2..=5).contains(&port.len())
                && port.bytes().all(|b| b.is_ascii_digit())
                && host.contains(|c: char| c.is_ascii_alphabetic() || c == '.')
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        });
        let address = core
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok()
            || core.parse::<std::net::SocketAddr>().is_ok()
            || host.is_some();
        let shown = if address {
            "(address)"
        } else if core.contains("://") {
            if core.starts_with("https://github.com/Pseudogiant-xr/") {
                return word.to_owned();
            }
            "(address)"
        } else if ["password=", "token=", "tokens=", "secret="]
            .iter()
            .any(|key| lower.contains(key))
        {
            "(hidden)"
        } else if absolute(core) || core.split('=').skip(1).any(absolute) {
            core.rsplit(['/', '\\', '\'', '"'])
                .find(|part| !part.is_empty())
                .unwrap_or("")
        } else {
            return word.to_owned();
        };
        word.replacen(core, shown, 1)
    };
    let text = text
        .lines()
        .map(|line| {
            line.split_whitespace()
                .map(word)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    match text.char_indices().nth(limit) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

fn outcome_of(code: i32, attended_required: bool, run: &Run) -> &'static str {
    let unchanged = run.server == server::UNCHANGED;
    match code {
        0 | 3 if run.step == step::PREPARE && run.server != server::ACCEPTED => outcome::CURRENT,
        0 | 3 => outcome::UPDATED,
        5 => outcome::APPS_FAILED,
        4 if attended_required || !unchanged => outcome::NEEDS_PERSON,
        2 | 4 if unchanged && run.step != step::APPS => outcome::REFUSED,
        // The server passed its check, and only the apps come after that.
        _ if run.step == step::APPS
            || (run.step == step::CHECK && run.server == server::ACCEPTED) =>
        {
            outcome::APPS_FAILED
        }
        _ => outcome::FAILED,
    }
}

/// A run's hold on its record.
pub(crate) struct Recorder {
    record: Record,
    back: Option<Back>,
    /// This run replaced a container, or settles a run that did: the way back
    /// in the file is about that.
    replaced: bool,
    /// The one line about a record that cannot be written was shown.
    warned: bool,
    /// A scheduled run may still hold off, which must not hide what the run
    /// before it did: nothing is written before it replaces a container or
    /// ends another way.
    quiet: bool,
}

/// Where the way back from the release that runs is written, in one line.
/// `None` when there is none, or another release runs by now. Docker is asked
/// only when a record exists.
pub(crate) fn way_back(running: Option<&str>) -> Option<String> {
    let update = Update::new(Options::default());
    if !interrupted::files(&update.engine_dir(), PREFIX).is_empty() {
        update.record_engine(5);
    }
    update.way_back_line(running)
}

impl Update {
    /// [`Back::bank`] of the containers that this run backs up.
    pub(super) fn record_bank(&self, postgres: Option<&str>, daemon: &Value) -> Option<String> {
        bank_options(&engine::inspect(self, postgres?).ok()?, daemon)
    }

    /// The record and the text beside it. `None` when the engine does not say
    /// which one it is: the file could then be another engine's. The note's
    /// own warning names that.
    fn record_paths(&self) -> Option<(PathBuf, PathBuf)> {
        let engine = self.record_engine(60)?;
        let folder = self.engine_dir();
        Some((
            folder.join(format!("{PREFIX}{engine}.json")),
            folder.join(format!("{TEXT_PREFIX}{engine}.txt")),
        ))
    }

    pub(super) fn way_back_line(&self, running: Option<&str>) -> Option<String> {
        if interrupted::files(&self.engine_dir(), PREFIX).is_empty() {
            return None;
        }
        let (path, text) = self.record_paths()?;
        let way = load(&path)?.way_back?;
        let to = way.to.as_deref();
        if running.is_some_and(|running| to != Some(running))
            || way.is_empty()
            || !replaceable(&text)
        {
            return None;
        }
        let written = crate::board::state::read(&text, LIMIT).ok()?;
        let mark = way.mark();
        String::from_utf8_lossy(&written)
            .lines()
            .any(|line| line == mark)
            .then_some(())?;
        Some(match way.from.as_deref() {
            Some(from) if Some(from) != to => format!(
                "if you ever need release {from} back, the commands are in {}",
                text.display()
            ),
            _ => format!(
                "if you ever need to undo the last change of the server, the commands are in {}",
                text.display()
            ),
        })
    }

    fn record_save(&mut self) {
        let Some(mut recorder) = self.record.take_if(|recorder| !recorder.quiet) else {
            return;
        };
        let record = &mut recorder.record;
        if let Some(from) = &self.report.current {
            record.run.from = Some(from.clone());
        }
        if let Some(to) = &self.report.target {
            record.run.to = Some(to.clone());
        }
        record.run.from = release(record.run.from.take());
        record.run.to = release(record.run.to.take());
        record.way_back = record.way_back.take().map(WayBack::checked);
        record.seq += 1;
        if let Some((path, text)) = self.record_paths() {
            // The text first: the record is what names it.
            let shown = record.way_back.as_ref().filter(|way| !way.is_empty());
            let mut written = shown.is_none_or(|way| {
                let wanted = way.text();
                let same = replaceable(&text)
                    && crate::board::state::read(&text, LIMIT)
                        .is_ok_and(|found| found == wanted.as_bytes());
                same || write(&text, wanted.as_bytes())
            });
            if recorder.replaced && shown.is_none() && replaceable(&text) {
                // What it leads back from was undone, or nobody wrote it down.
                let _ = fs::remove_file(&text);
            }
            let body = json!({
                "format": FORMAT,
                "seq": record.seq,
                "run": record.run,
                "way_back": record.way_back,
            });
            written &= write(
                &path,
                &serde_json::to_vec_pretty(&body).expect("a record is JSON"),
            );
            if !written && !recorder.warned {
                recorder.warned = true;
                self.warn(format!(
                    "could not write down in {} what this update does; the update goes on",
                    self.engine_dir().display()
                ));
            }
        }
        self.record = Some(recorder);
    }

    /// Changes this run's record and writes it. Nothing happens without one,
    /// and after the run's end.
    fn record_with(&mut self, change: impl FnOnce(&mut Recorder)) {
        if let Some(recorder) = self.record.as_mut()
            && recorder.record.run.ended_at.is_none()
        {
            change(recorder);
            self.record_save();
        }
    }

    /// This run has the update lock and begins, or goes on after a time
    /// without the lock in which another run may have written its own record.
    pub(super) fn record_begin(&mut self) {
        self.record_open(false);
    }

    /// The same for a scheduled run that may still hold off.
    pub(super) fn record_begin_quietly(&mut self) {
        self.record_open(self.o.unattended);
    }

    fn record_open(&mut self, quiet: bool) {
        // The apps' step that an updater hands on is that updater's own run.
        if self.o.clients_only && self.o.handoff.from.is_some() {
            return;
        }
        let Some((path, _)) = self.record_paths() else {
            return;
        };
        let found = load(&path);
        let own = self.record.take();
        let id = own
            .as_ref()
            .map(|own| own.record.run.id.clone())
            .or_else(|| self.o.handoff.run.clone())
            .unwrap_or_else(new_id);
        // A reader takes another number for another record, so a new file
        // starts where none can have been.
        let seq = found
            .as_ref()
            .map_or_else(|| now().unsigned_abs(), |found| found.seq);
        let warned = own.as_ref().is_some_and(|own| own.warned);
        let (run, way_back) = match found {
            Some(found) if found.run.id == id => (Some(found.run), found.way_back),
            Some(found) => (own.map(|own| own.record.run), found.way_back),
            None => own.map_or((None, None), |own| {
                (Some(own.record.run), own.record.way_back)
            }),
        };
        let mut run = run.unwrap_or_else(|| Run {
            id,
            started_by: if self.o.unattended {
                "schedule"
            } else {
                "command"
            }
            .into(),
            deploy: "release".into(),
            started_at: now(),
            server: server::UNCHANGED.into(),
            ..Run::default()
        });
        run.ended_at = None;
        run.outcome = None;
        run.exit_code = None;
        run.message = None;
        self.record = Some(Recorder {
            record: Record { seq, run, way_back },
            back: None,
            replaced: false,
            warned,
            quiet,
        });
        self.record_step(step::PREPARE);
    }

    /// Before a step.
    pub(super) fn record_step(&mut self, name: &str) {
        let checkout = self.report.mode == "checkout";
        self.record_with(|recorder| {
            let run = &mut recorder.record.run;
            if checkout {
                run.deploy = "checkout".into();
            }
            if run.step != name {
                run.step = name.into();
                run.steps.push(Step {
                    name: name.into(),
                    at: now(),
                });
            }
        });
    }

    /// The backup that this run took; the next step writes it down.
    pub(super) fn record_backup(&mut self, backup: &Value) {
        if let Some(recorder) = self.record.as_mut()
            && let Some(file) = backup["dump"]
                .as_str()
                .and_then(|d| Path::new(d).file_name())
        {
            recorder.record.run.backup = Some(json!({"file": file.to_string_lossy(), "at": now()}));
        }
    }

    /// What the way back of this run will be, from its first replacement on.
    pub(super) fn record_back(&mut self, back: Back) {
        if let Some(recorder) = self.record.as_mut() {
            recorder.back = Some(back);
        }
    }

    /// Just before a container is replaced: PostgreSQL's with the command
    /// that brings its previous one back, or the server's.
    pub(super) fn record_replacing(&mut self, postgres: Option<&str>) {
        let current = self.report.current.clone();
        self.record_with(|recorder| {
            let run = &mut recorder.record.run;
            run.server = server::REPLACING.into();
            let name = if postgres.is_some() {
                step::POSTGRES
            } else {
                step::SERVER
            };
            run.step = name.into();
            run.steps.push(Step {
                name: name.into(),
                at: now(),
            });
            let before = recorder.record.way_back.take();
            let (earlier, moved) = match before {
                Some(own) if recorder.replaced => (own.earlier, own.postgres),
                before => (
                    before.map(|mut way| {
                        way.earlier = None;
                        Box::new(way)
                    }),
                    vec![],
                ),
            };
            recorder.replaced = true;
            recorder.quiet = false;
            let mut way = match &recorder.back {
                Some(back) => {
                    run.from = back.from.clone();
                    run.to = Some(back.to.clone());
                    WayBack {
                        run: run.id.clone(),
                        from: back.from.clone(),
                        to: Some(back.to.clone()),
                        at: now(),
                        schema_moved: back.schema_moved(),
                        lines: back.lines(),
                        ..WayBack::default()
                    }
                }
                // PostgreSQL alone, at the release that runs.
                None => earlier
                    .as_deref()
                    .filter(|way| way.to == current)
                    .cloned()
                    .unwrap_or_else(|| WayBack {
                        run: run.id.clone(),
                        from: current.clone(),
                        to: current,
                        at: now(),
                        ..WayBack::default()
                    }),
            };
            way.postgres = postgres.map_or(moved, |line| vec![line.to_owned()]);
            way.earlier = earlier;
            recorder.record.way_back = Some(way);
        });
    }

    /// The new server passed its check, which `health` answered.
    pub(super) fn record_accepted(&mut self, health: &Value) {
        self.record_with(|recorder| {
            recorder.record.run.server = server::ACCEPTED.into();
            if let Some(way) = recorder.record.way_back.as_mut() {
                way.earlier = None;
                // A checkout's server says only now which schema it brought.
                if let Some(back) = recorder.back.as_mut()
                    && let Some(schema) = health["schema"].as_i64()
                {
                    back.schema = Some(schema);
                    way.schema_moved = back.schema_moved();
                    way.lines = back.lines();
                }
            }
        });
    }

    /// This run begins with what an interrupted one left.
    pub(super) fn record_settle(&mut self, note: &interrupted::Note) {
        self.record_begin_quietly();
        self.record_with(|recorder| {
            recorder.replaced = true;
            let run = &mut recorder.record.run;
            run.server = server::REPLACING.into();
            run.from = note.previous.clone();
            run.to = Some(note.target.clone());
            let of_note = |way: &WayBack| way.to.as_ref() == Some(&note.target);
            if recorder.record.way_back.as_ref().is_some_and(of_note) {
                return;
            }
            // The updater that was cut off kept no record of its own, so there
            // are no commands to offer. What was there before it waits, in case
            // the update is undone.
            recorder.record.way_back = Some(WayBack {
                run: run.id.clone(),
                from: note.previous.clone(),
                to: Some(note.target.clone()),
                at: now(),
                earlier: recorder.record.way_back.take().map(|mut way| {
                    way.earlier = None;
                    Box::new(way)
                }),
                ..WayBack::default()
            });
        });
    }

    /// An interrupted run is settled. The run may go on from here and then
    /// opens its record again.
    pub(super) fn record_settled(&mut self, note: &interrupted::Note, how: &interrupted::Standing) {
        use interrupted::Standing;
        let apps_left = self.interrupted.is_some();
        self.record_with(|recorder| {
            recorder.quiet = false;
            let run = &mut recorder.record.run;
            let (server, outcome) = match how {
                Standing::New(_) if apps_left => (server::ACCEPTED, outcome::UNFINISHED),
                Standing::New(_) => (server::ACCEPTED, outcome::UPDATED),
                Standing::Old => (server::RESTORED, outcome::UNDONE),
                // Somebody else put another server in place.
                Standing::Other | Standing::Gone => (server::UNCHANGED, outcome::UNDONE),
            };
            run.server = server.into();
            run.outcome = Some(outcome.into());
            run.ended_at = Some(now());
            if *how == Standing::Old
                && let Some(way) = recorder.record.way_back.take()
            {
                recorder.record.way_back = match note.postgres {
                    // It may be the new one that runs.
                    Some(_) => Some(way.postgres_alone(run)),
                    None => way.earlier.map(|earlier| *earlier),
                };
            }
        });
    }

    /// The run ended with this exit code and no error.
    pub(super) fn record_done(&mut self, code: u8) {
        if self
            .record
            .as_ref()
            .is_some_and(|r| r.record.run.ended_at.is_none())
        {
            let message = (!matches!(code, 0 | 3)).then(|| {
                format!(
                    "a step for the apps on this computer failed; run pseudolife-mcp update{} here again",
                    if self.o.clients_only {
                        " --clients-only"
                    } else {
                        ""
                    }
                )
            });
            self.record_end(code, false, message);
        }
    }

    /// The run ended with an error. Its first line says why.
    pub(super) fn record_failed(&mut self, error: &UpdateError) {
        // A run that settled an earlier one has ended with no code of its own.
        if self
            .record
            .as_ref()
            .is_none_or(|r| r.record.run.exit_code.is_some())
        {
            return;
        }
        let mut said = error.message.clone();
        if let Some(quoted) = self.quoted.take().filter(|quoted| !quoted.is_empty()) {
            let plain = crate::pg::resolution::plain_words(&quoted);
            said = said.replace(&quoted, plain.as_deref().unwrap_or("..."));
        }
        let first = if self.held_off(error.exit_code, error.attended_required) {
            // Its reason names the sessions that work here.
            "held off: a session works here, or the board could not be read; it tries again at the next scheduled run"
        } else {
            said.lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or_default()
        };
        let message = public(first, &self.record_places(), MESSAGE_LIMIT);
        self.record_end(error.exit_code, error.attended_required, Some(message));
    }

    fn held_off(&self, code: u8, attended_required: bool) -> bool {
        self.o.unattended && code == unattended::HELD_OFF && !attended_required
    }

    fn record_places(&self) -> [PathBuf; 2] {
        [self.data(), home()]
    }

    fn record_end(&mut self, code: u8, attended_required: bool, message: Option<String>) {
        let idle = self.held_off(code, attended_required) || code == 3;
        let (Some(recorder), Some((path, _))) = (&self.record, self.record_paths()) else {
            return;
        };
        if recorder.quiet && idle {
            return;
        }
        // Without the lock another run may have begun: then the record is its.
        let _own = match &self.lock {
            Some(_) => None,
            // Held by another run: taking it could wait for that one.
            None if self.o.handoff.from.is_none()
                && matches!(
                    os_lock::probe(&self.data().join("update.lock")),
                    Ok(Some(true))
                ) =>
            {
                return;
            }
            None => match self.own_lock() {
                Ok(lock) => {
                    if load(&path).is_some_and(|found| found.run.id != recorder.record.run.id) {
                        return;
                    }
                    Some(lock)
                }
                Err(_) => return,
            },
        };
        let settled = !self.postgres_unsettled();
        let postgres = self
            .report
            .postgres
            .as_ref()
            .and_then(|report| report["state"].as_str())
            .map(str::to_owned);
        let todo = public(
            &self.report.codex_reapproval,
            &self.record_places(),
            TODO_LIMIT,
        );
        let Some(recorder) = self.record.as_mut() else {
            return;
        };
        recorder.quiet = false;
        let run = &mut recorder.record.run;
        // The run ended in PostgreSQL's step, so the server never moved.
        if run.step == step::POSTGRES
            && run.server == server::REPLACING
            && let Some(way) = recorder.record.way_back.take()
        {
            let back = settled && postgres.as_deref() == Some("restored");
            if settled && matches!(postgres.as_deref(), Some("recreated" | "restored")) {
                run.server = if back {
                    server::RESTORED
                } else {
                    server::ACCEPTED
                }
                .into();
            }
            recorder.record.way_back = if back {
                way.earlier.map(|earlier| *earlier)
            } else {
                Some(way.postgres_alone(run))
            };
        }
        run.outcome = Some(outcome_of(code.into(), attended_required, run).into());
        run.exit_code = Some(code.into());
        run.ended_at = Some(now());
        run.message = message;
        if !todo.is_empty() {
            run.todo = vec![json!({"code": "codex_hooks", "text": todo})];
        }
        self.record_save();
    }

    /// The updater that this run started has ended: closes the record `id` if
    /// that one could not. Under the lock that it borrowed.
    pub(super) fn record_close(&mut self, id: &str, code: i32, target: &str) {
        let found = self
            .record_paths()
            .and_then(|(path, _)| load(&path))
            .filter(|record| record.run.id == id);
        let record = match found {
            Some(record) => record,
            // A scheduled one that died before it replaced anything.
            None if self.o.unattended && !matches!(code, 0 | 3 | 4) => {
                self.o.handoff.run = Some(id.to_owned());
                self.record = None;
                self.record_begin();
                let Some(begun) = self.record.take() else {
                    return;
                };
                begun.record
            }
            None => return,
        };
        let warned = self.record.as_ref().is_some_and(|own| own.warned);
        self.record = Some(Recorder {
            record,
            back: None,
            replaced: false,
            warned,
            quiet: false,
        });
        self.record_with(|recorder| {
            let run = &mut recorder.record.run;
            run.outcome = Some(if code == 0 {
                outcome_of(code, false, run).into()
            } else {
                outcome::FAILED.into()
            });
            // The code that the parent ends with itself (`Update::adopt`).
            run.exit_code = Some(u8::try_from(code).unwrap_or(1).into());
            run.ended_at = Some(now());
            run.message = (code != 0).then(|| {
                format!(
                    "release {target}'s updater ended with exit {code} before it wrote down why"
                )
            });
        });
    }

    /// The ID of this run's record, for the updater that it starts.
    pub(super) fn record_id(&self) -> Option<&str> {
        self.record.as_ref().map(|own| own.record.run.id.as_str())
    }
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
