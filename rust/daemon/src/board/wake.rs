//! Wake decisions at send and ring offers at attach and heartbeat (spec
//! BS7): `_wake_decision`, `_maintainer_wake`, `_serve_wake`, `_live_park`,
//! `_authority`, `_lease_clearer` and `_need_matches`.

use super::canon::{self, float_value};
use super::db::AgentRow;
use super::error::Result;
use super::lease::{CONDUCTOR_EVENTS, CONDUCTOR_PREFIXES};
use super::store::{WakePolicy, listener_path};
use super::text;
use serde_json::{Map, Value, json};
use tokio_postgres::GenericClient;

pub const AUTHORITY_REASONS: [&str; 2] = ["maintainer", "conductor"];
// Rows written under the role's older names still count against the
// authority budget and are still served: `delegate` (until 2026-10-31) and
// `coordinator` (0.16.0, renamed 2026-10-04).
const AUTHORITY_ROW_REASONS: [&str; 4] = ["maintainer", "conductor", "delegate", "coordinator"];
pub const REOPEN_ROW_REASONS: [&str; 5] = [
    "maintainer",
    "conductor",
    "clearer",
    "delegate",
    "coordinator",
];
pub const MAINTAINER_WAKE_REASON: &str = "maintainer_message";
pub const PRIVILEGED_WAKE_REASONS: [&str; 3] = [MAINTAINER_WAKE_REASON, "conductor", "lease_grant"];
const ROLE_ACTORS: [&str; 2] = ["operator", "maintainer"];
const WAKE_SERVE_REPEAT: f64 = 25.0;
const LEASE_CLEAR_GRACE: f64 = 60.0;
const DONE_REOPEN_BY: &str = "urgent mail from the maintainer, the maintainer's conductor for the project, \
     or the park's named clearer";
const WITHHELD_RETRY: &str = "urgent=true, or clears=<its park_needs>, rings this park";
pub const FALLBACK_CODEX: &str = "Mail is queued for receive on the thread's next turn and rings once its Codex \
     doorbell re-arms (the shim watches a thread from its first Pseudolife call after \
     the MCP server starts). For an immediate response, the maintainer types into the \
     session's window.";
pub const FALLBACK_CLAUDE: &str = "Mail is queued for receive on the session's next turn and rings once its Stop-hook \
     listener re-arms at a turn end. Only its host reaches it sooner, and the board cannot \
     tell which host it is: a T3 Code thread takes a thread send, a Claude Desktop Code-tab \
     session its host's session send_message, and a Claude Code CLI session the maintainer \
     typing into its window.";
/// `FALLBACK_CLAUDE_REARMING`: an attached Claude session whose Stop-hook
/// listener is down, usually mid-turn after a ring used it (see
/// `storage/coordination.py`).
pub const FALLBACK_CLAUDE_REARMING: &str = "Mail is queued: the session is open but not listening, which usually means it is \
     working in a turn (often one an earlier ring started, since each ring ends the \
     Stop-hook watcher until the turn ends). Its next Pseudolife tool result shows the \
     mail, and with the plugin's Stop hook the queued ring fires when that turn ends: no \
     resend needed. An interrupted turn, an error-ended one under a plugin older than \
     its StopFailure re-arm, or a session listening only through a wait-mail that has \
     ended re-arms nothing until its next turn: if last_activity stays old, reach it \
     through its host (the board cannot tell which): a T3 Code thread takes a thread \
     send, a Claude Desktop Code-tab session its host's session send_message, and a \
     Claude Code CLI session the maintainer typing into its window.";
pub const FALLBACK_PATHS_CODEX: [&str; 2] = ["codex_doorbell", "maintainer_types"];
pub const FALLBACK_PATHS_CLAUDE: [&str; 3] = [
    "t3_thread_send",
    "claude_desktop_send_message",
    "maintainer_types",
];
/// A detached admitted T3 Code row (spec 2026-12-09 board wake, §4.8,
/// phase 1): nothing on the board can start a turn in a released thread yet.
pub const HOST_UNATTENDED: &str = "Mail is queued for the recipient's next turn. Its T3 Code \
     session is not connected now (T3 Code releases an idle session two minutes after its turn \
     ends), and nothing on the board can start a turn in its thread.";
/// A T3 Code row that is not back since a database restore
/// (`t3::returned`): its receipts name no thread to write to (#2576). A
/// retried send replays its first receipt, so this states the rule, which
/// stays true after the session came back.
pub const HOST_RESTORED: &str = "Mail is queued for the recipient's own session. After the bank \
     was restored from a backup, the board does not ring a T3 Code thread before that session \
     has attached again.";
/// What the recipient's owner can do itself (§4.8): the fixed line, never
/// peer text, because T3 delivers it as a user turn. The owner is a sender
/// with the recipient row's own principal.
pub const HOST_FALLBACK_OWNER: &str = "If your T3 Code can reach this thread, send it only the \
     fixed line `Pseudolife board: mail is waiting for you; read it with memory_message \
     receive.` with `t3_thread_send`. Otherwise tell the maintainer if it is urgent.";
