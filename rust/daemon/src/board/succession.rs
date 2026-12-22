//! A T3 thread's earlier board address (#2478).
//!
//! When a new row of the same principal is admitted on a T3 thread whose
//! earlier row is not attached, [`host::displace`] marks the earlier row
//! [`host::SUPERSEDED`] and leaves it its thread and environment ids. The
//! earlier row's successor is never stored: it is the row of the same
//! principal admitted on that thread now, so a chain of takeovers resolves
//! to the current session in one lookup and cannot cycle, and the earlier
//! row stops being superseded at its own next attach (spec 2026-12-09 board
//! wake, §4.2).
//!
//! What follows the thread, and nothing else (no lease, grant, done-park
//! reopen right or urgent allowance):
//! - a send to a superseded row whose attachment has lapsed is refused with
//!   the successor's address ([`refusal`]), writing nothing;
//! - its unread mail moves to the successor at the successor's attach,
//!   heartbeat or receive once the earlier row's attachment has lapsed
//!   ([`adopt`]); the maintainer's mail and the daemon's own notices stay;
//! - a non-done park naming it in `park_clear_by` may be cleared by the
//!   successor ([`succeeds`]).

use super::db::{AgentRow, MessageRow};
use super::error::{BoardError, Result};
use super::host;
use super::mail::MAX_PENDING;
use super::store::{DAEMON_PRINCIPAL, Event, MAINTAINER_PRINCIPAL};
use serde_json::{Value, json};
use tokio_postgres::GenericClient;

pub const RECIPIENT_SUPERSEDED: &str = "recipient_superseded";
/// The wake reason a moved message carries, beside the address its sender
/// wrote (`addressed_to`).
pub const MOVED: &str = "moved_to_successor";
pub const MOVE_EVENT: &str = "mail_moved";
/// The one condition, on a `coordination_messages` row, that keeps a
/// message on the earlier address: the maintainer's mail, whose passkey
/// signature names that address (pending the maintainer's ruling of 22
/// December 2026 on whether it moves). [`adopt`] moves what it does not
/// match and [`earlier_mail`] reports what it does; were it `false`, all of
/// it would move and nothing would be reported.
pub const STAYS: &str = "origin='maintainer'";

/// What [`adopt`] did: how many messages moved, and from which lapsed
/// earlier rows.
#[derive(Debug, Default)]
pub struct Adopted {
    pub moved: usize,
    pub from: Vec<String>,
}

/// The row was taken over on its T3 thread and still names that thread.
pub fn superseded(row: &AgentRow) -> bool {
    row.host_kind.as_deref() == Some(host::T3)
        && row.host_refused.as_deref() == Some(host::SUPERSEDED)
        && row.host_thread_id.is_some()
        && row.host_env.is_some()
}

/// The row has no attachment that could still heartbeat: none, or its lease
/// has ended. A row inside the last seconds of its lease may still renew it,
/// so its mail stays until then.
pub fn lapsed(row: &AgentRow, now: f64) -> bool {
    row.attachment_id.is_none() || row.lease_until.unwrap_or(0.0) <= now
}

/// The row of `row`'s principal admitted on the thread `row` was superseded
/// on, if any.
pub async fn holder(c: &impl GenericClient, row: &AgentRow) -> Result<Option<AgentRow>> {
    if !superseded(row) {
        return Ok(None);
    }
    Ok(c.query_opt(
        "SELECT * FROM coordination_agents WHERE agent_id<>$1 AND principal=$2 \
             AND host_kind='t3' AND host_refused IS NULL AND host_env=$3 \
             AND host_thread_id=$4 AND credential_hash IS NOT NULL \
             ORDER BY agent_id LIMIT 1",
        &[
            &row.agent_id,
            &row.principal,
            &row.host_env,
            &row.host_thread_id,
        ],
    )
    .await?
    .map(|r| AgentRow::from_row(&r)))
}

/// The ids of the rows `holder` succeeds now: its principal's superseded
/// rows on the thread it is admitted on.
pub async fn predecessors(c: &impl GenericClient, holder: &AgentRow) -> Result<Vec<String>> {
    if !holder.t3_admitted() {
        return Ok(Vec::new());
    }
    Ok(c.query(
        "SELECT agent_id FROM coordination_agents WHERE agent_id<>$1 AND principal=$2 \
             AND host_kind='t3' AND host_refused=$3 AND host_env=$4 AND host_thread_id=$5 \
             ORDER BY agent_id",
        &[
            &holder.agent_id,
            &holder.principal,
            &host::SUPERSEDED,
            &holder.host_env,
            &holder.host_thread_id,
        ],
    )
    .await?
    .iter()
    .map(|r| r.get(0))
    .collect())
}

