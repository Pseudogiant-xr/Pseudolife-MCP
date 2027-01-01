//! The transaction against a model of both hosts, with a fault injected
//! before or after every call it makes. After each call the model checks:
//!
//! - **I1:** the target never runs the moved bank while the source runs;
//! - **I2:** the source's fence lifts, and the source starts, only while
//!   the target is stopped and gated (or never held the moved bank);
//! - no dump is taken while the source daemon runs.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::engine::{self, Artifact, Dump, Hosts, Marker, Plan, Unfinished};
use super::protocol::{Answer, Op, Request, State};
use super::record::{Ending, Phase, Record};

const ID: &str = "20261114-080000-abcdef01";
const BANK: &str = "75d0c7a836eb6af5";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// The user interrupts just before this call.
    Interrupt,
    /// The call never takes effect and its answer is lost.
    LostBefore,
    /// The call takes effect and its answer is lost.
    LostAfter,
    /// The call is refused (a target `ok: false`, a local error).
    Refused,
    /// The record cannot be written at this call.
    SaveFails,
    /// The move's process dies at this call: nothing after it has effect.
    Killed,
    /// A target operation whose answer is lost and whose effect lands three
    /// calls later (its ssh died; the helper ran on), unless the move was
    /// aborted on the target first.
    Late,
}

const FAULTS: [Fault; 7] = [
    Fault::Interrupt,
    Fault::LostBefore,
    Fault::LostAfter,
    Fault::Refused,
    Fault::SaveFails,
    Fault::Killed,
    Fault::Late,
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Bank {
    /// The target's own fresh bank.
    Empty,
    /// The restored copy of the source's bank, with `extra` rows written
    /// on the target while it served and one warm-up search row per start
    /// (`warmups`), which a daemon writes on its own.
    Clone {
        extra: i64,
        warmups: i64,
        /// Rows changed in place (no count moves).
        in_place: i64,
    },
    /// A restore cut short after its drop: no identity, not the moved bank.
    Partial,
    /// Some other bank, put there by hand.
    Other,
}

impl Bank {
    fn fingerprint(&self) -> Option<&'static str> {
        match self {
            Bank::Clone { .. } => Some(BANK),
            Bank::Other => Some("0123456789abcdef"),
            Bank::Empty | Bank::Partial => None,
        }
    }
}

/// Both hosts' state.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hostsides {
    source_running: bool,
    source_policy: String,
    schedule: bool,
    fenced: bool,
    read_only: bool,
    moved: bool,
    target_running: bool,
    target_policy: String,
    target_timer: bool,
    carries_identities: bool,
    exposure_owned: bool,
    exposure_pending: bool,
    gated: bool,
    bank: Bank,
    claim: Option<String>,
    /// The move whose forward steps are refused on the target (the helper
    /// keeps the abort in that move's own folder).
    aborted: Option<String>,
    received: Vec<String>,
    clients: String,
    /// This host's scheduler backs the bank up every day.
    backup_job: bool,
    /// What each restore's safety backup kept of the bank it replaced:
    /// never lost.
    kept: Vec<Bank>,
    /// The helper's `give-back.json`: "", "begun" or "done".
    give_back_mark: String,
    /// This move's first restore over the target's own bank began.
    forward_began: bool,
    /// Writes the target's own bank took after it was given back.
    own_writes: i64,
    /// The source's `/data/moved.json` is there but names no move.
    marker_garbage: bool,
}

impl Hostsides {
    fn start() -> Self {
        Self {
            source_running: true,
            source_policy: "unless-stopped".into(),
            schedule: true,
            fenced: false,
            read_only: false,
            moved: false,
            target_running: true,
            target_policy: "unless-stopped".into(),
            target_timer: true,
            carries_identities: false,
            exposure_owned: false,
            exposure_pending: false,
            gated: false,
            bank: Bank::Empty,
            claim: None,
            aborted: None,
            received: Vec::new(),
            clients: "http://127.0.0.1:8765".into(),
            backup_job: true,
            kept: Vec::new(),
            give_back_mark: String::new(),
            forward_began: false,
            own_writes: 0,
            marker_garbage: false,
        }
    }

    /// The target daemon runs the moved bank.
    fn target_serves_clone(&self) -> bool {
        self.target_running && matches!(self.bank, Bank::Clone { .. })
    }

    /// The target holds the moved bank, and nothing keeps it from starting.
    fn target_may_start_clone(&self) -> bool {
        matches!(self.bank, Bank::Clone { .. }) && (self.target_running || !self.gated)
    }
}

