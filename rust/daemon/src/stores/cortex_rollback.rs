//! The cortex store's dream-rollback helpers (`memory/cortex.py`
//! `retire_current` 1137-1160, `restore_settled_contender` 1363-1415): the
//! reverse of an `inserted` scalar write, the re-parking of a contender a
//! reverted write had settled, and one slot's copy and its publication.

use serde_json::Value;

use super::cortex::{CortexStore, SlotKey, norm_key};
use super::cortex_write::{LogAnchor, LogRow, SUPERSESSION_LOG_CAP, norm_value};

/// One slot's records in a store of their own, and where each came from.
pub(crate) struct SlotCopy {
    pub store: CortexStore,
    /// The resident index of each record copied, in order.
    at: Vec<usize>,
}

impl SlotCopy {
    /// The index a record in this copy has after publication. New records
    /// append in order after the existing resident records.
    pub(crate) fn resident_index(&self, i: usize, len: usize) -> usize {
        self.at
            .get(i)
            .copied()
            .unwrap_or_else(|| len + (i - self.at.len()))
    }
}

impl CortexStore {
    /// This slot alone, to be changed, saved and then published
    /// ([`CortexStore::publish_slot`]) under one hold of the write lock.
    pub(crate) fn slot_copy(&self, key: &SlotKey) -> SlotCopy {
        let at: Vec<usize> = (0..self.records.len())
            .filter(|&i| self.records[i].key == *key)
            .collect();
        let local = |i: &usize| at.iter().position(|a| a == i);
        let mut store = CortexStore {
            records: at.iter().map(|&i| self.records[i].clone()).collect(),
            protect_provenance: self.protect_provenance,
            supersede_confidence_margin: self.supersede_confidence_margin,
            reinforce_rate: self.reinforce_rate,
            ..CortexStore::default()
        };
        if let Some(i) = self.current.get(key).and_then(local) {
            store.current.insert(key.clone(), i);
        }
        for (from, to) in [
            (&self.members, &mut store.members),
            (&self.contested, &mut store.contested),
        ] {
            if let Some(list) = from.get(key) {
                to.insert(key.clone(), list.iter().filter_map(local).collect());
            }
        }
        SlotCopy { store, at }
    }

    /// The newest rows of the audit log with those of `copy` after them, as
    /// they are saved.
    pub(crate) fn log_with(&self, copy: &CortexStore) -> Value {
        let rows = self.supersession_log.iter().chain(&copy.supersession_log);
        let all = self.supersession_log.len() + copy.supersession_log.len();
        let newest = rows.skip(all.saturating_sub(SUPERSESSION_LOG_CAP));
        Value::Array(newest.cloned().collect())
    }

    /// Puts a changed [`SlotCopy`] back, once it is saved: the slot's
    /// records, indexes and audit rows ([`Self::log_with`]). No other slot
    /// is touched, nor the dream cursor, which moves without the write lock.
    pub(crate) fn publish_slot(&mut self, key: &SlotKey, copy: SlotCopy) {
        let SlotCopy { store, mut at } = copy;
        for (pos, rec) in store.records.into_iter().enumerate() {
            match at.get(pos) {
                Some(&i) => self.records[i] = rec,
                None => {
                    at.push(self.records.len());
                    self.records.push(rec);
                }
            }
        }
        match store.current.get(key) {
            Some(&pos) => self.current.insert(key.clone(), at[pos]),
            None => self.current.remove(key),
        };
        for (from, to) in [
            (&store.members, &mut self.members),
            (&store.contested, &mut self.contested),
        ] {
            match from.get(key).filter(|list| !list.is_empty()) {
                Some(list) => to.insert(key.clone(), list.iter().map(|&pos| at[pos]).collect()),
                None => to.remove(key),
            };
        }
        self.dirty_slots.remove(key);
        if !store.supersession_log.is_empty() {
            self.supersession_log.extend(store.supersession_log);
            let excess = self
                .supersession_log
                .len()
                .saturating_sub(SUPERSESSION_LOG_CAP);
            self.supersession_log.drain(..excess);
        }
    }

