//! The T3 ring state machine, phase 2a (spec
//! `docs/specs/2026-12-09-board-wake-across-hosts.md`, §4.4, §4.5, §4.8).
//!
//! A ring decided for a row whose `ring_mode` is `t3` is a
//! `coordination_wakes` row with `route = 't3'` and a `host_state`. It is
//! claimed by an executor that can carry it, fenced (`spawning`) just before
//! the executor runs `t3 thread send`, and reported once (`sent`, `unknown`,
//! `not_started` or `rejected`).
//!
//! Nothing here is a stored fact that can go stale: holds and covers are
//! derived from the covering ring's state at every read, lapses are applied
//! by the read that finds them due ([`apply_due`]), and the message's
//! `wake.receipt` is a cached view that every reader recomputes and
//! rewrites rather than trusts.

use super::db::{AgentRow, T3Agent};
use super::error::{BoardError, Result};
use super::store::{Event, random_hex};
use super::t3;
use super::wake;
use serde_json::{Map, Value, json};
use tokio_postgres::GenericClient;

/// A claim must reach its fence within this many seconds (§4.5).
pub const CLAIM_WINDOW: f64 = 20.0;
/// After the fence, `claim_until` is the claim plus this: the CLI's 30 s
/// timeout starts at most 20 s after the claim, so it ends inside it.
pub const SPAWN_WINDOW: f64 = 60.0;
/// The no-turn rule for a recipient detached at the fence fires this long
/// after the claim, at least 60 s after the spawn.
pub const DETACHED_NO_TURN: f64 = 80.0;
/// The no-turn rule for a recipient attached at the fence: two relays.
pub const ATTACHED_NO_TURN: f64 = 60.0;
/// Every cover ends this long after its spawn, whatever else is true.
pub const BACKSTOP: f64 = 1800.0;
/// The recipient's own shim may claim during an open turn this long after
/// the ring was due, its attachment opened, and any `retry_at`.
pub const OPEN_TURN_WAIT: f64 = 60.0;
/// A busy host can defer initial mail only until this age from the original due time.
const BUSY_LIMIT: f64 = 600.0;
/// A Stop-gate block holds every ring it took this long.
pub const GATE_HOLDOFF: f64 = 60.0;
/// The recipient's own shim retries its own faults after these delays.
pub const FAULT_BACKOFF: [f64; 2] = [20.0, 40.0];
/// The third fault at the recipient's own shim fails the ring.
pub const MAX_FAULTS: i32 = 3;
/// No running T3 server: retry after 20 s, doubling to 10 minutes.
pub const SERVER_BACKOFF_FIRST: f64 = 20.0;
pub const SERVER_BACKOFF_MAX: f64 = 600.0;
/// Spawns an hour per recipient row and per T3 thread (§4.5, caps): each
/// send can resume a whole session.
pub const CAP_PER_HOUR: i64 = 12;
/// A ring still unclaimed two recipient heartbeats after it was due, with
/// nobody able to carry it, is marked `unattended_at` (§4.8).
pub const UNATTENDED_AFTER: f64 = 40.0;

/// States before the fence: a claim can still be taken from them.
const BEFORE_FENCE: [&str; 3] = ["pending", "claimed", "not_started"];

const NOTE_SENT: &str = "The board sent the recipient's T3 Code thread a notice; the session \
     reads the mail in the turn it starts. Nothing to do.";
const NOTE_STARTING: &str = "The board is sending the recipient's T3 Code thread a notice now. \
     Nothing to do; do not resend.";
const NOTE_UNCONFIRMED: &str = "The board's notice to the recipient's T3 Code thread may have \
     been sent and accepted, but neither is confirmed. The board will not \
     send it again, and nor should you: if T3 Code accepted it, a second notice would start a \
     second turn. The mail stays queued for the recipient's next turn, which any later ring to \
     it starts; tell the maintainer if it is urgent.";
const NOTE_RETRYING: &str = "The notice to the recipient's T3 Code thread did not start; a \
     session on its machine retries it with backoff. Nothing to do.";
const NOTE_STAGGERED: &str = "The ring waits behind your other recent rings; your session sends \
     the notice when it is due. Nothing to do.";
const NOTE_HELD: &str = "A notice to this recipient is already in flight or has just been sent; \
     this ring follows if that notice does not start a turn that reads this mail. Nothing to do.";
const NOTE_RECIPIENT: &str = "The recipient's session is connected: it reads the mail before its \
     turn ends, or rings itself between turns. Nothing to do.";
const NOTE_CAP: &str = "The recipient's T3 Code thread has had the most board notices the board \
     sends in an hour, so no notice was sent; the mail stays queued for its next turn. Nothing \
     to do.";
const NOTE_SATISFIED: &str = "The wake is no longer needed (the mail was read, the grant is gone, \
     or the recipient's park no longer takes it), and no notice was sent. Nothing to do.";
/// `host_unattended` in phase 2a (§4.8).
pub const HOST_UNATTENDED_2A: &str = "Mail is queued. No connected Pseudolife session can ring \
     this recipient's T3 Code thread now. The ring waits until one can: the recipient's own \
     session attaching, or a send from a session on its machine.";
const HOST_SEND_FAILED: &str = "Mail is queued. The recipient's own session failed to send its \
     T3 Code notice three times, so the board no longer rings it through T3 Code until it \
     attaches again.";
const HOST_ROUTE_STALE: &str = "Mail is queued for the recipient's next session. T3 Code refused \
     its thread (not found, archived, or not a thread id), so no notice reaches it.";

/// The fence's snapshot of the recipient (§4.5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fence {
    pub attachment: Option<String>,
    pub generation: Option<i64>,
    pub attached: bool,
    pub turn: Option<i64>,
    pub running: bool,
}

/// One T3 ring with what its message join says.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ring {
    pub wake_id: i64,
    pub recipient: String,
    pub sender: String,
    pub message_id: String,
    pub reason: String,
    pub ring_at: f64,
    pub created_at: f64,
    /// Moved back to the listener (§4.5): no longer a T3 ring.
    pub listener: bool,
    pub state: String,
    pub origin: Option<String>,
    pub claimed_by: Option<String>,
    pub claim_token: Option<String>,
    pub claimed_at: Option<f64>,
    pub claim_until: Option<f64>,
    pub claim_generation: Option<i64>,
    pub attempts: i32,
    pub retry_at: Option<f64>,
    pub server_backoff: Option<f64>,
    pub spawned_at: Option<f64>,
    pub fence: Option<Fence>,
    pub cap_env: Option<String>,
    pub cap_thread: Option<String>,
    pub cap_reserved: bool,
    pub cap_charged: bool,
    pub sent_at: Option<f64>,
    pub host_run_id: Option<String>,
    pub host_error: Option<String>,
    pub served_at: Option<f64>,
    pub unattended_at: Option<f64>,
    pub acknowledged: bool,
    pub expires_at: f64,
    pub grant_held: bool,
    pub park_authorized: bool,
}

impl Ring {
    pub fn grant(&self) -> bool {
        self.reason == "lease_grant"
    }

    fn before_fence(&self) -> bool {
        BEFORE_FENCE.contains(&self.state.as_str())
    }

    fn clear_claim(&mut self) {
        self.claimed_by = None;
        self.claim_token = None;
        self.claimed_at = None;
        self.claim_until = None;
        self.claim_generation = None;
    }
}

