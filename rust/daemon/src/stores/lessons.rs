//! The lesson store (spec LS1-LS10, FG13-FG16): slot-keyed procedural
//! memory keyed by `(task, aspect)`, hydrated from `lessons`. Python:
//! `memory/lessons.py` (`LessonRecord`, `LessonStore.current_records`,
//! `search`, `retire`); `storage/sync.py` `_lesson_record_to_row`,
//! `sync_lesson_slots` (409-450), `hydrate_lessons` (474-505);
//! `storage/postgres.py` `load_lessons` (1998-2008), and `write_fact`
//! (`memory/lessons.py:91-208`), the write the dream's lesson synthesis and
//! `lesson_write` make (`crate::lesson_write`); `memory_forget` retires
//! lessons (scope `lesson`, and the source cascade of scope `memory`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, RwLock};

use anyhow::Result;
use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::stores::cortex::{SlotKey, dot_f32, norm_key, slot_key, unit_f32};
use crate::stores::stored_rows::{
    Live, Loaded, RecordKey, Saved, StoredRows, Table, clear, decided, leftovers, older_copies,
    restores, without,
};

#[derive(Debug, Clone, PartialEq)]
pub struct LessonRecord {
    /// The task type.
    pub entity: String,
    /// The aspect.
    pub attribute: String,
    /// The lesson text.
    pub value: String,
    pub about: Option<String>,
    pub polarity: String,
    pub outcome: String,
    pub confidence: f64,
    pub status: String,
    pub origin: Option<String>,
    pub support: Vec<String>,
    pub provenance: Vec<String>,
    pub asserted_at: f64,
    pub last_confirmed: f64,
    pub supersedes_value: Option<String>,
    pub superseded_by_value: Option<String>,
    pub superseded_at: Option<f64>,
    /// The stored vector, as the slot rewrite writes it back.
    pub embedding: Option<Arc<[f32]>>,
    pub tx_time: Option<f64>,
    pub valid_time: Option<f64>,
    pub hlc_phys: Option<i64>,
    pub hlc_logical: Option<i32>,
    pub writer_id: Option<String>,
    pub session_id: Option<String>,
    pub version: i32,
    pub key: SlotKey,
    /// `embedding / (||embedding|| + 1e-12)` in f32, as `search` normalises.
    pub unit: Option<Arc<[f32]>>,
}

/// A set's members in sorted order (`sorted(set(...))`).
fn sorted_set(items: &[String]) -> Vec<String> {
    let mut v = items.to_vec();
    v.sort();
    v.dedup();
    v
}

