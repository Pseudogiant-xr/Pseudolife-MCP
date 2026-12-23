//! Every word a return prints once its journal exists, and the record of what
//! it changed. The code past that point (`past.rs`) holds no text: it names a
//! [`Cause`], and [`Progress`] adds what was changed and the way back.
//!
//! Text from the shared update helpers was written for a command that has
//! changed nothing yet. [`During`] is the only way such an error becomes a
//! [`Stop`], and it drops the text. There is no `From` conversion, so a bare
//! `?` on a shared helper does not compile there (see the assertions below).
use super::*;

/// What stopped a command. A closed list, so that no caller can hand in text.
#[derive(Debug)]
pub(super) enum Cause {
    // A call that failed. The words say only where the command stopped.
    InheritLock,
    CheckoutConfig,
    ReleaseConfig,
    WriteFrozen,
    FrozenConfig,
    ComposeUp,
    RemoveFrozen,
    FindDaemon,
    FindPostgres,
    InspectDaemon,
    RollbackImage,
    ReadAcceptance,
    ReadPreviousAcceptance,
    ReadRollbackOverlay,
    CheckoutSelection,
    ReleaseSelection,
    CompareDaemon,
    ReadBearer,
    WaitHealth,
    SaveJournal,
    Accept,
    RetireAcceptance,
    ClearJournal,
    // A check here that did not hold.
    DockerSilent,
    Record { path: PathBuf, fault: Fault },
    StaleReceipt,
    ReceiptId,
    PendingOther,
    RecordTooLarge,
    JournalAppeared,
    JournalGone,
    OtherAddress(String),
    CheckoutConfigChanged,
    ReleaseConfigChanged,
    ReleaseLabels,
    FrozenDefinitions,
    FrozenDaemon,
    RollbackOverlayPath,
    RollbackOverlay,
    RollbackActivation,
    RollbackTag,
    RollbackImageChanged,
    CandidateId,
    AcceptanceConflict,
    AcceptanceChanged,
    CheckoutSelectionChanged,
    PostgresChanged,
    NoDaemonListed,
    SeveralListed,
    SeveralWhilePending(Box<Several>),
    OtherDaemonListed,
    ContainerId,
    ContainerAbsent,
    NeitherDaemon,
    NotCheckout,
    NotRelease,
    ReleaseNotSelected,
    Stopped,
    StateUnreadable,
    HealthUnreadable,
    NotHealthy,
    SchemaMismatch,
    BankRead,
    BuildSource,
    BuildCommit,
    Unfinished,
}

#[derive(Debug)]
pub(super) enum Fault {
    Missing,
    Unreadable,
    Invalid,
}

/// Compose answered and listed several daemon containers.
#[derive(Debug)]
pub(super) struct Several {
    pub base: Vec<String>,
    pub source: String,
    pub image: String,
    pub activation: String,
}

/// How a cause is told.
enum Words {
    /// A call failed: only where the command stopped.
    During(&'static str),
    /// A check that did not hold.
    Says(&'static str),
    /// The same, with facts of the record.
    Facts(String),
}

impl std::fmt::Display for Cause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.words() {
            Words::During(doing) => write!(f, "Stopped while {doing}."),
            Words::Says(sentence) => f.write_str(sentence),
            Words::Facts(sentence) => f.write_str(&sentence),
        }
    }
}