/// An executor as one request presents it (§4.3, §4.5 `can_carry`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Executor {
    pub agent_id: String,
    pub env: Option<String>,
    pub suspended: bool,
    /// The row's principal is an owner principal now (stored owners only
    /// while the principal store is fresh).
    pub owner: bool,
}

impl Executor {
    pub fn of(row: &AgentRow, owners: &[String]) -> Executor {
        Executor {
            agent_id: row.agent_id.clone(),
            env: row.t3.executor_env.clone(),
            suspended: row.t3.executor_suspended,
            owner: owners.contains(&row.principal),
        }
    }

    /// Whether the declaration can execute anything at all.
    pub fn declared(&self) -> bool {
        self.env.is_some() && !self.suspended && self.owner
    }
}

// ---- predicates (pure) -----------------------------------------------------------

/// The park filters (§4.5 "Satisfied"): a live park refuses every ring but a
/// privileged one and one sent after it; a done park also needs a reopen
/// reason. A row without a park refuses nothing.
pub fn park_refuses(ring: &Ring, recipient: &AgentRow, now: f64) -> bool {
    let Some(park) = wake::live_park(recipient, now) else {
        return false;
    };
    if wake::PRIVILEGED_WAKE_REASONS.contains(&ring.reason.as_str()) {
        return false;
    }
    if park.park_reason == "done" {
        return !(wake::REOPEN_ROW_REASONS.contains(&ring.reason.as_str()) && ring.park_authorized);
    }
    !ring.park_authorized
}

/// The ring's purpose is gone: its mail acknowledged or expired, its grant
/// lost, or the park refuses it. Never activity or a read without `ack`.
pub fn satisfied(ring: &Ring, recipient: &AgentRow, now: f64) -> bool {
    ring.acknowledged
        || ring.expires_at <= now
        || (ring.grant() && !ring.grant_held)
        || park_refuses(ring, recipient, now)
}

fn fence_gen(f: &Fence) -> i64 {
    f.generation.unwrap_or(0)
}

/// An attachment of a later generation than the fence's opened.
pub fn later_attach(f: &Fence, t3: &T3Agent) -> bool {
    t3.attachment != f.attachment || t3.attach_gen.unwrap_or(0) > fence_gen(f)
}

/// The current attachment owns an end of a turn after the send (§4.5).
pub fn end_after(f: &Fence, t3: &T3Agent) -> bool {
    let (Some(end), Some(end_gen)) = (t3.end_turn, t3.end_gen) else {
        return false;
    };
    if t3.attachment.is_none() {
        return false;
    }
    if t3.attachment != f.attachment {
        return true;
    }
    end > f.turn.unwrap_or(-1)
        && (end_gen > fence_gen(f) || (f.attached && end_gen == fence_gen(f)))
}

/// The Stop gate's tag: the running turn's sequence and the marker's
/// attachment id and generation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GateTag {
    pub turn: Option<i64>,
    pub attachment: Option<String>,
    pub generation: Option<i64>,
}

/// The running turn the gate call names is after the send (§4.5). A tag
/// naming another attachment is after it whatever its sequence; an untagged
/// call is judged as the current attachment's.
pub fn running_after(f: &Fence, t3: &T3Agent, tag: &GateTag) -> bool {
    let attachment = tag.attachment.clone().or_else(|| t3.attachment.clone());
    if attachment != f.attachment {
        return true;
    }
    let generation = tag
        .generation
        .or_else(|| {
            (attachment == t3.attachment)
                .then_some(t3.attach_gen)
                .flatten()
        })
        .unwrap_or(0);
    let Some(turn) = tag.turn else {
        return false;
    };
    turn > f.turn.unwrap_or(-1)
        && (generation > fence_gen(f) || (f.attached && generation == fence_gen(f)))
}

/// A `sent` or `unknown` send's cover has ended (§4.5 "Covered").
pub fn cover_ended(cover: &Ring, recipient: &AgentRow, now: f64) -> bool {
    let (Some(f), Some(spawned)) = (&cover.fence, cover.spawned_at) else {
        return true;
    };
    let t3 = &recipient.t3;
    if spawned + BACKSTOP <= now || end_after(f, t3) {
        return true;
    }
    let claimed = cover.claimed_at.unwrap_or(spawned);
    if !f.attached && !later_attach(f, t3) && claimed + DETACHED_NO_TURN <= now {
        return true;
    }
    if f.attached && t3.attachment == f.attachment && t3.turn.unwrap_or(-1) <= f.turn.unwrap_or(-1)
    {
        let anchor = if f.running {
            t3.end_turn
                .filter(|e| *e >= f.turn.unwrap_or(-1))
                .and(t3.end_at)
        } else {
            Some(spawned)
        };
        if anchor.is_some_and(|a| a + ATTACHED_NO_TURN <= now) {
            return true;
        }
    }
    (f.attached || later_attach(f, t3)) && !t3::attached(recipient, now)
}

/// The ring covers the recipient's other mail rings now: one send in flight
/// or just sent per recipient. A lease grant never covers and is never held.
pub fn covering(cover: &Ring, recipient: &AgentRow, now: f64) -> bool {
    if cover.listener || cover.grant() || satisfied(cover, recipient, now) {
        return false;
    }
    match cover.state.as_str() {
        "claimed" | "spawning" => true,
        "sent" | "unknown" => !cover_ended(cover, recipient, now),
        _ => false,
    }
}

/// The covering ring that holds `ring`, if any.
pub fn held_by<'a>(
    ring: &Ring,
    rings: &'a [Ring],
    recipient: &AgentRow,
    now: f64,
) -> Option<&'a Ring> {
    if ring.grant() || !matches!(ring.state.as_str(), "pending" | "not_started") {
        return None;
    }
    rings
        .iter()
        .find(|c| c.wake_id != ring.wake_id && covering(c, recipient, now))
}

/// `can_carry(executor, ring)` (§4.5): one predicate for claims, settle and
/// receipts. With `timing` off it answers who can carry the ring at all,
/// without the heartbeat and open-turn clauses. The originator carries only
/// for a recipient that has [`t3::returned`]; an attached one always has.
pub fn can_carry(
    exec: &Executor,
    ring: &Ring,
    recipient: &AgentRow,
    now: f64,
    timing: bool,
) -> bool {
    if !exec.declared() || exec.env != recipient.host_env || recipient.host_env.is_none() {
        return false;
    }
    let attached = t3::attached(recipient, now);
    if exec.agent_id == recipient.agent_id {
        if !attached {
            return false;
        }
        if !timing || !t3::turn_open(&recipient.t3) {
            return true;
        }
        let opened = recipient.t3.opened_at.unwrap_or(now);
        let due = (ring.ring_at + OPEN_TURN_WAIT)
            .max(opened + OPEN_TURN_WAIT)
            .max(ring.retry_at.unwrap_or(f64::MIN));
        return now >= due;
    }
    ring.origin.as_deref() == Some(exec.agent_id.as_str()) && !attached && t3::returned(recipient)
}

/// A lapse the read applies (§4.5 "Lapses apply when read").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lapse {
    /// The claim passed `claim_until` before its fence.
    Pending,
    /// The claim passed `claim_until` in `spawning`: T3 may have accepted.
    Unknown,
    Satisfied,
    /// The row left the T3 path: the ring goes back to the listener.
    Listener,
}