struct Model {
    hosts: Hostsides,
    exposure_fixture: Option<(
        super::exposure::tests::Folder,
        super::exposure::tests::Fixture,
    )>,
    /// The call to fault, counted from 1, and how.
    fault: Option<(usize, Fault)>,
    /// Calls that take this fault every time they run, by name, from call
    /// `always_from` on.
    always: Vec<(&'static str, Fault)>,
    always_from: usize,
    calls: usize,
    dead: bool,
    interrupted: bool,
    /// A write lands on the target each time it is started ungated.
    target_takes_writes: bool,
    /// An update in place (no row count moves) lands each start.
    target_writes_in_place: bool,
    /// The source daemon exits as soon as it is started.
    source_crashes: bool,
    /// `--target-url` answers with the moved bank whatever the target does.
    health_lies: bool,
    /// The command `connect` names when re-pointing the clients fails.
    connect_names: Option<String>,
    /// The target daemon exits right after it is started.
    target_crashes: bool,
    /// A Docker restart on both hosts after every call.
    docker_restarts: bool,
    /// Target operations, by name, that answer "busy" (another operation
    /// holds the target's update lock) this many times first.
    busy: Vec<(&'static str, usize)>,
    /// The source's `/health` names another bank.
    source_serves: Option<String>,
    /// The move's restore drops the target's bank, then fails.
    restore_drops_then_fails: bool,
    /// The next `give-back` is cut short after its drop (its ssh lost).
    give_back_cut_short: bool,
    /// At this call someone starts the gated bank by hand and writes to it.
    hand_write_at: Option<usize>,
    /// ...and then stops it and puts its gate back: only the counters show it.
    hand_write_quiet: bool,
    /// Rows the source took since the last rollback: a new restore brings
    /// them, so its copy no longer matches the reading that rollback kept.
    source_grew: i64,
    /// The target's Docker does not answer: its state reads blank but for
    /// the claim, which is a file.
    docker_silent: bool,
    /// Target operations, by name, whose link is lost this many times first.
    lost: Vec<(&'static str, usize)>,
    record: Option<Record>,
    /// A late effect: the call it lands at, and the request.
    pending: Option<(usize, Request)>,
    violations: Vec<String>,
    log: Vec<String>,
}

impl Model {
    fn new() -> Self {
        Self {
            hosts: Hostsides::start(),
            exposure_fixture: None,
            fault: None,
            always: Vec::new(),
            always_from: 0,
            calls: 0,
            dead: false,
            interrupted: false,
            target_takes_writes: false,
            target_writes_in_place: false,
            source_crashes: false,
            health_lies: false,
            connect_names: None,
            target_crashes: false,
            docker_restarts: false,
            busy: Vec::new(),
            source_serves: None,
            restore_drops_then_fails: false,
            give_back_cut_short: false,
            hand_write_at: None,
            hand_write_quiet: false,
            source_grew: 0,
            docker_silent: false,
            lost: Vec::new(),
            record: None,
            pending: None,
            violations: Vec::new(),
            log: Vec::new(),
        }
    }

    /// Counts a call and answers which fault, if any, it takes.
    fn enter(&mut self, what: &str) -> Option<Fault> {
        self.calls += 1;
        if let Some((at, request)) = self.pending.take() {
            if at <= self.calls {
                self.log.push(format!(
                    "{}: (late) target {}",
                    self.calls,
                    request.op.name()
                ));
                self.apply(&request);
                self.leave("a late target step");
            } else {
                self.pending = Some((at, request));
            }
        }
        self.log.push(format!("{}: {what}", self.calls));
        if self.hand_write_at == Some(self.calls) {
            let h = &mut self.hosts;
            if let Bank::Clone { in_place, .. } = &mut h.bank {
                *in_place += 1;
                h.gated = self.hand_write_quiet;
                h.target_running = !self.hand_write_quiet;
            }
        }
        if self.dead {
            return Some(Fault::Killed);
        }
        if let Some((_, fault)) = self
            .always
            .iter()
            .find(|(name, _)| *name == what && self.calls >= self.always_from)
        {
            return Some(*fault);
        }
        match self.fault {
            Some((at, fault)) if at == self.calls => {
                if fault == Fault::Killed {
                    self.dead = true;
                }
                if fault == Fault::Interrupt {
                    self.interrupted = true;
                    return None;
                }
                Some(fault)
            }
            _ => None,
        }
    }

    /// After every call: a Docker restart if modelled, then the invariants.
    fn leave(&mut self, what: &str) {
        if self.docker_restarts {
            let h = &mut self.hosts;
            if h.source_policy == "always" && !h.moved {
                // A daemon against a fenced database cannot serve; it runs
                // only in the sense that its container is up.
                h.source_running = true;
            }
            if h.target_policy == "always" && !h.gated {
                h.target_running = true;
            }
        }
        let h = &self.hosts;
        if h.source_running && !h.fenced && h.target_serves_clone() {
            self.violations
                .push(format!("I1 broken after {}: {what}", self.calls));
        }
    }

    /// I2, checked before the fence lifts or the source starts.
    fn check_i2(&mut self, what: &str) {
        if self.hosts.target_may_start_clone() {
            self.violations.push(format!(
                "I2 broken at {}: {what} while the target may run the moved bank",
                self.calls
            ));
        }
    }

    fn local(
        &mut self,
        what: &str,
        effect: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        let fault = self.enter(what);
        let result = match fault {
            Some(Fault::Killed) => Err("the process is gone".to_owned()),
            Some(Fault::LostBefore | Fault::Refused | Fault::Late) => Err(format!("{what} failed")),
            Some(Fault::LostAfter) => effect(self).and(Err(format!("{what} timed out"))),
            _ => effect(self),
        };
        self.leave(what);
        result
    }

    fn state(&self) -> State {
        let h = &self.hosts;
        if self.docker_silent {
            return State {
                folder: format!("/home/dev/.pseudolife-mcp/moves/{ID}"),
                claim: h.claim.clone(),
                update_timer: "enabled".into(),
                ..State::default()
            };
        }
        let counts = match h.bank {
            Bank::Clone { extra, warmups, .. } => BTreeMap::from([
                ("public.entries".to_owned(), 3 + extra),
                ("public.meta".to_owned(), 6),
                ("public.retrieval_events".to_owned(), 2 + warmups),
            ]),
            _ => BTreeMap::new(),
        };
        // A daemon's own warm-up rows are not user data.
        let user_counts = match h.bank {
            Bank::Clone { extra, .. } => BTreeMap::from([
                ("public.entries".to_owned(), 3 + extra),
                ("public.meta".to_owned(), 6),
                ("public.retrieval_events".to_owned(), 2),
            ]),
            _ => BTreeMap::new(),
        };
        State {
            daemon_id: None,
            running: Some(h.target_running),
            gated: Some(h.gated),
            restart_policy: h.target_policy.clone(),
            bank: h.bank.fingerprint().map(str::to_owned),
            empty: Some(h.bank == Bank::Empty),
            counts,
            user_counts,
            mutations: Some(match h.bank {
                Bank::Clone {
                    extra, in_place, ..
                } => BTreeMap::from([("entries".to_owned(), 3 + extra + in_place)]),
                _ => BTreeMap::new(),
            }),
            folder: format!("/home/dev/.pseudolife-mcp/moves/{ID}"),
            folder_bytes: Some(3 << 20),
            claim: h.claim.clone(),
            update_timer: if h.target_timer {
                "enabled"
            } else {
                "disabled"
            }
            .into(),
        }
    }

    fn apply(&mut self, request: &Request) -> Answer {
        let mut answer = Answer {
            protocol: 2,
            ok: true,
            ..Answer::default()
        };
        let op = &request.op;
        if op.changes()
            && !matches!(op, Op::Claim { .. } | Op::Release | Op::Abort)
            && self.hosts.claim.as_deref() != Some(request.move_id.as_str())
        {
            answer.ok = false;
            answer.error = "the target's claim does not name this move".into();
            return answer;
        }
        let resumes = matches!(op, Op::Claim { resume: true, .. });
        if op.changes()
            && !request.rollback
            && !resumes
            && !matches!(op, Op::Abort)
            && self.hosts.aborted.as_deref() == Some(request.move_id.as_str())
        {
            answer.ok = false;
            answer.error = "the move is being rolled back on its source".into();
            return answer;
        }
        let h = &mut self.hosts;
        match op {
            Op::Claim { resume, .. } => match &h.claim {
                Some(other) if *other != request.move_id => {
                    answer.ok = false;
                    answer.error = format!("move {other} holds the target");
                }
                _ => {
                    h.claim = Some(request.move_id.clone());
                    if *resume && h.aborted.as_deref() == Some(request.move_id.as_str()) {
                        h.aborted = None;
                    }
                }
            },
            Op::State { .. } | Op::Check { .. } | Op::CarryCheck { .. } | Op::Snapshot => {}
            Op::CarryApply { .. } => {
                assert!(h.gated && !h.target_running && h.fenced);
                h.carries_identities = true;
            }
            Op::CarryVerify { .. } => assert!(h.carries_identities && h.target_serves_clone()),
            Op::CarryUndo => {
                assert!(request.rollback && !h.target_running && h.fenced);
                h.carries_identities = false;
            }
            Op::ExposeTarget { port } => {
                assert!(h.target_serves_clone() && h.fenced);
                let result = match &mut self.exposure_fixture {
                    Some((folder, fixture)) => super::exposure::create(fixture, &folder.0, *port),
                    None => Ok(format!("http://100.64.0.7:{port}")),
                };
                match result {
                    Ok(url) => {
                        h.exposure_owned = true;
                        answer.exposure_url = Some(url);
                    }
                    Err(why) => {
                        answer.ok = false;
                        answer.error = why;
                    }
                }
            }
            Op::CheckExposureReceipt { port } => {
                if let Some((folder, _)) = &self.exposure_fixture
                    && let Err(why) =
                        super::exposure::check_release_receipt(&folder.0, *port, h.claim.is_none())
                {
                    answer.ok = false;
                    answer.error = why;
                }
            }
            Op::UndoExposure { port } => {
                assert!(request.rollback && h.aborted.as_deref() == Some(request.move_id.as_str()));
                let result = match &mut self.exposure_fixture {
                    _ if h.exposure_pending => {
                        Err("the fixture exposure receipt is pending".into())
                    }
                    Some((folder, fixture)) => super::exposure::undo(fixture, &folder.0, *port),
                    None => Ok(()),
                };
                match result {
                    Ok(()) => h.exposure_owned = false,
                    Err(why) => {
                        answer.ok = false;
                        answer.error = why;
                    }
                }
            }
            Op::TimerPause => h.target_timer = false,
            Op::TimerResume => h.target_timer = true,
            Op::PolicyNo => {
                answer.policy = h.target_policy.clone();
                h.target_policy = "no".into();
            }
            Op::PolicySet { policy } => h.target_policy = policy.clone(),
            Op::Receive { name, .. } => h.received.push(name.clone()),
            Op::Stop => h.target_running = false,
            Op::Start => {
                if h.gated {
                    answer.ok = false;
                    answer.error = "the daemon refused to start: /data/move.json".into();
                } else {
                    h.target_running = true;
                }
            }
            Op::Gate => h.gated = true,
            // The target's own bank only: never while it holds the moved one.
            Op::Ungate => {
                if matches!(h.bank, Bank::Clone { .. }) {
                    answer.ok = false;
                    answer.error =
                        "the target reads the moved bank, so /data/move.json stays".into();
                } else {
                    h.gated = false;
                }
            }
            Op::GiveBack => {
                let mark = super::ops::GiveBackMark {
                    phase: h.give_back_mark.clone(),
                    ..Default::default()
                };
                let files = vec![
                    "safety_memory.sql.gz".to_owned(),
                    "safety_state.tgz".to_owned(),
                ];
                match super::ops::give_back_next(
                    &mark,
                    h.bank.fingerprint(),
                    BANK,
                    Some(h.target_running),
                    Some(h.gated),
                    (h.forward_began, None),
                ) {
                    super::ops::Next::Done => answer.kept = files,
                    super::ops::Next::Untouched => h.give_back_mark = "done".into(),
                    super::ops::Next::Restore => {
                        // The restore's safety backup keeps the bank it
                        // replaces first.
                        h.give_back_mark = "begun".into();
                        h.kept.push(h.bank.clone());
                        if self.give_back_cut_short {
                            self.give_back_cut_short = false;
                            h.bank = Bank::Partial;
                            answer.ok = false;
                            answer.restore_dropped = true;
                            answer.error = "the restore was cut short".into();
                        } else {
                            h.bank = Bank::Empty;
                            h.give_back_mark = "done".into();
                            h.own_writes = 0;
                            answer.kept = files;
                        }
                    }
                    super::ops::Next::Refuse(why) => {
                        answer.ok = false;
                        answer.restore_dropped = !h.give_back_mark.is_empty();
                        answer.error = why;
                    }
                }
            }
            Op::StartGated => {
                h.gated = false;
                h.target_running = !self.target_crashes;
                if let Bank::Clone {
                    extra,
                    warmups,
                    in_place,
                } = &mut h.bank
                {
                    // Every start writes its warm-up search row.
                    *warmups += 1;
                    if self.target_takes_writes {
                        *extra += 1;
                    }
                    if self.target_writes_in_place {
                        *in_place += 1;
                    }
                }
            }
            Op::Restore => {
                h.forward_began = true;
                h.kept.push(h.bank.clone());
                if self.restore_drops_then_fails {
                    h.bank = Bank::Partial;
                    answer.ok = false;
                    answer.restore_dropped = true;
                    answer.error = "restore exited 1: the disk filled".into();
                } else {
                    h.bank = Bank::Clone {
                        extra: self.source_grew,
                        warmups: 0,
                        in_place: self.source_grew,
                    }
                }
            }
            Op::Abort => h.aborted = Some(request.move_id.clone()),
            Op::Release => {
                if h.claim.as_deref() == Some(request.move_id.as_str()) {
                    h.claim = None;
                }
            }
        }
        answer.state = Some(self.state());
        answer
    }
}

impl Hosts for Model {
    fn source_stop(&mut self) -> Result<(), String> {
        self.local("source stop", |m| {
            m.hosts.source_running = false;
            Ok(())
        })
    }
    fn source_start(&mut self) -> Result<(), String> {
        self.check_i2("source start");
        // `docker start` succeeds even when the daemon then exits at once
        // (its moved.json, a crash): only a later reading tells.
        self.local("source start", |m| {
            m.hosts.source_running = !m.hosts.moved && !m.source_crashes;
            Ok(())
        })
    }
    fn source_running(&mut self) -> Option<bool> {
        let fault = self.enter("source running?");
        self.leave("source running?");
        match fault {
            Some(_) => None,
            None => Some(self.hosts.source_running),
        }
    }
    fn source_healthy(&mut self, _wait: Duration) -> bool {
        self.hosts.source_running && !self.hosts.fenced && !self.hosts.moved
    }
    fn source_bank(&mut self) -> Option<String> {
        (self.hosts.source_running && !self.hosts.fenced && !self.hosts.moved).then(|| {
            self.source_serves
                .clone()
                .unwrap_or_else(|| BANK.to_owned())
        })
    }
    fn source_policy(&mut self, policy: &str) -> Result<(), String> {
        let policy = policy.to_owned();
        self.local("source policy", move |m| {
            m.hosts.source_policy = policy;
            Ok(())
        })
    }
    fn schedule(&mut self, enable: bool) -> Result<(), String> {
        self.local("schedule", move |m| {
            m.hosts.schedule = enable;
            Ok(())
        })
    }
    fn read_only(&mut self, on: bool) -> Result<(), String> {
        self.local("read only", move |m| {
            m.hosts.read_only = on;
            Ok(())
        })
    }
    fn dump(&mut self, dir: &Path) -> Result<Dump, String> {
        if !self.hosts.read_only && !self.dead {
            self.violations.push(format!(
                "a dump was taken while new sessions could write ({})",
                self.calls
            ));
        }
        if self.hosts.source_running && !self.dead {
            self.violations.push(format!(
                "a dump was taken while the source daemon ran ({})",
                self.calls
            ));
        }
        let path = dir.join("pseudolife_memory.sql.gz");
        self.local("dump", |_| Ok(()))?;
        Ok(Dump {
            path,
            sha256: "d".repeat(64),
            bytes: 100,
            counts: BTreeMap::from([
                ("public.entries".into(), 3),
                ("public.meta".into(), 6),
                ("public.retrieval_events".into(), 2),
            ]),
        })
    }
    fn fence(&mut self, on: bool) -> Result<(), String> {
        if !on {
            self.check_i2("fence lift");
        }
        self.local("fence", move |m| {
            m.hosts.fenced = on;
            Ok(())
        })
    }
    fn archive(&mut self, dir: &Path) -> Result<Artifact, String> {
        self.local("archive", |_| Ok(()))?;
        Ok(Artifact {
            path: dir.join("pseudolife_state.tgz"),
            sha256: "a".repeat(64),
            bytes: 10,
        })
    }
    fn write_file(&mut self, path: &Path, _bytes: &[u8]) -> Result<Artifact, String> {
        self.local("write file", |_| Ok(()))?;
        Ok(Artifact {
            path: path.to_path_buf(),
            sha256: "m".repeat(64),
            bytes: 1,
        })
    }
    fn moved_marker(&mut self) -> Result<Marker, String> {
        let fault = self.enter("moved marker");
        self.leave("moved marker");
        match fault {
            Some(_) => Err("docker could not be asked".into()),
            None if self.hosts.marker_garbage => Ok(Marker::NamesNone),
            None if self.hosts.moved => Ok(Marker::Names(ID.to_owned())),
            None => Ok(Marker::Absent),
        }
    }
    fn moved(&mut self, body: Option<&str>) -> Result<(), String> {
        let on = body.is_some();
        self.local("moved.json", move |m| {
            m.hosts.moved = on;
            if !on {
                m.hosts.marker_garbage = false;
            }
            Ok(())
        })
    }
    fn target(&mut self, request: &Request, _payload: Option<&Path>) -> Result<Answer, String> {
        let what = format!("target {}", request.op.name());
        if let Some((_, left)) = self
            .lost
            .iter_mut()
            .find(|(name, left)| *name == what && *left > 0)
        {
            *left -= 1;
            self.calls += 1;
            self.log.push(format!("{}: {what} (lost)", self.calls));
            return Err("ssh lost the link".to_owned());
        }
        if let Some((_, left)) = self
            .busy
            .iter_mut()
            .find(|(name, left)| *name == what && *left > 0)
        {
            *left -= 1;
            self.calls += 1;
            self.log.push(format!("{}: {what} (busy)", self.calls));
            return Ok(Answer {
                protocol: 2,
                ok: false,
                busy: true,
                error: "another update holds the target's update lock".into(),
                ..Answer::default()
            });
        }
        let fault = self.enter(&what);
        if matches!(request.op, Op::ExposeTarget { .. })
            && matches!(fault, Some(Fault::Killed | Fault::Refused))
        {
            self.hosts.exposure_pending = true;
        }
        let result = match fault {
            Some(Fault::Killed) => Err("the process is gone".to_owned()),
            Some(Fault::LostBefore) => Err("ssh lost the link".to_owned()),
            Some(Fault::LostAfter) => {
                self.apply(request);
                Err("ssh lost the link".to_owned())
            }
            Some(Fault::Late) => {
                self.pending = Some((self.calls + 3, request.clone()));
                Err("ssh lost the link".to_owned())
            }
            Some(Fault::Refused) => Ok(Answer {
                protocol: 2,
                ok: false,
                error: "refused by the model".into(),
                state: Some(self.state()),
                ..Answer::default()
            }),
            _ => Ok(self.apply(request)),
        };
        self.leave(&what);
        result
    }
    fn target_health(&mut self, _url: &str) -> Option<Value> {
        let fault = self.enter("target health");
        self.leave("target health");
        // Another daemon of the same bank at the URL answers as if it were the
        // target, whatever the target itself does.
        if self.health_lies && fault.is_none() {
            return Some(json!({"status": "ok", "ready": true, "auth": true, "bank": BANK}));
        }
        if fault.is_some() || !self.hosts.target_serves_clone() || self.hosts.gated {
            return None;
        }
        Some(json!({"status": "ok", "ready": true, "auth": true, "bank": BANK}))
    }
    fn retire_backup(&mut self) -> Result<(), String> {
        self.local("retire backup", |m| {
            m.hosts.backup_job = false;
            Ok(())
        })
    }
    fn repoint(&mut self, url: &str) -> Result<Vec<String>, Unfinished> {
        let url = url.to_owned();
        self.local("repoint", move |m| {
            m.hosts.clients = url;
            Ok(())
        })
        .map(|()| Vec::new())
        .map_err(|why| Unfinished {
            command: self.connect_names.clone(),
            why,
        })
    }
    fn save(&mut self, record: &Record) -> Result<(), String> {
        let fault = self.enter("save");
        match fault {
            Some(Fault::SaveFails) => Err("cannot write the move record".into()),
            Some(Fault::Killed) => Err("the process is gone".into()),
            _ => {
                self.record = Some(record.clone());
                Ok(())
            }
        }
    }
    fn interrupted(&mut self) -> bool {
        self.interrupted
    }
    fn now(&mut self) -> String {
        "2026-11-14T08:00:00Z".into()
    }
    fn sleep(&mut self, _pause: Duration) {}
    fn say(&mut self, line: &str) {
        self.log.push(line.to_owned());
    }
}

fn plan() -> Plan {
    Plan {
        identities: None,
        resume_baseline: None,
        original_target_running: true,
        to: "dev@target".into(),
        source: super::probe::Facts {
            pg: "pseudolife-mcp-postgres".into(),
            daemon: "pseudolife-mcp-daemon".into(),
            db: "pseudolife_memory".into(),
            user: "pseudolife".into(),
            port: 5432,
            image: "pseudolife-daemon:test".into(),
            ..Default::default()
        },
        target_image: "pseudolife-daemon:test".into(),
        target_pins: None,
        expose_port: None,
        target_files: Default::default(),
        target_url: "http://100.64.0.2:8765".into(),
        work_dir: String::new(),
        source_bank: BANK.into(),
        source_policy: "unless-stopped".into(),
        schedule_enabled: true,
        schedule_enable: "systemctl --user enable --now pseudolife-update.timer".into(),
        target_policy: "unless-stopped".into(),
        target_timer_enabled: true,
        target_running: true,
        local_dir: PathBuf::from("/home/u/.pseudolife-mcp/moves").join(ID),
        resume: false,
    }
}

fn run(model: &mut Model) -> engine::Outcome {
    engine::execute(model, &plan(), ID)
}

#[test]
fn carried_identities_recover_after_a_kill_or_lost_reply_at_the_new_steps() {
    let move_plan = Plan {
        identities: Some((
            super::carry::fixture(),
            super::carry::TargetPins::from_facts(&super::probe::Facts {
                daemon_id: "1".repeat(64),
                pg_id: "2".repeat(64),
                compose_project: "fixture".into(),
                pg_compose_project: "fixture".into(),
                ..super::probe::Facts::default()
            })
            .unwrap(),
        )),
        ..plan()
    };
    let mut success = Model::new();
    let outcome = engine::execute(&mut success, &move_plan, ID);
    assert_eq!(outcome.code, engine::EXIT_OK);
    assert!(success.hosts.carries_identities);
    assert!(!outcome.message.contains("test-fixture-bearer"));
    assert!(
        !serde_json::to_string(success.record.as_ref().unwrap())
            .unwrap()
            .contains("test-fixture-bearer")
    );
    for step in [
        "target carry-apply",
        "target start-gated",
        "target carry-verify",
    ] {
        let call = success
            .log
            .iter()
            .find_map(|line| {
                let (n, name) = line.split_once(": ")?;
                (name == step).then(|| n.parse().unwrap())
            })
            .expect("step was exercised");
        for fault in [
            Fault::Interrupt,
            Fault::Killed,
            Fault::LostBefore,
            Fault::LostAfter,
            Fault::Late,
            Fault::Refused,
        ] {
            let mut model = Model::new();
            model.fault = Some((call, fault));
            let _ = engine::execute(&mut model, &move_plan, ID);
            let mut recovery = later(&model);
            let record = model.record.expect("move saved a record before this step");
            let _ = engine::roll_back(&mut recovery, record);
            assert!(recovery.violations.is_empty(), "{step}, {fault:?}");
            assert!(
                recovery.hosts.source_running
                    && !recovery.hosts.target_running
                    && recovery.hosts.gated,
                "{step}, {fault:?}"
            );
            assert!(!recovery.hosts.carries_identities, "{step}, {fault:?}");
        }
    }

    let verify = success
        .log
        .iter()
        .find_map(|line| line.strip_suffix(": target carry-verify"))
        .expect("verification was exercised")
        .parse()
        .unwrap();
    let mut model = Model::new();
    model.fault = Some((verify, Fault::LostAfter));
    model.lost.push(("target carry-undo", 1));
    let _ = engine::execute(&mut model, &move_plan, ID);
    assert!(model.hosts.fenced && !model.hosts.source_running);
    assert!(model.violations.is_empty());
    let mut recovery = later(&model);
    let _ = engine::roll_back(&mut recovery, model.record.unwrap());
    assert!(recovery.hosts.source_running && !recovery.hosts.target_running);
    assert!(recovery.hosts.gated && !recovery.hosts.carries_identities);
    assert!(recovery.violations.is_empty());
}

#[test]
fn a_lost_exposure_reply_rolls_back_the_transfer_without_leaving_the_owned_forward() {
    let exposed = Plan {
        target_url: String::new(),
        expose_port: Some(8765),
        ..plan()
    };
    let mut success = Model::new();
    let result = engine::execute(&mut success, &exposed, ID);
    assert_eq!(result.code, engine::EXIT_OK, "{result:?}");
    assert!(success.hosts.exposure_owned);
    assert_eq!(success.hosts.clients, "http://100.64.0.7:8765");
    assert!(!success.hosts.backup_job, "nothing is left here to back up");
    let call = success
        .log
        .iter()
        .find_map(|line| line.strip_suffix(": target expose-target"))
        .unwrap()
        .parse()
        .unwrap();
    for fault in [
        Fault::LostBefore,
        Fault::LostAfter,
        Fault::Killed,
        Fault::Refused,
    ] {
        let mut model = Model::new();
        model.fault = Some((call, fault));
        let _ = engine::execute(&mut model, &exposed, ID);
        let mut recovery = later(&model);
        let outcome = engine::roll_back(&mut recovery, model.record.unwrap());
        if matches!(fault, Fault::Killed | Fault::Refused) {
            assert_eq!(outcome.code, engine::EXIT_INCOMPLETE, "{fault:?}");
            assert!(recovery.hosts.exposure_pending);
        }
        assert!(!recovery.hosts.exposure_owned, "{fault:?}");
        assert!(
            recovery.hosts.source_running && !recovery.hosts.target_running,
            "{fault:?}"
        );
        assert!(recovery.violations.is_empty(), "{:?}", recovery.violations);
    }

    use super::exposure::tests::{Fixture, Folder};
    let mut clean = Model::new();
    clean.exposure_fixture = Some((Folder::new(), Fixture::with_clean_refusal()));
    let outcome = engine::execute(&mut clean, &exposed, ID);
    assert_eq!(outcome.code, engine::EXIT_ROLLED_BACK, "{outcome:?}");
    assert!(clean.hosts.source_running && !clean.hosts.target_running);
    assert!(!clean.hosts.exposure_pending && !clean.hosts.exposure_owned);
    assert!(clean.violations.is_empty());
}

#[test]
fn manual_rollback_uses_target_pins_and_guides_replacement_postgres_recovery() {
    let pg = "3".repeat(64);
    let target_daemon = "4".repeat(64);
    let mut record = Record {
        target: "target".into(),
        target_pins: Some(super::carry::TargetPins {
            daemon: target_daemon.clone(),
            postgres: "5".repeat(64),
            ..Default::default()
        }),
        source: super::probe::Facts {
            pg_id: pg.clone(),
            pg_sources: vec!["original-pg-volume".into()],
            pg_compose_project: "original-source".into(),
            port: 5439,
            ..super::probe::Facts::default()
        },
        ..Record::default()
    };
    record.flags.target_quiesced = true;
    record.flags.fenced = true;
    record.rollback.push(super::record::Undo {
        step: "lift the source database's fence".into(),
        ok: false,
        detail: String::new(),
    });
    let commands = engine::manual_rollback(&record).join("\n");
    assert!(commands.contains(&format!("ssh target docker start {target_daemon}")));
    assert!(commands.contains("original-pg-volume"));
    assert!(
        commands.contains(
            "docker exec <verified-source-postgres-id> psql -h /var/run/postgresql -p 5439"
        )
    );
    assert!(!commands.contains(&format!("docker exec {pg}")));
    record.flags.identities_applied = true;
    record.rollback.push(super::record::Undo {
        step: "restore the target's original identity settings".into(),
        ok: true,
        detail: String::new(),
    });
    let commands = engine::manual_rollback(&record).join("\n");
    assert!(commands.contains("carry.json (pins.daemon)"));
    assert!(commands.contains("ssh target docker start <verified-target-daemon-id>"));
    assert!(commands.contains("Fill in the verified container ID before running:"));
    record.verified_target_daemon = Some("6".repeat(64));
    let commands = engine::manual_rollback(&record).join("\n");
    assert!(commands.contains(&format!("ssh target docker start {}", "6".repeat(64))));
    assert!(!commands.contains("<verified-target-daemon-id>"));
}

#[test]
fn manual_rollback_withholds_source_recovery_until_target_settings_are_restored() {
    let mut record = Record {
        move_id: "20261120-000000-aabbccdd".into(),
        target: "target".into(),
        remote_folder: "~/move files/fixture".into(),
        ..Record::default()
    };
    record.flags.identities_applied = true;
    record.flags.target_restored = true;
    record.flags.fenced = true;
    record.flags.read_only = true;
    record.flags.source_stopped = true;
    let instructions = engine::manual_rollback(&record).join("\n");
    assert!(instructions.contains("move --rollback 20261120-000000-aabbccdd"));
    assert!(instructions.contains(
        "pseudolife-mcp move-target recovery-commands '~/move files/fixture/carry.json'"
    ));
    assert!(instructions.contains("target and its moved copy are permanently retired"));
    assert!(!instructions.lines().any(|line| line.starts_with("docker ")));
    assert!(
        instructions.lines().any(|line| line
            .starts_with("After verifying the target is stopped and gated or permanently retired")
            && line.contains("ALLOW_CONNECTIONS true"))
    );
    record.rollback.push(super::record::Undo {
        step: "restore the target's original identity settings".into(),
        ok: true,
        detail: String::new(),
    });
    let instructions = engine::manual_rollback(&record).join("\n");
    assert!(instructions.contains("ALLOW_CONNECTIONS true"));
    assert!(instructions.contains("docker start"));
}

/// The calls a move with no fault makes.
fn clean_calls() -> usize {
    let mut model = Model::new();
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 0, "{outcome:?}");
    model.calls
}

#[test]
fn a_move_without_faults_moves_the_bank() {
    let mut model = Model::new();
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 0, "{outcome:?}\n{:#?}", model.log);
    let h = &model.hosts;
    assert!(model.violations.is_empty(), "{:?}", model.violations);
    assert!(!h.source_running && h.moved && h.fenced);
    assert!(h.target_serves_clone() && !h.gated);
    assert_eq!(h.target_policy, "unless-stopped");
    assert!(h.target_timer);
    assert_eq!(h.claim, None);
    assert_eq!(h.clients, "http://100.64.0.2:8765");
    // This host's schedule and the source's policy stay as the move left
    // them: the source must never start again.
    assert!(!h.schedule);
    assert_eq!(h.source_policy, "no");
    let record = model.record.unwrap();
    assert!(record.committed);
    assert_eq!(record.phase, Phase::Complete);
}

/// After a run that did not commit: the source serves again (exit 1), or
/// nothing changed (exit 4), or exit 6 says the four facts in order.
fn judge(model: &Model, outcome: &engine::Outcome, label: &str) {
    assert!(
        model.violations.is_empty(),
        "{label}: {:?}\n{:#?}",
        model.violations,
        model.log
    );
    let committed = model.record.as_ref().is_some_and(|r| r.committed);
    let h = &model.hosts;
    match outcome.code {
        0 | 5 => assert!(committed && h.moved, "{label}: {outcome:?}"),
        1 => {
            assert!(!committed, "{label}");
            assert!(
                h.source_running && !h.fenced && !h.read_only && !h.moved,
                "{label}: exit 1 but the source does not serve: {h:?}\n{outcome:?}"
            );
            assert!(!h.target_may_start_clone(), "{label}: {h:?}");
            assert_eq!(h.source_policy, "unless-stopped", "{label}");
            assert!(h.schedule && h.target_timer, "{label}: {h:?}");
        }
        4 => assert_eq!(*h, Hostsides::start(), "{label}: exit 4 changed something"),
        6 => {
            let at = |needle: &str| {
                outcome
                    .message
                    .find(needle)
                    .unwrap_or_else(|| panic!("{label}: no {needle:?} in {}", outcome.message))
            };
            assert!(at("running now:") < at("served:"), "{label}");
            assert!(at("served:") < at("data:"), "{label}");
            assert!(at("data:") < at("next:"), "{label}");
            let kept = model.record.as_ref().is_some_and(|r| {
                r.phase == Phase::RolledBack
                    && (r.unresolved.is_some() || r.parked_writes.is_some())
            });
            if kept {
                // Finished: the source serves, and the gated bank waits for
                // a release.
                assert!(h.source_running && !h.fenced, "{label}: {h:?}");
                assert!(!h.target_may_start_clone(), "{label}: {h:?}");
                assert!(
                    outcome.message.contains("move --release-target"),
                    "{label}: {}",
                    outcome.message
                );
            } else {
                assert!(outcome.message.contains("move --rollback"), "{label}");
            }
        }
        code => panic!("{label}: unexpected exit {code}: {outcome:?}"),
    }
}

#[test]
fn a_fault_at_any_call_keeps_both_invariants_and_leaves_a_true_answer() {
    let calls = clean_calls();
    for at in 1..=calls {
        for fault in FAULTS {
            let mut model = Model::new();
            model.fault = Some((at, fault));
            let outcome = run(&mut model);
            let label = format!("{fault:?} at call {at}");
            if fault == Fault::Killed {
                // Nothing ran after the kill; the rollback is checked below.
                assert!(
                    model.violations.is_empty(),
                    "{label}: {:?}",
                    model.violations
                );
                continue;
            }
            judge(&model, &outcome, &label);
        }
    }
}

#[test]
fn after_a_kill_at_any_call_move_rollback_from_the_record_restores_service() {
    let calls = clean_calls();
    for at in 1..=calls {
        let mut model = Model::new();
        model.fault = Some((at, Fault::Killed));
        run(&mut model);
        let label = format!("killed at call {at}");
        let Some(record) = model.record.clone() else {
            // Killed before the first record: nothing was changed.
            assert_eq!(model.hosts, Hostsides::start(), "{label}");
            continue;
        };
        // A later `move --rollback <id>`, in a new process.
        let mut after = Model::new();
        after.hosts = model.hosts.clone();
        let outcome = engine::roll_back(&mut after, record.clone());
        if record.committed {
            // Killed past its commit point: the answer names what is left.
            if record.follow_ups.is_empty() {
                assert_eq!(outcome.code, 4, "{label}: {outcome:?}");
            } else {
                assert_eq!(outcome.code, 5, "{label}: {outcome:?}");
                for line in &record.follow_ups {
                    assert!(
                        outcome.message.contains(line.as_str()),
                        "{label}: {outcome:?}"
                    );
                }
            }
            assert!(after.hosts.moved, "{label}");
            continue;
        }
        let label = format!("{label}, then --rollback");
        // Killed after moved.json reached the source but before the record
        // said so: the move passed its commit point and is finished, never
        // rolled back.
        if model.hosts.moved {
            assert_eq!(outcome.code, 5, "{label}: {outcome:?}");
            assert!(
                after.hosts.moved && !after.hosts.source_running,
                "{label}: {:?}",
                after.hosts
            );
            assert!(
                after.hosts.target_serves_clone(),
                "{label}: {:?}",
                after.hosts
            );
            assert!(
                after.record.as_ref().is_some_and(|r| r.committed),
                "{label}"
            );
            continue;
        }
        let unresolved = after
            .record
            .as_ref()
            .is_some_and(|r| r.phase == Phase::RolledBack && r.unresolved.is_some());
        assert!(
            matches!(outcome.code, 0 | 1) || (outcome.code == 6 && unresolved),
            "{label}: {outcome:?}\n{:#?}",
            after.log
        );
        if outcome.code == 1 || record.flags.source_stopped {
            assert!(
                after.hosts.source_running && !after.hosts.fenced,
                "{label}: {:?}",
                after.hosts
            );
        }
        assert!(
            after.violations.is_empty(),
            "{label}: {:?}",
            after.violations
        );
        assert!(
            !after.hosts.target_may_start_clone(),
            "{label}: {:?}",
            after.hosts
        );
    }
}

#[test]
fn a_rollback_with_a_fault_at_any_of_its_calls_keeps_both_invariants() {
    // Every point the forward run can fail at, then every fault in the
    // rollback that follows.
    let calls = clean_calls();
    for at in 1..=calls {
        let mut first = Model::new();
        first.fault = Some((at, Fault::Killed));
        run(&mut first);
        let Some(record) = first.record.clone() else {
            continue;
        };
        if record.committed {
            continue;
        }
        let mut probe = Model::new();
        probe.hosts = first.hosts.clone();
        engine::roll_back(&mut probe, record.clone());
        for back_at in 1..=probe.calls {
            for fault in [
                Fault::LostBefore,
                Fault::LostAfter,
                Fault::Refused,
                Fault::SaveFails,
            ] {
                let mut model = Model::new();
                model.hosts = first.hosts.clone();
                model.fault = Some((back_at, fault));
                let outcome = engine::roll_back(&mut model, record.clone());
                let label = format!("killed at {at}, then {fault:?} at rollback call {back_at}");
                assert!(
                    model.violations.is_empty(),
                    "{label}: {:?}",
                    model.violations
                );
                assert!(
                    matches!(outcome.code, 0 | 1 | 5 | 6),
                    "{label}: {outcome:?}"
                );
                if outcome.code == 5 {
                    // Only a move whose moved.json is in place finishes.
                    assert!(model.hosts.moved && !model.hosts.source_running, "{label}");
                }
                if outcome.code == 1 {
                    assert!(model.hosts.source_running && !model.hosts.fenced, "{label}");
                }
                if outcome.code == 6 {
                    assert!(outcome.message.contains("running now:"), "{label}");
                }
            }
        }
    }
}

#[test]
fn writes_the_target_took_before_a_rollback_are_named_and_exit_6() {
    let mut model = Model::new();
    model.target_takes_writes = true;
    // Interrupt while waiting for the target's identity: it has served.
    let health_call = call_of("target health");
    model.fault = Some((health_call, Fault::Interrupt));
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 6, "{outcome:?}");
    assert!(
        outcome.message.contains("public.entries"),
        "{}",
        outcome.message
    );
    assert!(
        outcome.message.contains("nothing was deleted"),
        "{}",
        outcome.message
    );
    let h = &model.hosts;
    assert!(h.source_running && !h.fenced, "{h:?}");
    assert!(!h.target_running && h.gated, "{h:?}");
    assert!(model.record.unwrap().parked_writes.is_some());
}

