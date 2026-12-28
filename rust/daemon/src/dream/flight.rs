//! The dream in flight: the single-flight guard and what it reports.
//!
//! One record, under one lock, is both the guard and the progress the dream
//! status shows: `begin` takes the flight and writes the record together, so
//! a caller refused the flight always sees who holds it, and the guard's
//! `Drop` clears it however the pass ends (a return, an error, a panic, or a
//! future dropped mid-flight as the sweep drops its pass at shutdown). The
//! record is process-local, like the stall tracker: a restart forgets the
//! last run.
//!
//! Every mutation path (the record is derived from the pass, which owns it):
//! - `begin`: the only writer of `running = Some` (none was running).
//! - `Flight::advance`: the pass's own progress, only while it holds the
//!   flight (the guard is borrowed, so it cannot outlive the flight).
//! - `Flight::finish` then `Drop`, or `Drop` alone: the only writers of
//!   `running = None` that also write `last`.
//! - `Flight::withdraw` then `Drop`: `running = None` and `last` untouched,
//!   for a pass that ended before it began dreaming (its extractor could
//!   not be built), so no dream ran to record.
//!
//! An undo of a dream (`dream::rollback`) takes the same flight
//! ([`Flights::begin_undo`]), so it never works beside a dream or another
//! undo (#2721). It is no dream: it writes neither `running` nor `last`,
//! and whoever it refuses is told that an undo holds the flight.
//!
//! Every lock is taken poison-tolerant, so a panic elsewhere can neither
//! leave the record saying "running" nor make the status read panic.

use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};

use crate::mcp::dispatch::ToolError;

/// What started a dream: the four callers of `run_auto`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// The background sweep (`ticks::sweep_tick`).
    Sweep,
    /// The SessionEnd hook's fire-and-forget dream (`ticks::fire_and_forget`).
    SessionEnd,
    /// `POST /api/dream/run`: the Console's "Run a dream now", or any REST
    /// client (the daemon cannot tell them apart).
    Rest,
    /// `memory_dream(action="run")`: an agent through the MCP tool.
    Mcp,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Trigger::Sweep => "sweep",
            Trigger::SessionEnd => "session_end",
            Trigger::Rest => "rest",
            Trigger::Mcp => "mcp",
        }
    }

    /// Who started it, as a sentence's subject.
    fn by(self) -> &'static str {
        match self {
            Trigger::Sweep => "the background sweep",
            Trigger::SessionEnd => "a session ending",
            Trigger::Rest => "the Console or the REST API",
            Trigger::Mcp => "an agent through memory_dream",
        }
    }
}

/// The running dream's progress. `pulled` is unknown (`None`) until the pull
/// returns; the counters only move where a loop really advances them.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub trigger: Trigger,
    pub started_at: f64,
    /// `pull`, `extract` (one call for the whole batch), `extract_each`
    /// (the per-memory retry), `write`, `events`, `commit`, `follow_up`
    /// (relations, outcome inference, lessons, digests and the graph).
    pub phase: &'static str,
    pub pulled: Option<u64>,
    /// Memories the extractor has answered for.
    pub extracted: u64,
    /// Memories extracted and with every claim and event from them through
    /// the write step (written, confirmed, or dropped by a gate).
    pub done: u64,
    /// Claims the extractor returned, and how many have been through the
    /// write step (not all are stored: the gates may drop some).
    pub claims: u64,
    pub claims_done: u64,
}

impl Progress {
    fn new(trigger: Trigger, started_at: f64) -> Self {
        Progress {
            trigger,
            started_at,
            phase: "pull",
            pulled: None,
            extracted: 0,
            done: 0,
            claims: 0,
            claims_done: 0,
        }
    }

    pub fn json(&self) -> Value {
        json!({
            "trigger": self.trigger.as_str(),
            "started_at": self.started_at,
            "phase": self.phase,
            "pulled": self.pulled,
            "extracted": self.extracted,
            "done": self.done,
            "claims": self.claims,
            "claims_done": self.claims_done,
        })
    }

