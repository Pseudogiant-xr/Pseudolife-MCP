//! Copies owned by the personal fact slots in one hard delete.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::stores::cortex::{SlotKey, norm_key, slot_key};

#[derive(Default)]
pub(crate) struct Counts {
    signals: u64,
    log: usize,
    traces: u64,
    journal: u64,
}

impl Counts {
    pub(crate) fn report(self, out: &mut Value) {
        for (field, n) in [
            ("signals_deleted_count", self.signals),
            ("log_entries_deleted_count", self.log as u64),
            ("traces_deleted_count", self.traces),
            ("journal_entries_deleted_count", self.journal),
        ] {
            if n > 0 {
                out[field] = json!(n);
            }
        }
    }
}

// A signal has no slot id. Match the entire formatted change against
// known transitions, trying every boundary since both fields can contain
// ": ". Identical signals have no distinguishing provenance.
type Changes = HashMap<SlotKey, HashSet<String>>;

/// A retry can run after the resident copy has forgotten the slot. Read
/// the evidence still in this transaction before removing any of it.
async fn transitions(
    db: &Client,
    keys: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> anyhow::Result<Changes> {
    let mut changes = Changes::new();
    for r in db
        .query(
            "SELECT entity_norm, attribute_norm, value, supersedes_value, superseded_by_value \
         FROM facts WHERE (entity_norm, attribute_norm) IN \
         (SELECT * FROM unnest($1::text[], $2::text[]))",
            keys,
        )
        .await?
    {
        let key = (r.get(0), r.get(1));
        let value: &str = r.get(2);
        if let Some(old) = r.get::<_, Option<&str>>(3) {
            changes
                .entry(key.clone())
                .or_default()
                .insert(format!("{old} → {value}"));
        }
        if let Some(new) = r.get::<_, Option<&str>>(4) {
            changes
                .entry(key)
                .or_default()
                .insert(format!("{value} → {new}"));
        }
    }
    Ok(changes)
}

fn filter_log(
    log: &mut Vec<Value>,
    slots: &BTreeSet<SlotKey>,
    mut removed: impl FnMut(SlotKey, &Value),
) {
    log.retain(|r| {
        let (Some(e), Some(a)) = (r["entity"].as_str(), r["attribute"].as_str()) else {
            return true;
        };
        let key = slot_key(e, a);
        if !slots.contains(&key) {
            return true;
        }
        removed(key, r);
        false
    });
}

pub(crate) fn forget_log(log: &mut Vec<Value>, slots: &BTreeSet<SlotKey>) {
    filter_log(log, slots, |_, _| {});
}

async fn clean_log(
    db: &Client,
    slots: &BTreeSet<SlotKey>,
    changes: &mut Changes,
) -> anyhow::Result<usize> {
    let Some(row) = db
        .query_opt(
            "SELECT value FROM meta WHERE key = $1 FOR UPDATE",
            &[&super::LOG_KEY],
        )
        .await?
    else {
        return Ok(0);
    };
    let Value::Array(mut log) = row.get(0) else {
        anyhow::bail!("unexpected supersession log format");
    };
    let before = log.len();
    filter_log(&mut log, slots, |key, r| {
        if r["decision"] == "supersede"
            && let (Some(old), Some(new)) = (r["old_value"].as_str(), r["new_value"].as_str())
        {
            changes
                .entry(key)
                .or_default()
                .insert(format!("{old} → {new}"));
        }
    });
    let removed = before - log.len();
    if removed > 0 {
        super::save_log(db, &Value::Array(log)).await?;
    }
    Ok(removed)
}

async fn delete_signals(db: &Client, changes: &Changes) -> anyhow::Result<u64> {
    if changes.is_empty() {
        return Ok(0);
    }
    let rows = db
        .query(
            "SELECT id, about, detail FROM outcome_signals WHERE outcome='correction' \
         AND origin='action' AND task=about AND detail IS NOT NULL",
            &[],
        )
        .await?;
    let mut ids = Vec::new();
    for row in rows {
        let entity = norm_key(row.get(1));
        let detail: &str = row.get(2);
        if detail.match_indices(": ").any(|(i, _)| {
            changes
                .get(&(entity.clone(), norm_key(&detail[..i])))
                .is_some_and(|pairs| pairs.contains(&detail[i + 2..]))
        }) {
            ids.push(row.get::<_, i64>(0));
        }
    }
    Ok(db
        .execute("DELETE FROM outcome_signals WHERE id=ANY($1)", &[&ids])
        .await?)
}

/// Runs in the caller's slot deletion transaction. The marker remembers
/// only that the dream read this note. It supplies no evidence or warning.
/// The claim guard excludes a concurrent trace write.
pub(super) async fn clean(db: &Client, slots: &BTreeSet<SlotKey>) -> anyhow::Result<Counts> {
    let ents: Vec<_> = slots.iter().map(|k| &k.0).collect();
    let attrs: Vec<_> = slots.iter().map(|k| &k.1).collect();
    let keys: &[&(dyn tokio_postgres::types::ToSql + Sync)] = &[&ents, &attrs];
    let mut changes = transitions(db, keys).await?;
    let log = clean_log(db, slots, &mut changes).await?;
    let signals = delete_signals(db, &changes).await?;
    db.execute(
        "DELETE FROM memory_trace_invalidations WHERE cause <> 'slot_forgotten' \
         AND (entity_norm,attribute_norm) IN (SELECT * FROM unnest($1::text[],$2::text[]))",
        keys,
    )
    .await?;
    db.execute(
        "INSERT INTO memory_trace_invalidations \
         (entity_norm,attribute_norm,source_entry_id,invalidated_at,cause) \
         SELECT entity_norm,attribute_norm,entry_id,$3,'slot_forgotten' FROM memory_traces \
         WHERE (entity_norm,attribute_norm) IN (SELECT * FROM unnest($1::text[],$2::text[])) \
         ON CONFLICT DO NOTHING",
        &[&ents, &attrs, &crate::episodes::now()],
    )
    .await?;
    let traces = db
        .execute(
            "DELETE FROM memory_traces WHERE (entity_norm,attribute_norm) IN \
         (SELECT * FROM unnest($1::text[],$2::text[]))",
            keys,
        )
        .await?;
    // Undo keys rows by their original spellings. Earlier versions
    // folded some characters differently in the stored norm columns.
    let mut ids = Vec::new();
    for row in db
        .query(
            "SELECT id, entity, attribute FROM dream_run_slots WHERE kind <> 'event'",
            &[],
        )
        .await?
    {
        if slots.contains(&slot_key(row.get(1), row.get(2))) {
            ids.push(row.get::<_, i64>(0));
        }
    }
    let journal = db
        .execute("DELETE FROM dream_run_slots WHERE id=ANY($1)", &[&ids])
        .await?;
    Ok(Counts {
        signals,
        log,
        traces,
        journal,
    })
}