pub fn lapse(ring: &Ring, recipient: &AgentRow, now: f64) -> Option<Lapse> {
    if ring.listener {
        return None;
    }
    if ring.state == "spawning" {
        return ring
            .claim_until
            .is_some_and(|u| u <= now)
            .then_some(Lapse::Unknown);
    }
    if !ring.before_fence() {
        return None;
    }
    if !recipient.t3.ring_mode_t3 {
        return Some(Lapse::Listener);
    }
    if satisfied(ring, recipient, now) {
        return Some(Lapse::Satisfied);
    }
    (ring.state == "claimed" && ring.claim_until.is_some_and(|u| u <= now))
        .then_some(Lapse::Pending)
}

/// Apply a lapse to the ring.
pub fn apply_lapse(ring: &mut Ring, l: Lapse) {
    match l {
        Lapse::Pending => {
            ring.state = "pending".into();
            ring.clear_claim();
        }
        Lapse::Unknown => {
            ring.state = "unknown".into();
            ring.host_error = Some("lapsed".into());
            // Terminal: no report is taken any more, so the token goes.
            ring.claim_token = None;
        }
        Lapse::Satisfied => {
            ring.state = "satisfied".into();
            ring.cap_reserved = false;
            ring.clear_claim();
        }
        Lapse::Listener => {
            ring.listener = true;
            ring.cap_reserved = false;
            ring.retry_at = None;
            ring.clear_claim();
        }
    }
}

/// A claim may be offered on the ring now, timing and state alone.
pub fn claimable(ring: &Ring, now: f64) -> bool {
    !ring.listener
        && ring.ring_at <= now
        && matches!(ring.state.as_str(), "pending" | "not_started")
        && ring.retry_at.is_none_or(|r| r <= now)
}

/// Who can carry a ring at all now, for its receipt (§4.8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Carriers {
    /// The recipient's own shim, attached.
    pub recipient: bool,
    /// The ring's originator, the recipient detached.
    pub origin: bool,
}

/// The receipt for the ring as it stands (§4.8). `owner` says whether the
/// viewer (the message's sender) has the recipient row's own principal,
/// which alone gets the route's ids and the fallback that names them.
pub fn receipt(
    ring: &Ring,
    held: bool,
    carriers: Carriers,
    recipient: &AgentRow,
    owner: bool,
    now: f64,
) -> Map<String, Value> {
    let pending = |reason: &str, note: &str| {
        let mut m = Map::new();
        m.insert("decision".into(), json!("pending"));
        m.insert("reason".into(), json!(reason));
        m.insert("route".into(), json!(t3::T3));
        m.insert("note".into(), json!(note));
        m
    };
    let with = |decision: &str, reason: &str, note: &str| {
        let mut m = Map::new();
        m.insert("decision".into(), json!(decision));
        m.insert("reason".into(), json!(reason));
        m.insert("route".into(), json!(t3::T3));
        m.insert("note".into(), json!(note));
        m
    };
    let no_path = |reason: &str, text: &str, ids: bool| {
        let mut m = Map::new();
        m.insert("decision".into(), json!("no_path"));
        m.insert("reason".into(), json!(reason));
        m.insert("route".into(), json!(t3::T3));
        m.insert("queued".into(), json!(true));
        m.insert(
            "last_activity".into(),
            super::canon::float_value(recipient.last_activity),
        );
        if owner && ids && t3::returned(recipient) {
            m.insert(
                "fallback".into(),
                json!(format!("{text} {}", wake::HOST_FALLBACK_OWNER)),
            );
            m.insert(
                "fallback_paths".into(),
                json!(wake::FALLBACK_PATHS_HOST_OWNER),
            );
            // A superseded row keeps its ids only to name its thread's
            // current session (#2478); a receipt names no route it lost.
            let held = !super::succession::superseded(recipient);
            m.insert(
                "host_thread_id".into(),
                json!(recipient.host_thread_id.as_ref().filter(|_| held)),
            );
            m.insert(
                "host_env".into(),
                json!(recipient.host_env.as_ref().filter(|_| held)),
            );
        } else {
            m.insert(
                "fallback".into(),
                json!(format!("{text} {}", wake::HOST_FALLBACK_OTHER)),
            );
            m.insert("fallback_paths".into(), json!([]));
        }
        m
    };
    // After a restore the stored state is from before it, whatever it says:
    // unread mail waits for the recipient's own session (#2576).
    if !t3::returned(recipient)
        && !ring.acknowledged
        && ring.expires_at > now
        && ring.state != "satisfied"
    {
        return no_path("host_unattended", wake::HOST_RESTORED, false);
    }
    match ring.state.as_str() {
        "sent" => with("rung", "host_sent", NOTE_SENT),
        "spawning" => with("rung", "host_starting", NOTE_STARTING),
        "claimed" => pending("host_starting", NOTE_STARTING),
        "unknown" => with("rung", "host_unconfirmed", NOTE_UNCONFIRMED),
        "rejected" => no_path("host_route_stale", HOST_ROUTE_STALE, false),
        "failed" => no_path("host_send_failed", HOST_SEND_FAILED, true),
        "capped" => with("capped", "host_cap", NOTE_CAP),
        "satisfied" => with("not_needed", "host_satisfied", NOTE_SATISFIED),
        _ => {
            if held {
                pending("held", NOTE_HELD)
            } else if ring.state == "not_started"
                && ring.server_backoff.is_some()
                && (carriers.recipient || carriers.origin)
            {
                pending("host_retrying", NOTE_RETRYING)
            } else if carriers.recipient {
                if ring.attempts > 0 && ring.retry_at.is_some_and(|r| r > now) {
                    pending("host_retrying", NOTE_RETRYING)
                } else {
                    pending("recipient_executor", NOTE_RECIPIENT)
                }
            } else if carriers.origin {
                if ring.ring_at > now {
                    pending("staggered", NOTE_STAGGERED)
                } else {
                    pending("host_starting", NOTE_STARTING)
                }
            } else {
                no_path("host_unattended", HOST_UNATTENDED_2A, true)
            }
        }
    }
}

// ---- reports (pure) ---------------------------------------------------------------

/// A `host_report` as the shim sends it (§4.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub wake_id: i64,
    pub token: String,
    pub state: String,
    pub run_id: Option<String>,
    pub error: Option<String>,
}

/// Transitions `host_report` may make from a stored state (§4.5's table).
pub fn transition_allowed(from: &str, to: &str) -> bool {
    matches!(
        (from, to),
        ("claimed", "spawning" | "not_started")
            | ("spawning", "sent" | "unknown" | "not_started" | "rejected")
    )
}

/// `not_started` errors that are not the executor's fault: no running T3
/// server (retried with backoff), and a launch the shim dropped because its
/// own 25 s deadline passed or its fence got no answer.
pub const NO_SERVER: &str = "no_server";
pub const LATE: &str = "late";

fn report_invalid(detail: &str, param: &str) -> BoardError {
    BoardError::full(
        "invalid_host_report",
        Some(detail.to_string()),
        Some(param),
        None,
        Some("host_report"),
    )
}

