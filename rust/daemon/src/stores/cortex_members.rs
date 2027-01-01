//! The set-valued slot primitives (`memory/cortex.py`
//! `CortexStore.add_member` 754-1032, `_insert_member` 1034-1081,
//! `remove_member` 1083-1135).
//!
//! `memory_set_add` and `memory_set_remove` pass no support tier, no
//! provenance and never `dream`. The assistant-origin guards
//! (`support="assistant"`, `cortex.py:891` and `:995`), the conversion tier
//! guard (`:897`), the dream direct-write guard and tier mark (`dream=True`,
//! `:901`, `:1029`), provenance, and the removal refusal (`:1121-1128`) are
//! ported for the dream's member ops, which reach them through
//! `set_members::set_add` and `set_members::set_remove`.

use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::{Value, json};

use super::cortex::{CortexRecord, CortexStore, SlotKey, py_isspace, slot_key};
use super::cortex_write::{
    FactWrite, LogAnchor, LogRow, OLDER_NOTE, SaidAt, add_unique, by_hand, clean_prov,
    confirmed_at, direct_backed, mark_new_record, mark_tier, norm_support, norm_value, py_max,
    py_min, rank, said_after, union_prov,
};
use crate::labels::Resolved;

/// The most current members an add lists in `contained_members`.
pub const MAX_CONTAINED_MEMBERS: usize = 3;
/// The words `member_words` leaves out.
const ARTICLES: [&str; 3] = ["a", "an", "the"];
/// `MAX_CURRENT_MEMBERS` (`cortex.py:162`).
pub const MAX_CURRENT_MEMBERS: usize = 100;
/// The converted scalar's `superseded_by_value` (`cortex.py:939`).
const CONVERTED: &str = "(converted to set)";

/// `_AGGREGATE_VALUE_RE` (`cortex.py:122`). The `regex` crate's `\d` is
/// the Unicode decimal-digit class, as Python's is for a `str` pattern.
static AGGREGATE_VALUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[$€£]?[+-]?\d").expect("aggregate regex"));

/// `_is_aggregate_value` (`cortex.py:125`): a number-led value.
pub fn is_aggregate_value(value: &str) -> bool {
    AGGREGATE_VALUE.is_match(value.trim_matches(py_isspace))
}

/// The words of a member value for `contained_members`: the runs of
/// Unicode alphanumeric characters and `_` in its normalised value, without
/// the articles. Alphanumeric means Alphabetic or Numeric, so a combining
/// mark that is Other_Alphabetic (most vowel signs, such as Devanagari
/// U+093F or Thai U+0E34) stays inside its word, while any other combining
/// mark splits it: a decomposed Latin accent (U+0301), the Devanagari virama
/// (U+094D) and Thai tone marks (U+0E48) end the word, so "cafe\u{301}"
/// has the word "cafe" and "\u{915}\u{94D}\u{937}" has two words.
fn member_words(value: &str) -> BTreeSet<String> {
    norm_value(value)
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty() && !ARTICLES.contains(w))
        .map(str::to_string)
        .collect()
}

/// The action of a confirm-only add (`MemberWrite::confirm_only`) that
/// found no current member equal to its value: nothing was written. Only
/// the dream sets that flag and it consumes this action itself, so no tool
/// answer, REST route or CLI output carries it.
pub const CONFIRM_MISSED: &str = "member_confirm_missed";

/// One member add, as `service.set_add` hands it to `add_member`.
pub struct MemberWrite<'a> {
    pub entity: &'a str,
    pub attribute: &'a str,
    pub member: &'a str,
    pub embedding: Arc<[f32]>,
    pub confidence: f64,
    /// `time.time()` at the write.
    pub now: f64,
    pub hlc: (i64, i64),
    pub writer_id: Option<String>,
    pub session_id: Option<String>,
    /// `support` as passed (`set_add`'s `origin`): the guards read it
    /// normalised, but a new member row stores it verbatim
    /// (`_insert_member(..., support=support)`, `cortex.py:1028`).
    pub support: Option<String>,
    /// The incoming provenance as passed (`_clean_prov` runs at each use).
    pub provenance: Vec<String>,
    /// Who the add speaks for (#2377), as for [`FactWrite::source`].
    pub source: super::sources::Source,
    /// A dream member op.
    pub dream: bool,
    /// As for [`FactWrite::said_at`].
    pub said_at: Option<SaidAt>,
    /// `memory_set_add`'s own add, as for [`FactWrite::deliberate`]: the same
    /// member in other capitals takes the new spelling.
    pub deliberate: bool,
    /// Confirm an existing current member or write nothing: the dream's
    /// literal-gate exemption (#2352 A3) holds only while the member it
    /// matched is still current, and this is checked under the write lock.
    /// Never set by `memory_set_add` or the rollback.
    pub confirm_only: bool,
}

impl MemberWrite<'_> {
    /// `_norm_support(support)`.
    fn sup(&self) -> Option<&'static str> {
        norm_support(self.support.as_deref())
    }

    /// The write as `add_member` hands it to `_contend` and
    /// `_settle_matching_contender`: the normalised tier, the cleaned
    /// provenance, the `evergreen` default class, no stance, both labels
    /// inherited.
    fn as_fact(&self, slot_embedding: Option<Arc<[f32]>>) -> FactWrite<'_> {
        FactWrite {
            entity: self.entity,
            attribute: self.attribute,
            value: self.member,
            raw: Default::default(),
            embedding: self.embedding.clone(),
            slot_embedding,
            confidence: self.confidence,
            support: self.sup(),
            now: self.now,
            hlc: self.hlc,
            writer_id: self.writer_id.clone(),
            session_id: self.session_id.clone(),
            freshness_class: "evergreen".into(),
            authority: Resolved::Inherit,
            distortion_tolerance: Resolved::Inherit,
            provenance: clean_prov(&self.provenance),
            source: self.source.clone(),
            stance: None,
            force_contend: false,
            dream: self.dream,
            said_at: self.said_at,
            deliberate: self.deliberate,
        }
    }
}

/// `WriteResult` of a member write: the action and the record it names,
/// None for a record Python never stores (invalid, capped, not found), and
/// for `member_added` the values of the current members whose words contain
/// or are contained in the new one's (`contained_members`), which the
/// answer reports and nothing in the store reads. `replaced` is the old
/// spelling of a `member_respelled`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberOutcome {
    pub action: &'static str,
    pub record: Option<usize>,
    pub contained: Vec<String>,
    pub replaced: Option<String>,
}

fn outcome(action: &'static str, record: Option<usize>) -> MemberOutcome {
    MemberOutcome {
        action,
        record,
        contained: Vec::new(),
        replaced: None,
    }
}

/// The fields `_insert_member` (`cortex.py:1034`) gives a member row that
/// do not come from its arguments.
#[allow(clippy::too_many_arguments)]
fn member_record(
    entity: &str,
    attribute: &str,
    value: &str,
    polarity: &str,
    embedding: Option<Arc<[f32]>>,
    confidence: f64,
    t: f64,
    hlc: (i64, i64),
) -> CortexRecord {
    let mut rec = CortexRecord {
        id: 0,
        entity: entity.to_string(),
        attribute: attribute.to_string(),
        entity_norm: super::cortex::norm_key(entity),
        attribute_norm: super::cortex::norm_key(attribute),
        value: value.to_string(),
        raw: Default::default(),
        polarity: polarity.to_string(),
        status: "current".into(),
        confidence,
        origin_column: None,
        support: Vec::new(),
        provenance: Vec::new(),
        asserted_at: t,
        last_confirmed: t,
        supersedes_value: None,
        superseded_by_value: None,
        superseded_at: None,
        embedding,
        slot_embedding: None,
        entity_id: None,
        object_entity_id: None,
        freshness_class: "evergreen".into(),
        kind: "member".into(),
        value_norm: None,
        stance: None,
        authority: None,
        distortion_tolerance: None,
        tx_time: Some(t),
        valid_time: Some(t),
        hlc_phys: Some(hlc.0),
        hlc_logical: Some(hlc.1 as i32),
        writer_id: None,
        session_id: None,
        version: 1,
        key: (String::new(), String::new()),
        unit: None,
    };
    rec.refresh_derived();
    rec
}

impl CortexStore {
    /// Append a current member row and register it (`_insert_member`).
    fn push_member(&mut self, rec: CortexRecord) -> usize {
        let key = rec.key.clone();
        self.records.push(rec);
        let i = self.records.len() - 1;
        self.members.entry(key).or_default().push(i);
        i
    }

    /// The current member at `key` whose normalised value is `nv`.
    fn member_equal(&self, key: &SlotKey, nv: &str) -> Option<usize> {
        self.members.get(key)?.iter().copied().find(|&i| {
            self.records[i].status == "current" && norm_value(&self.records[i].value) == nv
        })
    }