/// Whether `sender` is the session now on the thread of the row `named`
/// (an exact agent id): `named` is superseded there and `sender`, of the
/// same principal, is admitted on it. Only a non-done park's clearer test
/// reads this (M3); a done park's reopen right stays exact.
pub async fn succeeds(c: &impl GenericClient, sender: &AgentRow, named: &str) -> Result<bool> {
    if !sender.t3_admitted() || !super::mail::is_full_agent_id(named) || named == sender.agent_id {
        return Ok(false);
    }
    Ok(c.query_opt(
        "SELECT 1 FROM coordination_agents WHERE agent_id=$1 AND principal=$2 \
         AND host_kind='t3' AND host_refused=$3 AND host_env=$4 AND host_thread_id=$5",
        &[
            &named,
            &sender.principal,
            &host::SUPERSEDED,
            &sender.host_env,
            &sender.host_thread_id,
        ],
    )
    .await?
    .is_some())
}

/// The refusal of a send to `old`, superseded by `new`. A sender of `old`'s
/// own principal learns the new address, and so does the maintainer when
/// `old`'s principal is one of the owner principals (`owners`), whose rows
/// the maintainer's Console lists; any other sender learns only the cause,
/// because the link between the two rows is not on its board list. The
/// maintainer's sentence has no closing period, because the Console ends a
/// refusal's detail with one.
pub fn refusal(
    old: &AgentRow,
    new: &AgentRow,
    sender_principal: &str,
    owners: &[String],
) -> BoardError {
    BoardError::full(
        RECIPIENT_SUPERSEDED,
        Some(refusal_detail(
            &old.agent_id,
            &old.principal,
            &new.agent_id,
            sender_principal,
            owners,
        )),
        Some("to"),
        None,
        Some("send"),
    )
}

/// [`refusal`]'s sentence for this sender.
fn refusal_detail(
    old: &str,
    principal: &str,
    new: &str,
    sender_principal: &str,
    owners: &[String],
) -> String {
    if sender_principal == principal {
        format!(
            "{old} was this T3 thread's earlier session; the thread now runs as {new}. Send to {new}."
        )
    } else if sender_principal == MAINTAINER_PRINCIPAL && owners.iter().any(|o| o == principal) {
        format!(
            "{old} was this T3 thread's earlier session; the thread now runs as {new}, so send to {new}"
        )
    } else {
        format!(
            "{old} was a T3 thread's earlier session and no longer reads mail; a newer session \
             of its owner runs that thread now. Its owner's sessions can give you its address."
        )
    }
}

