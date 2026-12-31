//! Host identity (spec `docs/specs/2026-12-09-board-wake-across-hosts.md`
//! §4.2, phase 1): the `attach` parameter `host`, its admission as a route,
//! and the refusal reasons the daemon names.
//!
//! A route reaches no process yet. It decides only what a sender's receipt
//! says about a detached session and what a parked session's own update
//! result says. The guard still refuses whatever it does not positively
//! recognise, because phase 2a will spawn the host's CLI from these values
//! (§4.10).

use super::db::AgentRow;
use super::error::{BoardError, Result};
use super::succession::BOUND;
use serde_json::{Map, Value, json};
use tokio_postgres::GenericClient;

pub const T3: &str = "t3";
/// The reasons a shim names. It sends `host` only for a session that reads
/// as T3's own provider session, so each says why that session has no route.
pub const SHIM_REASONS: [&str; 4] = [
    "thread_id_shape",
    "no_env_id",
    "nested_session",
    "no_marker",
];
pub const NOT_RESUMABLE: &str = "not_resumable";
pub const DUPLICATE_ROUTE: &str = "duplicate_route";
/// What the owner's view says beside `duplicate_route` (§4.2, §9 question
/// 11): the bare code names no cause or way out, and the refused session
/// keeps its listener path while a holder of another principal can keep
/// the pair until prune deletes its row.
pub const DUPLICATE_ROUTE_DETAIL: &str = "Another session holds this T3 thread's route, so the board does not ring this session through T3 Code; mail and listener rings still reach it. When the holder is a session of this principal, this session takes the route over at its next attach after the holder's attachment lapses. When it belongs to another principal, the route is freed only when that session attaches without a T3 route or its row is pruned after 7 days with no activity, lease or mail to or from it; nothing on this side clears it sooner.";
/// Stored by [`displace`] on the earlier row of a thread another row of the
/// same principal took over (#2478): the row keeps its thread and
/// environment ids, so the board can name the thread's current session, but
/// holds no route.
pub const SUPERSEDED: &str = "superseded";
/// What the owner's view says beside `superseded`.
pub const SUPERSEDED_DETAIL: &str = "A newer session of this principal took over this session's T3 thread, so this address no longer reads mail once its attachment has lapsed: a send to it is refused with the newer session's address, and unread mail waiting here moves to that session, except mail from the maintainer, which stays here. This session takes the thread back when it attaches in that thread after the newer session's attachment lapses.";
pub const NO_MARKER: &str = "no_marker";
pub const NESTED_SESSION: &str = "nested_session";
pub const MAX_ROUTE_ID: usize = 256;

/// A T3 thread or environment id: 1 to 256 characters from
/// `[A-Za-z0-9:%._-]`, not starting with `-`, which the `t3` CLI would read
/// as an option. There is no list of shapes (§4.2).
pub fn route_id(value: &str) -> bool {
    (1..=MAX_ROUTE_ID).contains(&value.len())
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":%._-".contains(&b))
}

/// What an attach offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offered {
    /// No `host`: a session that does not read as T3's own.
    None,
    /// The shim recognised T3's session but has no route to offer.
    Refused(&'static str),
    Route {
        thread_id: String,
        env: String,
    },
}

fn refused(detail: &str) -> BoardError {
    BoardError::full(
        "invalid_host",
        Some(format!(
            "{detail}; host is {{\"kind\": \"t3\", \"thread_id\": <id>, \"env\": <id>}} or \
             {{\"kind\": \"t3\", \"refused\": <one of {}>}}, ids 1 to {MAX_ROUTE_ID} characters \
             from A-Z a-z 0-9 : % . _ -; nothing was attached",
            SHIM_REASONS.join(", ")
        )),
        Some("host"),
        None,
        Some("attach"),
    )
}