    /// The single value `cur` is history now, and the member at `i` says the
    /// same: it takes over who said it, since when it holds and when it was
    /// last confirmed. It keeps its own spelling.
    fn join_member(&mut self, i: usize, cur: &CortexRecord) {
        let since = |r: &CortexRecord| r.valid_time.unwrap_or(r.asserted_at);
        let m = &mut self.records[i];
        m.valid_time = Some(py_min(since(m), since(cur)));
        m.last_confirmed = py_max(m.last_confirmed, cur.last_confirmed);
        m.confidence = py_max(m.confidence, cur.confidence);
        // An assistant corroboration never adds its tier, as in `confirm_member`.
        for tier in cur.support.iter().filter(|t| *t != "assistant") {
            mark_tier(m, tier, cur.provenance.contains(&format!("dream:{tier}")));
            add_unique(&mut m.support, tier);
        }
        union_prov(m, &cur.provenance);
        let source = super::sources::Source::Carry(cur.provenance.clone());
        super::sources::merge(&mut m.provenance, &source);
    }

    /// The one-way scalar-to-set conversion (`cortex.py:936-970`): the
    /// scalar is superseded and logged, the drops of a non-default class
    /// and of its labels are stamped on that log row, and the old value
    /// rides on as a member with its own support, provenance and clocks. A
    /// member equal to it takes it over instead: a bank the Python daemon wrote
    /// can hold both, and the unique index refuses a second one, and with it
    /// every later save.
    fn convert_to_set(&mut self, idx: usize, key: &SlotKey, w: &MemberWrite<'_>) {
        self.dirty_slots.insert(key.clone());
        {
            let cur = &mut self.records[idx];
            cur.status = "superseded".into();
            cur.superseded_at = Some(w.now);
            cur.superseded_by_value = Some(CONVERTED.into());
            cur.raw.remove("superseded_by_value");
        }
        self.current.remove(key);
        let cur = self.records[idx].clone();
        self.log_row(
            &LogAnchor::of(&cur),
            &LogRow {
                new_value: json!(w.member),
                new_conf: w.confidence,
                t: w.now,
                decision: "convert_to_set",
                reason: "member_add_to_scalar",
                writer_id: w.writer_id.as_deref(),
                session_id: w.session_id.as_deref(),
            },
        );
        if let Some(Value::Object(row)) = self.supersession_log.last_mut() {
            if !cur.freshness_class.is_empty() && cur.freshness_class != "evergreen" {
                row.insert("dropped_freshness_class".into(), json!(cur.freshness_class));
            }
            for (field, label) in [
                ("dropped_authority", &cur.authority),
                ("dropped_distortion_tolerance", &cur.distortion_tolerance),
            ] {
                if let Some(v) = label.as_ref().filter(|v| !v.is_empty()) {
                    row.insert(field.into(), json!(v));
                }
            }
        }
        if let Some(i) = self.member_equal(key, &norm_value(&cur.value)) {
            return self.join_member(i, &cur);
        }
        let mut rec = member_record(
            &cur.entity,
            &cur.attribute,
            &cur.value,
            &cur.polarity,
            cur.embedding.clone(),
            cur.confidence,
            cur.asserted_at,
            w.hlc,
        );
        rec.provenance = cur.provenance.clone();
        rec.support = cur.support.clone();
        rec.writer_id = cur.writer_id.clone();
        rec.session_id = cur.session_id.clone();
        // Since when the value holds, which a dream's undo reads: on one an
        // undo put back it is older than `asserted_at` (#2721).
        rec.valid_time = cur.valid_time.or(rec.valid_time);
        if by_hand(&cur) {
            // When somebody last said it, for a dream that reads an older note.
            rec.last_confirmed = cur.last_confirmed;
        }
        self.push_member(rec);
    }

    /// The guarded add equals the current scalar (`cortex.py:875-882`,
    /// `:915-923`): confirm it (last_confirmed, provenance, support and
    /// confidence; tx_time, hlc and writer are not advanced).
    fn confirm_scalar_by_member(&mut self, idx: usize, w: &MemberWrite<'_>) -> MemberOutcome {
        let conf = self.confirmed_confidence(self.records[idx].confidence, w.confidence);
        let cur = &mut self.records[idx];
        cur.last_confirmed = confirmed_at(cur, w.now, w.dream, w.said_at);
        union_prov(cur, &w.provenance);
        super::sources::merge(&mut cur.provenance, &w.source);
        if let Some(sup) = w.sup() {
            mark_tier(cur, sup, w.dream);
            add_unique(&mut cur.support, sup);
        }
        cur.confidence = conf;
        outcome("confirmed", Some(idx))
    }

    /// Confirm the current member at `i`: last_confirmed, provenance, the
    /// confirming tier (never an assistant's) and confidence.
    fn confirm_member(&mut self, key: &SlotKey, i: usize, w: &MemberWrite<'_>) -> MemberOutcome {
        self.dirty_slots.insert(key.clone());
        let sup = w.sup();
        let m = &mut self.records[i];
        m.last_confirmed = confirmed_at(m, w.now, w.dream, w.said_at);
        union_prov(m, &w.provenance);
        super::sources::merge(&mut m.provenance, &w.source);
        // The confirming tier accumulates; an assistant corroboration
        // never does.
        if let Some(sup) = sup.filter(|s| *s != "assistant") {
            mark_tier(m, sup, w.dream);
            add_unique(&mut m.support, sup);
        }
        m.confidence = py_min(1.0, py_max(m.confidence, w.confidence));
        outcome("member_confirmed", Some(i))
    }

    /// The member at `i` takes the spelling of a deliberate add. It stays the
    /// same member: since when it holds, who backed it and the number of
    /// members do not change. A `retired` row keeps the old spelling for the
    /// history: an undo looks for what a dream replaced among `superseded` and
    /// `removed` rows only. A value parked in any spelling of the member is
    /// settled.
    fn respell_member(&mut self, key: &SlotKey, i: usize, w: &MemberWrite<'_>) -> MemberOutcome {
        let mut past = self.records[i].clone();
        past.id = 0;
        past.status = "retired".into();
        past.superseded_at = Some(w.now);
        past.superseded_by_value = Some(w.member.to_string());
        past.raw.remove("superseded_by_value");
        self.records.push(past);
        self.confirm_member(key, i, w);
        let anchor = LogAnchor::of(&self.records[i]);
        let m = &mut self.records[i];
        let old = std::mem::replace(&mut m.value, w.member.to_string());
        m.raw.remove("value");
        m.raw.remove("supersedes_value");
        m.supersedes_value = Some(old.clone());
        m.embedding = Some(w.embedding.clone());
        m.refresh_derived();
        m.tx_time = Some(w.now);
        m.hlc_phys = Some(w.hlc.0);
        m.hlc_logical = Some(w.hlc.1 as i32);
        m.writer_id = w.writer_id.clone();
        m.session_id = w.session_id.clone();
        self.log_row(
            &anchor,
            &LogRow {
                new_value: json!(w.member),
                new_conf: w.confidence,
                t: w.now,
                decision: "member_respelled",
                reason: "deliberate_spelling",
                writer_id: w.writer_id.as_deref(),
                session_id: w.session_id.as_deref(),
            },
        );
        self.settle_matching_contender(key, i, &w.as_fact(None));
        MemberOutcome {
            replaced: Some(old),
            ..outcome("member_respelled", Some(i))
        }
    }

