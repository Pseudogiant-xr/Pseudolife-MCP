//! Durable startup inputs shared with the read/write slices.
//! Required loads publish together; a pending clock reseed blocks service.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};
use tokio_postgres::Client;

/// The loaded inputs are shared (`Arc`), so the read-only shadow's
/// incremental refresh can build a successor that replaces only the tables
/// that changed.
///
/// The canonical rows are not kept: the stores (`crate::stores`) hydrate
/// their own, and after startup only the newest clock stamps are read. Kept
/// as JSON, a row cost 125 KB for its 1,024-number vector, where a note's
/// row costs 10 KB (release build, 11,515 rows, 24 December 2026).
pub struct StartupState {
    pub episodes: Arc<Vec<Value>>,
    pub current_episode: Option<String>,
    pub stamps: RowStamps,
    pub metadata: Arc<Value>,
    clock: RwLock<StartupClock>,
}

/// A hybrid clock reading, `(physical, logical)`; `(0, 0)` is none.
pub(crate) type Stamp = (i64, i64);

/// The newest row stamp of each canonical store, as loaded.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RowStamps {
    pub cortex: Stamp,
    pub world: Stamp,
    pub lessons: Stamp,
}

/// What startup reads from a canonical table: every row checked, none kept.
#[derive(Debug, Default)]
pub(crate) struct Checked {
    pub newest: Stamp,
    /// The lengths of the non-null vectors.
    pub dims: Vec<usize>,
}

#[derive(Clone, Copy)]
pub struct StartupClock {
    pub hlc_highwater: (i64, i64),
    pub hlc_reseed_pending: bool,
}

impl StartupState {
    /// A state over loaded inputs whose clock reseed is still pending.
    pub fn from_parts(
        episodes: Arc<Vec<Value>>,
        current_episode: Option<String>,
        stamps: RowStamps,
        metadata: Arc<Value>,
    ) -> StartupState {
        StartupState {
            episodes,
            current_episode,
            stamps,
            metadata,
            clock: RwLock::new(StartupClock {
                hlc_highwater: (0, 0),
                hlc_reseed_pending: true,
            }),
        }
    }

    /// Read the input stamp and its readiness flag together before ticking.
    pub fn clock_state(&self) -> StartupClock {
        *self.clock.read().expect("startup clock lock")
    }

    /// Late clock failures retain every loaded store and retry only this read.
    pub async fn reseed(&self, client: &Client) -> Result<()> {
        self.clock
            .write()
            .expect("startup clock lock")
            .hlc_reseed_pending = true;
        let row = crate::txn::with_client(client, |client| {
            client.query_opt(
                "SELECT value FROM meta WHERE key = 'coordination_hlc_highwater'",
                &[],
            )
        })
        .await?;
        let durable: Value = row.map(|row| row.get(0)).unwrap_or(Value::Null);
        let hlc_highwater = highwater(self.stamps, &durable)?;
        *self.clock.write().expect("startup clock lock") = StartupClock {
            hlc_highwater,
            hlc_reseed_pending: false,
        };
        Ok(())
    }

    /// An empty state whose clock reseed is or is not pending.
    #[cfg(test)]
    pub fn for_test(hlc_reseed_pending: bool) -> StartupState {
        StartupState {
            episodes: Arc::default(),
            current_episode: None,
            stamps: RowStamps::default(),
            metadata: Arc::new(Value::Null),
            clock: RwLock::new(StartupClock {
                hlc_highwater: (0, 0),
                hlc_reseed_pending,
            }),
        }
    }

    /// The state with the canonical rows it was checked against, read from
    /// the bank again: what the startup goldens record.
    #[cfg(test)]
    pub async fn dump(&self, client: &Client) -> Result<Value> {
        let clock = self.clock_state();
        let mut rows = Vec::new();
        for table in ["facts", "world_facts", "lessons"] {
            let mut kept = Vec::new();
            if !(table == "world_facts" && crate::mutants::active("startup-skip-world")) {
                let vector = "embedding::real[]";
                canonical_rows(client, table, vector, |mut row, v: Option<Vec<f32>>| {
                    let wide = v.map(|v| v.into_iter().map(f64::from).collect::<Vec<_>>());
                    row["embedding"] = json!(wide);
                    kept.push(row);
                    Ok(())
                })
                .await?;
            }
            rows.push(kept);
        }
        Ok(
            json!({"episodes": *self.episodes, "current_episode": self.current_episode,
               "cortex": rows[0], "world": rows[1], "lessons": rows[2],
               "metadata": *self.metadata,
               "hlc_highwater": [clock.hlc_highwater.0, clock.hlc_highwater.1],
               "hlc_reseed_pending": clock.hlc_reseed_pending}),
        )
    }
}

