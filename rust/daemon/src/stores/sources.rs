//! A cortex record's sources (#2377): which notes supplied it, and whether
//! a hand write backs it, recorded as reserved tokens in its `provenance`
//! list, so `memory_forget` retires only what the forgotten notes supplied.
//!
//! - `entry:<id>`: the dream wrote or confirmed the record from entry `id`.
//! - `hand`: a deliberate write (`memory_fact_set`, `memory_set_add`,
//!   `memory_fact_resolve`, their REST and Console routes, or store-time
//!   promotion from text whose note was not kept) created or confirmed it.
//!   Store-time promotion from a note that was kept names that note.
//! - `unattributed`: the record's source set is not known to be complete,
//!   because it was written before these tokens existed (it then carries no
//!   marker at all) or something of unknown source was merged into it.
//! - `sources_forgotten`: a forget left this record with no live source:
//!   every entry it named was forgotten or no longer live, and no hand
//!   write backs it. It is not a marker and changes no attribution: the
//!   record is judged by its other tokens exactly as without it (unknown
//!   when no marker is left; still known when it names an entry that is
//!   superseded but not forgotten). It records why, so a record whose every
//!   note was forgotten can be told from one written before the tokens
//!   existed. Nothing removes it. A rollback never restores a record whose
//!   sources were all forgotten ([`forgotten_only`]); one that has a live
//!   source again carries the mark onto the record it creates, never into
//!   an existing record.
//!
//! A writer settles its source under the write lock ([`settle`]), the lock
//! every forget holds throughout: a token naming a forgotten entry is never
//! stamped, whatever was read before the lock (a forget strips it from
//! every record first, and a settled carry drops it), and neither a dream
//! claim from an entry no longer in the bank nor a rollback of a record
//! whose sources were all forgotten writes anything. A token naming an
//! entry the capacity limit dropped can still travel with a record an
//! internal carry copies (a contender settled into the current value, a
//! scalar converted to a set); it names no live entry, so it backs nothing.
//!
//! A record's source set is **known** when it carries at least one marker
//! (`entry:<id>` or `hand`) and no `unattributed`; otherwise it is
//! **unknown**, and forget leaves it to the old-record rule. Nothing ever
//! removes `unattributed`, and every merge into a markerless record stamps
//! it first, so no later write can make an unknown record look complete.
//!
//! Only internal writers set these tokens, through [`Source`]; caller text
//! in `provenance` never carries one ([`is_reserved`], `clean_prov`).

use std::collections::BTreeSet;

use super::cortex_write::add_unique;

/// A direct removal. Use the prefix already reserved on older banks,
/// with a nonnumeric suffix so this never names a note. A removal is
/// not a source of the member and an undo never carries it forward.
pub const REMOVED_BY_HAND: &str = "entry:removed_by_hand";
pub const HAND: &str = "hand";
pub const UNATTRIBUTED: &str = "unattributed";
pub const ENTRY_PREFIX: &str = "entry:";
pub const SOURCES_FORGOTTEN: &str = "sources_forgotten";

/// Who a write speaks for, as its writer passes it (never from caller
/// text).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Source {
    /// An internal write that knows nothing of its source (a test seed, a
    /// repair). A record it creates carries no marker, so its source set is
    /// unknown; on an existing record it changes nothing.
    #[default]
    None,
    /// A dream claim from this entry.
    Entry(i64),
    /// A deliberate write by a user or agent.
    Hand,
    /// A write whose source is not known: a dream claim the extractor
    /// tied to no entry. A record it creates carries no marker; on a known
    /// record it stamps `unattributed`, since something of unknown source
    /// now backs it.
    Unknown,
    /// No reliable citation. Check all pulled entries before writing,
    /// without treating any of them as evidence.
    Batch(Vec<i64>),
    /// A dream claim from this entry while traces are off: written as
    /// [`Source::Unknown`], but only while the entry is still in the bank
    /// ([`settle`]), so a claim from a note forgotten mid-pass writes
    /// nothing whatever the traces setting.
    Untraced(i64),
    /// A dream claim from this entry that the entry does not state: the
    /// literal gate's confirm-only exemption (spec DR7). Checked as
    /// [`Source::Entry`] is ([`settle`]), so a claim from a note forgotten
    /// mid-pass writes nothing, but written as [`Source::None`]: the note
    /// is no source of the member it confirms.
    Uncited(i64),
    /// A rollback restoring a record it displaced: these are that record's
    /// tokens, carried as they were (none at all for a record written
    /// before the tokens existed, whose source set stays unknown).
    Carry(Vec<String>),
}