impl Cause {
    fn words(&self) -> Words {
        use Words::{During, Facts, Says};
        match self {
            Self::InheritLock => During("keeping the update lock for Docker Compose"),
            Self::CheckoutConfig => During("reading the checkout's Compose configuration"),
            Self::ReleaseConfig => During("reading the release's Compose configuration"),
            Self::WriteFrozen => During("writing the temporary Compose file"),
            Self::FrozenConfig => During("checking the temporary Compose file with Docker Compose"),
            Self::ComposeUp => During("running Docker Compose to replace the daemon"),
            Self::RemoveFrozen => During("removing the temporary Compose file"),
            Self::FindDaemon => During("asking Docker Compose for the daemon container"),
            Self::FindPostgres => During("asking Docker Compose for the PostgreSQL container"),
            Self::InspectDaemon => During("reading the daemon container's details from Docker"),
            Self::RollbackImage => During("looking up the rollback image"),
            Self::ReadAcceptance => During("reading the accepted release selection"),
            Self::ReadPreviousAcceptance => During("reading the previous release selection"),
            Self::ReadRollbackOverlay => During("reading the rollback overlay"),
            Self::CheckoutSelection => During("checking the checkout's accepted selection"),
            Self::ReleaseSelection => During("checking the release's accepted selection"),
            Self::CompareDaemon => During("comparing the daemon with its Compose project"),
            Self::ReadBearer => During("reading the daemon's bearer setting"),
            Self::WaitHealth => During("waiting for the daemon to pass its health check"),
            Self::SaveJournal => During("saving the record of this switch"),
            Self::Accept => During("recording the release as accepted"),
            Self::RetireAcceptance => During("moving the accepted release selection aside"),
            Self::ClearJournal => During("removing the record of this switch"),
            Self::Record { path, fault } => Facts(format!(
                "Cannot read the return record at {}: {}.",
                path.display(),
                match fault {
                    Fault::Missing => "there is no such file",
                    Fault::Unreadable => "the file could not be read",
                    Fault::Invalid => "its contents are not valid",
                }
            )),
            Self::OtherAddress(recorded) => Facts(format!(
                "This switch was recorded for the daemon at {recorded}, and this command looked for it at another address."
            )),
            Self::SeveralWhilePending(found) => Facts(format!(
                "Docker Compose lists more than one daemon container for this project. List them with docker compose {} ps -a. Keep the source daemon {}. If the other one is stopped, has the image {} and carries the activation {}, it is a leftover replacement: remove only that container, without volumes.",
                display(&found.base),
                found.source,
                found.image,
                found.activation,
            )),
            Self::DockerSilent => {
                Says("Docker did not answer. Start Docker or restore access to it, then retry.")
            }
            Self::StaleReceipt => Says(
                "The running daemon is not the one this receipt switched to, and no switch is unfinished. There is nothing here to roll back with this receipt.",
            ),
            Self::ReceiptId => {
                Says("The receipt records a different activation from the one requested.")
            }
            Self::PendingOther => {
                Says("The unfinished switch is not the one this receipt belongs to.")
            }
            Self::RecordTooLarge => {
                Says("The record of this switch is larger than its size limit.")
            }
            Self::JournalAppeared => {
                Says("Another command recorded a switch while this one was preparing.")
            }
            Self::JournalGone => Says("The record of the unfinished switch disappeared."),
            Self::CheckoutConfigChanged => {
                Says("The checkout's Compose configuration differs from the recorded one.")
            }
            Self::ReleaseConfigChanged => Says("The release's Compose configuration changed."),
            Self::ReleaseLabels => Says("The recorded service has no readable labels."),
            Self::FrozenDefinitions => Says(
                "Docker Compose did not reproduce the project's volumes, networks, configs or secrets.",
            ),
            Self::FrozenDaemon => Says("Docker Compose did not reproduce the daemon's settings."),
            Self::RollbackOverlayPath => Says("The record names no rollback overlay."),
            Self::RollbackOverlay => Says("The rollback overlay is missing or was changed."),
            Self::RollbackActivation => {
                Says("The checkout's accepted selection does not match the recorded one.")
            }
            Self::RollbackTag => Says("The record names no rollback image."),
            Self::RollbackImageChanged => Says("The rollback tag names a different image."),
            Self::CandidateId => Says("The record holds no valid release activation."),
            Self::AcceptanceConflict => Says(
                "docker-compose.release-accepted.json holds a selection that this switch neither wrote nor replaced.",
            ),
            Self::AcceptanceChanged => Says("The accepted release selection changed."),
            Self::CheckoutSelectionChanged => Says("The checkout's accepted selection changed."),
            Self::PostgresChanged => Says("The PostgreSQL container changed."),
            Self::NoDaemonListed => {
                Says("Docker Compose lists no daemon container for this project.")
            }
            Self::SeveralListed => {
                Says("Docker Compose lists more than one daemon container for this project.")
            }
            Self::OtherDaemonListed => {
                Says("Docker Compose lists a different daemon container from the running one.")
            }
            Self::ContainerId => Says("Docker gave no ID for the daemon container."),
            Self::ContainerAbsent => Says("There is no daemon container."),
            Self::NeitherDaemon => Says(
                "The daemon is neither the recorded checkout daemon nor the recorded release daemon.",
            ),
            Self::NotCheckout => Says("The daemon is not the recorded checkout daemon."),
            Self::NotRelease => Says("The daemon is not the release daemon of this switch."),
            Self::ReleaseNotSelected => {
                Says("The accepted release selection is not the one this receipt records.")
            }
            Self::Stopped => Says("The daemon is stopped."),
            Self::StateUnreadable => Says("Docker did not say whether the daemon is running."),
            Self::HealthUnreadable => Says("The daemon's health could not be read."),
            Self::NotHealthy => Says("The daemon does not report that it is healthy."),
            Self::SchemaMismatch => {
                Says("The daemon reports a different bank schema from the recorded one.")
            }
            Self::BankRead => Says("An authenticated read of the bank failed."),
            Self::BuildSource => Says("The daemon does not report a release build."),
            Self::BuildCommit => {
                Says("The daemon does not report the commit that the release was published from.")
            }
            Self::Unfinished => Says("This command cannot finish the recorded switch."),
        }
    }

