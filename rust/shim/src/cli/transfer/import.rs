//! `perform_import` with the daemon's native schema initialization.
//! Archive-only validation precedes any connection. Schema initialization,
//! database validation and row insertion commit together or roll back together.
use super::json::{self, Value};
use super::{EXPORTED_TABLES, Outcome, skip_meta_key, sql};
use crate::pg::{Client, Dsn, Session};
use std::{
    collections::HashSet,
    fmt::Write as _,
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};
use zip::{CompressionMethod, ZipArchive};

/// `transfer_cli._BATCH_ROWS`: rows grouped per executemany flush.
const BATCH_ROWS: usize = 500;
/// Statements sent per simple-protocol message; one transaction either way.
const STATEMENTS_PER_MESSAGE: usize = 100;
const GUARD: &str = "SELECT count(*) FROM pg_stat_activity \
    WHERE datname = current_database() \
    AND pid <> pg_backend_pid() AND backend_type = 'client backend'";
const BACKFILL: &str = "INSERT INTO memory_trace_invalidations \
    (entity_norm, attribute_norm, source_entry_id, invalidated_at, cause) \
    SELECT t.entity_norm, t.attribute_norm, t.entry_id, \
    e.superseded_at, 'source_superseded' \
    FROM memory_traces t JOIN entries e ON e.id = t.entry_id \
    WHERE e.superseded_at IS NOT NULL \
    ON CONFLICT (entity_norm, attribute_norm, source_entry_id) DO NOTHING";