/// Parse attach's `host`, refusing every shape it does not recognise.
pub fn parse(value: Option<&Value>) -> Result<Offered> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(Offered::None);
    };
    let Some(map) = value.as_object() else {
        return Err(refused("host must be an object"));
    };
    if let Some(key) = map
        .keys()
        .find(|k| !["kind", "thread_id", "env", "refused"].contains(&k.as_str()))
    {
        let shown: String = key
            .chars()
            .take(40)
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        return Err(refused(&format!("host does not take {shown:?}")));
    }
    if map.get("kind").and_then(Value::as_str) != Some(T3) {
        return Err(refused("host kind must be \"t3\""));
    }
    let text = |key: &str| map.get(key).map(|v| v.as_str().ok_or(()));
    match (text("refused"), text("thread_id"), text("env")) {
        (Some(Ok(reason)), None, None) => SHIM_REASONS
            .iter()
            .find(|r| **r == reason)
            .map(|r| Offered::Refused(r))
            .ok_or_else(|| refused("host refused is not a reason this daemon knows")),
        (None, Some(Ok(thread_id)), Some(Ok(env))) if route_id(thread_id) && route_id(env) => {
            Ok(Offered::Route {
                thread_id: thread_id.to_string(),
                env: env.to_string(),
            })
        }
        (None, Some(_), Some(_)) => Err(refused("host thread_id or env is not a route id")),
        _ => Err(refused(
            "host needs thread_id and env together, or refused alone",
        )),
    }
}

/// The host columns an attach writes, and what its own reply says.
#[derive(Debug, Clone, PartialEq)]
pub struct Admission {
    pub kind: Option<&'static str>,
    pub thread_id: Option<String>,
    pub env: Option<String>,
    pub generation: i64,
    pub refused: Option<&'static str>,
}

impl Admission {
    /// Whether the row's stored host columns change.
    pub fn changes(&self, row: &AgentRow) -> bool {
        row.host_kind.as_deref() != self.kind
            || row.host_thread_id != self.thread_id
            || row.host_env != self.env
            || row.host_generation != self.generation
            || row.host_refused.as_deref() != self.refused
    }

    /// A refused return to the very route this row lost changes no
    /// ownership. Reply with the refusal, but keep the earlier address
    /// for when this attachment lapses. An offer alone proves no link.
    pub fn keeps_predecessor(&self, row: &AgentRow, offered: &Offered) -> bool {
        self.refused == Some(DUPLICATE_ROUTE)
            && super::succession::superseded(row)
            && matches!(offered, Offered::Route { thread_id, env }
                if row.host_thread_id.as_ref() == Some(thread_id)
                    && row.host_env.as_ref() == Some(env))
    }

    /// The attach reply's `host`, for the row's own principal; `None` when
    /// the row has no host. The shim writes its local binding from it.
    pub fn reply(&self) -> Option<Value> {
        let kind = self.kind?;
        let mut m = Map::new();
        m.insert("kind".into(), json!(kind));
        match self.refused {
            Some(reason) => {
                m.insert("refused".into(), json!(reason));
            }
            None => {
                m.insert("generation".into(), json!(self.generation));
            }
        }
        Some(Value::Object(m))
    }

    /// The attach event's record: the kind, the generation or the refusal,
    /// never the ids.
    pub fn audit(&self) -> Option<Value> {
        self.reply()
    }
}

/// Decide what an attach's offer admits for `row` (§4.2), given whether
/// another admitted row with a live attachment holds the same route
/// (`taken`). An attach without `host` clears the route, so a row resumed
/// by a session that does not read as T3's own reads as non-T3 again; the
/// generation never decreases.
pub fn decide(row: &AgentRow, offered: &Offered, taken: bool) -> Admission {
    let none = Admission {
        kind: None,
        thread_id: None,
        env: None,
        generation: row.host_generation,
        refused: None,
    };
    let refusal = |reason: &'static str| Admission {
        kind: Some(T3),
        thread_id: None,
        env: None,
        generation: row.host_generation,
        refused: Some(reason),
    };
    // A subagent row never carries a route: it is not T3's provider session.
    if row.parent_thread.is_some() {
        return none;
    }
    let (thread_id, env) = match offered {
        Offered::None => return none,
        Offered::Refused(reason) => return refusal(reason),
        Offered::Route { thread_id, env } => (thread_id, env),
    };
    // No Codex marker is proven (§4.2), so a Codex row never holds a route,
    // whatever its shim sent.
    if row.has_capability("codex") {
        return refusal(NO_MARKER);
    }
    // A ring would resume such a thread into a row that cannot read this
    // mailbox. Only an explicit `resumable: true` is recognised.
    if row.capability("resumable") != Some(&Value::Bool(true)) {
        return refusal(NOT_RESUMABLE);
    }
    if taken {
        return refusal(DUPLICATE_ROUTE);
    }
    let same = row.t3_admitted()
        && row.host_thread_id.as_deref() == Some(thread_id.as_str())
        && row.host_env.as_deref() == Some(env.as_str());
    Admission {
        kind: Some(T3),
        thread_id: Some(thread_id.clone()),
        env: Some(env.clone()),
        generation: if same {
            row.host_generation
        } else {
            row.host_generation + 1
        },
        refused: None,
    }
}

