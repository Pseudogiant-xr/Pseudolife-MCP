//! The read: one read-only repeatable-read snapshot, aggregate SELECTs only.
//!
//! Nothing here selects `query_text`, an entry's text, a session, an episode or
//! an id into the process: every statement ends in counts, and the one string
//! the log is compared with (the daemon's warm-up query) is compared inside
//! PostgreSQL. Each statement is one row (or a handful), so memory and output
//! stay small however large the log is; time is bounded by the statement,
//! lock and idle timeouts set below.
use crate::pg;
use tokio_postgres::{GenericClient, IsolationLevel, Row, error::SqlState, types::ToSql};

/// What each query could not do, in words the operator can act on. Nothing in
/// them quotes the database's own text, which can carry the connection string.
pub(super) type Refusal = &'static str;

const DECODE: Refusal = "a retrieval-log table has columns of an unexpected type; it does not match this version's schema, so update the client or the daemon and rerun";
const NOT_A_BANK: Refusal = "this database has no entries table, so it is not a Pseudolife bank; check that PSEUDOLIFE_MCP_DATABASE_URL names the bank's own database, not the server's default one";
const SNAPSHOT: Refusal = "cannot start a read-only snapshot; restore database connectivity and transaction permissions for PSEUDOLIFE_MCP_DATABASE_URL";

pub(super) fn read_failure(error: &tokio_postgres::Error) -> Refusal {
    match error.code() {
        Some(&SqlState::QUERY_CANCELED) => {
            "a telemetry query was cancelled (it ran past its 60 second limit, or an administrator cancelled it); nothing was written; narrow the window with --since and --until and rerun, or just rerun if it was cancelled on purpose"
        }
        Some(&SqlState::LOCK_NOT_AVAILABLE) => {
            "a retrieval-log table is locked by another session (a migration or maintenance job holds it); rerun the report when that finishes"
        }
        Some(&SqlState::INSUFFICIENT_PRIVILEGE) => {
            "the database login cannot read a retrieval-log table; use a login with SELECT on retrieval_events, retrieval_uses, entries, outcome_signals and lesson_search_events"
        }
        Some(&SqlState::UNDEFINED_TABLE | &SqlState::UNDEFINED_COLUMN) => {
            "the retrieval-log schema changed while it was read; rerun the report"
        }
        Some(
            &SqlState::ADMIN_SHUTDOWN | &SqlState::CRASH_SHUTDOWN | &SqlState::CANNOT_CONNECT_NOW,
        ) => {
            "the database connection was dropped while reading (the session was terminated or the server restarted); nothing was written; rerun the report"
        }
        _ if error.is_closed() => {
            "the database connection was dropped while reading; nothing was written; rerun the report"
        }
        _ => {
            "a telemetry query failed; the database error is withheld because it can carry the connection string; rerun the report, and report the failure if it repeats"
        }
    }
}

pub(super) fn connection_failure(error: &pg::Error) -> Refusal {
    match error {
        pg::Error::UnsupportedOption(name) if name == "sslmode" => {
            "PSEUDOLIFE_MCP_DATABASE_URL sslmode is unsupported; choose disable, prefer, require, verify-ca or verify-full"
        }
        pg::Error::UnsupportedOption(_) => {
            "PSEUDOLIFE_MCP_DATABASE_URL contains an unsupported option name; remove that option (supported names: host, port, user, password, dbname, sslmode, sslrootcert, application_name, connect_timeout)"
        }
        pg::Error::InvalidOption(_) => {
            "PSEUDOLIFE_MCP_DATABASE_URL has an invalid option value; correct that option"
        }
        pg::Error::InvalidDsn => {
            "PSEUDOLIFE_MCP_DATABASE_URL is not a supported PostgreSQL URL or keyword connection string; correct that setting"
        }
        pg::Error::AmbientControl(_) => {
            "a PostgreSQL ambient setting (PGSSL*/PGTLS* or an implicit TLS file) is unsupported for this command; remove it and configure PSEUDOLIFE_MCP_DATABASE_URL explicitly"
        }
        pg::Error::RootCertificate => {
            "PSEUDOLIFE_MCP_DATABASE_URL sslrootcert cannot be read as a trusted certificate; set sslrootcert to a readable PEM certificate"
        }
        pg::Error::HostnameRules => {
            "PSEUDOLIFE_MCP_DATABASE_URL host does not match the TLS certificate's subject alternative names; use the host named by the server certificate"
        }
        pg::Error::SessionSetup => {
            "PostgreSQL session setup failed; restore the session permissions for the login in PSEUDOLIFE_MCP_DATABASE_URL"
        }
        pg::Error::Connection | pg::Error::Shutdown => {
            "PostgreSQL connection failed; restore connectivity and authentication for PSEUDOLIFE_MCP_DATABASE_URL"
        }
    }
}