    /// Where the run is, in words, with no clock-relative text (replies are
    /// replayed as goldens; the reader has `started_at`).
    fn phase_text(&self) -> String {
        let n = self.pulled.unwrap_or(0);
        let mem = |k: u64| format!("{k} {}", if k == 1 { "memory" } else { "memories" });
        match self.phase {
            "pull" => "pulling the backlog".into(),
            "extract" => format!("extracting {}", mem(n)),
            "extract_each" => format!("extracting one at a time, {} of {n}", self.extracted),
            "write" => format!("writing claims, {} of {} memories done", self.done, n),
            "events" => format!("extracting events from {}", mem(n)),
            "commit" => format!("committing {}", mem(n)),
            _ if n == 0 => "running the follow-up stages (no new memories)".into(),
            _ => format!("running the follow-up stages after {}", mem(n)),
        }
    }
}

/// How the last run ended, for the status's `last_run`.
#[derive(Clone, Debug, PartialEq)]
struct LastRun {
    progress: Progress,
    finished_at: f64,
    /// `finished`, `held` (the cursor was held: nothing consolidated),
    /// `failed`, or `abandoned` (cancelled or panicked mid-flight).
    outcome: &'static str,
    pulled: Option<u64>,
    claims: Option<u64>,
    quarantined: Option<u64>,
    /// Members the run added beside a current member whose words contain
    /// or are contained in theirs (`contained_members`, #2365): possible
    /// duplicates. Reported exactly when `claims` is: 0 when none, null when
    /// the run ended without counting its claims.
    member_added_with_contained: Option<u64>,
    /// Uncited adds the literal gate let through because they named a
    /// current member exactly (only while `known_members_window` is above
    /// 0), each confirming it. Reported exactly when `claims` is.
    literal_exempt_confirmed: Option<u64>,
    hold_phase: Option<String>,
    error: Option<String>,
    /// The cause in words, when the result gave one: the extractor's error
    /// on a hold, a failure's detail. Null for an internal error, whose
    /// cause stays in the daemon log.
    detail: Option<String>,
}

impl LastRun {
    fn json(&self) -> Value {
        json!({
            "trigger": self.progress.trigger.as_str(),
            "started_at": self.progress.started_at,
            "finished_at": self.finished_at,
            "outcome": self.outcome,
            "pulled": self.pulled,
            "claims": self.claims,
            "quarantined": self.quarantined,
            "member_added_with_contained": self.member_added_with_contained,
            "literal_exempt_confirmed": self.literal_exempt_confirmed,
            "hold_phase": self.hold_phase,
            "error": self.error,
            "detail": self.detail,
        })
    }
}

#[derive(Debug, Default)]
struct State {
    running: Option<Progress>,
    undoing: bool,
    last: Option<LastRun>,
}

/// Who holds the flight a caller was refused.
#[derive(Clone, Debug, PartialEq)]
pub enum Busy {
    Dream(Progress),
    Undo,
}

/// The dream's single flight and its record (`RunState::flight`).
#[derive(Debug, Default)]
pub struct Flights(Mutex<State>);

impl Flights {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn free(&self) -> Result<MutexGuard<'_, State>, Busy> {
        let state = self.lock();
        match &state.running {
            _ if state.undoing => Err(Busy::Undo),
            Some(running) => Err(Busy::Dream(running.clone())),
            None => Ok(state),
        }
    }

    /// Takes the flight for an undo, or returns who holds it.
    pub fn begin_undo(&self) -> Result<UndoFlight<'_>, Busy> {
        self.free()?.undoing = true;
        Ok(UndoFlight(self))
    }

    /// Takes the flight for a pass `trigger` started at `now`, or returns
    /// who holds it (the running pass's progress), read under the same lock.
    pub fn begin(&self, trigger: Trigger, now: f64) -> Result<Flight<'_>, Busy> {
        let mut state = self.free()?;
        state.running = Some(Progress::new(trigger, now));
        Ok(Flight {
            flights: self,
            end: None,
            withdrawn: false,
            clock: crate::episodes::now,
        })
    }

    /// `(running, last_run)` for the dream status: each null when there is
    /// none. One short lock, no await.
    pub fn view(&self) -> (Value, Value) {
        let state = self.lock();
        (
            state.running.as_ref().map_or(Value::Null, Progress::json),
            state.last.as_ref().map_or(Value::Null, LastRun::json),
        )
    }
}

/// The flight an undo holds, until it is dropped.
pub struct UndoFlight<'a>(&'a Flights);

impl Drop for UndoFlight<'_> {
    fn drop(&mut self) {
        self.0.lock().undoing = false;
    }
}