#[test]
fn a_second_move_into_a_claimed_target_is_refused_before_any_change() {
    let mut model = Model::new();
    model.hosts.claim = Some("20261114-070000-00000000".into());
    let before = model.hosts.clone();
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 4, "{outcome:?}");
    assert!(
        outcome.message.contains("20261114-070000-00000000"),
        "{}",
        outcome.message
    );
    assert_eq!(model.hosts, before);
}

#[test]
fn a_docker_restart_after_any_call_never_starts_the_source_during_the_dump() {
    let calls = clean_calls();
    for at in 0..=calls {
        let mut model = Model::new();
        model.hosts.source_policy = "always".into();
        model.docker_restarts = true;
        if at > 0 {
            model.fault = Some((at, Fault::Refused));
        }
        let mut plan = plan();
        plan.source_policy = "always".into();
        let outcome = engine::execute(&mut model, &plan, ID);
        assert!(
            model.violations.is_empty(),
            "fault at {at}: {:?}\n{outcome:?}",
            model.violations
        );
    }
}

#[test]
fn rollback_refuses_a_committed_record_and_closes_a_rolled_back_one() {
    let mut model = Model::new();
    run(&mut model);
    let committed = model.record.clone().unwrap();
    let mut again = Model::new();
    again.hosts = model.hosts.clone();
    let outcome = engine::roll_back(&mut again, committed);
    assert_eq!(outcome.code, 4);
    assert!(
        outcome.message.contains("not rolled back"),
        "{}",
        outcome.message
    );
    assert_eq!(again.hosts, model.hosts);

    let record = Record {
        phase: Phase::RolledBack,
        move_id: ID.into(),
        ..Record::default()
    };
    let mut model = Model::new();
    let outcome = engine::roll_back(&mut model, record);
    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert_eq!(model.calls, 0);
}

/// The call number of the first logged call ending in `what` in a clean run.
fn call_of(what: &str) -> usize {
    let mut probe = Model::new();
    run(&mut probe);
    probe
        .log
        .iter()
        .find(|l| {
            l.ends_with(what)
                && l.split(':')
                    .next()
                    .is_some_and(|n| n.parse::<usize>().is_ok())
        })
        .and_then(|l| l.split(':').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no call {what:?}"))
}

#[test]
fn an_interrupt_at_the_commit_point_waits_for_the_commit() {
    let mut model = Model::new();
    model.fault = Some((call_of("moved.json"), Fault::Interrupt));
    let outcome = run(&mut model);
    assert!(matches!(outcome.code, 0 | 5), "{outcome:?}");
    assert!(model.record.unwrap().committed);
    assert!(model.hosts.moved && model.hosts.target_serves_clone());
}

#[test]
fn writes_taken_after_a_lost_start_answer_are_still_named() {
    // The start ran and its answer was lost: the target may have served.
    let mut model = Model::new();
    model.target_takes_writes = true;
    model.fault = Some((call_of("target start-gated"), Fault::LostAfter));
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 6, "{outcome:?}");
    assert!(
        outcome.message.contains("public.entries"),
        "{}",
        outcome.message
    );
    assert!(model.hosts.source_running && !model.hosts.target_running && model.hosts.gated);
}

/// The four facts of an exit 6, in order.
fn assert_four_facts(outcome: &engine::Outcome, label: &str) {
    assert_eq!(outcome.code, 6, "{label}: {outcome:?}");
    let at = |needle: &str| {
        outcome
            .message
            .find(needle)
            .unwrap_or_else(|| panic!("{label}: no {needle:?} in {}", outcome.message))
    };
    assert!(at("running now:") < at("served:"), "{label}");
    assert!(at("served:") < at("data:"), "{label}");
    assert!(at("data:") < at("next:"), "{label}");
}

/// [`assert_four_facts`] for a rollback that is not finished: the next
/// command reruns it.
fn assert_unfinished(outcome: &engine::Outcome, label: &str) {
    assert_four_facts(outcome, label);
    assert!(
        outcome
            .message
            .contains(&format!("next: pseudolife-mcp move --rollback {ID}")),
        "{label}: {}",
        outcome.message
    );
    assert!(
        outcome.message.contains("The rollback is INCOMPLETE"),
        "{label}"
    );
}

/// A move that fails once the target has served (interrupted while it
/// waits for the target's identity).
fn failing_after_start(model: &mut Model) -> engine::Outcome {
    let health = call_of("target health");
    model.fault = Some((health, Fault::Interrupt));
    // The faults the test names start with the rollback.
    model.always_from = health;
    run(model)
}

