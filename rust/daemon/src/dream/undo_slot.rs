//! One slot's share of a dream's undo (`dream::rollback`), worked on a copy.
//!
//! [`SlotUndo`] holds a [`CortexStore`] with this one slot's records and
//! replays the run's journal rows for the slot, newest first, on it. It
//! reads and writes nothing else, so the caller can hold the write lock
//! from the copy to the publication, save the result and the run's progress
//! in one transaction, and throw the copy away when that fails (#2721).
//!
//! What came after the dream stays. A row is reversed only while the slot
//! still holds what the row wrote, and only while nobody else has written
//! that same value ([`SlotUndo::somebody_elses`]). Whether they have is read
//! from the record alone, never from another run's journal or from history,
//! which the retention prune and compaction may have taken: a value the
//! undo puts back keeps the note names it had and since when it was said
//! ([`Standing`]), so undoing a newer dream leaves nothing that looks like a
//! later write.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::labels::Resolved;
use crate::stores::cortex::{CortexRecord, CortexStore, SlotKey, slot_key};
use crate::stores::cortex_members::MemberWrite;
use crate::stores::cortex_write::{FactWrite, by_hand, norm_support, norm_value, said_by_hand};
use crate::stores::sources::{self, EntryState, Settled, Source};

/// `_DIRECT_TIERS` (`cortex.py:210`).
const DIRECT_TIERS: [&str; 2] = ["user", "action"];

/// `_TIER_RANK` (`cortex.py:254`).
fn tier_rank(t: &str) -> Option<i32> {
    match t {
        "user" => Some(3),
        "action" => Some(2),
        "agent" => Some(1),
        "assistant" => Some(0),
        _ => None,
    }
}

/// One `dream_run_slots` journal row.
#[derive(Clone)]
pub(super) struct Slot {
    pub seq: i32,
    pub entity: String,
    pub attribute: String,
    pub kind: String,
    pub prev_kind: Option<String>,
    pub prev_value: Option<String>,
    pub prev_status: Option<String>,
    pub prev_confidence: Option<f64>,
    pub prev_support: Option<String>,
    pub new_value: Option<String>,
    pub action: String,
    pub at: f64,
    pub chronicle_event_id: Option<i64>,
}

impl Slot {
    pub fn key(&self) -> SlotKey {
        slot_key(&self.entity, &self.attribute)
    }

    fn prev(&self) -> &str {
        self.prev_value.as_deref().unwrap_or("")
    }

    fn written(&self) -> &str {
        self.new_value.as_deref().unwrap_or("")
    }

    /// `row["prev_support"] or "agent"`.
    fn prev_support_or_agent(&self) -> String {
        self.prev_support
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "agent".into())
    }

    /// `float(row["prev_confidence"] or 0.55)`.
    fn prev_confidence_or(&self) -> f64 {
        self.prev_confidence.filter(|c| *c != 0.0).unwrap_or(0.55)
    }
}

/// Somebody has since put another value here.
const CHANGED_LATER: &str = "skipped:superseded_by_later";
/// The slot still holds the dream's value, and not only the dream says so.
const WRITTEN_ELSEWHERE: &str = "skipped:also_written_elsewhere";
/// Somebody has since deleted the slot.
const DELETED_LATER: &str = "skipped:deleted_later";
/// A later direct removal explains why the empty slot stays empty.
pub(super) const REMOVED_BY_HAND: &str = "skipped:removed_by_hand";
/// What the row wrote is no longer here.
const ALREADY_GONE: &str = "skipped:already_gone";
const REVERTED: &str = "reverted";
/// The displaced value is not restored because every note it came from was
/// forgotten (#2387).
const SOURCE_FORGOTTEN: &str = "partial:source_forgotten";

/// What became of the contender the reversed write had settled.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Contender {
    None,
    Restored(String),
    /// Every note it came from was forgotten: left as it was (#2387).
    Declined,
}

/// The undone run's time.
pub(super) struct Window {
    pub started_at: f64,
    pub finished_at: Option<f64>,
    pub legacy: bool,
}

/// What a restored value keeps of the record it stands for, beside its
/// sources, labels and tiers: when it was said ([`said`]) and the names of
/// the notes that said it. Every other clock is the undo's own: the history
/// reads order by `asserted_at` and `tx_time`, and a fact last confirmed
/// before a note of the undone dream was corrected would be served as
/// derived from that note (`annotate_evidence_supersession`).
struct Standing {
    valid_time: f64,
    names: Vec<String>,
}