/// Parse a `host_report`'s parameters, refusing every shape the shim does
/// not send.
pub fn parse_report(params: &Map<String, Value>) -> Result<Report> {
    let wake_id = params
        .get("wake_id")
        .and_then(Value::as_i64)
        .filter(|w| *w >= 1)
        .ok_or_else(|| report_invalid("wake_id must be a positive integer", "wake_id"))?;
    let token = params
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| t3::attachment_tag(t))
        .ok_or_else(|| report_invalid("token must be the claim's 32-character token", "token"))?
        .to_string();
    let state = params
        .get("state")
        .and_then(Value::as_str)
        .filter(|s| ["spawning", "sent", "unknown", "not_started", "rejected"].contains(s))
        .ok_or_else(|| {
            report_invalid(
                "state must be spawning, sent, unknown, not_started or rejected",
                "state",
            )
        })?
        .to_string();
    let text = |key: &str, max: usize, ok: fn(u8) -> bool| -> Result<Option<String>> {
        match params.get(key).filter(|v| !v.is_null()) {
            None => Ok(None),
            Some(Value::String(s)) if !s.is_empty() && s.len() <= max && s.bytes().all(ok) => {
                Ok(Some(s.clone()))
            }
            Some(_) => Err(report_invalid(
                &format!("{key} must be 1 to {max} characters of its admitted class"),
                key,
            )),
        }
    };
    let run_id = text("run_id", 200, |b| {
        b.is_ascii_alphanumeric() || b"_-.:%".contains(&b)
    })?;
    let error = text("error", 40, |b| b.is_ascii_lowercase() || b == b'_')?;
    Ok(Report {
        wake_id,
        token,
        state,
        run_id,
        error,
    })
}

/// What a `not_started` report does to the ring (§4.3, §4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotStarted {
    /// Back to claimable at `retry_at`, no fault.
    Retry,
    /// The recipient's own shim's third fault: `failed`, mode withdrawn.
    Failed,
    /// An originator's fault: it is suspended until it attaches again.
    SuspendOrigin,
}

/// Apply a `not_started` report from `by` to the ring.
pub fn not_started(ring: &mut Ring, by: &str, error: Option<&str>, now: f64) -> NotStarted {
    if ring.cap_charged {
        ring.cap_charged = false;
        if ring.grant() {
            ring.cap_reserved = true;
        }
    }
    let own = by == ring.recipient;
    ring.clear_claim();
    ring.fence = None;
    ring.spawned_at = None;
    ring.state = "not_started".into();
    match error {
        Some(NO_SERVER) => {
            let backoff = ring
                .server_backoff
                .map_or(SERVER_BACKOFF_FIRST, |b| (b * 2.0).min(SERVER_BACKOFF_MAX));
            ring.server_backoff = Some(backoff);
            ring.retry_at = Some(now + backoff);
            NotStarted::Retry
        }
        Some(LATE) => NotStarted::Retry,
        _ if own => {
            ring.attempts += 1;
            if ring.attempts >= MAX_FAULTS {
                // Terminal without a spawn: a grant's slot is freed (§4.5).
                ring.state = "failed".into();
                ring.cap_reserved = false;
                NotStarted::Failed
            } else {
                ring.retry_at = Some(now + FAULT_BACKOFF[(ring.attempts - 1) as usize]);
                NotStarted::Retry
            }
        }
        _ => NotStarted::SuspendOrigin,
    }
}

/// The fence's snapshot of the recipient now.
pub fn snapshot(recipient: &AgentRow, now: f64) -> Fence {
    let t3 = &recipient.t3;
    Fence {
        attachment: t3.attachment.clone(),
        generation: t3.attach_gen,
        attached: t3::attached(recipient, now),
        turn: t3.turn,
        running: t3::turn_running(t3),
    }
}

// ---- storage ------------------------------------------------------------------------

const RING_SELECT: &str = "SELECT w.wake_id,w.recipient_agent_id,w.sender_agent_id,w.message_id,\
     w.reason,w.ring_at,w.created_at,coalesce(w.host_state,''),w.origin_agent_id,w.claimed_by,\
     w.claim_token,w.claimed_at,w.claim_until,w.claim_generation,w.host_attempts,w.retry_at,\
     w.server_backoff,w.spawned_at,w.fence_attachment,w.fence_generation,w.fence_attached,\
     w.fence_turn,w.fence_running,w.cap_env,w.cap_thread,w.cap_reserved,w.cap_charged,\
     w.sent_at,w.host_run_id,w.host_error,w.served_at,w.unattended_at,\
     m.acknowledged_at IS NOT NULL AS acknowledged,coalesce(m.expires_at,0) AS expires_at,\
     (w.reason<>'lease_grant' OR EXISTS (SELECT 1 FROM coordination_leases l \
     WHERE l.holder_agent_id=w.recipient_agent_id AND l.expires_at>$2 \
     AND m.request_id='lease-grant:'||l.fence::text)) AS grant_held,\
     ($3::bigint IS NOT NULL AND EXISTS (SELECT 1 FROM coordination_events s \
     WHERE s.event='send' AND s.message_id=w.message_id AND s.seq>$3)) AS park_authorized \
     FROM coordination_wakes w LEFT JOIN coordination_messages m \
     ON m.message_id=w.message_id AND m.recipient_agent_id=w.recipient_agent_id";

fn ring_from_row(r: &tokio_postgres::Row) -> Ring {
    let fence_attached: Option<bool> = r.get(20);
    Ring {
        wake_id: r.get(0),
        recipient: r.get(1),
        sender: r.get(2),
        message_id: r.get(3),
        reason: r.get(4),
        ring_at: r.get(5),
        created_at: r.get(6),
        listener: false,
        state: r.get(7),
        origin: r.get(8),
        claimed_by: r.get(9),
        claim_token: r.get(10),
        claimed_at: r.get(11),
        claim_until: r.get(12),
        claim_generation: r.get(13),
        attempts: r.get(14),
        retry_at: r.get(15),
        server_backoff: r.get(16),
        spawned_at: r.get(17),
        fence: fence_attached.map(|attached| Fence {
            attachment: r.get(18),
            generation: r.get(19),
            attached,
            turn: r.get(21),
            running: r.get::<_, Option<bool>>(22).unwrap_or(false),
        }),
        cap_env: r.get(23),
        cap_thread: r.get(24),
        cap_reserved: r.get(25),
        cap_charged: r.get(26),
        sent_at: r.get(27),
        host_run_id: r.get(28),
        host_error: r.get(29),
        served_at: r.get(30),
        unattended_at: r.get(31),
        acknowledged: r.get(32),
        expires_at: r.get(33),
        grant_held: r.get(34),
        park_authorized: r.get(35),
    }
}

/// The recipient's T3 rings a read must consider: every ring before or at
/// the fence, and every other whose mail is still unread (covers, the Stop
/// gate's terminal states), in wake order, locked.
async fn load(c: &impl GenericClient, recipient: &AgentRow, now: f64) -> Result<Vec<Ring>> {
    let seq = wake::park_seq(c, recipient, now).await?;
    let sql = format!(
        "{RING_SELECT} WHERE w.recipient_agent_id=$1 AND w.route='t3' \
         AND (w.host_state IN ('pending','claimed','spawning','not_started') \
         OR (m.acknowledged_at IS NULL AND m.expires_at>$2)) ORDER BY w.wake_id FOR UPDATE OF w"
    );
    Ok(c.query(&sql, &[&recipient.agent_id, &now, &seq])
        .await?
        .iter()
        .map(ring_from_row)
        .collect())
}