    /// The rollback runs this check too, so its command stops here as well.
    fn stops_rollback(&self) -> bool {
        matches!(
            self,
            Self::CheckoutConfig
                | Self::CheckoutConfigChanged
                | Self::DockerSilent
                | Self::RollbackOverlayPath
                | Self::ReadRollbackOverlay
                | Self::RollbackOverlay
                | Self::RollbackActivation
                | Self::RollbackTag
                | Self::RollbackImage
                | Self::RollbackImageChanged
                | Self::PendingOther
                | Self::NeitherDaemon
                | Self::NoDaemonListed
                | Self::SeveralListed
                | Self::SeveralWhilePending(_)
                | Self::OtherDaemonListed
        )
    }

    /// Another `update --check` completes this: either only the journal's
    /// removal is left, or the command was given another address.
    fn finishes_on_retry(&self) -> bool {
        matches!(self, Self::ClearJournal | Self::OtherAddress(_))
    }
}

/// An error of the code past the journal. Its fields are private and it has
/// no conversion from another error, so it can carry nobody else's text.
#[derive(Debug)]
pub(super) struct Stop {
    cause: Cause,
    exit_code: u8,
    attended_required: bool,
}

impl Stop {
    /// A check that did not hold.
    pub fn check(cause: Cause) -> Self {
        Self {
            cause,
            exit_code: 2,
            attended_required: false,
        }
    }

    /// The same exit status with another cause.
    pub fn because(self, cause: Cause) -> Self {
        Self { cause, ..self }
    }

    /// Names both containers when Compose listed several during a switch.
    pub fn several_while_pending(self, found: impl FnOnce() -> Several) -> Self {
        match self.cause {
            Cause::SeveralListed => self.because(Cause::SeveralWhilePending(Box::new(found()))),
            _ => self,
        }
    }

    /// Every failure of the switch after its journal exits 1.
    pub fn exiting_1(self) -> Self {
        Self {
            exit_code: 1,
            attended_required: false,
            ..self
        }
    }

    /// For the preparation, whose caller says that the switch did not start.
    pub fn before_switch(self) -> UpdateError {
        UpdateError {
            message: self.cause.to_string(),
            exit_code: self.exit_code,
            attended_required: self.attended_required,
        }
    }
}

/// The one crossing from the shared helpers: it keeps the exit status and
/// drops the text.
pub(super) trait During<T> {
    fn during(self, cause: Cause) -> std::result::Result<T, Stop>;
}

impl<T> During<T> for Result<T> {
    fn during(self, cause: Cause) -> std::result::Result<T, Stop> {
        self.map_err(|error| Stop {
            cause,
            exit_code: error.exit_code,
            attended_required: error.attended_required,
        })
    }
}

impl<T> During<T> for std::io::Result<T> {
    fn during(self, cause: Cause) -> std::result::Result<T, Stop> {
        self.map_err(|_| Stop {
            cause,
            exit_code: 1,
            attended_required: false,
        })
    }
}

