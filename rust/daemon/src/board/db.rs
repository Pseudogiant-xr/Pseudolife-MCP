//! The board's own Postgres session and its row shapes.
//!
//! `CoordinationConnection` (`storage/coordination.py:48-117`): a dedicated
//! connection, never the writer's, with `lock_timeout` 5 s, a
//! `statement_timeout` backstop, client TCP keepalives and the public search
//! path; healed on next use after a restart, never mid-transaction (a
//! transaction holds the client, so a broken one fails with it).

use super::canon::float_value;
use super::error::{BoardError, Result};
use serde_json::{Map, Value, json};
use tokio_postgres::{Client, Row};

/// PostgreSQL JSON with ordinary object keys, including serde's reserved key.
/// The driver's Value decoder uses serde's arbitrary-precision transport;
/// reuse the HTTP parser so user keys cannot be mistaken for that transport.
#[derive(Debug)]
pub struct JsonValue(pub Value);

impl<'a> tokio_postgres::types::FromSql<'a> for JsonValue {
    fn from_sql(
        ty: &tokio_postgres::types::Type,
        raw: &'a [u8],
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let text = if *ty == tokio_postgres::types::Type::JSONB {
            match raw.split_first() {
                Some((&1, text)) => text,
                _ => return Err("unsupported PostgreSQL JSONB version".into()),
            }
        } else {
            raw
        };
        Ok(Self(crate::http::parse_body_json(std::str::from_utf8(
            text,
        )?)?))
    }

    fn accepts(ty: &tokio_postgres::types::Type) -> bool {
        *ty == tokio_postgres::types::Type::JSON || *ty == tokio_postgres::types::Type::JSONB
    }
}