/// One ring by id, with its recipient's park view.
async fn load_one(
    c: &impl GenericClient,
    recipient: &AgentRow,
    wake_id: i64,
    now: f64,
) -> Result<Option<Ring>> {
    let seq = wake::park_seq(c, recipient, now).await?;
    let sql =
        format!("{RING_SELECT} WHERE w.wake_id=$1 AND w.recipient_agent_id=$4 FOR UPDATE OF w");
    // `$1` is the wake id here; the select's own `$2`/`$3` keep their roles.
    Ok(
        c.query_opt(&sql, &[&wake_id, &now, &seq, &recipient.agent_id])
            .await?
            .as_ref()
            .map(ring_from_row),
    )
}

/// Write every mutable column of the ring.
async fn write(c: &impl GenericClient, ring: &Ring) -> Result<()> {
    let f = ring.fence.clone();
    let route = if ring.listener { "listener" } else { t3::T3 };
    let state: Option<&str> = (!ring.listener).then_some(ring.state.as_str());
    c.execute(
        "UPDATE coordination_wakes SET route=$1,host_state=$2,claimed_by=$3,claim_token=$4,\
         claimed_at=$5,claim_until=$6,claim_generation=$7,host_attempts=$8,retry_at=$9,\
         server_backoff=$10,spawned_at=$11,fence_attachment=$12,fence_generation=$13,\
         fence_attached=$14,fence_turn=$15,fence_running=$16,cap_env=$17,cap_thread=$18,\
         cap_reserved=$19,cap_charged=$20,sent_at=$21,host_run_id=$22,host_error=$23,\
         served_at=$24,unattended_at=$25 WHERE wake_id=$26",
        &[
            &route,
            &state,
            &ring.claimed_by,
            &ring.claim_token,
            &ring.claimed_at,
            &ring.claim_until,
            &ring.claim_generation,
            &ring.attempts,
            &ring.retry_at,
            &ring.server_backoff,
            &ring.spawned_at,
            &f.as_ref().and_then(|f| f.attachment.clone()),
            &f.as_ref().and_then(|f| f.generation),
            &f.as_ref().map(|f| f.attached),
            &f.as_ref().and_then(|f| f.turn),
            &f.as_ref().map(|f| f.running),
            &ring.cap_env,
            &ring.cap_thread,
            &ring.cap_reserved,
            &ring.cap_charged,
            &ring.sent_at,
            &ring.host_run_id,
            &ring.host_error,
            &ring.served_at,
            &ring.unattended_at,
            &ring.wake_id,
        ],
    )
    .await?;
    Ok(())
}

fn ring_event(ring: &Ring, what: &str) -> Event {
    let state = if ring.listener {
        t3::LISTENER
    } else {
        ring.state.as_str()
    };
    Event::new(
        "host_ring",
        &json!({"wake_id": ring.wake_id, "state": state, "via": what}),
    )
    .actor("daemon")
    .agent(&ring.recipient)
    .message(&ring.message_id)
}

/// The recipient row, locked.
pub async fn recipient_row(c: &impl GenericClient, agent_id: &str) -> Result<Option<AgentRow>> {
    Ok(c.query_opt(
        "SELECT * FROM coordination_agents WHERE agent_id=$1 FOR UPDATE",
        &[&agent_id],
    )
    .await?
    .map(|r| AgentRow::from_row(&r)))
}

/// Who can carry a ring at all now (§4.8), each executor's ownership from
/// `owners`.
async fn carriers(
    c: &impl GenericClient,
    ring: &Ring,
    recipient: &AgentRow,
    owners: &[String],
    now: f64,
) -> Result<Carriers> {
    let own = Executor::of(recipient, owners);
    let mut out = Carriers {
        recipient: can_carry(&own, ring, recipient, now, false),
        origin: false,
    };
    if let Some(origin) = ring.origin.as_deref().filter(|o| *o != recipient.agent_id)
        && let Some(row) = c
            .query_opt(
                "SELECT * FROM coordination_agents WHERE agent_id=$1 AND credential_hash IS NOT NULL",
                &[&origin],
            )
            .await?
    {
        // An originator whose session ended keeps its credential and
        // declaration, but nothing of it can claim until it attaches again,
        // so it carries nothing now (§4.9 case 2: the ring gets
        // `unattended_at`). Its right to claim after a reconnect is
        // `can_carry`'s, unchanged.
        let row = AgentRow::from_row(&row);
        let exec = Executor::of(&row, owners);
        out.origin = t3::attached(&row, now) && can_carry(&exec, ring, recipient, now, false);
    }
    Ok(out)
}

/// Apply every lapse and audit mark due on the recipient's rings, in the
/// caller's transaction (§4.5 "Lapses apply when read"). Every read of ring
/// state and every write that changes the recipient's liveness calls this
/// first, after applying the request's own reports. Returns the rings still
/// on the T3 path.
pub async fn apply_due(
    c: &impl GenericClient,
    recipient: &AgentRow,
    owners: &[String],
    now: f64,
    events: &mut Vec<Event>,
) -> Result<Vec<Ring>> {
    let mut rings = load(c, recipient, now).await?;
    for ring in rings.iter_mut() {
        if let Some(l) = lapse(ring, recipient, now) {
            apply_lapse(ring, l);
            write(c, ring).await?;
            events.push(ring_event(ring, "lapse"));
        }
    }
    rings.retain(|r| !r.listener);
    for i in 0..rings.len() {
        let ring = &rings[i];
        if ring.unattended_at.is_some()
            || !matches!(ring.state.as_str(), "pending" | "not_started")
            || held_by(ring, &rings, recipient, now).is_some()
            || (ring.ring_at + UNATTENDED_AFTER > now && t3::attached(recipient, now))
        {
            continue;
        }
        let who = carriers(c, ring, recipient, owners, now).await?;
        if !who.recipient && !who.origin {
            rings[i].unattended_at = Some(now);
            write(c, &rings[i]).await?;
        }
    }
    Ok(rings)
}

/// Spawns charged or reserved in the last hour for the recipient row or its
/// T3 thread, other than `except`.
async fn cap_used(
    c: &impl GenericClient,
    recipient: &AgentRow,
    except: i64,
    now: f64,
) -> Result<i64> {
    // Charged and reserved rings, plus grants a settle reserved a slot for
    // whose ring the drain has not made yet (the reservation is in the
    // grant's event; it is freed when the grant lapses unsent).
    Ok(c.query_one(
        "SELECT (SELECT count(*) FROM coordination_wakes WHERE route='t3' \
         AND (cap_charged OR cap_reserved) AND coalesce(spawned_at,created_at)>$1 \
         AND wake_id<>$2 AND (recipient_agent_id=$3 OR (cap_env=$4 AND cap_thread=$5))) \
         + (SELECT count(*) FROM coordination_events e JOIN coordination_leases l \
         ON l.holder_agent_id=e.agent_id AND l.fence::text=e.payload::jsonb->>'fence' \
         AND l.expires_at>$6 WHERE e.event='lease_grant' AND e.created_at>$1 \
         AND e.payload::jsonb ? 't3' AND (e.agent_id=$3 \
         OR (e.payload::jsonb->'t3'->>'env'=$4 AND e.payload::jsonb->'t3'->>'thread'=$5)) \
         AND NOT EXISTS (SELECT 1 FROM coordination_messages m \
         WHERE m.recipient_agent_id=l.holder_agent_id \
         AND m.request_id='lease-grant:'||l.fence::text))",
        &[
            &(now - 3600.0),
            &except,
            &recipient.agent_id,
            &recipient.host_env,
            &recipient.host_thread_id,
            &now,
        ],
    )
    .await?
    .get(0))
}