/// Take the route's lock for the rest of the transaction, so two attaches
/// naming one route are decided one after the other. Attach takes it before
/// it locks its own row, so a transaction holding it never waits on a row
/// lock held by another attach waiting for it.
pub async fn lock_route(c: &impl GenericClient, offered: &Offered) -> Result<()> {
    if let Offered::Route { thread_id, env } = offered {
        let key = format!("coordination-host-route:{env}:{thread_id}");
        c.execute(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&key],
        )
        .await?;
    }
    Ok(())
}

/// Another row's attachment is live: attached in §4.3's sense (a heartbeat
/// within `t3::ATTACHED_WINDOW`, so `lease_until` more than
/// `t3::LIVE_MARGIN` ahead; phase 2a replaces phase 1's bare lease test,
/// which counted a killed session as live for a minute), plus a credential,
/// because a row whose credential was cleared can never heartbeat or resume
/// that attachment. Every path that clears a credential today (coordination
/// recovery) clears the attachment with it, so the two tests agree on every
/// row that can exist.
const LIVE: &str = "credential_hash IS NOT NULL AND attachment_id IS NOT NULL \
                    AND coalesce(lease_until,0)>$4::float8+15";

/// Whether another row holds this route so that this one may not take it:
/// a holder with a live attachment, or a holder of another principal live
/// or not, since a foreign principal must never strip another's route (the
/// conductor's rulings of 10 December 2026).
pub async fn taken(
    c: &impl GenericClient,
    row: &AgentRow,
    offered: &Offered,
    now: f64,
) -> Result<bool> {
    let Offered::Route { thread_id, env } = offered else {
        return Ok(false);
    };
    let sql = format!(
        "SELECT 1 FROM coordination_agents WHERE agent_id<>$1 AND host_kind='t3' \
         AND host_refused IS NULL AND host_env=$2 AND host_thread_id=$3 \
         AND (principal<>$5 OR ({LIVE})) LIMIT 1"
    );
    Ok(
        c.query_opt(&sql, &[&row.agent_id, env, thread_id, &now, &row.principal])
            .await?
            .is_some(),
    )
}

/// Take the route from every other row of the same principal that holds the
/// one `admission` gives and is not attached, so at most one row holds a
/// route and a stale row never answers `host_unattended` with ids for a
/// thread another row now owns (the conductor's rulings of 10 December
/// 2026). [`taken`] has already refused a pair another principal holds. The
/// row is marked [`SUPERSEDED`] and keeps its ids and generation, so it is
/// no longer admitted and the board can name the thread's current session
/// for its mail (#2478, `succession`). A row superseded earlier is not
/// matched again. A row that is not [`BOUND`] is not marked: its route
/// fields are cleared, as every displaced row's were before #2478, so its
/// mail stays on it and a later rebind links it to nobody. Returns the agent
/// ids it took the route from.
pub async fn displace(
    c: &impl GenericClient,
    row: &AgentRow,
    admission: &Admission,
    now: f64,
) -> Result<Vec<String>> {
    let (Some(thread_id), Some(env)) = (&admission.thread_id, &admission.env) else {
        return Ok(Vec::new());
    };
    let sql = format!(
        "UPDATE coordination_agents SET \
         host_kind=CASE WHEN {BOUND} THEN host_kind END,\
         host_thread_id=CASE WHEN {BOUND} THEN host_thread_id END,\
         host_env=CASE WHEN {BOUND} THEN host_env END,\
         host_refused=CASE WHEN {BOUND} THEN $6 END \
         WHERE agent_id<>$1 AND host_env=$2 AND host_thread_id=$3 AND principal=$5 \
         AND host_kind='t3' AND host_refused IS NULL \
         AND NOT ({LIVE}) RETURNING agent_id"
    );
    let rows = c
        .query(
            &sql,
            &[
                &row.agent_id,
                env,
                thread_id,
                &now,
                &row.principal,
                &SUPERSEDED,
            ],
        )
        .await?;
    let mut ids: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    ids.sort();
    Ok(ids)
}

