//! T3 rings, phase 2a (spec `docs/specs/2026-12-09-board-wake-across-hosts.md`).
//!
//! A session whose `ring_mode` is `t3` is rung by a same-machine executor
//! running `t3 thread send` with one fixed line, and its own listeners stand
//! down. This module holds the agreement that switches a row to that path
//! (§4.1), the turn counters that order a notice's turn against a send
//! (§4.5), and the one withdrawal every path that leaves the T3 path uses.
//!
//! Order between events comes from counters with one writer each, never
//! from comparing timestamps; timestamps measure durations on the daemon's
//! clock only.

use super::db::{AgentRow, T3Agent};
use super::error::{BoardError, Result};
use super::host;
use super::store::ATTACHMENT_LEASE;
use super::store::Event;
use serde_json::{Map, Value, json};
use tokio_postgres::GenericClient;

/// `ring_mode` of a row on the T3 path, and the reply's `ring_via`.
pub const T3: &str = "t3";
/// `ring_mode` of every other row.
pub const LISTENER: &str = "listener";
/// "Attached" for a T3 row is a heartbeat within this many seconds (§4.3).
pub const ATTACHED_WINDOW: f64 = 45.0;
/// Every write of `lease_until` sets it to the write time plus
/// `ATTACHMENT_LEASE` (attach and heartbeat in `store.rs`; detach clears
/// it), so a heartbeat within `ATTACHED_WINDOW` is `lease_until` more than
/// this margin ahead of now.
pub const LIVE_MARGIN: f64 = ATTACHMENT_LEASE - ATTACHED_WINDOW;
/// The highest turn sequence the hooks write (12 digits, `turns.rs`).
pub const MAX_TURN: i64 = 999_999_999_999;

/// A turn-end record as the shim relays it (§4.5): the sequence of the turn
/// the Stop hook let end, and the attachment tag it found in the marker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnEnd {
    pub turn: i64,
    pub attachment: Option<String>,
    pub generation: Option<i64>,
    pub failure: bool,
}

/// The phase 2a fields of one attach or heartbeat (§4.1, §4.5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reports {
    pub stand_down: Option<bool>,
    /// An executor declaration's environment id, attach only (§4.3).
    pub executor: Option<String>,
    pub binding: Option<i64>,
    pub turn: Option<i64>,
    pub turn_end: Option<TurnEnd>,
}

fn invalid(code: &str, detail: &str, param: &str, action: &str) -> BoardError {
    BoardError::full(
        code,
        Some(detail.to_string()),
        Some(param),
        None,
        Some(action),
    )
}