pub const FALLBACK_PATHS_HOST_OWNER: [&str; 2] = ["t3_thread_send", "maintainer_types"];
/// What any other sender can do (§4.10): no ids and no path of its own.
pub const HOST_FALLBACK_OTHER: &str = "Tell the maintainer if it is urgent.";
const ATTENTION_FALLBACK: &str = "One capped bell may queue with turn state unknown; acceptance is not dispatch, reading, or native steering.";

/// A standing park record.
#[derive(Debug, Clone)]
pub struct Park {
    pub park_reason: String,
    pub park_needs: String,
    pub park_clear_by: String,
    pub park_set_at: Option<f64>,
}

/// `_live_park`: a reason set and no `park_expires` in the past.
pub fn live_park(row: &AgentRow, now: f64) -> Option<Park> {
    let reason = row.park_reason.as_ref()?;
    if row.park_expires.is_some_and(|e| e <= now) {
        return None;
    }
    Some(Park {
        park_reason: reason.clone(),
        park_needs: row.park_needs.clone(),
        park_clear_by: row.park_clear_by.clone(),
        park_set_at: row.park_set_at,
    })
}

/// `re.findall(r"\w+", s.lower())`.
fn words(s: &str) -> Vec<String> {
    let lower = s.to_lowercase();
    let mut out = Vec::new();
    let mut current = String::new();
    for c in lower.chars() {
        if text::alnum(c) || c == '_' {
            current.push(c);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// `_need_matches`.
pub fn need_matches(clears: &str, needs: &str) -> bool {
    let left = words(clears);
    let right = words(needs);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    let (short, long) = if left.len() <= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    if !short.iter().any(|w| w.chars().count() >= 4) {
        return false;
    }
    (0..=long.len() - short.len()).any(|i| long[i..i + short.len()] == short[..])
}

fn is_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `_lease_clearer`.
async fn lease_clearer(
    c: &impl GenericClient,
    agent_id: &str,
    name: &str,
    now: f64,
) -> Result<bool> {
    let len = name.chars().count();
    if name == "maintainer" || ((8..=32).contains(&len) && is_hex(name)) {
        return Ok(false);
    }
    Ok(c.query_opt(
        "SELECT 1 AS hit FROM coordination_events WHERE created_at>$1 AND agent_id=$2 \
             AND CASE WHEN event IN ('lease_release','lease_expire') \
             THEN payload::jsonb->>'name'=$3 ELSE false END LIMIT 1",
        &[&(now - LEASE_CLEAR_GRACE), &agent_id, &name],
    )
    .await?
    .is_some())
}

/// `_authority`.
async fn authority(
    c: &impl GenericClient,
    maintainer_principals: &[String],
    sender: &AgentRow,
    recipient: &AgentRow,
    now: f64,
) -> Result<Option<&'static str>> {
    if maintainer_principals.contains(&sender.principal) {
        return Ok(Some("maintainer"));
    }
    conductor_authority(c, sender, recipient, now).await
}

/// Verify the live project hold and its operator/maintainer grant fence.
async fn conductor_authority(
    c: &impl GenericClient,
    sender: &AgentRow,
    recipient: &AgentRow,
    now: f64,
) -> Result<Option<&'static str>> {
    if recipient.project.is_empty() {
        return Ok(None);
    }
    let actors: Vec<String> = ROLE_ACTORS.iter().map(|s| s.to_string()).collect();
    let names: Vec<String> = CONDUCTOR_PREFIXES
        .iter()
        .map(|prefix| format!("{prefix}{}", recipient.project))
        .collect();
    let events: Vec<String> = CONDUCTOR_EVENTS.iter().map(|s| s.to_string()).collect();
    // `_conductor_rows`: a live hold under either of the role's names, with
    // a grant record under either event name that names that same lease, so
    // an old-named hold is proven by its old-named record only.
    let hit = c
        .query_opt(
            "SELECT 1 AS hit FROM coordination_leases l WHERE l.name=ANY($1) \
             AND l.holder_agent_id=$2 AND l.expires_at>$3 AND EXISTS (SELECT 1 \
             FROM coordination_events e WHERE e.event=ANY($5) \
             AND e.actor=ANY($4) AND e.agent_id=l.holder_agent_id \
             AND CASE WHEN e.event=ANY($5) THEN \
             e.payload::jsonb->>'name'=l.name \
             AND (e.payload::jsonb->>'fence')::bigint=l.fence ELSE false END) LIMIT 1",
            &[&names, &sender.agent_id, &now, &actors, &events],
        )
        .await?;
    Ok(hit.map(|_| "conductor"))
}

fn count(row: &tokio_postgres::Row) -> i64 {
    row.get::<_, i64>(0)
}

/// `_no_path`: an attached Claude session whose listener is down reads
/// `listener_rearming`; every other reason is `listener_path`'s, except a
/// detached admitted T3 row's (§4.8). `owner` says whether the sender has the
/// recipient row's own principal, which alone gets the route's ids and the
/// fallback line that names them.
pub(super) fn no_path(
    recipient: &AgentRow,
    missing: &str,
    now: f64,
    owner: bool,
) -> Map<String, Value> {
    let codex = recipient.has_capability("codex");
    let attached = recipient.attachment_id.is_some() && recipient.lease_until.unwrap_or(0.0) > now;
    if !attached && recipient.t3_admitted() {
        return host_unattended(recipient, owner);
    }
    let (missing, fallback) = if codex {
        (missing, FALLBACK_CODEX)
    } else if missing == "listener_expired" && attached {
        ("listener_rearming", FALLBACK_CLAUDE_REARMING)
    } else {
        (missing, FALLBACK_CLAUDE)
    };
    let mut m = Map::new();
    m.insert("decision".into(), json!("no_path"));
    m.insert("reason".into(), json!(missing));
    m.insert("queued".into(), json!(true));
    m.insert("last_activity".into(), float_value(recipient.last_activity));
    m.insert("fallback".into(), json!(fallback));
    m.insert(
        "fallback_paths".into(),
        json!(if codex {
            FALLBACK_PATHS_CODEX.to_vec()
        } else {
            FALLBACK_PATHS_CLAUDE.to_vec()
        }),
    );
    m
}

/// `no_path` / `host_unattended`: refused rows never reach this, so they
/// keep today's receipt for their listener.
fn host_unattended(recipient: &AgentRow, owner: bool) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("decision".into(), json!("no_path"));
    m.insert("reason".into(), json!("host_unattended"));
    m.insert("queued".into(), json!(true));
    m.insert("last_activity".into(), float_value(recipient.last_activity));
    let returned = super::t3::returned(recipient);
    if owner && returned {
        m.insert(
            "fallback".into(),
            json!(format!("{HOST_UNATTENDED} {HOST_FALLBACK_OWNER}")),
        );
        m.insert("fallback_paths".into(), json!(FALLBACK_PATHS_HOST_OWNER));
        m.insert("host_thread_id".into(), json!(recipient.host_thread_id));
        m.insert("host_env".into(), json!(recipient.host_env));
    } else {
        let text = if returned {
            HOST_UNATTENDED
        } else {
            HOST_RESTORED
        };
        m.insert(
            "fallback".into(),
            json!(format!("{text} {HOST_FALLBACK_OTHER}")),
        );
        m.insert("fallback_paths".into(), json!([]));
    }
    m
}