/// [`decide`] for `row`, reading whether the route is taken.
pub async fn admit(
    c: &impl GenericClient,
    row: &AgentRow,
    offered: &Offered,
    now: f64,
) -> Result<Admission> {
    let taken = taken(c, row, offered, now).await?;
    Ok(decide(row, offered, taken))
}

/// Store an admission on the row.
pub async fn store(c: &impl GenericClient, agent_id: &str, admission: &Admission) -> Result<()> {
    c.execute(
        "UPDATE coordination_agents SET host_kind=$1,host_thread_id=$2,host_env=$3,\
         host_generation=$4,host_refused=$5 WHERE agent_id=$6",
        &[
            &admission.kind,
            &admission.thread_id,
            &admission.env,
            &admission.generation,
            &admission.refused,
            &agent_id,
        ],
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_holder_is_attached_in_the_t3_sense() {
        assert_eq!(super::super::t3::LIVE_MARGIN, 15.0);
        assert!(LIVE.ends_with(">$4::float8+15"));
    }

    #[test]
    fn route_ids_are_admitted_by_character_class_alone() {
        for id in [
            "6f1c2d4e-8a9b-4c3d-9e2f-1a2b3c4d5e6f",
            "mcp:6f1c2d4e-8a9b-4c3d-9e2f-1a2b3c4d5e6f",
            "mcp:launch:0123456789abcdef",
            "thread:delegated-task:parent%3Achild.1_x",
            &"a".repeat(256),
        ] {
            assert!(route_id(id), "{id}");
        }
        for id in [
            "",
            "has space",
            "quote\"d",
            "amp&ersand",
            "caret^",
            "slash/",
            "back\\slash",
            "new\nline",
            "ünïcode",
            &"a".repeat(257),
            "-",
            "-mcp:launch:0123",
            "--help",
        ] {
            assert!(!route_id(id), "{id:?}");
        }
        // Near-miss: `-` anywhere but first is admitted.
        for id in ["a-", "mcp:-x", "a--b"] {
            assert!(route_id(id), "{id}");
        }
    }

    #[test]
    fn host_is_parsed_only_in_its_two_recognised_shapes() {
        assert_eq!(parse(None).unwrap(), Offered::None);
        assert_eq!(parse(Some(&Value::Null)).unwrap(), Offered::None);
        assert_eq!(
            parse(Some(
                &json!({"kind": "t3", "thread_id": "mcp:abc", "env": "e-1"})
            ))
            .unwrap(),
            Offered::Route {
                thread_id: "mcp:abc".into(),
                env: "e-1".into()
            }
        );
        for reason in SHIM_REASONS {
            assert_eq!(
                parse(Some(&json!({"kind": "t3", "refused": reason}))).unwrap(),
                Offered::Refused(reason)
            );
        }
        for bad in [
            json!("t3"),
            json!([]),
            json!({}),
            json!({"kind": "T3", "thread_id": "a", "env": "b"}),
            json!({"kind": "codex", "thread_id": "a", "env": "b"}),
            json!({"thread_id": "a", "env": "b"}),
            json!({"kind": "t3", "thread_id": "a"}),
            json!({"kind": "t3", "env": "b"}),
            json!({"kind": "t3", "thread_id": "a b", "env": "b"}),
            json!({"kind": "t3", "thread_id": "a", "env": ""}),
            json!({"kind": "t3", "thread_id": 7, "env": "b"}),
            json!({"kind": "t3", "thread_id": "a", "env": "b", "refused": "no_marker"}),
            json!({"kind": "t3", "refused": "duplicate_route"}),
            json!({"kind": "t3", "refused": "not_resumable"}),
            json!({"kind": "t3", "refused": "subagent"}),
            json!({"kind": "t3", "refused": true}),
            json!({"kind": "t3", "thread_id": "a", "env": "b", "stand_down": true}),
        ] {
            let error = parse(Some(&bad)).unwrap_err().public();
            assert_eq!(error.code, "invalid_host", "{bad}");
        }
    }
}