/// A 32-character lowercase hex attachment id, the shim's `uuid` simple form.
pub fn attachment_tag(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn integer(value: &Value, min: i64, max: i64) -> Option<i64> {
    value.as_i64().filter(|v| (min..=max).contains(v))
}

/// Parse a turn-end record, refusing every shape the hooks do not write.
pub fn parse_turn_end(value: &Value, action: &str) -> Result<TurnEnd> {
    let bad = |detail: &str| invalid("invalid_turn_end", detail, "turn_end", action);
    let Some(map) = value.as_object() else {
        return Err(bad("turn_end must be an object"));
    };
    if map
        .keys()
        .any(|k| !["turn", "attachment", "generation", "failure"].contains(&k.as_str()))
    {
        return Err(bad(
            "turn_end takes only turn, attachment, generation and failure",
        ));
    }
    let Some(turn) = map.get("turn").and_then(|v| integer(v, 0, MAX_TURN)) else {
        return Err(bad(
            "turn_end turn must be an integer from 0 to 999999999999",
        ));
    };
    let attachment = match map.get("attachment") {
        None => None,
        Some(Value::String(s)) if attachment_tag(s) => Some(s.clone()),
        Some(_) => {
            return Err(bad(
                "turn_end attachment must be 32 lowercase hex characters",
            ));
        }
    };
    let generation = match map.get("generation") {
        None => None,
        Some(v) => match integer(v, 1, i64::MAX) {
            Some(g) if attachment.is_some() => Some(g),
            _ => {
                return Err(bad(
                    "turn_end generation must be a positive integer beside an attachment",
                ));
            }
        },
    };
    let failure = match map.get("failure") {
        None => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return Err(bad("turn_end failure is only ever true")),
    };
    Ok(TurnEnd {
        turn,
        attachment,
        generation,
        failure,
    })
}

/// Parse the phase 2a fields of `params` for `action` (`attach` or
/// `heartbeat`). A field that is absent or null is not sent.
pub fn parse(params: &Map<String, Value>, action: &str) -> Result<Reports> {
    let get = |key: &str| params.get(key).filter(|v| !v.is_null());
    let stand_down = match get("stand_down") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => {
            return Err(invalid(
                "invalid_stand_down",
                "stand_down must be true or false",
                "stand_down",
                action,
            ));
        }
    };
    let executor = match get("executor") {
        None => None,
        Some(v) => {
            let env = v
                .as_object()
                .filter(|m| m.len() == 1)
                .and_then(|m| m.get("env"))
                .and_then(Value::as_str)
                .filter(|e| host::route_id(e));
            match env {
                Some(env) => Some(env.to_string()),
                None => {
                    return Err(invalid(
                        "invalid_executor",
                        "executor is {\"env\": <T3 environment id>}",
                        "executor",
                        action,
                    ));
                }
            }
        }
    };
    let binding = match get("binding") {
        None => None,
        Some(v) => match integer(v, 1, i64::MAX) {
            Some(g) => Some(g),
            None => {
                return Err(invalid(
                    "invalid_binding",
                    "binding is the route generation the local binding was written for, a positive integer",
                    "binding",
                    action,
                ));
            }
        },
    };
    let turn = match get("turn") {
        None => None,
        Some(v) => match integer(v, 0, MAX_TURN) {
            Some(t) => Some(t),
            None => {
                return Err(invalid(
                    "invalid_turn",
                    "turn must be an integer from 0 to 999999999999",
                    "turn",
                    action,
                ));
            }
        },
    };
    let turn_end = match get("turn_end") {
        None => None,
        Some(v) => Some(parse_turn_end(v, action)?),
    };
    Ok(Reports {
        stand_down,
        executor,
        binding,
        turn,
        turn_end,
    })
}

// ---- turns, by order (§4.5) ------------------------------------------------------

/// An attach of `attachment_id` under attachment generation `generation`:
/// a new process's attachment starts with no reports of its own, so a
/// predecessor's turns never count for it; every attach, a recovery
/// re-attach included, opens a turn.
pub fn start_attachment(t3: &mut T3Agent, attachment_id: &str, generation: i64, now: f64) {
    if t3.attachment.as_deref() != Some(attachment_id) {
        t3.attachment = Some(attachment_id.to_string());
        t3.turn = None;
        t3.end_turn = None;
        t3.end_gen = None;
        t3.end_at = None;
    }
    t3.attach_gen = Some(generation);
    t3.opened_at = Some(now);
}

/// Apply a reported `turn`: the highest turn the current attachment
/// reported. Idempotent.
pub fn apply_turn(t3: &mut T3Agent, turn: i64) {
    if t3.attachment.is_some() {
        t3.turn = Some(t3.turn.map_or(turn, |t| t.max(turn)));
    }
}

/// Apply a turn-end record; true when it is an end the current attachment
/// owns that the daemon did not have. An end belongs to the attachment its
/// tag names, under the tag's generation, or, with none (written before the
/// process's first attach reply), under the latest attach's. An untagged
/// end, or one naming another attachment, belongs to no current attachment
/// whatever its sequence. A record the daemon already has changes nothing.
pub fn apply_end(t3: &mut T3Agent, end: &TurnEnd, now: f64) -> bool {
    let (Some(current), Some(attach_gen)) = (t3.attachment.as_deref(), t3.attach_gen) else {
        return false;
    };
    if end.attachment.as_deref() != Some(current) {
        return false;
    }
    let generation = end.generation.unwrap_or(attach_gen);
    if generation > attach_gen || t3.end_turn.is_some_and(|e| end.turn <= e) {
        return false;
    }
    t3.end_turn = Some(end.turn);
    t3.end_gen = Some(generation);
    t3.end_at = Some(now);
    t3.reported = true;
    true
}