/// The held flight. Borrowed from `Flights`, so it ends with the pass.
pub struct Flight<'a> {
    flights: &'a Flights,
    /// Set by `finish`; `Drop` without it records the pass as abandoned.
    end: Option<Ended>,
    /// Set by `withdraw`: `Drop` clears `running` and leaves `last` alone.
    withdrawn: bool,
    clock: fn() -> f64,
}

#[derive(Default)]
struct Ended {
    outcome: &'static str,
    pulled: Option<u64>,
    claims: Option<u64>,
    quarantined: Option<u64>,
    member_added_with_contained: Option<u64>,
    literal_exempt_confirmed: Option<u64>,
    hold_phase: Option<String>,
    error: Option<String>,
    detail: Option<String>,
}

impl Flight<'_> {
    /// Updates the running record. A no-op if it is somehow gone.
    pub fn advance(&self, f: impl FnOnce(&mut Progress)) {
        if let Some(p) = self.flights.lock().running.as_mut() {
            f(p);
        }
    }

    /// Ends the flight with the pass's result.
    pub fn finish(mut self, result: &Result<Map<String, Value>, ToolError>) {
        self.end = Some(ended(result));
    }

    /// Ends the flight of a pass that never began dreaming (its extractor
    /// could not be built): the flight is free again and `last_run` still
    /// names the last dream that ran.
    pub fn withdraw(mut self) {
        self.withdrawn = true;
    }

    #[cfg(test)]
    fn with_clock(mut self, clock: fn() -> f64) -> Self {
        self.clock = clock;
        self
    }
}

fn count(m: &Map<String, Value>, key: &str) -> Option<u64> {
    m.get(key).and_then(Value::as_u64)
}

fn ended(result: &Result<Map<String, Value>, ToolError>) -> Ended {
    let m = match result {
        Err(e) => {
            return Ended {
                outcome: "failed",
                error: Some(tool_error_code(e)),
                detail: tool_error_detail(e),
                ..Ended::default()
            };
        }
        Ok(m) => m,
    };
    let error = m.get("error").map(|e| match e.as_str() {
        Some(s) => s.to_string(),
        None => e.to_string(),
    });
    let held = m.get("extractor_failed").and_then(Value::as_bool) == Some(true);
    let text = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    // A hold names the extractor's error; a failure its `detail`.
    let detail = text(
        m.get("extractor_error")
            .and_then(|e| e.get("error"))
            .or_else(|| m.get("detail")),
    );
    Ended {
        outcome: if error.is_some() {
            "failed"
        } else if held {
            "held"
        } else {
            "finished"
        },
        pulled: count(m, "pulled"),
        claims: count(m, "claims"),
        quarantined: count(m, "quarantined"),
        // The result carries the count only when it is not 0, so a result
        // that counted its claims reports 0 for none. A failed run whose
        // writes stayed (an acknowledgement failure) reports its count too:
        // the batch pulled again finds those members current and confirms
        // them, so this is the only run that sees the adds.
        member_added_with_contained: count(m, "claims")
            .map(|_| count(m, "member_added_with_contained").unwrap_or(0)),
        literal_exempt_confirmed: count(m, "claims")
            .map(|_| count(m, "literal_exempt_confirmed").unwrap_or(0)),
        hold_phase: m
            .get("hold_phase")
            .and_then(Value::as_str)
            .map(str::to_string),
        error,
        detail,
    }
}

fn tool_error_detail(e: &ToolError) -> Option<String> {
    match e {
        ToolError::Refused { detail, .. } => detail.clone(),
        ToolError::Invalid(s) | ToolError::FileNotFound(s) => Some(s.clone()),
        ToolError::Internal(_) => None,
    }
}

fn tool_error_code(e: &ToolError) -> String {
    match e {
        ToolError::Refused { code, .. } => code.clone(),
        ToolError::Invalid(_) => "invalid".into(),
        ToolError::FileNotFound(_) => "file_not_found".into(),
        ToolError::Internal(_) => "internal_error".into(),
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        if self.withdrawn {
            self.flights.lock().running = None;
            return;
        }
        let finished_at = (self.clock)();
        let end = self.end.take().unwrap_or(Ended {
            outcome: "abandoned",
            ..Ended::default()
        });
        let mut state = self.flights.lock();
        if let Some(progress) = state.running.take() {
            state.last = Some(LastRun {
                progress,
                finished_at,
                outcome: end.outcome,
                pulled: end.pulled,
                claims: end.claims,
                quarantined: end.quarantined,
                member_added_with_contained: end.member_added_with_contained,
                literal_exempt_confirmed: end.literal_exempt_confirmed,
                hold_phase: end.hold_phase,
                error: end.error,
                detail: end.detail,
            });
        }
    }
}