#[test]
fn an_undo_that_fails_exits_6_with_the_four_facts() {
    // The fence lifts, and the source then cannot start.
    let mut model = Model::new();
    model.always = vec![("source start", Fault::Refused)];
    let outcome = failing_after_start(&mut model);
    assert_unfinished(&outcome, "source start fails");
    assert!(
        outcome.message.contains("running now: neither daemon"),
        "{}",
        outcome.message
    );
    assert!(
        outcome.message.contains("served: no"),
        "{}",
        outcome.message
    );
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn a_target_that_cannot_be_proved_stopped_exits_6_with_the_source_fenced() {
    let mut model = Model::new();
    model.always = vec![("target state", Fault::Refused)];
    let outcome = failing_after_start(&mut model);
    assert_unfinished(&outcome, "state refused");
    assert!(
        outcome.message.contains("could not be proved"),
        "{}",
        outcome.message
    );
    assert!(
        outcome
            .message
            .contains("data: this host's database (fenced)"),
        "{}",
        outcome.message
    );
    let h = &model.hosts;
    assert!(!h.source_running && h.fenced, "{h:?}");
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn a_link_lost_during_the_rollback_exits_6_and_keeps_the_source_down() {
    let mut model = Model::new();
    model.always = vec![
        ("target state", Fault::LostBefore),
        ("target stop", Fault::LostBefore),
    ];
    let outcome = failing_after_start(&mut model);
    assert_unfinished(&outcome, "link lost");
    assert!(
        outcome.message.contains("could not be read"),
        "{}",
        outcome.message
    );
    let h = &model.hosts;
    assert!(!h.source_running && h.fenced, "{h:?}");
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn row_counts_that_differ_exit_6_with_the_four_facts() {
    let mut model = Model::new();
    model.target_takes_writes = true;
    let outcome = failing_after_start(&mut model);
    assert_four_facts(&outcome, "parked writes");
    assert!(
        outcome
            .message
            .contains("served: yes, by this host's daemon"),
        "{}",
        outcome.message
    );
    assert!(
        outcome
            .message
            .contains("Rolled back: the source daemon runs again, but"),
        "{}",
        outcome.message
    );
    // Finished, not stuck: a rerun says so, and nothing blocks or resumes it.
    let record = model.record.clone().unwrap();
    assert_eq!(record.phase, Phase::RolledBack);
    assert!(!super::command::unfinished(&record));
    assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_none());
    let mut again = Model::new();
    again.hosts = model.hosts.clone();
    let rerun = engine::roll_back(&mut again, record);
    assert_eq!(rerun.code, 0, "{rerun:?}");
    assert!(
        rerun
            .message
            .contains("keeps writes it took while it served"),
        "{}",
        rerun.message
    );
    assert_eq!(again.calls, 0);
}

#[test]
fn a_daemons_own_warmup_rows_are_not_writes_the_target_took() {
    // Served, without any user write: only its warm-up row is new.
    let mut model = Model::new();
    let outcome = failing_after_start(&mut model);
    assert_eq!(outcome.code, 1, "{outcome:?}");
    let h = &model.hosts;
    assert!(h.source_running && !h.fenced, "{h:?}");
    assert!(matches!(h.bank, Bank::Clone { warmups: 1, .. }), "{h:?}");
}

#[test]
fn a_resumed_move_replaces_its_own_restored_bank_and_no_other() {
    // A move rolled back after its restore: the target keeps the restored
    // bank, gated, and the claim.
    let mut first = Model::new();
    first.fault = Some((call_of("target health"), Fault::Interrupt));
    let outcome = run(&mut first);
    assert_eq!(outcome.code, 1, "{outcome:?}");
    assert!(first.hosts.gated && matches!(first.hosts.bank, Bank::Clone { .. }));
    assert_eq!(first.hosts.claim.as_deref(), Some(ID));
    // A new move (a new ID) is refused by the claim before any change.
    let mut again = Model::new();
    again.hosts = first.hosts.clone();
    let before = again.hosts.clone();
    let outcome = engine::execute(&mut again, &plan(), "20261114-090000-00000001");
    assert_eq!(outcome.code, 4, "{outcome:?}");
    assert_eq!(again.hosts, before);
    // A resumed run that fails before its own restore keeps that bank
    // gated and claimed, so it can be resumed again.
    let mut failed = Model::new();
    failed.hosts = first.hosts.clone();
    failed.hosts.target_running = false;
    let mut plan_resume = plan();
    plan_resume.resume = true;
    plan_resume.target_running = false;
    plan_resume.resume_baseline = first.record.as_ref().and_then(|r| r.gated_baseline.clone());
    assert!(
        plan_resume.resume_baseline.is_some(),
        "the rollback keeps a reading of the gated bank"
    );
    // Refused after the claim, before this run's own restore.
    failed.always = vec![("target stop", Fault::Refused)];
    let outcome = engine::execute(&mut failed, &plan_resume, ID);
    assert!(matches!(outcome.code, 1 | 4), "{outcome:?}");
    assert_eq!(failed.hosts.claim.as_deref(), Some(ID));
    assert!(failed.hosts.gated && !failed.hosts.target_running);
    assert!(failed.violations.is_empty(), "{:?}", failed.violations);
    // With it, the move goes through.
    let mut resumed = Model::new();
    resumed.hosts = first.hosts.clone();
    resumed.hosts.target_running = false;
    let mut plan = plan();
    plan.resume = true;
    plan.target_running = false;
    plan.resume_baseline = plan_resume.resume_baseline.clone();
    let outcome = engine::execute(&mut resumed, &plan, ID);
    assert_eq!(
        outcome.code, 0,
        "{outcome:?}
{:#?}",
        resumed.log
    );
    assert!(resumed.hosts.target_serves_clone() && resumed.hosts.moved);
    assert!(resumed.violations.is_empty(), "{:?}", resumed.violations);
}

#[test]
fn the_report_names_both_hosts_files_and_the_exact_old_restart_policy_returns() {
    let mut model = Model::new();
    model.hosts.target_policy = "on-failure:5".into();
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        outcome.message.contains(&format!(
            "/home/dev/.pseudolife-mcp/moves/{ID} (3 MiB) on dev@target"
        )),
        "{}",
        outcome.message
    );
    assert!(
        outcome.message.contains("for you to remove"),
        "{}",
        outcome.message
    );
    assert_eq!(model.hosts.target_policy, "on-failure:5");
    // A rollback names them too.
    let mut model = Model::new();
    let outcome = failing_after_start(&mut model);
    assert_eq!(outcome.code, 1, "{outcome:?}");
    assert!(
        outcome.message.contains("for you to remove"),
        "{}",
        outcome.message
    );
}

#[test]
fn a_write_in_place_while_the_target_served_is_kept_and_never_resumed_over() {
    let mut model = Model::new();
    model.target_writes_in_place = true;
    let outcome = failing_after_start(&mut model);
    assert_four_facts(&outcome, "in place");
    assert!(
        outcome.message.contains("entries: 1 rows written in place"),
        "{}",
        outcome.message
    );
    let record = model.record.clone().unwrap();
    assert!(record.parked_writes.is_some());
    assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_none());
    assert!(model.hosts.source_running && !model.hosts.fenced && model.hosts.gated);
}

#[test]
fn a_source_that_starts_and_dies_is_not_reported_as_running_again() {
    let mut model = Model::new();
    model.source_crashes = true;
    let outcome = failing_after_start(&mut model);
    assert_unfinished(&outcome, "source crashes");
    assert!(
        outcome.message.contains("it started, then stopped"),
        "{}",
        outcome.message
    );
    assert!(!model.hosts.source_running);
}

#[test]
fn a_refused_resume_changes_nothing_and_stays_resumable() {
    // A move rolled back after its restore: the target keeps the gated
    // bank and this move's claim.
    let mut first = Model::new();
    first.fault = Some((call_of("target health"), Fault::Interrupt));
    assert_eq!(run(&mut first).code, 1);
    // Another move took the claim meanwhile: the resume is refused.
    let mut model = Model::new();
    model.hosts = first.hosts.clone();
    model.hosts.claim = Some("20261114-100000-00000002".into());
    let before = model.hosts.clone();
    let mut plan = plan();
    plan.resume = true;
    plan.target_running = false;
    let outcome = engine::execute(&mut model, &plan, ID);
    assert_eq!(outcome.code, 4, "{outcome:?}");
    assert_eq!(model.hosts, before);
    let record = model.record.unwrap();
    assert_eq!(record.phase, Phase::RolledBack);
    assert!(!super::command::unfinished(&record));
    assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_some());
}

#[test]
fn the_url_alone_never_commits_a_move_the_target_does_not_serve() {
    // The target starts and dies at once, and the URL reaches some other
    // daemon of the same bank: only the target's own reading tells.
    let mut model = Model::new();
    model.health_lies = true;
    model.target_crashes = true;
    let outcome = run(&mut model);
    assert!(!model.record.unwrap().committed, "{outcome:?}");
    assert!(!model.hosts.moved, "{outcome:?}");
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn a_docker_restart_after_any_call_never_starts_a_target_whose_policy_is_always() {
    // The target's own policy is `always`: a restart may start it only
    // while it is ungated, and the rollback puts that policy back.
    let calls = clean_calls();
    for at in 0..=calls {
        let mut model = Model::new();
        model.hosts.target_policy = "always".into();
        model.docker_restarts = true;
        if at > 0 {
            model.fault = Some((at, Fault::Refused));
        }
        let mut plan = plan();
        plan.target_policy = "always".into();
        let outcome = engine::execute(&mut model, &plan, ID);
        let label = format!("refused at call {at}");
        assert!(
            model.violations.is_empty(),
            "{label}: {:?}\n{outcome:?}",
            model.violations
        );
        let h = &model.hosts;
        match outcome.code {
            0 | 5 => assert!(h.moved && h.target_serves_clone(), "{label}: {h:?}"),
            1 => {
                assert!(h.source_running && !h.fenced, "{label}: {h:?}");
                assert!(!h.target_may_start_clone(), "{label}: {h:?}");
                assert_eq!(h.target_policy, "always", "{label}");
            }
            4 => assert_eq!(h.target_policy, "always", "{label}"),
            6 => assert!(!h.source_running || h.fenced, "{label}: {h:?}"),
            code => panic!("{label}: unexpected exit {code}: {outcome:?}"),
        }
    }
}

#[test]
fn a_record_that_cannot_be_saved_from_the_commit_on_never_undoes_the_move() {
    // Every record write fails from the commit's own call on (a full disk,
    // say): the move still finishes, and a later rollback from the record
    // left on disk reads the source's marker and keeps the move.
    let commit = call_of("moved.json");
    for from in commit - 1..=commit + 1 {
        let mut model = Model::new();
        model.always = vec![("save", Fault::SaveFails)];
        model.always_from = from;
        let outcome = run(&mut model);
        let label = format!("saves fail from call {from}");
        assert!(
            model.violations.is_empty(),
            "{label}: {:?}",
            model.violations
        );
        let Some(record) = model.record.clone() else {
            panic!("{label}: no record was ever saved");
        };
        if !model.hosts.moved {
            // The save before the commit failed, so the move stopped first.
            judge(&model, &outcome, &label);
            continue;
        }
        assert_eq!(outcome.code, 5, "{label}: {outcome:?}");
        assert!(model.hosts.target_serves_clone(), "{label}");
        let mut after = Model::new();
        after.hosts = model.hosts.clone();
        let back = engine::roll_back(&mut after, record);
        assert!(matches!(back.code, 4 | 5), "{label}: {back:?}");
        assert!(
            after.hosts.moved && !after.hosts.source_running,
            "{label}: {:?}",
            after.hosts
        );
        assert!(
            after.hosts.target_serves_clone(),
            "{label}: {:?}",
            after.hosts
        );
        assert!(
            after.violations.is_empty(),
            "{label}: {:?}",
            after.violations
        );
    }
}

/// A move whose target served and took a write, then rolled back: exit 6,
/// its writes parked in the gated bank.
fn parked_move() -> Model {
    let mut model = Model::new();
    model.target_takes_writes = true;
    let outcome = failing_after_start(&mut model);
    assert_eq!(outcome.code, 6, "{outcome:?}");
    assert!(model.record.as_ref().unwrap().parked_writes.is_some());
    model
}

#[test]
fn release_settles_the_exposure_receipt_before_returning_the_target_bank() {
    use super::exposure::{
        self,
        tests::{Fixture, Folder},
    };

    for (pending, corrupt) in [(false, false), (true, false), (false, true)] {
        let mut model = parked_move();
        let mut record = model.record.take().unwrap();
        record.expose_port = Some(8765);
        record.flags.exposure_started = true;
        let folder = Folder::new();
        let mut fixture = Fixture::default();
        fixture.lose_create_result = pending;
        assert_eq!(
            exposure::create(&mut fixture, &folder.0, 8765).is_err(),
            pending
        );
        if corrupt {
            std::fs::write(folder.0.join("exposure.json"), b"invalid receipt").unwrap();
        }
        model.exposure_fixture = Some((folder, fixture));
        let result = engine::release_target(&mut model, record);
        let (_, fixture) = model.exposure_fixture.as_ref().unwrap();
        if pending || corrupt {
            assert_eq!(result.code, engine::EXIT_INCOMPLETE, "{result:?}");
            assert!(model.hosts.gated && !model.hosts.target_running);
            assert!(fixture.url.is_some());
            assert!(
                !model
                    .log
                    .iter()
                    .any(|line| line.contains("target give-back"))
            );
        } else {
            assert_eq!(result.code, engine::EXIT_OK, "{result:?}");
            assert!(fixture.url.is_none());
            let settled = model
                .log
                .iter()
                .position(|line| line.ends_with("target undo-exposure"))
                .unwrap();
            let give_back = model
                .log
                .iter()
                .position(|line| line.ends_with("target give-back"))
                .unwrap();
            assert!(settled < give_back);
        }
    }
}

#[test]
fn release_closes_a_detached_move_with_a_settled_receipt() {
    use super::exposure::{
        self,
        tests::{Fixture, Folder},
    };

    for (receipt, cause) in [
        ("absent", None),
        ("removed", None),
        ("borrowed", None),
        ("owned", Some("records a forward owned by this move")),
        ("pending", Some("target exposure outcome is unknown")),
        ("unreadable", Some("could not be read")),
        ("malformed", Some("is unreadable JSON")),
        ("wrong port", Some("names a different port")),
        ("other claim", Some("records a forward owned by this move")),
        ("lost link", Some("ssh lost the link")),
    ] {
        let mut model = parked_move();
        let mut record = model.record.take().unwrap();
        let open_phase = record.phase;
        record.expose_port = Some(8765);
        record.flags.exposure_started = true;
        model.hosts.bank = Bank::Empty;
        model.hosts.claim = (receipt == "other claim").then(|| "other-move".into());
        model.hosts.gated = false;
        model.hosts.target_running = true;
        let folder = Folder::new();
        let mut fixture = Fixture::default();
        match receipt {
            "absent" => {}
            "unreadable" => std::fs::create_dir(folder.0.join("exposure.json")).unwrap(),
            "malformed" => std::fs::write(folder.0.join("exposure.json"), b"{").unwrap(),
            "wrong port" => std::fs::write(
                folder.0.join("exposure.json"),
                br#"{"port":8766,"ownership":"removed"}"#,
            )
            .unwrap(),
            "lost link" => model.lost.push(("target check-exposure-receipt", 1)),
            _ => {
                if receipt == "borrowed" {
                    fixture.url = Some("http://100.64.0.7:8765".into());
                }
                fixture.lose_create_result = receipt == "pending";
                assert_eq!(
                    exposure::create(&mut fixture, &folder.0, 8765).is_err(),
                    receipt == "pending"
                );
                if receipt == "removed" {
                    exposure::undo(&mut fixture, &folder.0, 8765).unwrap();
                }
            }
        }
        model.exposure_fixture = Some((folder, fixture));
        let before = model.hosts.clone();
        let result = engine::release_target(&mut model, record);
        if let Some(cause) = cause {
            assert_eq!(
                result.code,
                engine::EXIT_INCOMPLETE,
                "{receipt}: {result:?}"
            );
            assert_eq!(model.record.as_ref().unwrap().phase, open_phase);
            assert!(result.message.contains(cause), "{receipt}: {result:?}");
            assert!(result.message.contains("record.json.closed"));
            assert!(
                result
                    .message
                    .contains("without a source record tracking it")
            );
            assert!(!result.message.contains("Keep the target stopped and gated"));
            assert!(!result.message.contains("After the receipt is settled"));
            if matches!(receipt, "owned" | "pending") {
                assert!(result.message.contains("settle-exposure"));
            }
            if receipt == "other claim" {
                assert!(result.message.contains("Leave the forward in place"));
                assert!(!result.message.contains("expose off --port"));
            }
        } else {
            assert_eq!(result.code, engine::EXIT_OK, "{receipt}: {result:?}");
            assert_eq!(model.record.unwrap().phase, Phase::Released);
        }
        assert_eq!(model.hosts, before);
        assert!(
            model
                .log
                .iter()
                .any(|line| line.contains(": target check-exposure-receipt"))
        );
    }
}

#[test]
fn resume_keeps_exposure_cleanup_in_the_record_before_forward_steps() {
    let mut first = Model::new();
    first.fault = Some((call_of("target health"), Fault::Interrupt));
    assert_eq!(run(&mut first).code, engine::EXIT_ROLLED_BACK);
    let mut resumed = later(&first);
    resumed.hosts.exposure_owned = true;
    resumed.always.push(("target policy-no", Fault::Refused));
    let plan = Plan {
        resume: true,
        target_running: false,
        resume_baseline: first.record.unwrap().gated_baseline,
        expose_port: Some(8765),
        ..plan()
    };
    let result = engine::execute(&mut resumed, &plan, ID);
    assert!(!resumed.hosts.exposure_owned, "{result:?}");
    assert!(
        resumed
            .log
            .iter()
            .any(|line| line.ends_with("target undo-exposure"))
    );
}

/// A later run (a new process) on the same two hosts.
fn later(model: &Model) -> Model {
    let mut next = Model::new();
    next.hosts = model.hosts.clone();
    next
}

#[test]
fn a_resume_never_replaces_a_gated_bank_that_took_writes_since_its_rollback() {
    // Rolled back after its restore; the rollback kept its reading.
    let mut first = Model::new();
    first.fault = Some((call_of("target health"), Fault::Interrupt));
    assert_eq!(run(&mut first).code, 1);
    let record = first.record.clone().unwrap();
    assert!(record.gated_baseline.is_some());
    for (label, change) in [
        (
            "a write",
            (|h: &mut Hostsides| {
                if let Bank::Clone { extra, .. } = &mut h.bank {
                    *extra += 1;
                }
            }) as fn(&mut Hostsides),
        ),
        ("a write in place", |h: &mut Hostsides| {
            if let Bank::Clone { in_place, .. } = &mut h.bank {
                *in_place += 1;
            }
        }),
        ("the gate removed", |h: &mut Hostsides| h.gated = false),
    ] {
        let mut model = later(&first);
        // Someone started the gated bank by hand and it took a write.
        change(&mut model.hosts);
        let changed = model.hosts.bank.clone();
        let mut plan = plan();
        plan.resume = true;
        plan.target_running = false;
        plan.resume_baseline = record.gated_baseline.clone();
        let outcome = engine::execute(&mut model, &plan, ID);
        assert_eq!(outcome.code, 6, "{label}: {outcome:?}\n{:#?}", model.log);
        assert!(
            outcome.message.contains("--release-target"),
            "{label}: {}",
            outcome.message
        );
        // Not replaced, and never resumed over.
        assert_eq!(model.hosts.bank, changed, "{label}");
        let after = model.record.clone().unwrap();
        assert!(after.parked_writes.is_some(), "{label}");
        assert!(
            super::command::resumable(std::slice::from_ref(&after), &after.target).is_none(),
            "{label}"
        );
        assert!(model.hosts.source_running && !model.hosts.fenced, "{label}");
        assert!(
            model.violations.is_empty(),
            "{label}: {:?}",
            model.violations
        );
    }
    // Without a reading of the gated bank a resume cannot rule writes out.
    let mut model = later(&first);
    let mut plan = plan();
    plan.resume = true;
    plan.target_running = false;
    let before = model.hosts.bank.clone();
    let outcome = engine::execute(&mut model, &plan, ID);
    assert_eq!(outcome.code, 6, "{outcome:?}");
    assert_eq!(model.hosts.bank, before);
}

#[test]
fn release_target_gives_the_target_back_its_own_bank_and_keeps_the_moved_one() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    let mut model = later(&parked);
    let clone = model.hosts.bank.clone();
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 0, "{outcome:?}\n{:#?}", model.log);
    let h = &model.hosts;
    // Its own bank, ungated, running as before, and free.
    assert_eq!(h.bank, Bank::Empty);
    assert!(!h.gated && h.target_running && h.claim.is_none(), "{h:?}");
    // The moved bank, writes and all, is kept, and the answer names where.
    assert!(h.kept.contains(&clone), "{:?}", h.kept);
    for needle in [
        "safety_memory.sql.gz",
        "Your bank is this host's",
        "nothing was deleted",
    ] {
        assert!(
            outcome.message.contains(needle),
            "{needle}: {}",
            outcome.message
        );
    }
    let released = model.record.clone().unwrap();
    assert_eq!(released.phase, Phase::Released);
    assert_eq!(released.kept.len(), 2);
    assert!(!super::command::unfinished(&released));
    // A new move into that target now goes through.
    let mut fresh = later(&model);
    let outcome = engine::execute(&mut fresh, &plan(), "20261114-120000-00000003");
    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(fresh.violations.is_empty(), "{:?}", fresh.violations);
    // And a rerun has nothing to do.
    let mut again = later(&model);
    let outcome = engine::release_target(&mut again, released);
    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert_eq!(again.hosts, model.hosts);
}