/// Apply an attach's or heartbeat's turn reports; true when a new owned end
/// was among them.
pub fn apply_reports(t3: &mut T3Agent, reports: &Reports, now: f64) -> bool {
    if let Some(turn) = reports.turn {
        apply_turn(t3, turn);
    }
    reports
        .turn_end
        .as_ref()
        .is_some_and(|end| apply_end(t3, end, now))
}

/// A turn is open from each attach until the attachment owns an end under
/// that attach's generation or a later one; after that, while its latest
/// reported turn is above its latest owned end (§4.5).
pub fn turn_open(t3: &T3Agent) -> bool {
    let Some(attach_gen) = t3.attach_gen else {
        return false;
    };
    match (t3.end_gen, t3.end_turn) {
        (Some(end_gen), Some(end_turn)) if end_gen >= attach_gen => {
            t3.turn.is_some_and(|t| t > end_turn)
        }
        _ => true,
    }
}

/// A turn was observed running: the current attachment reported a turn
/// above every end it owns, or it owns no end.
pub fn turn_running(t3: &T3Agent) -> bool {
    t3.turn.is_some_and(|t| t3.end_turn.is_none_or(|e| t > e))
}

/// Attached in §4.3's sense: an attachment with a heartbeat within
/// `ATTACHED_WINDOW`.
pub fn attached(row: &AgentRow, now: f64) -> bool {
    row.attachment_id.is_some() && row.lease_until.unwrap_or(0.0) > now + LIVE_MARGIN
}

/// The row's own session has attached with the credential the row holds now.
/// `coordination-recovery recover` clears every credential of a restored
/// bank and `rebind` issues a new one, and neither touches `ring_mode` or
/// the rings the backup held. Only an attach leaves the `lifecycle` they
/// write (`revoked`, `registered`). Until then no other session may start a
/// turn for the row, no receipt may name its thread as one to write to, and
/// its T3 mail does not hold a turn open at the Stop gate (#2576).
pub fn returned(row: &AgentRow) -> bool {
    row.credential_hash.is_some() && matches!(row.lifecycle.as_str(), "attached" | "detached")
}

// ---- agreement (§4.1) ------------------------------------------------------------

/// Why an admitted T3 row is not on the T3 path, or `None` when it could
/// be offered. The owner's list shows it as `ring_path_reason`.
pub fn blocked(row: &AgentRow) -> Option<&'static str> {
    let t3 = &row.t3;
    if !row.t3_admitted() {
        return Some("no_route");
    }
    if row.parent_thread.is_some() || row.capability("resumable") != Some(&Value::Bool(true)) {
        return Some("not_resumable");
    }
    if t3.executor_env.is_none() || t3.executor_env != row.host_env {
        return Some("no_executor");
    }
    if !t3.stand_down {
        return Some("stand_down_declined");
    }
    if t3.attachment.is_some() && t3.failed_attachment == t3.attachment {
        return Some("failed");
    }
    if !t3.reported {
        return Some("no_turn_report");
    }
    None
}

/// The route generation an attach or heartbeat reply offers (`ring_offer`),
/// or `None`. Only a listener row whose own latest attach meets every
/// condition is offered (§4.1 step 1).
pub fn offer(row: &AgentRow) -> Option<i64> {
    (!row.t3.ring_mode_t3 && blocked(row).is_none()).then_some(row.host_generation)
}