/// A replayed send returns the receipt stored with the message. When that
/// receipt names a T3 route the recipient no longer holds (another row took
/// it over, or an attach without `host` cleared it), its ids would now start
/// a turn in a session that reads a different mailbox, so the replay keeps
/// the decision and gives the text a sender without ids gets (§4.8, §4.2).
/// A recipient that is not back since a restore keeps its route but gets the
/// same (`t3::returned`).
pub fn replay_route(wake: &mut Value, recipient: Option<&AgentRow>) {
    let Some(m) = wake.as_object_mut() else {
        return;
    };
    let Some(thread) = m.get("host_thread_id").and_then(Value::as_str) else {
        return;
    };
    let env = m.get("host_env").and_then(Value::as_str);
    let held = recipient.is_some_and(|r| {
        r.t3_admitted()
            && super::t3::returned(r)
            && r.host_thread_id.as_deref() == Some(thread)
            && r.host_env.as_deref() == env
    });
    if held {
        return;
    }
    let text = if recipient.is_some_and(|r| r.t3_admitted() && !super::t3::returned(r)) {
        HOST_RESTORED
    } else {
        HOST_UNATTENDED
    };
    m.remove("host_thread_id");
    m.remove("host_env");
    m.insert(
        "fallback".into(),
        json!(format!("{text} {HOST_FALLBACK_OTHER}")),
    );
    m.insert("fallback_paths".into(), json!([]));
}

#[cfg(test)]
pub(super) fn no_path_for_test(
    recipient: &AgentRow,
    missing: &str,
    now: f64,
    owner: bool,
) -> Map<String, Value> {
    no_path(recipient, missing, now, owner)
}

fn recently_active(last_activity: f64, now: f64, active_seconds: i64) -> bool {
    last_activity > now - active_seconds as f64
}