impl Standing {
    fn of(r: &CortexRecord) -> Standing {
        Standing {
            valid_time: said(r).unwrap_or(since(r)),
            names: names(r),
        }
    }

    /// Joins another record of the same value, whose place the restored one
    /// takes. One only dreams wrote says nothing about later writes.
    fn join(&mut self, r: &CortexRecord) {
        self.valid_time = said(r).map_or(self.valid_time, |at| at.max(self.valid_time));
        self.names.extend(names(r));
    }
}

/// Since when the record's value holds: its first write, also where an undo
/// has put it back since.
fn since(r: &CortexRecord) -> f64 {
    r.valid_time.filter(|t| *t != 0.0).unwrap_or(r.asserted_at)
}

/// Whether anything confirmed the record after `at`. An undo stamps what it
/// puts back as asserted and confirmed at once, which confirms nothing.
fn confirmed_since(r: &CortexRecord, at: f64) -> bool {
    r.last_confirmed > r.asserted_at && r.last_confirmed > at
}

/// When the user, an agent or a promoted note last said the record's value,
/// as far as it tells: the last confirm of a value from a promoted note may
/// have been theirs. None where only dreams wrote it.
fn said(r: &CortexRecord) -> Option<f64> {
    let since = since(r);
    let promoted = || {
        (!names(r).is_empty()).then(|| {
            if confirmed_since(r, since) {
                r.last_confirmed
            } else {
                since
            }
        })
    };
    said_by_hand(r).or_else(promoted)
}

/// The names of the notes promoted onto the record.
fn names(r: &CortexRecord) -> Vec<String> {
    let mut names = r.provenance.clone();
    names.retain(|p| sources::names_a_note(p));
    names
}

/// The stamps of what the undo writes.
pub(super) struct Stamp {
    pub now: f64,
    pub hlc: (i64, i64),
    pub writer_id: String,
    pub session_id: Option<String>,
    pub freshness_class: String,
}

/// `(support, dream marks)` recovered for the displaced record.
type Tiers = (BTreeSet<String>, BTreeSet<String>);

fn set_of(v: &[String]) -> BTreeSet<String> {
    v.iter().cloned().collect()
}

/// The first record of `recs` with the greatest `superseded_at or 0`
/// (Python's `max`, which keeps the first of equal maxima).
fn newest<'a>(recs: impl Iterator<Item = &'a CortexRecord>) -> Option<&'a CortexRecord> {
    let mut best: Option<&CortexRecord> = None;
    for r in recs {
        let at = r.superseded_at.unwrap_or(0.0);
        if best.is_none_or(|b| at > b.superseded_at.unwrap_or(0.0)) {
            best = Some(r);
        }
    }
    best
}

pub(super) struct SlotUndo<'a> {
    /// This slot's records alone (`CortexStore::slot_copy`).
    pub store: CortexStore,
    window: &'a Window,
    /// What the bank holds now of an entry a record names.
    state: &'a dyn Fn(i64) -> EntryState,
    /// Embeddings of previous values no record here still carries, by
    /// normalised value.
    vectors: &'a HashMap<String, Arc<[f32]>>,
    stamp: Stamp,
}