    /// `add_member` (`cortex.py:754-1032`).
    pub fn add_member(&mut self, w: &MemberWrite<'_>) -> MemberOutcome {
        let key = slot_key(w.entity, w.attribute);
        let nv = norm_value(w.member);
        if nv.is_empty() {
            // Rejected before touching any state.
            return outcome("member_invalid", None);
        }
        if crate::session_handoff::is_handoff_key(&key) {
            // A session's handoff holds one value: no add, a dream's
            // included, may turn the slot into a set or park against it.
            // `memory_set_add` refuses with the reason before it gets here.
            return outcome("member_invalid", None);
        }
        if w.confirm_only {
            // Only the exact current member confirms; anything else (a
            // member retired since the caller looked, a scalar, a new
            // value) writes nothing, not even an audit row.
            return match self.member_equal(&key, &nv) {
                Some(i) => self.confirm_member(&key, i, w),
                None => outcome(CONFIRM_MISSED, None),
            };
        }
        if w.dream
            && let Some(i) = self.outdated_by(&key, w.member, w.said_at.map(|t| t.oldest), false)
        {
            let slot_embedding = self.records[i].slot_embedding.clone();
            let got = self.older_or_unsure(i, &w.as_fact(slot_embedding));
            return outcome(got.action, Some(got.record));
        }
        if w.dream
            && let Some(idx) = self.current.get(&key).copied()
            && norm_value(&self.records[idx].value) == nv
            && w.said_at
                .is_some_and(|note| said_after(&self.records[idx], note.oldest))
        {
            // An older note says the value too: no reason to make a list.
            self.dirty_slots.insert(key.clone());
            return self.confirm_scalar_by_member(idx, w);
        }
        let sup = w.sup();
        if let Some(idx) = self.current.get(&key).copied() {
            if is_aggregate_value(&self.records[idx].value) {
                // A number-led total is protected, never converted.
                self.dirty_slots.insert(key.clone());
                if self.says(&w.as_fact(None), idx) {
                    return self.confirm_scalar_by_member(idx, w);
                }
                let slot_embedding = self.records[idx].slot_embedding.clone();
                let parked = self.contend(
                    Some(idx),
                    &w.as_fact(slot_embedding),
                    "member_add_blocked_aggregate",
                );
                return outcome(parked.action, Some(parked.record));
            }
            let cur_origin = self.records[idx].origin();
            let assistant_blocked = sup == Some("assistant") && cur_origin != "assistant";
            let tier_blocked =
                sup.is_some() && self.protect_provenance && rank(sup) < rank(Some(cur_origin));
            let direct_blocked =
                w.dream && self.protect_provenance && direct_backed(Some(&self.records[idx]));
            if assistant_blocked || tier_blocked || direct_blocked {
                // The one-way conversion never runs against a value this
                // add may not change; it parks (or confirms an equal value).
                self.dirty_slots.insert(key.clone());
                if self.says(&w.as_fact(None), idx) {
                    return self.confirm_scalar_by_member(idx, w);
                }
                let reason = if assistant_blocked {
                    "member_add_blocked_assistant"
                } else if tier_blocked {
                    "member_add_blocked_tier"
                } else {
                    "member_add_blocked_direct"
                };
                let slot_embedding = self.records[idx].slot_embedding.clone();
                let parked = self.contend(Some(idx), &w.as_fact(slot_embedding), reason);
                return outcome(parked.action, Some(parked.record));
            }
            if !crate::mutants::active("mcp-set-add-no-convert") {
                self.convert_to_set(idx, &key, w);
            }
        }
        // Dedup against the current members: only the same normalised value
        // confirms, and a deliberate add in other capitals respells it.
        // Python also confirmed on a claim-embedding cosine of 0.9
        // (`MEMBER_DEDUP_COSINE`, `cortex.py:157`), but under the default
        // embedder members that state different facts and differ in one word
        // score 0.92-0.99 once the entity and attribute are prefixed ("every
        // six months" and "every nine months", "Has a cat" and "Has a dog";
        // measured through a daemon on a Linux dev box, 12 December 2026),
        // and the new member was lost (#2285). No cosine decides or suggests
        // anything about a member.
        let members = self.members.get(&key).cloned().unwrap_or_default();
        for &i in &members {
            if norm_value(&self.records[i].value) == nv {
                return if self.says(&w.as_fact(None), i) {
                    self.confirm_member(&key, i, w)
                } else {
                    self.respell_member(&key, i, w)
                };
            }
        }
        if sup == Some("assistant")
            && members
                .iter()
                .any(|&i| self.records[i].origin() != "assistant")
        {
            // Joining a set another tier built changes it: park,
            // currentless (`cortex.py:995-1009`).
            self.dirty_slots.insert(key.clone());
            let parked = self.contend_entry(&w.as_fact(None), "member_add_blocked_assistant");
            return outcome(parked.action, Some(parked.record));
        }
        if members.len() >= MAX_CURRENT_MEMBERS {
            // Logged against the rejected value itself; nothing is dirty.
            let anchor = LogAnchor {
                entity: json!(w.entity),
                attribute: json!(w.attribute),
                value: json!(w.member),
                confidence: w.confidence,
            };
            self.log_row(
                &anchor,
                &LogRow {
                    new_value: json!(w.member),
                    new_conf: w.confidence,
                    t: w.now,
                    decision: "member_capped",
                    reason: "max_current_members",
                    writer_id: w.writer_id.as_deref(),
                    session_id: w.session_id.as_deref(),
                },
            );
            return outcome("member_capped", None);
        }
        let contained = self.contained_members(&members, w.member);
        if crate::mutants::active("mcp-set-add-contained-confirms")
            && let Some(&i) = contained.first()
        {
            return outcome("member_confirmed", Some(i));
        }
        self.dirty_slots.insert(key.clone());
        let mut rec = member_record(
            w.entity,
            w.attribute,
            w.member,
            "+",
            Some(w.embedding.clone()),
            w.confidence,
            w.now,
            w.hlc,
        );
        rec.writer_id = w.writer_id.clone();
        rec.session_id = w.session_id.clone();
        rec.provenance = clean_prov(&w.provenance);
        super::sources::stamp_new(&mut rec.provenance, &w.source);
        if let Some(raw) = w.support.as_ref().filter(|s| !s.is_empty()) {
            rec.support = vec![raw.clone()];
        }
        mark_new_record(&mut rec, sup, w.dream);
        let i = self.push_member(rec);
        self.settle_matching_contender(&key, i, &w.as_fact(None));
        MemberOutcome {
            contained: contained
                .into_iter()
                .map(|c| self.records[c].value.clone())
                .collect(),
            ..outcome("member_added", Some(i))
        }
    }

    /// The `members` whose words (`member_words`) are a proper subset or a
    /// proper superset of `member`'s: fewest differing words first, then the
    /// most recently confirmed, then by value; at most
    /// `MAX_CONTAINED_MEMBERS`. Information for the caller, who may judge
    /// one the same item; nothing in the store reads it (#2285).
    fn contained_members(&self, members: &[usize], member: &str) -> Vec<usize> {
        if crate::mutants::active("mcp-set-add-no-contained-members") {
            return Vec::new();
        }
        let new = member_words(member);
        if new.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<(usize, usize)> = members
            .iter()
            .filter_map(|&i| {
                let old = member_words(&self.records[i].value);
                let nested =
                    !old.is_empty() && old != new && (old.is_subset(&new) || new.is_subset(&old));
                nested.then(|| (old.symmetric_difference(&new).count(), i))
            })
            .collect();
        hits.sort_by(|a, b| {
            let (ra, rb) = (&self.records[a.1], &self.records[b.1]);
            a.0.cmp(&b.0)
                .then(rb.last_confirmed.total_cmp(&ra.last_confirmed))
                .then_with(|| ra.value.cmp(&rb.value))
        });
        hits.truncate(MAX_CONTAINED_MEMBERS);
        hits.into_iter().map(|(_, i)| i).collect()
    }

    /// `remove_member` (`cortex.py:1083-1135`): retract the first current
    /// member whose normalised value matches. `support` is the retracting
    /// tier as passed; an assistant retraction of another tier's member, a
    /// lower-tier retraction under `protect_provenance`, or a dream
    /// retraction of a direct-backed member is refused with nothing
    /// mutated (`member_remove_refused`, the target record).
    pub fn remove_member(
        &mut self,
        entity: &str,
        attribute: &str,
        member: &str,
        now: f64,
        support: Option<&str>,
        dream: bool,
    ) -> MemberOutcome {
        let key = slot_key(entity, attribute);
        let nv = norm_value(member);
        let pos = self.members.get(&key).and_then(|idxs| {
            idxs.iter()
                .position(|&i| norm_value(&self.records[i].value) == nv)
        });
        let Some(pos) = pos else {
            return outcome("member_not_found", None);
        };
        let target = &self.records[self.members[&key][pos]];
        let sup = norm_support(support);
        if (sup == Some("assistant") && target.origin() != "assistant")
            || (sup.is_some() && self.protect_provenance && rank(sup) < rank(Some(target.origin())))
            || (dream && self.protect_provenance && direct_backed(Some(target)))
        {
            return outcome("member_remove_refused", Some(self.members[&key][pos]));
        }
        if crate::mutants::active("mcp-set-remove-noop") {
            let i = self.members[&key][pos];
            return outcome("member_removed", Some(i));
        }
        self.dirty_slots.insert(key.clone());
        let i = self
            .members
            .get_mut(&key)
            .map(|idxs| idxs.remove(pos))
            .expect("member index");
        let rec = &mut self.records[i];
        rec.status = "removed".into();
        rec.superseded_at = Some(now);
        let anchor = LogAnchor::of(rec);
        self.log_row(
            &anchor,
            &LogRow {
                new_value: json!(member),
                new_conf: anchor.confidence,
                t: now,
                decision: "member_removed",
                reason: "user_removed",
                writer_id: None,
                session_id: None,
            },
        );
        outcome("member_removed", Some(i))
    }