/// `entry:<id>` for `id`.
pub fn entry_token(id: i64) -> String {
    format!("{ENTRY_PREFIX}{id}")
}

/// The entry an `entry:<id>` token names: the exact form [`entry_token`]
/// writes, a positive id in canonical decimal, and nothing else.
pub fn entry_id(token: &str) -> Option<i64> {
    let digits = token.strip_prefix(ENTRY_PREFIX)?;
    let id: i64 = digits.parse().ok()?;
    (id > 0 && id.to_string() == digits).then_some(id)
}

/// A token in the reserved namespace: never accepted from caller text.
/// The whole `entry:` prefix is reserved, not only well-formed ids, so a
/// caller cannot plant a near-form a later reader might accept.
pub fn is_reserved(token: &str) -> bool {
    token == HAND
        || token == UNATTRIBUTED
        || token == SOURCES_FORGOTTEN
        || token.starts_with(ENTRY_PREFIX)
}

/// The name a promoted note leaves when its own source is none
/// ([`names_a_note`]).
pub const NOTE: &str = "note";

/// Whether `p`, on a record, is the name of a note promoted onto it: every
/// promotion leaves its note's source name (`store::promotion`), and the
/// rest of a record's provenance is these tokens and the dream's marks.
pub fn names_a_note(p: &str) -> bool {
    !p.is_empty()
        && !is_reserved(p)
        && p != "unbacked"
        && !["dream:", "quarantine:", "span:", "ep:", "src:"]
            .iter()
            .any(|mark| p.starts_with(mark))
}

fn is_marker(token: &str) -> bool {
    token == HAND || entry_id(token).is_some()
}

/// A record's source tokens: its reserved tokens, as a rollback carries
/// them.
pub fn source_tokens(provenance: &[String]) -> Vec<String> {
    provenance
        .iter()
        .filter(|t| is_reserved(t) && *t != REMOVED_BY_HAND)
        .cloned()
        .collect()
}

/// What forget may conclude about a record's sources.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Attribution {
    /// Written before the tokens existed, or merged with something of
    /// unknown source: the old-record rule decides.
    Unknown,
    /// Every source of the record: the entries that supplied it, and
    /// whether a hand write backs it.
    Known { entries: BTreeSet<i64>, hand: bool },
}

pub fn attribution(provenance: &[String]) -> Attribution {
    if provenance.iter().any(|t| t == UNATTRIBUTED) || !provenance.iter().any(|t| is_marker(t)) {
        return Attribution::Unknown;
    }
    Attribution::Known {
        entries: provenance.iter().filter_map(|t| entry_id(t)).collect(),
        hand: provenance.iter().any(|t| t == HAND),
    }
}

impl Source {
    /// The tokens this source adds. `Carry` adds the carried record's
    /// reserved tokens and nothing else.
    fn tokens(&self) -> Vec<String> {
        match self {
            Source::None
            | Source::Unknown
            | Source::Batch(_)
            | Source::Untraced(_)
            | Source::Uncited(_) => Vec::new(),
            Source::Entry(id) => vec![entry_token(*id)],
            Source::Hand => vec![HAND.to_string()],
            // The mark is the carried record's own history, not a source:
            // `stamp_new` alone puts it on the record a rollback creates.
            Source::Carry(tokens) => source_tokens(tokens)
                .into_iter()
                .filter(|t| t != SOURCES_FORGOTTEN)
                .collect(),
        }
    }

    /// Whether merging this source makes a record's source set unknown: a
    /// write of unknown source, or a carried record whose own set was
    /// unknown.
    fn unknown(&self) -> bool {
        match self {
            Source::Unknown | Source::Batch(_) | Source::Untraced(_) => true,
            Source::Carry(t) => attribution(t) == Attribution::Unknown,
            _ => false,
        }
    }
}

/// The sources of a record created by this write: the write's own tokens.
/// `Source::None`, `Source::Unknown` and a carried record with no marker
/// leave it markerless (unknown). A carried record's `sources_forgotten`
/// comes with it onto the record a rollback creates.
pub fn stamp_new(provenance: &mut Vec<String>, source: &Source) {
    for t in source.tokens() {
        add_unique(provenance, &t);
    }
    if let Source::Carry(carried) = source
        && sources_forgotten(carried)
    {
        mark_sources_forgotten(provenance);
    }
}