#[test]
fn a_release_killed_at_any_call_is_finished_by_a_rerun_and_never_restores_twice() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    let mut probe = later(&parked);
    engine::release_target(&mut probe, record.clone());
    let calls = probe.calls;
    for at in 1..=calls {
        let mut model = later(&parked);
        model.fault = Some((at, Fault::Killed));
        engine::release_target(&mut model, record.clone());
        let label = format!("killed at call {at}");
        // The clone is never lost, and nothing lifts the gate over it.
        if !matches!(model.hosts.bank, Bank::Clone { .. }) {
            assert!(
                model
                    .hosts
                    .kept
                    .iter()
                    .any(|b| matches!(b, Bank::Clone { .. })),
                "{label}: {:?}",
                model.hosts
            );
        } else {
            assert!(model.hosts.gated, "{label}: {:?}", model.hosts);
        }
        // The target's own bank may have started and taken writes since.
        let given_back = model.hosts.give_back_mark == "done";
        let mut rerun = later(&model);
        if given_back {
            rerun.hosts.own_writes = 5;
        }
        let saved = model.record.clone().unwrap_or_else(|| record.clone());
        let outcome = engine::release_target(&mut rerun, saved);
        assert_eq!(outcome.code, 0, "{label}: {outcome:?}\n{:#?}", rerun.log);
        let h = &rerun.hosts;
        assert_eq!(h.bank, Bank::Empty, "{label}");
        assert!(
            h.kept.iter().any(|b| matches!(b, Bank::Clone { .. })) && h.claim.is_none() && !h.gated,
            "{label}: {h:?}"
        );
        if given_back {
            assert_eq!(
                h.own_writes, 5,
                "{label}: restored again over the given-back bank"
            );
        }
        assert!(
            rerun.violations.is_empty(),
            "{label}: {:?}",
            rerun.violations
        );
    }
}

#[test]
fn release_target_refuses_while_this_hosts_bank_is_not_served() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    let mut model = later(&parked);
    model.hosts.source_running = false;
    let before = model.hosts.clone();
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 4, "{outcome:?}");
    assert!(
        outcome.message.contains("your bank is this host's"),
        "{}",
        outcome.message
    );
    assert_eq!(model.hosts, before);
}

#[test]
fn release_target_refuses_a_target_that_does_not_hold_this_moves_bank() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    let mut model = later(&parked);
    // Someone gave the target another bank by hand.
    model.hosts.bank = Bank::Other;
    let kept = model.hosts.kept.clone();
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 4, "{outcome:?}");
    assert_eq!(model.hosts.kept, kept);
    assert_eq!(model.hosts.bank, Bank::Other);
    let after = model.record.unwrap();
    assert_eq!(after.phase, Phase::RolledBack);
    assert!(!super::command::unfinished(&after));
}

#[test]
fn every_answer_for_a_parked_move_names_the_way_out() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    let id = record.move_id.clone();
    // The rollback's own exit 6 and a later --rollback.
    let outcome = engine::answered_by_record(&record).unwrap();
    assert!(
        outcome
            .message
            .contains(&format!("move --release-target {id}")),
        "{}",
        outcome.message
    );
    // A later resume finds nothing to resume (the writes are parked).
    assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_none());
    // An unfinished release names itself.
    let mut releasing = record.clone();
    releasing.phase = Phase::Releasing;
    assert!(super::command::unfinished(&releasing));
    assert!(
        super::command::unfinished_refusal(&releasing).contains("--release-target"),
        "{}",
        super::command::unfinished_refusal(&releasing)
    );
}

#[test]
fn an_unreadable_moved_marker_is_no_commit_point_and_the_rollback_finishes() {
    // Killed while the commit marker was being written: the file is there
    // but names no move.
    let mut first = Model::new();
    first.fault = Some((call_of("moved.json"), Fault::Killed));
    run(&mut first);
    let record = first.record.clone().unwrap();
    assert!(record.flags.moved_written && !record.committed);
    let mut model = later(&first);
    model.hosts.moved = true;
    model.hosts.marker_garbage = true;
    let outcome = engine::roll_back(&mut model, record);
    assert_eq!(outcome.code, 1, "{outcome:?}\n{:#?}", model.log);
    assert!(model.hosts.source_running && !model.hosts.moved && !model.hosts.fenced);
    assert!(!model.hosts.target_may_start_clone(), "{:?}", model.hosts);
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn a_target_lock_held_for_a_while_is_waited_for_not_rolled_back() {
    let mut model = Model::new();
    model.busy = vec![("target receive", 3), ("target stop", 2)];
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 0, "{outcome:?}\n{:#?}", model.log);
    assert!(
        model
            .log
            .iter()
            .any(|l| l.contains("waiting for the target's update lock")),
        "{:#?}",
        model.log
    );
    // Held past the bound, the move rolls back.
    let mut model = Model::new();
    model.busy = vec![("target receive", usize::MAX)];
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 1, "{outcome:?}");
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn the_rollbacks_abort_waits_for_a_busy_target_lock() {
    let mut model = Model::new();
    model.busy = vec![("target abort", 3)];
    let outcome = failing_after_start(&mut model);
    assert_eq!(outcome.code, 1, "{outcome:?}\n{:#?}", model.log);
    assert!(
        model
            .log
            .iter()
            .any(|l| l.contains("waiting for the step still running")),
        "{:#?}",
        model.log
    );
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn an_abort_that_fails_for_good_keeps_the_source_down_and_fenced() {
    let mut model = Model::new();
    model.always = vec![("target abort", Fault::Refused)];
    let outcome = failing_after_start(&mut model);
    assert_unfinished(&outcome, "abort refused");
    let h = &model.hosts;
    assert!(!h.source_running && h.fenced, "{h:?}");
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn a_moves_folder_that_cannot_be_listed_is_not_read_as_no_records() {
    let home = std::env::temp_dir().join(format!("move-records-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(home.join(".pseudolife-mcp")).unwrap();
    // No moves folder: this host never moved a bank.
    let mut store = super::record::Files::under_home(&home);
    assert_eq!(super::command::records(&mut store), Ok(Vec::new()));
    // One that cannot be listed could hide an unfinished move.
    std::fs::write(home.join(".pseudolife-mcp").join("moves"), b"not a folder").unwrap();
    let mut store = super::record::Files::under_home(&home);
    let error = super::command::records(&mut store).unwrap_err();
    assert!(error.contains("cannot be listed"), "{error}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_move_killed_right_after_its_commit_names_what_it_left() {
    // Killed at the first step after the commit (the target's timer).
    let mut model = Model::new();
    let commit = call_of("moved.json");
    let after = model_calls_after(commit, "target timer-resume");
    model.fault = Some((after, Fault::Killed));
    run(&mut model);
    let record = model.record.clone().unwrap();
    assert!(record.committed, "{record:?}");
    let outcome = engine::answered_by_record(&record).unwrap();
    assert_eq!(outcome.code, 5, "{outcome:?}");
    for needle in [
        "systemctl --user enable --now pseudolife-update.timer",
        "docker update --restart=unless-stopped",
        "rm -f ~/.pseudolife-mcp/moves/claim.json",
        "pseudolife-mcp backup --unschedule",
        "pseudolife-mcp connect",
    ] {
        assert!(
            outcome.message.contains(needle),
            "{needle}: {}",
            outcome.message
        );
    }
}

/// What is left for this machine's clients is one command that works as it
/// stands: the one `connect` named, else one that says where the bank was.
#[test]
fn a_move_names_the_one_command_that_finishes_the_clients() {
    const OLD: &str = "http://127.0.0.1:8765";
    let named = "pseudolife-mcp connect http://target:8765 --read-code --client codex --yes";
    for connect_names in [Some(named.to_owned()), None] {
        let mut model = Model::new();
        model.fault = Some((call_of("repoint"), Fault::Refused));
        model.connect_names = connect_names.clone();
        let mut plan = plan();
        plan.source.health_url = OLD.into();
        let outcome = engine::execute(&mut model, &plan, ID);
        assert_eq!(outcome.code, 5, "{outcome:?}");
        let left = &model.record.unwrap().follow_ups;
        let wanted = connect_names.unwrap_or_else(|| {
            format!(
                "pseudolife-mcp connect {} --leaving {OLD} --only-leaving --yes",
                plan.target_url
            )
        });
        assert_eq!(left, &[format!("{wanted}   # repoint failed")]);
    }
}

#[test]
fn a_backup_job_that_stays_behind_is_named_with_its_command() {
    let mut model = Model::new();
    model.fault = Some((call_of("retire backup"), Fault::Refused));
    let outcome = engine::execute(&mut model, &plan(), ID);
    assert_eq!(outcome.code, 5, "{outcome:?}");
    assert_eq!(
        model.record.unwrap().follow_ups,
        ["pseudolife-mcp backup --unschedule   # retire backup failed"]
    );
}

/// The number of the first call named `what` after call `from`, in a move
/// with no fault.
fn model_calls_after(from: usize, what: &str) -> usize {
    let mut probe = Model::new();
    run(&mut probe);
    probe
        .log
        .iter()
        .filter_map(|l| {
            let (n, name) = l.split_once(": ")?;
            Some((n.parse::<usize>().ok()?, name))
        })
        .find(|(n, name)| *n > from && *name == what)
        .map(|(n, _)| n)
        .unwrap_or_else(|| panic!("no {what} after call {from}"))
}

#[test]
fn a_target_whose_restore_failed_after_its_drop_is_given_back_its_own_bank() {
    // The move's restore dropped the target's bank and then failed.
    let mut first = Model::new();
    first.restore_drops_then_fails = true;
    let outcome = run(&mut first);
    assert_eq!(outcome.code, 1, "{outcome:?}\n{:#?}", first.log);
    assert_eq!(first.hosts.bank, Bank::Partial);
    assert!(first.hosts.gated && first.hosts.claim.is_some());
    let record = first.record.clone().unwrap();
    assert!(record.flags.target_restored);
    let mut model = later(&first);
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 0, "{outcome:?}\n{:#?}", model.log);
    let h = &model.hosts;
    assert_eq!(h.bank, Bank::Empty);
    assert!(!h.gated && h.target_running && h.claim.is_none(), "{h:?}");
    // What the cut-short restore left is kept too.
    assert!(h.kept.contains(&Bank::Partial), "{:?}", h.kept);
}

#[test]
fn a_target_whose_restore_never_began_is_freed_without_a_restore() {
    // The restore's answer was lost before it ran: the target keeps its own
    // bank, gated and claimed.
    let mut first = Model::new();
    first.always = vec![("target restore", Fault::LostBefore)];
    let outcome = run(&mut first);
    // Whether the restore ran cannot be told: kept unresolved, released.
    assert_eq!(outcome.code, 6, "{outcome:?}");
    assert!(first.record.as_ref().unwrap().unresolved.is_some());
    assert_eq!(first.hosts.bank, Bank::Empty);
    assert!(first.hosts.gated && first.hosts.claim.is_some());
    let record = first.record.clone().unwrap();
    let mut model = later(&first);
    let kept = model.hosts.kept.clone();
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 0, "{outcome:?}\n{:#?}", model.log);
    let h = &model.hosts;
    assert_eq!(h.bank, Bank::Empty);
    assert_eq!(h.kept, kept, "nothing was restored");
    assert!(!h.gated && h.target_running && h.claim.is_none(), "{h:?}");
    assert!(
        outcome.message.contains("never replaced"),
        "{}",
        outcome.message
    );
}

#[test]
fn a_resumes_rollback_never_trusts_a_gated_bank_someone_started() {
    // Rolled back after its restore: the rollback kept its reading.
    let mut first = Model::new();
    first.fault = Some((call_of("target health"), Fault::Interrupt));
    assert_eq!(run(&mut first).code, 1);
    let baseline = first.record.clone().unwrap().gated_baseline;
    assert!(baseline.is_some());
    // The resume passes its checks, then someone starts the gated bank by
    // hand and writes to it before this run's own restore; the copy then
    // fails.
    let mut model = later(&first);
    let mut plan = plan();
    plan.resume = true;
    plan.target_running = false;
    plan.resume_baseline = baseline.clone();
    model.hand_write_at = Some(call_of("target receive"));
    model.always = vec![("target receive", Fault::Refused)];
    model.always_from = call_of("target receive");
    let outcome = engine::execute(&mut model, &plan, ID);
    assert_eq!(outcome.code, 6, "{outcome:?}\n{:#?}", model.log);
    assert!(
        outcome.message.contains("--release-target"),
        "{}",
        outcome.message
    );
    let record = model.record.clone().unwrap();
    assert!(record.parked_writes.is_some(), "{record:?}");
    // The old reading is not replaced by one taken after the write.
    assert_eq!(record.gated_baseline, baseline);
    assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_none());
    assert!(model.hosts.gated && !model.hosts.target_running);
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn a_give_back_cut_short_is_finished_by_a_rerun_with_both_copies_kept() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    let mut model = later(&parked);
    model.give_back_cut_short = true;
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 6, "{outcome:?}");
    assert!(
        outcome.message.contains("--release-target"),
        "{}",
        outcome.message
    );
    // If it keeps failing there, the way out on this host is named.
    for needle in [
        "restore the target's own bank failed (the restore was cut short)",
        "the last resort is on this host: rename",
        "record.json.closed",
    ] {
        assert!(
            outcome.message.contains(needle),
            "{needle}: {}",
            outcome.message
        );
    }
    assert_eq!(model.hosts.bank, Bank::Partial);
    let saved = model.record.clone().unwrap();
    assert_eq!(saved.phase, Phase::Releasing);
    let mut rerun = later(&model);
    let outcome = engine::release_target(&mut rerun, saved);
    assert_eq!(outcome.code, 0, "{outcome:?}\n{:#?}", rerun.log);
    let h = &rerun.hosts;
    assert_eq!(h.bank, Bank::Empty);
    assert!(
        h.kept.iter().any(|b| matches!(b, Bank::Clone { .. })),
        "{:?}",
        h.kept
    );
    assert!(h.claim.is_none() && !h.gated, "{h:?}");
}

#[test]
fn release_target_refuses_while_this_host_does_not_serve_its_own_bank() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    for (label, change) in [
        (
            "serving another bank",
            (|m: &mut Model| m.source_serves = Some("ffffffffffffffff".into())) as fn(&mut Model),
        ),
        ("fenced", |m: &mut Model| m.hosts.fenced = true),
    ] {
        let mut model = later(&parked);
        change(&mut model);
        let before = model.hosts.clone();
        let outcome = engine::release_target(&mut model, record.clone());
        assert_eq!(outcome.code, 4, "{label}: {outcome:?}");
        assert_eq!(model.hosts, before, "{label}");
    }
}

