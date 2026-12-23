//! Stored-principal services and refresher from
//! `pseudolife_memory/principal_store.py`; see `spec-principals.md`.
//!
//! The snapshot itself (normalization, shadowing, collapse by name, the
//! 60 s staleness rule) lives in `auth::PrincipalStore`, which the bearer
//! gate reads; this module owns the SQL operations that feed it.

// Wired by main in W1-A.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::task::JoinHandle;
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::auth::{self, StoredPrincipal};
use crate::console_sessions::SessionSnapshot;
use crate::principal_activity::Recorder;
use crate::storage::{self, BANK_ID_META_KEY};

/// `_connect`'s `connect_timeout=5` (principal_store.py:221-223).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// `bank_fingerprint` (principal_store.py:76-81): the first 16 hex of the
/// SHA-256 of a non-empty string bank id, else `None`.
pub fn bank_fingerprint(bank_id: Option<&serde_json::Value>) -> Option<String> {
    match bank_id {
        Some(serde_json::Value::String(id)) if !id.is_empty() => {
            Some(hex::encode(Sha256::digest(id.as_bytes()))[..16].to_string())
        }
        _ => None,
    }
}

/// The refresher's connection options (principal_store.py `_KEEPALIVES`):
/// keepalive probes after 10 s idle, every 5 s, three tries, and a 30 s cap
/// on unacknowledged writes.
fn refresher_config(dsn: &str) -> Result<storage::Config, String> {
    let mut config = storage::parse_dsn(dsn)?;
    storage::detect_half_open(&mut config, storage::HALF_OPEN_RECONNECTS);
    Ok(config)
}

/// `load_rows` (principal_store.py:226-248): every row of `principals` and
/// the bank fingerprint, on an autocommit connection. A missing table reads
/// as empty (and a missing `meta` as no bank). Never runs DDL.
pub async fn load_rows(
    client: &Client,
) -> Result<(Vec<StoredPrincipal>, Option<String>), tokio_postgres::Error> {
    let rows = match client
        .query(
            &format!(
                "SELECT principal, token_hash, tier, board, revoked_at IS NOT NULL, {OWNED_SQL} \
                 FROM public.principals p"
            ),
            &[],
        )
        .await
    {
        Ok(rows) => rows,
        Err(e) if e.code() == Some(&SqlState::UNDEFINED_TABLE) => Vec::new(),
        Err(e) => return Err(e),
    };
    let found = match client
        .query_opt(
            "SELECT value FROM public.meta WHERE key = $1",
            &[&BANK_ID_META_KEY],
        )
        .await
    {
        Ok(row) => row.map(|r| r.get::<_, serde_json::Value>(0)),
        Err(e) if e.code() == Some(&SqlState::UNDEFINED_TABLE) => None,
        Err(e) => return Err(e),
    };
    let rows = rows
        .iter()
        .map(|r| StoredPrincipal {
            principal: r.get(0),
            token_hash: r.get(1),
            tier: r.get(2),
            board: r.get(3),
            revoked: r.get(4),
            owned: r.get(5),
        })
        .collect();
    Ok((rows, bank_fingerprint(found.as_ref())))
}

/// `revoke`: retain the original revocation time, and clear every code.
pub async fn revoke(client: &mut Client, name: &str) -> Result<bool, tokio_postgres::Error> {
    let tx = client.transaction().await?;
    let row = tx
        .query_opt(
            "UPDATE public.principals SET revoked_at = COALESCE(revoked_at, \
         EXTRACT(EPOCH FROM clock_timestamp())::double precision), \
         code_hash = NULL, code_expires_at = NULL, paired_code_hash = NULL \
         WHERE principal = $1 RETURNING principal",
            &[&name],
        )
        .await?;
    if row.is_some() {
        // v59: its Console sessions end with it (spec 2026-11-02, section
        // 3), so re-inviting the name never brings them back.
        crate::console_sessions::revoke_principal_sessions(&tx, name, None, None).await?;
    }
    tx.commit().await?;
    Ok(row.is_some())
}

/// `principal_store.OWNED_SQL` (v59): `owned` read from the whole row, so
/// one statement also serves a bank before v59 (every row the owner's).
const OWNED_SQL: &str = "COALESCE((to_jsonb(p) ->> 'owned')::boolean, TRUE)";