    /// The answer to a dream's removal whose note, saved at `said_at`, is or
    /// can be older than somebody's word on the member ([`OLDER_NOTE`]): one
    /// line in the change log and nothing else, since an open question holds a
    /// value and no removal. None where the note is the newer word.
    pub fn older_removal(
        &mut self,
        entity: &str,
        attribute: &str,
        member: &str,
        now: f64,
        said_at: Option<SaidAt>,
    ) -> Option<MemberOutcome> {
        let said_at = said_at?;
        let key = slot_key(entity, attribute);
        let i = self.outdated_by(&key, member, Some(said_at.oldest), true)?;
        let anchor = LogAnchor::of(&self.records[i]);
        let row = LogRow {
            new_value: json!(member),
            new_conf: anchor.confidence,
            t: now,
            decision: OLDER_NOTE,
            reason: said_at.why_not(&self.records[i]),
            writer_id: None,
            session_id: None,
        };
        self.log_row(&anchor, &row);
        Some(outcome(OLDER_NOTE, Some(i)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::cortex::tests::{rec, store};
    use crate::stores::sources::Source;

    fn add<'a>(e: &'a str, a: &'a str, m: &'a str, emb: Vec<f32>, t: f64) -> MemberWrite<'a> {
        MemberWrite {
            entity: e,
            attribute: a,
            member: m,
            embedding: emb.into(),
            confidence: 0.7,
            now: t,
            hlc: ((t * 1000.0) as i64, 0),
            writer_id: Some("w".into()),
            session_id: None,
            support: None,
            provenance: Vec::new(),
            source: Default::default(),
            dream: false,
            said_at: None,
            deliberate: false,
            confirm_only: false,
        }
    }

    #[test]
    fn aggregate_values_match_python() {
        // `cortex._is_aggregate_value` on CPython 3.11.
        for (v, want) in [
            ("32", true),
            (" $1,500", true),
            ("\u{20ac}5", true),
            ("\u{a3}-3", true),
            ("+4", true),
            ("-2 degrees", true),
            ("$ 5", false),
            ("x32", false),
            ("\u{663}\u{662}", true),
            ("\u{b2}5", false),
            ("", false),
            ("  7", true),
            ("$$5", false),
            ("\u{ff11}\u{ff12}", true),
            ("\u{20ac}+1", true),
            ("\u{1c}9", true),
        ] {
            assert_eq!(is_aggregate_value(v), want, "{v:?}");
        }
    }

    #[test]
    fn a_hydrated_member_without_an_embedding_takes_a_different_value_beside_it() {
        let mut m = rec("box", "tags", "alpha");
        m.kind = "member".into();
        m.embedding = None;
        m.refresh_derived();
        let mut s = store(vec![m]);
        let r = s.add_member(&add("Box", "Tags", "beta", vec![1.0, 0.0], 5.0));
        assert_eq!(r.action, "member_added");
        assert_eq!(s.members("box", "tags").len(), 2);
    }

    /// What the set hint's add does to a parked value (#2270): a new member
    /// with the parked value settles the contender; a capped add leaves it
    /// parked, which is why the hint and the `slot_holds_set` refusal also
    /// offer the discard.
    #[test]
    fn an_add_of_the_parked_value_settles_it_unless_it_is_capped() {
        let one_hot = |i: usize| {
            let mut v = vec![0.0; MAX_CURRENT_MEMBERS + 2];
            v[i] = 1.0;
            v
        };
        let join = |m: &'static str, emb: Vec<f32>, t: f64| {
            let mut w = add("box", "tags", m, emb, t);
            w.support = Some("assistant".into());
            w
        };
        let mut s = CortexStore::default();
        assert_eq!(
            s.add_member(&add("box", "tags", "alpha", one_hot(0), 1.0))
                .action,
            "member_added"
        );
        assert_eq!(
            s.add_member(&join("beta", one_hot(1), 2.0)).action,
            "contested"
        );
        let r = s.add_member(&add("box", "tags", "beta", one_hot(1), 3.0));
        assert_eq!(r.action, "member_added");
        assert!(s.contenders_for("box", "tags").is_empty());

        // A member near the parked value ("the gamma") is a member of its
        // own and settles nothing; adding the parked value itself is a new
        // member, which settles it (only an equal value confirms, #2285).
        // Their words are equal, so neither lists the other.
        assert_eq!(
            s.add_member(&join("gamma", one_hot(2), 4.0)).action,
            "contested"
        );
        let mut near = one_hot(2);
        near[3] = 0.1;
        let r = s.add_member(&add("box", "tags", "the gamma", near, 5.0));
        assert_eq!(
            (r.action, r.contained),
            ("member_added", Vec::<String>::new())
        );
        assert_eq!(s.contenders_for("box", "tags").len(), 1);
        let r = s.add_member(&add("box", "tags", "gamma", one_hot(2), 6.0));
        assert_eq!(
            (r.action, r.contained),
            ("member_added", Vec::<String>::new())
        );
        assert!(s.contenders_for("box", "tags").is_empty());

        // A full set: the add is capped and the contender stays.
        let mut full = CortexStore::default();
        for i in 0..MAX_CURRENT_MEMBERS {
            let m = format!("m{i}");
            let r = full.add_member(&add("box", "tags", &m, one_hot(i), 1.0));
            assert_eq!(r.action, "member_added");
        }
        let parked = one_hot(MAX_CURRENT_MEMBERS);
        assert_eq!(
            full.add_member(&join("late", parked.clone(), 2.0)).action,
            "contested"
        );
        let r = full.add_member(&add("box", "tags", "late", parked, 3.0));
        assert_eq!(r.action, "member_capped");
        assert_eq!(full.contenders_for("box", "tags").len(), 1);
    }

    #[test]
    fn invalid_and_not_found_touch_nothing() {
        let mut s = CortexStore::default();
        let r = s.add_member(&add("box", "tags", " \u{1c} ", vec![1.0], 1.0));
        assert_eq!(r, outcome("member_invalid", None));
        let r = s.remove_member("box", "tags", "x", 2.0, None, false);
        assert_eq!(r, outcome("member_not_found", None));
        assert!(s.records.is_empty() && s.dirty_slots.is_empty() && !s.meta_dirty);
    }

    /// No add turns a session's handoff into a set, a dream's included; the
    /// same add at an ordinary slot whose entity only says "session" does.
    #[test]
    fn a_handoff_slot_never_takes_a_member() {
        const H: &str = "session:0123456789abcdef0123456789abcdef";
        for dream in [false, true] {
            let mut s = store(vec![rec(H, "handoff", "doing X")]);
            let mut w = add(H, "Handoff", "a member", vec![1.0, 0.0], 5.0);
            w.dream = dream;
            assert_eq!(s.add_member(&w), outcome("member_invalid", None));
            assert!(s.members(H, "handoff").is_empty());
            assert_eq!(s.lookup(H, "handoff").unwrap().value, "doing X");
            assert_eq!(s.records.len(), 1);
            assert!(s.dirty_slots.is_empty());
            // An empty handoff slot takes none either.
            let mut empty = CortexStore::default();
            assert_eq!(empty.add_member(&w), outcome("member_invalid", None));
            assert!(empty.records.is_empty());
        }
        let mut s = store(vec![rec("session hook", "handoff", "doing X")]);
        let r = s.add_member(&add(
            "session hook",
            "handoff",
            "a member",
            vec![1.0, 0.0],
            5.0,
        ));
        assert_ne!(r.action, "member_invalid");
        assert!(!s.members("session hook", "handoff").is_empty());
    }

    #[test]
    fn a_conversion_keeps_the_old_value_and_drops_labels_on_the_log() {
        let mut old = rec("Box", "Owner", "alice");
        old.support = vec!["user".into(), "agent".into()];
        old.provenance = vec!["ep1".into()];
        old.authority = Some("directive".into());
        old.writer_id = Some("w0".into());
        old.asserted_at = 10.0;
        old.valid_time = Some(5.0);
        let mut s = store(vec![old]);
        let r = s.add_member(&add("box", "owner", "bob", vec![0.0, 1.0], 20.0));
        assert_eq!(r.action, "member_added");
        assert_eq!(s.records[0].status, "superseded");
        assert_eq!(s.records[0].superseded_by_value.as_deref(), Some(CONVERTED));
        assert!(s.lookup("box", "owner").is_none());
        let conv = &s.records[1];
        assert_eq!(
            (conv.kind.as_str(), conv.value.as_str()),
            ("member", "alice")
        );
        assert_eq!(
            (conv.asserted_at, conv.tx_time, conv.valid_time),
            (10.0, Some(10.0), Some(5.0))
        );
        assert_eq!(conv.hlc_phys, Some(20_000));
        assert_eq!(conv.support, ["user", "agent"]);
        assert_eq!(conv.writer_id.as_deref(), Some("w0"));
        assert!(conv.authority.is_none());
        let log = &s.supersession_log[0];
        assert_eq!(log["decision"], json!("convert_to_set"));
        assert_eq!(log["dropped_authority"], json!("directive"));
        assert!(log.get("dropped_freshness_class").is_none());
        assert_eq!(s.members("Box", "Owner").len(), 2);
    }