    /// `retire_current(entity, attribute, now=now)`: the slot's current
    /// scalar becomes `retired` (its row kept) so the slot reads absent
    /// again; None when it has no current scalar. Members are never touched.
    pub fn retire_current(&mut self, entity: &str, attribute: &str, now: f64) -> Option<usize> {
        let key = (norm_key(entity), norm_key(attribute));
        let i = *self.current.get(&key)?;
        if self.records[i].status != "current" || self.records[i].kind != "scalar" {
            return None;
        }
        let r = &mut self.records[i];
        r.status = "retired".into();
        r.superseded_at = Some(now);
        self.current.remove(&key);
        self.dirty_slots.insert(key);
        let anchor = LogAnchor::of(&self.records[i]);
        let row = LogRow {
            new_value: anchor.value.clone(),
            new_conf: anchor.confidence,
            t: now,
            decision: "retired",
            reason: "rollback",
            writer_id: None,
            session_id: None,
        };
        self.log_row(&anchor, &row);
        Some(i)
    }

    /// `restore_settled_contender(entity, attribute, value, since, until,
    /// now)`: re-park the contender a write of `value` inside `[since,
    /// until]` settled; None when there is nothing to restore (no such
    /// record, a contender already parked, or `value` current again at the
    /// slot, scalar or member). `Err(value)` when the record it would
    /// re-park fails `eligible` (its provenance), which leaves it as it is.
    #[allow(clippy::too_many_arguments)]
    pub fn restore_settled_contender(
        &mut self,
        entity: &str,
        attribute: &str,
        value: &str,
        since: f64,
        until: Option<f64>,
        now: f64,
        eligible: &dyn Fn(&[String]) -> bool,
    ) -> Result<Option<usize>, String> {
        let key = (norm_key(entity), norm_key(attribute));
        let want = norm_value(value);
        if self.active_contender(&key).is_some() {
            return Ok(None);
        }
        let cur = self
            .current
            .get(&key)
            .copied()
            .filter(|&i| self.records[i].status == "current");
        if cur.is_some_and(|i| norm_value(&self.records[i].value) == want) {
            return Ok(None);
        }
        if self
            .members(entity, attribute)
            .iter()
            .any(|m| norm_value(&m.value) == want)
        {
            return Ok(None);
        }
        let at_slot: Vec<usize> = (0..self.records.len())
            .filter(|&i| self.records[i].key == key && norm_value(&self.records[i].value) == want)
            .collect();
        let mut best: Option<usize> = None;
        for &i in &at_slot {
            let r = &self.records[i];
            let Some(at) = r.superseded_at else {
                continue;
            };
            let others = at_slot.iter().filter(|&&o| o != i);
            let beside: Vec<_> = others
                .map(|&o| &self.records[o])
                .filter(|o| o.asserted_at == at)
                .collect();
            // A single value that took the place of this very value, in
            // another spelling, shows that it was in force and not parked.
            let was_current = beside.iter().any(|by| {
                by.kind != "member"
                    && norm_value(by.supersedes_value.as_deref().unwrap_or("")) == want
            });
            let settled = r.status == "superseded"
                && norm_value(r.superseded_by_value.as_deref().unwrap_or("")) == want
                && at >= since
                && until.is_none_or(|u| at <= u)
                && !beside.is_empty()
                && !was_current;
            // `max(..., key=superseded_at)`: the first of equal maxima.
            if settled && best.is_none_or(|b| at > self.records[b].superseded_at.unwrap_or(0.0)) {
                best = Some(i);
            }
        }
        let Some(i) = best else {
            return Ok(None);
        };
        if !eligible(&self.records[i].provenance) {
            return Err(self.records[i].value.clone());
        }
        let r = &mut self.records[i];
        r.status = "contested".into();
        r.superseded_at = None;
        r.superseded_by_value = None;
        r.raw.remove("superseded_by_value");
        let list = self.contested.entry(key.clone()).or_default();
        if !list.contains(&i) {
            list.push(i);
            list.sort_unstable();
        }
        self.dirty_slots.insert(key);
        let (value, confidence) = (self.records[i].value.clone(), self.records[i].confidence);
        let anchor = LogAnchor::of(&self.records[cur.unwrap_or(i)]);
        let row = LogRow {
            new_value: value.into(),
            new_conf: confidence,
            t: now,
            decision: "contested",
            reason: "rollback_restored_contender",
            writer_id: None,
            session_id: None,
        };
        self.log_row(&anchor, &row);
        Ok(Some(i))
    }
}