#[test]
fn the_parked_rollbacks_own_answer_names_the_way_out_and_keeps_the_targets_files() {
    let mut model = Model::new();
    model.target_takes_writes = true;
    let outcome = failing_after_start(&mut model);
    assert_eq!(outcome.code, 6, "{outcome:?}");
    let id = model.record.as_ref().unwrap().move_id.clone();
    assert!(
        outcome
            .message
            .contains(&format!("move --release-target {id}")),
        "{}",
        outcome.message
    );
    // A rollback that keeps the restored bank never tells the user to
    // remove the target's folder that --resume and --release-target need.
    let mut model = Model::new();
    model.fault = Some((call_of("target health"), Fault::Interrupt));
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 1, "{outcome:?}");
    assert!(
        outcome
            .message
            .contains("keep it until one of them has run"),
        "{}",
        outcome.message
    );
}

#[test]
fn a_resumes_rollback_finds_a_write_in_place_made_while_the_bank_was_gated() {
    let mut first = Model::new();
    first.fault = Some((call_of("target health"), Fault::Interrupt));
    assert_eq!(run(&mut first).code, 1);
    let baseline = first.record.clone().unwrap().gated_baseline;
    // Started, written to and stopped behind its gate again, by hand.
    let mut model = later(&first);
    let mut plan = plan();
    plan.resume = true;
    plan.target_running = false;
    plan.resume_baseline = baseline.clone();
    model.hand_write_at = Some(call_of("target receive"));
    model.hand_write_quiet = true;
    model.always = vec![("target receive", Fault::Refused)];
    model.always_from = call_of("target receive");
    let outcome = engine::execute(&mut model, &plan, ID);
    assert_eq!(outcome.code, 6, "{outcome:?}\n{:#?}", model.log);
    let record = model.record.clone().unwrap();
    assert!(record.parked_writes.is_some(), "{record:?}");
    assert_eq!(record.gated_baseline, baseline);
}

#[test]
fn a_release_after_a_failed_resume_starts_the_target_that_ran_before_the_move() {
    // Rolled back after its restore; then a resume that fails before its
    // own restore, run while the target was stopped behind its gate.
    let mut first = Model::new();
    first.fault = Some((call_of("target health"), Fault::Interrupt));
    assert_eq!(run(&mut first).code, 1);
    let mut resumed = later(&first);
    let mut plan = plan();
    plan.resume = true;
    plan.target_running = false;
    plan.original_target_running = first.record.as_ref().unwrap().target_was_running;
    plan.resume_baseline = first.record.as_ref().unwrap().gated_baseline.clone();
    resumed.always = vec![("target receive", Fault::Refused)];
    resumed.always_from = call_of("target receive");
    assert_eq!(engine::execute(&mut resumed, &plan, ID).code, 1);
    let record = resumed.record.clone().unwrap();
    assert!(record.target_was_running, "{record:?}");
    let mut model = later(&resumed);
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(model.hosts.target_running, "{:?}", model.hosts);
}

#[test]
fn the_restore_and_the_give_back_wait_for_a_busy_target_lock() {
    let mut model = Model::new();
    model.busy = vec![("target restore", 2)];
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 0, "{outcome:?}\n{:#?}", model.log);
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    let mut model = later(&parked);
    model.busy = vec![("target give-back", 2)];
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 0, "{outcome:?}\n{:#?}", model.log);
}

/// A move rolled back after its restore, and the plan that resumes it.
fn resumable_move() -> (Model, Plan) {
    let mut first = Model::new();
    first.fault = Some((call_of("target health"), Fault::Interrupt));
    assert_eq!(run(&mut first).code, 1);
    let mut plan = plan();
    plan.resume = true;
    plan.target_running = false;
    plan.resume_baseline = first.record.as_ref().unwrap().gated_baseline.clone();
    (first, plan)
}

/// The number of the first call named `what` in a resume of `first` with
/// no fault.
fn resume_call_of(first: &Model, plan: &Plan, what: &str) -> usize {
    let mut probe = later(first);
    engine::execute(&mut probe, plan, ID);
    probe
        .log
        .iter()
        .filter_map(|l| {
            let (n, name) = l.split_once(": ")?;
            Some((n.parse::<usize>().ok()?, name))
        })
        .find(|(_, name)| *name == what)
        .map(|(n, _)| n)
        .unwrap_or_else(|| panic!("no {what} in a resume"))
}

#[test]
fn a_resume_whose_restore_is_refused_before_its_drop_keeps_the_clone_gated_and_claimed() {
    let (first, plan) = resumable_move();
    for (label, setup) in [
        (
            "refused",
            (|m: &mut Model| m.always = vec![("target restore", Fault::Refused)]) as fn(&mut Model),
        ),
        ("the lock held past the wait", |m: &mut Model| {
            m.busy = vec![("target restore", usize::MAX)]
        }),
    ] {
        let mut model = later(&first);
        setup(&mut model);
        let outcome = engine::execute(&mut model, &plan, ID);
        assert_eq!(outcome.code, 1, "{label}: {outcome:?}\n{:#?}", model.log);
        let record = model.record.clone().unwrap();
        assert_eq!(record.phase, Phase::RolledBack, "{label}");
        assert!(record.flags.target_restored, "{label}");
        let h = &model.hosts;
        assert!(
            matches!(h.bank, Bank::Clone { .. }) && h.gated,
            "{label}: {h:?}"
        );
        assert_eq!(
            h.claim.as_deref(),
            Some(ID),
            "{label}: the clone's claim was released"
        );
        assert!(h.source_running && !h.fenced, "{label}");
        assert!(
            model.violations.is_empty(),
            "{label}: {:?}",
            model.violations
        );
        // And it can still be resumed or released.
        assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_some());
        let mut release = later(&model);
        assert_eq!(
            engine::release_target(&mut release, record).code,
            0,
            "{label}"
        );
    }
}

#[test]
fn every_way_a_resume_can_fail_leaves_a_command_that_works() {
    let (first, plan) = resumable_move();
    let mut probe = later(&first);
    engine::execute(&mut probe, &plan, ID);
    let calls = probe.calls;
    for at in 1..=calls {
        for fault in FAULTS {
            let mut model = later(&first);
            model.fault = Some((at, fault));
            engine::execute(&mut model, &plan, ID);
            let label = format!("{fault:?} at call {at} of a resume");
            assert!(
                model.violations.is_empty(),
                "{label}: {:?}",
                model.violations
            );
            let Some(mut record) = model.record.clone() else {
                continue;
            };
            if record.committed {
                continue;
            }
            let mut hosts = later(&model);
            // A rollback still to run (the process died, or an undo failed)
            // finishes with no fault.
            if super::command::unfinished(&record) {
                let outcome = engine::roll_back(&mut hosts, record.clone());
                record = hosts.record.clone().unwrap_or(record);
                if record.committed {
                    continue;
                }
                assert_eq!(
                    record.phase,
                    Phase::RolledBack,
                    "{label}, then --rollback: {outcome:?}\n{:#?}",
                    hosts.log
                );
                hosts = later(&hosts);
            }
            // The target is then freed.
            if record.flags.target_restored {
                let outcome = engine::release_target(&mut hosts, record.clone());
                assert_eq!(
                    outcome.code, 0,
                    "{label}, then --release-target: {outcome:?}\n{:#?}",
                    hosts.log
                );
                assert!(
                    hosts.hosts.claim.is_none() && !hosts.hosts.gated,
                    "{label}: {:?}",
                    hosts.hosts
                );
            }
            assert!(
                hosts.violations.is_empty(),
                "{label}: {:?}",
                hosts.violations
            );
        }
    }
}

#[test]
fn a_quiet_write_while_a_resumes_restore_was_lost_is_never_resumed_over() {
    let (first, plan) = resumable_move();
    let baseline = plan.resume_baseline.clone();
    let mut model = later(&first);
    let restore = resume_call_of(&first, &plan, "target restore");
    model.hand_write_at = Some(restore);
    model.hand_write_quiet = true;
    model.always = vec![("target restore", Fault::LostBefore)];
    let outcome = engine::execute(&mut model, &plan, ID);
    assert_eq!(outcome.code, 6, "{outcome:?}\n{:#?}", model.log);
    let record = model.record.clone().unwrap();
    // Whether the restore ran cannot be told, so the difference is no proof
    // of writes: the bank is kept unresolved, never resumed over.
    assert!(record.parked_writes.is_none(), "{record:?}");
    assert!(
        record
            .unresolved
            .as_deref()
            .is_some_and(|c| c.contains("its answer never arrived")),
        "{record:?}"
    );
    assert_eq!(record.gated_baseline, baseline);
    assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_none());
}

#[test]
fn a_release_that_needed_no_restore_finishes_on_a_rerun_after_its_claim_was_released() {
    // The restore's answer was lost before it ran: the target keeps its
    // own bank, gated and claimed.
    let mut first = Model::new();
    first.always = vec![("target restore", Fault::LostBefore)];
    // Whether the restore ran cannot be told: kept unresolved, released.
    assert_eq!(run(&mut first).code, 6);
    let record = first.record.clone().unwrap();
    assert!(record.unresolved.is_some(), "{record:?}");
    let mut probe = later(&first);
    engine::release_target(&mut probe, record.clone());
    let released = probe
        .log
        .iter()
        .filter_map(|l| {
            l.split_once(": ")
                .and_then(|(n, name)| Some((n.parse::<usize>().ok()?, name)))
        })
        .find(|(_, name)| *name == "target release")
        .map(|(n, _)| n)
        .unwrap();
    // Killed right after the claim was released.
    let mut model = later(&first);
    model.fault = Some((released + 1, Fault::Killed));
    engine::release_target(&mut model, record);
    assert!(model.hosts.claim.is_none());
    let saved = model.record.clone().unwrap();
    assert_eq!(saved.phase, Phase::Releasing);
    let mut rerun = later(&model);
    let outcome = engine::release_target(&mut rerun, saved);
    assert_eq!(outcome.code, 0, "{outcome:?}");
    // It was given back, not found reset by hand.
    assert!(
        outcome.message.contains("has its own bank back"),
        "{}",
        outcome.message
    );
    assert!(
        !outcome.message.contains("no longer holds anything"),
        "{}",
        outcome.message
    );
    let released = rerun.record.unwrap();
    assert_eq!(released.phase, Phase::Released);
    assert_eq!(released.ending, Some(Ending::GivenBack));
}

#[test]
fn a_release_takes_back_a_claim_removed_by_hand() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    let mut model = later(&parked);
    model.hosts.claim = None;
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 0, "{outcome:?}\n{:#?}", model.log);
    let h = &model.hosts;
    assert_eq!(h.bank, Bank::Empty);
    assert!(h.claim.is_none() && !h.gated, "{h:?}");
    // Never a claim another move holds.
    let mut model = later(&parked);
    model.hosts.claim = Some("20261114-100000-00000002".into());
    let outcome = engine::release_target(&mut model, parked.record.clone().unwrap());
    assert_ne!(outcome.code, 0, "{outcome:?}");
    assert!(matches!(model.hosts.bank, Bank::Clone { .. }));
    assert_eq!(
        model.hosts.claim.as_deref(),
        Some("20261114-100000-00000002")
    );
}

#[test]
fn no_second_move_starts_while_an_earlier_moves_target_holds_this_hosts_bank() {
    let (first, _) = resumable_move();
    let record = first.record.clone().unwrap();
    let records = std::slice::from_ref(&record);
    // Another target, or this one without --resume: refused, naming both
    // ways out.
    for (to, resume) in [
        ("dev@other", false),
        ("dev@other", true),
        ("dev@target", false),
    ] {
        let why = super::command::held_refusal(records, to, resume)
            .unwrap_or_else(|| panic!("{to} {resume}: not refused"));
        assert!(
            why.contains(&format!("move --release-target {ID}")),
            "{why}"
        );
        assert!(why.contains("--resume"), "{why}");
    }
    // Resuming that move is the one way forward it allows.
    assert_eq!(
        super::command::held_refusal(records, "dev@target", true),
        None
    );
    // Released, it no longer holds anything.
    let mut released = record.clone();
    released.phase = Phase::Released;
    assert_eq!(
        super::command::held_refusal(std::slice::from_ref(&released), "dev@other", false),
        None
    );
}

#[test]
fn a_resume_killed_right_after_its_restore_was_refused_still_records_the_clone() {
    let (first, plan) = resumable_move();
    let restore = resume_call_of(&first, &plan, "target restore");
    let mut model = later(&first);
    model.always = vec![("target restore", Fault::Refused)];
    // Killed after the record the refusal might write.
    model.fault = Some((restore + 2, Fault::Killed));
    engine::execute(&mut model, &plan, ID);
    let record = model.record.clone().unwrap();
    assert!(record.flags.target_restored, "{record:?}\n{:#?}", model.log);
}