/// The reply to a caller refused the flight: the code callers already
/// match, the running dream's record, and a sentence naming it.
pub fn skipped_reply(busy: &Busy) -> Map<String, Value> {
    let mut m = Map::new();
    let running = match busy {
        Busy::Dream(running) => running,
        Busy::Undo => {
            m.insert("skipped".into(), json!("undo_in_progress"));
            m.insert("pulled".into(), json!(0));
            m.insert("claims".into(), json!(0));
            m.insert(
                "detail".into(),
                json!(
                    "A dream is being undone (memory_dream(action=\"rollback\")). No dream runs \
                     meanwhile, so this request did not run and was not queued. Run again in a \
                     moment; the next sweep also does."
                ),
            );
            return m;
        }
    };
    m.insert("skipped".into(), json!("dream_in_progress"));
    m.insert("pulled".into(), json!(0));
    m.insert("claims".into(), json!(0));
    m.insert("running".into(), running.json());
    m.insert(
        "detail".into(),
        json!(format!(
            "A dream started by {} is already running ({}). Only one dream runs at a time, \
             so this request did not run and was not queued. The running dream's result \
             shows as last_run in memory_dream(action=\"status\") when it finishes; run \
             again after that if memories are still waiting.",
            running.trigger.by(),
            running.phase_text()
        )),
    );
    m
}

/// The answer of an undo refused the flight: nothing was changed.
pub fn undo_refused(busy: &Busy) -> Value {
    match busy {
        Busy::Dream(running) => json!({
            "error": "dream_in_progress",
            "running": running.json(),
            "detail": format!(
                "A dream started by {} is running ({}), and a dream is never undone while one \
                 runs. Nothing was changed. Undo again once memory_dream(action=\"status\") shows \
                 running null; the latest run may then be that dream's, so look at \
                 memory_dream(action=\"runs\") first.",
                running.trigger.by(),
                running.phase_text()
            ),
        }),
        Busy::Undo => json!({
            "error": "undo_in_progress",
            "detail": "Another undo of a dream is running. This one changed nothing. Look at \
                       memory_dream(action=\"runs\") in a moment: the run it undid shows \
                       rolled_back, and undoing again would undo the run before it.",
        }),
    }
}

/// `done` as the write loop advances: `finish_at[i]` is how many pairs must
/// be written before memory `i` is done (0 for a memory nothing came from),
/// sorted, so the memories done after `written` pairs are a prefix.
pub fn finish_points(sources: impl Iterator<Item = Option<usize>>, n: usize) -> Vec<usize> {
    let mut at = vec![0usize; n];
    for (k, src) in sources.enumerate() {
        if let Some(i) = src.filter(|&i| i < n) {
            at[i] = k + 1;
        }
    }
    at.sort_unstable();
    at
}