impl LessonRecord {
    /// `_lesson_record_to_dict` (`service.py:411-430`) plus the sorted
    /// `support` the retire/restore audit adds (`service.py:5546`).
    pub fn audit_snapshot(&self) -> Value {
        json!({
            "task": self.entity,
            "aspect": self.attribute,
            "lesson": self.value,
            "about": self.about,
            "polarity": self.polarity,
            "outcome": self.outcome,
            "status": self.status,
            "confidence": crate::store::round4(self.confidence),
            "origin": self.origin,
            "provenance": sorted_set(&self.provenance),
            "asserted_at": self.asserted_at,
            "last_confirmed": self.last_confirmed,
            "supersedes_value": self.supersedes_value,
            "superseded_by_value": self.superseded_by_value,
            "superseded_at": self.superseded_at,
            "support": sorted_set(&self.support),
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct LessonStore {
    pub records: Vec<LessonRecord>,
    /// Slots mutated since the last storage sync (`dirty_slots`).
    pub dirty_slots: BTreeSet<SlotKey>,
    /// The `lessons` rows of each slot.
    pub(crate) rows: StoredRows,
}

impl LessonStore {
    /// A committed save: its slots are clean and hold the rows it wrote.
    pub(crate) fn mark_saved(&mut self, saved: &Saved) {
        for slot in &saved.slots {
            self.dirty_slots.remove(slot);
        }
        self.rows.saved(saved);
    }

    /// `compact_store` over the lesson store (`memory/compaction.py`):
    /// purge old non-live lessons, their slots dirty. The store keeps no
    /// index to rebuild. Returns the purge count.
    pub(crate) fn compact(&mut self, keep: i64, min_age_days: f64, now: f64) -> usize {
        let before = self.records.len();
        let purged = crate::maintenance::compact_records(
            &mut self.records,
            |r| crate::maintenance::CompactRecord {
                entity_norm: &r.key.0,
                attribute_norm: &r.key.1,
                status: &r.status,
                superseded_at: r.superseded_at,
                asserted_at: r.asserted_at,
            },
            keep,
            min_age_days,
            now,
        );
        self.dirty_slots.extend(purged);
        before - self.records.len()
    }
}

/// `OUTCOMES` (`memory/lessons.py:32`).
const OUTCOMES: [&str; 3] = ["success", "failure", "correction"];

/// The keyword arguments of `LessonStore.write_fact` (`tx_time` is always
/// left to default to `now`).
#[derive(Debug, Clone)]
pub struct LessonWrite<'a> {
    pub about: Option<&'a str>,
    pub outcome: &'a str,
    pub polarity: &'a str,
    pub confidence: f64,
    pub origin: Option<&'a str>,
    pub provenance: &'a [String],
    pub support: &'a [String],
    pub now: f64,
    pub hlc: Option<(i64, i64)>,
    pub valid_time: Option<f64>,
    pub writer_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
}

/// What one `write_fact` may change at its slot, to undo it
/// (`service_dream._staged_slot`): the record count, the record at the
/// slot's current index and whether the slot was dirty.
#[derive(Debug, Clone)]
pub struct SlotUndo {
    key: SlotKey,
    appended_from: usize,
    before: Option<(usize, LessonRecord)>,
    was_dirty: bool,
}

/// The provenance token of a plain dream claim: it names every outcome of
/// its batch, not only the one it came from (`synthesize_lessons.lineage`).
pub const BATCH_LINEAGE: &str = "lineage:batch";

/// Issue #2269: every outcome of a batch lesson named its episode, so the
/// briefing can tell which project the whole batch came from. A batch
/// lesson without it (one written before the token existed included) is
/// no project's own. A confirming write keeps it only when the stored
/// record and the write both carry it, since one source of unknown
/// project on either side makes the merged batch unknown in part.
pub const ATTRIBUTED_LINEAGE: &str = "lineage:attributed";

/// A set's union, kept as a sorted list (the store keeps sets).
fn union(into: &mut Vec<String>, more: &[String]) {
    into.extend(more.iter().cloned());
    into.sort();
    into.dedup();
}

impl LessonStore {
    /// `_current.get(key)`: the slot's current record (the last one, as the
    /// index Python rebuilds keeps).
    pub fn current_index(&self, key: &SlotKey) -> Option<usize> {
        self.records
            .iter()
            .rposition(|r| r.status == "current" && r.key == *key)
    }

    /// The undo record for a write at `(task, aspect)`, taken before it.
    pub fn slot_undo(&self, task: &str, aspect: &str) -> SlotUndo {
        let key = slot_key(task, aspect);
        SlotUndo {
            appended_from: self.records.len(),
            before: self
                .current_index(&key)
                .map(|i| (i, self.records[i].clone())),
            was_dirty: self.dirty_slots.contains(&key),
            key,
        }
    }

    /// Undo the write `undo` was taken before.
    pub fn undo(&mut self, undo: SlotUndo) {
        self.records.truncate(undo.appended_from);
        if let Some((i, rec)) = undo.before {
            self.records[i] = rec;
        }
        if !undo.was_dirty {
            self.dirty_slots.remove(&undo.key);
        }
    }

    /// `LessonStore.write_fact` (`memory/lessons.py:91-185`): insert at an
    /// empty slot; the same normalized lesson confirms (refresh, lift the
    /// confidence, merge the sets, adopt the framing); a different one
    /// supersedes unless its HLC is older (`stale`). Returns the action and
    /// the index of the record it names.
    pub fn write_fact(
        &mut self,
        entity: &str,
        attribute: &str,
        value: &str,
        embedding: Option<Arc<[f32]>>,
        w: &LessonWrite<'_>,
    ) -> (&'static str, usize) {
        let t = w.now;
        let txt = t;
        let vt = w.valid_time.unwrap_or(txt);
        let outcome = if OUTCOMES.contains(&w.outcome) {
            w.outcome
        } else {
            "success"
        };
        let key = slot_key(entity, attribute);
        self.dirty_slots.insert(key.clone());
        let Some(idx) = self.current_index(&key) else {
            let rec = self.new_record(entity, attribute, value, embedding, outcome, w, vt, None);
            self.records.push(rec);
            return ("inserted", self.records.len() - 1);
        };
        let norm = crate::stores::cortex_write::norm_value;
        let cur = &mut self.records[idx];
        if norm(&cur.value) == norm(value) {
            cur.last_confirmed = t;
            // `min(1.0, max(cur.confidence, float(confidence)))`.
            let m = if w.confidence > cur.confidence {
                w.confidence
            } else {
                cur.confidence
            };
            cur.confidence = if m < 1.0 { m } else { 1.0 };
            let has = |p: &[String]| p.iter().any(|t| t == ATTRIBUTED_LINEAGE);
            let attributed = has(&cur.provenance) && has(w.provenance);
            union(&mut cur.provenance, w.provenance);
            if !attributed {
                cur.provenance.retain(|t| t != ATTRIBUTED_LINEAGE);
            }
            union(&mut cur.support, w.support);
            cur.outcome = outcome.to_string();
            cur.polarity = w.polarity.to_string();
            if let Some(about) = w.about.filter(|a| !a.is_empty()) {
                cur.about = Some(about.to_string());
            }
            if let Some(origin) = w.origin.filter(|o| !o.is_empty()) {
                cur.origin = Some(origin.to_string());
            }
            if let Some(e) = embedding {
                cur.unit = Some(Arc::from(unit_f32(&e)));
                cur.embedding = Some(e);
            }
            cur.tx_time = Some(txt);
            if let Some((phys, logical)) = w.hlc {
                cur.hlc_phys = Some(phys);
                cur.hlc_logical = Some(i32::try_from(logical).unwrap_or(i32::MAX));
            }
            if let Some(writer) = w.writer_id.filter(|s| !s.is_empty()) {
                cur.writer_id = Some(writer.to_string());
            }
            if let Some(session) = w.session_id.filter(|s| !s.is_empty()) {
                cur.session_id = Some(session.to_string());
            }
            return ("confirmed", idx);
        }
        let cur_hlc = (
            cur.hlc_phys.unwrap_or(0),
            i64::from(cur.hlc_logical.unwrap_or(0)),
        );
        let cand_hlc = w.hlc.unwrap_or((0, 0));
        if cand_hlc < cur_hlc || (cand_hlc == cur_hlc && t < cur.asserted_at) {
            return ("stale", idx);
        }
        cur.status = "superseded".into();
        cur.superseded_at = Some(t);
        cur.superseded_by_value = Some(value.to_string());
        let supersedes = cur.value.clone();
        let rec = self.new_record(
            entity,
            attribute,
            value,
            embedding,
            outcome,
            w,
            vt,
            Some(supersedes),
        );
        self.records.push(rec);
        ("superseded", self.records.len() - 1)
    }

    /// `LessonStore._insert`'s record.
    #[allow(clippy::too_many_arguments)]
    fn new_record(
        &self,
        entity: &str,
        attribute: &str,
        value: &str,
        embedding: Option<Arc<[f32]>>,
        outcome: &str,
        w: &LessonWrite<'_>,
        valid_time: f64,
        supersedes: Option<String>,
    ) -> LessonRecord {
        let mut provenance = Vec::new();
        union(&mut provenance, w.provenance);
        let mut support = Vec::new();
        union(&mut support, w.support);
        LessonRecord {
            key: slot_key(entity, attribute),
            entity: entity.to_string(),
            attribute: attribute.to_string(),
            value: value.to_string(),
            about: w.about.map(str::to_string),
            polarity: w.polarity.to_string(),
            outcome: outcome.to_string(),
            confidence: w.confidence,
            status: "current".into(),
            origin: w.origin.map(str::to_string),
            support,
            provenance,
            asserted_at: w.now,
            last_confirmed: w.now,
            supersedes_value: supersedes,
            superseded_by_value: None,
            superseded_at: None,
            unit: embedding.as_deref().map(|e| Arc::from(unit_f32(e))),
            embedding,
            tx_time: Some(w.now),
            valid_time: Some(valid_time),
            hlc_phys: w.hlc.map(|h| h.0),
            hlc_logical: w.hlc.map(|h| i32::try_from(h.1).unwrap_or(i32::MAX)),
            writer_id: w.writer_id.map(str::to_string),
            session_id: w.session_id.map(str::to_string),
            version: 1,
        }
    }

    /// `current_records`: every current lesson, in record order.
    pub fn current_records(&self) -> impl Iterator<Item = &LessonRecord> {
        self.records.iter().filter(|r| r.status == "current")
    }

    /// `search`: current lessons with an embedding, cosine against the
    /// normalised query in f32, at or above `min_score`, stably sorted by
    /// descending score, cut to `top_k`. A stored vector of another length
    /// fails, as torch's stack and matmul raise.
    pub fn search(&self, q: &[f32], top_k: usize, min_score: f64) -> Result<Vec<(usize, f64)>> {
        if let Some(r) = self
            .current_records()
            .find(|r| r.unit.as_deref().is_some_and(|u| u.len() != q.len()))
        {
            anyhow::bail!(
                "lesson {}/{} has a {}-dim vector, the query {}",
                r.entity,
                r.attribute,
                r.unit.as_deref().map_or(0, <[f32]>::len),
                q.len()
            );
        }
        let qn = unit_f32(q);
        let mut scored: Vec<(usize, f64)> = self
            .records
            .iter()
            .enumerate()
            .filter(|(_, r)| r.status == "current")
            .filter_map(|(i, r)| r.unit.as_deref().map(|u| (i, dot_f32(u, &qn) as f64)))
            .filter(|(_, s)| *s >= min_score)
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        scored.truncate(top_k);
        Ok(scored)
    }

    /// `retire` (`memory/lessons.py:258-282`): every CURRENT record at the
    /// task, or at one exact `(task, aspect)` slot, becomes `retired` at
    /// `now`, kept, its slot dirty. Returns the retired record indexes.
    pub fn retire(&mut self, task: &str, aspect: Option<&str>, now: f64) -> Vec<usize> {
        let ne = norm_key(task);
        let na = aspect.map(norm_key);
        let mut out = Vec::new();
        for (i, r) in self.records.iter_mut().enumerate() {
            if r.status == "current" && r.key.0 == ne && na.as_ref().is_none_or(|a| r.key.1 == *a) {
                r.status = "retired".into();
                r.superseded_at = Some(now);
                self.dirty_slots.insert(r.key.clone());
                out.push(i);
            }
        }
        out
    }

    /// The records `restore` brings back, without changing anything.
    pub fn restore_picks(&self, task: &str, aspect: Option<&str>) -> Vec<usize> {
        let live: HashSet<&SlotKey> = self.current_records().map(|r| &r.key).collect();
        restore_picks(
            self.records
                .iter()
                .map(|r| (&r.key, r.status.as_str(), r.superseded_at, r.asserted_at)),
            &live,
            task,
            aspect,
        )
    }

    /// `restore` (`memory/lessons.py:283-314`): at every slot of the task, or
    /// at the one exact slot, that has a retired record and no current one,
    /// the newest retired record (by `superseded_at`, then `asserted_at`)
    /// becomes current again with `superseded_at` cleared, its slot dirty.
    /// Returns the restored record indexes, in the order Python's dict
    /// first met each slot.
    pub fn restore(&mut self, task: &str, aspect: Option<&str>) -> Vec<usize> {
        let picks = self.restore_picks(task, aspect);
        for &i in &picks {
            let r = &mut self.records[i];
            r.status = "current".into();
            r.superseded_at = None;
            self.dirty_slots.insert(r.key.clone());
        }
        picks
    }

    /// `undo_restore` (`lessons.py`): put the records a [`Self::restore`]
    /// brought back into their retired state again, each with the
    /// `superseded_at` it had, for a restore whose transaction failed. The
    /// dirty mark the restore added is dropped (each entry's flag: its slot
    /// was dirty before): when the COMMIT landed with its reply lost the bank
    /// holds the restore, and a later sync must not write the retired state
    /// back over it.
    pub fn undo_restore(&mut self, restored: &[(usize, Option<f64>, bool)]) {
        for &(i, superseded_at, was_dirty) in restored {
            let r = &mut self.records[i];
            r.status = "retired".into();
            r.superseded_at = superseded_at;
            if !was_dirty {
                let key = r.key.clone();
                self.dirty_slots.remove(&key);
            }
        }
    }

    /// `_refresh_source_retired_lessons_locked` (`service.py:5173-5203`):
    /// mirror the cascade's committed retirements, matched by stable record
    /// identity `(slot, value, asserted_at)`, onto still-current records.
    /// The slot is the one this build computes from the row's task and
    /// aspect, as each record's is: a stored name may differ (#2485). Dirty
    /// slots are kept.
    pub fn mirror_source_retired(
        &mut self,
        retired: &[(String, String, String, f64, Option<f64>)],
    ) {
        let by_identity: HashMap<(&str, &str, &str, u64), Option<f64>> = retired
            .iter()
            .map(|(e, a, v, at, sup)| ((e.as_str(), a.as_str(), v.as_str(), at.to_bits()), *sup))
            .collect();
        for r in &mut self.records {
            let id = (
                r.key.0.as_str(),
                r.key.1.as_str(),
                r.value.as_str(),
                r.asserted_at.to_bits(),
            );
            if r.status == "current"
                && let Some(sup) = by_identity.get(&id)
            {
                r.status = "retired".into();
                r.superseded_at = *sup;
                r.superseded_by_value = Some(SOURCE_FORGOTTEN.into());
            }
        }
    }
}

/// The pick both slot stores' `restore` makes (`lessons.py:283-314`,
/// `world_cortex.py:284-315`): over `(key, status, superseded_at,
/// asserted_at)` in record order, the retired records at the entity (or the
/// one slot) whose slot has no current record; per slot the newest by
/// `(superseded_at or 0.0, asserted_at)`, an equal pair keeping the earlier
/// record. Slots come in the order the first candidate met them.
pub fn restore_picks<'k>(
    records: impl Iterator<Item = (&'k SlotKey, &'k str, Option<f64>, f64)>,
    live: &HashSet<&SlotKey>,
    entity: &str,
    attribute: Option<&str>,
) -> Vec<usize> {
    let ne = norm_key(entity);
    let na = attribute.map(norm_key);
    let over_live = crate::mutants::active("mcp-review-slot-restore-over-live");
    let oldest = crate::mutants::active("mcp-review-slot-restore-oldest");
    let mut order: Vec<&SlotKey> = Vec::new();
    let mut best: HashMap<&SlotKey, (usize, f64, f64)> = HashMap::new();
    for (i, (key, status, superseded_at, asserted_at)) in records.enumerate() {
        if status != "retired"
            || key.0 != ne
            || na.as_ref().is_some_and(|a| key.1 != *a)
            || (live.contains(key) && !over_live)
        {
            continue;
        }
        let rank = (superseded_at.unwrap_or(0.0), asserted_at);
        match best.get(key) {
            None => {
                order.push(key);
                best.insert(key, (i, rank.0, rank.1));
            }
            Some(&(_, s, a)) => {
                // Python's tuple `>`: the first unequal position decides.
                let newer = if rank.0 != s { rank.0 > s } else { rank.1 > a };
                let older = if rank.0 != s { rank.0 < s } else { rank.1 < a };
                if (newer && !oldest) || (older && oldest) {
                    best.insert(key, (i, rank.0, rank.1));
                }
            }
        }
    }
    order.iter().map(|k| best[k].0).collect()
}

/// The cascade's retirement cause (`storage/postgres.py:1350`).
pub const SOURCE_FORGOTTEN: &str = "source_forgotten";

/// The resident lesson store as `Ready` holds it: readers take a snapshot,
/// the writer (serialized by `Ready.write`) mutates in place.
#[derive(Default)]
pub struct SharedLessons(RwLock<Arc<LessonStore>>);

impl SharedLessons {
    pub fn new(store: LessonStore) -> Self {
        SharedLessons(RwLock::new(Arc::new(store)))
    }

    pub fn snapshot(&self) -> Arc<LessonStore> {
        self.0.read().expect("lessons lock").clone()
    }

    pub fn write<T>(&self, f: impl FnOnce(&mut LessonStore) -> T) -> T {
        let mut guard = self.0.write().expect("lessons lock");
        f(Arc::make_mut(&mut guard))
    }
}

fn json_strings(v: Option<Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a
            .into_iter()
            .filter_map(|x| match x {
                Value::String(s) => Some(s),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `hydrate_lessons` over `load_lessons`: every `lessons` row in id order.
/// What an earlier version left beside rows it did not find (#2485) is put
/// right here: an older copy of a row is left out, and of two current rows
/// the older becomes history. Those slots are dirty, so the next save
/// writes them.
pub async fn hydrate(client: &Client) -> Result<LessonStore> {
    let rows = crate::txn::with_client(client, |client| async move {
        client
            .query(
                "SELECT entity, attribute, value, about, polarity, outcome, confidence::text, \
                 status, origin, support, provenance, asserted_at, last_confirmed, \
                 supersedes_value, superseded_by_value, superseded_at, embedding::real[], \
                 tx_time, valid_time, hlc_phys, hlc_logical, writer_id, session_id, version, \
                 id, entity_norm, attribute_norm FROM lessons ORDER BY id",
                &[],
            )
            .await
    })
    .await?;
    let mut records: Vec<LessonRecord> = Vec::with_capacity(rows.len());
    let mut stored = StoredRows::default();
    let mut at_home = Vec::with_capacity(rows.len());
    for r in rows {
        let entity: String = r.get(0);
        let attribute: String = r.get(1);
        let embedding: Option<Vec<f32>> = r.get(16);
        let key = slot_key(&entity, &attribute);
        stored.loaded(&key, r.get(24));
        at_home.push(key.0 == r.get::<_, String>(25) && key.1 == r.get::<_, String>(26));
        records.push(LessonRecord {
            key,
            entity,
            attribute,
            value: r.get(2),
            about: r.get(3),
            polarity: r.get(4),
            outcome: r.get(5),
            confidence: r.get::<_, String>(6).parse()?,
            status: r.get(7),
            origin: r.get(8),
            support: json_strings(r.get(9)),
            provenance: json_strings(r.get(10)),
            asserted_at: r.get(11),
            last_confirmed: r.get(12),
            supersedes_value: r.get(13),
            superseded_by_value: r.get(14),
            superseded_at: r.get(15),
            unit: embedding.as_deref().map(|e| Arc::from(unit_f32(e))),
            embedding: embedding.map(Arc::from),
            tx_time: r.get(17),
            valid_time: r.get(18),
            hlc_phys: r.get(19),
            hlc_logical: r.get(20),
            writer_id: r.get(21),
            session_id: r.get(22),
            version: r.get(23),
        });
    }
    let restored = match at_home.iter().all(|home| *home) {
        true => Default::default(),
        false => restores(client, "lesson").await?,
    };
    let supported = match at_home.iter().all(|home| *home) {
        true => Default::default(),
        false => still_supported(client, &records, &at_home).await?,
    };
    let restored_at = |r: &LessonRecord| {
        let record = (r.key.clone(), r.value.clone(), r.asserted_at.to_bits());
        let restored = restored.get(&record).copied();
        let supported = supported.get(&record).copied();
        (r.status == "current").then(|| restored.into_iter().chain(supported).reduce(f64::max))?
    };
    let (copies, mut dirty_slots) = older_copies(
        &records
            .iter()
            .zip(&at_home)
            .map(|(r, &at_home)| Loaded {
                slot: &r.key,
                at_home,
                entity: &r.entity,
                attribute: &r.attribute,
                value: &r.value,
                kind: "",
                asserted_at: r.asserted_at,
                last_confirmed: r.last_confirmed,
                superseded_at: r.superseded_at,
                restored_at: restored_at(r),
            })
            .collect::<Vec<_>>(),
    );
    without(&mut records, &copies);
    let left = leftovers(
        records
            .iter()
            .enumerate()
            .filter(|(_, r)| r.status == "current")
            .map(|(i, r)| (i, &r.key, r.last_confirmed)),
    );
    for (i, kept) in left {
        let (at, value) = (records[kept].last_confirmed, records[kept].value.clone());
        let r = &mut records[i];
        r.status = "superseded".into();
        r.superseded_at.get_or_insert(at);
        r.superseded_by_value = Some(value);
        dirty_slots.insert(r.key.clone());
    }
    Ok(LessonStore {
        records,
        dirty_slots,
        rows: stored,
    })
}

/// The lessons a forget by note retired in one row and rightly left current
/// in another, with a time just after that retirement. The load takes it as
/// the current row's last change, so that row stays (`older_copies`),
/// whichever of the two was written first.
///
/// An earlier version wrote a confirmed lesson beside the row it did not find
/// (#2485). A forget of the first note then retired the old row, which names
/// that note alone, and went on serving the new one, which a second note
/// supports. So that retirement says nothing about a current row of the
/// record while a note it names is still in the bank, by the forget's own
/// rule. Once none is, the retirement stands: that version recorded no
/// lineage for the second note, so it never retired the new row.
///
/// Only a retirement for a forgotten note gives way. With a row of the record
/// that was forgotten by name, replaced or rejected, the row touched last
/// stands as always. The row's own mark does not tell them apart: a restore
/// leaves it there, and a later forget by name does not change it. The audit
/// row a forget by note writes with it does, for the same record and time.
///
/// And only the row under today's own name stays, the one that version wrote
/// and served. So nothing returns that the user had stopped seeing.
async fn still_supported(
    client: &Client,
    records: &[LessonRecord],
    at_home: &[bool],
) -> Result<HashMap<RecordKey, f64>> {
    let key = |r: &LessonRecord| (r.key.clone(), r.value.clone(), r.asserted_at.to_bits());
    let marked = |r: &LessonRecord| {
        r.status == "retired" && r.superseded_by_value.as_deref() == Some(SOURCE_FORGOTTEN)
    };
    if !records.iter().any(marked) {
        return Ok(HashMap::new());
    }
    let cascade = decided(client, "lesson", "retire", Some("source_cascade")).await?;
    let cascade: HashSet<(RecordKey, u64)> = cascade
        .into_iter()
        .map(|(record, at)| (record, at.to_bits()))
        .collect();
    let by_note = |r: &LessonRecord| {
        marked(r)
            && r.superseded_at
                .is_some_and(|at| cascade.contains(&(key(r), at.to_bits())))
    };
    let mut retired: HashMap<RecordKey, f64> = HashMap::new();
    for r in records.iter().filter(|r| by_note(r)) {
        let at = retired.entry(key(r)).or_default();
        *at = at.max(r.superseded_at.unwrap_or(0.0));
    }
    for r in records
        .iter()
        .filter(|r| r.status != "current" && !by_note(r))
    {
        retired.remove(&key(r));
    }
    let mut out = HashMap::new();
    let served = records.iter().zip(at_home);
    for (r, _) in served.filter(|(r, home)| r.status == "current" && **home) {
        let Some((record, at)) = retired.get_key_value(&key(r)) else {
            continue;
        };
        let notes: Vec<i64> = crate::dream::lessons::entry_ids(&r.provenance).collect();
        let there = crate::txn::with_client(client, |c| async move {
            crate::forget_tools::still_in_bank(c, &notes).await
        })
        .await?;
        if !there.is_empty() {
            out.insert(record.clone(), at.next_up());
        }
    }
    Ok(out)
}

/// `sync_lesson_slots` (`storage/sync.py:438-450`): the dirty slots' records
/// (in record order) rewritten in one transaction (`_replace_slot_rows`:
/// DELETE the slots' rows, then one INSERT per row), each row's subject and
/// `about` object linked to their graph entities (`_link_entity_ids`).
/// Returns what it wrote, for [`LessonStore::mark_saved`]; `inserted` as in
/// `cortex_sync::sync_slots`.
pub async fn sync_slot_rows(
    db: &Client,
    store: &LessonStore,
    inserted: &mut Vec<(SlotKey, i64)>,
) -> Result<Saved> {
    let slots = store.dirty_slots.clone();
    if slots.is_empty() {
        return Ok(Saved::default());
    }
    let rows = slot_records(store, &slots);
    // `_link_entity_ids` runs before the transaction, a lookup per row.
    let mut links = Vec::with_capacity(rows.len());
    for r in &rows {
        let subject = entity_id(db, &r.entity).await?;
        let object = match r.about.as_deref() {
            Some(about) if !about.is_empty() => entity_id(db, about).await?,
            _ => None,
        };
        links.push((subject, object));
    }
    crate::txn::run(db, |c| {
        let (rows, links) = (&rows, &links);
        async move { write_slot_rows(c, store, slots, rows, links, inserted).await }
    })
    .await
}

/// `sync_lesson_slots` inside a transaction the caller holds (the curation
/// restore's `slot_curation_transaction`): the same entity lookups and the
/// same rewrite, on the borrowed client. Returns what it wrote.
pub async fn sync_slot_rows_in(c: &Client, store: &LessonStore) -> Result<Saved> {
    let slots = store.dirty_slots.clone();
    if slots.is_empty() {
        return Ok(Saved::default());
    }
    let rows = slot_records(store, &slots);
    let mut links = Vec::with_capacity(rows.len());
    for r in &rows {
        let subject = entity_id_in(c, &r.entity).await?;
        let object = match r.about.as_deref() {
            Some(about) if !about.is_empty() => entity_id_in(c, about).await?,
            _ => None,
        };
        links.push((subject, object));
    }
    write_slot_rows(c, store, slots, &rows, &links, &mut Vec::new()).await
}

/// The dirty slots' records, in record order.
fn slot_records<'s>(store: &'s LessonStore, slots: &BTreeSet<SlotKey>) -> Vec<&'s LessonRecord> {
    store
        .records
        .iter()
        .filter(|r| slots.contains(&r.key))
        .collect()
}

/// `_replace_slot_rows` for `lessons`, on a client inside a transaction:
/// the slots' rows deleted by id (`stored_rows::clear`), then `rows`
/// inserted.
async fn write_slot_rows(
    c: &Client,
    store: &LessonStore,
    slots: BTreeSet<SlotKey>,
    rows: &[&LessonRecord],
    links: &[(Option<i64>, Option<i64>)],
    inserted: &mut Vec<(SlotKey, i64)>,
) -> Result<Saved> {
    let live = |s: &BTreeSet<SlotKey>| {
        store
            .current_records()
            .filter(|r| s.contains(&r.key))
            .map(|r| Live {
                id: 0,
                slot: r.key.clone(),
                status: r.status.clone(),
                kind: String::new(),
                value_norm: None,
            })
            .collect()
    };
    let dirty = &store.dirty_slots;
    let former = clear(c, Table::Lessons, &store.rows, &slots, dirty, live).await?;
    carry_lineage(c, store, &former).await?;
    for (r, (subject, object)) in rows.iter().zip(links.iter()) {
        let embedding: Option<Vec<f32>> = r.embedding.as_deref().map(<[f32]>::to_vec);
        let version = if r.version == 0 { 1 } else { r.version };
        let origin = r.origin.as_deref().filter(|o| !o.is_empty());
        let row = c
            .query_one(
                "INSERT INTO lessons (entity, attribute, entity_norm, attribute_norm, value, \
                     about, polarity, outcome, status, confidence, origin, support, provenance, \
                     asserted_at, last_confirmed, supersedes_value, superseded_by_value, \
                     superseded_at, embedding, entity_id, object_entity_id, tx_time, \
                     valid_time, hlc_phys, hlc_logical, writer_id, session_id, version) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::float8, $11, $12, $13, \
                     $14, $15, $16, $17, $18, $19::real[]::vector, $20, $21, $22, $23, $24, \
                     $25, $26, $27, $28) RETURNING id",
                &[
                    &r.entity,
                    &r.attribute,
                    &norm_key(&r.entity),
                    &norm_key(&r.attribute),
                    &r.value,
                    &r.about,
                    &r.polarity,
                    &r.outcome,
                    &r.status,
                    &r.confidence,
                    &origin,
                    &json!(sorted_set(&r.support)),
                    &json!(sorted_set(&r.provenance)),
                    &r.asserted_at,
                    &r.last_confirmed,
                    &r.supersedes_value,
                    &r.superseded_by_value,
                    &r.superseded_at,
                    &embedding,
                    subject,
                    object,
                    &r.tx_time,
                    &r.valid_time,
                    &r.hlc_phys,
                    &r.hlc_logical,
                    &r.writer_id,
                    &r.session_id,
                    &version,
                ],
            )
            .await?;
        inserted.push((r.key.clone(), row.get(0)));
    }
    Ok(Saved {
        slots,
        rows: inserted.clone(),
    })
}

/// The lineage of the lessons whose rows a save gives today's name (#2488),
/// in its transaction. A lesson's trusted notes are in `store_decisions`,
/// under the name its row had when the dream learned it. Both readers look
/// there by the row's stored name (`forget_tools::retire_lessons_for_entries`,
/// `dream::lessons::lineage_sources`), so a renamed row would lose them, and
/// the lesson would outlive its notes. `former` names each renamed slot and a
/// name its rows had (`stored_rows::clear`).
///
/// Each record of the slot with lineage under a former name, for the same
/// text and assertion time as the readers match it, gets one row under
/// today's name; the old rows stay as history. Two lessons may share the
/// former name: the version that gave it kept them as one slot, so text and
/// time tell them apart. A record without lineage gets none, and no forget
/// retires it, as before.
///
/// The row also names the notes the record itself names. An earlier version
/// looked under today's name for the lineage of an older row, found none, and
/// then recorded none for a note that confirmed the lesson. Without that
/// note, forgetting the first one would retire a lesson the second supports.
///
/// The row is as old as the lineage it repeats: `restore_slot` goes by a
/// slot's newest decision, whatever its action, and must still find the
/// retirement there.
async fn carry_lineage(
    c: &Client,
    store: &LessonStore,
    former: &BTreeSet<(SlotKey, SlotKey)>,
) -> Result<()> {
    use crate::dream::lessons::{audited_sources, entry_ids};
    let slots: BTreeSet<&SlotKey> = former.iter().map(|(slot, _)| slot).collect();
    for slot in slots {
        let names = former.iter().filter(|(s, _)| s == slot).map(|(_, n)| n);
        let (entities, attributes): (Vec<&str>, Vec<&str>) =
            names.map(|n| (n.0.as_str(), n.1.as_str())).unzip();
        let audits = c
            .query(
                "SELECT record, decided_at FROM store_decisions \
                 WHERE store = 'lesson' AND action = 'lineage' \
                 AND decided_by = 'lesson_synthesis' AND reason = 'verified_dependencies' \
                 AND (entity_norm, attribute_norm) IN \
                 (SELECT * FROM unnest($1::text[], $2::text[]))",
                &[&entities, &attributes],
            )
            .await?;
        let mut done: HashSet<(&str, u64)> = HashSet::new();
        for r in store.records.iter().filter(|r| r.key == *slot) {
            if !done.insert((&r.value, r.asserted_at.to_bits())) {
                continue;
            }
            let mut notes = BTreeSet::new();
            let mut oldest = f64::INFINITY;
            for a in &audits {
                let found = audited_sources(a.get(0), &r.value, r.asserted_at);
                if !found.is_empty() {
                    notes.extend(found);
                    oldest = oldest.min(a.get(1));
                }
            }
            if notes.is_empty() {
                continue;
            }
            notes.extend(entry_ids(&r.provenance));
            crate::forget_tools::record_store_decision(
                c,
                "lesson",
                (&slot.0, &slot.1),
                "lineage",
                Some("lesson_synthesis"),
                Some("verified_dependencies"),
                &json!({"lesson": r.value, "asserted_at": r.asserted_at,
                        "source_entry_ids": notes}),
                oldest,
            )
            .await?;
        }
    }
    Ok(())
}

/// `norm_name(name)` as `find_entity` sends it. psycopg refuses a
/// parameter holding a reply's lone surrogate (a lesson whose `about` skipped
/// the graph link as junk or a compound still reaches this lookup):
/// `str(exc)` of its `UnicodeEncodeError`, the position counted within the
/// normalized name, fails the sync.
fn lookup_name(name: &str) -> Result<String> {
    let n = crate::storage::graph::norm_name(name);
    if crate::mutants::active("mcp-dream-stage-lessons-about-unchecked") {
        return Ok(n);
    }
    match crate::dream::extractor::encode_error(&[&n]) {
        Some(e) => Err(anyhow::anyhow!(e)),
        None => Ok(n),
    }
}

/// `storage.find_entity(norm_name(name))["id"]`, or none.
async fn entity_id(db: &Client, name: &str) -> Result<Option<i64>> {
    let n = lookup_name(name)?;
    let found = crate::storage::graph::find_entity(db, &n).await?;
    Ok(found.get("id").and_then(Value::as_i64))
}

/// `entity_id` on a client inside a transaction the caller holds.
async fn entity_id_in(c: &Client, name: &str) -> Result<Option<i64>> {
    let n = lookup_name(name)?;
    let found = crate::storage::graph::find_entity_body(c, &n).await?;
    Ok(found.get("id").and_then(Value::as_i64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_purges_old_retired_lessons_and_marks_their_slot() {
        let now = 1000.0 * 86400.0;
        let retired = |task: &str, days_ago: f64| {
            let mut r = rec(task, "approach", "retired");
            r.superseded_at = Some(now - days_ago * 86400.0);
            r
        };
        let mut store = LessonStore {
            records: vec![
                retired("deploy", 400.0),
                retired("deploy", 300.0),
                rec("deploy", "approach", "current"),
            ],
            ..Default::default()
        };
        assert_eq!(store.compact(1, 30.0, now), 1);
        assert_eq!(store.records.len(), 2);
        assert_eq!(store.records[0].superseded_at, Some(now - 300.0 * 86400.0));
        assert_eq!(store.dirty_slots.len(), 1);
    }

    fn rec(task: &str, aspect: &str, status: &str) -> LessonRecord {
        LessonRecord {
            entity: task.into(),
            attribute: aspect.into(),
            value: "do the thing".into(),
            about: None,
            polarity: "+".into(),
            outcome: "success".into(),
            confidence: 0.7,
            status: status.into(),
            origin: None,
            support: vec!["b".into(), "a".into(), "a".into()],
            provenance: vec!["ep:2".into(), "ep:1".into()],
            asserted_at: 10.0,
            last_confirmed: 11.0,
            supersedes_value: None,
            superseded_by_value: None,
            superseded_at: None,
            embedding: None,
            tx_time: None,
            valid_time: None,
            hlc_phys: None,
            hlc_logical: None,
            writer_id: None,
            session_id: None,
            version: 1,
            key: slot_key(task, aspect),
            unit: None,
        }
    }

    #[test]
    fn lookups_refuse_a_lone_surrogate_at_its_normalized_position() {
        let lone = char::from_u32(crate::mcp::py_loads::LONE_SURROGATE_BASE + 0x3d).unwrap();
        let e = lookup_name(&format!("redis  +  kafka{lone}")).unwrap_err();
        assert_eq!(
            e.to_string(),
            "'utf-8' codec can't encode character '\\ud83d' in position 13: \
             surrogates not allowed"
        );
        assert_eq!(lookup_name(" Redis Cache ").unwrap(), "redis-cache");
    }

    #[test]
    fn retire_takes_current_records_at_the_task_or_slot() {
        let mut s = LessonStore {
            records: vec![
                rec("Deploy Engine", "approach", "current"),
                rec("deploy-engine", "pitfall", "current"),
                rec("Deploy Engine", "approach", "superseded"),
                rec("Other", "approach", "current"),
            ],
            ..Default::default()
        };
        assert_eq!(s.retire("deploy engine", Some("Approach"), 5.0), vec![0]);
        assert_eq!(s.retire("DEPLOY ENGINE", None, 6.0), vec![1]);
        assert_eq!(s.records[1].superseded_at, Some(6.0));
        assert_eq!(s.records[2].status, "superseded");
        assert_eq!(s.dirty_slots.len(), 2);
    }

    #[test]
    fn audit_snapshot_sorts_sets() {
        let v = rec("t", "a", "retired").audit_snapshot();
        assert_eq!(v["support"], json!(["a", "b"]));
        assert_eq!(v["provenance"], json!(["ep:1", "ep:2"]));
        assert_eq!(v["confidence"], json!(0.7));
    }

    #[test]
    fn restore_brings_back_the_newest_retired_record_of_each_dead_slot() {
        let at = |task: &str, aspect: &str, status: &str, sup: Option<f64>, asserted: f64| {
            let mut r = rec(task, aspect, status);
            r.superseded_at = sup;
            r.asserted_at = asserted;
            r
        };
        let mut s = LessonStore {
            records: vec![
                at("Deploy", "pitfall", "retired", Some(5.0), 1.0),
                at("Deploy", "approach", "retired", Some(5.0), 1.0),
                // Same superseded_at: the later assertion wins.
                at("Deploy", "approach", "retired", Some(5.0), 2.0),
                // An equal pair keeps the earlier record.
                at("Deploy", "pitfall", "retired", Some(5.0), 1.0),
                // A live slot is never restored.
                at("Deploy", "tool", "retired", Some(9.0), 1.0),
                at("Deploy", "tool", "current", None, 3.0),
                at("Deploy", "approach", "superseded", Some(8.0), 1.0),
                at("Other", "approach", "retired", Some(5.0), 1.0),
            ],
            ..Default::default()
        };
        assert_eq!(s.restore_picks("deploy", Some("Approach")), vec![2]);
        assert_eq!(s.restore("DEPLOY", None), vec![0, 2]);
        assert_eq!(s.records[2].status, "current");
        assert_eq!(s.records[2].superseded_at, None);
        assert_eq!(s.records[4].status, "retired");
        assert_eq!(s.dirty_slots.len(), 2);
        // Restored slots are live now: nothing more to restore.
        assert!(s.restore("deploy", None).is_empty());
    }

    /// Expected values: Python's `LessonStore.write_fact` on the same calls.
    #[test]
    fn write_fact_inserts_supersedes_and_refuses_an_older_stamp() {
        let mut s = LessonStore::default();
        let w = |now: f64, hlc: (i64, i64), prov: &'static [String]| LessonWrite {
            about: None,
            outcome: "success",
            polarity: "+",
            confidence: 0.6,
            origin: Some("agent"),
            provenance: prov,
            support: &[],
            now,
            hlc: Some(hlc),
            valid_time: None,
            writer_id: None,
            session_id: None,
        };
        let first = LessonWrite {
            about: Some("pipe"),
            ..w(10.0, (5, 0), &[])
        };
        assert_eq!(
            s.write_fact("Deploy", "Approach", "Use the pipeline.", None, &first)
                .0,
            "inserted"
        );
        let undo = s.slot_undo("deploy", "approach");
        let second = LessonWrite {
            about: Some(""),
            outcome: "weird",
            polarity: "-",
            confidence: 0.9,
            ..w(20.0, (6, 0), &[])
        };
        let (action, i) = s.write_fact("deploy", "approach", "use the  pipeline", None, &second);
        assert_eq!(action, "superseded");
        let r = &s.records[i];
        assert_eq!(
            (r.confidence, r.outcome.as_str(), r.polarity.as_str()),
            (0.9, "success", "-")
        );
        assert_eq!(
            (r.tx_time, r.valid_time, r.about.as_deref()),
            (Some(20.0), Some(20.0), Some(""))
        );
        assert_eq!(s.records[0].status, "superseded");
        assert_eq!(
            s.records[0].superseded_by_value.as_deref(),
            Some("use the  pipeline")
        );
        assert_eq!(
            s.write_fact(
                "deploy",
                "approach",
                "new lesson",
                None,
                &w(30.0, (4, 0), &[])
            )
            .0,
            "stale"
        );
        // The undo puts back the slot as it was before the supersede.
        s.undo(undo);
        assert_eq!(s.records.len(), 1);
        assert_eq!(s.records[0].status, "current");
        let confirm = LessonWrite {
            about: Some("pipeline"),
            confidence: 0.3,
            ..w(40.0, (7, 1), &[])
        };
        let (action, i) = s.write_fact("DEPLOY", "approach", "Use the pipeline.", None, &confirm);
        assert_eq!(action, "confirmed");
        let r = &s.records[i];
        assert_eq!(
            (r.confidence, r.last_confirmed, r.asserted_at),
            (0.6, 40.0, 10.0)
        );
        assert_eq!(
            (r.about.as_deref(), r.hlc_logical),
            (Some("pipeline"), Some(1))
        );
    }

    /// Issue #2269: `lineage:attributed` says every source of a batch
    /// lesson named its episode. A confirming write keeps it only when both
    /// the stored record and the write carry it, so a lesson written before
    /// the marker existed, a non-batch lesson, or a batch with a source of
    /// unknown project never gains it from a later attributed batch.
    #[test]
    fn a_confirming_write_keeps_the_attribution_only_when_both_sides_have_it() {
        let toks = |t: &[&str]| -> Vec<String> { t.iter().map(|x| x.to_string()).collect() };
        let attributed = toks(&[
            "episode:a",
            "lineage:attributed",
            "lineage:batch",
            "signal:1",
        ]);
        let unattributed = toks(&["episode:a", "lineage:batch", "signal:2", "signal:3"]);
        let single = toks(&["signal:4"]);
        fn write(prov: &[String], now: f64) -> LessonWrite<'_> {
            LessonWrite {
                about: None,
                outcome: "success",
                polarity: "+",
                confidence: 0.6,
                origin: Some("agent"),
                provenance: prov,
                support: &[],
                now,
                hlc: Some((now as i64, 0)),
                valid_time: None,
                writer_id: None,
                session_id: None,
            }
        }
        let merged = |first: &[String], second: &[String]| -> Vec<String> {
            let mut s = LessonStore::default();
            s.write_fact(
                "Deploy",
                "approach",
                "Use the pipeline.",
                None,
                &write(first, 1.0),
            );
            let (action, i) = s.write_fact(
                "Deploy",
                "approach",
                "Use the pipeline.",
                None,
                &write(second, 2.0),
            );
            assert_eq!(action, "confirmed");
            s.records[i].provenance.clone()
        };
        let has = |p: &[String]| p.iter().any(|t| t == "lineage:attributed");
        assert!(has(&merged(&attributed, &attributed)));
        // A stored lesson from before the marker (or a batch with a source
        // of unknown project), confirmed by an attributed batch.
        assert!(!has(&merged(&unattributed, &attributed)));
        assert!(!has(&merged(&attributed, &unattributed)));
        // A non-batch lesson either way round.
        assert!(!has(&merged(&single, &attributed)));
        assert!(!has(&merged(&attributed, &single)));
        // The rest of the provenance still merges.
        assert_eq!(
            merged(&unattributed, &attributed),
            toks(&[
                "episode:a",
                "lineage:batch",
                "signal:1",
                "signal:2",
                "signal:3"
            ])
        );
    }
}