/// A canonical row's clock stamp; a null or zero physical part is none.
fn stamp(row: &Value) -> Result<Stamp> {
    let part = |key: &str| match &row[key] {
        Value::Null => Some(0),
        value => value.as_i64(),
    };
    let physical = part("hlc_phys").context("invalid record clock physical stamp")?;
    if physical == 0 {
        return Ok((0, 0));
    }
    let logical = part("hlc_logical").context("invalid record clock logical stamp")?;
    Ok((physical, logical))
}

fn highwater(rows: RowStamps, durable: &Value) -> Result<Stamp> {
    if crate::mutants::active("startup-hlc-zero") {
        return Ok((0, 0));
    }
    let mut best = rows.cortex.max(rows.world).max(rows.lessons).max((0, 0));
    if !durable.is_null() {
        let parts = durable
            .as_array()
            .filter(|v| v.len() == 2)
            .context("invalid coordination clock high-water mark")?;
        let physical = parts[0]
            .as_i64()
            .filter(|v| *v >= 0)
            .context("invalid coordination clock high-water mark")?;
        let logical = parts[1]
            .as_i64()
            .filter(|v| *v >= 0)
            .context("invalid coordination clock high-water mark")?;
        best = best.max((physical, logical));
    }
    Ok(best)
}

fn number_or_zero(value: &Value) -> Result<f64> {
    if value.is_null() || value == &Value::Bool(false) {
        return Ok(0.0);
    }
    value
        .as_f64()
        .filter(|n| n.is_finite())
        .context("invalid startup timestamp or cursor")
}

pub(crate) fn identity_metadata(raw: &Value) -> Result<Value> {
    let pointer = &raw["active_session_pointer"];
    let active = match pointer
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(session) => json!([session, number_or_zero(&pointer["ts"])?]),
        None => Value::Null,
    };
    let mut tombstones = serde_json::Map::new();
    if let Some(values) = raw["episode_tombstones"]
        .as_object()
        .filter(|_| !crate::mutants::active("startup-drop-tombstones"))
    {
        for (id, value) in values {
            if let Some(key) = value
                .get("session_key")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                tombstones.insert(
                    id.clone(),
                    json!([
                        key,
                        number_or_zero(&value["ended_at"])?,
                        value["title"].as_str().unwrap_or("")
                    ]),
                );
            }
        }
    }
    let mut deferred = serde_json::Map::new();
    if let Some(values) = raw["deferred_empty_roots"].as_object() {
        for (id, value) in values {
            deferred.insert(id.clone(), Value::from(number_or_zero(value)?));
        }
    }
    let log = match &raw["cortex_supersession_log"] {
        Value::Null | Value::Bool(false) => json!([]),
        Value::Array(rows) => Value::Array(rows.clone()),
        _ => bail!("invalid cortex supersession log"),
    };
    Ok(
        json!({"active_session": active, "episode_tombstones": tombstones,
              "deferred_empty_roots": deferred, "cortex_supersession_log": log,
              "cortex_dream_cursor": number_or_zero(&raw["cortex_dream_cursor"])?}),
    )
}

/// The allowlist deliberately excludes secrets and unrelated subsystem meta.
pub async fn metadata(client: &Client) -> Result<Value> {
    let rows = crate::txn::with_client(client, |client| {
        client.query(
            "SELECT key, value FROM meta WHERE key IN \
        ('active_session_pointer', 'episode_tombstones', 'deferred_empty_roots', \
         'cortex_supersession_log', 'cortex_dream_cursor')",
            &[],
        )
    })
    .await?;
    let mut values = serde_json::Map::new();
    for row in rows {
        values.insert(row.try_get(0)?, row.try_get(1)?);
    }
    Ok(Value::Object(values))
}