/// The memories done once `written` pairs are written.
pub fn done_after(points: &[usize], written: usize) -> u64 {
    points.partition_point(|&p| p <= written) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_100() -> f64 {
        100.0
    }

    fn ok(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    /// The near miss: with no dream run since start the status reads two
    /// explicit nulls, nothing else.
    #[test]
    fn idle_reads_null_and_null() {
        let f = Flights::default();
        assert_eq!(f.view(), (Value::Null, Value::Null));
    }

    #[test]
    fn a_running_pass_shows_and_its_counters_advance() {
        let f = Flights::default();
        let flight = f.begin(Trigger::Sweep, 10.0).unwrap();
        let (running, last) = f.view();
        assert_eq!(running["trigger"], json!("sweep"));
        assert_eq!(running["started_at"], json!(10.0));
        assert_eq!(running["phase"], json!("pull"));
        assert!(running["pulled"].is_null());
        assert!(last.is_null());
        flight.advance(|p| {
            p.pulled = Some(40);
            p.phase = "write";
            p.done = 12;
        });
        let (running, _) = f.view();
        assert_eq!(running["pulled"], json!(40));
        assert_eq!(running["done"], json!(12));
        assert_eq!(running["phase"], json!("write"));
        drop(flight);
    }

    #[test]
    fn a_second_caller_is_refused_with_the_running_record() {
        let f = Flights::default();
        let flight = f.begin(Trigger::Mcp, 10.0).unwrap();
        flight.advance(|p| {
            p.pulled = Some(1);
            p.phase = "extract";
        });
        let Err(busy) = f.begin(Trigger::Rest, 11.0) else {
            panic!("a second flight was granted");
        };
        assert!(matches!(&busy, Busy::Dream(p) if p.trigger == Trigger::Mcp));
        let reply = skipped_reply(&busy);
        assert_eq!(reply["skipped"], json!("dream_in_progress"));
        assert_eq!(reply["pulled"], json!(0));
        assert_eq!(reply["claims"], json!(0));
        assert_eq!(reply["running"]["trigger"], json!("mcp"));
        assert_eq!(reply["running"]["started_at"], json!(10.0));
        let detail = reply["detail"].as_str().unwrap();
        assert!(detail.contains("an agent through memory_dream"), "{detail}");
        assert!(detail.contains("extracting 1 memory"), "{detail}");
        assert!(detail.contains("last_run"), "{detail}");
        // The refused request is not queued: say so, and when to run again.
        assert!(
            detail.contains("did not run and was not queued"),
            "{detail}"
        );
        assert!(detail.contains("run again after that"), "{detail}");
        assert!(!detail.contains("nothing to retry"), "{detail}");
        drop(flight);
        assert!(
            f.begin(Trigger::Rest, 12.0).is_ok(),
            "the flight was released"
        );
    }

    /// An undo and a dream take the same flight, and the refused one is told
    /// who holds it; the undo leaves no trace in the dreams' record.
    #[test]
    fn an_undo_holds_the_flight_and_is_no_dream() {
        let f = Flights::default();
        let undo = f.begin_undo().unwrap();
        assert_eq!(f.view(), (Value::Null, Value::Null));
        assert_eq!(f.begin(Trigger::Mcp, 1.0).err(), Some(Busy::Undo));
        assert_eq!(f.begin_undo().err(), Some(Busy::Undo));
        let reply = skipped_reply(&Busy::Undo);
        assert_eq!(reply["skipped"], json!("undo_in_progress"));
        let refused = undo_refused(&Busy::Undo);
        assert_eq!(refused["error"], json!("undo_in_progress"));
        drop(undo);
        assert_eq!(f.view(), (Value::Null, Value::Null));

        let flight = f.begin(Trigger::Mcp, 2.0).unwrap();
        let busy = f.begin_undo().err().expect("an undo beside a dream");
        let refused = undo_refused(&busy);
        assert_eq!(refused["error"], json!("dream_in_progress"));
        assert_eq!(refused["running"]["trigger"], json!("mcp"));
        let detail = refused["detail"].as_str().unwrap();
        assert!(detail.contains("Nothing was changed"), "{detail}");
        drop(flight);
        assert!(f.begin_undo().is_ok(), "the flight was released");
    }

    #[test]
    fn success_clears_running_and_records_the_result() {
        let f = Flights::default();
        let flight = f.begin(Trigger::Rest, 10.0).unwrap().with_clock(at_100);
        flight.finish(&Ok(ok(json!({"pulled": 3, "claims": 5, "quarantined": 0}))));
        let (running, last) = f.view();
        assert!(running.is_null());
        assert_eq!(last["outcome"], json!("finished"));
        assert_eq!(last["trigger"], json!("rest"));
        assert_eq!(last["started_at"], json!(10.0));
        assert_eq!(last["finished_at"], json!(100.0));
        assert_eq!(last["pulled"], json!(3));
        assert_eq!(last["claims"], json!(5));
        assert_eq!(last["member_added_with_contained"], json!(0));
        assert_eq!(last["literal_exempt_confirmed"], json!(0));
    }

    /// How often the literal gate's exemption confirmed a member (#2352)
    /// shows in the status, as the contained-member tally does.
    #[test]
    fn the_exempt_confirm_count_reaches_the_last_run() {
        let f = Flights::default();
        let flight = f.begin(Trigger::Rest, 10.0).unwrap();
        flight.finish(&Ok(ok(json!({"pulled": 2, "claims": 3,
                                    "literal_exempt_confirmed": 2}))));
        assert_eq!(f.view().1["literal_exempt_confirmed"], json!(2));
        let flight = f.begin(Trigger::Mcp, 20.0).unwrap();
        flight.finish(&Err(ToolError::refused("dream_disabled", None)));
        assert_eq!(f.view().1["literal_exempt_confirmed"], json!(null));
    }

    /// The dream tally of adds beside a contained member (#2352 step 3) shows
    /// in the status; a run that gave no result shows null.
    #[test]
    fn the_contained_member_tally_reaches_the_last_run() {
        let f = Flights::default();
        let flight = f.begin(Trigger::Rest, 10.0).unwrap();
        flight.finish(&Ok(ok(json!({"pulled": 2, "claims": 3,
                                    "member_added_with_contained": 2}))));
        assert_eq!(f.view().1["member_added_with_contained"], json!(2));
        let flight = f.begin(Trigger::Mcp, 20.0).unwrap();
        flight.finish(&Err(ToolError::refused("dream_disabled", None)));
        assert_eq!(f.view().1["member_added_with_contained"], json!(null));
        let flight = f.begin(Trigger::Sweep, 30.0).unwrap();
        flight.finish(&Ok(ok(json!({"pulled": 0, "claims": 0,
                                    "error": "dream_tracking_error"}))));
        assert_eq!(f.view().1["member_added_with_contained"], json!(0));
        // An acknowledgement failure kept its writes: its adds are reported,
        // because the batch pulled again only confirms them.
        let flight = f.begin(Trigger::Sweep, 40.0).unwrap();
        let kept = json!({"pulled": 2, "claims": 2, "error": "commit_failed",
                          "acknowledgement_failed": true, "member_added_with_contained": 1});
        flight.finish(&Ok(ok(kept)));
        assert_eq!(f.view().1["member_added_with_contained"], json!(1));
        let flight = f.begin(Trigger::Sweep, 50.0).unwrap();
        flight.finish(&Ok(ok(json!({"error": "internal"}))));
        assert_eq!(f.view().1["member_added_with_contained"], json!(null));
    }

    #[test]
    fn a_hold_or_a_failure_clears_running_too() {
        let f = Flights::default();
        let flight = f.begin(Trigger::Sweep, 10.0).unwrap();
        let held = json!({"pulled": 2, "claims": 0, "extractor_failed": true,
                          "hold_phase": "extract",
                          "extractor_error": {"reason": "extractor_error", "error": "HTTP 500"}});
        flight.finish(&Ok(ok(held)));
        let (running, last) = f.view();
        assert!(running.is_null());
        assert_eq!(last["outcome"], json!("held"));
        assert_eq!(last["hold_phase"], json!("extract"));
        assert_eq!(last["detail"], json!("HTTP 500"), "a hold keeps its cause");

        let flight = f.begin(Trigger::Sweep, 20.0).unwrap();
        let failed = json!({"pulled": 0, "claims": 0, "error": "dream_tracking_error",
                            "detail": "the tracking table is unreadable"});
        flight.finish(&Ok(ok(failed)));
        let (running, last) = f.view();
        assert!(running.is_null());
        assert_eq!(last["outcome"], json!("failed"));
        assert_eq!(last["error"], json!("dream_tracking_error"));
        assert_eq!(last["detail"], json!("the tracking table is unreadable"));

        let flight = f.begin(Trigger::Mcp, 25.0).unwrap();
        flight.finish(&Err(ToolError::refused(
            "dream_disabled",
            Some("dreaming is off"),
        )));
        let (_, last) = f.view();
        assert_eq!(last["error"], json!("dream_disabled"));
        assert_eq!(last["detail"], json!("dreaming is off"));

        let flight = f.begin(Trigger::Sweep, 30.0).unwrap();
        flight.finish(&Err(ToolError::Internal(anyhow::anyhow!("boom"))));
        let (running, last) = f.view();
        assert!(running.is_null());
        assert_eq!(last["outcome"], json!("failed"));
        assert_eq!(last["error"], json!("internal_error"));
        assert!(
            last["detail"].is_null(),
            "an internal cause stays in the log"
        );
    }

    /// A withdrawn pass frees the flight and leaves the last run as it was.
    #[test]
    fn a_withdrawn_pass_clears_running_and_keeps_last_run() {
        let f = Flights::default();
        let flight = f.begin(Trigger::Sweep, 10.0).unwrap().with_clock(at_100);
        flight.finish(&Ok(ok(json!({"pulled": 3, "claims": 5}))));
        let before = f.view().1;
        let flight = f.begin(Trigger::Rest, 200.0).unwrap();
        assert!(f.view().0.is_object());
        flight.withdraw();
        let (running, last) = f.view();
        assert!(running.is_null());
        assert_eq!(last, before);
        assert!(
            f.begin(Trigger::Rest, 201.0).is_ok(),
            "the flight was released"
        );
    }

    #[test]
    fn a_panic_mid_flight_leaves_no_running_dream() {
        let f = Flights::default();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let flight = f.begin(Trigger::Sweep, 10.0).unwrap();
            flight.advance(|p| p.phase = "write");
            panic!("mid-flight");
        }));
        assert!(caught.is_err());
        let (running, last) = f.view();
        assert!(running.is_null());
        assert_eq!(last["outcome"], json!("abandoned"));
        assert!(f.begin(Trigger::Sweep, 11.0).is_ok());
    }

    #[test]
    fn a_panic_holding_the_lock_does_not_strand_the_record() {
        let f = Flights::default();
        let flight = f.begin(Trigger::Sweep, 10.0).unwrap();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            flight.advance(|_| panic!("inside the lock"));
        }));
        assert!(caught.is_err());
        assert!(f.0.is_poisoned());
        drop(flight);
        let (running, last) = f.view();
        assert!(running.is_null());
        assert_eq!(last["outcome"], json!("abandoned"));
    }

    /// The sweep drops its pass at shutdown: a future polled into the flight
    /// and then dropped mid-await.
    #[tokio::test]
    async fn a_pass_dropped_mid_await_leaves_no_running_dream() {
        let f = std::sync::Arc::new(Flights::default());
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let f2 = f.clone();
        let pass = async move {
            let _flight = f2.begin(Trigger::Sweep, 10.0).unwrap();
            let _ = entered_tx.send(());
            std::future::pending::<()>().await;
        };
        let handle = tokio::spawn(pass);
        entered_rx.await.unwrap();
        assert!(f.view().0.is_object(), "running while the pass waits");
        handle.abort();
        let _ = handle.await;
        let (running, last) = f.view();
        assert!(running.is_null());
        assert_eq!(last["outcome"], json!("abandoned"));
    }

    #[test]
    fn done_counts_memories_whose_last_pair_is_written() {
        // Pairs from memories 1, 0, 1, none, 3; memory 2 gave nothing.
        let pts = finish_points([Some(1), Some(0), Some(1), None, Some(3)].into_iter(), 4);
        assert_eq!(done_after(&pts, 0), 1, "memory 2 is done before any write");
        assert_eq!(done_after(&pts, 1), 1);
        assert_eq!(done_after(&pts, 2), 2, "memory 0");
        assert_eq!(done_after(&pts, 3), 3, "memory 1");
        assert_eq!(done_after(&pts, 4), 3);
        assert_eq!(done_after(&pts, 5), 4, "memory 3");
    }

    #[test]
    fn the_skip_sentence_names_each_trigger_and_phase_without_a_clock() {
        for (t, by) in [
            (Trigger::Sweep, "the background sweep"),
            (Trigger::SessionEnd, "a session ending"),
            (Trigger::Rest, "the Console or the REST API"),
            (Trigger::Mcp, "an agent through memory_dream"),
        ] {
            let p = Progress::new(t, 10.0);
            let d = skipped_reply(&Busy::Dream(p.clone()))["detail"]
                .as_str()
                .unwrap()
                .to_string();
            assert!(d.contains(by), "{d}");
            assert!(d.contains("pulling the backlog"), "{d}");
            assert!(!d.contains("ago"), "{d}");
        }
        let mut p = Progress::new(Trigger::Sweep, 10.0);
        p.pulled = Some(40);
        p.phase = "write";
        p.done = 12;
        assert!(
            skipped_reply(&Busy::Dream(p.clone()))["detail"]
                .as_str()
                .unwrap()
                .contains("12 of 40 memories done")
        );
        p.phase = "extract_each";
        p.extracted = 3;
        assert!(
            skipped_reply(&Busy::Dream(p.clone()))["detail"]
                .as_str()
                .unwrap()
                .contains("one at a time, 3 of 40")
        );
    }
}