/// `principal_store.LIST_SQL` (v58, v59): the stored rows with their last
/// success, then the names seen with no stored row; the twelfth column says
/// which half a row is from, the thirteenth whether a stored row is the
/// owner's.
const LIST_SQL: &str = "SELECT p.principal, p.tier, p.board, p.token_hash IS NOT NULL, \
     p.code_hash IS NOT NULL, p.code_expires_at, p.created_at, p.paired_at, p.revoked_at, \
     EXTRACT(EPOCH FROM clock_timestamp())::double precision, a.last_seen_at, TRUE, \
     COALESCE((to_jsonb(p) ->> 'owned')::boolean, TRUE) \
     FROM public.principals p LEFT JOIN public.principal_activity a ON a.principal = p.principal \
     UNION ALL \
     SELECT a.principal, NULL, NULL, FALSE, FALSE, NULL, NULL, NULL, NULL, \
     EXTRACT(EPOCH FROM clock_timestamp())::double precision, a.last_seen_at, FALSE, NULL \
     FROM public.principal_activity a \
     WHERE NOT EXISTS (SELECT 1 FROM public.principals p WHERE p.principal = a.principal) \
     ORDER BY 1";
/// `LIST_SQL_V53`: a bank before v58, the stored rows alone.
const LIST_SQL_V53: &str = "SELECT principal, tier, board, token_hash IS NOT NULL, \
     code_hash IS NOT NULL, code_expires_at, created_at, paired_at, revoked_at, \
     EXTRACT(EPOCH FROM clock_timestamp())::double precision, NULL::double precision, TRUE, \
     COALESCE((to_jsonb(p) ->> 'owned')::boolean, TRUE) \
     FROM public.principals p ORDER BY principal";

/// `list_principals`/`describe_rows` (no environment names): public
/// metadata, never hashes or secrets, each row with `last_seen_at`.
pub async fn list_principals(
    client: &Client,
) -> Result<Vec<serde_json::Value>, tokio_postgres::Error> {
    let rows = match client.query(LIST_SQL, &[]).await {
        Ok(rows) => rows,
        Err(e) if e.code() == Some(&SqlState::UNDEFINED_TABLE) => {
            client.query(LIST_SQL_V53, &[]).await?
        }
        Err(e) => return Err(e),
    };
    let mut out: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            let name: String = r.get(0);
            let last_seen: Option<f64> = r.get(10);
            if !r.get::<_, bool>(11) {
                return serde_json::json!({"principal": name, "state": "environment",
                "paired": false, "tier": null, "board": null, "code_expires_at": null,
                "created_at": null, "paired_at": null, "revoked_at": null,
                "last_seen_at": last_seen, "owner": true});
            }
            let paired: bool = r.get(3);
            let pending: bool = r.get(4);
            let expires: Option<f64> = r.get(5);
            let revoked: Option<f64> = r.get(8);
            let now: f64 = r.get(9);
            let state = if revoked.is_some() {
                "revoked"
            } else if pending && expires.is_some_and(|t| t > now) {
                "pending"
            } else if pending {
                "expired"
            } else if paired {
                "paired"
            } else {
                "unpaired"
            };
            serde_json::json!({"principal": name, "state": state,
            "paired": paired, "tier": r.get::<_, Option<String>>(1), "board": r.get::<_, bool>(2),
            "code_expires_at": if pending { expires } else { None },
            "created_at": r.get::<_, f64>(6), "paired_at": r.get::<_, Option<f64>>(7),
            "revoked_at": revoked, "last_seen_at": last_seen,
            "owner": r.get::<_, Option<bool>>(12).unwrap_or(true)})
        })
        .collect();
    // Python's sorted(key=principal): code point order, stable.
    out.sort_by(|a, b| a["principal"].as_str().cmp(&b["principal"].as_str()));
    Ok(out)
}