/// Each row of a canonical table in id order, as the JSON the loader checks
/// (never its vector), with `vector`, an expression over the vector column.
async fn canonical_rows<V: for<'a> tokio_postgres::types::FromSql<'a>>(
    client: &Client,
    table: &str,
    vector: &str,
    mut each: impl FnMut(Value, V) -> Result<()>,
) -> Result<()> {
    // table is selected by this module, never a caller's SQL identifier.
    let columns = match table {
        "facts" => {
            "id, entity, attribute, entity_norm, attribute_norm, value, polarity, status, confidence, \
            origin, support, provenance, asserted_at, last_confirmed, supersedes_value, superseded_by_value, \
            superseded_at, entity_id, object_entity_id, freshness_class, kind, value_norm, stance, \
            authority, distortion_tolerance, tx_time, valid_time, hlc_phys, hlc_logical, writer_id, session_id, version"
        }
        "world_facts" => {
            "id, entity, attribute, entity_norm, attribute_norm, value, polarity, status, confidence, \
            origin, support, provenance, asserted_at, last_confirmed, supersedes_value, superseded_by_value, \
            superseded_at, source_url, source_quote, retrieved_at, freshness_class, content_hash, \
            source_doc_id, tx_time, valid_time, hlc_phys, hlc_logical, writer_id, session_id, version"
        }
        "lessons" => {
            "id, entity, attribute, entity_norm, attribute_norm, value, about, polarity, outcome, status, \
            confidence, origin, support, provenance, asserted_at, last_confirmed, supersedes_value, \
            superseded_by_value, superseded_at, entity_id, object_entity_id, tx_time, valid_time, \
            hlc_phys, hlc_logical, writer_id, session_id, version"
        }
        _ => unreachable!("startup table is fixed by the caller"),
    };
    let sql = format!(
        "SELECT to_jsonb(t) - 'measured', measured, confidence::text \
                       FROM (SELECT {columns}, {vector} AS measured FROM {table}) t ORDER BY id"
    );
    let rows = crate::txn::with_client(client, |client| client.query(&sql, &[])).await?;
    for row in rows {
        let mut data: Value = row.try_get(0)?;
        let vector: V = row.try_get(1)?;
        let confidence: String = row.try_get(2)?;
        // psycopg's text-format REAL decoder parses the server's shortest
        // decimal as a Python double; binary float32 promotion differs.
        data["confidence"] = Value::from(confidence.parse::<f64>()?);
        // PostgreSQL's JSON conversion can spell integral doubles as integers;
        // preserve the loader's Python float type for these SQL columns.
        for field in [
            "asserted_at",
            "last_confirmed",
            "superseded_at",
            "tx_time",
            "valid_time",
            "retrieved_at",
        ] {
            if let Some(value) = data.get(field).filter(|v| !v.is_null()) {
                // `to_jsonb` spells a non-finite double as a string; Python
                // reads it back as a float (a world fact's `retrieved_at`
                // may be one), so the spelling is kept, not refused.
                if value
                    .as_str()
                    .is_some_and(|s| matches!(s, "Infinity" | "-Infinity" | "NaN"))
                {
                    continue;
                }
                let number = value.as_f64().context("invalid canonical timestamp")?;
                data[field] = Value::from(number);
            }
        }
        if data["version"].is_null() || data["version"] == 0 {
            data["version"] = Value::from(1);
        }
        for field in ["support", "provenance"] {
            if data[field].is_null() {
                data[field] = json!([]);
            }
            if !data[field].is_array() {
                bail!("invalid {table}.{field}");
            }
        }
        each(data, vector)?;
    }
    Ok(())
}

async fn checked(client: &Client, table: &str) -> Result<Checked> {
    let mut found = Checked::default();
    let length = "array_length(embedding::real[], 1)";
    canonical_rows(client, table, length, |row, dims: Option<i32>| {
        found.newest = found.newest.max(stamp(&row)?);
        found.dims.extend(dims.map(|n| n as usize));
        Ok(())
    })
    .await?;
    Ok(found)
}