    /// The single value stands as an entry already, so the entry takes it over
    /// instead of getting an equal one beside it, which the save refuses.
    #[test]
    fn a_conversion_joins_an_equal_entry() {
        let entry = |value: &str| {
            let mut m = rec("Box", "Owner", value);
            m.kind = "member".into();
            m.support = vec!["action".into()];
            m.provenance = vec!["dream:action".into(), "entry:1".into()];
            (m.asserted_at, m.last_confirmed, m.valid_time) = (10.0, 12.0, Some(10.0));
            m.confidence = 0.6;
            m
        };
        let mut single = rec("Box", "Owner", "Alice");
        single.support = vec!["action".into(), "assistant".into(), "user".into()];
        single.provenance = vec!["dream:user".into(), "ep1".into(), "hand".into()];
        (single.asserted_at, single.last_confirmed) = (20.0, 30.0);
        single.valid_time = Some(5.0);
        single.confidence = 0.9;
        for (added, action, entries) in [
            ("carol", "member_added", 3),
            ("ALICE", "member_confirmed", 2),
        ] {
            let mut s = store(vec![entry("alice"), entry("bob"), single.clone()]);
            let r = s.add_member(&add("box", "owner", added, vec![0.0, 1.0], 40.0));
            assert_eq!(r.action, action);
            assert_eq!(s.members("box", "owner").len(), entries);
            assert!(s.lookup("box", "owner").is_none());
            assert_eq!(s.records[2].status, "superseded");
            let kept = &s.records[0];
            assert_eq!(kept.value, "alice");
            assert_eq!(kept.support, ["action", "user"]);
            // A tier somebody gave directly outranks the same through a dream.
            let provenance = ["entry:1", "dream:user", "ep1", "hand"];
            assert_eq!(kept.provenance, provenance);
            let confirmed = if added == "carol" { 30.0 } else { 40.0 };
            assert_eq!(
                (kept.asserted_at, kept.last_confirmed, kept.valid_time),
                (10.0, confirmed, Some(5.0))
            );
            assert_eq!(kept.confidence, 0.9);
            assert_eq!(s.records[1].support, ["action"]);
        }
    }

    /// Two embeddings at cosine 0.95, above the 0.9 at which Python merged
    /// two members: under the default embedder, members that differ in one
    /// value word embed this close once the entity and attribute are
    /// prefixed (#2285).
    fn near_pair() -> (Vec<f32>, Vec<f32>) {
        (vec![1.0, 0.0], vec![0.95, 0.312_249_9])
    }