impl<'a> SlotUndo<'a> {
    pub fn new(
        store: CortexStore,
        window: &'a Window,
        state: &'a dyn Fn(i64) -> EntryState,
        vectors: &'a HashMap<String, Arc<[f32]>>,
        stamp: Stamp,
    ) -> SlotUndo<'a> {
        SlotUndo {
            store,
            window,
            state,
            vectors,
            stamp,
        }
    }

    fn rec(&self, i: usize) -> &CortexRecord {
        &self.store.records[i]
    }

    /// The slot's current scalar.
    fn scalar(&self, row: &Slot) -> Option<usize> {
        self.store
            .current
            .get(&row.key())
            .copied()
            .filter(|&i| self.rec(i).status == "current")
    }

    fn holds(&self, i: usize, value: &str) -> bool {
        norm_value(&self.rec(i).value) == norm_value(value)
    }

    /// The first current member holding `value`.
    fn member(&self, row: &Slot, value: &str) -> Option<usize> {
        let members = self.store.members.get(&row.key())?;
        members
            .iter()
            .copied()
            .find(|&i| self.rec(i).status == "current" && self.holds(i, value))
    }

    fn is_set(&self, row: &Slot) -> bool {
        self.store
            .members
            .get(&row.key())
            .is_some_and(|m| !m.is_empty())
    }

    /// The slot was deleted after the row's write: neither what it wrote nor
    /// what it replaced is left from then, live or history. Nothing but a
    /// deletion takes history a rollback can still need
    /// (`dream::rollback::replayable_windows`).
    fn deleted_since(&self, row: &Slot) -> bool {
        self.displaced(row).is_none()
            && !(0..self.store.records.len()).any(|i| {
                since(self.rec(i)) <= row.at
                    && (self.holds(i, row.written()) || self.holds(i, row.prev()))
            })
    }

    /// Record `i`, which holds the value `row` wrote, is not only the
    /// dream's: the user, an agent or a promoted note said it too. A value
    /// that holds since after the row is a new write. On the dream's own
    /// record every tool, REST and Console write leaves `hand`, and every
    /// promoted note its name. Marks the record may have had before (it was,
    /// or took over, a contender) count once anything confirmed it after the
    /// row: a dream's confirm cannot be told from theirs, so the value stays.
    fn somebody_elses(&self, i: usize, row: &Slot) -> bool {
        let r = self.rec(i);
        if since(r) > row.at {
            return true;
        }
        let promoted = row.action == "quarantine_promoted";
        // A write that parks its value settles no contender.
        let took_over = row.action != "contested" && self.took_over_a_hand_write(row);
        let confirmed_later = confirmed_since(r, row.at);
        (by_hand(r) && (confirmed_later || !(promoted || took_over)))
            || (!names(r).is_empty() && (confirmed_later || !promoted))
    }

    /// The row's write settled a contender that a tool, REST or Console
    /// write had parked, and took over its `hand`.
    fn took_over_a_hand_write(&self, row: &Slot) -> bool {
        let written = norm_value(row.written());
        self.store.records.iter().any(|c| {
            let at = c.superseded_at.unwrap_or(0.0);
            c.status == "superseded"
                && norm_value(&c.value) == written
                && norm_value(c.superseded_by_value.as_deref().unwrap_or("")) == written
                && self.window.started_at <= at
                && at <= row.at
                && by_hand(c)
        })
    }

    /// The records holding the row's previous value, of its previous kind
    /// or contested.
    fn same_value(&self, row: &Slot) -> Vec<&CortexRecord> {
        let kind = if row.prev_kind.as_deref() == Some("set") {
            "member"
        } else {
            "scalar"
        };
        let want = norm_value(row.prev());
        self.store
            .records
            .iter()
            .filter(|r| (r.kind == kind || r.status == "contested") && norm_value(&r.value) == want)
            .collect()
    }

    /// The record this run displaced from the row's previous value: the
    /// newest superseded or removed one in the run's window; None when
    /// audit history was compacted.
    fn displaced(&self, row: &Slot) -> Option<&CortexRecord> {
        let lo = self.window.started_at;
        let hi = self.window.finished_at.unwrap_or(self.stamp.now);
        let row_at = if row.at != 0.0 { row.at } else { hi };
        newest(self.same_value(row).into_iter().filter(|r| {
            let at = r.superseded_at.unwrap_or(0.0);
            matches!(r.status.as_str(), "superseded" | "removed")
                && lo <= at
                && at <= hi.min(row_at)
                && (r.status != "superseded"
                    || r.kind != "scalar"
                    || row.kind != "scalar"
                    || match &row.new_value {
                        Some(value) => {
                            norm_value(r.superseded_by_value.as_deref().unwrap_or(""))
                                == norm_value(value)
                        }
                        // Only the displacement at this very write can
                        // supply the sources of a surviving predecessor.
                        None => at == row.at,
                    })
        }))
    }

    /// The newest superseded record holding the previous value, whose
    /// stance and labels go back with it.
    fn superseded(
        &self,
        row: &Slot,
        only: impl Fn(&CortexRecord) -> bool,
    ) -> Option<&CortexRecord> {
        let want = norm_value(row.prev());
        newest(
            self.store
                .records
                .iter()
                .filter(|r| r.status == "superseded" && norm_value(&r.value) == want && only(r)),
        )
    }

    /// The source the restored value is written with (#2377): the
    /// displaced record's source tokens, carried as they were, joined by
    /// `also`; with its history compacted, an unknown source. Never the
    /// hand mark by itself: an undo is not a hand write.
    fn carried(&self, row: &Slot, also: &[String]) -> Settled {
        let mut tokens = self
            .displaced(row)
            .map(|r| sources::source_tokens(&r.provenance))
            .unwrap_or_default();
        for t in also {
            if !tokens.contains(t) {
                tokens.push(t.clone());
            }
        }
        sources::settle(Source::Carry(tokens), self.state)
    }

    /// The support and dream marks of the record this run displaced, with
    /// any direct backing that arrived since; None when audit history was
    /// compacted.
    fn prev_tiers(&self, row: &Slot) -> Option<Tiers> {
        let recs = self.same_value(row);
        let prev = self.displaced(row)?;
        let mut support = set_of(&prev.support);
        let mut marks: BTreeSet<String> = prev
            .provenance
            .iter()
            .filter(|p| p.starts_with("dream:"))
            .cloned()
            .collect();
        for rec in recs
            .iter()
            .filter(|r| matches!(r.status.as_str(), "current" | "contested"))
        {
            let carried: BTreeSet<String> = if rec.status == "contested" {
                rec.support
                    .iter()
                    .filter(|t| *t != "assistant")
                    .cloned()
                    .collect()
            } else {
                set_of(&rec.support)
            };
            let mut direct: BTreeSet<String> = support
                .iter()
                .filter(|t| !marks.contains(&format!("dream:{t}")))
                .cloned()
                .collect();
            direct.extend(
                carried
                    .iter()
                    .filter(|t| !rec.provenance.contains(&format!("dream:{t}")))
                    .cloned(),
            );
            support.extend(carried.iter().cloned());
            marks.extend(
                rec.provenance
                    .iter()
                    .filter(|p| p.starts_with("dream:"))
                    .cloned(),
            );
            for t in &direct {
                marks.remove(&format!("dream:{t}"));
            }
        }
        Some((support, marks))
    }

    /// Every direct tier now backing the restored value at `rec`, beside
    /// the tier the undo itself wrote it with (`own`).
    fn direct_backing(&self, row: &Slot, rec: usize, own: &str) -> BTreeSet<String> {
        let mut keep = BTreeSet::new();
        for (i, r) in self.store.records.iter().enumerate() {
            if !self.holds(i, row.prev()) {
                continue;
            }
            let direct = r.support.iter().filter(|t| {
                DIRECT_TIERS.contains(&t.as_str()) && !r.provenance.contains(&format!("dream:{t}"))
            });
            if i == rec {
                keep.extend(direct.filter(|t| *t != own).cloned());
            } else if matches!(r.status.as_str(), "current" | "contested")
                || (matches!(r.status.as_str(), "superseded" | "removed")
                    && r.superseded_at.unwrap_or(0.0) >= self.stamp.now)
            {
                keep.extend(direct.cloned());
            }
        }
        keep
    }

    /// Gives the restored record its earlier tiers and dream marks, and the
    /// direct backing found now on top of them.
    fn restore_tiers(&mut self, rec: usize, tiers: Option<&Tiers>, keep: &BTreeSet<String>) {
        let r = &mut self.store.records[rec];
        match tiers {
            Some((support, marks)) => {
                let dropped: HashSet<String> = keep.iter().map(|t| format!("dream:{t}")).collect();
                let mut prov: BTreeSet<String> = r
                    .provenance
                    .iter()
                    .filter(|p| !p.starts_with("dream:"))
                    .cloned()
                    .collect();
                prov.extend(marks.iter().filter(|m| !dropped.contains(*m)).cloned());
                r.support = support.union(keep).cloned().collect();
                r.provenance = prov.into_iter().collect();
            }
            None => {
                // Compacted history: the journal-tier write stands, and
                // the direct backing found now survives on top of it.
                r.support = set_of(&r.support).union(keep).cloned().collect();
                r.provenance
                    .retain(|p| !keep.iter().any(|t| *p == format!("dream:{t}")));
            }
        }
    }

    fn vector(&self, row: &Slot) -> Arc<[f32]> {
        let want = norm_value(row.prev());
        let of = |same: &dyn Fn(&str) -> bool| {
            let mut found = self.store.records.iter().filter(|r| same(&r.value));
            found.find_map(|r| r.embedding.clone())
        };
        // Two spellings of a value have their own vectors.
        of(&|v| v == row.prev())
            .or_else(|| of(&|v| norm_value(v) == want))
            .or_else(|| self.vectors.get(&want).cloned())
            .unwrap_or_else(|| Arc::from(Vec::new()))
    }

    /// Writes the row's previous value back over whatever is current, with
    /// its sources, stance, labels and tiers. The caller has checked that
    /// what is current is the dream's. `member`: the record the value lives
    /// on as in a list, removed just now (the conversion unwind); its
    /// sources, and what was said of it since, come with it.
    fn rewrite_prev(&mut self, row: &Slot, member: Option<&CortexRecord>) -> String {
        let tiers = self.prev_tiers(row);
        let also = member.map(|m| sources::source_tokens(&m.provenance));
        let standing = self.standing(row, member);
        let source = match self.carried(row, &also.unwrap_or_default()) {
            Settled::Write(s) => s,
            Settled::Forgotten(_) => {
                // Every note the displaced value came from was forgotten
                // (#2387): it is not restored, and the run's own value goes
                // as an insert's reversal takes it, so the slot ends as the
                // forget would have left it.
                if self
                    .scalar(row)
                    .is_some_and(|i| self.holds(i, row.written()))
                {
                    self.store
                        .retire_current(&row.entity, &row.attribute, self.stamp.now);
                }
                return SOURCE_FORGOTTEN.into();
            }
        };
        let stance = self
            .superseded(row, |r| r.stance.as_deref().is_some_and(|s| !s.is_empty()))
            .and_then(|r| r.stance.clone());
        let labels = self.superseded(row, |_| true);
        let authority = Resolved::Set(labels.and_then(|r| r.authority.clone()));
        let distortion = Resolved::Set(labels.and_then(|r| r.distortion_tolerance.clone()));
        let support = row.prev_support_or_agent();
        let slot_embedding = self
            .store
            .records
            .iter()
            .find_map(|r| r.slot_embedding.clone());
        // An entry somebody respelled keeps their spelling. One that only
        // stood beside the value in other capitals gives way to the value.
        let respelled = member.filter(|m| self.respelled(m));
        let w = FactWrite {
            entity: &row.entity,
            attribute: &row.attribute,
            value: respelled.map_or(row.prev(), |m| m.value.as_str()),
            raw: Default::default(),
            embedding: respelled
                .and_then(|m| m.embedding.clone())
                .unwrap_or_else(|| self.vector(row)),
            slot_embedding,
            confidence: row.prev_confidence_or(),
            support: norm_support(Some(&support)),
            now: self.stamp.now,
            hlc: self.stamp.hlc,
            writer_id: Some(self.stamp.writer_id.clone()),
            session_id: self.stamp.session_id.clone(),
            freshness_class: self.stamp.freshness_class.clone(),
            authority,
            distortion_tolerance: distortion,
            provenance: Vec::new(),
            source,
            stance,
            force_contend: false,
            dream: false,
            said_at: None,
            deliberate: false,
        };
        let cur = self.store.write_back(&w);
        self.stand(cur, standing);
        let keep = self.direct_backing(row, cur, &support);
        self.restore_tiers(cur, tiers.as_ref(), &keep);
        REVERTED.into()
    }

    /// Somebody gave the list entry `m` its spelling. The row of the old one
    /// says so also after an undo has written the entry again.
    fn respelled(&self, m: &CortexRecord) -> bool {
        let given = |r: &CortexRecord| r.respelled_to() == Some(m.value.as_str());
        m.respelled_from().is_some() || self.store.records.iter().any(given)
    }

    /// What the value the row displaced keeps, joined by `member` and by a
    /// contender that says the same; None when audit history was compacted.
    fn standing(&self, row: &Slot, member: Option<&CortexRecord>) -> Option<Standing> {
        let displaced = self.displaced(row)?;
        let mut standing = Standing::of(displaced);
        // The copy a conversion makes of the value says nothing new.
        let copy = |m: &CortexRecord| {
            m.asserted_at == displaced.asserted_at && m.last_confirmed == m.asserted_at
        };
        if let Some(m) = member
            && !copy(m)
        {
            standing.join(m);
        }
        for r in self.same_value(row) {
            if r.status == "contested" {
                standing.join(r);
            }
        }
        Some(standing)
    }

    /// Gives the restored record `rec` its [`Standing`].
    fn stand(&mut self, rec: usize, standing: Option<Standing>) {
        let Some(s) = standing else { return };
        let r = &mut self.store.records[rec];
        r.valid_time = Some(s.valid_time);
        for name in s.names {
            if !r.provenance.contains(&name) {
                r.provenance.push(name);
            }
        }
    }

    /// The previous value is back already, by somebody's later write at
    /// `cur`: that record stays as they wrote it, and only the tiers and
    /// sources the value had before the dream join it. The undo confirms it,
    /// as it does what it puts back itself ([`Standing`]): stamped anew, and
    /// when somebody last said it stays in `valid_time`.
    fn join_prev(&mut self, row: &Slot, cur: usize) -> String {
        let tiers = self.prev_tiers(row);
        let source = match self.carried(row, &[]) {
            Settled::Write(s) => s,
            Settled::Forgotten(_) => return SOURCE_FORGOTTEN.into(),
        };
        let keep = self.direct_backing(row, cur, "");
        let before = self.displaced(row).and_then(said_by_hand);
        let r = &mut self.store.records[cur];
        let words = [said(r), before].into_iter().flatten();
        let word = words.reduce(f64::max).unwrap_or(since(r));
        sources::merge(&mut r.provenance, &source);
        if by_hand(r) {
            r.valid_time = Some(word);
            r.asserted_at = self.stamp.now;
        }
        r.last_confirmed = self.stamp.now;
        self.restore_tiers(cur, tiers.as_ref(), &keep);
        self.store.dirty_slots.insert(row.key());
        REVERTED.into()
    }

    /// Parks again the contender the reversed write settled, in the run's
    /// window or this undo's. One whose notes were all forgotten is not
    /// parked again (#2387).
    fn restore_contender(&mut self, row: &Slot) -> Contender {
        if crate::mutants::active("mcp-dream-rollback-contender-lost") {
            return Contender::None;
        }
        let state = self.state;
        let live = |e: i64| state(e) == EntryState::Live;
        let eligible = |prov: &[String]| !sources::forgotten_only(prov, live);
        let now = self.stamp.now;
        for (since, until) in [
            (self.window.started_at, self.window.finished_at),
            (now, None),
        ] {
            match self.store.restore_settled_contender(
                &row.entity,
                &row.attribute,
                row.written(),
                since,
                until,
                now,
                &eligible,
            ) {
                Ok(Some(i)) => return Contender::Restored(self.rec(i).value.clone()),
                Ok(None) => {}
                Err(_) => return Contender::Declined,
            }
        }
        Contender::None
    }

    /// Why what a row confirmed or parked is not there.
    fn missing(&self, row: &Slot) -> &'static str {
        if self.scalar(row).is_some() || (row.kind != "member" && self.is_set(row)) {
            CHANGED_LATER
        } else if self.deleted_since(row) {
            DELETED_LATER
        } else {
            ALREADY_GONE
        }
    }

    /// Takes back a tier the dream's confirm had raised.
    fn restore_confirmed_tiers(&mut self, row: &Slot) -> String {
        let Some(prior) = row.prev_support.as_deref().and_then(tier_rank) else {
            return "skipped:confirmed".into();
        };
        let rec = if row.action == "confirmed" {
            self.scalar(row).filter(|&i| self.holds(i, row.prev()))
        } else {
            self.member(row, row.prev())
        };
        let Some(rec) = rec else {
            return self.missing(row).into();
        };
        let retained_set =
            row.action == "member_confirmed" && row.prev_kind.as_deref() == Some("scalar");
        let r = self.rec(rec);
        let raised: BTreeSet<String> = r
            .support
            .iter()
            .filter(|t| {
                tier_rank(t).unwrap_or(0) > prior && r.provenance.contains(&format!("dream:{t}"))
            })
            .cloned()
            .collect();
        let kept = raised.is_empty() || crate::mutants::active("mcp-dream-rollback-tiers-kept");
        if !kept {
            let r = &mut self.store.records[rec];
            r.support.retain(|t| !raised.contains(t));
            r.provenance
                .retain(|p| !raised.iter().any(|t| *p == format!("dream:{t}")));
            self.store.dirty_slots.insert(row.key());
        }
        match (retained_set, kept) {
            (true, _) => "partial:set_retained",
            (false, true) => "skipped:confirmed",
            (false, false) => REVERTED,
        }
        .into()
    }

    /// A value the dream put where none was.
    fn retire(&mut self, row: &Slot) -> String {
        match self.scalar(row) {
            None if self.is_set(row) => CHANGED_LATER.into(),
            None => ALREADY_GONE.into(),
            Some(i) if !self.holds(i, row.written()) => CHANGED_LATER.into(),
            Some(i) if self.somebody_elses(i, row) => WRITTEN_ELSEWHERE.into(),
            Some(_) => {
                self.store
                    .retire_current(&row.entity, &row.attribute, self.stamp.now);
                REVERTED.into()
            }
        }
    }

    fn removed_by_hand_since(&self, row: &Slot) -> bool {
        self.store
            .records
            .iter()
            .any(|r| r.removed_by_hand_at().is_some_and(|at| at > row.at))
    }

    /// A value the dream put in place of another.
    fn put_back(&mut self, row: &Slot) -> String {
        match self.scalar(row) {
            None if self.is_set(row) => CHANGED_LATER.into(),
            None if self.deleted_since(row) => DELETED_LATER.into(),
            None if self.removed_by_hand_since(row) => REMOVED_BY_HAND.into(),
            // A forget of the dream's note took its value.
            None => self.rewrite_prev(row, None),
            Some(i) if row.new_value.as_deref().is_some_and(|v| self.holds(i, v)) => {
                if self.somebody_elses(i, row) {
                    return WRITTEN_ELSEWHERE.into();
                }
                self.rewrite_prev(row, None)
            }
            Some(i) if self.holds(i, row.prev()) => self.join_prev(row, i),
            Some(_) => CHANGED_LATER.into(),
        }
    }

    fn unpark(&mut self, row: &Slot) -> String {
        let parked = self
            .store
            .contested
            .get(&row.key())
            .into_iter()
            .flatten()
            .copied()
            .find(|&i| self.rec(i).status == "contested");
        match parked {
            Some(i) if self.holds(i, row.written()) => {
                // Older than the run, or somebody else's as well.
                if since(self.rec(i)) < self.window.started_at || self.somebody_elses(i, row) {
                    return WRITTEN_ELSEWHERE.into();
                }
                self.store.resolve(
                    &row.entity,
                    &row.attribute,
                    false,
                    self.stamp.now,
                    "user",
                    None,
                    false,
                    None,
                    &Source::None,
                );
                REVERTED.into()
            }
            Some(_) => CHANGED_LATER.into(),
            // Somebody accepted it since, or it went with a newer row of the
            // run (parked twice, or parked and then promoted).
            None if self.current_holds(row) => WRITTEN_ELSEWHERE.into(),
            None => ALREADY_GONE.into(),
        }
    }

    fn current_holds(&self, row: &Slot) -> bool {
        self.scalar(row)
            .is_some_and(|i| self.holds(i, row.written()))
            || self.member(row, row.written()).is_some()
    }

    /// A member the dream added, and the list it may have made of a single
    /// value: with that value the only member left, it is a single value
    /// again, with the member's sources too, so one that backed it since
    /// (a hand confirm) keeps it (#2377).
    fn remove_added(&mut self, row: &Slot) -> String {
        let (e, a, now) = (&row.entity, &row.attribute, self.stamp.now);
        let converted = row.prev_kind.as_deref() == Some("scalar") && !row.prev().is_empty();
        // The list took the single value in. One set or confirmed since stays,
        // also when it has the same text (#2784). An older one only came back
        // under its old name and makes way for the value the dream took.
        let later = |i| {
            let r = self.rec(i);
            since(r) > row.at || confirmed_since(r, row.at)
        };
        if converted && self.scalar(row).is_some_and(later) {
            return CHANGED_LATER.into();
        }
        let mut outcome = REVERTED;
        match row.new_value.as_deref().and_then(|v| self.member(row, v)) {
            Some(i) if self.somebody_elses(i, row) => return WRITTEN_ELSEWHERE.into(),
            Some(_) => {
                self.store
                    .remove_member(e, a, row.written(), now, None, false);
            }
            None if self.scalar(row).is_some() => return CHANGED_LATER.into(),
            None => outcome = ALREADY_GONE,
        }
        if !converted {
            return outcome.into();
        }
        let members = self.store.members(e, a);
        let [only] = members[..] else {
            return "partial:set_retained".into();
        };
        if norm_value(&only.value) != norm_value(row.prev()) {
            return "partial:set_retained".into();
        }
        let only = CortexRecord::clone(only);
        self.store.remove_member(e, a, row.prev(), now, None, false);
        self.rewrite_prev(row, Some(&only))
    }

    /// A member the dream took from a list.
    fn add_removed(&mut self, row: &Slot) -> String {
        if self.scalar(row).is_some() {
            return CHANGED_LATER.into();
        }
        if let Some(i) = self.member(row, row.prev()) {
            return self.join_prev(row, i);
        }
        if self.deleted_since(row) {
            return DELETED_LATER.into();
        }
        let tiers = self.prev_tiers(row);
        let source = match self.carried(row, &[]) {
            Settled::Write(s) => s,
            // Every note it came from was forgotten (#2387).
            Settled::Forgotten(_) => return SOURCE_FORGOTTEN.into(),
        };
        let standing = self.standing(row, None);
        let support = row.prev_support_or_agent();
        let added = self.store.add_member(&MemberWrite {
            entity: &row.entity,
            attribute: &row.attribute,
            member: row.prev(),
            embedding: self.vector(row),
            confidence: row.prev_confidence_or(),
            now: self.stamp.now,
            hlc: self.stamp.hlc,
            writer_id: Some(self.stamp.writer_id.clone()),
            session_id: self.stamp.session_id.clone(),
            support: Some(support.clone()),
            provenance: Vec::new(),
            source,
            dream: false,
            said_at: None,
            deliberate: false,
            confirm_only: false,
        });
        // An assistant-origin member added back to a set that has since
        // gained a stronger one parks instead, and a full set takes none.
        if !matches!(added.action, "member_added" | "member_confirmed") {
            return "partial:member_not_restored".into();
        }
        if let Some(rec) = self.member(row, row.prev()) {
            self.stand(rec, standing);
            let keep = self.direct_backing(row, rec, &support);
            self.restore_tiers(rec, tiers.as_ref(), &keep);
        }
        REVERTED.into()
    }

    /// One journal row's reversal.
    pub fn reverse(&mut self, row: &Slot) -> (String, Contender) {
        let scalar = row.kind == "scalar";
        // An erased predecessor still has its status. Never pass a
        // missing value through the empty-string fallback to a writer.
        let erased = row.prev_status.is_some() && row.prev_value.is_none();
        let replacement =
            scalar && matches!(row.action.as_str(), "superseded" | "quarantine_promoted");
        let conversion = row.action == "member_added" && row.prev_kind.as_deref() == Some("scalar");
        if erased && row.action == "member_removed" {
            return (SOURCE_FORGOTTEN.into(), Contender::None);
        }
        if row.new_value.is_none() {
            if !(replacement || conversion) || row.prev_value.is_none() {
                return ("skipped:source_forgotten".into(), Contender::None);
            }
            if self.displaced(row).is_none() {
                return ("skipped:history_gone".into(), Contender::None);
            }
        }
        if erased && matches!(row.action.as_str(), "confirmed" | "member_confirmed") {
            return ("skipped:source_forgotten".into(), Contender::None);
        }
        // Compaction used to discard the history of runs behind a failed
        // dream. The journal alone cannot tell whether a forget took the
        // previous value's only source. Check before changing the slot.
        if self.window.legacy
            && row.prev_value.is_some()
            && (matches!(
                row.action.as_str(),
                "superseded" | "quarantine_promoted" | "member_removed"
            ) || (row.action == "member_added" && row.prev_kind.as_deref() == Some("scalar")))
            && self.displaced(row).is_none()
            && !self.deleted_since(row)
        {
            return ("skipped:history_gone".into(), Contender::None);
        }
        let (mut outcome, settles) = match row.action.as_str() {
            _ if erased && replacement => {
                if self.scalar(row).is_none() && self.removed_by_hand_since(row) {
                    return (REMOVED_BY_HAND.into(), Contender::None);
                }
                (self.retire(row), row.action == "superseded")
            }
            "contested" => (self.unpark(row), false),
            "confirmed" | "member_confirmed" => (self.restore_confirmed_tiers(row), false),
            "inserted" if scalar && row.prev_status.is_none() => (self.retire(row), true),
            "superseded" if scalar => (self.put_back(row), true),
            // The reversal of a two-man promotion restores the previous
            // current; one onto an empty slot reverses like an insert.
            "quarantine_promoted" if scalar && row.prev_status.is_none() => {
                (self.retire(row), false)
            }
            "quarantine_promoted" if scalar => (self.put_back(row), false),
            "member_added" if !scalar => (self.remove_added(row), true),
            "member_removed" if !scalar => (self.add_removed(row), false),
            _ => ("skipped:no_reversal".into(), false),
        };
        if erased && (replacement || conversion) && outcome == REVERTED {
            outcome = SOURCE_FORGOTTEN.into();
        }
        // What was left alone keeps its contender as it is.
        let left = outcome.starts_with("skipped:") && outcome != ALREADY_GONE;
        let contender = if settles && !left && row.new_value.is_some() {
            self.restore_contender(row)
        } else {
            Contender::None
        };
        (outcome, contender)
    }
}

#[cfg(test)]
#[path = "undo_slot_tests.rs"]
mod tests;