/// Fails the build if `$from` converts into `$into`: two implementations
/// would then answer, and the inferred parameter is ambiguous.
macro_rules! assert_no_conversion {
    ($from:ty => $into:ty) => {
        const _: fn() = || {
            trait Ambiguous<A> {
                fn item() {}
            }
            impl<T: ?Sized> Ambiguous<()> for T {}
            struct Converts;
            impl<T: From<$from>> Ambiguous<Converts> for T {}
            let _ = <$into as Ambiguous<_>>::item;
        };
    };
}
assert_no_conversion!(UpdateError => Stop);
assert_no_conversion!(std::io::Error => Stop);
assert_no_conversion!(serde_json::Error => Stop);
assert_no_conversion!(String => Stop);
assert_no_conversion!(&'static str => Stop);
assert_no_conversion!(Box<dyn std::error::Error> => Stop);
// Leaving takes `Progress::report`, which says what was changed.
assert_no_conversion!(Stop => UpdateError);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Checkout,
    Release,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Write {
    Journal,
    Daemon(Side),
    Acceptance,
    RetireAcceptance,
    ClearJournal,
}

/// What this command has changed. Each write is a method that records itself
/// as attempted before it acts and as done once that is known, so a failure
/// during it is told as "may have been".
#[derive(Debug)]
pub(super) struct Progress {
    /// The journal was there when the command started.
    found: bool,
    /// The recovery check verified this daemon, its health and its bank.
    passed: Option<Side>,
    writes: Vec<(Write, bool)>,
    back: Option<WayBack>,
}

impl Progress {
    pub fn new() -> Self {
        Self {
            found: return_pending(),
            passed: None,
            writes: vec![],
            back: None,
        }
    }

    /// The record this command works from, used when no journal can be read.
    pub fn know(&mut self, record: &Return) {
        self.back = Some(WayBack::of(record));
    }

    fn attempt(&mut self, write: Write) {
        self.writes.push((write, false));
    }

    fn done(&mut self) {
        if let Some((_, done)) = self.writes.last_mut() {
            *done = true;
        }
    }

    pub fn journal(&mut self, bytes: &[u8]) -> std::result::Result<(), Stop> {
        self.attempt(Write::Journal);
        seams::write_atomic(&pending(), bytes).during(Cause::SaveJournal)?;
        self.done();
        Ok(())
    }

    /// Success here only means that Compose reported it. The daemon counts as
    /// replaced once [`Self::daemon_verified`] says who it is.
    pub fn compose_up(
        &mut self,
        u: &Update,
        side: Side,
        args: &[String],
        env: &Environment,
    ) -> std::result::Result<(), Stop> {
        self.attempt(Write::Daemon(side));
        if u.command(args, Some(env), 3600, false).0 != 0 {
            return Err(Stop::check(Cause::ComposeUp).exiting_1());
        }
        Ok(())
    }

    pub fn daemon_verified(&mut self) {
        for (write, done) in &mut self.writes {
            if matches!(write, Write::Daemon(_)) {
                *done = true;
            }
        }
    }

    pub fn daemon_passed(&mut self, side: Side) {
        self.passed = Some(side);
    }

    pub fn accept(&mut self, candidate: &Value) -> std::result::Result<(), Stop> {
        self.attempt(Write::Acceptance);
        engine::write_overlay(&engine::release_accepted(), candidate).during(Cause::Accept)?;
        self.done();
        Ok(())
    }

    pub fn retire_acceptance(&mut self) -> std::result::Result<(), Stop> {
        self.attempt(Write::RetireAcceptance);
        let accepted = engine::release_accepted();
        let aside = accepted.with_file_name(format!(
            "rolled-back-release-{}.json",
            uuid::Uuid::new_v4().simple()
        ));
        fs::rename(accepted, aside).during(Cause::RetireAcceptance)?;
        self.done();
        Ok(())
    }

    pub fn clear_journal(&mut self) -> std::result::Result<(), Stop> {
        self.attempt(Write::ClearJournal);
        fs::remove_file(pending()).during(Cause::ClearJournal)?;
        self.done();
        Ok(())
    }

    fn tried(&self, write: Write) -> bool {
        self.writes.iter().any(|(w, _)| *w == write)
    }

    fn tried_daemon(&self) -> bool {
        self.tried(Write::Daemon(Side::Checkout)) || self.tried(Write::Daemon(Side::Release))
    }

    /// What was changed, from the recorded writes and nothing else.
    fn changed(&self, version: Option<&str>) -> String {
        let mut said = Vec::new();
        for (write, done) in &self.writes {
            said.push(match (write, done) {
                // Its removal speaks for the journal too.
                (Write::Journal, _) if self.tried(Write::ClearJournal) => continue,
                (Write::Journal, true) => {
                    "The switch is recorded as unfinished, and other updates stop at that record until it is finished or rolled back."
                }
                (Write::Journal, false) => "The switch may have been recorded as unfinished.",
                (Write::Daemon(_), false) => {
                    "Docker Compose was asked to replace the daemon, so the daemon may have been replaced."
                }
                (Write::Daemon(Side::Release), true) => "The release daemon is in place.",
                (Write::Daemon(Side::Checkout), true) => "The checkout daemon is back in place.",
                (Write::Acceptance, false) => "The release may have been recorded as accepted.",
                (Write::Acceptance, true) => "The release is recorded as accepted.",
                (Write::RetireAcceptance, false) => {
                    "The accepted release selection may have been moved aside."
                }
                (Write::RetireAcceptance, true) => {
                    "The accepted release selection was moved aside."
                }
                (Write::ClearJournal, false) => {
                    "The record that marks the switch as unfinished may still be there."
                }
                (Write::ClearJournal, true) => {
                    "The record that marks the switch as unfinished was removed."
                }
            });
        }
        let mut said = if said.is_empty() {
            "This command changed nothing.".to_owned()
        } else {
            said.join(" ")
        };
        if self.found && !self.tried_daemon() {
            said.push_str(&match self.passed {
                Some(Side::Release) => " The release daemon is in place and passed its checks.".to_owned(),
                Some(Side::Checkout) => " The checkout daemon is in place and passed its checks.".to_owned(),
                None => format!(
                " An earlier switch{}, or its rollback, did not finish, so the daemon may be the old one or the new one.",
                version.map(|v| format!(" to release {v}")).unwrap_or_default()
            )});
        }
        said
    }

    /// The only way out: what stopped the command, what it changed, and the
    /// recorded command that goes back.
    pub fn report(&self, stop: Stop) -> Halted {
        let journal = Return::read(&pending()).ok().map(|r| WayBack::of(&r));
        let back = journal.as_ref().or(self.back.as_ref());
        let mut said = format!(
            "{} {}",
            stop.cause,
            self.changed(back.and_then(|b| b.version.as_deref()))
        );
        let mut commands = String::new();
        if matches!(&stop.cause, Cause::Record { path, .. } if *path == pending()) {
            // The rollback reads the same file and would stop here too.
            said.push_str(" Nothing can finish or undo that switch until this file can be read. Keep it: it stops other updates from running over an unfinished switch.");
        } else if let Some(back) = back.filter(|_| self.found || !self.writes.is_empty()) {
            if stop.cause.stops_rollback() {
                said.push_str(" The rollback makes the same check, so resolve this first.");
            }
            if stop.cause.finishes_on_retry() {
                commands = format!(
                    "\nto finish (this checks the daemon first):\n{}",
                    back.finish()
                );
            }
            commands.push_str(&format!("\nto roll back:\n{}", back.roll_back()));
        }
        Halted {
            said,
            commands,
            exit_code: stop.exit_code,
            attended_required: stop.attended_required,
        }
    }
}

/// A finished message whose commands stay last whatever is added to it.
pub(super) struct Halted {
    said: String,
    commands: String,
    exit_code: u8,
    attended_required: bool,
}

impl Halted {
    pub fn text(&self) -> String {
        format!("{}{}", self.said, self.commands)
    }

    /// `note` is the unattended log's own failure, if it could not be written.
    pub fn error(mut self, note: Option<String>) -> UpdateError {
        if let Some(note) = note {
            self.said.push('\n');
            self.said.push_str(&note);
        }
        UpdateError {
            message: self.text(),
            exit_code: self.exit_code,
            attended_required: self.attended_required,
        }
    }
}

/// What the recorded commands are made of.
#[derive(Debug)]
struct WayBack {
    program: Option<PathBuf>,
    id: String,
    endpoint: String,
    version: Option<String>,
}

impl WayBack {
    fn of(record: &Return) -> Self {
        let labels = &record.candidate["labels"];
        let id = labels[ACTIVATION_LABEL]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let tail = rollback_arguments(&id, &record.endpoint);
        Self {
            program: record
                .commands
                .first()
                .and_then(|line| line.strip_suffix(&tail))
                .and_then(unquoted),
            id,
            endpoint: without_user(&record.endpoint),
            version: labels[RELEASE_LABEL].as_str().map(str::to_owned),
        }
    }

    /// The recorded program, or the running one when that is gone: a runtime
    /// is pruned after later updates, and a checkout's build is cleaned.
    fn program(&self) -> PathBuf {
        self.program
            .clone()
            .filter(|program| program.is_file())
            .or_else(|| std::env::current_exe().ok())
            .unwrap_or_else(|| "pseudolife-mcp".into())
    }

    fn roll_back(&self) -> String {
        rollback_command(&self.program(), &self.id, &self.endpoint)
    }

    fn finish(&self) -> String {
        format!(
            "{} update --check --daemon-url {}",
            invocation(&self.program()),
            seams::quote(&self.endpoint)
        )
    }
}

fn invocation(program: &Path) -> String {
    // PowerShell runs a quoted path only after its call operator.
    let call = if cfg!(windows) { "& " } else { "" };
    format!("{call}{}", seams::quote(&program.to_string_lossy()))
}

fn rollback_arguments(id: &str, endpoint: &str) -> String {
    format!(
        " update --rollback-return {id} --daemon-url {}",
        seams::quote(endpoint)
    )
}

pub(super) fn rollback_command(program: &Path, id: &str, endpoint: &str) -> String {
    format!(
        "{}{}",
        invocation(program),
        rollback_arguments(id, endpoint)
    )
}

/// The path that [`invocation`] quoted.
fn unquoted(program: &str) -> Option<PathBuf> {
    let quoted = program.strip_prefix("& ").unwrap_or(program);
    let inner = quoted.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(
        if cfg!(windows) {
            inner.replace("''", "'")
        } else {
            inner.replace("'\"'\"'", "'")
        }
        .into(),
    )
}

/// `url` without a user part, which is never recorded, compared or printed.
pub(super) fn without_user(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_owned(),
    }
}

