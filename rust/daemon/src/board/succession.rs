//! A T3 thread's earlier board address (#2478).
//!
//! When a new row of the same principal is admitted on a T3 thread whose
//! earlier row is not attached, [`host::displace`] marks the earlier row
//! [`host::SUPERSEDED`] and leaves it its thread and environment ids. The
//! earlier row's successor is never stored: it is the row of the same
//! principal admitted on that thread now, so a chain of takeovers resolves
//! to the current session in one lookup and cannot cycle, and the earlier
//! row stops being superseded at its own next attach unless it offers
//! that same route and is refused as a duplicate (#2499).
//!
//! A row whose credential was revoked and not reissued takes no part (see
//! [`BOUND`]), except that what it acknowledged stays settled ([`adopt`]).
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
/// signature names that address (the maintainer's ruling of 22 December
/// 2026: it stays, and the current session is told). [`adopt`] moves what it does not
/// match and [`earlier_mail`] reports what it does; were it `false`, all of
/// it would move and nothing would be reported.
pub const STAYS: &str = "origin='maintainer'";
/// The one condition, on a `coordination_agents` row, for being a thread's
/// earlier address. `coordination-recovery recover` clears every credential
/// of a restored bank and leaves the route columns; until the operator
/// rebinds an address, a restore must not hand its old mail to a live
/// session. Read by every query here that looks for superseded rows, and by
/// [`host::displace`], which marks no row this does not match.
pub const BOUND: &str = "credential_hash IS NOT NULL";

/// What [`adopt`] did: how many messages moved, and from which lapsed
/// earlier rows.
#[derive(Debug, Default)]
pub struct Adopted {
    pub moved: usize,
    pub from: Vec<String>,
}

/// The row was taken over on its T3 thread and still names that thread. It
/// says nothing about [`BOUND`]: a send reaches only rows with a credential
/// before it asks this, and a receipt must hide the ids of either kind.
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
        &format!(
            "SELECT * FROM coordination_agents WHERE agent_id<>$1 AND principal=$2 \
             AND host_kind='t3' AND host_refused IS NULL AND host_env=$3 \
             AND host_thread_id=$4 AND {BOUND} ORDER BY agent_id LIMIT 1"
        ),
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
        &format!(
            "SELECT agent_id FROM coordination_agents WHERE agent_id<>$1 AND principal=$2 \
             AND host_kind='t3' AND host_refused=$3 AND host_env=$4 AND host_thread_id=$5 \
             AND {BOUND} ORDER BY agent_id"
        ),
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
        &format!(
            "SELECT 1 FROM coordination_agents WHERE agent_id=$1 AND principal=$2 \
             AND host_kind='t3' AND host_refused=$3 AND host_env=$4 AND host_thread_id=$5 \
             AND {BOUND}"
        ),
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

/// Whether a sender of `sender_principal` may learn which row now runs the
/// thread of a row of `principal`: a session of that same principal, or
/// the maintainer when `principal` is one of the owner principals
/// (`owners`), whose rows the maintainer's Console lists. Anyone else does
/// not see the link between the two rows on its board list.
pub fn may_see(sender_principal: &str, principal: &str, owners: &[String]) -> bool {
    sender_principal == principal
        || (sender_principal == MAINTAINER_PRINCIPAL && owners.iter().any(|o| o == principal))
}

/// The refusal of a send to `old`, superseded and lapsed: its thread's
/// current session `new` is named to a sender that [`may_see`] it; anyone
/// else, and every sender when no session of `old`'s principal holds the
/// thread now, learns only the cause.
pub fn refusal(
    old: &AgentRow,
    new: Option<&AgentRow>,
    sender_principal: &str,
    owners: &[String],
) -> BoardError {
    BoardError::full(
        RECIPIENT_SUPERSEDED,
        Some(refusal_detail(
            &old.agent_id,
            new.filter(|_| may_see(sender_principal, &old.principal, owners))
                .map(|n| n.agent_id.as_str()),
            new.is_some(),
        )),
        Some("to"),
        None,
        Some("send"),
    )
}