/// The largest entry id the imported bank has used, as far as its rows show:
/// the entries themselves and every id a record still names after its entry
/// was evicted or forgotten. A new entry that took such an id would pass for
/// the old one, and forgetting it could retire a lesson or fact it never
/// supplied (#2379). Ids kept in plain columns are read as they are. A
/// lesson's or fact's sources are `entry:<id>` tokens in `provenance`
/// (`rust/daemon/src/stores/sources.rs`), and `store_decisions.record` keeps
/// the same tokens of retired records, at any depth, plus the lineage's
/// `source_entry_ids`; a restore and a later forget read both again.
///
/// Only a token in the daemon's own form counts, of at most 15 digits: the
/// daemon counts ids up one by one, so a longer number is no id it gave out,
/// and moving the sequence near the bigint limit would leave a bank that can
/// store nothing. A dated event's id has no foreign key and the same bound.
/// A bank whose numbering was moved to the bound from outside, by an edited
/// archive or a caller's text there, is not followed beyond it.
/// An error here would refuse an archive that imports today, so the type is
/// asked for by name: jsonpath's lax mode unwraps one level of a nested list
/// for the filter and another for the comparison, and without it a list
/// passes and fails the cast.
const ENTRY_HIGHWATER: &str = r#"SELECT GREATEST(
    COALESCE((SELECT MAX(id) FROM entries), 0),
    COALESCE((SELECT MAX(source_entry_id) FROM memory_trace_invalidations), 0),
    COALESCE((SELECT MAX(entry_id) FROM entry_reinstatement_decisions), 0),
    COALESCE((SELECT MAX(src_entry_id) FROM chronicle_events
        WHERE src_entry_id < 1000000000000000), 0),
    COALESCE((SELECT MAX(substr(token #>> '{}', 7)::bigint) FROM (
        SELECT jsonb_path_query(provenance,
            '$[*] ? (@.type() == "string" && @ like_regex "^entry:[1-9][0-9]{0,14}$")') FROM lessons
        UNION ALL SELECT jsonb_path_query(provenance,
            '$[*] ? (@.type() == "string" && @ like_regex "^entry:[1-9][0-9]{0,14}$")') FROM facts
        UNION ALL SELECT jsonb_path_query(record,
            '$.**.provenance[*] ? (@.type() == "string" && @ like_regex "^entry:[1-9][0-9]{0,14}$")')
            FROM store_decisions
    ) AS named(token)), 0),
    COALESCE((SELECT MAX(floor((id #>> '{}')::numeric))::bigint FROM (
        SELECT jsonb_path_query(record,
            '$.**.source_entry_ids[*] ? (@.type() == "number"
                && @ >= 1 && @ < 1000000000000000)')
            FROM store_decisions
    ) AS lineage(id)), 0))"#;

enum Stop {
    Refuse(String),
    SchemaRefuse(String),
    Fail,
    /// The COMMIT's answer was FATAL or lost: the import may be durable.
    CommitUnknown,
}

/// One target column: the oracle's `information_schema` udt_name (which
/// selects its placeholder) and the full type a value is checked against.
pub(super) struct Column {
    name: String,
    udt: String,
    full: String,
}

/// The dry pass checks values against the server's input functions and
/// writes nothing; the real pass writes and checks nothing.
#[derive(Clone, Copy)]
enum Pass<'a> {
    Dry(&'a Client),
    Real(&'a Client),
}

struct Archive {
    zip: ZipArchive<BufReader<File>>,
    names: HashSet<String>,
}

impl Archive {
    fn open(path: &Path) -> Result<Self, Stop> {
        let file = File::open(path).map_err(|e| {
            refuse(
                format!("cannot open archive {}: {e}", path.display()),
                "choose a readable archive file",
            )
        })?;
        let mut zip = ZipArchive::new(BufReader::new(file)).map_err(|e| {
            refuse(
                format!("invalid ZIP archive: {e}"),
                "use an intact pseudolife-mcp export",
            )
        })?;
        // ZipArchive indexes by name and collapses duplicates. Count the raw
        // central-directory records as well, before trusting that index.
        let start = zip.central_directory_start();
        let unique = zip.len();
        let mut reader = zip.into_inner();
        let mut count = 0;
        let counted = (|| -> std::io::Result<()> {
            reader.seek(SeekFrom::Start(start))?;
            loop {
                let mut signature = [0; 4];
                reader.read_exact(&mut signature)?;
                if signature != *b"PK\x01\x02" {
                    break;
                }
                let mut header = [0; 42];
                reader.read_exact(&mut header)?;
                let length = |at| u16::from_le_bytes([header[at], header[at + 1]]) as i64;
                reader.seek(SeekFrom::Current(length(24) + length(26) + length(28)))?;
                count += 1;
            }
            Ok(())
        })();
        counted.map_err(|_| {
            refuse(
                "ZIP central directory is truncated",
                "use an intact export archive",
            )
        })?;
        if count != unique {
            return Err(refuse(
                "duplicate ZIP member names",
                "use an archive with unique member names",
            ));
        }
        zip = ZipArchive::new(reader).map_err(|_| {
            refuse(
                "ZIP central directory changed while reading",
                "retry with an intact export archive",
            )
        })?;
        let mut names = HashSet::new();
        for index in 0..zip.len() {
            let member = zip.by_index_raw(index).map_err(|e| {
                refuse(
                    format!("cannot read ZIP member {index}: {e}"),
                    "use an intact export archive",
                )
            })?;
            if member.encrypted() {
                return Err(refuse(
                    "ZIP member is encrypted",
                    "decrypt the archive before importing",
                ));
            }
            if !matches!(
                member.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            ) {
                return Err(refuse(
                    "ZIP member compression is not Stored or Deflated",
                    "repack the archive with Deflate compression",
                ));
            }
            let name = member
                .name()
                .map_err(|_| {
                    refuse(
                        "ZIP member name is not valid Unicode",
                        "repack the archive with Unicode member names",
                    )
                })?
                .into_owned();
            if !names.insert(name.clone()) {
                return Err(refuse(
                    format!("duplicate ZIP member {name:?}"),
                    "use an archive with unique member names",
                ));
            }
        }
        Ok(Self { zip, names })
    }

    fn read(&mut self, name: &str) -> Result<Vec<u8>, Stop> {
        let mut member = self.zip.by_name(name).map_err(|e| {
            refuse(
                format!("cannot read archive member {name}: {e}"),
                "use an intact export archive",
            )
        })?;
        let mut bytes = Vec::new();
        member.read_to_end(&mut bytes).map_err(|e| {
            refuse(
                format!("cannot decompress archive member {name}: {e}"),
                "use an intact export archive",
            )
        })?;
        Ok(bytes)
    }

    fn text(&mut self, name: &str) -> Result<String, Stop> {
        String::from_utf8(self.read(name)?).map_err(|_| {
            refuse(
                format!("archive member {name} is not UTF-8"),
                "encode this member as UTF-8",
            )
        })
    }
}

fn refuse(cause: impl std::fmt::Display, fix: &str) -> Stop {
    Stop::Refuse(format!("{cause} — {fix}."))
}

fn query_refusal(operation: &str) -> Stop {
    refuse(
        format!("PostgreSQL could not {operation} for PSEUDOLIFE_MCP_DATABASE_URL"),
        "restore database access and retry",
    )
}

fn list_repr(names: &[&String]) -> String {
    let items: Vec<String> = names
        .iter()
        .map(|name| crate::cli::mode_repr(name))
        .collect();
    format!("[{}]", items.join(", "))
}

/// `export format {manifest.get('format_version')!r}` unless it equals 1.
fn format_refusal(value: Option<&Value>) -> Result<Option<String>, Stop> {
    let spelled = match value {
        None | Some(Value::Null) => "None".to_owned(),
        Some(Value::Int(digits)) if digits == "1" => return Ok(None),
        Some(Value::Int(digits)) => digits.clone(),
        Some(Value::Bool(true)) => return Ok(None),
        Some(Value::Bool(false)) => "False".to_owned(),
        Some(Value::Float(value)) if *value == 1.0 => return Ok(None),
        Some(Value::Float(value)) => crate::pytext::float_repr(*value),
        Some(Value::Str(text)) => crate::cli::mode_repr(text),
        Some(_) => {
            return Err(refuse(
                "manifest.json format_version must be a scalar format number",
                "use format_version 1",
            ));
        }
    };
    Ok(Some(format!(
        "export format {spelled} is not the format 1 this build reads — upgrade pseudolife-mcp and retry."
    )))
}

/// `live and exported and live != exported`, with `str(exported)`.
fn dim_refusal(value: Option<&Value>, live: Option<i64>) -> Result<Option<String>, Stop> {
    let (spelled, equal) = match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => return Ok(None),
        Some(Value::Int(digits)) if digits == "0" => return Ok(None),
        Some(Value::Int(digits)) => (
            digits.clone(),
            live.is_some_and(|live| digits.parse::<i64>() == Ok(live)),
        ),
        Some(Value::Bool(true)) => ("True".to_owned(), live == Some(1)),
        Some(Value::Float(value)) if *value == 0.0 => return Ok(None),
        Some(Value::Float(value)) => (
            crate::pytext::float_repr(*value),
            live.is_some_and(|live| live as f64 == *value),
        ),
        Some(Value::Str(text)) if text.is_empty() => return Ok(None),
        Some(Value::Str(text)) => (text.clone(), false),
        Some(_) => {
            return Err(refuse(
                "manifest.json embedding_dim must be a scalar dimension",
                "use the source bank's embedding dimension",
            ));
        }
    };
    Ok(match live {
        Some(live) if !equal => Some(format!(
            "export embeddings are {spelled}-dimensional but this bank's columns are vector({live}) — the vectors cannot load verbatim, and this client has no step that re-embeds them. Import an export taken from a bank at vector({live})."
        )),
        _ => None,
    })
}

/// `int(manifest.get("schema_version") or 0) < 38`.
fn legacy_entries(value: Option<&Value>) -> Result<bool, Stop> {
    Ok(match value {
        None | Some(Value::Null | Value::Bool(_)) => true,
        Some(Value::Int(digits)) => match digits.parse::<i128>() {
            Ok(number) => number < 38,
            Err(_) => digits.starts_with('-'),
        },
        Some(Value::Float(value)) if value.is_finite() => value.trunc() < 38.0,
        Some(Value::Str(text)) if text.is_empty() => true,
        Some(Value::Array(items)) if items.is_empty() => true,
        Some(Value::Object(members)) if members.is_empty() => true,
        Some(_) => {
            return Err(refuse(
                "manifest.json schema_version is not a finite schema number",
                "use the source bank's numeric schema_version",
            ));
        }
    })
}

fn manifest(archive: &mut Archive, display: &str) -> Result<Value, Stop> {
    if !archive.names.contains("manifest.json") {
        return Err(Stop::Refuse(format!(
            "{display} carries no manifest.json — not a pseudolife-mcp export."
        )));
    }
    let text = archive.text("manifest.json")?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let value = json::read(text).map_err(|reason| {
        refuse(
            format!("manifest.json: {reason}"),
            "correct the manifest JSON",
        )
    })?;
    if !matches!(value, Value::Object(_)) {
        return Err(refuse(
            "manifest.json must be a JSON object",
            "use the manifest from a pseudolife-mcp export",
        ));
    }
    Ok(value)
}

fn int_type(digits: &str) -> &'static str {
    match digits.parse::<i128>() {
        Ok(n) if (-(1 << 15)..(1 << 15)).contains(&n) => "int2",
        Ok(n) if (-(1 << 31)..(1 << 31)).contains(&n) => "int4",
        Ok(n) if (-(1 << 63)..(1 << 63)).contains(&n) => "int8",
        _ => "numeric",
    }
}

fn int_fits(digits: &str, udt: &str) -> bool {
    let Ok(n) = digits.parse::<i128>() else {
        return false;
    };
    match udt {
        "int2" => i16::try_from(n).is_ok(),
        "int4" => i32::try_from(n).is_ok(),
        "int8" => i64::try_from(n).is_ok(),
        _ => false,
    }
}

fn float8(value: f64) -> String {
    if value.is_nan() {
        "'NaN'::float8".into()
    } else if value.is_infinite() {
        if value < 0.0 {
            "'-Infinity'::float8".into()
        } else {
            "'Infinity'::float8".into()
        }
    } else {
        format!("'{}'::float8", crate::pytext::float_repr(value))
    }
}

/// float8 -> float4 refuses overflow and underflow (`float8_to_float4`).
fn float4_loads(value: f64) -> bool {
    let narrowed = value as f32;
    !(narrowed.is_infinite() && value.is_finite() || narrowed == 0.0 && value != 0.0)
}

/// The SQL psycopg sends for one value: str is untyped, int is int2/int4/int8/
/// numeric by range, float is float8, bool is bool, and jsonb columns carry
/// `json.dumps(value)`. Values the oracle's export never writes for the
/// column's type, or that would fail inside the transaction, are `None`.
fn literal(value: &Value, udt: &str) -> Option<String> {
    let literal = match value {
        Value::Null => "NULL".to_owned(),
        _ if udt == "jsonb" => {
            if json::jsonb_unloadable(value) {
                return None;
            }
            sql::text(&json::dumps(value, true, None))
        }
        // The export writes strings only for these types; the server's input
        // function is checked in the dry pass for the last three.
        Value::Str(text)
            if !text.contains('\0')
                && matches!(udt, "text" | "uuid" | "vector" | "timestamptz") =>
        {
            sql::text(text)
        }
        Value::Int(digits) => {
            let loads = match udt {
                "int2" | "int4" | "int8" => int_fits(digits, udt),
                "float8" => digits.parse::<f64>().is_ok_and(f64::is_finite),
                "float4" => digits
                    .parse::<f64>()
                    .is_ok_and(|v| v.is_finite() && float4_loads(v)),
                _ => false,
            };
            if !loads {
                return None;
            }
            format!("'{digits}'::{}", int_type(digits))
        }
        Value::Float(value) if udt == "float8" || (udt == "float4" && float4_loads(*value)) => {
            float8(*value)
        }
        Value::Bool(value) if udt == "bool" => value.to_string(),
        _ => return None,
    };
    Some(match udt {
        "vector" | "jsonb" | "timestamptz" => format!("{literal}::{udt}"),
        _ => literal,
    })
}

async fn send(pass: Pass<'_>, statements: &[String]) -> Result<u64, Stop> {
    let Pass::Real(client) = pass else {
        return Ok(0);
    };
    let mut total = 0;
    for chunk in statements.chunks(STATEMENTS_PER_MESSAGE) {
        total += sql::affected(client, &chunk.join("; "))
            .await
            .map_err(|_| Stop::Fail)?;
    }
    Ok(total)
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').filter(|line| !line.is_empty())
}

fn record(line: &str) -> Result<Vec<(String, Value)>, Stop> {
    match json::read(line).map_err(|reason| refuse(reason, "correct the JSONL row"))? {
        Value::Object(members) => Ok(members),
        _ => Err(refuse(
            "archive row must be a JSON object",
            "correct the JSONL row",
        )),
    }
}

fn validate_record(table: &str, rec: &[(String, Value)]) -> Result<(), Stop> {
    if rec.is_empty() {
        return Err(refuse(
            format!("{table} has an empty row"),
            "supply the row's required columns",
        ));
    }
    let field = |name: &str| rec.iter().find(|(key, _)| key == name).map(|(_, v)| v);
    if table == "meta" {
        let mut unknown: Vec<&String> = rec
            .iter()
            .map(|(key, _)| key)
            .filter(|key| *key != "key" && *key != "value")
            .collect();
        if !unknown.is_empty() {
            unknown.sort();
            return Err(Stop::Refuse(format!(
                "meta rows in the export carry column(s) {} this build does not know — the export came from a newer pseudolife-mcp; upgrade this install and retry.",
                list_repr(&unknown)
            )));
        }
        let Some(Value::Str(key)) = field("key") else {
            return Err(refuse(
                "meta.key must be a string",
                "supply the metadata key as a string",
            ));
        };
        if skip_meta_key(key) {
            return Ok(());
        }
        let value = field("value").ok_or_else(|| {
            refuse(
                "meta.value is missing",
                "include a value for the metadata key",
            )
        })?;
        if key.contains('\0') {
            return Err(refuse(
                "meta.key contains U+0000",
                "remove U+0000 from the key",
            ));
        }
        if json::jsonb_unloadable(value) {
            return Err(refuse(
                "meta.value requires finite JSON numbers and strings without U+0000",
                "correct the metadata value",
            ));
        }
    }
    if table == "relations"
        && let Some(inverse) = field("inverse_of")
        && *inverse != Value::Null
    {
        let Value::Str(target) = inverse else {
            return Err(refuse(
                "relations.inverse_of must be a string or null",
                "supply the inverse relation name",
            ));
        };
        let Some(Value::Str(name)) = field("name") else {
            return Err(refuse(
                "relations.name must be a string when inverse_of is set",
                "supply the relation name",
            ));
        };
        if target.contains('\0') || name.contains('\0') {
            return Err(refuse(
                "relations.name or inverse_of contains U+0000",
                "remove U+0000 from the relation names",
            ));
        }
    }
    for (key, value) in rec {
        let invalid = key.contains('\0')
            || matches!(value, Value::Str(text) if text.contains('\0'))
            || (matches!(value, Value::Array(_) | Value::Object(_))
                && json::jsonb_unloadable(value));
        if invalid {
            return Err(refuse(
                format!("{table}.{key} contains U+0000 or a non-finite nested JSON number"),
                "use strings without U+0000 and finite nested JSON numbers",
            ));
        }
    }
    Ok(())
}

fn preflight(archive: &mut Archive) -> Result<(), Stop> {
    for table in EXPORTED_TABLES {
        let member = format!("{table}.jsonl");
        if archive.names.contains(&member) {
            for (index, line) in lines(&archive.text(&member)?).enumerate() {
                let checked = record(line).and_then(|rec| validate_record(table, &rec));
                checked.map_err(|stop| match stop {
                    Stop::Refuse(message) => {
                        Stop::Refuse(format!("{member} row {}: {message}", index + 1))
                    }
                    other => other,
                })?;
            }
        }
    }
    Ok(())
}

async fn import_meta(pass: Pass<'_>, text: &str) -> Result<u64, Stop> {
    let mut count = 0;
    for line in lines(text) {
        let rec = record(line)?;
        validate_record("meta", &rec)?;
        let field = |name: &str| rec.iter().find(|(key, _)| key == name).map(|(_, v)| v);
        let Some(Value::Str(key)) = field("key") else {
            return Err(refuse(
                "meta.key must be a string",
                "supply the metadata key as a string",
            ));
        };
        if skip_meta_key(key) {
            continue;
        }
        let value = field("value").ok_or_else(|| {
            refuse(
                "meta.value is missing",
                "include a value for the metadata key",
            )
        })?;
        if key.contains('\0') || json::jsonb_unloadable(value) {
            return Err(refuse(
                "meta.value requires finite JSON numbers and strings without U+0000",
                "correct the metadata value",
            ));
        }
        let statement = format!(
            "INSERT INTO meta (key, value) VALUES ({}, {}::jsonb) \
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
            sql::text(key),
            sql::text(&json::dumps(value, true, None))
        );
        send(pass, &[statement]).await?;
        count += 1;
    }
    Ok(count)
}

/// Dry pass: every string headed for an input function that can refuse it
/// (`vector(n)`, uuid, timestamptz in this session) is cast by the server
/// first, so the transaction never meets a value error.
async fn check(pass: Pass<'_>, checks: &mut Vec<(String, String)>) -> Result<(), Stop> {
    if let Pass::Dry(client) = pass
        && !checks.is_empty()
    {
        let statements = checks
            .iter()
            .map(|(sql, _)| sql.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let mut columns = checks
            .iter()
            .map(|(_, column)| column.as_str())
            .collect::<Vec<_>>();
        columns.sort_unstable();
        columns.dedup();
        client.batch_execute(&statements).await.map_err(|error| {
            if let Some(db) = error
                .as_db_error()
                .filter(|db| db.code().code().starts_with("22"))
            {
                refuse(
                    format!(
                        "cast validation for {} was rejected by PostgreSQL (SQLSTATE {})",
                        columns.join(", "),
                        db.code().code()
                    ),
                    "correct the archive fields for their target column types",
                )
            } else {
                Stop::Refuse(sql::refusal(error, "validate archive field types"))
            }
        })?;
    }
    checks.clear();
    Ok(())
}

async fn import_table(
    pass: Pass<'_>,
    table: &str,
    columns: &[Column],
    text: &str,
    legacy: bool,
) -> Result<u64, Stop> {
    let on_conflict = if table == "relations" {
        " ON CONFLICT (name) DO NOTHING"
    } else {
        ""
    };
    let column = |name: &str| columns.iter().find(|column| column.name == name);
    let udt = |name: &str| column(name).map(|column| column.udt.as_str());
    let mut checks = Vec::new();
    let mut groups: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    let mut pending = 0;
    let mut inserted = 0;
    let mut inverses = Vec::new();
    async fn flush(
        pass: Pass<'_>,
        table: &str,
        on_conflict: &str,
        groups: &mut Vec<(Vec<String>, Vec<String>)>,
    ) -> Result<u64, Stop> {
        let mut total = 0;
        for (columns, tuples) in groups.drain(..) {
            let statements: Vec<String> = tuples
                .iter()
                .map(|tuple| {
                    format!(
                        "INSERT INTO {table} ({}) VALUES ({tuple}){on_conflict}",
                        columns.join(", ")
                    )
                })
                .collect();
            total += send(pass, &statements).await?;
        }
        Ok(total)
    }
    for line in lines(text) {
        let mut rec = record(line)?;
        validate_record(table, &rec)?;
        if table == "entries" && legacy {
            match rec.iter_mut().find(|(key, _)| key == "dream_state") {
                Some((_, value)) => *value = Value::Null,
                None => rec.push(("dream_state".into(), Value::Null)),
            }
        }
        let mut unknown: Vec<&String> = rec
            .iter()
            .map(|(key, _)| key)
            .filter(|key| udt(key).is_none())
            .collect();
        if !unknown.is_empty() {
            unknown.sort();
            return Err(Stop::Refuse(format!(
                "table {} in the export carries column(s) {} this build does not know — the export came from a newer pseudolife-mcp; upgrade this install and retry (importing here would silently drop that data).",
                crate::cli::mode_repr(table),
                list_repr(&unknown)
            )));
        }
        if table == "relations"
            && let Some((_, inverse)) = rec.iter_mut().find(|(key, _)| key == "inverse_of")
            && *inverse != Value::Null
        {
            let Value::Str(target) = std::mem::replace(inverse, Value::Null) else {
                return Err(refuse(
                    "relations.inverse_of must be a string or null",
                    "supply the inverse relation name",
                ));
            };
            let Some((_, Value::Str(name))) = rec.iter().find(|(key, _)| key == "name") else {
                return Err(refuse(
                    "relations.name must be a string",
                    "supply the relation name",
                ));
            };
            if target.contains('\0') || name.contains('\0') {
                return Err(refuse(
                    "relations.name or inverse_of contains U+0000",
                    "remove U+0000 from the relation names",
                ));
            }
            inverses.push(format!(
                "UPDATE relations SET inverse_of = {} WHERE name = {}",
                sql::text(&target),
                sql::text(name)
            ));
        }
        if rec.is_empty() {
            return Err(refuse(
                format!("{table} has an empty row"),
                "supply the row's required columns",
            ));
        }
        rec.sort_by(|a, b| a.0.cmp(&b.0));
        let mut values = Vec::with_capacity(rec.len());
        for (key, value) in &rec {
            let target = column(key).ok_or_else(|| {
                refuse(
                    format!("unknown column {table}.{key}"),
                    "use a build supporting this column",
                )
            })?;
            values.push(literal(value, &target.udt).ok_or_else(|| {
                refuse(
                    format!(
                        "{table}.{key} value cannot be represented as {}",
                        target.udt
                    ),
                    "correct the archive field to match the target column type",
                )
            })?);
            if let Value::Str(text) = value
                && matches!(target.udt.as_str(), "uuid" | "vector" | "timestamptz")
            {
                checks.push((
                    format!("SELECT CAST({} AS {})", sql::text(text), target.full),
                    format!("{table}.{key}"),
                ));
                if checks.len() >= STATEMENTS_PER_MESSAGE {
                    check(pass, &mut checks).await?;
                }
            }
        }
        let keys: Vec<String> = rec.into_iter().map(|(key, _)| key).collect();
        let tuple = values.join(", ");
        match groups.iter_mut().find(|(columns, _)| *columns == keys) {
            Some((_, tuples)) => tuples.push(tuple),
            None => groups.push((keys, vec![tuple])),
        }
        pending += 1;
        if pending >= BATCH_ROWS {
            inserted += flush(pass, table, on_conflict, &mut groups).await?;
            pending = 0;
        }
    }
    check(pass, &mut checks).await?;
    inserted += flush(pass, table, on_conflict, &mut groups).await?;
    send(pass, &inverses).await?;
    Ok(inserted)
}

/// The per-table loop of `perform_import`, dry or for real.
async fn process(
    pass: Pass<'_>,
    archive: &mut Archive,
    columns: &[Vec<Column>],
    legacy: bool,
    counts: &mut Vec<(&'static str, u64)>,
) -> Result<(), Stop> {
    for (table, columns) in EXPORTED_TABLES.iter().zip(columns) {
        let member = format!("{table}.jsonl");
        if !archive.names.contains(&member) {
            continue;
        }
        let text = archive.text(&member)?;
        let count = if *table == "meta" {
            import_meta(pass, &text).await?
        } else {
            import_table(pass, table, columns, &text, legacy && *table == "entries").await?
        };
        counts.push((table, count));
    }
    Ok(())
}

async fn lock_empty_target(client: &Client) -> Result<(), Stop> {
    let fail = |error| Stop::Refuse(sql::refusal(error, "lock and inspect the import target"));
    sql::execute(
        client,
        &format!(
            "SET LOCAL lock_timeout = '5s'; LOCK TABLE {} IN EXCLUSIVE MODE",
            EXPORTED_TABLES.join(", ")
        ),
    )
    .await
    .map_err(fail)?;
    let mut held = Vec::new();
    for table in EXPORTED_TABLES {
        if matches!(table, "meta" | "relations") {
            continue;
        }
        let count = sql::scalar(client, &format!("SELECT count(*) FROM {table}"))
            .await
            .map_err(fail)?
            .ok_or(Stop::Fail)?;
        if count != "0" {
            held.push(format!("{table}={count}"));
        }
    }
    if !held.is_empty() {
        return Err(Stop::Refuse(format!(
            "target bank is not empty ({}) — import only fills a fresh bank. Point PSEUDOLIFE_MCP_DATABASE_URL at a new database and retry.",
            held.join(", ")
        )));
    }
    Ok(())
}

async fn transaction(
    client: &Client,
    archive: &mut Archive,
    columns: &[Vec<Column>],
    legacy: bool,
) -> Result<Vec<(&'static str, u64)>, Stop> {
    let fail = |_| Stop::Fail;
    sql::execute(
        client,
        "DELETE FROM meta WHERE key = 'curation_listing_spelling_v2'",
    )
    .await
    .map_err(fail)?;
    let mut counts = Vec::new();
    process(Pass::Real(client), archive, columns, legacy, &mut counts).await?;
    if !archive.names.contains("memory_trace_invalidations.jsonl") {
        let count = sql::affected(client, BACKFILL).await.map_err(fail)?;
        counts.push(("memory_trace_invalidations", count));
    }
    for (table, columns) in EXPORTED_TABLES.iter().zip(columns) {
        if !columns.iter().any(|column| column.name == "id") {
            continue;
        }
        let sequence = sql::scalar(
            client,
            &format!("SELECT pg_get_serial_sequence('{table}', 'id')"),
        )
        .await
        .map_err(fail)?;
        let Some(sequence) = sequence else { continue };
        let statement = if *table == "entries" {
            let highwater = sql::scalar(client, ENTRY_HIGHWATER)
                .await
                .map_err(fail)?
                .ok_or(Stop::Fail)?;
            if highwater == "0" {
                continue;
            }
            format!(
                "SELECT setval({}, '{highwater}'::{}, true)",
                sql::text(&sequence),
                int_type(&highwater)
            )
        } else {
            format!(
                "SELECT setval({}, (SELECT MAX(id) FROM {table}), true) \
                 WHERE EXISTS (SELECT 1 FROM {table})",
                sql::text(&sequence)
            )
        };
        sql::execute(client, &statement).await.map_err(fail)?;
    }
    sql::commit(client).await.map_err(|failure| match failure {
        sql::CommitFailure::RolledBack => Stop::Fail,
        sql::CommitFailure::Unknown => Stop::CommitUnknown,
    })?;
    Ok(counts)
}

/// Guard connections first, then initialize the schema and validate values
/// inside the transaction that will also commit the imported rows.
async fn admit(
    client: &Client,
    archive: &mut Archive,
    manifest: &Value,
    force: bool,
    legacy: bool,
) -> Result<Vec<Vec<Column>>, Stop> {
    let fail = |error| Stop::Refuse(sql::refusal(error, "inspect the import target"));
    sql::execute(client, "RESET lock_timeout")
        .await
        .map_err(fail)?;
    let others = sql::scalar(client, GUARD)
        .await
        .map_err(fail)?
        .ok_or_else(|| query_refusal("read import target metadata"))?;
    if others != "0" && !force {
        return Err(Stop::Refuse(format!(
            "{others} other connection(s) hold this database — a running daemon? Stop what holds them, then retry. If this is the bank of this machine's Docker daemon: `docker stop pseudolife-mcp-daemon`, import again, then `docker start pseudolife-mcp-daemon`, also when the import fails. Pass --force only if you know the connections are inert."
        )));
    }
    // psycopg uses the server encoding; the native client decodes UTF-8.
    // Encoding admission precedes the schema transaction.
    if sql::scalar(client, "SHOW server_encoding")
        .await
        .map_err(fail)?
        .as_deref()
        != Some("UTF8")
    {
        return Err(refuse(
            "server_encoding is not UTF8",
            "migrate this database to UTF8 before importing",
        ));
    }
    sql::execute(client, "BEGIN").await.map_err(fail)?;
    super::schema::ensure(client)
        .await
        .map_err(|error| match error {
            super::schema::Error::Refused(message) => Stop::SchemaRefuse(message),
            super::schema::Error::Db(error) => {
                Stop::Refuse(sql::refusal(error, "initialize import schema"))
            }
        })?;
    // Refuse a populated target before the database-dependent dry pass, and
    // retain these locks so no writer can invalidate the emptiness check.
    lock_empty_target(client).await?;
    let live = sql::scalar(
        client,
        "SELECT atttypmod FROM pg_attribute \
         WHERE attrelid = to_regclass('public.entries') \
         AND attname = 'embedding' AND attnum > 0 AND NOT attisdropped",
    )
    .await
    .map_err(fail)?
    .map(|text| text.parse::<i64>())
    .transpose()
    .map_err(|_| query_refusal("read import target metadata"))?;
    if let Some(message) =
        dim_refusal(manifest.get("embedding_dim"), live.filter(|live| *live > 0))?
    {
        return Err(Stop::Refuse(message));
    }
    let mut columns = Vec::new();
    for table in EXPORTED_TABLES {
        let rows = sql::rows(
            client,
            &format!(
                "SELECT c.column_name, c.udt_name, format_type(a.atttypid, a.atttypmod) \
                 FROM information_schema.columns c JOIN pg_attribute a \
                 ON a.attrelid = 'public.{table}'::regclass AND a.attname = c.column_name \
                 WHERE c.table_schema = 'public' AND c.table_name = '{table}'"
            ),
        )
        .await
        .map_err(fail)?;
        let mut found = Vec::new();
        for row in rows {
            let [Some(name), Some(udt), Some(full)] = <[Option<String>; 3]>::try_from(row)
                .map_err(|_| query_refusal("read import target metadata"))?
            else {
                return Err(query_refusal("read import column metadata"));
            };
            found.push(Column { name, udt, full });
        }
        columns.push(found);
    }
    process(
        Pass::Dry(client),
        archive,
        &columns,
        legacy,
        &mut Vec::new(),
    )
    .await?;
    Ok(columns)
}

pub(super) async fn run(dsn: &Dsn, path: &Path, display: &str, force: bool) -> Outcome {
    let mut archive = match Archive::open(path) {
        Ok(archive) => archive,
        Err(stop) => return outcome(stop),
    };
    let manifest = match manifest(&mut archive, display) {
        Ok(value) => value,
        Err(stop) => return outcome(stop),
    };
    match format_refusal(manifest.get("format_version")) {
        Ok(Some(message)) => return Outcome::Refused(message),
        Ok(None) => {}
        Err(stop) => return outcome(stop),
    }
    // Validated before any connection; dim_refusal re-reads it after the guard.
    if let Err(stop) = dim_refusal(manifest.get("embedding_dim"), Some(0)) {
        return outcome(stop);
    }
    let legacy = if archive.names.contains("entries.jsonl") {
        match legacy_entries(manifest.get("schema_version")) {
            Ok(legacy) => legacy,
            Err(stop) => return outcome(stop),
        }
    } else {
        false
    };
    if let Err(stop) = preflight(&mut archive) {
        return outcome(stop);
    }
    let session = match Session::open(dsn).await {
        Ok(session) => session,
        Err(error) => return Outcome::Refused(super::database_refusal(error)),
    };
    let result = match admit(session.client(), &mut archive, &manifest, force, legacy).await {
        Ok(columns) => {
            let result = transaction(session.client(), &mut archive, &columns, legacy).await;
            if result.is_err() {
                let _ = sql::execute(session.client(), "ROLLBACK").await;
            }
            result
        }
        Err(stop) => {
            let _ = sql::execute(session.client(), "ROLLBACK").await;
            Err(stop)
        }
    };
    let _ = session.close().await;
    match result {
        Ok(counts) => {
            let mut text = format!("imported: {display}\n");
            for (table, count) in counts {
                if count > 0 {
                    let _ = writeln!(text, "  {table}: {count}");
                }
            }
            Outcome::Done(text)
        }
        Err(stop) => outcome(stop),
    }
}

fn outcome(stop: Stop) -> Outcome {
    match stop {
        Stop::Refuse(message) => Outcome::Refused(message),
        Stop::SchemaRefuse(message) => Outcome::SchemaRefused(message),
        Stop::Fail => Outcome::Failed,
        Stop::CommitUnknown => Outcome::CommitUnknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dimension_mismatch_names_no_python_migration() {
        let refusal = dim_refusal(Some(&Value::Int("384".into())), Some(1024))
            .ok()
            .flatten()
            .expect("a 384-d export into a 1024-d bank is refused");
        assert_eq!(
            refusal,
            "export embeddings are 384-dimensional but this bank's columns are vector(1024) — the vectors cannot load verbatim, and this client has no step that re-embeds them. Import an export taken from a bank at vector(1024)."
        );
        assert!(!refusal.contains(".py"), "{refusal}");
    }
}