/// A refused lock while a switch is recorded. The ordinary words say that
/// nothing was changed, which reads as if no switch were in progress. A
/// rollback would be refused as well, so no command is given.
pub(in crate::cli::update) fn lock_refused(refusal: LockRefusal) -> UpdateError {
    if !return_pending() {
        return refusal.into();
    }
    UpdateError::usage(match refusal {
        // `unattended::busy` recognises a hold by how this begins.
        LockRefusal::Held(holder) => format!(
            "another pseudolife-mcp update is running (pid {holder}); this command changed nothing. Run it again when that one has ended"
        ),
        LockRefusal::Denied => "cannot take the update lock; this command changed nothing. A switch is recorded as unfinished, and nothing can finish or undo it until the lock can be taken".to_owned(),
    })
}

/// The installer's refusal while a switch is recorded.
pub(crate) fn refuse_install() -> Option<String> {
    if !return_pending() {
        return None;
    }
    Some(match Return::read(&pending()) {
        Ok(record) => format!(
            "A switch between a checkout and a published release is unfinished, so nothing was installed. Check it first. This finishes it if the daemon passes, and otherwise says how to go back:\n{}",
            WayBack::of(&record).finish()
        ),
        Err(stop) => format!(
            "A switch between a checkout and a published release is unfinished, so nothing was installed. {} Nothing can finish or undo it until this file can be read. Keep the file.",
            stop.cause
        ),
    })
}

#[cfg(test)]
#[path = "stop_tests.rs"]
mod tests;