/// A write that confirms, joins or otherwise lands on an existing record:
/// if the record has no marker (written before the tokens existed), or the
/// incoming source set is unknown, the record first becomes `unattributed`;
/// then the incoming tokens join. `Source::None` changes nothing, and nor
/// does an unknown source on a markerless record (both unknown). A carried
/// `sources_forgotten` never joins: it describes the carried record, not
/// this one.
pub fn merge(provenance: &mut Vec<String>, source: &Source) {
    let incoming = source.tokens();
    let has_marker = provenance.iter().any(|t| is_marker(t));
    // Nothing joins: a markerless record is unknown already and stays so
    // (any marker that later joins stamps it first), so only a known
    // record taking an unknown source changes.
    if incoming.is_empty() && !(source.unknown() && has_marker) {
        return;
    }
    if source.unknown() || !has_marker {
        add_unique(provenance, UNATTRIBUTED);
    }
    for t in incoming {
        add_unique(provenance, &t);
    }
}

/// Every entry a record names, known or not: the ids whose liveness a
/// forget must look up.
pub fn named_entries(provenance: &[String]) -> BTreeSet<i64> {
    provenance.iter().filter_map(|t| entry_id(t)).collect()
}

/// Whether the record names any of the `forgotten` entries, Known or not:
/// a record forget keeps loses those tokens ([`forgotten_tokens`]).
pub fn names_any(provenance: &[String], forgotten: &BTreeSet<i64>) -> bool {
    provenance
        .iter()
        .any(|t| entry_id(t).is_some_and(|e| forgotten.contains(&e)))
}

/// The `entry:<id>` tokens of the `forgotten` entries, as both halves of a
/// forget remove them from the records it keeps.
pub fn forgotten_tokens(forgotten: &BTreeSet<i64>) -> Vec<String> {
    forgotten.iter().map(|&id| entry_token(id)).collect()
}

/// One record's fate when the entries `forgotten` are forgotten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// No forgotten entry supplied it, or something still does.
    Keep,
    /// Every source it had is gone; the forgotten entry named in the
    /// retirement reason (the smallest that supplied it).
    Retire(i64),
    /// Its source set is unknown: the old-record rule decides. Any
    /// `entry:<id>` tokens it carries are evidence that rule may use or
    /// ignore, never a reason to treat the set as known.
    Old,
}

/// The token rule: a record a hand write backs is kept; one of unknown
/// source goes to the old-record rule; one with a known source set retires
/// when a forgotten entry supplied it and every entry that supplied it is
/// forgotten or no longer live. `live(id)` answers
/// whether an entry outside `forgotten` still exists unsuperseded.
pub fn verdict(
    provenance: &[String],
    forgotten: &BTreeSet<i64>,
    live: impl Fn(i64) -> bool,
) -> Verdict {
    // A hand write backs it: kept, whatever else it carries, an unknown
    // source set included.
    if provenance.iter().any(|t| t == HAND) {
        return Verdict::Keep;
    }
    match attribution(provenance) {
        Attribution::Unknown => Verdict::Old,
        Attribution::Known { hand: true, .. } => Verdict::Keep,
        Attribution::Known { entries, .. } => {
            let Some(named) = entries.intersection(forgotten).next().copied() else {
                return Verdict::Keep;
            };
            if entries.iter().all(|e| forgotten.contains(e) || !live(*e)) {
                Verdict::Retire(named)
            } else {
                Verdict::Keep
            }
        }
    }
}

/// What a writer found, under the write lock, of an entry its source names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryState {
    /// Present and not superseded.
    Live,
    /// Present but superseded: no longer a live source, never stripped.
    Superseded,
    /// Still a source for undo like any other superseded entry, but no
    /// longer an input to extraction.
    SupersededDigest,
    /// Deleted by a forget in this process, or a digest retired by a forget.
    Forgotten,
    /// No longer in the bank, not by a forget this process ran: the
    /// capacity limit dropped it (or a forget before a restart, whose
    /// tokens that forget already stripped).
    Gone,
}

impl EntryState {
    pub fn dream_input(self) -> bool {
        matches!(self, Self::Live | Self::Superseded)
    }
}