/// Move the unread mail of every row `holder` succeeds whose attachment has
/// lapsed onto `holder`, in its order, inside the caller's transaction,
/// which holds `holder`'s row lock. Mail from the maintainer and the
/// daemon's own notices stay where they were sent. A message whose sender
/// already reached `holder` under the same request id (a fan-out that
/// reached both rows) stays too, because one request reaches a mailbox
/// once. `holder`'s queue limit is kept; what does not fit moves at a later
/// call. The send event is left as written, so the sender's history keeps
/// the address it wrote. Cost: for an admitted T3 row, one read of
/// `coordination_agents` for its principal's superseded rows on its thread;
/// only when one has lapsed, one read of their unread mail and one update
/// per message moved.
pub async fn adopt(
    c: &impl GenericClient,
    holder: &AgentRow,
    now: f64,
    events: &mut Vec<Event>,
) -> Result<Adopted> {
    if !holder.t3_admitted() {
        return Ok(Adopted::default());
    }
    let from: Vec<String> = c
        .query(
            "SELECT agent_id FROM coordination_agents WHERE agent_id<>$1 AND principal=$2 \
             AND host_kind='t3' AND host_refused=$3 AND host_env=$4 AND host_thread_id=$5 \
             AND (attachment_id IS NULL OR coalesce(lease_until,0)<=$6) \
             ORDER BY agent_id FOR UPDATE",
            &[
                &holder.agent_id,
                &holder.principal,
                &host::SUPERSEDED,
                &holder.host_env,
                &holder.host_thread_id,
                &now,
            ],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    if from.is_empty() {
        return Ok(Adopted::default());
    }
    let waiting: Vec<MessageRow> = c
        .query(
            &format!(
                "SELECT * FROM coordination_messages WHERE recipient_agent_id=ANY($1) \
                 AND acknowledged_at IS NULL AND expires_at>$2 AND sender_principal<>$3 \
                 AND NOT ({STAYS}) ORDER BY created_at,recipient_agent_id,recipient_sequence \
                 FOR UPDATE"
            ),
            &[&from, &now, &DAEMON_PRINCIPAL],
        )
        .await?
        .iter()
        .map(MessageRow::from_row)
        .collect();
    if waiting.is_empty() {
        return Ok(Adopted { moved: 0, from });
    }
    let row = c
        .query_one(
            "SELECT next_sequence FROM coordination_agents WHERE agent_id=$1 FOR UPDATE",
            &[&holder.agent_id],
        )
        .await?;
    let mut seq: i64 = row.get(0);
    let mut pending: i64 = c
        .query_one(
            "SELECT count(*) FROM coordination_messages WHERE recipient_agent_id=$1 \
             AND acknowledged_at IS NULL AND expires_at>$2",
            &[&holder.agent_id, &now],
        )
        .await?
        .get(0);
    let mut moved = 0;
    for m in waiting {
        if pending >= MAX_PENDING {
            break;
        }
        let reached = c
            .query_opt(
                "SELECT 1 FROM coordination_messages WHERE sender_agent_id=$1 \
                 AND request_id=$2 AND recipient_agent_id=$3",
                &[&m.sender_agent_id, &m.request_id, &holder.agent_id],
            )
            .await?
            .is_some();
        if reached {
            continue;
        }
        seq += 1;
        pending += 1;
        moved += 1;
        let addressed = addressed_to(&m).to_string();
        let wake = json!({"decision": "hinted", "reason": MOVED, "addressed_to": addressed});
        c.execute(
            "UPDATE coordination_messages SET recipient_agent_id=$1,recipient_sequence=$2,\
             attempts=0,attempt_at=NULL,attempt_generation=NULL,wake=$3 WHERE message_id=$4",
            &[&holder.agent_id, &seq, &wake, &m.message_id],
        )
        .await?;
        events.push(
            Event::new(
                MOVE_EVENT,
                &json!({"from": m.recipient_agent_id, "addressed_to": addressed,
                        "sender_agent_id": m.sender_agent_id}),
            )
            .principal(&holder.principal)
            .agent(&holder.agent_id)
            .recipient(&holder.agent_id)
            .scope(&m.project, &m.task)
            .message(&m.message_id),
        );
    }
    if moved > 0 {
        c.execute(
            "UPDATE coordination_agents SET next_sequence=$1 WHERE agent_id=$2",
            &[&seq, &holder.agent_id],
        )
        .await?;
    }
    Ok(Adopted { moved, from })
}

/// The mail [`STAYS`] keeps on the lapsed earlier rows `from` (what
/// [`adopt`] returned), for the current session's attach, heartbeat and
/// receive results: `earlier_address_mail`, one entry per address, or
/// `None`. Reads nothing when `from` is empty.
pub async fn earlier_mail(
    c: &impl GenericClient,
    from: &[String],
    now: f64,
) -> Result<Option<Value>> {
    if from.is_empty() {
        return Ok(None);
    }
    let rows = c
        .query(
            &format!(
                "SELECT recipient_agent_id,count(*) FROM coordination_messages \
                 WHERE recipient_agent_id=ANY($1) AND acknowledged_at IS NULL \
                 AND expires_at>$2 AND ({STAYS}) GROUP BY recipient_agent_id \
                 ORDER BY recipient_agent_id"
            ),
            &[&from, &now],
        )
        .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    Ok(Some(Value::Array(
        rows.iter()
            .map(|r| {
                let address: String = r.get(0);
                let count: i64 = r.get(1);
                json!({
                    "agent_id": address,
                    "maintainer_pending": count,
                    "note": format!(
                        "Maintainer mail signed for this thread's earlier address {address} \
                         waits there; it cannot move because the signature names that \
                         address. Ask the maintainer to resend it to you."
                    ),
                })
            })
            .collect(),
    )))
}

/// The address the sender wrote: the recipient, or for a moved message the
/// address it was first sent to, which every later move keeps.
pub fn addressed_to(m: &MessageRow) -> &str {
    m.wake
        .as_ref()
        .filter(|w| w.get("reason").and_then(Value::as_str) == Some(MOVED))
        .and_then(|w| w.get("addressed_to"))
        .and_then(Value::as_str)
        .unwrap_or(&m.recipient_agent_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "0123456789abcdef0123456789abcdef";
    const NEW: &str = "fedcba9876543210fedcba9876543210";

    #[test]
    fn the_refusal_names_the_new_address_only_to_who_can_see_it() {
        let owners = vec!["alice".to_string()];
        // The row's own principal is told the address to use.
        let own = refusal_detail(OLD, "alice", NEW, "alice", &owners);
        assert!(own.contains(NEW) && own.ends_with('.'), "{own}");
        // The maintainer, whose Console lists the owner principals' rows,
        // too, without a closing period the Console adds itself.
        let maintainer = refusal_detail(OLD, "alice", NEW, MAINTAINER_PRINCIPAL, &owners);
        assert!(
            maintainer.contains(NEW) && !maintainer.ends_with('.'),
            "{maintainer}"
        );
        // Near misses: the maintainer and a row it does not list; another
        // principal; each learns only the cause.
        let unlisted = refusal_detail(OLD, "carol", NEW, MAINTAINER_PRINCIPAL, &owners);
        let other = refusal_detail(OLD, "alice", NEW, "bob", &owners);
        for detail in [unlisted, other] {
            assert!(!detail.contains(NEW) && detail.contains(OLD), "{detail}");
        }
    }

    #[test]
    fn one_condition_decides_what_stays() {
        // If the maintainer rules that his mail moves too, this is the one
        // line that changes (adopt moves NOT STAYS, earlier_mail reports
        // STAYS).
        assert_eq!(STAYS, "origin='maintainer'");
    }
}