/// Finish a transaction on the dedicated board client, independently of the
/// writer's global recovery marker. The driver rolls back on drop (including
/// cancellation), so the next operation cannot commit an abandoned body.
/// PostgreSQL silently turns COMMIT of an aborted block into ROLLBACK; probe
/// first so a swallowed statement failure cannot be reported as success.
pub async fn commit(tx: tokio_postgres::Transaction<'_>) -> Result<()> {
    tx.batch_execute("SELECT 1").await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
#[path = "db_tests.rs"]
mod tests;

pub struct Conn {
    dsn: String,
    read_only: bool,
    client: Option<Client>,
}

/// The board session's settings. Every board call queues behind this one
/// session, so a statement the server never finishes would stall the whole
/// board: `statement_timeout` bounds it at 60 s unless the database or role
/// already sets a tighter bound, which is kept. 60 s is well above the 5 s
/// `lock_timeout` (a lock wait counts toward both) and the board's longest
/// legitimate statement, the inline prune's audit `DELETE` after a
/// retention cut. Measured 27 November 2026 on the bench PostgreSQL of a
/// Linux dev box: that `DELETE` removed 1,000,000 events (all indexes in
/// place) in 1.24 s, against about 78,000 events on the live board in
/// November 2026. The per-transaction `SET LOCAL statement_timeout = '5s'`
/// reads keep their own tighter bound.
const SESSION_SETUP: &str = "SET lock_timeout = '5s'; SET search_path TO public; \
     SELECT set_config('statement_timeout', '60s', false) FROM pg_settings \
     WHERE name = 'statement_timeout' AND (setting::bigint = 0 OR setting::bigint > 60000)";

/// The board session's connection options: the DSN's own (keepalive values
/// replaced) plus [`crate::storage::HALF_OPEN_RECONNECTS`], so on Linux a
/// half-open TCP connection fails in about 30 s instead of hanging every
/// board call behind the board lock; the next call reconnects.
fn session_config(dsn: &str) -> std::result::Result<crate::storage::Config, String> {
    let mut config = crate::storage::parse_dsn(dsn)?;
    crate::storage::detect_half_open(&mut config, crate::storage::HALF_OPEN_RECONNECTS);
    Ok(config)
}

impl Conn {
    pub fn new(dsn: String) -> Conn {
        Conn {
            dsn,
            client: None,
            read_only: false,
        }
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    async fn connect(&self) -> Result<Client> {
        let config = session_config(&self.dsn).map_err(BoardError::Internal)?;
        // Bound authentication/startup as well as the TCP connection. The
        // shared connector creates a fresh session; no board write is retried.
        let (client, _connection) =
            crate::storage::connect(&config, std::time::Duration::from_secs(10))
                .await
                .map_err(BoardError::Internal)?;
        client.batch_execute(SESSION_SETUP).await?;
        if self.read_only {
            client
                .batch_execute("SET default_transaction_read_only = on")
                .await?;
        }
        Ok(client)
    }

    /// The live client, reconnecting when the previous one closed.
    pub async fn client(&mut self) -> Result<&mut Client> {
        if self.client.as_ref().is_none_or(Client::is_closed) {
            self.client = Some(self.connect().await?);
        }
        Ok(self.client.as_mut().expect("connected above"))
    }
}

pub fn opt_str(v: Option<&str>) -> Value {
    v.map_or(Value::Null, |s| Value::String(s.to_string()))
}

pub fn opt_f64(v: Option<f64>) -> Value {
    v.map_or(Value::Null, float_value)
}

/// One `coordination_agents` row (`SELECT *`).
#[derive(Debug, Clone)]
pub struct AgentRow {
    pub agent_id: String,
    pub principal: String,
    pub credential_hash: Option<String>,
    pub label: String,
    pub project: String,
    pub task: String,
    pub status: String,
    pub episode: String,
    pub capabilities: Value,
    pub wake_enabled: bool,
    pub created_at: f64,
    pub last_activity: f64,
    pub lifecycle: String,
    pub next_sequence: i64,
    pub attachment_id: Option<String>,
    pub generation: i64,
    pub lease_until: Option<f64>,
    pub status_expires_at: Option<f64>,
    pub children: Value,
    pub park_reason: Option<String>,
    pub park_needs: String,
    pub park_clear_by: String,
    pub park_resume: String,
    pub park_expires: Option<f64>,
    pub park_set_at: Option<f64>,
    pub parent_agent_id: Option<String>,
    pub parent_thread: Option<String>,
    pub name: String,
    pub name_source: String,
    pub name_set_at: Option<f64>,
    pub harness_name: String,
    /// v60: the host route (`t3` or none), its ids, its generation and why
    /// it was refused, if it was (spec 2026-12-09 board wake, §4.2).
    pub host_kind: Option<String>,
    pub host_thread_id: Option<String>,
    pub host_env: Option<String>,
    pub host_generation: i64,
    pub host_refused: Option<String>,
    /// v61: the T3 ring path's agreement and turn counters (§4.1, §4.5).
    pub t3: T3Agent,
}

/// v61 columns of `coordination_agents` (spec 2026-12-09 board wake,
/// phase 2a). See `schema.sql` for what each one means.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct T3Agent {
    pub ring_mode_t3: bool,
    pub executor_env: Option<String>,
    pub executor_suspended: bool,
    pub stand_down: bool,
    pub reported: bool,
    pub failed_attachment: Option<String>,
    pub attachment: Option<String>,
    pub attach_gen: Option<i64>,
    pub opened_at: Option<f64>,
    pub turn: Option<i64>,
    pub end_turn: Option<i64>,
    pub end_gen: Option<i64>,
    pub end_at: Option<f64>,
}

impl T3Agent {
    pub fn from_row(r: &Row) -> T3Agent {
        T3Agent {
            ring_mode_t3: r.get::<_, String>("ring_mode") == "t3",
            executor_env: r.get("executor_env"),
            executor_suspended: r.get("executor_suspended"),
            stand_down: r.get("t3_stand_down"),
            reported: r.get("t3_reported"),
            failed_attachment: r.get("t3_failed_attachment"),
            attachment: r.get("t3_attachment"),
            attach_gen: r.get("t3_attach_gen"),
            opened_at: r.get("t3_opened_at"),
            turn: r.get("t3_turn"),
            end_turn: r.get("t3_end_turn"),
            end_gen: r.get("t3_end_gen"),
            end_at: r.get("t3_end_at"),
        }
    }
}

impl AgentRow {
    pub fn from_row(r: &Row) -> AgentRow {
        AgentRow {
            agent_id: r.get("agent_id"),
            principal: r.get("principal"),
            credential_hash: r.get("credential_hash"),
            label: r.get("label"),
            project: r.get("project"),
            task: r.get("task"),
            status: r.get("status"),
            episode: r.get("episode"),
            capabilities: r.get::<_, JsonValue>("capabilities").0,
            wake_enabled: r.get("wake_enabled"),
            created_at: r.get("created_at"),
            last_activity: r.get("last_activity"),
            lifecycle: r.get("lifecycle"),
            next_sequence: r.get("next_sequence"),
            attachment_id: r.get("attachment_id"),
            generation: r.get("generation"),
            lease_until: r.get("lease_until"),
            status_expires_at: r.get("status_expires_at"),
            children: r.get::<_, JsonValue>("children").0,
            park_reason: r.get("park_reason"),
            park_needs: r.get("park_needs"),
            park_clear_by: r.get("park_clear_by"),
            park_resume: r.get("park_resume"),
            park_expires: r.get("park_expires"),
            park_set_at: r.get("park_set_at"),
            parent_agent_id: r.get("parent_agent_id"),
            parent_thread: r.get("parent_thread"),
            name: r.get("name"),
            name_source: r.get("name_source"),
            name_set_at: r.get("name_set_at"),
            harness_name: r.get("harness_name"),
            host_kind: r.get("host_kind"),
            host_thread_id: r.get("host_thread_id"),
            host_env: r.get("host_env"),
            host_generation: r.get("host_generation"),
            host_refused: r.get("host_refused"),
            t3: T3Agent::from_row(r),
        }
    }

    pub fn capability(&self, key: &str) -> Option<&Value> {
        self.capabilities.as_object().and_then(|m| m.get(key))
    }

    pub fn has_capability(&self, key: &str) -> bool {
        self.capabilities
            .as_object()
            .is_some_and(|m| m.contains_key(key))
    }

    /// An admitted T3 route: `host_kind = t3` with no refusal (§4.2). Only
    /// such a row gets T3 receipts. The ids are checked too, so a row that
    /// somehow has neither a refusal nor ids never answers with an empty
    /// route.
    pub fn t3_admitted(&self) -> bool {
        self.host_kind.as_deref() == Some("t3")
            && self.host_refused.is_none()
            && self.host_thread_id.is_some()
            && self.host_env.is_some()
    }

    pub fn children_list(&self) -> Vec<Value> {
        self.children.as_array().cloned().unwrap_or_default()
    }

    /// `row[key]` as Python reads it (the update event's `before`).
    pub fn column(&self, key: &str) -> Value {
        match key {
            "label" => json!(self.label),
            "project" => json!(self.project),
            "task" => json!(self.task),
            "status" => json!(self.status),
            "episode" => json!(self.episode),
            "capabilities" => self.capabilities.clone(),
            "wake_enabled" => json!(self.wake_enabled),
            "children" => self.children.clone(),
            "park_reason" => opt_str(self.park_reason.as_deref()),
            "park_needs" => json!(self.park_needs),
            "park_clear_by" => json!(self.park_clear_by),
            "park_resume" => json!(self.park_resume),
            "park_expires" => opt_f64(self.park_expires),
            "park_set_at" => opt_f64(self.park_set_at),
            "status_expires_at" => opt_f64(self.status_expires_at),
            "name" => json!(self.name),
            "name_source" => json!(self.name_source),
            "name_set_at" => opt_f64(self.name_set_at),
            "parent_agent_id" => opt_str(self.parent_agent_id.as_deref()),
            "parent_thread" => opt_str(self.parent_thread.as_deref()),
            _ => Value::Null,
        }
    }
}

/// One `coordination_messages` row (`SELECT *`).
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct MessageRow {
    pub message_id: String,
    pub sender_agent_id: String,
    pub recipient_agent_id: String,
    pub sender_principal: String,
    pub project: String,
    pub task: String,
    pub text: Option<String>,
    pub reply_to: Option<String>,
    pub request_id: String,
    pub fingerprint: String,
    pub recipient_sequence: i64,
    pub hlc: String,
    pub created_at: f64,
    pub expires_at: f64,
    pub attempt_at: Option<f64>,
    pub attempt_generation: Option<i64>,
    pub attempts: i32,
    pub acknowledged_at: Option<f64>,
    pub first_read_at: Option<f64>,
    pub wake: Option<Value>,
    pub origin: String,
    pub maintainer_proof: Option<Value>,
    pub repudiated_at: Option<f64>,
}

impl MessageRow {
    pub fn from_row(r: &Row) -> MessageRow {
        MessageRow {
            message_id: r.get("message_id"),
            sender_agent_id: r.get("sender_agent_id"),
            recipient_agent_id: r.get("recipient_agent_id"),
            sender_principal: r.get("sender_principal"),
            project: r.get("project"),
            task: r.get("task"),
            text: r.get("text"),
            reply_to: r.get("reply_to"),
            request_id: r.get("request_id"),
            fingerprint: r.get("fingerprint"),
            recipient_sequence: r.get("recipient_sequence"),
            hlc: r.get("hlc"),
            created_at: r.get("created_at"),
            expires_at: r.get("expires_at"),
            attempt_at: r.get("attempt_at"),
            attempt_generation: r.get("attempt_generation"),
            attempts: r.get("attempts"),
            acknowledged_at: r.get("acknowledged_at"),
            first_read_at: r.get("first_read_at"),
            wake: r.get::<_, Option<JsonValue>>("wake").map(|v| v.0),
            origin: r.get("origin"),
            maintainer_proof: r
                .get::<_, Option<JsonValue>>("maintainer_proof")
                .map(|v| v.0),
            repudiated_at: r.get("repudiated_at"),
        }
    }
}

/// One `coordination_leases` row, with the holder's label and name when
/// the query joins them.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct LeaseRow {
    pub name: String,
    pub holder_agent_id: Option<String>,
    pub holder_principal: String,
    pub purpose: String,
    pub fence: i64,
    pub acquired_at: Option<f64>,
    pub expires_at: Option<f64>,
    pub expect: Option<i32>,
    pub expected_end: Option<f64>,
    pub freed_at: Option<f64>,
    pub label: Option<String>,
    pub holder_name: Option<String>,
}

impl LeaseRow {
    pub fn from_row(r: &Row) -> LeaseRow {
        let joined = r.columns().iter().any(|c| c.name() == "holder_name");
        LeaseRow {
            name: r.get("name"),
            holder_agent_id: r.get("holder_agent_id"),
            holder_principal: r.get("holder_principal"),
            purpose: r.get("purpose"),
            fence: r.get("fence"),
            acquired_at: r.get("acquired_at"),
            expires_at: r.get("expires_at"),
            expect: r.get("expect"),
            expected_end: r.get("expected_end"),
            freed_at: r.get("freed_at"),
            label: if joined { r.get("label") } else { None },
            holder_name: if joined { r.get("holder_name") } else { None },
        }
    }
}

/// A JSON object from key/value pairs, in the given order.
pub fn obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}