#[test]
fn a_rollback_that_finds_the_moved_bank_keeps_it_whatever_the_record_said() {
    // A record that says the target was never restored, over a target that
    // holds the moved bank behind its gate.
    let (first, _) = resumable_move();
    let mut record = first.record.clone().unwrap();
    // Gated, and nothing more: the record never got as far as starting it.
    record.flags.target_restored = false;
    record.flags.gate_lifting = false;
    record.flags.target_started = false;
    record.phase = Phase::Moving;
    let mut model = later(&first);
    let outcome = engine::roll_back(&mut model, record);
    assert_eq!(outcome.code, 1, "{outcome:?}\n{:#?}", model.log);
    let after = model.record.clone().unwrap();
    assert!(after.flags.target_restored, "{after:?}");
    let h = &model.hosts;
    assert!(
        matches!(h.bank, Bank::Clone { .. }) && h.gated && h.claim.as_deref() == Some(ID),
        "{h:?}"
    );
    let mut release = later(&model);
    assert_eq!(engine::release_target(&mut release, after).code, 0);
}

#[test]
fn a_release_that_finds_nothing_of_the_move_on_the_target_stops_holding_this_host() {
    let (first, _) = resumable_move();
    let record = first.record.clone().unwrap();
    for (label, claim, bank) in [
        ("reset by hand", None, Bank::Other),
        ("rebuilt fresh", None, Bank::Empty),
        (
            "taken by another move",
            Some("20261114-100000-00000002"),
            Bank::Other,
        ),
    ] {
        let mut model = later(&first);
        model.hosts.claim = claim.map(str::to_owned);
        model.hosts.bank = bank.clone();
        model.hosts.gated = false;
        let before = model.hosts.clone();
        let outcome = engine::release_target(&mut model, record.clone());
        assert_eq!(outcome.code, 0, "{label}: {outcome:?}\n{:#?}", model.log);
        assert!(
            outcome.message.contains("no longer holds anything"),
            "{label}: {}",
            outcome.message
        );
        // Nothing changed there, and this host is no longer held.
        assert_eq!(model.hosts, before, "{label}");
        let released = model.record.clone().unwrap();
        assert_eq!(released.phase, Phase::Released, "{label}");
        assert_eq!(
            super::command::held_refusal(std::slice::from_ref(&released), "dev@other", false),
            None
        );
    }
    // The near miss: a target that still holds the moved bank keeps holding
    // this host until it is given back.
    let mut model = later(&first);
    model.hosts.claim = None;
    assert!(
        super::command::held_refusal(std::slice::from_ref(&record), "dev@other", false).is_some()
    );
    let outcome = engine::release_target(&mut model, record.clone());
    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        model
            .hosts
            .kept
            .iter()
            .any(|b| matches!(b, Bank::Clone { .. })),
        "the copy was given back, not dropped"
    );
    // No bank identity behind an unclaimed gate cannot be told from another
    // bank: nothing is sent, and the record is kept.
    let mut model = later(&first);
    model.hosts.claim = None;
    model.hosts.bank = Bank::Partial;
    let before = model.hosts.clone();
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 6, "{outcome:?}\n{:#?}", model.log);
    assert!(
        outcome.message.contains("no bank identity behind it"),
        "{}",
        outcome.message
    );
    assert!(
        outcome.message.contains("record.json.closed"),
        "{}",
        outcome.message
    );
    assert_eq!(model.hosts, before);
    assert_eq!(model.record.unwrap().phase, Phase::RolledBack);
}

#[test]
fn the_held_refusal_names_only_commands_that_work_for_that_move() {
    let (first, _) = resumable_move();
    let record = first.record.clone().unwrap();
    let why =
        super::command::held_refusal(std::slice::from_ref(&record), "dev@other", false).unwrap();
    assert!(
        why.contains("pseudolife-mcp move --to dev@target --target-url http://100.64.0.2:8765 --no-keep-tokens --resume"),
        "{why}"
    );
    let parked = parked_move().record.unwrap();
    let why =
        super::command::held_refusal(std::slice::from_ref(&parked), "dev@other", false).unwrap();
    assert!(!why.contains("--resume"), "{why}");
    assert!(
        why.contains(&format!("move --release-target {}", parked.move_id)),
        "{why}"
    );
}

#[test]
fn a_fresh_move_that_lost_its_link_after_its_gate_mark_brings_the_source_back() {
    // The restore was never sent: the target holds only its own bank.
    let mut model = Model::new();
    model.always = [
        "target gate",
        "target restore",
        "target abort",
        "target state",
        "target stop",
        "target ungate",
        "target start",
        "target release",
        "target timer-resume",
        "target policy-set",
    ]
    .into_iter()
    .map(|name| (name, Fault::LostBefore))
    .collect();
    model.always_from = call_of("target gate");
    let outcome = run(&mut model);
    let h = &model.hosts;
    assert!(
        h.source_running && !h.fenced && !h.read_only,
        "{outcome:?}\n{h:?}"
    );
    assert!(
        !outcome
            .message
            .contains("two daemons must never serve one bank"),
        "{}",
        outcome.message
    );
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn a_resume_whose_own_restore_ran_is_not_compared_with_the_bank_it_replaced() {
    // The source took rows since the last rollback; the resume restores
    // them, and the check right after its restore fails.
    let (first, plan) = resumable_move();
    let mut model = later(&first);
    model.source_grew = 2;
    let restore = resume_call_of(&first, &plan, "target restore");
    model.fault = Some((restore + 2, Fault::Refused));
    let outcome = engine::execute(&mut model, &plan, ID);
    assert_eq!(outcome.code, 1, "{outcome:?}\n{:#?}", model.log);
    let record = model.record.clone().unwrap();
    assert!(record.parked_writes.is_none(), "{record:?}");
    assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_some());
}

#[test]
fn a_rollback_reading_in_the_run_that_restored_keeps_the_move_resumable() {
    // Interrupted at "check the restored bank" (live proof run 6): the same
    // run's rollback reads the bank stopped and gated, right after its own
    // restore, and that reading is the one a resume compares with.
    let mut model = Model::new();
    let restore = call_of("target restore");
    model.fault = Some((restore + 1, Fault::Interrupt));
    let outcome = run(&mut model);
    assert_eq!(outcome.code, 1, "{outcome:?}\n{:#?}", model.log);
    let record = model.record.clone().unwrap();
    assert_eq!(record.phase, Phase::RolledBack);
    assert!(record.unresolved.is_none(), "{record:?}");
    assert!(record.restored_mutations.is_some(), "{record:?}");
    assert_eq!(
        record.restored_reading,
        Some(super::record::Reading::Rollback)
    );
    assert!(record.gated_baseline.is_some(), "{record:?}");
    assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_some());
    // A run whose check read the bank keeps that reading's name.
    let (first, _) = resumable_move();
    assert_eq!(
        first.record.unwrap().restored_reading,
        Some(super::record::Reading::Check)
    );
}

#[test]
fn a_bank_first_read_by_a_later_run_after_the_restore_is_never_a_baseline() {
    let restore = call_of("target restore");
    for (label, setup) in [
        (
            "the check and every rollback reading lost",
            (|m: &mut Model, restore: usize| {
                m.always = vec![
                    ("target state", Fault::LostBefore),
                    ("target stop", Fault::LostBefore),
                    ("target gate", Fault::LostBefore),
                ];
                m.always_from = restore + 1;
            }) as fn(&mut Model, usize),
        ),
        ("killed at the check reading", |m: &mut Model, restore| {
            m.fault = Some((restore + 2, Fault::Killed));
        }),
    ] {
        let mut first = Model::new();
        setup(&mut first, restore);
        run(&mut first);
        let record = first.record.clone().unwrap();
        assert!(
            record.restore_sent && record.restore_dropped,
            "{label}: {record:?}"
        );
        assert!(record.restored_mutations.is_none(), "{label}: {record:?}");
        assert_ne!(record.phase, Phase::RolledBack, "{label}: {record:?}");
        // A later --rollback reads the bank fine, but long after the restore.
        let mut after = later(&first);
        let outcome = engine::roll_back(&mut after, record);
        assert_eq!(outcome.code, 6, "{label}: {outcome:?}\n{:#?}", after.log);
        let record = after.record.clone().unwrap();
        assert_eq!(record.phase, Phase::RolledBack, "{label}");
        assert!(
            record
                .unresolved
                .as_deref()
                .is_some_and(|c| c.contains("could not be read after this move's restore")),
            "{label}: {record:?}"
        );
        assert!(
            record.parked_writes.is_none(),
            "{label}: no writes are claimed"
        );
        assert!(record.gated_baseline.is_none(), "{label}: {record:?}");
        assert!(
            !outcome.message.contains("took writes"),
            "{label}: {}",
            outcome.message
        );
        assert!(
            super::command::resumable(std::slice::from_ref(&record), &record.target).is_none(),
            "{label}"
        );
        let why = super::command::held_refusal(std::slice::from_ref(&record), "dev@other", false)
            .unwrap();
        assert!(!why.contains("--resume"), "{label}: {why}");
        assert!(why.contains("could not be read after"), "{label}: {why}");
        assert!(
            why.contains(&format!("move --release-target {ID}")),
            "{label}: {why}"
        );
        let h = &after.hosts;
        assert!(h.source_running && !h.fenced, "{label}: {h:?}");
        assert!(
            after.violations.is_empty(),
            "{label}: {:?}",
            after.violations
        );
        let mut release = later(&after);
        assert_eq!(
            engine::release_target(&mut release, record).code,
            0,
            "{label}"
        );
    }
}

#[test]
fn a_restore_that_may_or_may_not_have_run_is_kept_unresolved() {
    // Killed between the restore's answer and the save that records its
    // drop: the record says sent, and not whether it dropped.
    let restore = call_of("target restore");
    let mut first = Model::new();
    first.fault = Some((restore + 1, Fault::Killed));
    run(&mut first);
    let record = first.record.clone().unwrap();
    assert!(record.restore_sent && !record.restore_dropped, "{record:?}");
    let mut after = later(&first);
    let outcome = engine::roll_back(&mut after, record);
    assert_eq!(outcome.code, 6, "{outcome:?}\n{:#?}", after.log);
    let record = after.record.clone().unwrap();
    // A later run cannot know whether the answer was lost or never came.
    assert!(
        record
            .unresolved
            .as_deref()
            .is_some_and(|c| c.contains("no answer to it is recorded on this host")
                && !c.contains("never arrived")),
        "{record:?}"
    );
    assert!(record.gated_baseline.is_none() && record.parked_writes.is_none());
    // A resume whose restore's answer was lost, over a source that took rows
    // since: the new copy differs from the kept reading, which is no write.
    let (first, plan) = resumable_move();
    let mut model = later(&first);
    model.source_grew = 2;
    model.always = vec![("target restore", Fault::LostAfter)];
    let outcome = engine::execute(&mut model, &plan, ID);
    assert_eq!(outcome.code, 6, "{outcome:?}\n{:#?}", model.log);
    let record = model.record.clone().unwrap();
    assert!(record.parked_writes.is_none(), "{record:?}");
    assert!(record.unresolved.is_some(), "{record:?}");
    assert!(
        !outcome.message.contains("took writes"),
        "{}",
        outcome.message
    );
    assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_none());
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn a_reading_that_finds_the_moved_bank_running_keeps_the_source_fenced_whatever_the_record_said() {
    // A wrong record: it says the restore never ran, but the target runs the
    // moved bank ungated; the link drops right after that reading.
    let (first, _) = resumable_move();
    let mut record = first.record.clone().unwrap();
    record.flags.target_restored = false;
    record.flags.gate_lifting = false;
    record.flags.target_started = false;
    record.restore_sent = false;
    record.restore_dropped = false;
    record.phase = Phase::Moving;
    for (label, gated) in [("running", false), ("ungated and stopped", false)] {
        let mut model = later(&first);
        model.hosts.source_running = false;
        model.hosts.fenced = true;
        model.hosts.gated = gated;
        model.hosts.target_running = label == "running";
        model.always = vec![
            ("target stop", Fault::LostBefore),
            ("target state", Fault::LostBefore),
            ("target gate", Fault::LostBefore),
        ];
        // The abort and its save, then the one reading that lands.
        model.always_from = 4;
        let outcome = engine::roll_back(&mut model, record.clone());
        assert!(
            model.violations.is_empty(),
            "{label}: {:?}\n{:#?}",
            model.violations,
            model.log
        );
        let h = &model.hosts;
        assert!(!h.source_running && h.fenced, "{label}: {h:?}");
        assert_eq!(outcome.code, 6, "{label}: {outcome:?}");
        let after = model.record.clone().unwrap();
        assert_eq!(after.phase, Phase::RollbackIncomplete, "{label}");
        assert!(after.flags.target_restored, "{label}");
    }
}

#[test]
fn a_release_never_takes_a_blank_reading_for_a_target_that_holds_nothing() {
    let (first, _) = resumable_move();
    let record = first.record.clone().unwrap();
    let mut model = later(&first);
    // The claim was removed by hand, and Docker there does not answer.
    model.hosts.claim = None;
    model.docker_silent = true;
    let before = model.hosts.clone();
    let outcome = engine::release_target(&mut model, record.clone());
    assert_eq!(outcome.code, 6, "{outcome:?}\n{:#?}", model.log);
    assert!(
        outcome.message.contains("its Docker did not say"),
        "{}",
        outcome.message
    );
    assert!(
        !outcome.message.contains("no longer holds"),
        "{}",
        outcome.message
    );
    assert_eq!(model.hosts, before);
    let kept = model.record.clone().unwrap();
    assert_eq!(
        kept.phase,
        Phase::RolledBack,
        "the record is kept as it was"
    );
    assert_eq!(kept.ending, None);
    assert!(
        super::command::held_refusal(std::slice::from_ref(&kept), "dev@other", false).is_some()
    );
}

#[test]
fn a_release_over_another_bank_closes_the_record_and_changes_nothing_there() {
    let (first, _) = resumable_move();
    let record = first.record.clone().unwrap();
    // Someone restored another backup by hand behind this move's gate, and
    // removed the claim: nothing of this host's bank is there.
    let mut model = later(&first);
    model.hosts.claim = None;
    model.hosts.bank = Bank::Other;
    model.hosts.gated = true;
    model.hosts.target_running = false;
    let before = model.hosts.clone();
    let outcome = engine::release_target(&mut model, record.clone());
    assert_eq!(outcome.code, 0, "{outcome:?}\n{:#?}", model.log);
    assert_eq!(model.hosts, before, "nothing was changed on the target");
    assert!(
        !model
            .log
            .iter()
            .any(|l| l.ends_with("target claim") || l.ends_with("target give-back")),
        "{:#?}",
        model.log
    );
    for needle in [
        "bank 0123456789abcdef",
        "/data/move.json, is still there",
        "--entrypoint rm --volumes-from pseudolife-mcp-daemon pseudolife-daemon:test -f /data/move.json",
        "record of the move is closed",
    ] {
        assert!(
            outcome.message.contains(needle),
            "{needle}: {}",
            outcome.message
        );
    }
    let closed = model.record.clone().unwrap();
    assert_eq!(closed.phase, Phase::Released);
    assert_eq!(closed.ending, Some(Ending::NothingThere));
    assert_eq!(
        super::command::held_refusal(std::slice::from_ref(&closed), "dev@other", false),
        None
    );
    // The near miss: this move's bank under the same gate is given back.
    let mut model = later(&first);
    model.hosts.claim = None;
    model.hosts.target_running = false;
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert_eq!(model.hosts.bank, Bank::Empty);
    assert_eq!(model.record.unwrap().ending, Some(Ending::GivenBack));
}