/// The `episodes` rows in start order, and the open episode the newest
/// unended one names.
pub(crate) async fn episode_rows(client: &Client) -> Result<(Vec<Value>, Option<String>)> {
    let rows = crate::txn::with_client(client, |client| {
        client.query(
            "SELECT to_jsonb(e) FROM (SELECT id, title, hint, started_at, ended_at, \
                closed_by_new_start, session_key, parent_id FROM episodes) e ORDER BY started_at",
            &[],
        )
    })
    .await
    .context("entry hydration failed")?;
    let mut episodes: Vec<Value> = rows
        .into_iter()
        .map(|r| r.try_get(0))
        .collect::<Result<_, _>>()?;
    for episode in &mut episodes {
        for field in ["started_at", "ended_at"] {
            if !episode[field].is_null() {
                episode[field] = Value::from(
                    episode[field]
                        .as_f64()
                        .context("invalid episode timestamp")?,
                );
            }
        }
    }
    let current_episode = episodes
        .iter()
        .rev()
        .find(|e| e["ended_at"].is_null())
        .and_then(|e| e["id"].as_str())
        .map(String::from);
    Ok((episodes, current_episode))
}

/// The cortex's canonical `facts` rows, checked.
pub(crate) async fn cortex_rows(client: &Client) -> Result<Checked> {
    checked(client, "facts")
        .await
        .context("cortex hydration failed")
}

/// The lengths of the non-null cortex vectors that do not fit `dim`
/// (NULL cortex vectors are permitted).
pub(crate) fn stale_cortex_dims(cortex: &Checked, dim: usize) -> Vec<usize> {
    if crate::mutants::active("startup-skip-cortex-dims") {
        return Vec::new();
    }
    cortex.dims.iter().copied().filter(|n| *n != dim).collect()
}

/// The world cortex's canonical `world_facts` rows, checked.
pub(crate) async fn world_rows(client: &Client) -> Result<Checked> {
    if crate::mutants::active("startup-skip-world") {
        return Ok(Checked::default());
    }
    checked(client, "world_facts")
        .await
        .context("world cortex hydration failed")
}

/// The lesson store's canonical `lessons` rows, checked.
pub(crate) async fn lesson_rows(client: &Client) -> Result<Checked> {
    checked(client, "lessons")
        .await
        .context("lesson hydration failed")
}

/// Required stores load into locals. Any error drops the entire candidate;
/// callers attach the loaded snapshot to Ready before its late clock reseed.
pub async fn hydrate(
    client: &Client,
    raw_metadata: Value,
    mut stale_dims: Vec<usize>,
    dim: usize,
) -> Result<StartupState> {
    let (episodes, current_episode) = episode_rows(client).await?;
    let cortex = cortex_rows(client).await?;
    // service.py checks entries and Cortex here, before world/lesson loads.
    // NULL Cortex vectors are permitted; every non-null vector must fit.
    stale_dims.extend(stale_cortex_dims(&cortex, dim));
    crate::bank::refuse_stale_dims(stale_dims)?;
    let world = world_rows(client).await?;
    let lessons = lesson_rows(client).await?;
    let metadata = identity_metadata(&raw_metadata)?;
    Ok(StartupState::from_parts(
        Arc::new(episodes),
        current_episode,
        RowStamps {
            cortex: cortex.newest,
            world: world.newest,
            lessons: lessons.newest,
        },
        Arc::new(metadata),
    ))
}