/// Which tables and columns this bank has. A table from a later schema that is
/// missing is reported as missing, never as zero rows.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Schema {
    pub events: bool,
    pub uses: bool,
    pub lessons: bool,
    pub outcomes: bool,
    pub entries: bool,
    pub served_facts: bool,
    pub params: bool,
    pub used_ids: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Bounds {
    pub earliest: Option<f64>,
    pub latest: Option<f64>,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Events {
    pub events: i64,
    pub serving: i64,
    pub empty: i64,
    pub malformed: i64,
    pub no_session: i64,
    pub distinct_sessions: i64,
    pub warmup: i64,
    pub origin_search: i64,
    pub origin_other: i64,
    pub facts_events: i64,
    pub facts_rows: i64,
    pub mcp_observed: i64,
    pub mcp_empty: i64,
    pub mcp_rows: i64,
    pub first: Option<f64>,
    pub last: Option<f64>,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Credits {
    pub denominator_events: i64,
    pub credit_rows: i64,
    pub pairs: i64,
    pub pairs_outcome: i64,
    pub pairs_get: i64,
    pub pairs_reinforce: i64,
    pub pairs_other: i64,
    pub pairs_outcome_and_dereference: i64,
    pub events_any: i64,
    pub events_outcome: i64,
    pub events_get: i64,
    pub events_reinforce: i64,
    pub events_other: i64,
    pub entries_credited: i64,
    pub entries_credited_outcome: i64,
    pub entries_credited_outcome_repeat: i64,
    pub pairs_without_served_row: i64,
    pub entries_served: i64,
    pub served_rows: i64,
    pub served_rows_without_entry_id: i64,
}

/// One rank bucket. A row is one served (event, entry) position; `rows_labelled`
/// is the part of it that sits in an event some `memory_outcome` labelled, the
/// only place "not credited" can mean "not used".
#[derive(Debug, Default, PartialEq)]
pub(super) struct Rank {
    pub bucket: &'static str,
    pub rows: i64,
    pub rows_labelled: i64,
    pub outcome_credited: i64,
    pub deref_get: i64,
    pub deref_reinforce: i64,
    pub from_position: i64,
    pub gap: i64,
}

pub(super) const BUCKETS: [&str; 6] = ["0", "1", "2", "3", "4-7", "8+"];

#[derive(Debug, Default, PartialEq)]
pub(super) struct UsedIds {
    pub signals: i64,
    pub without_record: i64,
    pub unchecked: i64,
    pub with_record: i64,
    pub unrecognised: i64,
    pub ids_credited: i64,
    pub ids_unmatched: i64,
    pub ids_served_elsewhere: i64,
    pub ids_unchecked: i64,
    pub with_unmatched: i64,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Lessons {
    pub searches: i64,
    pub without_session: i64,
    pub distinct_sessions: i64,
    pub served_nothing: i64,
    pub served_malformed: i64,
    pub lessons_served: i64,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Stale {
    pub served_rows: i64,
    pub observed_rows: i64,
    pub observed_stale: i64,
    pub observed_events_with_stale: i64,
    pub proxy_rows: i64,
    pub proxy_stale: i64,
    pub unresolved: i64,
}

/// Everything the report is made of. A `None` section was not readable here and
/// the schema says why.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Counts {
    pub schema: Schema,
    pub log_events: Option<Bounds>,
    pub log_lessons: Option<Bounds>,
    pub log_outcomes: Option<Bounds>,
    pub events: Option<Events>,
    pub credits: Option<Credits>,
    pub ranks: Option<Vec<Rank>>,
    pub used_ids: Option<UsedIds>,
    pub lessons: Option<Lessons>,
    pub stale: Option<Stale>,
}

const EV: &str = "ev AS (SELECT id, created_at, origin, session_id, \
    (query_text = 'warmup probe') AS warmup, \
    CASE WHEN jsonb_typeof(served) = 'array' THEN served ELSE '[]'::jsonb END AS arr, \
    jsonb_typeof(served) IS DISTINCT FROM 'array' AS served_bad, \
    @FACTS@ AS facts \
    FROM retrieval_events WHERE created_at >= $1 AND created_at < $2)";

// One element of a served list per row. `pos` is the array position, kept so a
// logged rank that disagrees with it (an id-less row was dropped before the
// rank was written) is counted rather than trusted or guessed.
const ROWS: &str = "rws AS (SELECT ev.id AS event_id, ev.created_at, \
    CASE WHEN (x.elem ->> 'entry_id') ~ '^[0-9]{1,18}$' THEN (x.elem ->> 'entry_id')::bigint END AS entry_id, \
    CASE WHEN (x.elem ->> 'rank') ~ '^[0-9]{1,6}$' THEN (x.elem ->> 'rank')::int END AS logged_rank, \
    (x.ord - 1)::int AS pos, \
    CASE WHEN jsonb_typeof(x.elem -> 'components' -> 'supersession_mult') = 'number' \
         THEN (x.elem -> 'components' ->> 'supersession_mult')::float8 END AS mult \
    FROM ev CROSS JOIN LATERAL jsonb_array_elements(ev.arr) WITH ORDINALITY AS x(elem, ord))";

// Credits per (event, entry): which sources credited the pair, and how many rows.
const CREDITS: &str = "g AS (SELECT u.event_id, u.entry_id, \
    bool_or(u.used_via = 'outcome') AS o, bool_or(u.used_via = 'get') AS d, \
    bool_or(u.used_via = 'reinforce') AS rf, \
    bool_or(u.used_via NOT IN ('outcome', 'get', 'reinforce')) AS x, count(*) AS n \
    FROM retrieval_uses u JOIN ev ON ev.id = u.event_id GROUP BY u.event_id, u.entry_id)";

fn with(facts: bool, parts: &[&str], tail: &str) -> String {
    let ctes: Vec<String> = parts
        .iter()
        .map(|part| {
            part.replace(
                "@FACTS@",
                if facts { "served_facts" } else { "NULL::jsonb" },
            )
        })
        .collect();
    format!("WITH {} {tail}", ctes.join(", "))
}

fn count(row: &Row, index: usize) -> Result<i64, Refusal> {
    row.try_get(index).map_err(|_| DECODE)
}

fn stamp(row: &Row, index: usize) -> Result<Option<f64>, Refusal> {
    row.try_get(index).map_err(|_| DECODE)
}

fn array_len(path: &str) -> String {
    format!("CASE WHEN jsonb_typeof({path}) = 'array' THEN jsonb_array_length({path}) ELSE 0 END")
}

async fn one(
    tx: &impl GenericClient,
    sql: &str,
    params: &[&(dyn ToSql + Sync)],
) -> Result<Row, Refusal> {
    tx.query_one(sql, params)
        .await
        .map_err(|e| read_failure(&e))
}

async fn schema(tx: &impl GenericClient) -> Result<Schema, Refusal> {
    let row = one(
        tx,
        "SELECT to_regclass('retrieval_events') IS NOT NULL, \
                to_regclass('retrieval_uses') IS NOT NULL, \
                to_regclass('lesson_search_events') IS NOT NULL, \
                to_regclass('outcome_signals') IS NOT NULL, \
                to_regclass('entries') IS NOT NULL, \
                EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid = to_regclass('retrieval_events') \
                        AND attname = 'served_facts' AND attnum > 0 AND NOT attisdropped), \
                EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid = to_regclass('outcome_signals') \
                        AND attname = 'used_ids' AND attnum > 0 AND NOT attisdropped), \
                EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid = to_regclass('retrieval_events') \
                        AND attname = 'params' AND attnum > 0 AND NOT attisdropped)",
        &[],
    )
    .await?;
    let flag = |index: usize| row.try_get::<_, bool>(index).map_err(|_| DECODE);
    Ok(Schema {
        events: flag(0)?,
        uses: flag(1)?,
        lessons: flag(2)?,
        outcomes: flag(3)?,
        entries: flag(4)?,
        served_facts: flag(5)?,
        used_ids: flag(6)?,
        params: flag(7)?,
    })
}

async fn bounds(tx: &impl GenericClient, table: &str) -> Result<Bounds, Refusal> {
    let row = one(
        tx,
        &format!("SELECT min(created_at), max(created_at) FROM {table}"),
        &[],
    )
    .await?;
    Ok(Bounds {
        earliest: stamp(&row, 0)?,
        latest: stamp(&row, 1)?,
    })
}

async fn events(
    tx: &impl GenericClient,
    schema: Schema,
    w: &[&(dyn ToSql + Sync)],
) -> Result<Events, Refusal> {
    // Never turn an absent or unrecognised observation into an empty array.
    // Keep params out of the rank, stale and credit queries.
    let projection = if schema.params {
        "params -> 'mcp_serve'"
    } else {
        "NULL::jsonb"
    };
    let events = EV.replace("@FACTS@", &format!("{projection} AS observation, @FACTS@"));
    let sql = with(
        schema.served_facts,
        &[
            &events,
            "observed AS (SELECT ev.*, CASE WHEN observation -> 'version' = '1'::jsonb \
           AND jsonb_typeof(observation -> 'top_k') = 'number' \
           AND jsonb_typeof(observation -> 'elapsed_ms') = 'number' \
           AND jsonb_typeof(observation -> 'entries') = 'array' \
           THEN jsonb_array_length(observation -> 'entries') END AS displayed FROM ev)",
        ],
        &format!(
            "SELECT count(*), \
                count(*) FILTER (WHERE NOT served_bad AND jsonb_array_length(arr) > 0), \
                count(*) FILTER (WHERE NOT served_bad AND jsonb_array_length(arr) = 0), \
                count(*) FILTER (WHERE served_bad), \
                count(*) FILTER (WHERE session_id IS NULL OR session_id = ''), \
                count(DISTINCT session_id) FILTER (WHERE session_id <> ''), \
                count(*) FILTER (WHERE warmup), \
                count(*) FILTER (WHERE origin = 'search'), \
                count(*) FILTER (WHERE origin IS DISTINCT FROM 'search'), \
                count(*) FILTER (WHERE jsonb_typeof(facts) = 'array'), \
                COALESCE(sum({}), 0)::bigint, \
                min(created_at), max(created_at), count(displayed), \
                count(*) FILTER (WHERE displayed = 0), coalesce(sum(displayed), 0)::bigint \
             FROM observed",
            array_len("facts")
        ),
    );
    let row = one(tx, &sql, w).await?;
    Ok(Events {
        events: count(&row, 0)?,
        serving: count(&row, 1)?,
        empty: count(&row, 2)?,
        malformed: count(&row, 3)?,
        no_session: count(&row, 4)?,
        distinct_sessions: count(&row, 5)?,
        warmup: count(&row, 6)?,
        origin_search: count(&row, 7)?,
        origin_other: count(&row, 8)?,
        facts_events: count(&row, 9)?,
        facts_rows: count(&row, 10)?,
        first: stamp(&row, 11)?,
        last: stamp(&row, 12)?,
        mcp_observed: count(&row, 13)?,
        mcp_empty: count(&row, 14)?,
        mcp_rows: count(&row, 15)?,
    })
}

async fn credits(
    tx: &impl GenericClient,
    schema: Schema,
    w: &[&(dyn ToSql + Sync)],
) -> Result<Credits, Refusal> {
    let sql = with(
        schema.served_facts,
        &[EV, ROWS, CREDITS],
        "SELECT \
            (SELECT count(*) FROM ev WHERE NOT served_bad AND jsonb_array_length(arr) > 0), \
            (SELECT COALESCE(sum(n), 0)::bigint FROM g), \
            (SELECT count(*) FROM g), \
            (SELECT count(*) FROM g WHERE o), \
            (SELECT count(*) FROM g WHERE d), \
            (SELECT count(*) FROM g WHERE rf), \
            (SELECT count(*) FROM g WHERE x), \
            (SELECT count(*) FROM g WHERE o AND (d OR rf)), \
            (SELECT count(DISTINCT event_id) FROM g), \
            (SELECT count(DISTINCT event_id) FROM g WHERE o), \
            (SELECT count(DISTINCT event_id) FROM g WHERE d), \
            (SELECT count(DISTINCT event_id) FROM g WHERE rf), \
            (SELECT count(DISTINCT event_id) FROM g WHERE x), \
            (SELECT count(DISTINCT entry_id) FROM g), \
            (SELECT count(DISTINCT entry_id) FROM g WHERE o), \
            (SELECT count(*) FROM (SELECT entry_id FROM g WHERE o GROUP BY entry_id HAVING count(*) > 1) m), \
            (SELECT count(*) FROM g WHERE NOT EXISTS \
                (SELECT 1 FROM rws WHERE rws.event_id = g.event_id AND rws.entry_id = g.entry_id)), \
            (SELECT count(DISTINCT entry_id) FROM rws WHERE entry_id IS NOT NULL), \
            (SELECT count(*) FROM rws), \
            (SELECT count(*) FROM rws WHERE entry_id IS NULL)",
    );
    let row = one(tx, &sql, w).await?;
    Ok(Credits {
        denominator_events: count(&row, 0)?,
        credit_rows: count(&row, 1)?,
        pairs: count(&row, 2)?,
        pairs_outcome: count(&row, 3)?,
        pairs_get: count(&row, 4)?,
        pairs_reinforce: count(&row, 5)?,
        pairs_other: count(&row, 6)?,
        pairs_outcome_and_dereference: count(&row, 7)?,
        events_any: count(&row, 8)?,
        events_outcome: count(&row, 9)?,
        events_get: count(&row, 10)?,
        events_reinforce: count(&row, 11)?,
        events_other: count(&row, 12)?,
        entries_credited: count(&row, 13)?,
        entries_credited_outcome: count(&row, 14)?,
        entries_credited_outcome_repeat: count(&row, 15)?,
        pairs_without_served_row: count(&row, 16)?,
        entries_served: count(&row, 17)?,
        served_rows: count(&row, 18)?,
        served_rows_without_entry_id: count(&row, 19)?,
    })
}

async fn ranks(
    tx: &impl GenericClient,
    schema: Schema,
    w: &[&(dyn ToSql + Sync)],
) -> Result<Vec<Rank>, Refusal> {
    let sql = with(
        schema.served_facts,
        &[
            EV,
            ROWS,
            CREDITS,
            "lab AS (SELECT event_id, bool_or(o) AS o FROM g GROUP BY event_id)",
            "sr AS (SELECT rws.*, COALESCE(logged_rank, pos) AS rk FROM rws WHERE entry_id IS NOT NULL)",
        ],
        "SELECT CASE WHEN sr.rk = 0 THEN '0' WHEN sr.rk = 1 THEN '1' WHEN sr.rk = 2 THEN '2' \
                    WHEN sr.rk = 3 THEN '3' WHEN sr.rk <= 7 THEN '4-7' ELSE '8+' END AS bucket, \
                count(*), \
                count(*) FILTER (WHERE lab.o), \
                count(*) FILTER (WHERE g.o), \
                count(*) FILTER (WHERE g.d), \
                count(*) FILTER (WHERE g.rf), \
                count(*) FILTER (WHERE sr.logged_rank IS NULL), \
                count(*) FILTER (WHERE sr.logged_rank IS NOT NULL AND sr.logged_rank <> sr.pos) \
         FROM sr \
         LEFT JOIN g ON g.event_id = sr.event_id AND g.entry_id = sr.entry_id \
         LEFT JOIN lab ON lab.event_id = sr.event_id \
         GROUP BY 1",
    );
    let rows = tx.query(&sql, w).await.map_err(|e| read_failure(&e))?;
    let mut found = Vec::new();
    for row in &rows {
        let name: String = row.try_get(0).map_err(|_| DECODE)?;
        let Some(bucket) = BUCKETS.iter().copied().find(|b| *b == name) else {
            return Err(DECODE);
        };
        found.push(Rank {
            bucket,
            rows: count(row, 1)?,
            rows_labelled: count(row, 2)?,
            outcome_credited: count(row, 3)?,
            deref_get: count(row, 4)?,
            deref_reinforce: count(row, 5)?,
            from_position: count(row, 6)?,
            gap: count(row, 7)?,
        });
    }
    // Every bucket is always present, so a missing one is never ambiguous.
    Ok(BUCKETS
        .iter()
        .copied()
        .map(|bucket| {
            found
                .iter()
                .position(|r| r.bucket == bucket)
                .map(|i| found.swap_remove(i))
                .unwrap_or(Rank {
                    bucket,
                    ..Rank::default()
                })
        })
        .collect())
}

async fn stale(
    tx: &impl GenericClient,
    schema: Schema,
    w: &[&(dyn ToSql + Sync)],
) -> Result<Stale, Refusal> {
    let sql = with(
        schema.served_facts,
        &[EV, ROWS],
        "SELECT count(*), \
            count(*) FILTER (WHERE rws.mult IS NOT NULL), \
            count(*) FILTER (WHERE rws.mult < 1.0), \
            count(DISTINCT rws.event_id) FILTER (WHERE rws.mult < 1.0), \
            count(*) FILTER (WHERE rws.mult IS NULL AND ent.id IS NOT NULL), \
            count(*) FILTER (WHERE rws.mult IS NULL AND ent.id IS NOT NULL \
                             AND ent.superseded_at IS NOT NULL AND ent.superseded_at <= rws.created_at), \
            count(*) FILTER (WHERE rws.mult IS NULL AND ent.id IS NULL) \
         FROM rws LEFT JOIN entries ent ON ent.id = rws.entry_id \
         WHERE rws.entry_id IS NOT NULL",
    );
    let row = one(tx, &sql, w).await?;
    Ok(Stale {
        served_rows: count(&row, 0)?,
        observed_rows: count(&row, 1)?,
        observed_stale: count(&row, 2)?,
        observed_events_with_stale: count(&row, 3)?,
        proxy_rows: count(&row, 4)?,
        proxy_stale: count(&row, 5)?,
        unresolved: count(&row, 6)?,
    })
}

async fn used_ids(tx: &impl GenericClient, w: &[&(dyn ToSql + Sync)]) -> Result<UsedIds, Refusal> {
    let recorded = "jsonb_typeof(used_ids) = 'object' AND NOT (used_ids ? 'unchecked') \
                    AND (used_ids ?| ARRAY['credited', 'unmatched', 'served_elsewhere'])";
    let sql = format!(
        "SELECT count(*), \
            count(*) FILTER (WHERE used_ids IS NULL), \
            count(*) FILTER (WHERE jsonb_typeof(used_ids) = 'object' AND used_ids ? 'unchecked'), \
            count(*) FILTER (WHERE {recorded}), \
            count(*) FILTER (WHERE used_ids IS NOT NULL \
                AND NOT (jsonb_typeof(used_ids) = 'object' \
                         AND used_ids ?| ARRAY['unchecked', 'credited', 'unmatched', 'served_elsewhere'])), \
            COALESCE(sum({credited}) FILTER (WHERE {recorded}), 0)::bigint, \
            COALESCE(sum({unmatched}) FILTER (WHERE {recorded}), 0)::bigint, \
            COALESCE(sum({elsewhere}) FILTER (WHERE {recorded}), 0)::bigint, \
            COALESCE(sum({unchecked}) FILTER (WHERE jsonb_typeof(used_ids) = 'object' AND used_ids ? 'unchecked'), 0)::bigint, \
            count(*) FILTER (WHERE {recorded} AND {unmatched} > 0) \
         FROM outcome_signals WHERE created_at >= $1 AND created_at < $2",
        credited = array_len("used_ids -> 'credited'"),
        unmatched = array_len("used_ids -> 'unmatched'"),
        elsewhere = array_len("used_ids -> 'served_elsewhere'"),
        unchecked = array_len("used_ids -> 'unchecked'"),
    );
    let row = one(tx, &sql, w).await?;
    Ok(UsedIds {
        signals: count(&row, 0)?,
        without_record: count(&row, 1)?,
        unchecked: count(&row, 2)?,
        with_record: count(&row, 3)?,
        unrecognised: count(&row, 4)?,
        ids_credited: count(&row, 5)?,
        ids_unmatched: count(&row, 6)?,
        ids_served_elsewhere: count(&row, 7)?,
        ids_unchecked: count(&row, 8)?,
        with_unmatched: count(&row, 9)?,
    })
}

async fn lessons(tx: &impl GenericClient, w: &[&(dyn ToSql + Sync)]) -> Result<Lessons, Refusal> {
    let sql = format!(
        "SELECT count(*), \
            count(*) FILTER (WHERE session_id IS NULL OR session_id = ''), \
            count(DISTINCT session_id) FILTER (WHERE session_id <> ''), \
            count(*) FILTER (WHERE jsonb_typeof(served) = 'array' AND jsonb_array_length(served) = 0), \
            count(*) FILTER (WHERE jsonb_typeof(served) IS DISTINCT FROM 'array'), \
            COALESCE(sum({}), 0)::bigint \
         FROM lesson_search_events WHERE created_at >= $1 AND created_at < $2",
        array_len("served")
    );
    let row = one(tx, &sql, w).await?;
    Ok(Lessons {
        searches: count(&row, 0)?,
        without_session: count(&row, 1)?,
        distinct_sessions: count(&row, 2)?,
        served_nothing: count(&row, 3)?,
        served_malformed: count(&row, 4)?,
        lessons_served: count(&row, 5)?,
    })
}

async fn gather(tx: &pg::Transaction<'_>, since: f64, until: f64) -> Result<Counts, Refusal> {
    // Bound the whole read: a statement and an idle gap end in a named failure
    // rather than a hang (the session already caps a lock wait at 5 s, pg/mod.rs),
    // and the snapshot is read-only by contract.
    tx.batch_execute(
        "SET LOCAL statement_timeout = '60s'; \
         SET LOCAL idle_in_transaction_session_timeout = '120s'",
    )
    .await
    .map_err(|e| read_failure(&e))?;
    let read_only = one(tx, "SHOW transaction_read_only", &[]).await?;
    if read_only.try_get::<_, String>(0).map_err(|_| DECODE)? != "on" {
        return Err(SNAPSHOT);
    }
    let schema = schema(tx).await?;
    if !schema.entries {
        // The one table every Pseudolife bank has: without it this is not a bank
        // (a maintenance or other database), and a report of absent sections
        // would read as an old bank.
        return Err(NOT_A_BANK);
    }
    let w: [&(dyn ToSql + Sync); 2] = [&since, &until];
    let mut counts = Counts {
        schema,
        ..Counts::default()
    };
    if schema.events {
        counts.log_events = Some(bounds(tx, "retrieval_events").await?);
        counts.events = Some(events(tx, schema, &w).await?);
        counts.stale = Some(stale(tx, schema, &w).await?);
        if schema.uses {
            counts.credits = Some(credits(tx, schema, &w).await?);
            counts.ranks = Some(ranks(tx, schema, &w).await?);
        }
    }
    if schema.lessons {
        counts.log_lessons = Some(bounds(tx, "lesson_search_events").await?);
        counts.lessons = Some(lessons(tx, &w).await?);
    }
    if schema.outcomes {
        counts.log_outcomes = Some(bounds(tx, "outcome_signals").await?);
        if schema.used_ids {
            counts.used_ids = Some(used_ids(tx, &w).await?);
        }
    }
    Ok(counts)
}

/// Read the window in one snapshot. The session is closed on every path, and
/// the transaction is rolled back, never committed: there is nothing to commit.
pub(super) async fn read(dsn: &pg::Dsn, since: f64, until: f64) -> Result<Counts, Refusal> {
    let mut session = pg::Session::open(dsn)
        .await
        .map_err(|e| connection_failure(&e))?;
    let result = async {
        let tx = session
            .client_mut()
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .map_err(|_| SNAPSHOT)?;
        let counts = gather(&tx, since, until).await;
        let _ = tx.rollback().await;
        counts
    }
    .await;
    let _ = session.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_are_read_only_and_never_select_text_or_ids() {
        let statements = [
            with(true, &[EV, ROWS, CREDITS], "SELECT 1"),
            with(false, &[EV, ROWS], "SELECT 1"),
        ];
        for sql in statements {
            let lower = sql.to_ascii_lowercase();
            assert!(lower.starts_with("with "));
            for write in [
                "insert ",
                "update ",
                "delete ",
                "truncate ",
                "alter ",
                "drop ",
                "create ",
            ] {
                assert!(!lower.contains(write), "{write}");
            }
            assert!(
                !lower.contains("select query_text"),
                "query text stays in the database"
            );
            assert!(!sql.contains("@FACTS@"), "the placeholder is always filled");
        }
        assert!(with(false, &[EV], "x").contains("NULL::jsonb AS facts"));
        assert!(with(true, &[EV], "x").contains("served_facts AS facts"));
    }

    #[test]
    fn the_buckets_cover_every_rank_once() {
        assert_eq!(BUCKETS.len(), 6);
        assert_eq!(
            BUCKETS
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            6
        );
    }

    #[test]
    fn database_failures_have_one_cause_and_one_fix() {
        // Message text only: a driver error is never echoed.
        assert!(connection_failure(&pg::Error::Connection).contains("connection failed"));
        assert!(!connection_failure(&pg::Error::InvalidDsn).contains("password"));
    }
}