#[test]
fn a_give_back_refused_after_a_reclaim_gives_the_claim_up_and_says_so() {
    let (first, _) = resumable_move();
    let record = first.record.clone().unwrap();
    let mut model = later(&first);
    model.hosts.claim = None;
    model.always = vec![("target give-back", Fault::Refused)];
    let outcome = engine::release_target(&mut model, record);
    assert_eq!(outcome.code, 4, "{outcome:?}\n{:#?}", model.log);
    assert!(model.hosts.claim.is_none(), "{:?}", model.hosts);
    for needle in [
        "claimed it again for this move",
        "has released that claim again",
        "Fix what dev@target names, then rerun pseudolife-mcp move --release-target",
        "it reported refused by the model",
        "the last resort is on this host: rename",
        "record.json.closed",
        "never the gate first",
    ] {
        assert!(
            outcome.message.contains(needle),
            "{needle}: {}",
            outcome.message
        );
    }
    assert!(
        !outcome.message.contains("Nothing was changed"),
        "{}",
        outcome.message
    );
    assert_eq!(model.record.unwrap().phase, Phase::RolledBack);
    // Nothing taken, nothing to undo: said so.
    let (first, _) = resumable_move();
    let mut model = later(&first);
    model.always = vec![("target give-back", Fault::Refused)];
    let outcome = engine::release_target(&mut model, first.record.clone().unwrap());
    assert_eq!(outcome.code, 4, "{outcome:?}");
    assert!(
        outcome.message.contains("Nothing was changed there"),
        "{}",
        outcome.message
    );
    assert_eq!(model.hosts.claim.as_deref(), Some(ID));
}

#[test]
fn each_way_a_release_ends_is_answered_truly_afterwards() {
    let (first, _) = resumable_move();
    let record = first.record.clone().unwrap();
    // Found holding nothing.
    let mut model = later(&first);
    model.hosts.claim = None;
    model.hosts.bank = Bank::Other;
    engine::release_target(&mut model, record.clone());
    let nothing = model.record.clone().unwrap();
    assert_eq!(nothing.ending, Some(Ending::NothingThere));
    let answers = [
        engine::answered_by_record(&nothing).unwrap().message,
        engine::release_target(&mut Model::new(), nothing.clone()).message,
    ];
    for answer in &answers {
        assert!(answer.contains("holding nothing"), "{answer}");
        assert!(!answer.contains("given back its own bank"), "{answer}");
    }
    // Given back.
    let mut model = later(&first);
    engine::release_target(&mut model, record.clone());
    let back = model.record.clone().unwrap();
    assert_eq!(back.ending, Some(Ending::GivenBack));
    let answer = engine::answered_by_record(&back).unwrap().message;
    assert!(answer.contains("was given back its own bank"), "{answer}");
    // Given up.
    let mut model = later(&first);
    model.always = vec![("target state", Fault::LostBefore)];
    let (given_up, _) = engine::give_up(&mut model, &record).unwrap();
    let answer = engine::answered_by_record(&given_up).unwrap().message;
    assert!(answer.contains("gave dev@target up at"), "{answer}");
    assert!(answer.contains("that is final here"), "{answer}");
    assert!(!answer.contains("was given back"), "{answer}");
}

#[test]
fn a_target_is_given_up_only_while_it_gives_no_answer_and_is_then_final() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    // It answers: refused, naming the release that works.
    let mut model = later(&parked);
    let before = model.hosts.clone();
    let refusal = engine::give_up(&mut model, &record).unwrap_err();
    assert_eq!(refusal.code, 4, "{refusal:?}");
    assert!(
        refusal
            .message
            .contains(&format!("pseudolife-mcp move --release-target {ID}.")),
        "{}",
        refusal.message
    );
    assert_eq!(model.hosts, before);
    assert!(model.record.is_none(), "nothing was saved");
    // A refusal is an answer too.
    let mut model = later(&parked);
    model.always = vec![("target state", Fault::Refused)];
    assert_eq!(engine::give_up(&mut model, &record).unwrap_err().code, 4);
    // This host does not serve its bank: refused, and nothing starts.
    let mut model = later(&parked);
    model.hosts.source_running = false;
    model.always = vec![("target state", Fault::LostBefore)];
    let refusal = engine::give_up(&mut model, &record).unwrap_err();
    assert!(
        refusal.message.contains("not serving"),
        "{}",
        refusal.message
    );
    assert!(!model.hosts.source_running);
    // It does not answer: given up on this host only.
    let mut model = later(&parked);
    model.always = vec![("target state", Fault::LostBefore)];
    let before = model.hosts.clone();
    let (given_up, outcome) = engine::give_up(&mut model, &record).unwrap();
    assert_eq!(model.hosts, before);
    assert_eq!(given_up.phase, Phase::GivenUp);
    assert_eq!(given_up.ending, Some(Ending::GivenUp));
    for needle in [
        "~/.pseudolife-mcp/moves/claim.json",
        "its gate /data/move.json",
        "the stopped copy of this host's bank",
        "own-bank.json",
        "writes made on dev@target are not in it",
        "took writes there that are not in this host's bank",
        "that is final here",
        "--release-target and --resume refuse it",
        "pseudolife-mcp restore --backup-file",
        "never before its own bank is back",
        "--entrypoint rm --volumes-from pseudolife-mcp-daemon pseudolife-daemon:test -f /data/move.json",
        "gave no answer as a move target",
    ] {
        assert!(
            outcome.message.contains(needle),
            "{needle}: {}",
            outcome.message
        );
    }
    assert!(!super::command::unfinished(&given_up));
    assert_eq!(
        super::command::held_refusal(std::slice::from_ref(&given_up), "dev@other", false),
        None
    );
    // It never names a command that will refuse, and never says "gone".
    assert!(
        !outcome
            .message
            .contains(&format!("move --release-target {ID}")),
        "{}",
        outcome.message
    );
    assert!(!outcome.message.contains("is gone"), "{}", outcome.message);
    // Final: a later release sends nothing, whether the target answers or not.
    for answers in [false, true] {
        let mut later_run = later(&parked);
        if !answers {
            later_run.always = vec![("target state", Fault::LostBefore)];
        }
        let before = later_run.hosts.clone();
        let outcome = engine::release_target(&mut later_run, given_up.clone());
        assert_eq!(outcome.code, 4, "{outcome:?}");
        assert!(
            outcome.message.contains("that is final here"),
            "{}",
            outcome.message
        );
        assert!(
            !later_run.log.iter().any(|l| l.contains("target ")),
            "{:#?}",
            later_run.log
        );
        assert_eq!(later_run.hosts, before);
        assert!(later_run.record.is_none(), "nothing was saved");
    }
    // Never for a move that committed or is still to be rolled back.
    let mut committed = record.clone();
    committed.committed = true;
    assert_eq!(engine::give_up_refusal(&committed).unwrap().code, 4);
    let mut moving = record.clone();
    moving.phase = Phase::Moving;
    assert_eq!(engine::give_up_refusal(&moving).unwrap().code, 4);
    // Nor for the dead end this does not reach: an incomplete rollback.
    moving.phase = Phase::RollbackIncomplete;
    assert_eq!(engine::give_up_refusal(&moving).unwrap().code, 4);
}

#[test]
fn target_gone_can_close_incomplete_carry_only_after_manual_source_recovery() {
    let parked = parked_move();
    let mut record = parked.record.clone().unwrap();
    record.phase = Phase::RollbackIncomplete;
    record.flags.identities_applied = true;
    let mut model = later(&parked);
    model.hosts.source_running = false;
    model.hosts.fenced = true;
    model.always = vec![("target state", Fault::LostBefore)];
    let refusal = engine::give_up(&mut model, &record).unwrap_err();
    assert!(refusal.message.contains("rollback instructions"));
    assert!(model.hosts.fenced && !model.hosts.source_running);
    // Independent manual proof and recovery have happened outside the command.
    model.hosts.fenced = false;
    model.hosts.source_running = true;
    let before = model.hosts.clone();
    let (given_up, _) = engine::give_up(&mut model, &record).unwrap();
    assert_eq!(given_up.phase, Phase::GivenUp);
    assert_eq!(model.hosts, before);
}

#[test]
fn a_check_reading_that_found_wrong_counts_still_counts_as_the_reading_after_the_restore() {
    // The source took a row the dump missed, so the check finds the counts
    // differ; the run dies as its rollback begins. The check's reading was
    // taken in the run that restored, so a later --rollback compares with it.
    let restore = call_of("target restore");
    let mut first = Model::new();
    first.source_grew = 1;
    first.fault = Some((restore + 4, Fault::Killed));
    run(&mut first);
    let record = first.record.clone().unwrap();
    assert!(
        record.restored_mutations.is_some(),
        "{record:?}\n{:#?}",
        first.log
    );
    let mut after = later(&first);
    let outcome = engine::roll_back(&mut after, record);
    assert_eq!(outcome.code, 1, "{outcome:?}\n{:#?}", after.log);
    let record = after.record.clone().unwrap();
    assert!(record.unresolved.is_none(), "{record:?}");
    assert!(record.gated_baseline.is_some(), "{record:?}");
}

#[test]
fn a_resume_interrupted_while_its_restore_waited_for_the_lock_stays_resumable() {
    // The target answered busy, so the restore never ran; the interrupt is
    // seen while waiting. The kept reading still stands.
    let (first, plan) = resumable_move();
    let restore = resume_call_of(&first, &plan, "target restore");
    let mut model = later(&first);
    model.busy = vec![("target restore", usize::MAX)];
    // Raised at the save that marks the restore as sent.
    model.fault = Some((restore - 1, Fault::Interrupt));
    let outcome = engine::execute(&mut model, &plan, ID);
    assert_eq!(outcome.code, 1, "{outcome:?}\n{:#?}", model.log);
    let record = model.record.clone().unwrap();
    assert!(!record.restore_sent, "{record:?}");
    assert!(record.unresolved.is_none(), "{record:?}");
    assert!(super::command::resumable(std::slice::from_ref(&record), &record.target).is_some());
    assert!(model.violations.is_empty(), "{:?}", model.violations);
}

#[test]
fn a_given_up_record_sends_nothing_to_a_target_that_now_serves_the_bank_moved_there_again() {
    // M1 to T was given up; T was rebuilt, and a newer move M2 took the bank
    // to T and committed. T serves the live bank, unclaimed and ungated, and
    // this host is fenced behind its moved.json.
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    let mut gone = later(&parked);
    gone.always = vec![("target state", Fault::LostBefore)];
    let (given_up, _) = engine::give_up(&mut gone, &record).unwrap();
    let mut model = later(&parked);
    let h = &mut model.hosts;
    h.claim = None;
    h.bank = Bank::Clone {
        extra: 0,
        warmups: 1,
        in_place: 0,
    };
    h.gated = false;
    h.target_running = true;
    h.source_running = false;
    h.fenced = true;
    h.moved = true;
    let before = model.hosts.clone();
    let outcome = engine::release_target(&mut model, given_up);
    assert_eq!(outcome.code, 4, "{outcome:?}\n{:#?}", model.log);
    assert!(
        !model.log.iter().any(|l| l.contains("target ")),
        "something was sent to the target: {:#?}",
        model.log
    );
    assert_eq!(model.hosts, before, "the live bank was touched");
    assert!(model.hosts.target_serves_clone());
}

#[test]
fn given_up_carried_move_restores_target_environment_before_the_daemon_starts() {
    let parked = parked_move();
    let mut record = parked.record.clone().unwrap();
    let unchanged = engine::given_up_line(&record, None);
    assert!(!unchanged.contains("# Pseudolife move"));

    record.flags.identities_applied = true;
    record.remote_folder = "~/move files/fixture".into();
    record.target_pins = Some(super::carry::TargetPins {
        daemon: "4".repeat(64),
        postgres: "5".repeat(64),
        ..Default::default()
    });
    record.verified_target_daemon = Some("6".repeat(64));
    for given_back in [false, true] {
        record.given_back = given_back;
        let steps = engine::given_up_line(&record, None);
        let restore = steps
            .find(&format!("# Pseudolife move {}", record.move_id))
            .expect("show the environment recovery step");
        let remove_gate = steps.find("--entrypoint rm").unwrap();
        assert!(restore < remove_gate);
        assert!(steps.contains("original_bytes and original_digest"));
        assert!(steps.lines().any(|line| line
            == "  pseudolife-mcp move-target recovery-commands '~/move files/fixture/carry.json'"));
        assert!(
            steps
                .contains("${XDG_DATA_HOME:-$HOME/.local/share}/pseudolife-mcp/bin/pseudolife-mcp")
        );
        assert!(steps.contains("$HOME/.local/bin/pseudolife-mcp"));
        assert!(steps.contains("head -c"));
        assert!(steps.contains("sha256sum"));
        assert!(steps.contains(
            "up --no-start --no-deps --no-build --pull never --force-recreate pseudolife-daemon"
        ));
        assert!(steps.contains("fill in its new verified container ID"));
        assert!(!steps.contains(&format!("--volumes-from {}", "6".repeat(64))));
        if !given_back {
            assert!(remove_gate < steps.find("docker start").unwrap());
        }
    }
}

#[test]
fn given_up_without_a_replacement_names_the_original_daemon_id() {
    let mut record = parked_move().record.unwrap();
    let original = "4".repeat(64);
    record.flags.identities_applied = true;
    record.target_pins = Some(super::carry::TargetPins {
        daemon: original.clone(),
        postgres: "5".repeat(64),
        ..Default::default()
    });
    record.verified_target_daemon = None;
    let steps = engine::given_up_line(&record, None);
    assert!(steps.contains(&format!(
        "If the journal was never created, the selected daemon ID was {original}."
    )));
}

#[test]
fn the_steps_for_a_given_up_target_are_as_of_its_give_up_and_checked_first() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    let mut gone = later(&parked);
    gone.always = vec![("target state", Fault::LostBefore)];
    let (given_up, _) = engine::give_up(&mut gone, &record).unwrap();
    let alone = engine::given_up_answer(&given_up, None, engine::Asked::Release).message;
    // The check comes before the steps, and the steps are dated.
    let check = alone
        .find("Check first: look at what dev@target holds now")
        .unwrap_or_else(|| panic!("{alone}"));
    let restore = alone.find("pseudolife-mcp restore --backup-file").unwrap();
    assert!(check < restore, "{alone}");
    assert!(
        alone.contains("as it was at 2026-11-14T08:00:00Z"),
        "{alone}"
    );
    assert!(alone.contains("do none of this"), "{alone}");
    assert!(!alone.contains("records show a newer move"), "{alone}");
    // A newer committed move to the same target is named before the steps.
    let mut newer = record.clone();
    newer.move_id = "20261114-090000-abcdef02".into();
    newer.committed = true;
    newer.phase = Phase::Complete;
    for asked in [
        engine::Asked::Release,
        engine::Asked::Rollback,
        engine::Asked::TargetGone,
    ] {
        let text = engine::given_up_answer(&given_up, Some(&newer), asked).message;
        let named = text
            .find("a newer move to dev@target, move 20261114-090000-abcdef02 (committed")
            .unwrap_or_else(|| panic!("{asked:?}: {text}"));
        assert!(
            named < text.find("pseudolife-mcp restore").unwrap(),
            "{text}"
        );
    }
}

#[test]
fn a_cause_a_rollback_recorded_is_kept_by_a_later_one() {
    // The restore's answer is lost, the same run reads the bank and records
    // that cause, and an undo fails; a later --rollback finishes.
    let mut first = Model::new();
    first.always = vec![
        ("target restore", Fault::LostAfter),
        ("target timer-resume", Fault::Refused),
    ];
    run(&mut first);
    let record = first.record.clone().unwrap();
    assert_eq!(record.phase, Phase::RollbackIncomplete, "{record:?}");
    let lost = record.unresolved.clone().unwrap();
    assert!(lost.contains("its answer never arrived"), "{lost}");
    let mut after = later(&first);
    engine::roll_back(&mut after, record);
    let record = after.record.clone().unwrap();
    assert_eq!(record.unresolved.as_deref(), Some(lost.as_str()));
}

#[test]
fn a_target_is_given_up_only_after_three_attempts_get_no_answer() {
    let parked = parked_move();
    let record = parked.record.clone().unwrap();
    // It answers on the third attempt: not given up.
    let mut model = later(&parked);
    model.lost = vec![("target state", 2)];
    let refusal = engine::give_up(&mut model, &record).unwrap_err();
    assert_eq!(refusal.code, 4, "{refusal:?}");
    assert!(
        refusal.message.contains("answers as a move target"),
        "{}",
        refusal.message
    );
    // Three attempts with no answer: given up, and the message says so.
    let mut model = later(&parked);
    model.lost = vec![("target state", 3)];
    let (given_up, outcome) = engine::give_up(&mut model, &record).unwrap();
    assert_eq!(given_up.phase, Phase::GivenUp);
    assert!(
        outcome.message.contains("3 attempts, 5 seconds apart"),
        "{}",
        outcome.message
    );
    assert!(!outcome.message.contains("asked of"), "{}", outcome.message);
}