/// `_wake_decision`. The returned object may carry `_ring`, which `send`
/// pops into the audit payload before storing the decision.
#[allow(clippy::too_many_arguments)]
pub async fn wake_decision(
    c: &impl GenericClient,
    policy: &WakePolicy,
    maintainer_principals: &[String],
    sender: &AgentRow,
    recipient: &AgentRow,
    now: f64,
    clears: Option<&str>,
    urgent: bool,
    message_id: &str,
    maintainer: bool,
    owner: bool,
) -> Result<Map<String, Value>> {
    if maintainer {
        return maintainer_wake(c, policy, sender, recipient, now, message_id, false, owner).await;
    }
    if conductor_authority(c, sender, recipient, now)
        .await?
        .is_some()
    {
        return maintainer_wake(c, policy, sender, recipient, now, message_id, true, owner).await;
    }
    let park = live_park(recipient, now);
    let done = park.as_ref().is_some_and(|p| p.park_reason == "done");
    let mut need = Map::new();
    if let Some(p) = park.as_ref().filter(|_| !done) {
        need.insert("park_needs".into(), json!(p.park_needs));
        need.insert("park_clear_by".into(), json!(p.park_clear_by));
    }
    let with_need = |mut m: Map<String, Value>, need: &Map<String, Value>| {
        for (k, v) in need {
            m.insert(k.clone(), v.clone());
        }
        m
    };
    let attention = park.is_none() && urgent && recipient.has_capability("codex");
    if !attention
        && park.is_none()
        && recently_active(recipient.last_activity, now, policy.active_seconds)
    {
        return Ok(obj_map(json!({"decision": "hinted", "reason": "active"})));
    }
    let auth = if urgent {
        authority(c, maintainer_principals, sender, recipient, now).await?
    } else {
        None
    };
    let hour = now - 3600.0;
    let day = now - 86400.0;
    let how: &str;
    if done {
        let park = park.as_ref().expect("done park");
        let mut h = auth;
        if h.is_none()
            && urgent
            && !park.park_clear_by.is_empty()
            && (park.park_clear_by == sender.agent_id
                || lease_clearer(c, &sender.agent_id, &park.park_clear_by, now).await?)
        {
            h = Some("clearer");
        }
        let Some(h) = h else {
            return Ok(obj_map(
                json!({"decision": "not_needed", "reason": "parked_done",
                                     "reopen_by": DONE_REOPEN_BY}),
            ));
        };
        how = h;
    } else if let Some(park) = park.as_ref() {
        let mut h: Option<&str> = None;
        if park.park_clear_by == sender.agent_id
            || super::succession::succeeds(c, sender, &park.park_clear_by).await?
        {
            // #2478: a clearer named by an earlier address of a T3 thread
            // is that thread's current session; a done park stays exact.
            h = Some("clearer");
        } else if park.park_clear_by == "anyone" {
            h = Some("anyone");
        } else if !park.park_clear_by.is_empty()
            && lease_clearer(c, &sender.agent_id, &park.park_clear_by, now).await?
        {
            h = Some("clearer");
        } else if clears.is_some_and(|cl| need_matches(cl, &park.park_needs)) {
            h = Some("clears");
        } else if urgent {
            h = Some(auth.unwrap_or("urgent"));
        }
        let Some(h) = h else {
            let mut m = obj_map(json!({"decision": "withheld", "reason": "need_not_cleared"}));
            m = with_need(m, &need);
            m.insert("retry".into(), json!(WITHHELD_RETRY));
            return Ok(m);
        };
        how = h;
    } else if urgent {
        how = auth.unwrap_or("urgent");
    } else {
        return Ok(obj_map(
            json!({"decision": "not_needed", "reason": "no_park"}),
        ));
    }
    let counts_urgent = how == "urgent" || (done && how == "clearer");
    if counts_urgent && !crate::mutants::active("board-urgent-cap-off") {
        let sent = count(
            &c.query_one(
                "SELECT count(*) AS n FROM coordination_wakes WHERE \
                 sender_agent_id=$1 AND urgent AND created_at>$2",
                &[&sender.agent_id, &hour],
            )
            .await?,
        );
        if sent >= policy.urgent_per_sender_per_hour {
            return Ok(with_need(
                obj_map(json!({"decision": "capped", "reason": "urgent_sender_hour"})),
                &need,
            ));
        }
    } else if AUTHORITY_REASONS.contains(&how) {
        let reasons: Vec<String> = AUTHORITY_ROW_REASONS
            .iter()
            .map(|s| s.to_string())
            .collect();
        let sent = count(
            &c.query_one(
                "SELECT count(*) AS n FROM coordination_wakes WHERE \
                 sender_agent_id=$1 AND reason=ANY($2) AND created_at>$3",
                &[&sender.agent_id, &reasons, &hour],
            )
            .await?,
        );
        if sent >= policy.authority_per_sender_per_hour {
            return Ok(with_need(
                obj_map(json!({"decision": "capped", "reason": "authority_sender_hour"})),
                &need,
            ));
        }
    }
    let decision = if attention { "attention" } else { "rung" };
    let reason = how;
    let stagger_floor = now - policy.fan_out_stagger_seconds as f64;
    let counts = c
        .query_one(
            "SELECT count(*) FILTER (WHERE recipient_agent_id=$1 AND created_at>$2) AS recipient,\
             count(*) FILTER (WHERE created_at>$3) AS night,\
             max(ring_at) FILTER (WHERE sender_agent_id=$4 AND ring_at>$5) AS burst \
             FROM coordination_wakes WHERE NOT (reason=ANY($6))",
            &[
                &recipient.agent_id,
                &hour,
                &day,
                &sender.agent_id,
                &stagger_floor,
                &PRIVILEGED_WAKE_REASONS.to_vec(),
            ],
        )
        .await?;
    let recipient_count: i64 = counts.get(0);
    let night: i64 = counts.get(1);
    let burst: Option<f64> = counts.get(2);
    if recipient_count >= policy.per_recipient_per_hour {
        return Ok(with_need(
            obj_map(json!({"decision": "capped", "reason": "recipient_hour"})),
            &need,
        ));
    }
    if night >= policy.nightly_total {
        return Ok(with_need(
            obj_map(json!({"decision": "capped", "reason": "nightly"})),
            &need,
        ));
    }
    let mut ring_at = now;
    if let Some(burst) = burst {
        ring_at = now.max(burst + policy.fan_out_stagger_seconds as f64);
    }
    let (route, host_state, origin) =
        super::t3_ring::decide_columns(recipient, Some(&sender.agent_id));
    c.execute(
        "INSERT INTO coordination_wakes (recipient_agent_id,sender_agent_id,message_id,\
         decision,reason,urgent,ring_at,created_at,route,host_state,origin_agent_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
        &[
            &recipient.agent_id,
            &sender.agent_id,
            &message_id,
            &decision,
            &reason,
            &counts_urgent,
            &ring_at,
            &now,
            &route,
            &host_state,
            &origin,
        ],
    )
    .await?;
    if attention {
        let mut m = obj_map(json!({
            "decision": "no_path", "reason": "no_steer_path", "attention": true,
            "delivery": "queue_pending", "recipient_state": "unknown", "queue_allowed": true,
        }));
        m.insert("ring_at".into(), float_value(ring_at));
        m.insert("fallback".into(), json!(ATTENTION_FALLBACK));
        m.insert("_ring".into(), json!(reason));
        return Ok(m);
    }
    if route.is_some() {
        let mut m = with_need(t3_ring_wake(reason, ring_at), &need);
        if done {
            m.insert("reopened".into(), json!(true));
        }
        return Ok(m);
    }
    if let Some(missing) = listener_path(recipient, now) {
        let mut m = with_need(no_path(recipient, missing, now, owner), &need);
        if done {
            m.insert("reopened".into(), json!(true));
        }
        m.insert("_ring".into(), json!(reason));
        return Ok(m);
    }
    let mut m = obj_map(json!({"decision": decision, "reason": reason}));
    m.insert("ring_at".into(), float_value(ring_at));
    if done {
        m.insert("reopened".into(), json!(true));
    }
    m.insert("_ring".into(), json!(reason));
    Ok(m)
}

