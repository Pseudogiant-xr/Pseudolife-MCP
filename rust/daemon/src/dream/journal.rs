//! Save each dream write with the row needed to undo it. A refused
//! journal insert leaves neither a dirty resident slot nor a saved change.

use super::{
    CortexStore, NOTHING_STORED, Ready, Service, ToolError, encodable, gates, norm_key, norm_value,
    now,
};
use crate::stores::cortex::{SlotKey, slot_key};
use crate::stores::cortex_rollback::SlotCopy;

/// One `dream_run_slots` row (`add_dream_run_slot`, 3241-3262).
#[derive(Clone)]
pub(super) struct SlotRow {
    pub(super) seq: i32,
    pub(super) entity: String,
    pub(super) attribute: String,
    pub(super) kind: &'static str,
    pub(super) op: Option<String>,
    pub(super) prev_kind: Option<&'static str>,
    pub(super) prev: Option<(String, String, f64, Option<String>)>,
    pub(super) new_value: String,
    pub(super) action: String,
    pub(super) src_entry_id: Option<i64>,
    pub(super) chronicle_event_id: Option<i64>,
    /// Event rows journal `attribute_norm` "event", not `norm_key`.
    pub(super) attribute_norm: Option<String>,
    /// The write's own stamp, so that a write right after it is later than
    /// the row (`dream::undo_slot`); None: now.
    pub(super) at: Option<f64>,
}

/// A claim's journaled pre-image: `(prev_kind, prev)` of `SlotRow`.
type PreImage = (
    Option<&'static str>,
    Option<(String, String, f64, Option<String>)>,
);

/// The rollback pre-image of a claim's slot (fields, not the record): the
/// slot's kind, and the value, status, confidence and strongest tier of the
/// record the claim's write replaces or confirms (`op` is `add`, `remove`
/// or none for a scalar claim).
pub(super) fn pre_image(
    store: &CortexStore,
    ent: &str,
    attr: &str,
    op: Option<&str>,
    value: &str,
) -> PreImage {
    let cur = store.lookup(ent, attr);
    let members = store.members(ent, attr);
    let prev_kind = if cur.is_some() {
        Some("scalar")
    } else if !members.is_empty() {
        Some("set")
    } else {
        None
    };
    let prev_rec = if op.is_none() {
        cur
    } else {
        let want = norm_value(value);
        members
            .iter()
            .copied()
            .find(|m| norm_value(&m.value) == want)
            .or(if op == Some("add") { cur } else { None })
    };
    let prev = prev_rec.map(|r| {
        let mut best: Option<&String> = None;
        for s in &r.support {
            if best.is_none_or(|b| gates::tier_rank(s) > gates::tier_rank(b)) {
                best = Some(s);
            }
        }
        (
            r.value.clone(),
            r.status.clone(),
            r.confidence,
            best.cloned(),
        )
    });
    (prev_kind, prev)
}

pub(super) async fn add_run_slot(
    c: &tokio_postgres::Client,
    run_id: i64,
    row: &SlotRow,
) -> Result<(), tokio_postgres::Error> {
    let entity_norm = norm_key(&row.entity);
    let attribute_norm = row
        .attribute_norm
        .clone()
        .unwrap_or_else(|| norm_key(&row.attribute));
    let (pv, ps, pc, pp) = match &row.prev {
        Some((v, s, c, p)) => (Some(v.clone()), Some(s.clone()), Some(*c as f32), p.clone()),
        None => (None, None, None, None),
    };
    let at = row.at.unwrap_or_else(now);
    c.execute(
        "INSERT INTO dream_run_slots (run_id, seq, entity, attribute, entity_norm, \
             attribute_norm, kind, op, prev_kind, prev_value, prev_status, prev_confidence, \
             prev_support, new_value, action, src_entry_id, at, chronicle_event_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, \
             $17, $18)",
        &[
            &run_id,
            &row.seq,
            &row.entity,
            &row.attribute,
            &entity_norm,
            &attribute_norm,
            &row.kind,
            &row.op,
            &row.prev_kind,
            &pv,
            &ps,
            &pc,
            &pp,
            &row.new_value,
            &row.action,
            &row.src_entry_id,
            &at,
            &row.chronicle_event_id,
        ],
    )
    .await
    .map(drop)
}

/// A claim may first try to promote a contender and then fall back to an
/// ordinary write. Only the writer that actually changes the slot saves it.
#[derive(Clone)]
pub(crate) struct Journal {
    pub(super) run_id: i64,
    pub(super) inputs: Vec<i64>,
    pub(super) row: SlotRow,
}

impl Journal {
    /// The journal of a plain claim of run `run_id`, tied to no note.
    #[cfg(test)]
    pub(crate) fn of_claim(run_id: i64, entity: &str, attribute: &str, value: &str) -> Journal {
        let row = SlotRow {
            seq: 0,
            entity: entity.into(),
            attribute: attribute.into(),
            kind: "scalar",
            op: None,
            prev_kind: None,
            prev: None,
            new_value: value.into(),
            action: String::new(),
            src_entry_id: None,
            chronicle_event_id: None,
            attribute_norm: None,
            at: None,
        };
        Journal {
            run_id,
            inputs: Vec::new(),
            row,
        }
    }