    /// Adds `first` then `second` at the near pair's cosine, in that order
    /// and reversed; returns the second add's action and the member count
    /// for each order, and checks that neither add lists the other: these
    /// pairs state different facts.
    fn near_add(first: &str, second: &str) -> [(&'static str, usize); 2] {
        near_add_listed(first, second).map(|(action, n, listed)| {
            assert!(listed.is_empty(), "{first:?} / {second:?}: {listed:?}");
            (action, n)
        })
    }

    /// `near_add`, with the second add's `contained` and no check of it.
    fn near_add_listed(first: &str, second: &str) -> [(&'static str, usize, Vec<String>); 2] {
        let (e1, e2) = near_pair();
        [(first, second), (second, first)].map(|(a, b)| {
            let mut s = CortexStore::default();
            assert_eq!(
                s.add_member(&add("Alex", "routines", a, e1.clone(), 1.0))
                    .action,
                "member_added"
            );
            let r = s.add_member(&add("Alex", "routines", b, e2.clone(), 2.0));
            (r.action, s.members("Alex", "routines").len(), r.contained)
        })
    }

    /// #2285: a near member that changes the number is a new member, and so
    /// is a rewording; an add lists the members whose words it contains.
    #[test]
    fn a_near_member_that_changes_a_spelled_number_is_added() {
        let (e1, e2) = near_pair();
        let mut s = CortexStore::default();
        let six = "Visits parents every six months";
        let nine = "Visits parents every nine months";
        s.add_member(&add("Alex", "routines", six, e1.clone(), 1.0));
        let r = s.add_member(&add("Alex", "routines", nine, e2.clone(), 2.0));
        assert_eq!(
            (r.action, r.contained),
            ("member_added", Vec::<String>::new())
        );
        let r = s.add_member(&add(
            "Alex",
            "routines",
            "Visits his parents every six months",
            e1,
            3.0,
        ));
        assert_eq!(r.action, "member_added");
        assert_eq!(r.contained, [six]);
        assert_eq!(s.members("Alex", "routines").len(), 3);
    }

    #[test]
    fn a_near_member_that_changes_a_digit_is_added() {
        assert_eq!(
            near_add("Runs 5 km every morning", "Runs 10 km every morning"),
            [("member_added", 2); 2]
        );
    }

    /// Every pair of #2285's table that states two different facts. Each
    /// merged at 0.9 through a daemon on master (claim cosines 0.956-0.984,
    /// "Alex" / "notes rNN" slots, Linux dev box, 12 December 2026).
    #[test]
    fn near_members_that_state_different_facts_are_both_kept() {
        for (a, b) in [
            (
                "Visits parents every six months",
                "Visits parents every nine months",
            ),
            (
                "Parents stay for about six months",
                "Parents stay for nine months",
            ),
            ("Runs 5 km every morning", "Runs 10 km every morning"),
            (
                "Runs five kilometres every morning",
                "Runs ten kilometres every morning",
            ),
            ("Backup runs daily", "Backup runs weekly"),
            ("Budget of 200 dollars", "Budget of 500 dollars"),
            ("Team standup on Monday", "Team standup on Friday"),
            ("Lives in Melbourne", "Lives in Perth"),
            ("Feature flag enabled", "Feature flag disabled"),
            ("Prefers dark roast coffee", "Prefers light roast coffee"),
        ] {
            assert_eq!(near_add(a, b), [("member_added", 2); 2], "{a:?} / {b:?}");
        }
    }

    /// A rewording that adds words is a second member, and each add lists
    /// the other, so the caller can keep the fuller wording and remove the
    /// other: #2285's "his parents", and the rewordings the replay of the
    /// repository's set_add corpora turned up (op-probe bikes, the Jellyfin
    /// scenarios).
    #[test]
    fn a_rewording_that_adds_words_is_a_second_member_and_listed() {
        for (a, b) in [
            (
                "Visits parents every six months",
                "Visits his parents every six months",
            ),
            ("Jellyfin media server", "Jellyfin media streaming server"),
            ("gravel bike", "gravel"),
            ("commuter bike", "commuter"),
            (" JELLYFIN ", "Jellyfin streaming"),
        ] {
            let [ab, ba] = near_add_listed(a, b);
            assert_eq!(
                ab,
                ("member_added", 2, vec![a.to_string()]),
                "{a:?} / {b:?}"
            );
            assert_eq!(
                ba,
                ("member_added", 2, vec![b.to_string()]),
                "{b:?} / {a:?}"
            );
        }
    }

    /// A rewording that changes a word is a second member that lists
    /// nothing: the store does not judge meaning.
    #[test]
    fn a_rewording_that_changes_a_word_is_a_second_member_unlisted() {
        for (a, b) in [
            (
                "Visits parents every 6 months",
                "Visits parents every six months",
            ),
            (
                "Runs 5 km every morning",
                "Runs five kilometres every morning",
            ),
            ("Does not eat meat", "Doesn't eat meat"),
        ] {
            assert_eq!(near_add(a, b), [("member_added", 2); 2], "{a:?} / {b:?}");
        }
    }

    /// A different item whose words contain an existing member's is listed
    /// and still added: the list is a hint the caller must judge ("wrench
    /// set" beside "wrench"). One that only embeds near is not listed.
    #[test]
    fn a_different_item_that_contains_a_member_is_listed_and_added() {
        let (e1, e2) = near_pair();
        let mut s = CortexStore::default();
        s.add_member(&add("garage", "tools", "wrench", e1.clone(), 1.0));
        let r = s.add_member(&add("garage", "tools", "wrench set", e2.clone(), 2.0));
        assert_eq!(
            (r.action, r.contained),
            ("member_added", vec!["wrench".to_string()])
        );
        let r = s.add_member(&add("garage", "tools", "pliers", e2, 3.0));
        assert_eq!(
            (r.action, r.contained),
            ("member_added", Vec::<String>::new())
        );
        assert_eq!(s.members("garage", "tools").len(), 3);
    }

    /// A near member that swaps one content word states another fact,
    /// whatever kind of word it is (#2285's probes: 0.92-0.99 under real
    /// slot names).
    #[test]
    fn near_members_that_swap_a_content_word_are_both_kept() {
        for (a, b) in [
            ("Prefers dark roast coffee", "Prefers light roast coffee"),
            ("Has a cat", "Has a dog"),
            ("Owns a red bicycle", "Owns a blue bicycle"),
            ("Drinks tea every morning", "Drinks coffee every morning"),
            ("Allergic to peanuts", "Allergic to shellfish"),
            ("Plays guitar", "Plays piano"),
            (
                "Works from home on Fridays",
                "Works from the office on Fridays",
            ),
            ("Likes spicy food", "Dislikes spicy food"),
            ("Is vegetarian", "Was vegetarian"),
            ("Flies to Sydney", "Flies from Sydney"),
            ("Caf\u{e9} au lait", "Th\u{e9} au lait"),
            (
                "\u{30b3}\u{30fc}\u{30d2}\u{30fc}\u{304c}\u{597d}\u{304d}",
                "\u{7d05}\u{8336}\u{304c}\u{597d}\u{304d}",
            ),
        ] {
            assert_eq!(near_add(a, b), [("member_added", 2); 2], "{a:?} / {b:?}");
        }
    }

    /// A near member that holds the same values in another order states
    /// another fact (the conductor's review of #2285).
    #[test]
    fn near_members_that_reorder_values_are_both_kept() {
        for (a, b) in [
            ("Runs 5 km in 10 minutes", "Runs 10 km in 5 minutes"),
            ("Meeting on 12/11", "Meeting on 11/12"),
            ("Due 2026-11-12", "Due 2026-12-11"),
            ("Runs 2.5 km", "Runs 5.2 km"),
            ("Version 1.2", "Version 2.1"),
            ("Lost to Chelsea 2-1", "Lost to Chelsea 1-2"),
            ("Flight from Sydney to Perth", "Flight from Perth to Sydney"),
            ("Alice manages Bob", "Bob manages Alice"),
            ("Eats fish but not meat", "Eats meat but not fish"),
        ] {
            assert_eq!(near_add(a, b), [("member_added", 2); 2], "{a:?} / {b:?}");
        }
    }

    /// Two different possessives at one place are two facts.
    #[test]
    fn near_members_with_different_possessives_are_both_kept() {
        assert_eq!(
            near_add("Looks after his dog", "Looks after her dog"),
            [("member_added", 2); 2]
        );
    }

    /// Symbols, auxiliaries and moved possessives that differ state
    /// different facts (the opener's review of #2285).
    #[test]
    fn near_members_whose_symbols_or_auxiliaries_differ_are_both_kept() {
        for (a, b) in [
            ("Prefers C++", "Prefers C#"),
            ("Timezone UTC+10", "Timezone UTC-10"),
            ("Costs $5", "Costs \u{20ac}5"),
            ("Blood type A+", "Blood type A-"),
            ("Apartment 5A", "Apartment 5"),
            ("Is a doctor", "Has a doctor"),
            ("Feeds his cat and the dog", "Feeds the cat and his dog"),
            ("Kids aged twenty, five and two", "Kids aged 25 and 2"),
        ] {
            assert_eq!(near_add(a, b), [("member_added", 2); 2], "{a:?} / {b:?}");
        }
    }

    /// S1 of the ruling: an add confirms a member only when their normalised
    /// values are equal, whatever the embedding (here identical).
    #[test]
    fn only_an_equal_normalised_value_confirms() {
        for (a, b, same) in [
            ("Runs 5 km", "  runs 5 KM ", true),
            ("Stra\u{df}e", "STRASSE", true),
            ("Runs 5 km", "Runs 5 km.", false),
            ("Runs 5 km", "Runs 5  km", false),
            ("wrench", "the wrench", false),
        ] {
            let mut s = CortexStore::default();
            s.add_member(&add("Alex", "routines", a, vec![1.0, 0.0], 1.0));
            let r = s.add_member(&add("Alex", "routines", b, vec![1.0, 0.0], 2.0));
            assert_eq!(norm_value(a) == norm_value(b), same, "{a:?} / {b:?}");
            let want = if same {
                ("member_confirmed", 1)
            } else {
                ("member_added", 2)
            };
            assert_eq!(
                (r.action, s.members("Alex", "routines").len()),
                want,
                "{a:?} / {b:?}"
            );
        }
    }

    /// An add lists the current members whose words are a proper subset or
    /// superset of its own: fewest differing words first, then the most
    /// recently confirmed, then by value, at most `MAX_CONTAINED_MEMBERS`.
    /// Equal word sets, wordless values and other words are not listed, and
    /// the list changes nothing.
    #[test]
    fn an_add_lists_contained_members_in_a_fixed_order_and_at_most_three() {
        let mut s = CortexStore::default();
        for (m, t) in [
            ("road bike", 1.0),
            ("red bike", 2.0),
            ("red road bike frame", 3.0),
            ("bike", 4.0),
            ("blue bike", 5.0),
            ("bike road red", 6.0),
            ("the", 7.0),
        ] {
            let r = s.add_member(&add("Box", "bikes", m, vec![1.0, 0.0], t));
            assert_eq!(r.action, "member_added", "{m}");
        }
        // Confirming "road bike" makes it the most recently confirmed.
        let r = s.add_member(&add("Box", "bikes", "Road Bike", vec![1.0, 0.0], 8.0));
        assert_eq!((r.action, r.contained.len()), ("member_confirmed", 0));
        let before = s.members("Box", "bikes").len();
        let r = s.add_member(&add("Box", "bikes", "a red road bike", vec![1.0, 0.0], 9.0));
        assert_eq!(r.action, "member_added");
        // One word apart: road bike (8), red road bike frame (3), red bike
        // (2); "bike" is two words apart and past the bound; "bike road
        // red" holds the same words; "blue bike" and "the" are not nested.
        assert_eq!(
            r.contained,
            ["road bike", "red road bike frame", "red bike"]
        );
        assert_eq!(s.members("Box", "bikes").len(), before + 1);

        // Equal distance and time: by value.
        let mut s = CortexStore::default();
        for m in ["zeta road", "alpha road"] {
            s.add_member(&add("Box", "roads", m, vec![1.0, 0.0], 1.0));
        }
        let r = s.add_member(&add("Box", "roads", "alpha zeta road", vec![1.0, 0.0], 2.0));
        assert_eq!(r.contained, ["alpha road", "zeta road"]);
        // A wordless add lists nothing.
        let r = s.add_member(&add("Box", "roads", "--", vec![1.0, 0.0], 3.0));
        assert_eq!((r.action, r.contained.len()), ("member_added", 0));
    }

    /// S4 of the ruling: a dream's add (`dream: true`, as dream/run.rs passes
    /// through `set_members::set_add`) takes the same rule as a direct one,
    /// and lists the same members.
    #[test]
    fn a_dream_member_add_takes_the_same_rule() {
        let (e1, e2) = near_pair();
        for dream in [false, true] {
            let at = |m: &'static str, emb: Vec<f32>, t: f64| {
                let mut w = add("Alex", "routines", m, emb, t);
                w.support = Some("agent".into());
                w.dream = dream;
                w
            };
            let mut s = CortexStore::default();
            let six = "Visits parents every six months";
            assert_eq!(
                s.add_member(&at(six, e1.clone(), 1.0)).action,
                "member_added"
            );
            let r = s.add_member(&at("Visits his parents every six months", e2.clone(), 2.0));
            assert_eq!(
                (r.action, r.contained),
                ("member_added", vec![six.to_string()]),
                "{dream}"
            );
            let r = s.add_member(&at("Visits parents every nine months", e2.clone(), 2.5));
            assert_eq!(
                (r.action, r.contained),
                ("member_added", Vec::<String>::new()),
                "{dream}"
            );
            let r = s.add_member(&at("visits parents every SIX months", e2.clone(), 3.0));
            assert_eq!(r.action, "member_confirmed", "{dream}");
            assert_eq!(s.records[r.record.unwrap()].value, six);
            assert_eq!(s.members("Alex", "routines").len(), 3, "{dream}");
        }
    }

    /// A dream's exact confirm accumulates its tier with the `dream:` mark.
    /// The `member_guards` golden covered a near dream confirm with "wrench
    /// set", which is now a new member that lists "wrench" (#2285).
    #[test]
    fn a_dream_exact_confirm_accumulates_its_tier() {
        let (e1, e2) = near_pair();
        let mut s = CortexStore::default();
        s.add_member(&add("garage", "tools", "wrench", e1.clone(), 1.0));
        let mut near = add("garage", "tools", "wrench set", e2, 2.0);
        near.support = Some("user".into());
        near.dream = true;
        let r = s.add_member(&near);
        assert_eq!(
            (r.action, r.contained),
            ("member_added", vec!["wrench".to_string()])
        );
        let mut exact = add("garage", "tools", "Wrench", e1, 3.0);
        exact.support = Some("user".into());
        exact.dream = true;
        let r = s.add_member(&exact);
        assert_eq!(r.action, "member_confirmed");
        let m = &s.records[r.record.unwrap()];
        assert_eq!(
            (m.support.as_slice(), m.provenance.as_slice()),
            (&["user".to_string()][..], &["dream:user".to_string()][..])
        );
    }

    /// The cap fixture's tags ("tag-000" ... "tag-101") embed at 0.9 or
    /// more to each other under the default embedder: the cosine alone
    /// collapsed all of them into "tag-000". Each is a distinct member now,
    /// up to the cap, and none lists another (#2285).
    #[test]
    fn distinct_tags_at_one_embedding_fill_the_set_to_the_cap() {
        let mut s = CortexStore::default();
        for i in 0..MAX_CURRENT_MEMBERS + 2 {
            let tag = format!("tag-{i:03}");
            let r = s.add_member(&add("cap box", "tags", &tag, vec![1.0, 0.0], i as f64));
            let want = if i < MAX_CURRENT_MEMBERS {
                "member_added"
            } else {
                "member_capped"
            };
            assert_eq!(r.action, want, "{tag}");
            assert!(r.contained.is_empty(), "{tag}: {:?}", r.contained);
        }
        assert_eq!(s.members("cap box", "tags").len(), MAX_CURRENT_MEMBERS);
    }

    /// A capped add stores nothing and lists nothing, even when its words
    /// contain a member's ("tag-000 extra" holds "tag" and "000"); the cap
    /// fixture's own tags never nest, so this is the case that checks it.
    #[test]
    fn a_capped_add_lists_nothing_even_when_its_words_nest() {
        let mut s = CortexStore::default();
        for i in 0..MAX_CURRENT_MEMBERS {
            let tag = format!("tag-{i:03}");
            s.add_member(&add("cap box", "tags", &tag, vec![1.0, 0.0], i as f64));
        }
        let r = s.add_member(&add(
            "cap box",
            "tags",
            "tag-000 extra",
            vec![1.0, 0.0],
            500.0,
        ));
        assert_eq!(r.action, "member_capped");
        assert!(r.contained.is_empty(), "{:?}", r.contained);
    }

    /// A removed member is never listed: only current members are compared.
    /// The member still current beside it is listed as before.
    #[test]
    fn a_removed_member_is_never_listed() {
        let mut s = CortexStore::default();
        s.add_member(&add("Alex", "kit", "gravel", vec![1.0, 0.0], 1.0));
        s.add_member(&add("Alex", "kit", "wrench", vec![0.0, 1.0], 2.0));
        let r = s.remove_member("Alex", "kit", "gravel", 3.0, None, false);
        assert_eq!(r.action, "member_removed");
        let r = s.add_member(&add("Alex", "kit", "gravel bike", vec![1.0, 0.0], 4.0));
        assert_eq!(r.action, "member_added");
        assert!(r.contained.is_empty(), "{:?}", r.contained);
        let r = s.add_member(&add("Alex", "kit", "wrench set", vec![0.0, 1.0], 5.0));
        assert_eq!(r.contained, ["wrench"]);
    }

    /// The word split is Rust's `is_alphanumeric` (Alphabetic or Numeric)
    /// plus `_`: a vowel sign that is Other_Alphabetic stays in its word,
    /// any other combining mark ends it. A decomposed accent is dropped
    /// ("cafe\u{301}" has the word "cafe"), the Devanagari virama splits
    /// a conjunct in two, and a trailing Thai tone mark is dropped.
    #[test]
    fn member_words_split_where_a_combining_mark_is_not_alphabetic() {
        let words = |v: &str| member_words(v).into_iter().collect::<Vec<_>>();
        assert_eq!(words("Cafe\u{301} au lait"), ["au", "cafe", "lait"]);
        assert_eq!(words("caf\u{e9}"), ["caf\u{e9}"]);
        assert_eq!(
            words("\u{915}\u{93f}\u{924}\u{93e}\u{92c}"),
            ["\u{915}\u{93f}\u{924}\u{93e}\u{92c}"]
        );
        assert_eq!(words("\u{915}\u{94d}\u{937}"), ["\u{915}", "\u{937}"]);
        assert_eq!(words("\u{e44}\u{e21}\u{e48}"), ["\u{e44}\u{e21}"]);
        assert_eq!(words("\u{e01}\u{e34}\u{e19}"), ["\u{e01}\u{e34}\u{e19}"]);
    }

    /// The exact normalised match confirms whatever the embedding says.
    #[test]
    fn an_exact_member_confirms_even_at_a_distant_embedding() {
        let mut s = CortexStore::default();
        s.add_member(&add("Alex", "routines", "Runs 5 km", vec![1.0, 0.0], 1.0));
        let r = s.add_member(&add(
            "alex",
            "Routines",
            "  runs 5 KM ",
            vec![0.0, 1.0],
            2.0,
        ));
        assert_eq!(r.action, "member_confirmed");
        assert_eq!(s.members("Alex", "routines").len(), 1);
    }

    /// A deliberate add in other capitals respells the member in place: same
    /// row, tiers and first date, with the new text, vector and stamps. It
    /// works at a full list.
    #[test]
    fn a_deliberate_add_respells_the_member_in_place() {
        let named = |m: &'static str, t: f64| MemberWrite {
            deliberate: true,
            ..add("docs", "files", m, vec![0.0, 1.0], t)
        };
        let mut s = store(vec![]);
        let names: Vec<String> = (0..MAX_CURRENT_MEMBERS).map(|i| format!("f{i}")).collect();
        let mut first = add("docs", "files", "docs/manual.md", vec![1.0, 0.0], 1.0);
        first.support = Some("user".into());
        s.add_member(&first);
        for n in &names[1..] {
            s.add_member(&add("docs", "files", n, vec![1.0, 0.0], 1.0));
        }
        let parked = MemberWrite {
            support: Some("assistant".into()),
            ..add("docs", "files", "other", vec![1.0, 0.0], 2.0)
        };
        assert_eq!(s.add_member(&parked).action, "contested");

        let r = s.add_member(&named("docs/MANUAL.md", 5.0));
        assert_eq!((r.action, r.record), ("member_respelled", Some(0)));
        assert_eq!(r.replaced.as_deref(), Some("docs/manual.md"));
        let m = &s.records[0];
        assert_eq!(m.value, "docs/MANUAL.md");
        assert_eq!(m.supersedes_value.as_deref(), Some("docs/manual.md"));
        assert_eq!(m.embedding.as_deref(), Some(&[0.0, 1.0][..]));
        assert_eq!((m.asserted_at, m.tx_time), (1.0, Some(5.0)));
        assert_eq!(
            (m.hlc_phys, m.support.as_slice()),
            (Some(5000), &["user".to_string()][..])
        );
        assert_eq!(s.members("docs", "files").len(), MAX_CURRENT_MEMBERS);
        // The old spelling is a row of its own, with what was true of it.
        let past = s.records.last().unwrap();
        assert_eq!((past.value.as_str(), past.id), ("docs/manual.md", 0));
        assert_eq!(
            (past.status.as_str(), past.superseded_at),
            ("retired", Some(5.0))
        );
        assert_eq!(past.superseded_by_value.as_deref(), Some("docs/MANUAL.md"));
        assert_eq!((past.last_confirmed, past.tx_time), (1.0, Some(1.0)));
        let row = s.supersession_log.last().unwrap();
        assert_eq!(
            (&row["decision"], &row["old_value"], &row["new_value"]),
            (
                &json!("member_respelled"),
                &json!("docs/manual.md"),
                &json!("docs/MANUAL.md")
            )
        );
        // The unrelated parked value stays; a dream's old spelling changes nothing.
        assert!(
            s.records
                .iter()
                .any(|r| r.status == "contested" && r.value == "other")
        );
        let mut dream = add("docs", "files", "docs/manual.md", vec![1.0, 0.0], 6.0);
        dream.dream = true;
        assert_eq!(s.add_member(&dream).action, "member_confirmed");
        assert_eq!(s.records[0].value, "docs/MANUAL.md");
    }