pub async fn candidate(
    client: &Client,
    memory: &crate::config::MemoryConfig,
    metadata: Value,
    dim: usize,
) -> Result<(crate::bank::Bank, StartupState)> {
    let (bank, stale_dims) = crate::bank::hydrate_config(client, memory, dim)
        .await
        .context("entry hydration failed")?;
    let startup = hydrate(client, metadata, stale_dims, dim).await?;
    Ok((bank, startup))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highwater_includes_every_store_and_the_durable_coordination_clock() {
        let rows = RowStamps {
            cortex: (100, 2),
            world: (101, 0),
            lessons: (101, 3),
        };
        assert_eq!(highwater(rows, &json!([102, 0])).unwrap(), (102, 0));
        assert_eq!(highwater(rows, &Value::Null).unwrap(), (101, 3));
    }

    #[test]
    fn a_row_without_a_physical_stamp_has_none() {
        for (row, expected) in [
            (json!({"hlc_phys": 101, "hlc_logical": 3}), (101, 3)),
            (json!({"hlc_phys": 101, "hlc_logical": null}), (101, 0)),
            (json!({"hlc_phys": 0, "hlc_logical": 9}), (0, 0)),
            (json!({"hlc_phys": null, "hlc_logical": 9}), (0, 0)),
        ] {
            assert_eq!(stamp(&row).unwrap(), expected, "{row}");
        }
        assert!(stamp(&json!({"hlc_phys": 1.5})).is_err());
        assert!(stamp(&json!({"hlc_phys": 1, "hlc_logical": "2"})).is_err());
    }

    #[test]
    fn malformed_durable_highwater_never_becomes_ready() {
        for value in [
            json!(true),
            json!([1]),
            json!([1, 2, 3]),
            json!([-1, 0]),
            json!([1, true]),
            json!([1.5, 0]),
            json!(["1", 0]),
        ] {
            assert!(highwater(RowStamps::default(), &value).is_err(), "{value}");
        }
    }

    #[test]
    fn identity_defaults_and_tombstone_filter_match_startup() {
        let raw = json!({"active_session_pointer": {"session_id": "s", "ts": null},
            "episode_tombstones": {"e": {"session_key": "s", "ended_at": 4.5, "title": "saved"},
                                   "ignored": {"title": "no key"}},
            "deferred_empty_roots": {"root": null}, "cortex_dream_cursor": 7.5});
        let metadata = identity_metadata(&raw).unwrap();
        assert_eq!(metadata["active_session"], json!(["s", 0.0]));
        assert_eq!(
            metadata["episode_tombstones"],
            json!({"e": ["s", 4.5, "saved"]})
        );
        assert_eq!(metadata["deferred_empty_roots"], json!({"root": 0.0}));
        assert_eq!(metadata["cortex_supersession_log"], json!([]));
    }

    #[tokio::test]
    async fn db_startup_inputs_dump() {
        let Ok(dsn) = std::env::var("PL_PGS_STARTUP_DSN") else {
            return;
        };
        let config = crate::config::load(&std::path::PathBuf::from(
            std::env::var("PL_PGS_CONFIG").unwrap(),
        ))
        .unwrap();
        let parsed = crate::storage::parse_dsn(&dsn).unwrap();
        assert!(
            parsed
                .get_dbname()
                .is_some_and(|name| name.starts_with("pl_cf_pgs_"))
        );
        let storage = crate::storage::Storage::open(&dsn).await.unwrap();
        let output = match async {
            let raw = metadata(storage.client()).await?;
            candidate(storage.client(), &config.memory, raw, crate::bank::DIM).await
        }
        .await
        {
            Ok((bank, startup)) => match startup.reseed(storage.client()).await {
                Ok(()) => {
                    let mut output = json!({"ok": true, "startup": startup.dump(storage.client()).await.unwrap(), "entries": bank.entries_dump()});
                    let case = std::env::var("PL_PGS_CASE").unwrap_or_default();
                    if matches!(
                        case.as_str(),
                        "surprise-real-text-rounding" | "startup-tags-non-string-preservation"
                    ) {
                        let mut query = vec![0.0; bank.dim];
                        query[0] = 1.0;
                        let params = crate::search::Params {
                            query: String::new(),
                            k: 12,
                            sources: None,
                            tags: (case == "startup-tags-non-string-preservation")
                                .then(|| ["valid".to_string()].into()),
                            min_score: Some(0.0),
                            default_floor: 0.0,
                            count_access: false,
                            ..crate::search::fixture_params("", 12)
                        };
                        output["search_entries"] = json!(
                            crate::search::rank(&bank, &query, &params, None, &[], None)
                                .hits
                                .iter()
                                .filter_map(|hit| hit.entry().map(|i| (i, hit.score)))
                                .map(|(i, score)| crate::search::entry_json(
                                    &bank.entries[i],
                                    score
                                ))
                                .collect::<Vec<_>>()
                        );
                    }
                    output
                }
                Err(error) => json!({"ok": false, "error": format!("{error:#}"),
                        "retained": {"startup": startup.dump(storage.client()).await.unwrap(), "entries": bank.entries_dump()}}),
            },
            Err(error) => {
                let mut output = json!({"ok": false, "error": format!("{error:#}")});
                if let Some(stale) = error.downcast_ref::<crate::bank::StaleDims>() {
                    output["stale_dims"] = json!({"count": stale.count, "dims": stale.dims});
                }
                output
            }
        };
        let path = std::env::var("PL_PGS_STARTUP_OUT").unwrap();
        std::fs::write(path, serde_json::to_vec(&output).unwrap()).unwrap();
        storage.close().await;
    }
}