/// What a write may stamp once its source is checked under the write lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// Write with this source.
    Write(Source),
    /// Write nothing: a dream claim whose note is gone (its id), or a
    /// rollback carrying a record whose sources were all forgotten (the
    /// first entry this settle found gone, if any).
    Forgotten(Option<i64>),
}

/// The entries `source` names: those a writer checks before stamping.
pub fn entries_named(source: &Source) -> Vec<i64> {
    match source {
        Source::Entry(id) | Source::Untraced(id) | Source::Uncited(id) => vec![*id],
        Source::Batch(ids) => ids.clone(),
        Source::Carry(tokens) => named_entries(tokens).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Settles a write's source against what the bank holds now, under the
/// write lock (`state` answers for each of [`entries_named`]): a claim from
/// an entry that is gone writes nothing, an untraced claim from a live one
/// is written as of unknown source, and an uncited one as naming none. A carried record loses the tokens
/// of gone entries and, when that leaves it with no live source by the
/// forget's own rule ([`left_unsourced`]), gains `sources_forgotten`, as
/// the forget would have left it; a carried record whose sources were then
/// all forgotten ([`forgotten_only`]) is not restored. Any other source is
/// written as it is.
pub fn settle(source: Source, state: impl Fn(i64) -> EntryState) -> Settled {
    let unavailable = |e| !state(e).dream_input();
    match source {
        Source::Entry(id) | Source::Untraced(id) | Source::Uncited(id) if unavailable(id) => {
            Settled::Forgotten(Some(id))
        }
        Source::Batch(ids) => match ids.into_iter().find(|&id| unavailable(id)) {
            Some(id) => Settled::Forgotten(Some(id)),
            None => Settled::Write(Source::Unknown),
        },
        Source::Untraced(_) => Settled::Write(Source::Unknown),
        Source::Uncited(_) => Settled::Write(Source::None),
        Source::Carry(tokens) => {
            let forgotten: BTreeSet<i64> = named_entries(&tokens)
                .into_iter()
                .filter(|&e| state(e) == EntryState::Forgotten)
                .collect();
            let mut kept = tokens;
            if !forgotten.is_empty()
                && left_unsourced(&kept, &forgotten, |e| state(e) == EntryState::Live)
            {
                mark_sources_forgotten(&mut kept);
            }
            // A dropped entry's token goes whatever dropped it; only a
            // forget's marks the record.
            kept.retain(|t| {
                !entry_id(t)
                    .is_some_and(|e| matches!(state(e), EntryState::Forgotten | EntryState::Gone))
            });
            if forgotten_only(&kept, |e| state(e) == EntryState::Live) {
                return Settled::Forgotten(forgotten.first().copied());
            }
            Settled::Write(Source::Carry(kept))
        }
        other => Settled::Write(other),
    }
}

/// Whether a record's sources were all forgotten: a forget marked it
/// `sources_forgotten`, and nothing has backed it since (no `hand`, no
/// `unattributed`, no entry that is live). A record written before the
/// tokens carries no mark and is never one, so the old-record rule keeps it.
pub fn forgotten_only(provenance: &[String], live: impl Fn(i64) -> bool) -> bool {
    sources_forgotten(provenance)
        && !provenance.iter().any(|t| t == HAND || t == UNATTRIBUTED)
        && !named_entries(provenance).into_iter().any(live)
}

/// Whether forgetting `forgotten` leaves the record with no live source at
/// all: the token rule would retire it if it were current
/// ([`Verdict::Retire`]). A forget marks every such record it keeps or
/// retires, history included ([`mark_sources_forgotten`]).
pub fn left_unsourced(
    provenance: &[String],
    forgotten: &BTreeSet<i64>,
    live: impl Fn(i64) -> bool,
) -> bool {
    matches!(verdict(provenance, forgotten, live), Verdict::Retire(_))
}

/// Stamps `sources_forgotten` on a record [`left_unsourced`] by a forget,
/// after its forgotten tokens are removed. Returns whether it was added.
pub fn mark_sources_forgotten(provenance: &mut Vec<String>) -> bool {
    if sources_forgotten(provenance) {
        return false;
    }
    provenance.push(SOURCES_FORGOTTEN.to_string());
    true
}

/// Whether a forget left the record with no live source
/// ([`mark_sources_forgotten`]).
pub fn sources_forgotten(provenance: &[String]) -> bool {
    provenance.iter().any(|t| t == SOURCES_FORGOTTEN)
}

#[cfg(test)]
#[path = "sources_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sources_store_tests.rs"]
mod store_tests;