    /// A spelling parked beside the list is no open question once somebody
    /// chose one; another parked value stays.
    #[test]
    fn a_respelled_member_settles_only_its_own_parked_spelling() {
        for (parked, want) in [("Docs/Manual.md", "superseded"), ("other", "contested")] {
            let mut member = rec("docs", "files", "docs/manual.md");
            member.kind = "member".into();
            let mut waiting = rec("docs", "files", parked);
            waiting.status = "contested".into();
            let mut s = store(vec![member, waiting]);
            let w = MemberWrite {
                deliberate: true,
                ..add("docs", "files", "docs/MANUAL.md", vec![0.0, 1.0], 5.0)
            };
            assert_eq!(s.add_member(&w).action, "member_respelled");
            assert_eq!(s.records[1].status, want, "{parked}");
        }
    }

    /// A total and a stronger writer's value are not turned into a list, so
    /// another spelling of them parks like any other value.
    #[test]
    fn a_deliberate_add_in_other_capitals_parks_where_no_list_may_begin() {
        let cur = rec("docs", "pages", "32 Pages");
        let mut s = store(vec![cur]);
        for (member, want) in [("32 Pages", "confirmed"), ("32 pages", "contested")] {
            let w = MemberWrite {
                deliberate: true,
                ..add("docs", "pages", member, vec![1.0, 0.0], 5.0)
            };
            assert_eq!(s.add_member(&w).action, want, "{member}");
        }
        assert_eq!(s.lookup("docs", "pages").unwrap().value, "32 Pages");
    }