/// A committed grant uses one ordinary daemon message, without peer caps.
pub async fn lease_grant_wake(
    c: &impl GenericClient,
    sender: &AgentRow,
    recipient: &AgentRow,
    now: f64,
    message_id: &str,
    owner: bool,
    fence: Option<i64>,
) -> Result<Map<String, Value>> {
    // The grant's sender is the daemon's own identity, never an executor:
    // its originator, and the cap slot its settle reserved, come from the
    // grant's event (§4.3, §4.5).
    let (reserved, origin) = match fence {
        Some(f) if recipient.t3.ring_mode_t3 => {
            super::t3_ring::grant_reservation(c, &recipient.agent_id, f).await?
        }
        _ => (false, None),
    };
    let (route, host_state, origin) = super::t3_ring::decide_columns(recipient, origin.as_deref());
    let reserved = reserved && route.is_some();
    let (cap_env, cap_thread) = if reserved {
        (recipient.host_env.clone(), recipient.host_thread_id.clone())
    } else {
        (None, None)
    };
    c.execute(
        "INSERT INTO coordination_wakes (recipient_agent_id,sender_agent_id,message_id,\
         decision,reason,urgent,ring_at,created_at,route,host_state,origin_agent_id,\
         cap_reserved,cap_env,cap_thread) \
         VALUES ($1,$2,$3,'rung','lease_grant',false,$4,$4,$5,$6,$7,$8,$9,$10)",
        &[
            &recipient.agent_id,
            &sender.agent_id,
            &message_id,
            &now,
            &route,
            &host_state,
            &origin,
            &reserved,
            &cap_env,
            &cap_thread,
        ],
    )
    .await?;
    if route.is_some() {
        return Ok(t3_ring_wake("lease_grant", now));
    }
    let mut decision = if let Some(missing) = listener_path(recipient, now) {
        no_path(recipient, missing, now, owner)
    } else {
        obj_map(json!({"decision": "rung", "reason": "lease_grant", "ring_at": float_value(now)}))
    };
    decision.insert("_ring".into(), json!("lease_grant"));
    Ok(decision)
}