/// Whether a row on the T3 path keeps it at an attach: the attach stood
/// down and confirmed the current route generation, and the row still meets
/// the conditions it was offered under (the turn-end report aside, which it
/// already gave).
pub fn keeps(row: &AgentRow, reports: &Reports) -> bool {
    row.t3.ring_mode_t3
        && reports.stand_down == Some(true)
        && reports.binding == Some(row.host_generation)
        && matches!(blocked(row), None | Some("no_turn_report"))
}

/// What one attach or heartbeat does to the mode, decided from the row as
/// that request left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agreement {
    /// No change.
    Stay,
    /// Confirm: set `ring_mode = t3`.
    Activate,
    /// Withdraw, naming why (§4.1).
    Withdraw(&'static str),
}

/// An attach: a row on the T3 path keeps it only by confirming; any other
/// attach withdraws (`stand_down: false`, a binding for another generation,
/// no `stand_down` at all from an older shim, or a route no longer
/// admitted). An attach never activates: a listener row is offered, and
/// confirms on its next heartbeat.
pub fn at_attach(row: &AgentRow, reports: &Reports) -> Agreement {
    if !row.t3.ring_mode_t3 || keeps(row, reports) {
        Agreement::Stay
    } else {
        Agreement::Withdraw("attach")
    }
}

/// A heartbeat: `stand_down: false` withdraws; `binding` confirms an offer
/// for the current route generation, or withdraws a row on the T3 path
/// whose binding names another; anything else changes nothing.
pub fn at_heartbeat(row: &AgentRow, reports: &Reports) -> Agreement {
    if reports.stand_down == Some(false) {
        return if row.t3.ring_mode_t3 {
            Agreement::Withdraw("stand_down")
        } else {
            Agreement::Stay
        };
    }
    match reports.binding {
        Some(g) if row.t3.ring_mode_t3 && g != row.host_generation => {
            Agreement::Withdraw("binding")
        }
        Some(g) if g == row.host_generation && offer(row).is_some() => Agreement::Activate,
        _ => Agreement::Stay,
    }
}

/// The reply fields for the row as the request left it: `ring_via` on the
/// T3 path, else `ring_offer` when it could be offered.
pub fn reply_fields(row: &AgentRow, out: &mut Value) {
    if row.t3.ring_mode_t3 {
        out["ring_via"] = json!(T3);
    } else if let Some(generation) = offer(row) {
        out["ring_offer"] = json!({"generation": generation});
    }
}

/// What the row's own principal sees on the list: the ring path, and while
/// an admitted T3 row is still listening, why (§7 test 7).
pub fn owner_view(row: &AgentRow, view: &mut Value) {
    if row.t3.ring_mode_t3 {
        view["ring_path"] = json!(T3);
    } else if row.host_kind.as_deref() == Some(host::T3) && row.t3_admitted() {
        view["ring_path"] = json!(LISTENER);
        if let Some(reason) = blocked(row) {
            view["ring_path_reason"] = json!(reason);
        }
    }
}

// ---- storage -----------------------------------------------------------------------

/// Write the row's agreement and turn columns (not `ring_mode`, which only
/// [`activate`] and [`withdraw`] change).
pub async fn store(c: &impl GenericClient, agent_id: &str, t3: &T3Agent) -> Result<()> {
    c.execute(
        "UPDATE coordination_agents SET executor_env=$1,executor_suspended=$2,\
         t3_stand_down=$3,t3_reported=$4,t3_failed_attachment=$5,t3_attachment=$6,\
         t3_attach_gen=$7,t3_opened_at=$8,t3_turn=$9,t3_end_turn=$10,t3_end_gen=$11,\
         t3_end_at=$12 WHERE agent_id=$13",
        &[
            &t3.executor_env,
            &t3.executor_suspended,
            &t3.stand_down,
            &t3.reported,
            &t3.failed_attachment,
            &t3.attachment,
            &t3.attach_gen,
            &t3.opened_at,
            &t3.turn,
            &t3.end_turn,
            &t3.end_gen,
            &t3.end_at,
            &agent_id,
        ],
    )
    .await?;
    Ok(())
}