    /// A confirm-only add (the dream's literal-gate exemption, #2352 A3)
    /// confirms only an exact current member of its slot; a new value, a
    /// contained one, a member retired since, or a scalar slot writes
    /// nothing: no row, no audit row, no dirty slot, no conversion.
    #[test]
    fn a_confirm_only_add_confirms_an_exact_member_or_writes_nothing() {
        let only = |m: &'static str, t: f64| MemberWrite {
            confirm_only: true,
            ..add("user", "consoles", m, vec![1.0, 0.0], t)
        };
        let mut s = store(vec![rec("user", "favourite console", "Switch 2")]);
        s.add_member(&add("user", "consoles", "Switch 2", vec![1.0, 0.0], 1.0));
        s.add_member(&add("user", "consoles", "Pixel 7", vec![0.0, 1.0], 1.0));

        let r = s.add_member(&only("  switch 2 ", 5.0));
        assert_eq!(r.action, "member_confirmed");
        assert_eq!(s.records[r.record.unwrap()].last_confirmed, 5.0);

        let quiet = |s: &mut CortexStore, w: &MemberWrite<'_>| {
            s.dirty_slots.clear();
            let (rows, log) = (s.records.len(), s.supersession_log.len());
            let r = s.add_member(w);
            assert_eq!(r, outcome(CONFIRM_MISSED, None), "{}", w.member);
            assert_eq!(s.records.len(), rows, "{}", w.member);
            assert_eq!(s.supersession_log.len(), log, "{}", w.member);
            assert!(s.dirty_slots.is_empty(), "{}", w.member);
        };
        quiet(&mut s, &only("Switch 3", 6.0));
        quiet(&mut s, &only("Switch 2 OLED", 6.0));
        let removed = s.remove_member("user", "consoles", "Pixel 7", 7.0, None, false);
        assert_eq!(removed.action, "member_removed");
        quiet(&mut s, &only("Pixel 7", 8.0));
        assert_eq!(s.members("user", "consoles").len(), 1);
        let scalar = MemberWrite {
            confirm_only: true,
            ..add("user", "favourite console", "Switch 2", vec![1.0, 0.0], 9.0)
        };
        quiet(&mut s, &scalar);
        assert!(s.lookup("user", "favourite console").is_some());
        assert!(s.members("user", "favourite console").is_empty());
    }

    /// An agent's `memory_fact_set`.
    fn single(s: &mut CortexStore, value: &str, now: f64) {
        let w = MemberWrite {
            source: Source::Hand,
            deliberate: true,
            ..add("Team", "guests", value, vec![1.0], now)
        };
        s.write_fact(&w.as_fact(None)).unwrap();
    }

    /// The add of a dream over a note saved at `said_at`.
    fn dreamed(member: &str, now: f64, said_at: f64) -> MemberWrite<'_> {
        MemberWrite {
            dream: true,
            said_at: Some(said_at.into()),
            source: Source::Entry(1),
            ..add("Team", "guests", member, vec![1.0], now)
        }
    }

    /// An add that names the value somebody set makes a list of it only when
    /// its note is the newer word.
    #[test]
    fn an_older_add_of_the_same_value_makes_no_list() {
        for (said_at, action, entries) in [(5.0, "confirmed", 0), (15.0, "member_confirmed", 1)] {
            let mut s = CortexStore::default();
            single(&mut s, "Robin", 10.0);
            let got = s.add_member(&dreamed("Robin", 30.0, said_at));
            assert_eq!(got.action, action);
            assert_eq!(s.members("Team", "guests").len(), entries);
            assert_eq!(s.lookup("Team", "guests").is_some(), entries == 0);
        }
    }

    /// The dream named no note, and its batch reaches from before somebody's
    /// word to after it: an entry they took out waits as a question, also
    /// once the list is empty, and one they added stays.
    #[test]
    fn a_claim_without_a_note_waits_to_change_a_list() {
        for others in [&["Dana"][..], &[]] {
            let mut s = CortexStore::default();
            for name in others.iter().chain(&["Kim"]) {
                let by_hand = MemberWrite {
                    source: Source::Hand,
                    ..add("Team", "guests", name, vec![1.0], 10.0)
                };
                s.add_member(&by_hand);
            }
            let batch = |oldest, newest| Some(SaidAt { oldest, newest });
            let mut out = |said_at| s.older_removal("Team", "guests", "Kim", 15.0, said_at);
            assert_eq!(out(batch(5.0, 12.0)).map(|o| o.action), Some(OLDER_NOTE));
            assert_eq!(out(batch(11.0, 12.0)), None);
            let row = s.supersession_log.last().unwrap();
            assert_eq!(row["reason"], super::super::cortex_write::NO_NOTE_NAMED);

            s.remove_member("Team", "guests", "Kim", 20.0, None, false);
            let kim = s.records.iter_mut().find(|r| r.value == "Kim").unwrap();
            kim.provenance
                .push(super::super::sources::REMOVED_BY_HAND.into());
            let unsure = MemberWrite {
                said_at: batch(15.0, 25.0),
                ..dreamed("Kim", 30.0, 0.0)
            };
            assert_eq!(s.add_member(&unsure).action, "contested");
            assert_eq!(s.members("Team", "guests").len(), others.len());
            // The accept refuses, and the add it names settles the question.
            let accept = |s: &mut CortexStore| {
                let got = s.resolve(
                    "Team",
                    "guests",
                    true,
                    40.0,
                    "user",
                    None,
                    false,
                    None,
                    &Source::Hand,
                );
                got.map(|o| o.action)
            };
            assert_eq!(accept(&mut s), Some("refused"), "{others:?}");
            let back = add("Team", "guests", "Kim", vec![1.0], 50.0);
            assert_eq!(s.add_member(&back).action, "member_added");
            assert!(s.contenders_for("Team", "guests").is_empty());
            let marks = &s.members("Team", "guests").pop().unwrap().provenance;
            assert!(!marks.iter().any(|t| t == super::super::sources::LIST_ENTRY));
        }
    }

    /// An assistant's entry that waits beside a list stays an entry when the
    /// list is emptied before somebody accepts it.
    #[test]
    fn an_assistant_s_entry_that_waits_makes_no_single_value() {
        let mut s = CortexStore::default();
        s.add_member(&add("Team", "guests", "Kim", vec![1.0], 10.0));
        let proposed = MemberWrite {
            support: Some("assistant".into()),
            ..dreamed("Robin", 20.0, 15.0)
        };
        assert_eq!(s.add_member(&proposed).action, "contested");
        s.remove_member("Team", "guests", "Kim", 30.0, None, false);
        let got = s.resolve(
            "Team",
            "guests",
            true,
            40.0,
            "user",
            None,
            false,
            None,
            &Source::Hand,
        );
        assert_eq!(got.unwrap().action, "refused");
        assert!(s.lookup("Team", "guests").is_none());
    }

    /// The near miss: a value that waits for another reason where the same
    /// text was an entry once. An accept makes it the single value.
    #[test]
    fn a_value_that_was_an_entry_once_is_still_accepted() {
        let mut s = CortexStore::default();
        s.add_member(&add("Team", "guests", "Kim", vec![1.0], 10.0));
        s.remove_member("Team", "guests", "Kim", 20.0, None, false);
        s.records[0]
            .provenance
            .push(super::super::sources::REMOVED_BY_HAND.into());
        let kim = dreamed("Kim", 30.0, 25.0);
        let waits = FactWrite {
            force_contend: true,
            ..kim.as_fact(None)
        };
        assert_eq!(s.write_fact(&waits).unwrap().action, "contested");
        let got = s.resolve(
            "Team",
            "guests",
            true,
            40.0,
            "user",
            None,
            false,
            None,
            &Source::Hand,
        );
        assert_eq!(got.unwrap().action, "superseded");
        assert_eq!(s.lookup("Team", "guests").unwrap().value, "Kim");
    }

    /// A value that becomes the first entry of a list keeps when somebody
    /// last said it.
    #[test]
    fn a_value_made_a_list_keeps_its_last_word() {
        let mut s = CortexStore::default();
        single(&mut s, "Kim", 10.0);
        single(&mut s, "Kim", 40.0);
        let alex = MemberWrite {
            source: Source::Hand,
            deliberate: true,
            ..add("Team", "guests", "Alex", vec![0.5], 50.0)
        };
        assert_eq!(s.add_member(&alex).action, "member_added");
        let mut out =
            |said_at| s.older_removal("Team", "guests", "Kim", 60.0, Some(SaidAt::from(said_at)));
        assert_eq!(out(20.0).map(|o| o.action), Some(OLDER_NOTE));
        assert_eq!(out(45.0), None);
    }
}