/// `_maintainer_wake`: verified conductors share delivery but have a sender budget.
#[allow(clippy::too_many_arguments)]
async fn maintainer_wake(
    c: &impl GenericClient,
    policy: &WakePolicy,
    sender: &AgentRow,
    recipient: &AgentRow,
    now: f64,
    message_id: &str,
    conductor: bool,
    owner: bool,
) -> Result<Map<String, Value>> {
    let reason = if conductor {
        "conductor"
    } else {
        MAINTAINER_WAKE_REASON
    };
    let column = if conductor {
        "sender_agent_id"
    } else {
        "recipient_agent_id"
    };
    let identity = if conductor {
        &sender.agent_id
    } else {
        &recipient.agent_id
    };
    let reasons: Vec<String> = if conductor {
        AUTHORITY_ROW_REASONS
            .iter()
            .map(|s| s.to_string())
            .collect()
    } else {
        vec![MAINTAINER_WAKE_REASON.to_string()]
    };
    let sent = count(
        &c.query_one(
            &format!(
                "SELECT count(*) AS n FROM coordination_wakes WHERE \
                      {column}=$1 AND reason=ANY($2) AND created_at>$3"
            ),
            &[identity, &reasons, &(now - 3600.0)],
        )
        .await?,
    );
    let cap = if conductor {
        policy.authority_per_sender_per_hour
    } else {
        policy.maintainer_per_recipient_per_hour
    };
    if sent >= cap {
        return Ok(obj_map(
            json!({"decision": "capped", "reason": if conductor {
                "authority_sender_hour" } else { "maintainer_hour" }}),
        ));
    }
    let (route, host_state, origin) =
        super::t3_ring::decide_columns(recipient, Some(&sender.agent_id));
    c.execute(
        "INSERT INTO coordination_wakes (recipient_agent_id,sender_agent_id,message_id,\
         decision,reason,urgent,ring_at,created_at,route,host_state,origin_agent_id) \
         VALUES ($1,$2,$3,'rung',$4,false,$5,$6,$7,$8,$9)",
        &[
            &recipient.agent_id,
            &sender.agent_id,
            &message_id,
            &reason,
            &now,
            &now,
            &route,
            &host_state,
            &origin,
        ],
    )
    .await?;
    let mut m = if route.is_some() {
        let mut m = t3_ring_wake(reason, now);
        m.remove("_ring");
        m
    } else if let Some(missing) = listener_path(recipient, now) {
        no_path(recipient, missing, now, owner)
    } else {
        let mut m = obj_map(json!({"decision": "rung", "reason": reason}));
        m.insert("ring_at".into(), float_value(now));
        m
    };
    m.insert("_ring".into(), json!(reason));
    if conductor && live_park(recipient, now).is_some_and(|p| p.park_reason == "done") {
        m.insert("reopened".into(), json!(true));
    }
    Ok(m)
}

/// The stored decision of a T3 ring (§4.5): `rung`, never `queued`, so the
/// delivery read keeps returning its mail if the row falls back to
/// listening. The send stores the sender's receipt under `receipt`.
fn t3_ring_wake(reason: &str, ring_at: f64) -> Map<String, Value> {
    let mut m = obj_map(json!({"decision": "rung", "reason": reason, "route": super::t3::T3}));
    m.insert("ring_at".into(), float_value(ring_at));
    m.insert("_ring".into(), json!(reason));
    m
}