    /// Notes the slot as the dream's write finds it: `store` is the private
    /// copy that the write changes and saves. Every journaled write of a fact
    /// calls this first, under the write lock it also saves under. An event
    /// does not: it copies nothing from memory.
    #[allow(clippy::result_large_err)]
    pub(crate) fn capture(&mut self, store: &CortexStore) -> Result<(), ToolError> {
        // The resident slot may lack what a lost COMMIT saved, and the copy
        // replaces the whole slot. The next call reads the bank again.
        if crate::txn::commit_outcome_unknown() {
            return Err(super::internal("a COMMIT went unanswered"));
        }
        let row = &mut self.row;
        (row.prev_kind, row.prev) = pre_image(
            store,
            &row.entity,
            &row.attribute,
            row.op.as_deref(),
            &row.new_value,
        );
        encodable(&[row.prev.as_ref().map_or("", |p| p.0.as_str())])?;
        Ok(())
    }

    pub(crate) fn written(mut self, action: &str, at: f64) -> Self {
        self.row.action = action.into();
        self.row.at = Some(at);
        self
    }

    pub(crate) async fn insert(&self, c: &tokio_postgres::Client) -> anyhow::Result<()> {
        // The writer checked before changing the slot copy and counts
        // forgotten inputs there. Under the same writer lock these must
        // still agree. On failure roll back the copy and retry the batch.
        use crate::stores::sources::EntryState;
        let states = crate::fact_set::read_entry_states(c, &self.inputs).await?;
        if self
            .inputs
            .iter()
            .any(|id| !states.get(id).copied().is_some_and(EntryState::dream_input))
        {
            anyhow::bail!("dream input changed during the write");
        }
        if !crate::mutants::active("mcp-dream-run-no-journal") {
            add_run_slot(c, self.run_id, &self.row).await?;
        }
        Ok(())
    }
}

/// The write lock for a write of a fact. A dream's has chosen from memory
/// before it gets here (where a claim goes), so it does not go on after a
/// re-read: [`Journal::capture`] fails it and the batch is tried again.
pub(crate) async fn write_lock<'a>(
    svc: &Service,
    ready: &'a Ready,
    journal: Option<&Journal>,
) -> Result<tokio::sync::MutexGuard<'a, crate::episodes::WriteState>, ToolError> {
    match journal {
        Some(_) => Ok(ready.write.lock().await),
        None => svc.write_lock(ready).await,
    }
}

pub(crate) struct Pending {
    key: SlotKey,
    copy: SlotCopy,
    journal: Journal,
}

impl Pending {
    /// Called under the same write lock as save. Direct writes keep their
    /// usual path. A dream sees the slot as it stands after embedding and
    /// waiting for the lock.
    #[allow(clippy::result_large_err)]
    pub(crate) fn apply<T>(
        ready: &Ready,
        journal: Option<&Journal>,
        change: impl FnOnce(&mut CortexStore) -> T,
    ) -> Result<(T, Option<Self>), ToolError> {
        let Some(mut journal) = journal.cloned() else {
            return Ok((ready.cortex.write(change), None));
        };
        let row = &journal.row;
        let key = slot_key(&row.entity, &row.attribute);
        let mut copy = ready.cortex.snapshot().slot_copy(&key);
        journal.capture(&copy.store)?;
        let result = change(&mut copy.store);
        Ok((result, Some(Self { key, copy, journal })))
    }

    /// A writer's record index belongs to its private copy until publication.
    pub(crate) fn resident_index(pending: &Option<Self>, ready: &Ready, i: usize) -> usize {
        pending.as_ref().map_or(i, |p| {
            p.copy
                .resident_index(i, ready.cortex.snapshot().records.len())
        })
    }

    pub(crate) async fn save(
        pending: Option<Self>,
        svc: &Service,
        ready: &Ready,
        action: &str,
        at: f64,
    ) -> Result<(), ToolError> {
        let Some(Self {
            key,
            mut copy,
            journal,
        }) = pending
        else {
            return crate::fact_set::save_cortex(svc, ready).await;
        };
        let write = !NOTHING_STORED.contains(&action)
            && action != crate::stores::cortex_members::CONFIRM_MISSED;
        if !write && !copy.store.meta_dirty {
            return Ok(());
        }
        // The audit log is saved whole. What another call could not save goes
        // first, or a stop now would leave its audit row without its value.
        crate::fact_set::save_cortex(svc, ready).await?;
        let journal = write.then(|| journal.written(action, at));
        crate::fact_set::save_copy(svc, ready, &mut copy, journal).await?;
        ready.cortex.write(|s| s.publish_slot(&key, copy));
        Ok(())
    }
}