/// What a settle knows about who can ring a T3 waiter (4.6): the owner
/// principals, its authenticated caller as a possible originator (none for
/// prune, an instance-less listing or an expiry), and whether the grant
/// drain can run in this request.
#[derive(Debug, Clone, Default)]
pub struct SettleCarrier {
    pub owners: Vec<String>,
    pub caller: Option<Executor>,
    pub drain_ready: bool,
}

/// The T3 test that replaces the recency test for a waiter on the T3 path
/// (4.6): a free cap slot, and either its own shim attached and able to
/// carry, or a live park with the settle's caller able to carry as the
/// grant's originator while the drain can run. Returns the reservation the
/// grant's event records, or `None` to pass the waiter over (its ticket is
/// kept). `unsaved` is the settle's events not yet appended: a grant made
/// earlier in the same transaction holds its slot there, where `cap_used`
/// cannot see it, so two grants in one settle cannot share the last slot.
pub async fn grantable(
    c: &impl GenericClient,
    waiter: &AgentRow,
    carrier: &SettleCarrier,
    now: f64,
    unsaved: &[Event],
) -> Result<Option<Value>> {
    let probe = Ring {
        recipient: waiter.agent_id.clone(),
        reason: "lease_grant".into(),
        ring_at: now,
        origin: carrier.caller.as_ref().map(|e| e.agent_id.clone()),
        ..Ring::default()
    };
    let carried = if t3::attached(waiter, now) {
        can_carry(
            &Executor::of(waiter, &carrier.owners),
            &probe,
            waiter,
            now,
            false,
        )
    } else {
        wake::live_park(waiter, now).is_some()
            && carrier.drain_ready
            && carrier
                .caller
                .as_ref()
                .is_some_and(|e| can_carry(e, &probe, waiter, now, false))
    };
    if !carried
        || cap_used(c, waiter, -1, now).await? + unsaved_reservations(unsaved, waiter)
            >= CAP_PER_HOUR
    {
        return Ok(None);
    }
    Ok(Some(json!({
        "env": waiter.host_env,
        "thread": waiter.host_thread_id,
        "origin": probe.origin,
    })))
}

/// Grants in `unsaved` that reserved a slot on the waiter's row or T3
/// thread, matched as `cap_used` matches an appended grant event.
fn unsaved_reservations(unsaved: &[Event], waiter: &AgentRow) -> i64 {
    let same_thread = |t3: &Value| {
        waiter.host_env.is_some()
            && waiter.host_thread_id.is_some()
            && t3["env"].as_str() == waiter.host_env.as_deref()
            && t3["thread"].as_str() == waiter.host_thread_id.as_deref()
    };
    unsaved
        .iter()
        .filter(|e| e.event == "lease_grant")
        .filter_map(|e| {
            let payload: Value = serde_json::from_str(&e.payload).ok()?;
            let t3 = payload.get("t3")?.clone();
            (e.agent_id == waiter.agent_id || same_thread(&t3)).then_some(())
        })
        .count() as i64
}

/// The reservation and originator a settle recorded for the grant with this
/// fence (4.3, 4.5), for the drain's ring: `(reserved, origin)`.
pub async fn grant_reservation(
    c: &impl GenericClient,
    holder: &str,
    fence: i64,
) -> Result<(bool, Option<String>)> {
    let row = c
        .query_opt(
            "SELECT payload::jsonb->'t3'->>'origin' FROM coordination_events \
             WHERE event='lease_grant' AND agent_id=$1 AND payload::jsonb->>'fence'=$2 \
             AND payload::jsonb ? 't3' ORDER BY seq DESC LIMIT 1",
            &[&holder, &fence.to_string()],
        )
        .await?;
    Ok(match row {
        Some(r) => (true, r.get::<_, Option<String>>(0)),
        None => (false, None),
    })
}

async fn cap_free(
    c: &impl GenericClient,
    ring: &Ring,
    recipient: &AgentRow,
    now: f64,
) -> Result<bool> {
    Ok(ring.cap_reserved || cap_used(c, recipient, ring.wake_id, now).await? < CAP_PER_HOUR)
}