/// Pairing's store transaction only. The caller validates and hashes input,
/// supplies the snapshot's exclusions, then adds a committed row immediately.
/// Invite creation and client pairing remain owned by the CLI slice.
pub async fn redeem(
    client: &mut Client,
    code_hash: &str,
    token_hash: &str,
    excluded: &[String],
) -> Result<Option<StoredPrincipal>, tokio_postgres::Error> {
    let tx = client.transaction().await?;
    tx.batch_execute("SET LOCAL statement_timeout = '5s'")
        .await?;
    let exclusions = if crate::mutants::active("principal-redeem-excluded") {
        &[][..]
    } else {
        excluded
    };
    let expiry = if crate::mutants::active("principal-redeem-expiry") {
        "TRUE"
    } else {
        "code_expires_at > EXTRACT(EPOCH FROM clock_timestamp())::double precision"
    };
    let query = format!(
        "UPDATE public.principals p SET token_hash = $1, \
         paired_at = EXTRACT(EPOCH FROM clock_timestamp())::double precision, \
         paired_code_hash = code_hash, code_hash = NULL, code_expires_at = NULL \
         WHERE code_hash = $2 AND {expiry} AND revoked_at IS NULL \
         AND NOT (principal = ANY($3)) RETURNING principal, tier, board, {OWNED_SQL}"
    );
    let mut row = match tx
        .query_opt(&query, &[&token_hash, &code_hash, &exclusions])
        .await
    {
        Ok(row) => row,
        Err(e) if e.code() == Some(&SqlState::UNIQUE_VIOLATION) => {
            tx.rollback().await?;
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    if row.is_none() && !crate::mutants::active("principal-redeem-retry") {
        row = tx
            .query_opt(
                &format!(
                    "SELECT principal, tier, board, {OWNED_SQL} FROM public.principals p \
                     WHERE paired_code_hash = $1 AND token_hash = $2 AND revoked_at IS NULL \
                     AND paired_at > EXTRACT(EPOCH FROM clock_timestamp())::double precision - 600"
                ),
                &[&code_hash, &token_hash],
            )
            .await?;
    }
    if let Some(r) = &row {
        // v59: a re-pair ends the Console sessions the principal's older
        // token issued, in this transaction (spec 2026-11-02, section 3).
        let principal: String = r.get(0);
        crate::console_sessions::revoke_principal_sessions(
            &tx,
            &principal,
            Some(crate::console_sessions::METHOD_LINK),
            Some(token_hash),
        )
        .await?;
    }
    tx.execute(
        "UPDATE public.principals SET paired_code_hash = NULL \
         WHERE paired_code_hash IS NOT NULL \
         AND paired_at <= EXTRACT(EPOCH FROM clock_timestamp())::double precision - 600",
        &[],
    )
    .await?;
    tx.commit().await?;
    Ok(row.map(|r| StoredPrincipal {
        principal: r.get(0),
        token_hash: Some(token_hash.to_string()),
        tier: r.get(1),
        board: r.get(2),
        revoked: false,
        owned: r.get(3),
    }))
}

/// `PrincipalRefresher` (principal_store.py:251-325): one connection of its
/// own, reused while it lives.
pub struct Refresher {
    read_only: bool,
    dsn: String,
    store: Arc<auth::PrincipalStore>,
    env_principals: Vec<String>,
    conn: Option<(Client, JoinHandle<()>)>,
    failing: bool,
    /// v58: the gate's activity record, written after each good refresh.
    activity: Option<Arc<Recorder>>,
    activity_failing: bool,
    /// v59: the Console sessions' view, reloaded on the same connection
    /// right after the principals (`None` on an open daemon).
    sessions: Option<Arc<SessionSnapshot>>,
    sessions_failing: bool,
    uses_flushed_at: Option<std::time::Instant>,
}

impl Refresher {
    pub fn new(dsn: String, store: Arc<auth::PrincipalStore>, env_principals: Vec<String>) -> Self {
        Refresher {
            read_only: false,
            dsn,
            store,
            env_principals,
            conn: None,
            failing: false,
            activity: None,
            activity_failing: false,
            sessions: None,
            sessions_failing: false,
            uses_flushed_at: None,
        }
    }

    pub fn with_sessions(mut self, sessions: Option<Arc<SessionSnapshot>>) -> Self {
        self.sessions = sessions;
        self
    }

    /// `_refresh_sessions`: reload the Console sessions on the refresher's
    /// connection. A failure leaves that view to age towards stale (its
    /// bearers then get 503, never 401) and is logged once.
    async fn refresh_sessions(&mut self) {
        let Some(sessions) = self.sessions.clone() else {
            return;
        };
        let Some((client, _)) = self.conn.as_ref() else {
            return;
        };
        let read = sessions.begin_refresh();
        match crate::console_sessions::load_sessions(client).await {
            Ok((rows, passkeys)) => {
                sessions.finish_refresh(read, rows, passkeys);
                if self.sessions_failing {
                    eprintln!("console sessions: refresh recovered");
                }
                self.sessions_failing = false;
            }
            Err(_e) => {
                if !self.sessions_failing {
                    eprintln!("console sessions: refresh failed (database error)");
                }
                self.sessions_failing = true;
            }
        }
    }

    /// `flush_session_uses`: write the Console sessions' last use, at most
    /// once a minute, on the live connection only; a failed write keeps
    /// them for the next. A read-only (shadow) refresher never writes.
    pub async fn flush_session_uses(&mut self) -> bool {
        if self.read_only {
            return false;
        }
        let Some(sessions) = self.sessions.clone() else {
            return false;
        };
        let Some((client, _)) = self.conn.as_mut().filter(|(c, _)| !c.is_closed()) else {
            return false;
        };
        if self
            .uses_flushed_at
            .is_some_and(|t| t.elapsed() < crate::console_sessions::USE_FLUSH)
        {
            return false;
        }
        let uses = sessions.take_uses();
        if uses.is_empty() {
            return false;
        }
        if let Err(_e) = crate::console_sessions::flush_uses(client, &uses).await {
            sessions.give_back_uses(uses);
            eprintln!("console sessions: last-use write failed (database error)");
            return false;
        }
        self.uses_flushed_at = Some(std::time::Instant::now());
        true
    }

    pub fn with_activity(mut self, activity: Option<Arc<Recorder>>) -> Self {
        self.activity = activity;
        self
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// `flush_activity`: write the recorder's batch when due, on the live
    /// connection only (none: the batch waits). A failed write keeps the
    /// batch and is logged once; a bank whose schema is not applied yet is
    /// not a failure.
    pub async fn flush_activity(&mut self) -> bool {
        if self.read_only {
            return false;
        }
        let Some(activity) = self.activity.clone() else {
            return false;
        };
        let Some((client, _)) = self.conn.as_mut().filter(|(c, _)| !c.is_closed()) else {
            return false;
        };
        match activity.flush(client).await {
            Ok(wrote) => {
                if wrote && self.activity_failing {
                    eprintln!("principal activity: write recovered");
                    self.activity_failing = false;
                }
                wrote
            }
            Err(e) if e.code() == Some(&SqlState::UNDEFINED_TABLE) => false,
            Err(_e) => {
                if !self.activity_failing {
                    eprintln!("principal activity: write failed; kept for the next try");
                }
                self.activity_failing = true;
                false
            }
        }
    }

    /// `_read`: (re)connect when there is no live connection, with
    /// `SET statement_timeout = '5s'`, then `load_rows`.
    async fn read(&mut self) -> Result<(Vec<StoredPrincipal>, Option<String>), String> {
        if self.conn.as_ref().is_none_or(|(c, _)| c.is_closed()) {
            self.drop_conn().await;
            let config = refresher_config(&self.dsn)?;
            let (client, task) = storage::connect(&config, CONNECT_TIMEOUT).await?;
            // Stored before the SET, so a failed SET drops it like any failure.
            self.conn = Some((client, task));
            let (client, _) = self.conn.as_ref().unwrap();
            client
                .batch_execute("SET statement_timeout = '5s'")
                .await
                .map_err(|e| storage::error_text(&e))?;
            if self.read_only {
                client
                    .batch_execute("SET default_transaction_read_only = on")
                    .await
                    .map_err(|e| storage::error_text(&e))?;
            }
        }
        let (client, _) = self.conn.as_ref().unwrap();
        load_rows(client).await.map_err(|e| storage::error_text(&e))
    }

    async fn drop_conn(&mut self) {
        if let Some((client, task)) = self.conn.take() {
            drop(client);
            let _ = task.await;
        }
    }

    /// `refresh_once`: one read; on success the snapshot is replaced and
    /// dated from the read's start (taken before any connect, as Python's
    /// `PrincipalSnapshot.refresh` does), on failure the old snapshot stays
    /// and the connection is dropped. Returns whether it succeeded.
    pub async fn refresh_once(&mut self) -> bool {
        let read = self.store.begin_refresh();
        match self.read().await {
            Ok((rows, bank)) => {
                self.store
                    .finish_refresh_with_env(read, rows, bank, &self.env_principals);
                if self.failing {
                    eprintln!("stored principals: refresh recovered");
                }
                self.failing = false;
                self.refresh_sessions().await;
                true
            }
            Err(_e) => {
                if !self.failing {
                    eprintln!(
                        "stored principals: refresh failed; bearers that match nothing \
                         in the environment get 503 once the view is {}s old",
                        auth::STALE_AFTER.as_secs()
                    );
                }
                self.failing = true;
                self.drop_conn().await;
                false
            }
        }
    }

    /// `_run`: refresh at once, then every 10 s after each refresh ends;
    /// after a good refresh, the activity write when it is due.
    pub async fn run(mut self) {
        loop {
            if self.refresh_once().await {
                self.flush_activity().await;
                self.flush_session_uses().await;
            }
            tokio::time::sleep(auth::REFRESH_EVERY).await;
        }
    }
}

/// Start the refresher (spec Q1; `daemon.py` `start_stored_principals`,
/// called only when a DSN is configured). `env_principals` are the
/// principals `PSEUDOLIFE_MCP_TOKENS` maps, which shadow stored rows of the
/// same name. The task runs until aborted.
pub fn spawn_refresher(
    dsn: String,
    store: Arc<auth::PrincipalStore>,
    env_principals: Vec<String>,
    activity: Option<Arc<Recorder>>,
    sessions: Option<Arc<SessionSnapshot>>,
    read_only: bool,
) -> JoinHandle<()> {
    tokio::spawn(
        Refresher::new(dsn, store, env_principals)
            .with_activity(activity)
            .with_sessions(sessions)
            .with_read_only(read_only)
            .run(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_matches_python() {
        // hashlib.sha256(b"bank-1").hexdigest()[:16]
        let want = &hex::encode(Sha256::digest(b"bank-1"))[..16];
        assert_eq!(
            bank_fingerprint(Some(&serde_json::json!("bank-1"))).as_deref(),
            Some(want)
        );
        assert_eq!(bank_fingerprint(Some(&serde_json::json!(""))), None);
        assert_eq!(bank_fingerprint(Some(&serde_json::json!(7))), None);
        assert_eq!(bank_fingerprint(None), None);
    }

    fn test_dsn() -> String {
        std::env::var("PL_W1A_TEST_DSN")
            .ok()
            .filter(|d| !d.is_empty())
            .expect("PL_W1A_TEST_DSN must name a disposable bank")
    }

    #[tokio::test]
    #[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
    async fn db_shadow_refresher_connections_are_read_only() {
        let dsn = test_dsn();
        let recorder = Arc::new(Recorder::new());
        let mut r = Refresher::new(dsn, Arc::new(auth::PrincipalStore::new()), vec![])
            .with_activity(Some(recorder.clone()))
            .with_read_only(true);
        for _ in 0..2 {
            assert!(r.refresh_once().await);
            let client = &r.conn.as_ref().unwrap().0;
            assert!(
                client
                    .query_one(
                        "SELECT current_setting('default_transaction_read_only')='on'",
                        &[]
                    )
                    .await
                    .unwrap()
                    .get::<_, bool>(0)
            );
            // Without the table the write below fails whatever the session is.
            let has_table: bool = client
                .query_one("SELECT to_regclass('public.meta') IS NOT NULL", &[])
                .await
                .unwrap()
                .get(0);
            assert!(has_table, "the bank has no meta table");
            assert!(
                client
                    .execute(
                        "INSERT INTO meta VALUES ('shadow_principal_forbidden','true')",
                        &[]
                    )
                    .await
                    .is_err()
            );
            recorder.seen("shadow-refresher");
            assert!(!r.flush_activity().await);
            assert!(recorder.take().is_some());
            r.drop_conn().await;
        }
    }

    #[tokio::test]
    #[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
    async fn db_refresh_reads_rows_and_keeps_view_on_failure() {
        let dsn = test_dsn();
        let (c, t) = storage::connect(&storage::parse_dsn(&dsn).unwrap(), Duration::from_secs(10))
            .await
            .unwrap();
        let has_table = c
            .query_opt("SELECT to_regclass('public.principals')::text", &[])
            .await
            .unwrap()
            .and_then(|r| r.get::<_, Option<String>>(0))
            .is_some();
        assert!(has_table, "the bank has no principals table");
        let hash = hex::encode(Sha256::digest(b"w1a-refresher-token"));
        c.execute(
            "INSERT INTO principals (principal, token_hash, tier, board, created_at) \
             VALUES ('w1a-refresher', $1, 'core', FALSE, 0) \
             ON CONFLICT (principal) DO UPDATE SET token_hash = EXCLUDED.token_hash",
            &[&hash],
        )
        .await
        .unwrap();
        let store = Arc::new(auth::PrincipalStore::new());
        let mut r = Refresher::new(dsn.clone(), store.clone(), vec![]);
        assert!(r.refresh_once().await);
        assert_eq!(store.tier_of("w1a-refresher").as_deref(), Some("core"));
        assert!(!store.admitted("w1a-refresher"));
        let env = auth::EnvTokens {
            map: vec![],
            single: Some("x".into()),
        };
        assert!(matches!(
            auth::resolve(Some("Bearer w1a-refresher-token"), &env, &store),
            auth::Resolved::Principal(p) if p == "w1a-refresher"
        ));
        // A failing read keeps the previous view.
        let mut bad = Refresher::new(
            "postgresql://nobody@127.0.0.1:1/pl_cf_w1a_none".into(),
            store.clone(),
            vec![],
        );
        assert!(!bad.refresh_once().await);
        assert!(store.has("w1a-refresher"));
        c.batch_execute("DELETE FROM principals WHERE principal = 'w1a-refresher'")
            .await
            .unwrap();
        assert!(r.refresh_once().await);
        assert!(!store.has("w1a-refresher"));
        drop(c);
        let _ = t.await;
    }

    /// v58: after a good refresh the refresher writes the recorder's batch
    /// on its own connection, and holds the next one for the minute.
    #[tokio::test]
    #[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
    async fn db_refresher_writes_activity_when_due() {
        let dsn = test_dsn();
        let (c, t) = storage::connect(&storage::parse_dsn(&dsn).unwrap(), Duration::from_secs(10))
            .await
            .unwrap();
        let has_table = c
            .query_opt("SELECT to_regclass('public.principal_activity')::text", &[])
            .await
            .unwrap()
            .and_then(|r| r.get::<_, Option<String>>(0))
            .is_some();
        assert!(has_table, "the bank has no principal_activity table (v58)");
        c.batch_execute("DELETE FROM principal_activity WHERE principal = 'w58-refresher'")
            .await
            .unwrap();
        let recorder = Arc::new(Recorder::new());
        let store = Arc::new(auth::PrincipalStore::new());
        let mut r =
            Refresher::new(dsn.clone(), store, vec![]).with_activity(Some(recorder.clone()));
        assert!(
            !r.flush_activity().await,
            "no connection yet: nothing written"
        );
        assert!(r.refresh_once().await);
        recorder.seen("w58-refresher");
        assert!(r.flush_activity().await);
        let seen: i64 = c
            .query_one(
                "SELECT count(*) FROM principal_activity WHERE principal = 'w58-refresher'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(seen, 1);
        recorder.seen("w58-refresher");
        assert!(!r.flush_activity().await, "within the minute: held");
        assert!(recorder.take().is_some(), "and still pending");
        c.batch_execute("DELETE FROM principal_activity WHERE principal = 'w58-refresher'")
            .await
            .unwrap();
        drop(c);
        let _ = t.await;
    }

    /// On a database with no schema at all (PL_W1A_EMPTY_DSN), a missing
    /// table reads as no rows and no bank, and the view becomes available.
    #[tokio::test]
    #[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
    async fn db_missing_tables_read_as_empty() {
        let dsn = std::env::var("PL_W1A_EMPTY_DSN")
            .ok()
            .filter(|d| !d.is_empty())
            .expect("PL_W1A_EMPTY_DSN must name a disposable database without tables");
        let store = Arc::new(auth::PrincipalStore::new());
        let mut r = Refresher::new(dsn, store.clone(), vec![]);
        assert!(r.refresh_once().await);
        assert!(store.is_empty());
        assert_eq!(store.bank(), None);
        let env = auth::EnvTokens {
            map: vec![],
            single: Some("x".into()),
        };
        assert!(matches!(
            auth::resolve(Some("Bearer unknown"), &env, &store),
            auth::Resolved::None
        ));
    }
}