/// [`refusal`]'s sentence, without a closing period, as the board's other
/// refusal details are (the Console adds one).
fn refusal_detail(old: &str, named: Option<&str>, held: bool) -> String {
    match (named, held) {
        (Some(new), _) => format!(
            "{old} was this T3 thread's earlier session; the thread now runs as {new}, so send to {new}"
        ),
        (None, true) => format!(
            "{old} was a T3 thread's earlier session and no longer reads mail; a newer session \
             of its owner runs that thread now, and its owner's sessions can give you its address"
        ),
        (None, false) => format!(
            "{old} was a T3 thread's earlier session and no longer reads mail; no session runs \
             that thread on the board now, so ask its owner where to send"
        ),
    }
}

/// Move the unread mail of every row `holder` succeeds whose attachment has
/// lapsed onto `holder`, in its order, inside the caller's transaction,
/// which holds `holder`'s row lock. What stays: mail [`STAYS`] matches (the
/// maintainer's), the daemon's own notices (they concern that row's own
/// leases), and a copy of a request the thread already settled (another
/// copy of the same sender and request id is on `holder`, or was
/// acknowledged on any of the thread's rows), which is not moved again. A
/// row that is not [`BOUND`] supplies no mail, but what it acknowledged is
/// settled all the same. Known limit: not where it was the thread's holder,
/// because [`host::displace`] clears its route fields and nothing ties it to
/// the thread any more, so a copy it settled can move once. (A
/// row that takes its thread back still reads its own unread copy, as it
/// did before: nothing moves there.) `holder`'s queue limit is kept; what does not fit moves at a
/// later call. The send event is left as written, so the sender's history
/// keeps the address it wrote.
///
/// Cost, for an admitted T3 row only: one read of `coordination_agents`
/// for its principal's superseded rows on its thread. Only when one has
/// lapsed: a count of `holder`'s queue and one read of the movable mail,
/// limited to the free queue slots (none when the queue is full). Only when
/// that finds mail: row locks on those rows and that mail, one update and
/// one event per message moved. Mail that cannot move is not read again.
pub async fn adopt(
    c: &impl GenericClient,
    holder: &AgentRow,
    now: f64,
    events: &mut Vec<Event>,
) -> Result<Adopted> {
    if !holder.t3_admitted() {
        return Ok(Adopted::default());
    }
    let thread: Vec<(String, bool)> = c
        .query(
            &format!(
                "SELECT agent_id,({BOUND} \
                 AND (attachment_id IS NULL OR coalesce(lease_until,0)<=$6)) \
                 FROM coordination_agents WHERE agent_id<>$1 AND principal=$2 \
                 AND host_kind='t3' AND host_refused=$3 AND host_env=$4 AND host_thread_id=$5 \
                 ORDER BY agent_id"
            ),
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
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let from: Vec<String> = thread
        .iter()
        .filter(|(_, supplies)| *supplies)
        .map(|(id, _)| id.clone())
        .collect();
    if from.is_empty() {
        return Ok(Adopted::default());
    }
    let pending: i64 = c
        .query_one(
            "SELECT count(*) FROM coordination_messages WHERE recipient_agent_id=$1 \
             AND acknowledged_at IS NULL AND expires_at>$2",
            &[&holder.agent_id, &now],
        )
        .await?
        .get(0);
    let free = MAX_PENDING - pending;
    if free <= 0 {
        return Ok(Adopted { moved: 0, from });
    }
    let mut rows: Vec<String> = thread.into_iter().map(|(id, _)| id).collect();
    rows.push(holder.agent_id.clone());
    if movable(c, &from, &rows, &holder.agent_id, now, free, false)
        .await?
        .is_empty()
    {
        return Ok(Adopted { moved: 0, from });
    }
    // Something can move: lock the earlier rows that are still lapsed, then
    // read the mail again under lock.
    let locked: Vec<String> = c
        .query(
            &format!(
                "SELECT agent_id FROM coordination_agents WHERE agent_id=ANY($1) \
                 AND host_refused=$2 AND (attachment_id IS NULL OR coalesce(lease_until,0)<=$3) \
                 AND {BOUND} ORDER BY agent_id FOR UPDATE"
            ),
            &[&from, &host::SUPERSEDED, &now],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let waiting = movable(c, &locked, &rows, &holder.agent_id, now, free, true).await?;
    let mut seq: i64 = c
        .query_one(
            "SELECT next_sequence FROM coordination_agents WHERE agent_id=$1 FOR UPDATE",
            &[&holder.agent_id],
        )
        .await?
        .get(0);
    let mut moved = 0;
    let mut settled = std::collections::HashSet::new();
    for m in waiting {
        // Two unsettled copies of one request on two earlier rows: the
        // first moves, the second then finds it on `holder`.
        if !settled.insert((m.sender_agent_id.clone(), m.request_id.clone())) {
            continue;
        }
        seq += 1;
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

/// [`adopt`]'s movable mail on `from`: unread, unexpired, not the daemon's,
/// not matched by [`STAYS`], and not a copy of a request the thread already
/// settled (another copy on `holder`, or acknowledged on any of the
/// thread's `rows`); at most `limit` messages, in sending order, locked when
/// `lock`.
async fn movable(
    c: &impl GenericClient,
    from: &[String],
    rows: &[String],
    holder: &str,
    now: f64,
    limit: i64,
    lock: bool,
) -> Result<Vec<MessageRow>> {
    let sql = format!(
        "SELECT m.* FROM coordination_messages m WHERE m.recipient_agent_id=ANY($1) \
         AND m.acknowledged_at IS NULL AND m.expires_at>$2 AND m.sender_principal<>$3 \
         AND NOT ({STAYS}) AND NOT EXISTS (SELECT 1 FROM coordination_messages o \
         WHERE o.sender_agent_id=m.sender_agent_id AND o.request_id=m.request_id \
         AND o.message_id<>m.message_id AND o.recipient_agent_id=ANY($4) \
         AND (o.acknowledged_at IS NOT NULL OR o.recipient_agent_id=$5)) \
         ORDER BY m.created_at,m.recipient_agent_id,m.recipient_sequence LIMIT $6{}",
        if lock { " FOR UPDATE OF m" } else { "" }
    );
    Ok(c.query(
        &sql,
        &[&from, &now, &DAEMON_PRINCIPAL, &rows, &holder, &limit],
    )
    .await?
    .iter()
    .map(MessageRow::from_row)
    .collect())
}

/// The mail [`STAYS`] keeps on the lapsed earlier rows `from` (what
/// [`adopt`] returned), for the current session's attach, heartbeat and
/// receive results: `earlier_address_mail`, one entry per address, or
/// `None`. Computed from the messages at each call, on the storage tier, so
/// it goes when they are read, expire or are withdrawn. The session's hooks
/// do not show it (#2487). Reads nothing when `from` is empty.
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
                 AND expires_at>$2 AND repudiated_at IS NULL AND ({STAYS}) \
                 GROUP BY recipient_agent_id ORDER BY recipient_agent_id"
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
                        "Mail from the maintainer waits at this thread's earlier address \
                         {address}; it cannot move to you because the maintainer's \
                         signature names that address. Ask the maintainer to resend it to \
                         you."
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
        // The row's own principal, and the maintainer when the Console lists
        // the row's principal, may learn the link; nobody else.
        assert!(may_see("alice", "alice", &owners));
        assert!(may_see(MAINTAINER_PRINCIPAL, "alice", &owners));
        assert!(!may_see(MAINTAINER_PRINCIPAL, "carol", &owners));
        assert!(!may_see("bob", "alice", &owners));
        let named = refusal_detail(OLD, Some(NEW), true);
        assert!(named.contains(NEW) && named.contains(OLD), "{named}");
        // The Console ends a detail with its own period.
        assert!(!named.ends_with('.'), "{named}");
        let cause = refusal_detail(OLD, None, true);
        assert!(
            !cause.contains(NEW) && cause.contains("newer session"),
            "{cause}"
        );
        // No session holds the thread now (the later one left T3): the
        // address still reads no mail, and the sender is told so.
        let nobody = refusal_detail(OLD, None, false);
        assert!(nobody.contains("no session runs"), "{nobody}");
    }

    #[test]
    fn one_condition_decides_what_stays() {
        // If the maintainer rules that his mail moves too, this is the one
        // line that changes (adopt moves NOT STAYS, earlier_mail reports
        // STAYS).
        assert_eq!(STAYS, "origin='maintainer'");
    }
}