/// Claim selection for the caller (§4.5): at most one mail claim per
/// recipient plus its lease grants, privileged first. Each recipient whose
/// rings the caller could carry gets its due lapses applied first. Returns
/// the `host_claims` entries (§4.4).
pub async fn claim(
    c: &impl GenericClient,
    caller: &AgentRow,
    owners: &[String],
    now: f64,
    events: &mut Vec<Event>,
    probe_busy: bool,
) -> Result<Vec<Value>> {
    let exec = Executor::of(caller, owners);
    if !exec.declared() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = c
        .query(
            "SELECT DISTINCT recipient_agent_id FROM coordination_wakes WHERE route='t3' \
             AND host_state IN ('pending','claimed','not_started') \
             AND (origin_agent_id=$1 OR recipient_agent_id=$1) ORDER BY 1",
            &[&caller.agent_id],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let mut claims = Vec::new();
    for id in ids {
        let Some(recipient) = recipient_row(c, &id).await? else {
            continue;
        };
        if recipient.host_env != exec.env {
            continue;
        }
        let mut rings = apply_due(c, &recipient, owners, now, events).await?;
        if !recipient.t3.ring_mode_t3 {
            continue;
        }
        let mut mail_held = rings.iter().any(|r| covering(r, &recipient, now));
        let mut order: Vec<usize> = (0..rings.len()).collect();
        order.sort_by_key(|&i| {
            let privileged = wake::PRIVILEGED_WAKE_REASONS.contains(&rings[i].reason.as_str());
            (!privileged, rings[i].wake_id)
        });
        let count: i64 = c
            .query_one(
                "SELECT count(*) FROM coordination_messages WHERE recipient_agent_id=$1 \
                 AND acknowledged_at IS NULL AND expires_at>$2",
                &[&recipient.agent_id, &now],
            )
            .await?
            .get(0);
        let mut probe = None;
        for i in order {
            let ring = &rings[i];
            if !claimable(ring, now)
                || (!ring.grant() && mail_held)
                || !can_carry(&exec, ring, &recipient, now, true)
                || !cap_free(c, ring, &recipient, now).await?
            {
                continue;
            }
            // A status request has no token and takes no hold. A retry or
            // older eligible mail must still win, as must every grant.
            if !ring.grant()
                && caller.agent_id == recipient.agent_id
                && ring.state == "pending"
                && ring.retry_at.is_none()
                && t3::turn_running(&recipient.t3)
                && probe_busy
                && now < ring.ring_at + BUSY_LIMIT
            {
                probe.get_or_insert_with(|| {
                    json!({
                        "probe": true, "agent_id": recipient.agent_id,
                        "thread_id": recipient.host_thread_id, "env": recipient.host_env,
                        "generation": recipient.host_generation,
                    })
                });
                continue;
            }
            let token = random_hex(16);
            let ring = &mut rings[i];
            ring.state = "claimed".into();
            ring.claimed_by = Some(caller.agent_id.clone());
            ring.claim_token = Some(token.clone());
            ring.claimed_at = Some(now);
            ring.claim_until = Some(now + CLAIM_WINDOW);
            ring.claim_generation = Some(recipient.host_generation);
            write(c, ring).await?;
            events.push(ring_event(ring, "claim"));
            if !ring.grant() {
                mail_held = true;
            }
            claims.push(json!({
                "wake_id": ring.wake_id,
                "message_id": ring.message_id,
                "token": token,
                "agent_id": recipient.agent_id,
                "thread_id": recipient.host_thread_id,
                "env": recipient.host_env,
                "generation": recipient.host_generation,
                "count": count.max(1),
            }));
        }
        if !mail_held && let Some(probe) = probe {
            claims.push(probe);
        }
    }
    Ok(claims)
}

/// The receipt for one ring now, as its message's sender sees it, stored
/// as the message's `wake.receipt`. Applies the recipient's due lapses
/// first. `None` when the ring is not a T3 ring (any more).
pub async fn receipt_for(
    c: &impl GenericClient,
    message_id: &str,
    recipient_id: &str,
    owners: &[String],
    now: f64,
    events: &mut Vec<Event>,
) -> Result<Option<Value>> {
    let Some(recipient) = recipient_row(c, recipient_id).await? else {
        return Ok(None);
    };
    let rings = apply_due(c, &recipient, owners, now, events).await?;
    let found = match rings.iter().find(|r| r.message_id == message_id) {
        Some(r) => Some(r.clone()),
        None => {
            // A terminal ring whose mail was read no longer loads with the
            // live set; read it on its own.
            let id: Option<i64> = c
                .query_opt(
                    "SELECT wake_id FROM coordination_wakes WHERE message_id=$1 \
                     AND recipient_agent_id=$2 AND route='t3'",
                    &[&message_id, &recipient_id],
                )
                .await?
                .map(|r| r.get(0));
            match id {
                Some(id) => load_one(c, &recipient, id, now).await?,
                None => None,
            }
        }
    };
    let Some(ring) = found else {
        return Ok(None);
    };
    let sender_principal: Option<String> = c
        .query_opt(
            "SELECT principal FROM coordination_agents WHERE agent_id=$1",
            &[&ring.sender],
        )
        .await?
        .map(|r| r.get(0));
    let owner = sender_principal.as_deref() == Some(recipient.principal.as_str());
    let held = held_by(&ring, &rings, &recipient, now).is_some();
    let who = carriers(c, &ring, &recipient, owners, now).await?;
    let receipt = receipt(&ring, held, who, &recipient, owner, now);
    if receipt.get("reason") == Some(&json!("host_unattended")) && ring.unattended_at.is_none() {
        let mut marked = ring.clone();
        marked.unattended_at = Some(now);
        write(c, &marked).await?;
    }
    let receipt = Value::Object(receipt);
    c.execute(
        "UPDATE coordination_messages SET wake=jsonb_set(wake::jsonb,'{receipt}',$1)::jsonb \
         WHERE message_id=$2 AND recipient_agent_id=$3",
        &[&receipt, &message_id, &recipient_id],
    )
    .await?;
    Ok(Some(receipt))
}

fn refused(detail: &str) -> BoardError {
    BoardError::full(
        "host_report_refused",
        Some(detail.to_string()),
        None,
        None,
        Some("host_report"),
    )
}

/// `host_report` (§4.4): checked against the stored claim before anything is
/// applied; a refusal changes nothing. Every outcome after the check commits,
/// including a fence that finds the ring satisfied, capped or no longer its
/// to launch, so those answer `launch: false` rather than an error.
pub async fn report(
    c: &impl GenericClient,
    caller: &AgentRow,
    owners: &[String],
    report: &Report,
    now: f64,
    events: &mut Vec<Event>,
) -> Result<Value> {
    if !owners.contains(&caller.principal) {
        return Err(refused(
            "only an owner principal's session reports T3 rings",
        ));
    }
    let stored = c
        .query_opt(
            "SELECT recipient_agent_id,claimed_by,claim_token,coalesce(host_state,''),message_id \
             FROM coordination_wakes WHERE wake_id=$1 AND route='t3'",
            &[&report.wake_id],
        )
        .await?;
    let Some(stored) = stored else {
        return Err(refused("no T3 ring has that wake_id"));
    };
    let (recipient_id, claimed_by, token, state, message_id): (
        String,
        Option<String>,
        Option<String>,
        String,
        String,
    ) = (
        stored.get(0),
        stored.get(1),
        stored.get(2),
        stored.get(3),
        stored.get(4),
    );
    if claimed_by.as_deref() != Some(caller.agent_id.as_str())
        || token.as_deref() != Some(report.token.as_str())
    {
        return Err(refused(
            "the ring is not claimed by this session with this token",
        ));
    }
    if !transition_allowed(&state, &report.state) {
        return Err(refused(&format!(
            "a ring in {state} cannot be reported {}",
            report.state
        )));
    }
    let Some(mut recipient) = recipient_row(c, &recipient_id).await? else {
        return Err(refused("the ring's recipient is gone"));
    };
    let rings = apply_due(c, &recipient, owners, now, events).await?;
    let mut ring = match rings.iter().find(|r| r.wake_id == report.wake_id) {
        Some(r) => r.clone(),
        None => match load_one(c, &recipient, report.wake_id, now).await? {
            Some(r) => r,
            None => return Err(refused("the ring is gone")),
        },
    };
    let mut launch = false;
    let mut outcome: Option<&str> = None;
    let still_claimed = !ring.listener
        && ring.state == state
        && ring.claim_token.as_deref() == Some(report.token.as_str());
    if !still_claimed {
        outcome = Some(if ring.listener {
            "listener"
        } else if ring.state == "satisfied" {
            "satisfied"
        } else {
            "claim_lapsed"
        });
    } else if report.state == "spawning" {
        let origin_fence = caller.agent_id != recipient.agent_id;
        if !t3::returned(&recipient) {
            ring.state = "pending".into();
            ring.clear_claim();
            outcome = Some("recipient_restored");
        } else if ring.claim_generation != Some(recipient.host_generation) {
            ring.state = "pending".into();
            ring.clear_claim();
            outcome = Some("route_changed");
        } else if origin_fence && t3::attached(&recipient, now) {
            // Not a fault: the recipient's own shim carries it now.
            ring.state = "pending".into();
            ring.clear_claim();
            outcome = Some("recipient_attached");
        } else if ring.cap_reserved {
            ring.cap_reserved = false;
            ring.cap_charged = true;
        } else if !cap_free(c, &ring, &recipient, now).await? {
            ring.state = "capped".into();
            ring.clear_claim();
            outcome = Some("capped");
        } else {
            ring.cap_charged = true;
        }
        if outcome.is_none() {
            ring.state = "spawning".into();
            ring.spawned_at = Some(now);
            ring.claim_until = ring.claimed_at.map(|at| at + SPAWN_WINDOW);
            ring.fence = Some(snapshot(&recipient, now));
            ring.cap_env = recipient.host_env.clone();
            ring.cap_thread = recipient.host_thread_id.clone();
            launch = true;
        }
        write(c, &ring).await?;
    } else {
        match report.state.as_str() {
            "sent" => {
                ring.state = "sent".into();
                ring.sent_at = Some(now);
                ring.served_at = Some(now);
                ring.host_run_id = report.run_id.clone();
            }
            "unknown" => {
                ring.state = "unknown".into();
                ring.host_error = report.error.clone();
            }
            "rejected" => {
                ring.state = "rejected".into();
                ring.host_error = report.error.clone();
                fail_attachment(c, &mut recipient, "rejected", events).await?;
            }
            _ => match not_started(&mut ring, &caller.agent_id, report.error.as_deref(), now) {
                NotStarted::Retry => {}
                NotStarted::Failed => {
                    fail_attachment(c, &mut recipient, "failed", events).await?;
                }
                NotStarted::SuspendOrigin => {
                    c.execute(
                        "UPDATE coordination_agents SET executor_suspended=TRUE WHERE agent_id=$1",
                        &[&caller.agent_id],
                    )
                    .await?;
                }
            },
        }
        if matches!(ring.state.as_str(), "sent" | "unknown" | "rejected") {
            // Terminal: the transition table takes no report from here, so
            // the claim's token is kept nowhere once it is spent.
            ring.claim_token = None;
        }
        if ring.state == "not_started" && !recipient.t3.ring_mode_t3 {
            apply_lapse(&mut ring, Lapse::Listener);
        }
        write(c, &ring).await?;
    }
    events.push(ring_event(&ring, "report"));
    let receipt = receipt_for(c, &message_id, &recipient.agent_id, owners, now, events).await?;
    let mut out = json!({
        "wake_id": ring.wake_id,
        "state": if ring.listener { t3::LISTENER } else { ring.state.as_str() },
        "launch": launch,
        "receipt": receipt,
    });
    if let Some(outcome) = outcome {
        out["outcome"] = json!(outcome);
    }
    Ok(out)
}

/// Withdraw the recipient from the T3 path for its current attachment: a
/// `rejected` send (the route is stale) or a `failed` ring. The attachment
/// gets no new offer; its next attach starts the offer again (§4.1, §4.3).
async fn fail_attachment(
    c: &impl GenericClient,
    recipient: &mut AgentRow,
    reason: &'static str,
    events: &mut Vec<Event>,
) -> Result<()> {
    recipient.t3.failed_attachment = recipient.t3.attachment.clone();
    t3::store(c, &recipient.agent_id, &recipient.t3).await?;
    t3::agree(c, recipient, t3::Agreement::Withdraw(reason), events).await
}

/// The Stop gate's predicate for a row on the T3 path (§4.5 "The Stop
/// gate"): `Some(true)` to block, `Some(false)` to allow, `None` when the row
/// is not on the T3 path or has no unread mail with a T3 ring. A block
/// takes every ring it blocks for that has not reached the fence: a claimed
/// one returns to `pending` with its token cleared, and each gets
/// `retry_at` at least `GATE_HOLDOFF` ahead.
pub async fn gate(
    c: &impl GenericClient,
    recipient: &AgentRow,
    tag: &GateTag,
    owners: &[String],
    now: f64,
    events: &mut Vec<Event>,
) -> Result<Option<bool>> {
    if !recipient.t3.ring_mode_t3 || !t3::returned(recipient) {
        return Ok(None);
    }
    let rings = apply_due(c, recipient, owners, now, events).await?;
    let unread: Vec<&Ring> = rings
        .iter()
        .filter(|r| !r.acknowledged && r.expires_at > now && !satisfied(r, recipient, now))
        .collect();
    if unread.is_empty() {
        return Ok(None);
    }
    let after = |r: &Ring| {
        r.fence
            .as_ref()
            .is_some_and(|f| running_after(f, &recipient.t3, tag))
    };
    let mut block = false;
    for ring in &unread {
        match ring.state.as_str() {
            "pending" | "claimed" | "not_started" => match held_by(ring, &rings, recipient, now) {
                Some(cover) if !cover.before_fence() => block |= after(cover),
                _ => block = true,
            },
            "failed" | "capped" => block = true,
            "spawning" | "sent" | "unknown" => block |= after(ring),
            _ => {}
        }
    }
    if block {
        // The block is for all of the recipient's unread mail, so it takes
        // every unread ring that has not reached the fence: no claim is
        // offered while the continuation reads, and an earlier backoff is
        // never shortened.
        for ring in unread.iter().filter(|r| r.before_fence()) {
            let mut taken = (*ring).clone();
            if taken.state == "claimed" {
                taken.state = "pending".into();
                taken.clear_claim();
            }
            taken.retry_at = Some(taken.retry_at.unwrap_or(f64::MIN).max(now + GATE_HOLDOFF));
            write(c, &taken).await?;
            events.push(ring_event(&taken, "gate"));
        }
    }
    Ok(Some(block))
}

/// A ring the daemon decided for a row on the T3 path (§4.5): inserted by
/// the decision with `route = 't3'`, `host_state = 'pending'` and its
/// originator, stamped only from an authenticated `send` (lease grants get
/// theirs from the settle's caller in a later slice).
pub fn decide_columns(
    recipient: &AgentRow,
    origin: Option<&str>,
) -> (Option<&'static str>, Option<&'static str>, Option<String>) {
    if recipient.t3.ring_mode_t3 {
        (Some(t3::T3), Some("pending"), origin.map(str::to_string))
    } else {
        (None, None, None)
    }
}

impl super::store::Store {
    /// The `host_report` action (§4.4).
    pub async fn host_report(
        &self,
        client: &mut tokio_postgres::Client,
        principal: &str,
        agent_id: &str,
        credential: &str,
        params: &Map<String, Value>,
    ) -> Result<Value> {
        let parsed = parse_report(params)?;
        let tx = client.transaction().await?;
        let caller = self
            .auth(&tx, principal, agent_id, credential, false)
            .await?;
        let now = super::store::now();
        let mut events = Vec::new();
        let out = report(&tx, &caller, &self.owners.list(), &parsed, now, &mut events).await?;
        super::store::append(&tx, events, now, None).await?;
        super::db::commit(tx).await?;
        Ok(out)
    }

    /// The claims the caller can take now, for an authenticated response
    /// (`heartbeat`, `lease`, `release`, `agents`; a `send` takes its own in
    /// its transaction). Empty for a row that never declared an executor.
    pub async fn host_claims(
        &self,
        client: &mut tokio_postgres::Client,
        principal: &str,
        agent_id: &str,
        credential: &str,
        probe_busy: bool,
    ) -> Result<Vec<Value>> {
        let tx = client.transaction().await?;
        let caller = self
            .auth(&tx, principal, agent_id, credential, false)
            .await?;
        if caller.t3.executor_env.is_none() || caller.t3.executor_suspended {
            return Ok(Vec::new());
        }
        let now = super::store::now();
        let mut events = Vec::new();
        let claims = claim(
            &tx,
            &caller,
            &self.owners.list(),
            now,
            &mut events,
            probe_busy,
        )
        .await?;
        super::store::append(&tx, events, now, None).await?;
        super::db::commit(tx).await?;
        Ok(claims)
    }
}

#[cfg(test)]
#[path = "t3_ring_tests.rs"]
mod tests;