fn obj_map(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

#[derive(Clone)]
struct Offerable {
    decision: String,
    reason: String,
    ring_at: f64,
    created_at: f64,
    wake_id: i64,
    served_at: Option<f64>,
    expires_at: f64,
    queue_allowed: bool,
    queued: bool,
    park_authorized: bool,
}

/// The event sequence of the update that set the live park, when its stamp
/// matches the park: mail sent after it is `park_authorized`.
async fn park_event_seq(
    c: &impl GenericClient,
    agent_id: &str,
    park: &Park,
) -> Result<Option<i64>> {
    let event = c
        .query_opt(
            "SELECT seq,payload::jsonb->'fields'->'park_set_at' AS park_set_at \
             FROM coordination_events WHERE agent_id=$1 AND event='update' \
             AND payload::jsonb->'fields' ? 'park_set_at' ORDER BY seq DESC LIMIT 1",
            &[&agent_id],
        )
        .await?;
    let Some(event) = event else {
        return Ok(None);
    };
    let stamp = event.get::<_, Option<super::db::JsonValue>>(1).map(|v| v.0);
    let stamp = stamp.as_ref().and_then(canon::as_f64);
    Ok((stamp == park.park_set_at).then(|| event.get(0)))
}

/// [`park_event_seq`] for any row with a live park, `None` without one.
pub async fn park_seq(c: &impl GenericClient, row: &AgentRow, now: f64) -> Result<Option<i64>> {
    match live_park(row, now) {
        Some(p) => park_event_seq(c, &row.agent_id, &p).await,
        None => Ok(None),
    }
}

/// `_serve_wake`: the newest pending ring for this address, or null. T3
/// rings are an executor's to claim, never a listener's (§4.5).
pub async fn serve_wake(c: &impl GenericClient, agent_id: &str, now: f64) -> Result<Value> {
    let row = c
        .query_one(
            "SELECT * FROM coordination_agents WHERE agent_id=$1",
            &[&agent_id],
        )
        .await?;
    let row = AgentRow::from_row(&row);
    let codex = row.has_capability("codex");
    let park = if codex { live_park(&row, now) } else { None };
    let reopen_only = park.as_ref().is_some_and(|p| p.park_reason == "done");
    let park_seq = match park.as_ref() {
        Some(p) => park_event_seq(c, agent_id, p).await?,
        None => None,
    };
    let listening = listener_path(&row, now).is_none();
    let ring_allowed = park_seq.is_some() && listening;
    if !codex && !listening {
        return Ok(Value::Null);
    }
    let seq_floor = park_seq.unwrap_or(0);
    let mut rows: Vec<Offerable> = c
        .query(
            "SELECT w.decision,w.reason,w.ring_at,w.created_at,w.wake_id,w.served_at,m.expires_at,\
             coalesce(m.wake->>'queue_allowed'='true',false) AS queue_allowed,\
             coalesce(m.wake->>'queued'='true',false) AS queued,\
             EXISTS (SELECT 1 FROM coordination_events s WHERE s.event='send' \
             AND s.message_id=w.message_id AND s.seq>$1) AS park_authorized FROM coordination_wakes w \
             JOIN coordination_messages m ON m.message_id=w.message_id \
             AND m.recipient_agent_id=w.recipient_agent_id WHERE w.recipient_agent_id=$2 \
             AND w.decision IN ('rung','attention') AND coalesce(w.route,'listener')='listener' \
             AND m.acknowledged_at IS NULL AND m.expires_at>$3 \
             AND (w.reason<>'lease_grant' OR EXISTS (SELECT 1 FROM coordination_leases l \
             WHERE l.holder_agent_id=m.recipient_agent_id AND l.expires_at>$3 \
             AND m.request_id='lease-grant:'||l.fence::text))",
            &[&seq_floor, &agent_id, &now],
        )
        .await?
        .iter()
        .map(|r| Offerable {
            decision: r.get(0),
            reason: r.get(1),
            ring_at: r.get(2),
            created_at: r.get(3),
            wake_id: r.get(4),
            served_at: r.get(5),
            expires_at: r.get(6),
            queue_allowed: r.get(7),
            queued: r.get(8),
            park_authorized: r.get(9),
        })
        .collect();
    if reopen_only {
        rows.retain(|item| {
            PRIVILEGED_WAKE_REASONS.contains(&item.reason.as_str())
                || (park_seq.is_some()
                    && item.decision == "rung"
                    && REOPEN_ROW_REASONS.contains(&item.reason.as_str())
                    && item.park_authorized)
        });
    }
    if rows.is_empty() {
        return Ok(Value::Null);
    }
    let max_ring = |rows: &[Offerable]| rows.iter().map(|r| r.ring_at).fold(f64::MIN, f64::max);
    if codex {
        let eligible: Vec<Offerable> = rows
            .iter()
            .filter(|item| {
                item.decision == "attention"
                    || (listening && PRIVILEGED_WAKE_REASONS.contains(&item.reason.as_str()))
                    || (ring_allowed && item.park_authorized)
            })
            .cloned()
            .collect();
        if eligible.is_empty() {
            return Ok(json!({"decision": "attention", "reason": "no_steer_path",
                             "ring_at": float_value(max_ring(&rows))}));
        }
        rows = eligible;
    }
    if !listening {
        rows.retain(|item| item.decision == "attention");
        if rows.is_empty() {
            return Ok(Value::Null);
        }
    }
    // System mail gets its first handoff before a newer peer can delay or
    // downgrade it. Only the selected rows are marked served below.
    // Losing peer rows remain unstamped and may ring after system mail is
    // acknowledged: they have not yet had a handoff.
    let latest = rows
        .iter()
        .max_by(|a, b| {
            a.created_at
                .total_cmp(&b.created_at)
                .then(a.wake_id.cmp(&b.wake_id))
        })
        .expect("eligible rows");
    let latest_privileged = PRIVILEGED_WAKE_REASONS.contains(&latest.reason.as_str());
    let privileged: Vec<Offerable> = rows
        .iter()
        .filter(|item| {
            PRIVILEGED_WAKE_REASONS.contains(&item.reason.as_str())
                && (codex
                    || item.queued
                    || item.served_at.is_none()
                    || item
                        .served_at
                        .is_some_and(|at| at > now - WAKE_SERVE_REPEAT))
        })
        .cloned()
        .collect();
    let unserved: Vec<Offerable> = privileged
        .iter()
        .filter(|item| item.served_at.is_none())
        .cloned()
        .collect();
    if !unserved.is_empty() {
        rows = unserved;
    } else if !privileged.is_empty() && latest_privileged {
        rows = privileged;
    }
    let mut newest = &rows[0];
    for r in &rows[1..] {
        if (r.created_at, r.wake_id) > (newest.created_at, newest.wake_id) {
            newest = r;
        }
    }
    if !codex
        && !rows.iter().any(|r| r.queued)
        && newest
            .served_at
            .is_some_and(|at| at <= now - WAKE_SERVE_REPEAT)
    {
        return Ok(Value::Null);
    }
    let offered: Vec<i64> = rows.iter().map(|item| item.wake_id).collect();
    c.execute(
        "UPDATE coordination_wakes SET served_at=$1 WHERE wake_id=ANY($2) AND served_at IS NULL",
        &[&now, &offered],
    )
    .await?;
    let ring_at = max_ring(&rows);
    let mut offer = json!({"decision": newest.decision, "reason": newest.reason,
                           "ring_at": float_value(ring_at)});
    if codex {
        offer["message_expires_at"] = float_value(newest.expires_at);
        if newest.decision == "attention" {
            offer["queue_allowed"] = json!(newest.queue_allowed && park.is_none() && listening);
            offer["recipient_state"] = json!("unknown");
        }
    }
    Ok(offer)
}

#[cfg(test)]
mod no_path_tests {
    use super::*;

    fn row(attached: bool, capabilities: Value) -> AgentRow {
        AgentRow {
            agent_id: "a".repeat(32),
            principal: "alice".into(),
            credential_hash: Some("h".into()),
            label: String::new(),
            project: String::new(),
            task: String::new(),
            status: String::new(),
            episode: String::new(),
            capabilities,
            wake_enabled: false,
            created_at: 900.0,
            last_activity: 950.0,
            lifecycle: "attached".into(),
            next_sequence: 0,
            attachment_id: attached.then(|| "listener".to_string()),
            generation: 1,
            lease_until: attached.then_some(1060.0),
            status_expires_at: None,
            children: json!([]),
            park_reason: None,
            park_needs: String::new(),
            park_clear_by: String::new(),
            park_resume: String::new(),
            park_expires: None,
            park_set_at: None,
            parent_agent_id: None,
            parent_thread: None,
            name: String::new(),
            name_source: String::new(),
            name_set_at: None,
            harness_name: String::new(),
            host_kind: None,
            host_thread_id: None,
            host_env: None,
            host_generation: 0,
            host_refused: None,
            t3: Default::default(),
        }
    }

    /// `test_an_attached_claude_session_whose_ring_used_its_listener_is_rearming`:
    /// an attached Claude row whose listener is down reads
    /// `listener_rearming`; a detached one, or a Codex thread, keeps
    /// `listener_expired` and its client's fallback.
    #[test]
    fn an_attached_claude_session_without_a_listener_is_rearming() {
        let claude = json!({"ring": true, "ring_armed_until": 0});
        let open = row(true, claude.clone());
        assert_eq!(listener_path(&open, 1000.0), Some("listener_expired"));
        let m = no_path(&open, "listener_expired", 1000.0, true);
        assert_eq!(m["decision"], json!("no_path"));
        assert_eq!(m["reason"], json!("listener_rearming"));
        assert_eq!(m["queued"], json!(true));
        assert_eq!(m["fallback"], json!(FALLBACK_CLAUDE_REARMING));
        assert_eq!(
            m["fallback_paths"],
            json!([
                "t3_thread_send",
                "claude_desktop_send_message",
                "maintainer_types"
            ])
        );
        let gone = no_path(&row(false, claude), "listener_expired", 1000.0, true);
        assert_eq!(
            (&gone["reason"], &gone["fallback"]),
            (&json!("listener_expired"), &json!(FALLBACK_CLAUDE))
        );
        let codex = no_path(
            &row(
                true,
                json!({"codex": false, "ring": true, "ring_armed_until": 0}),
            ),
            "listener_expired",
            1000.0,
            true,
        );
        assert_eq!(
            (&codex["reason"], &codex["fallback"]),
            (&json!("listener_expired"), &json!(FALLBACK_CODEX))
        );
        let unknown = no_path(
            &row(true, json!({"ring": true})),
            "listener_unknown",
            1000.0,
            true,
        );
        assert_eq!(unknown["reason"], json!("listener_unknown"));
    }
}

#[cfg(test)]
mod activity_tests {
    #[test]
    fn strict_activity_boundary_matches_python() {
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../harness/board/goldens/mail-activity.json"
        ))
        .unwrap();
        for case in cases.as_array().unwrap() {
            assert_eq!(
                super::recently_active(
                    case["last_activity"].as_f64().unwrap(),
                    case["now"].as_f64().unwrap(),
                    case["active_seconds"].as_i64().unwrap()
                ),
                case["wake"]["decision"] == "hinted",
                "{case}"
            );
        }
    }
}