/// The ring states a withdrawal moves back to the listener (§4.1): every
/// T3 ring that has not reached the fence. A hold is derived, so a held
/// ring is `pending` here.
pub const BEFORE_FENCE: [&str; 3] = ["pending", "claimed", "not_started"];

/// Move a ring back to the listener path: `route = listener`, its claim
/// and state cleared, so `serve_wake` serves it and no fence can pass.
const TO_LISTENER: &str = "route='listener',host_state=NULL,claimed_by=NULL,claim_token=NULL,\
                           claimed_at=NULL,claim_until=NULL,claim_generation=NULL,retry_at=NULL,\
                           cap_reserved=FALSE";

/// Withdraw a row from the T3 path, in the caller's transaction: set
/// `ring_mode = listener` and move every T3 ring of the row that has not
/// reached the fence to the listener with its claim token cleared. The
/// message's stored decision is already `rung`, so the shim's delivery read
/// returns that mail once the listener re-arms. Returns the wake ids moved.
pub async fn withdraw(
    c: &impl GenericClient,
    agent_id: &str,
    reason: &str,
    events: &mut Vec<Event>,
) -> Result<Vec<i64>> {
    let changed = c
        .execute(
            "UPDATE coordination_agents SET ring_mode='listener' \
             WHERE agent_id=$1 AND ring_mode='t3'",
            &[&agent_id],
        )
        .await?;
    let sql = format!(
        "UPDATE coordination_wakes SET {TO_LISTENER} WHERE recipient_agent_id=$1 \
         AND route='t3' AND host_state=ANY($2) RETURNING wake_id"
    );
    let states: Vec<&str> = BEFORE_FENCE.to_vec();
    let mut moved: Vec<i64> = c
        .query(&sql, &[&agent_id, &states])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    moved.sort_unstable();
    if changed > 0 || !moved.is_empty() {
        events.push(
            Event::new(
                "ring_mode",
                &json!({"mode": LISTENER, "reason": reason, "moved": moved}),
            )
            .actor("daemon")
            .agent(agent_id),
        );
    }
    Ok(moved)
}

/// Confirm the T3 path for a row, in the caller's transaction: set
/// `ring_mode = t3` and move the row's listener rings not yet served to
/// `route = t3` as `pending`, so a ring decided just before the switch is
/// carried by T3 rather than by a listener that is standing down (§4.1).
pub async fn activate(
    c: &impl GenericClient,
    agent_id: &str,
    events: &mut Vec<Event>,
) -> Result<Vec<i64>> {
    c.execute(
        "UPDATE coordination_agents SET ring_mode='t3' WHERE agent_id=$1",
        &[&agent_id],
    )
    .await?;
    let mut moved: Vec<i64> = c
        .query(
            "UPDATE coordination_wakes SET route='t3',host_state='pending' \
             WHERE recipient_agent_id=$1 AND decision='rung' AND served_at IS NULL \
             AND coalesce(route,'listener')='listener' RETURNING wake_id",
            &[&agent_id],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    moved.sort_unstable();
    events.push(
        Event::new("ring_mode", &json!({"mode": T3, "moved": moved}))
            .actor("daemon")
            .agent(agent_id),
    );
    Ok(moved)
}

/// Apply an agreement decision.
pub async fn agree(
    c: &impl GenericClient,
    row: &mut AgentRow,
    agreement: Agreement,
    events: &mut Vec<Event>,
) -> Result<()> {
    match agreement {
        Agreement::Stay => {}
        Agreement::Activate => {
            activate(c, &row.agent_id, events).await?;
            row.t3.ring_mode_t3 = true;
        }
        Agreement::Withdraw(reason) => {
            withdraw(c, &row.agent_id, reason, events).await?;
            row.t3.ring_mode_t3 = false;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "t3_tests.rs"]
mod tests;
