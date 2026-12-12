//! A cortex record's sources (#2377): which notes supplied it, and whether
//! a hand write backs it, recorded as reserved tokens in its `provenance`
//! list, so `memory_forget` retires only what the forgotten notes supplied.
//!
//! - `entry:<id>`: the dream wrote or confirmed the record from entry `id`.
//! - `hand`: a deliberate write (`memory_fact_set`, `memory_set_add`,
//!   `memory_fact_resolve`, their REST and Console routes, store-time
//!   promotion) created or confirmed it.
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
//!   existed. Nothing removes it. A rollback carries it onto the record it
//!   creates, never into an existing record, so it never reaches a record a
//!   live source backs.
//!
//! A writer settles its source under the write lock ([`settle`]), the lock
//! every forget holds throughout: a token naming an entry a forget has
//! removed is never stamped, whatever was read before the lock.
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
    /// tied to no entry, or any claim while traces are off. A record it
    /// creates carries no marker; on a known record it stamps
    /// `unattributed`, since something of unknown source now backs it.
    Unknown,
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

fn is_marker(token: &str) -> bool {
    token == HAND || entry_id(token).is_some()
}

/// A record's source tokens: its reserved tokens, as a rollback carries
/// them.
pub fn source_tokens(provenance: &[String]) -> Vec<String> {
    provenance
        .iter()
        .filter(|t| is_reserved(t))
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
            Source::None | Source::Unknown => Vec::new(),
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
            Source::Unknown => true,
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
    /// Gone from the bank: a forget (or a delete) removed it.
    Gone,
}

/// What a write may stamp once its source is checked under the write lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// Write with this source.
    Write(Source),
    /// A dream claim whose note is gone: write nothing.
    Forgotten(i64),
}

/// The entries `source` names: those a writer checks before stamping.
pub fn entries_named(source: &Source) -> Vec<i64> {
    match source {
        Source::Entry(id) => vec![*id],
        Source::Carry(tokens) => named_entries(tokens).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Settles a write's source against what the bank holds now, under the
/// write lock (`state` answers for each of [`entries_named`]): a claim from
/// an entry that is gone writes nothing; a carried record loses the tokens
/// of gone entries and, when that leaves it with no live source by the
/// forget's own rule ([`left_unsourced`]), gains `sources_forgotten`, as
/// the forget would have left it. Any other source is written as it is.
pub fn settle(source: Source, state: impl Fn(i64) -> EntryState) -> Settled {
    match source {
        Source::Entry(id) if state(id) == EntryState::Gone => Settled::Forgotten(id),
        Source::Carry(tokens) => {
            let gone: BTreeSet<i64> = named_entries(&tokens)
                .into_iter()
                .filter(|&e| state(e) == EntryState::Gone)
                .collect();
            if gone.is_empty() {
                return Settled::Write(Source::Carry(tokens));
            }
            let unsourced = left_unsourced(&tokens, &gone, |e| state(e) == EntryState::Live);
            let mut kept: Vec<String> = tokens
                .into_iter()
                .filter(|t| !entry_id(t).is_some_and(|e| gone.contains(&e)))
                .collect();
            if unsourced {
                mark_sources_forgotten(&mut kept);
            }
            Settled::Write(Source::Carry(kept))
        }
        other => Settled::Write(other),
    }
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
