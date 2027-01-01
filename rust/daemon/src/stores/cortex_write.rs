//! The cortex write primitives (`memory/cortex.py` `CortexStore.write_fact`
//! and its helpers). Every mutation marks its slot in `dirty_slots`; every
//! audit row marks `meta_dirty` (`_log`). Persistence is `cortex_sync.rs`.
//!
//! `memory_fact_set` passes support in {user, action, agent}, no stance, no
//! provenance, never `force_contend`, never `dream`. The other inputs (the
//! quarantine park, the dream guards and tier marks, the assistant-origin
//! park, stance and provenance) are ported for the dream's claim writes,
//! which reach them through `fact_set::cortex_write`.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::cortex::{
    CortexRecord, CortexStore, SlotKey, norm_key, py_casefold, py_isspace, slot_key,
};
use crate::labels::Resolved;

/// `SUPERSESSION_LOG_CAP` (`cortex.py:148`).
pub const SUPERSESSION_LOG_CAP: usize = 200;
/// `_ECHO_CONTAINMENT`, `_ECHO_MIN_TOKENS` (`cortex.py:83-94`).
const ECHO_CONTAINMENT: f64 = 0.75;
const ECHO_MIN_TOKENS: usize = 3;
/// Negation on either side means the values can disagree: Python's five
/// (`_ECHO_NEGATORS`), the other negating words, and contractions written
/// without their apostrophe; `has_negating_contraction` finds "n't" (#1924).
#[rustfmt::skip]
const ECHO_NEGATORS: [&str; 28] = [
    "not", "no", "never", "none", "without", "nor", "neither", "nobody", "nothing", "nowhere",
    "cannot", "dont", "doesnt", "didnt", "isnt", "arent", "wasnt", "werent", "hasnt",
    "havent", "hadnt", "cant", "couldnt", "wouldnt", "shouldnt", "wont", "mustnt", "aint",
];
/// Words that state a quantity. A value that adds one, or drops one the
/// current value has, changes the quantity ("twenty-one" to "twenty"), so
/// it is not an echo; digit-bearing tokens count the same way (#1924).
#[rustfmt::skip]
const ECHO_QUANTITY_WORDS: [&str; 109] = [
    // cardinals (every `dream::gates::SPELLED_NUMBERS` word) and scale words
    "zero", "nil", "nought", "one", "two", "three", "four", "five", "six", "seven", "eight",
    "nine", "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen",
    "seventeen", "eighteen", "nineteen", "twenty", "thirty", "forty", "fifty", "sixty",
    "seventy", "eighty", "ninety", "hundred", "thousand", "million", "billion", "trillion",
    "dozen",
    // plurals of the scale words and decades ("in her fifties")
    "hundreds", "thousands", "millions", "billions", "trillions", "dozens", "teens",
    "twenties", "thirties", "forties", "fifties", "sixties", "seventies", "eighties",
    "nineties",
    // ordinals
    "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
    "tenth", "eleventh", "twelfth", "thirteenth", "fourteenth", "fifteenth", "sixteenth",
    "seventeenth", "eighteenth", "nineteenth", "twentieth", "thirtieth", "fortieth",
    "fiftieth", "sixtieth", "seventieth", "eightieth", "ninetieth", "hundredth",
    "thousandth", "millionth", "billionth",
    // fractions (ordinal plurals) and halves and quarters
    "half", "halves", "quarter", "quarters", "thirds", "fourths", "fifths", "sixths",
    "sevenths", "eighths", "ninths", "tenths", "hundredths", "thousandths",
    // multipliers and counts
    "once", "twice", "thrice", "double", "doubled", "triple", "tripled", "quadruple",
    "quadrupled", "single", "couple", "pair", "pairs",
];
/// Words that place a value in time or measure it. Like a quantity, a
/// value that adds one or drops one is not an echo ("from Monday to
/// Friday" to "Monday", "daily" to "weekly").
#[rustfmt::skip]
const ECHO_MEASURE_WORDS: [&str; 167] = [
    // months, weekdays and their abbreviations
    "january", "february", "march", "april", "may", "june", "july", "august", "september",
    "october", "november", "december", "jan", "feb", "mar", "apr", "jun", "jul", "aug",
    "sep", "sept", "oct", "nov", "dec", "monday", "tuesday", "wednesday", "thursday",
    "friday", "saturday", "sunday", "mon", "tue", "tues", "wed", "thu", "thur", "thurs",
    "fri", "sat", "sun", "weekday", "weekdays", "weekend", "weekends",
    // seasons, relative days and parts of the day
    "spring", "summer", "autumn", "fall", "winter", "today", "tomorrow", "yesterday",
    "tonight", "morning", "afternoon", "evening", "night", "midnight", "noon",
    // time units
    "seconds", "minute", "minutes", "hour", "hours", "day", "days", "week", "weeks",
    "fortnight", "fortnights", "month", "months", "year", "years", "decade", "decades",
    "century", "centuries", "sec", "secs", "min", "mins", "hr", "hrs", "ms",
    // frequencies
    "hourly", "daily", "nightly", "weekly", "fortnightly", "biweekly", "monthly",
    "quarterly", "yearly", "annually", "annual", "always", "often", "sometimes", "rarely",
    "usually", "occasionally", "seldom",
    // measurement units and currencies
    "km", "kilometre", "kilometres", "kilometer", "kilometers", "metre", "metres", "meter",
    "meters", "cm", "mm", "mile", "miles", "foot", "feet", "inch", "inches", "kg",
    "kilogram", "kilograms", "gram", "grams", "lb", "lbs", "pound", "pounds", "ounce",
    "ounces", "oz", "litre", "litres", "liter", "liters", "ml", "kb", "mb", "gb", "tb",
    "kib", "mib", "gib", "tib", "hz", "khz", "mhz", "ghz", "percent", "degrees", "celsius",
    "fahrenheit", "dollar", "dollars", "cent", "cents", "euro", "euros", "yen", "usd",
    "aud", "eur", "gbp", "nzd", "cad",
];
/// Other words that carry a value: a value that adds one is not an echo,
/// while dropping one only says less (the richer current value is kept).
#[rustfmt::skip]
const ECHO_VALUE_WORDS: [&str; 82] = [
    // quantifiers and comparatives
    "all", "some", "most", "many", "few", "fewer", "several", "every", "more", "less",
    "least", "much", "higher", "lower", "larger", "smaller", "bigger", "faster", "slower",
    "increase", "increased", "decrease", "decreased", "better", "worse",
    // order in time
    "before", "after", "earlier", "later", "next", "last", "previous", "ago", "early",
    "late",
    // states and their opposites
    "true", "false", "yes", "on", "off", "enabled", "disabled", "enable", "disable", "open",
    "closed", "active", "inactive", "online", "offline", "up", "down", "allowed", "denied",
    "blocked", "pass", "passed", "fail", "failed", "success", "failure", "valid", "invalid",
    "required", "optional", "public", "private", "new", "old", "same", "different",
    // tense and modality
    "was", "were", "had", "did", "will", "would", "might", "could", "should", "must", "can",
];
/// `_DIRECT_TIERS` (`cortex.py:210`).
const DIRECT_TIERS: [&str; 2] = ["user", "action"];
/// The refusal `write_fact` raises at a set-valued slot (`cortex.py:503`).
pub const SET_SLOT_REFUSAL: &str =
    "slot holds a set; use add_member/remove_member \u{2014} scalar writes are rejected";

/// The confidence of a deliberate write that names none, and so the most a
/// value said once has.
const SAID_ONCE: f64 = 0.8;
/// The action of a dream claim whose note is older than a deliberate word on
/// the same thing: nothing was written.
pub const OLDER_NOTE: &str = "older_note";

/// Why a claim is an [`OLDER_NOTE`], in the change log: its note is older.
const SAID_BEFORE: &str = "said_before_the_correction";
/// The dream named no note for the claim, and the correction was said between
/// the oldest and the newest it can come from ([`SaidAt`]).
pub(super) const NO_NOTE_NAMED: &str = "no_note_named";

/// When what a dream claim says was said: the time its note was saved, or for
/// a claim tied to no note the times of the oldest and the newest note of its
/// batch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SaidAt {
    pub oldest: f64,
    pub newest: f64,
}

impl From<f64> for SaidAt {
    fn from(note: f64) -> SaidAt {
        SaidAt {
            oldest: note,
            newest: note,
        }
    }
}

impl SaidAt {
    /// Why somebody's word on `r` holds against the claim.
    pub(super) fn why_not(self, r: &CortexRecord) -> &'static str {
        if said_after(r, self.newest) {
            SAID_BEFORE
        } else {
            NO_NOTE_NAMED
        }
    }
}

/// `_norm_value` (`cortex.py:73`): strip and casefold.
pub fn norm_value(s: &str) -> String {
    py_casefold(s.trim_matches(py_isspace))
}

/// The same text apart from outer spaces, which is what a deliberate write
/// must repeat to confirm a value ([`FactWrite::deliberate`]).
pub(super) fn same_text(a: &str, b: &str) -> bool {
    a.trim_matches(py_isspace) == b.trim_matches(py_isspace)
}

/// `_norm_freshness` (`cortex.py:62`): a known class, else `evergreen`.
pub fn norm_freshness(c: &str) -> String {
    let c = py_casefold(c.trim_matches(py_isspace));
    if ["evergreen", "slow", "volatile"].contains(&c.as_str()) {
        c
    } else {
        "evergreen".into()
    }
}

/// `_norm_support` (`cortex.py:199`): a known tier, else None.
pub fn norm_support(s: Option<&str>) -> Option<&'static str> {
    let s = py_casefold(s.unwrap_or("").trim_matches(py_isspace));
    super::cortex::SUPPORT_PRECEDENCE
        .into_iter()
        .find(|t| *t == s)
}

/// `_rank` (`cortex.py:265`): the provenance tier rank; unknown is 0.
pub(super) fn rank(origin: Option<&str>) -> i32 {
    match py_casefold(origin.unwrap_or("").trim_matches(py_isspace)).as_str() {
        "user" => 3,
        "action" => 2,
        "agent" => 1,
        _ => 0,
    }
}

/// ASCII alphanumeric runs (`_VALUE_TOKEN_RE`, `[A-Za-z0-9]+`).
fn value_tokens(s: &str) -> std::collections::BTreeSet<&str> {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect()
}

/// A token that must match between the values, keyed so that a spelled
/// cardinal and its digits agree ("six" and "6"): digit-bearing tokens,
/// quantity words and measure words. None for any other token.
fn measured_key(t: &str) -> Option<&str> {
    if let Some((_, digits)) = crate::dream::gates::SPELLED_NUMBERS
        .iter()
        .find(|(w, _)| *w == t)
    {
        return Some(digits);
    }
    (t.bytes().any(|b| b.is_ascii_digit())
        || ECHO_QUANTITY_WORDS.contains(&t)
        || ECHO_MEASURE_WORDS.contains(&t))
    .then_some(t)
}

/// The measured keys of `s`, in the order and as often as it states them.
fn measured_keys(s: &str) -> Vec<&str> {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .filter_map(measured_key)
        .collect()
}

/// A negating contraction ("doesn't"): "n't", with either the ASCII or the
/// typographic apostrophe, not followed by a letter or digit. Tokenising
/// would leave a bare `t`, which an initial ("T. Rex") leaves too.
fn has_negating_contraction(s: &str) -> bool {
    ["n't", "n\u{2019}t"].iter().any(|pat| {
        s.match_indices(pat)
            .any(|(i, m)| !s[i + m.len()..].starts_with(|c: char| c.is_ascii_alphanumeric()))
    })
}

/// Whether `new` adds a name `cur` lacks: a capitalised token of two or
/// more characters ("Perth", "AWS") absent from `cur`'s tokens. Sentence
/// case capitalises the first token too, so it counts only when no token
/// of `cur` shares its first four letters ("Plans" for "Planning"); an
/// all-capitals initialism of consecutive words of `cur` ("AWS" for
/// "Amazon Web Services") is not new.
fn adds_name(new: &str, ct: &std::collections::BTreeSet<&str>, cur_words: &[&str]) -> bool {
    new.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .enumerate()
        .any(|(i, t)| {
            if t.len() < 2 || !t.starts_with(|c: char| c.is_ascii_uppercase()) {
                return false;
            }
            let low = t.to_ascii_lowercase();
            if ct.contains(low.as_str()) {
                return false;
            }
            let initialism = t.bytes().all(|b| b.is_ascii_uppercase())
                && cur_words.windows(t.len()).any(|w| {
                    w.iter()
                        .zip(low.bytes())
                        .all(|(word, b)| word.as_bytes()[0] == b)
                });
            if initialism {
                return false;
            }
            i > 0 || stem4(&low).is_none_or(|s| !ct.iter().any(|&c| stem4(c) == Some(s)))
        })
}

/// A token's first four characters, when it has four.
fn stem4(t: &str) -> Option<&str> {
    t.get(..4)
}

/// `_is_compression_echo` (`cortex.py:97`): `new` is a strictly shorter
/// restatement whose tokens (at least three) are nearly all in `cur`, with
/// no negator on either side, and that changes no value: the two hold the
/// same quantities and measure words, in the same order and as often (a
/// spelled cardinal matching its digits), and `new` adds no other value word
/// and no name. A number `cur` says once more is not let pass: every rule
/// tried for that let a swapped date or score pass too (#2357).
/// Python checked only for a novel digit-bearing token, so a correction that
/// spelled its number ("six months" to "nine months") was confirmed and the
/// old value kept (#1924).
pub fn is_compression_echo(new: &str, cur: &str) -> bool {
    let (ns, cs) = (norm_value(new), norm_value(cur));
    if ns.is_empty() || ns.chars().count() >= cs.chars().count() {
        return false;
    }
    let nt = value_tokens(&ns);
    if nt.len() < ECHO_MIN_TOKENS {
        return false;
    }
    let ct = value_tokens(&cs);
    if nt
        .iter()
        .chain(ct.iter())
        .any(|t| ECHO_NEGATORS.contains(t))
        || has_negating_contraction(&ns)
        || has_negating_contraction(&cs)
    {
        return false;
    }
    let cur_words: Vec<&str> = cs
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    if measured_keys(&ns) != measured_keys(&cs)
        || nt.difference(&ct).any(|t| ECHO_VALUE_WORDS.contains(t))
        || adds_name(new.trim(), &ct, &cur_words)
    {
        return false;
    }
    nt.intersection(&ct).count() as f64 / nt.len() as f64 >= ECHO_CONTAINMENT
}

/// `_pick` (`cortex.py:237`): `INHERIT` takes the landing record's label,
/// an explicit value (None clears) wins.
fn pick(label: &Resolved, inherit: Option<&Option<String>>) -> Option<String> {
    match label {
        Resolved::Inherit => inherit.cloned().flatten(),
        Resolved::Set(v) => v.clone(),
    }
}

/// Python `max(a, b)` / `min(a, b)` on floats: the first unless the second
/// is strictly greater / smaller.
pub(super) fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}
pub(super) fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

pub(super) fn add_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

/// `_mark_tier(rec, sup, dream)` (`cortex.py:227`), called before adding
/// `sup`: a direct write at a user or action tier clears that tier's dream
/// mark; a dream write marks a user or action tier the record lacks.
pub(super) fn mark_tier(rec: &mut CortexRecord, sup: &str, dream: bool) {
    if !DIRECT_TIERS.contains(&sup) {
        return;
    }
    let mark = format!("dream:{sup}");
    if !dream {
        rec.provenance.retain(|p| *p != mark);
    } else if !rec.support.iter().any(|s| s == sup) && !crate::mutants::active("dream-no-tier-mark")
    {
        add_unique(&mut rec.provenance, &mark);
    }
}

/// The `dream:<tier>` mark a new record gets when a dream write is the one
/// giving it a user or action tier (`cortex.py:706`, `:1029`, `:1323`).
pub(super) fn mark_new_record(rec: &mut CortexRecord, sup: Option<&str>, dream: bool) {
    if let Some(sup) = sup
        && dream
        && DIRECT_TIERS.contains(&sup)
        && !crate::mutants::active("dream-no-tier-mark")
    {
        add_unique(&mut rec.provenance, &format!("dream:{sup}"));
    }
}

/// `direct_backed` (`cortex.py:213`): a user or action tier backs the
/// record without its dream mark.
pub fn direct_backed(rec: Option<&CortexRecord>) -> bool {
    rec.is_some_and(|r| {
        DIRECT_TIERS.iter().any(|t| {
            r.support.iter().any(|s| s == t) && !r.provenance.contains(&format!("dream:{t}"))
        })
    })
}

/// A tool, REST or Console write made or confirmed the record.
pub(crate) fn by_hand(r: &CortexRecord) -> bool {
    r.provenance.iter().any(|t| t == super::sources::HAND)
}

/// When somebody last said the value deliberately, or the newest note a dream
/// confirmed it from was saved. On a record with the hand mark every write
/// that is nobody's word keeps `last_confirmed` at that time: a dream's confirm
/// ([`confirmed_at`]), a dream that makes a parked value current
/// ([`CortexStore::settle_matching_contender`]) and a list made of the value.
/// Where it equals `asserted_at` the record was written then, or stamped by an
/// undo, which keeps the time in `valid_time`.
pub(crate) fn said_by_hand(r: &CortexRecord) -> Option<f64> {
    by_hand(r).then_some(match r.valid_time {
        Some(since) if since != 0.0 && r.last_confirmed == r.asserted_at => since,
        _ => r.last_confirmed,
    })
}

/// Whether somebody said the value of `r` after the note of a dream claim.
pub(super) fn said_after(r: &CortexRecord, note: f64) -> bool {
    said_by_hand(r).is_some_and(|t| t > note)
}

/// `last_confirmed` after a confirm: now, but for a dream's confirm of what
/// somebody said the time of its note. A value a dream confirmed today would
/// otherwise outlive a newer note the next dream reads.
pub(crate) fn confirmed_at(
    r: &CortexRecord,
    now: f64,
    dream: bool,
    said_at: Option<SaidAt>,
) -> f64 {
    if dream && by_hand(r) {
        said_at.map_or(r.last_confirmed, |t| py_max(r.last_confirmed, t.newest))
    } else {
        now
    }
}

/// `_clean_prov` (`cortex.py:220`): incoming provenance without empty
/// entries or `dream:*` tokens (only the `dream` flag adds a mark), as a
/// set (first occurrence kept). The reserved source tokens
/// ([`is_reserved`](super::sources::is_reserved): `entry:*`, `hand`,
/// `unattributed`, `sources_forgotten`) are dropped too: only a writer's typed
/// [`Source`](super::sources::Source) sets them (#2377), so caller text can
/// never make a record retirable or unretirable.
pub(crate) fn clean_prov(provenance: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for p in provenance {
        if !p.is_empty() && !p.starts_with("dream:") && !super::sources::is_reserved(p) {
            add_unique(&mut out, p);
        }
    }
    out
}

/// `rec.provenance |= _clean_prov(provenance)`.
pub(super) fn union_prov(rec: &mut CortexRecord, provenance: &[String]) {
    for p in clean_prov(provenance) {
        add_unique(&mut rec.provenance, &p);
    }
}

/// One fact write, as `service.cortex_write` hands it to
/// `CortexStore.write_fact`.
pub struct FactWrite<'a> {
    pub entity: &'a str,
    pub attribute: &'a str,
    pub value: &'a str,
    pub raw: Map<String, Value>,
    pub embedding: Arc<[f32]>,
    pub slot_embedding: Option<Arc<[f32]>>,
    pub confidence: f64,
    /// The normalised support tier (`_norm_support`).
    pub support: Option<&'static str>,
    /// `time.time()` at the write; also its `tx_time` and `valid_time`.
    pub now: f64,
    pub hlc: (i64, i64),
    pub writer_id: Option<String>,
    pub session_id: Option<String>,
    pub freshness_class: String,
    pub authority: Resolved,
    pub distortion_tolerance: Resolved,
    /// The incoming provenance as passed (`_clean_prov` runs at each use).
    pub provenance: Vec<String>,
    /// Who the write speaks for: the source tokens it stamps on a record
    /// it creates and merges into one it lands on (#2377).
    pub source: super::sources::Source,
    /// The v29 stance; it follows the latest asserting write.
    pub stance: Option<String>,
    /// The consolidation quarantine: park a conflicting or new value.
    pub force_contend: bool,
    /// A dream claim write.
    pub dream: bool,
    /// When the note a dream claim comes from was saved; None for every
    /// other write.
    pub said_at: Option<SaidAt>,
    /// Somebody named the slot and the value in the call: only the bindings
    /// of `memory_fact_set`, `memory_set_add` and `POST /api/facts/set` set
    /// it. Such a write confirms a value only with the same text
    /// ([`same_text`]); any other spelling or shorter wording is a new value.
    /// Everything the daemon reads out of a note by itself leaves it false.
    pub deliberate: bool,
}

/// The record a `_log` row is written against: its slot, its value
/// (`old_value`) and its confidence (the base of `confidence_delta`).
pub(crate) struct LogAnchor {
    pub entity: Value,
    pub attribute: Value,
    pub value: Value,
    pub confidence: f64,
}

impl LogAnchor {
    pub(super) fn of(r: &CortexRecord) -> LogAnchor {
        LogAnchor {
            entity: r.field("entity", &r.entity),
            attribute: r.field("attribute", &r.attribute),
            value: r.field("value", &r.value),
            confidence: r.confidence,
        }
    }
}

/// The rest of a `_log` call.
pub(crate) struct LogRow<'a> {
    pub new_value: Value,
    pub new_conf: f64,
    pub t: f64,
    pub decision: &'a str,
    pub reason: &'a str,
    pub writer_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
}

/// `WriteResult`: the action and the record it names (an index into
/// `records`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteOutcome {
    pub action: &'static str,
    pub record: usize,
}

impl CortexStore {
    /// The configuration `CortexStore.__init__` takes, and the resident
    /// supersession log and dream cursor `hydrate_cortex` loads
    /// (`storage/sync.py:312-313`) from the startup metadata.
    pub fn configure(&mut self, cfg: &crate::config::CortexConfig, metadata: &Value) {
        self.protect_provenance = cfg.protect_provenance;
        self.supersede_confidence_margin = cfg.supersede_confidence_margin;
        self.reinforce_rate = cfg.reinforce_rate;
        self.supersession_log = metadata["cortex_supersession_log"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        self.dream_cursor = metadata["cortex_dream_cursor"].as_f64().unwrap_or(0.0);
    }

    /// `_active_contender(key)`: the first `contested` record at the slot.
    pub(super) fn active_contender(&self, key: &SlotKey) -> Option<usize> {
        self.contested
            .get(key)?
            .iter()
            .copied()
            .find(|&i| self.records[i].status == "contested")
    }

    /// Whether the write says the value the record at `i` holds: the same
    /// text for a deliberate write, any capitals for every other.
    pub(super) fn says(&self, w: &FactWrite<'_>, i: usize) -> bool {
        let value = &self.records[i].value;
        if w.deliberate {
            same_text(value, w.value)
        } else {
            norm_value(value) == norm_value(w.value)
        }
    }

    fn reinforce(&self, c: f64) -> f64 {
        py_min(1.0, c + (1.0 - c) * self.reinforce_rate)
    }

    /// `_reinforce` then `min(1, max(.., confidence))`, as confirm does.
    pub(super) fn confirmed_confidence(&self, old: f64, confidence: f64) -> f64 {
        if crate::mutants::active("mcp-fact-set-no-confirm-reinforce") {
            return py_max(old, confidence);
        }
        py_min(1.0, py_max(self.reinforce(old), confidence))
    }

    /// `_should_supersede` (`cortex.py:715`): HLC order first, the wall
    /// clock only to break an HLC tie, then the confidence margin.
    /// For a deliberate write the current value counts as no surer than a
    /// value said once ([`SAID_ONCE`]), however often it was confirmed: the
    /// margin then parks only a writer who is unsure (#2838).
    fn should_supersede(&self, cur: &CortexRecord, w: &FactWrite<'_>) -> bool {
        let sure = if w.deliberate {
            py_min(cur.confidence, SAID_ONCE)
        } else {
            cur.confidence
        };
        self.not_older(cur, w.hlc, w.now) && w.confidence >= sure - self.supersede_confidence_margin
    }

    /// The record at `key` that shows a deliberate word on `value` said after
    /// the note of a dream claim (#2842): the current value or list entry the
    /// claim would change, or the entry somebody took out of the list. The
    /// claim then changes nothing. `removes`: the claim takes `value` out.
    pub(crate) fn outdated_by(
        &self,
        key: &SlotKey,
        value: &str,
        said_at: Option<f64>,
        removes: bool,
    ) -> Option<usize> {
        let said_at = said_at?;
        let want = norm_value(value);
        let later = |i: &usize| said_after(&self.records[*i], said_at);
        let same = |i: &usize| norm_value(&self.records[*i].value) == want;
        let member = self
            .members
            .get(key)
            .into_iter()
            .flatten()
            .find(|i| same(i));
        if let Some(i) = member {
            return (removes && later(i)).then_some(*i);
        }
        if let Some(i) = self.current.get(key) {
            return (!same(i) && later(i)).then_some(*i);
        }
        let taken_out = |r: &CortexRecord| {
            r.key == *key
                && r.removed_by_hand_at().is_some_and(|t| t > said_at)
                && norm_value(&r.value) == want
        };
        (!removes)
            .then(|| self.records.iter().rposition(taken_out))
            .flatten()
    }

    /// The answer to a claim [`Self::outdated_by`] the record at `i`: one
    /// line in the change log and nothing else.
    pub(super) fn older_note(&mut self, i: usize, w: &FactWrite<'_>, reason: &str) -> WriteOutcome {
        self.log(i, w.value, w.confidence, w.now, OLDER_NOTE, reason, w);
        WriteOutcome {
            action: OLDER_NOTE,
            record: i,
        }
    }

    /// The answer to a claim whose oldest possible note is older than
    /// somebody's word at `i`. Where the newest is too, the claim is an
    /// [`OLDER_NOTE`]; otherwise nobody knows which came last, and the claim
    /// waits beside that word as the slot's open question, unless somebody
    /// asked another one there.
    pub(super) fn older_or_unsure(&mut self, i: usize, w: &FactWrite<'_>) -> WriteOutcome {
        let key = slot_key(w.entity, w.attribute);
        let newest = w.said_at.map(|t| t.newest);
        if self.outdated_by(&key, w.value, newest, false).is_some() {
            return self.older_note(i, w, SAID_BEFORE);
        }
        if let Some(asked) = self.active_contender(&key)
            && by_hand(&self.records[asked])
            && !self.says(w, asked)
        {
            return self.older_note(asked, w, NO_NOTE_NAMED);
        }
        let current = self.current.get(&key).copied();
        self.dirty_slots.insert(key);
        if current.is_none() {
            return self.contend_entry(w, NO_NOTE_NAMED);
        }
        self.contend(current, w, NO_NOTE_NAMED)
    }

    /// Parks an entry of the list at the slot, marked as one: an accept reads
    /// it when the list is empty by then.
    pub(super) fn contend_entry(&mut self, w: &FactWrite<'_>, reason: &str) -> WriteOutcome {
        let got = self.contend(None, w, reason);
        let marks = &mut self.records[got.record].provenance;
        add_unique(marks, super::sources::LIST_ENTRY);
        got
    }

    /// The write's stamp is not older than the current record's: a later
    /// HLC, or the same HLC and a wall clock not before its assertion.
    fn not_older(&self, cur: &CortexRecord, hlc: (i64, i64), t: f64) -> bool {
        let cur_hlc = (
            cur.hlc_phys.unwrap_or(0),
            i64::from(cur.hlc_logical.unwrap_or(0)),
        );
        if hlc < cur_hlc {
            return false;
        }
        !(hlc == cur_hlc && t < cur.asserted_at)
    }

    /// `_log` (`cortex.py:731`): one audit row, capped in place.
    #[allow(clippy::too_many_arguments)]
    fn log(
        &mut self,
        anchor: usize,
        new_value: &str,
        new_conf: f64,
        t: f64,
        decision: &str,
        reason: &str,
        w: &FactWrite<'_>,
    ) {
        let anchor = LogAnchor::of(&self.records[anchor]);
        let row = LogRow {
            new_value: w
                .raw
                .get("value")
                .cloned()
                .unwrap_or_else(|| json!(new_value)),
            new_conf,
            t,
            decision,
            reason,
            writer_id: w.writer_id.as_deref(),
            session_id: w.session_id.as_deref(),
        };
        self.log_row(&anchor, &row);
    }

    /// `_log` against an explicit anchor: a record that may not be in
    /// `records` (the cap's rejected member) or a write without a writer
    /// (`remove_member`).
    pub(crate) fn log_row(&mut self, anchor: &LogAnchor, w: &LogRow<'_>) {
        self.meta_dirty = true;
        let mut row = Map::new();
        row.insert("entity".into(), json!(anchor.entity));
        row.insert("attribute".into(), json!(anchor.attribute));
        row.insert("old_value".into(), json!(anchor.value));
        row.insert("new_value".into(), json!(w.new_value));
        row.insert("decision".into(), json!(w.decision));
        row.insert("reason".into(), json!(w.reason));
        row.insert(
            "confidence_delta".into(),
            json!(crate::store::round4(w.new_conf - anchor.confidence)),
        );
        row.insert("timestamp".into(), json!(w.t));
        row.insert("writer_id".into(), json!(w.writer_id));
        row.insert("session_id".into(), json!(w.session_id));
        self.supersession_log.push(Value::Object(row));
        if self.supersession_log.len() > SUPERSESSION_LOG_CAP {
            let excess = self.supersession_log.len() - SUPERSESSION_LOG_CAP;
            self.supersession_log.drain(..excess);
        }
    }

    /// A new record for this write (`_insert`'s and `_contend`'s fields).
    fn new_record(
        &self,
        w: &FactWrite<'_>,
        status: &str,
        supersedes: Option<String>,
        inherit_from: Option<usize>,
    ) -> CortexRecord {
        let inherit = inherit_from.map(|i| &self.records[i]);
        let mut rec = CortexRecord {
            id: 0,
            entity: w.entity.to_string(),
            attribute: w.attribute.to_string(),
            entity_norm: norm_key(w.entity),
            attribute_norm: norm_key(w.attribute),
            value: w.value.to_string(),
            raw: w.raw.clone(),
            polarity: "+".into(),
            status: status.into(),
            confidence: w.confidence,
            origin_column: None,
            support: w.support.map(|s| vec![s.to_string()]).unwrap_or_default(),
            provenance: clean_prov(&w.provenance),
            asserted_at: w.now,
            last_confirmed: w.now,
            supersedes_value: supersedes,
            superseded_by_value: None,
            superseded_at: None,
            embedding: Some(w.embedding.clone()),
            slot_embedding: w.slot_embedding.clone(),
            entity_id: None,
            object_entity_id: None,
            freshness_class: norm_freshness(&w.freshness_class),
            kind: "scalar".into(),
            value_norm: None,
            stance: w.stance.clone(),
            authority: pick(&w.authority, inherit.map(|r| &r.authority)),
            distortion_tolerance: pick(
                &w.distortion_tolerance,
                inherit.map(|r| &r.distortion_tolerance),
            ),
            tx_time: Some(w.now),
            valid_time: Some(w.now),
            hlc_phys: Some(w.hlc.0),
            hlc_logical: Some(w.hlc.1 as i32),
            writer_id: w.writer_id.clone(),
            session_id: w.session_id.clone(),
            version: 1,
            key: (String::new(), String::new()),
            unit: None,
        };
        mark_new_record(&mut rec, w.support, w.dream);
        super::sources::stamp_new(&mut rec.provenance, &w.source);
        rec.refresh_derived();
        rec
    }

    /// `_insert`: append a current record and index it.
    fn insert(
        &mut self,
        w: &FactWrite<'_>,
        supersedes: Option<String>,
        inherit_from: Option<usize>,
    ) -> usize {
        let mut rec = self.new_record(w, "current", supersedes, inherit_from);
        if let Some(i) = inherit_from
            && let Some(value) = self.records[i].raw.get("value")
        {
            rec.raw.insert("supersedes_value".into(), value.clone());
        }
        let key = rec.key.clone();
        self.records.push(rec);
        let i = self.records.len() - 1;
        self.current.insert(key, i);
        i
    }

    /// `_confirm` (`cortex.py:621`): the standing record absorbs the write,
    /// at tier `sup` (the write's own, or none for a dream echo that would
    /// raise the retained value's tier).
    fn confirm(&mut self, idx: usize, w: &FactWrite<'_>, sup: Option<&str>) -> WriteOutcome {
        let conf = self.confirmed_confidence(self.records[idx].confidence, w.confidence);
        let cur = &mut self.records[idx];
        cur.stance = w.stance.clone();
        cur.authority = pick(&w.authority, Some(&cur.authority));
        cur.distortion_tolerance = pick(&w.distortion_tolerance, Some(&cur.distortion_tolerance));
        cur.last_confirmed = confirmed_at(cur, w.now, w.dream, w.said_at);
        union_prov(cur, &w.provenance);
        super::sources::merge(&mut cur.provenance, &w.source);
        if let Some(sup) = sup {
            mark_tier(cur, sup, w.dream);
            add_unique(&mut cur.support, sup);
        }
        cur.confidence = conf;
        if w.slot_embedding.is_some() && cur.slot_embedding.is_none() {
            cur.slot_embedding = w.slot_embedding.clone();
        }
        cur.tx_time = Some(w.now);
        cur.hlc_phys = Some(w.hlc.0);
        cur.hlc_logical = Some(w.hlc.1 as i32);
        if let Some(wid) = w.writer_id.as_ref().filter(|s| !s.is_empty()) {
            cur.writer_id = Some(wid.clone());
        }
        if let Some(sid) = w.session_id.as_ref().filter(|s| !s.is_empty()) {
            cur.session_id = Some(sid.clone());
        }
        WriteOutcome {
            action: "confirmed",
            record: idx,
        }
    }

    /// `_settle_matching_contender` (`cortex.py:1331`): a write that made the
    /// parked contender's value current supersedes the contender and keeps
    /// every non-assistant tier that backed it.
    pub(super) fn settle_matching_contender(
        &mut self,
        key: &SlotKey,
        new: usize,
        w: &FactWrite<'_>,
    ) {
        let Some(c) = self.active_contender(key) else {
            return;
        };
        if norm_value(&self.records[c].value) != norm_value(&self.records[new].value) {
            return;
        }
        let carried: Vec<String> = self.records[c]
            .support
            .iter()
            .filter(|s| *s != "assistant")
            .cloned()
            .collect();
        let contender_prov = self.records[c].provenance.clone();
        // A dream's own value takes over somebody's mark: their word, or the
        // dream's note if that is newer, dates it, not the dream.
        let word = (said_by_hand(&self.records[c]).filter(|_| w.dream))
            .map(|t| w.said_at.map_or(t, |note| py_max(t, note.newest)));
        {
            let rec = &mut self.records[new];
            if let Some(word) = word.filter(|_| !by_hand(rec)) {
                rec.last_confirmed = word;
            }
            for sup in &carried {
                if !DIRECT_TIERS.contains(&sup.as_str()) {
                    continue;
                }
                let mark = format!("dream:{sup}");
                if contender_prov.contains(&mark) {
                    if !rec.support.contains(sup) && !rec.provenance.contains(&mark) {
                        rec.provenance.push(mark);
                    }
                } else {
                    rec.provenance.retain(|p| *p != mark);
                }
            }
            for sup in &carried {
                add_unique(&mut rec.support, sup);
            }
            // The contender's sources back the value it now holds: its
            // notes still supply it (M4), and a contender of unknown
            // source makes the value's source set unknown.
            super::sources::merge(
                &mut rec.provenance,
                &super::sources::Source::Carry(contender_prov.clone()),
            );
        }
        let (new_value, new_conf) = (
            self.records[new].value.clone(),
            self.records[new].confidence,
        );
        let new_raw = self.records[new].field("value", &new_value);
        let contender = &mut self.records[c];
        contender.status = "superseded".into();
        contender.superseded_at = Some(w.now);
        contender.superseded_by_value = Some(new_value.clone());
        contender.raw.insert("superseded_by_value".into(), new_raw);
        self.log(
            c,
            &new_value,
            new_conf,
            w.now,
            "resolved",
            "contender_value_now_current",
            w,
        );
    }

    /// `_contend` (`cortex.py:1238`): park the write as the slot's one
    /// contender (or confirm the matching one). `cur` is the current record
    /// it contends with, or None for a currentless park (quarantine at an
    /// empty slot, an assistant join of a set), whose key comes from the
    /// write and whose log rows anchor on the contender itself.
    pub(super) fn contend(
        &mut self,
        cur: Option<usize>,
        w: &FactWrite<'_>,
        reason: &str,
    ) -> WriteOutcome {
        let key = match cur {
            Some(c) => self.records[c].key.clone(),
            None => slot_key(w.entity, w.attribute),
        };
        if let Some(e) = self.active_contender(&key)
            && self.says(w, e)
        {
            let conf = self.confirmed_confidence(self.records[e].confidence, w.confidence);
            let ex = &mut self.records[e];
            ex.stance = w.stance.clone();
            ex.authority = pick(&w.authority, Some(&ex.authority));
            ex.distortion_tolerance = pick(&w.distortion_tolerance, Some(&ex.distortion_tolerance));
            ex.last_confirmed = confirmed_at(ex, w.now, w.dream, w.said_at);
            union_prov(ex, &w.provenance);
            super::sources::merge(&mut ex.provenance, &w.source);
            if let Some(sup) = w.support {
                mark_tier(ex, sup, w.dream);
                add_unique(&mut ex.support, sup);
            }
            ex.confidence = conf;
            if let Some(wid) = w.writer_id.as_ref().filter(|s| !s.is_empty()) {
                ex.writer_id = Some(wid.clone());
            }
            if let Some(sid) = w.session_id.as_ref().filter(|s| !s.is_empty()) {
                ex.session_id = Some(sid.clone());
            }
            ex.tx_time = Some(w.now);
            ex.hlc_phys = Some(w.hlc.0);
            ex.hlc_logical = Some(w.hlc.1 as i32);
            self.log(
                cur.unwrap_or(e),
                w.value,
                w.confidence,
                w.now,
                "contested",
                "contender_confirmed",
                w,
            );
            return WriteOutcome {
                action: "contested",
                record: e,
            };
        }
        if w.dream
            && let Some(e) = self.active_contender(&key)
            && let Some(note) = w.said_at
            && said_after(&self.records[e], note.oldest)
        {
            // The slot's one open question is somebody's later word.
            return self.older_note(e, w, note.why_not(&self.records[e]));
        }
        let mut supersedes = None;
        let mut raw_supersedes = None;
        if let Some(e) = self.active_contender(&key) {
            let ex = &mut self.records[e];
            ex.status = "superseded".into();
            ex.superseded_at = Some(w.now);
            ex.superseded_by_value = Some(w.value.to_string());
            ex.raw.insert(
                "superseded_by_value".into(),
                w.raw
                    .get("value")
                    .cloned()
                    .unwrap_or_else(|| json!(w.value)),
            );
            supersedes = Some(ex.value.clone());
            raw_supersedes = ex.raw.get("value").cloned();
        }
        let mut rec = self.new_record(w, "contested", supersedes, cur);
        if let Some(value) = raw_supersedes {
            rec.raw.insert("supersedes_value".into(), value);
        }
        self.records.push(rec);
        let i = self.records.len() - 1;
        self.contested.entry(key).or_default().push(i);
        self.log(
            cur.unwrap_or(i),
            w.value,
            w.confidence,
            w.now,
            "contested",
            reason,
            w,
        );
        WriteOutcome {
            action: "contested",
            record: i,
        }
    }

    /// `write_fact` (`cortex.py:438-619`). Refuses a slot that holds
    /// current set members.
    pub fn write_fact(&mut self, w: &FactWrite<'_>) -> Result<WriteOutcome, &'static str> {
        let key = slot_key(w.entity, w.attribute);
        if self.members.get(&key).is_some_and(|m| !m.is_empty()) {
            return Err(SET_SLOT_REFUSAL);
        }
        self.dirty_slots.insert(key.clone());
        if w.dream && crate::session_handoff::is_handoff_key(&key) {
            // Only the session writes its handoff; a dream claim at the
            // slot parks, whatever the current value's origin.
            let cur = self.current.get(&key).copied();
            return Ok(self.contend(cur, w, "handoff_slot"));
        }
        if w.dream
            && let Some(i) = self.outdated_by(&key, w.value, w.said_at.map(|t| t.oldest), false)
            && !(self.current.get(&key) == Some(&i)
                && is_compression_echo(w.value, &self.records[i].value))
        {
            return Ok(self.older_or_unsure(i, w));
        }
        let Some(idx) = self.current.get(&key).copied() else {
            if w.force_contend {
                // Quarantine: even a new slot's first value parks, currentless.
                return Ok(self.contend(None, w, "quarantine_low_trust"));
            }
            let new = self.insert(w, None, None);
            self.settle_matching_contender(&key, new, w);
            return Ok(WriteOutcome {
                action: "inserted",
                record: new,
            });
        };
        // A session's handoff is its own latest state: a rewrite that differs
        // at all, even only in case or surrounding space, replaces it; a
        // shorter one is not a compression echo, and neither origin tier nor
        // confidence can park it behind the old one.
        let handoff_rewrite = !w.dream
            && crate::session_handoff::is_handoff_key(&key)
            && self.records[idx].value != w.value
            && self.not_older(&self.records[idx], w.hlc, w.now);
        if handoff_rewrite {
            return Ok(self.supersede(idx, key, w));
        }
        if self.says(w, idx) {
            return Ok(self.confirm(idx, w, w.support));
        }
        if !w.deliberate && is_compression_echo(w.value, &self.records[idx].value) {
            self.log(
                idx,
                w.value,
                w.confidence,
                w.now,
                "confirm",
                "compression_echo",
                w,
            );
            // A dream echo confirms the retained value but never raises its tier.
            let echo_sup = if w.dream && rank(w.support) > rank(Some(self.records[idx].origin())) {
                None
            } else {
                w.support
            };
            return Ok(self.confirm(idx, w, echo_sup));
        }
        if w.force_contend {
            // Quarantine: park whatever the tier.
            return Ok(self.contend(Some(idx), w, "quarantine_low_trust"));
        }
        if w.dream
            && self.protect_provenance
            && direct_backed(Some(&self.records[idx]))
            && !crate::mutants::active("dream-fact-no-direct-guard")
        {
            // A dream claim never replaces a direct user or action value.
            return Ok(self.contend(Some(idx), w, "direct_write"));
        }
        if w.support == Some("assistant")
            && self.records[idx].origin() != "assistant"
            && !crate::mutants::active("cortex-fact-no-assistant-park")
        {
            // Not gated on protect_provenance (`cortex.py:578-591`).
            return Ok(self.contend(Some(idx), w, "assistant_origin"));
        }
        let cur_origin = self.records[idx].origin();
        let tier_ok = !self.protect_provenance || rank(w.support) >= rank(Some(cur_origin));
        if tier_ok
            && self.should_supersede(&self.records[idx], w)
            && !crate::mutants::active("mcp-fact-set-no-supersede")
        {
            return Ok(self.supersede(idx, key, w));
        }
        let reason = if tier_ok {
            "below_confidence_margin"
        } else {
            "tier_downgrade"
        };
        if !self.protect_provenance {
            // Legacy newer-wins: the conflicting value is dropped.
            self.log(idx, w.value, w.confidence, w.now, "contested", reason, w);
            return Ok(WriteOutcome {
                action: "contested",
                record: idx,
            });
        }
        Ok(self.contend(Some(idx), w, reason))
    }

    /// An undo's write of the value a dream replaced, whatever its tier or
    /// confidence: it confirms that value where it is current again, takes
    /// an empty slot, and otherwise replaces the current value, which the
    /// undo has checked is the dream's own. Nothing is parked, so a
    /// contender of another value stays. Returns the record.
    pub(crate) fn write_back(&mut self, w: &FactWrite<'_>) -> usize {
        let key = slot_key(w.entity, w.attribute);
        self.dirty_slots.insert(key.clone());
        let Some(idx) = self.current.get(&key).copied() else {
            let new = self.insert(w, None, None);
            self.settle_matching_contender(&key, new, w);
            return new;
        };
        if norm_value(&self.records[idx].value) == norm_value(w.value) {
            return self.confirm(idx, w, w.support).record;
        }
        self.supersede(idx, key, w).record
    }

    /// The supersede branch of `write_fact`: the current record at `idx`
    /// becomes `superseded` by `w`, which is inserted current.
    fn supersede(&mut self, idx: usize, key: SlotKey, w: &FactWrite<'_>) -> WriteOutcome {
        let cur = &mut self.records[idx];
        cur.status = "superseded".into();
        cur.superseded_at = Some(w.now);
        cur.superseded_by_value = Some(w.value.to_string());
        cur.raw.insert(
            "superseded_by_value".into(),
            w.raw
                .get("value")
                .cloned()
                .unwrap_or_else(|| json!(w.value)),
        );
        let old = cur.value.clone();
        self.log(
            idx,
            w.value,
            w.confidence,
            w.now,
            "supersede",
            "newer_wins",
            w,
        );
        let new = self.insert(w, Some(old), Some(idx));
        self.settle_matching_contender(&key, new, w);
        WriteOutcome {
            action: "superseded",
            record: new,
        }
    }
}

impl CortexStore {
    /// `forget` (`cortex.py:1610-1636`): hard-delete every record (current
    /// and superseded) at an entity, or at one exact slot, marking each
    /// slot dirty so the sync deletes its rows. The indexes are rebuilt
    /// from the kept records without the load-time healing. Returns the
    /// number removed.
    pub fn forget(&mut self, entity: &str, attribute: Option<&str>) -> usize {
        let ne = norm_key(entity);
        let na = attribute.map(norm_key);
        let before = self.records.len();
        let mut dirty = Vec::new();
        self.records.retain(|r| {
            let hit = r.key.0 == ne && na.as_ref().is_none_or(|a| r.key.1 == *a);
            if hit {
                dirty.push(r.key.clone());
            }
            !hit
        });
        let removed = before - self.records.len();
        self.dirty_slots.extend(dirty);
        if removed > 0 {
            self.current.clear();
            self.members.clear();
            self.contested.clear();
            for (i, r) in self.records.iter().enumerate() {
                match r.status.as_str() {
                    "current" if r.kind == "member" => {
                        self.members.entry(r.key.clone()).or_default().push(i)
                    }
                    "current" => {
                        self.current.insert(r.key.clone(), i);
                    }
                    "contested" => self.contested.entry(r.key.clone()).or_default().push(i),
                    _ => {}
                }
            }
        }
        removed
    }

    /// The forget cascade's retirement by record (#2377): each record at
    /// `retire` (an index, with the forgotten entry its reason names)
    /// becomes `retired` at `now` with an audit row, and leaves whichever
    /// index holds it (the slot's current scalar, its members or its
    /// contenders); its slot is marked dirty. Other records of the slot are
    /// untouched.
    pub fn retire_records(&mut self, retire: &[(usize, i64)], now: f64) {
        for &(i, source) in retire {
            let reason = format!("forgotten source entry {source}");
            let key = self.records[i].key.clone();
            let r = &mut self.records[i];
            r.status = "retired".into();
            r.superseded_at = Some(now);
            r.superseded_by_value = Some(reason.clone());
            r.raw.remove("superseded_by_value");
            let anchor = LogAnchor::of(&self.records[i]);
            self.log_retired(&anchor, now, &reason);
            if self.current.get(&key) == Some(&i) {
                self.current.remove(&key);
            }
            for index in [&mut self.members, &mut self.contested] {
                if let Some(v) = index.get_mut(&key) {
                    v.retain(|&j| j != i);
                    if v.is_empty() {
                        index.remove(&key);
                    }
                }
            }
            self.dirty_slots.insert(key);
        }
    }

    /// Removes `tokens` (the forgotten entries' `entry:<id>`) from the
    /// record at each index, of any status, so no record names an entry
    /// that no longer exists; each touched slot is marked dirty.
    pub fn strip_tokens(&mut self, records: &[usize], tokens: &[String]) {
        let tokens: std::collections::HashSet<&str> = tokens.iter().map(String::as_str).collect();
        for &i in records {
            let r = &mut self.records[i];
            let before = r.provenance.len();
            r.provenance.retain(|p| !tokens.contains(p.as_str()));
            if r.provenance.len() != before {
                let key = r.key.clone();
                self.dirty_slots.insert(key);
            }
        }
    }

    /// Marks each of `records` as left with no live source by a forget
    /// (`sources::mark_sources_forgotten`), after its tokens are stripped.
    pub fn mark_sources_forgotten(&mut self, records: &[usize]) {
        for &i in records {
            let r = &mut self.records[i];
            if super::sources::mark_sources_forgotten(&mut r.provenance) {
                let key = r.key.clone();
                self.dirty_slots.insert(key);
            }
        }
    }

    /// `_log(rec, None, rec.confidence, t, "retired", reason)`: no new value,
    /// a zero confidence delta, no writer.
    fn log_retired(&mut self, anchor: &LogAnchor, t: f64, reason: &str) {
        self.meta_dirty = true;
        let mut row = Map::new();
        row.insert("entity".into(), json!(anchor.entity));
        row.insert("attribute".into(), json!(anchor.attribute));
        row.insert("old_value".into(), json!(anchor.value));
        row.insert("new_value".into(), Value::Null);
        row.insert("decision".into(), json!("retired"));
        row.insert("reason".into(), json!(reason));
        row.insert("confidence_delta".into(), json!(0.0));
        row.insert("timestamp".into(), json!(t));
        row.insert("writer_id".into(), Value::Null);
        row.insert("session_id".into(), Value::Null);
        self.supersession_log.push(Value::Object(row));
        if self.supersession_log.len() > SUPERSESSION_LOG_CAP {
            let excess = self.supersession_log.len() - SUPERSESSION_LOG_CAP;
            self.supersession_log.drain(..excess);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::cortex::tests::{rec, store};
    use crate::stores::sources::Source;

    fn write<'a>(
        e: &'a str,
        a: &'a str,
        v: &'a str,
        sup: &'static str,
        conf: f64,
        t: f64,
    ) -> FactWrite<'a> {
        FactWrite {
            entity: e,
            attribute: a,
            value: v,
            raw: Map::new(),
            embedding: vec![1.0, 0.0].into(),
            slot_embedding: Some(vec![0.0, 1.0].into()),
            confidence: conf,
            support: Some(sup),
            now: t,
            hlc: ((t * 1000.0) as i64, 0),
            writer_id: Some("w".into()),
            session_id: None,
            freshness_class: "evergreen".into(),
            authority: Resolved::Inherit,
            distortion_tolerance: Resolved::Inherit,
            provenance: Vec::new(),
            source: Default::default(),
            stance: None,
            force_contend: false,
            dream: false,
            said_at: None,
            deliberate: false,
        }
    }

    fn log_reasons(s: &CortexStore) -> Vec<(String, String)> {
        s.supersession_log
            .iter()
            .map(|r| {
                (
                    r["decision"].as_str().unwrap().to_string(),
                    r["reason"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn insert_then_confirm_reinforces_and_unions_support() {
        let mut s = CortexStore::default();
        let r = s
            .write_fact(&write("Dev Box", "OS", "Debian", "agent", 0.7, 10.0))
            .unwrap();
        assert_eq!(r.action, "inserted");
        assert!(!s.meta_dirty, "an insert logs nothing");
        let r2 = s
            .write_fact(&write("dev_box", "os", " debian ", "user", 0.5, 20.0))
            .unwrap();
        assert_eq!(
            r2,
            WriteOutcome {
                action: "confirmed",
                record: r.record
            }
        );
        let c = &s.records[r.record];
        // min(1, max(0.7 + 0.3 * 0.34, 0.5))
        assert!((c.confidence - (0.7 + 0.3 * 0.34)).abs() < 1e-12);
        assert_eq!(c.origin(), "user");
        assert_eq!(c.last_confirmed, 20.0);
        assert_eq!(c.asserted_at, 10.0);
        assert_eq!(c.valid_time, Some(10.0));
        assert_eq!(c.tx_time, Some(20.0));
        assert_eq!(c.hlc_phys, Some(20000));
        assert_eq!(s.dirty_slots.len(), 1);
        assert!(!s.meta_dirty);
    }

    /// A session's handoff always supersedes: a shorter rewrite is not an
    /// echo, and an assistant or lower-confidence rewrite over a user value
    /// does not park. The same writes at an ordinary slot whose entity only
    /// says "session" keep the ordinary rules; an older stamp still loses.
    #[test]
    fn handoff_writes_always_supersede_and_a_near_miss_keeps_the_rules() {
        const H: &str = "session:0123456789abcdef0123456789abcdef";
        let long = "the deploy pipeline runs nightly on the bench box";
        let short = "deploy pipeline runs nightly";
        for (entity, want) in [
            (H, ["superseded"; 3]),
            ("session hook", ["confirmed", "contested", "contested"]),
        ] {
            let mut s = CortexStore::default();
            s.write_fact(&write(entity, "handoff", long, "user", 0.9, 1.0))
                .unwrap();
            let echo = s
                .write_fact(&write(entity, "handoff", short, "agent", 0.9, 2.0))
                .unwrap();
            let assistant = s
                .write_fact(&write(
                    entity,
                    "handoff",
                    "a new state entirely",
                    "assistant",
                    0.9,
                    3.0,
                ))
                .unwrap();
            let low = s
                .write_fact(&write(
                    entity,
                    "handoff",
                    "a later state at low confidence",
                    "agent",
                    0.1,
                    4.0,
                ))
                .unwrap();
            assert_eq!(
                [echo.action, assistant.action, low.action],
                want,
                "{entity}"
            );
        }
        let mut s = CortexStore::default();
        s.write_fact(&write(H, "handoff", "newer", "user", 0.9, 5.0))
            .unwrap();
        let stale = s
            .write_fact(&write(H, "handoff", "older", "agent", 0.9, 4.0))
            .unwrap();
        assert_ne!(stale.action, "superseded");
        assert_eq!(s.lookup(H, "handoff").unwrap().value, "newer");
        // A rewrite that differs only in case replaces a handoff (a command
        // or path in it may be case-sensitive); the identical text confirms.
        // The ordinary slot confirms both, keeping its first spelling.
        for (entity, want, kept) in [
            (H, ["superseded", "confirmed"], "next run ./fix.sh"),
            (
                "session hook",
                ["confirmed", "confirmed"],
                "Next run ./Fix.sh",
            ),
        ] {
            let mut s = CortexStore::default();
            s.write_fact(&write(
                entity,
                "handoff",
                "Next run ./Fix.sh",
                "agent",
                0.9,
                1.0,
            ))
            .unwrap();
            let recased = s
                .write_fact(&write(
                    entity,
                    "handoff",
                    "next run ./fix.sh",
                    "agent",
                    0.9,
                    2.0,
                ))
                .unwrap();
            let same = s
                .write_fact(&write(
                    entity,
                    "handoff",
                    "next run ./fix.sh",
                    "agent",
                    0.9,
                    3.0,
                ))
                .unwrap();
            assert_eq!([recased.action, same.action], want, "{entity}");
            assert_eq!(s.lookup(entity, "handoff").unwrap().value, kept, "{entity}");
        }
        // A dream claim at the slot never becomes current, even over an
        // agent-origin value the ordinary rules would let it replace.
        let mut s = CortexStore::default();
        s.write_fact(&write(
            H,
            "handoff",
            "the session's own state",
            "agent",
            0.5,
            1.0,
        ))
        .unwrap();
        let mut d = write(H, "handoff", "dreamed", "agent", 0.9, 6.0);
        d.dream = true;
        assert_eq!(s.write_fact(&d).unwrap().action, "contested");
        assert_eq!(
            s.lookup(H, "handoff").unwrap().value,
            "the session's own state"
        );
        let mut fresh = CortexStore::default();
        let mut d = write(H, "handoff", "dreamed", "agent", 0.9, 6.0);
        d.dream = true;
        fresh.write_fact(&d).unwrap();
        assert!(fresh.lookup(H, "handoff").is_none());
    }

    /// However often a value was confirmed, a deliberate write of an equal or
    /// stronger speaker replaces it (#2838). A weaker speaker, a writer who is
    /// unsure and a write nobody made on purpose park as before.
    #[test]
    fn a_correction_replaces_a_value_confirmed_many_times() {
        for (cur, new, sure, deliberate, want) in [
            ("user", "user", 0.8, true, "superseded"),
            ("agent", "agent", 0.8, true, "superseded"),
            ("agent", "user", 0.65, true, "superseded"),
            ("user", "agent", 1.0, true, "contested"),
            ("agent", "agent", 0.6, true, "contested"),
            ("agent", "agent", 0.8, false, "contested"),
        ] {
            let mut s = store(vec![]);
            for now in 1..=10 {
                s.write_fact(&write("web", "port", "8080", cur, 0.8, f64::from(now)))
                    .unwrap();
            }
            let w = FactWrite {
                deliberate,
                ..write("web", "port", "9191", new, sure, 20.0)
            };
            let got = s.write_fact(&w).unwrap();
            assert_eq!(got.action, want, "{cur} {new} {sure} {deliberate}");
        }
    }

    /// A dream claim against what somebody said, by the time of its note
    /// (#2842). A claim of unknown time and one against a dream's own value
    /// are judged as before.
    #[test]
    fn the_note_s_time_decides_between_a_dream_and_a_correction() {
        let by = |value, now, source| FactWrite {
            source,
            ..write("team", "start", value, "agent", 0.8, now)
        };
        let dream = |value, now, said_at: Option<f64>| FactWrite {
            dream: true,
            said_at: said_at.map(SaidAt::from),
            ..by(value, now, Source::Entry(1))
        };
        // Said at 10 and again at 20; the claim's dream runs at 30.
        for (said_at, first, again, want) in [
            (Some(5.0), Source::Hand, None, OLDER_NOTE),
            (Some(15.0), Source::Hand, None, "superseded"),
            (None, Source::Hand, None, "superseded"),
            (Some(15.0), Source::Hand, Some(Source::Hand), OLDER_NOTE),
            (Some(25.0), Source::Hand, Some(Source::Hand), "superseded"),
            (Some(15.0), Source::Entry(2), Some(Source::Hand), OLDER_NOTE),
            (Some(5.0), Source::Entry(2), None, "superseded"),
        ] {
            let mut s = store(vec![]);
            let case = format!("{said_at:?} {first:?} {again:?}");
            s.write_fact(&by("ten", 10.0, first)).unwrap();
            if let Some(source) = again {
                s.write_fact(&by("ten", 20.0, source)).unwrap();
            }
            let got = s.write_fact(&dream("nine", 30.0, said_at)).unwrap();
            assert_eq!(got.action, want, "{case}");
            assert!(s.contenders_for("team", "start").is_empty(), "{case}");
            let row = s.supersession_log.last().unwrap();
            assert_eq!(row["decision"] == OLDER_NOTE, want == OLDER_NOTE, "{case}");
        }
    }

    /// The dream named no note for its claim: somebody's word at 10 stays, and
    /// the claim waits beside it when one of the batch's notes can be older
    /// and another is not. A question somebody asked keeps its place.
    #[test]
    fn a_claim_without_a_note_waits_beside_the_correction() {
        let by = |value, now, source| FactWrite {
            source,
            ..write("team", "start", value, "agent", 0.8, now)
        };
        for (oldest, newest, source, asked, want) in [
            (5.0, 15.0, Source::Hand, None, "contested"),
            (5.0, 10.0, Source::Hand, None, "contested"),
            (5.0, 9.0, Source::Hand, None, OLDER_NOTE),
            (10.0, 15.0, Source::Hand, None, "superseded"),
            (5.0, 15.0, Source::Entry(2), None, "superseded"),
            (5.0, 15.0, Source::Hand, Some(4.0), OLDER_NOTE),
            (5.0, 15.0, Source::Hand, Some(12.0), OLDER_NOTE),
        ] {
            let case = format!("{oldest} {newest} {source:?} {asked:?}");
            let mut s = store(vec![]);
            s.write_fact(&by("ten", 10.0, source)).unwrap();
            if let Some(at) = asked {
                let question = FactWrite {
                    force_contend: true,
                    ..by("eleven", at, Source::Hand)
                };
                assert_eq!(s.write_fact(&question).unwrap().action, "contested");
            }
            let claim = FactWrite {
                dream: true,
                said_at: Some(SaidAt { oldest, newest }),
                ..by("nine", 30.0, Source::Unknown)
            };
            assert_eq!(s.write_fact(&claim).unwrap().action, want, "{case}");
            let now = &s.lookup("team", "start").unwrap().value;
            let replaced = want == "superseded";
            assert_eq!(now, if replaced { "nine" } else { "ten" }, "{case}");
            let waiting: Vec<_> = (s.contenders_for("team", "start").iter())
                .map(|r| r.value.clone())
                .collect();
            let left = match (want, asked) {
                ("contested", _) => vec!["nine"],
                (_, Some(_)) => vec!["eleven"],
                _ => vec![],
            };
            assert_eq!(waiting, left, "{case}");
        }
    }

    /// A dream that confirms what somebody said does so as of its note, so a
    /// newer note still counts, in the same dream and in the next.
    #[test]
    fn a_dream_s_confirm_shuts_out_no_newer_note() {
        let mut s = store(vec![]);
        s.write_fact(&FactWrite {
            source: Source::Hand,
            ..write("team", "start", "ten", "agent", 0.8, 10.0)
        })
        .unwrap();
        for (value, now, said_at, want) in [
            ("ten", 30.0, 15.0, "confirmed"),
            ("nine", 31.0, 12.0, OLDER_NOTE),
            ("eleven", 32.0, 20.0, "superseded"),
        ] {
            let w = FactWrite {
                dream: true,
                said_at: Some(SaidAt::from(said_at)),
                source: Source::Entry(1),
                ..write("team", "start", value, "agent", 0.8, now)
            };
            assert_eq!(s.write_fact(&w).unwrap().action, want, "{value}");
        }
    }

    /// What a dream confirmed is as well dated after a save and a start, which
    /// sort the source marks.
    #[test]
    fn a_correction_a_dream_confirmed_is_dated_the_same_after_a_restart() {
        let mut s = store(vec![]);
        let mut step = |value, now, said_at: Option<f64>, source| {
            let w = FactWrite {
                dream: said_at.is_some(),
                said_at: said_at.map(SaidAt::from),
                source,
                ..write("team", "start", value, "agent", 0.8, now)
            };
            let action = s.write_fact(&w).unwrap().action;
            s.records.iter_mut().for_each(|r| r.provenance.sort());
            action
        };
        assert_eq!(step("ten", 30.0, None, Source::Hand), "inserted");
        let confirmed = step("ten", 40.0, Some(25.0), Source::Entry(1));
        assert_eq!(confirmed, "confirmed");
        let older = step("nine", 50.0, Some(27.0), Source::Entry(2));
        assert_eq!(older, OLDER_NOTE);
        let newer = step("nine", 51.0, Some(31.0), Source::Entry(3));
        assert_eq!(newer, "superseded");
    }

    /// A dream that makes a value current which somebody had only parked
    /// takes over their mark and dates it to its note: a newer note still
    /// updates it, also when another dream had read the parked value since.
    #[test]
    fn a_parked_word_does_not_date_a_dream_s_value() {
        for source in [Source::Entry(1), Source::Unknown] {
            a_parked_word(source);
        }
    }

    fn a_parked_word(source: Source) {
        let mut s = store(vec![]);
        let hand = |value, sure, now| FactWrite {
            source: Source::Hand,
            deliberate: true,
            ..write("team", "start", value, "agent", sure, now)
        };
        let dream = |value, now, said_at| FactWrite {
            dream: true,
            said_at: Some(SaidAt::from(said_at)),
            source: source.clone(),
            ..write("team", "start", value, "agent", 0.8, now)
        };
        s.write_fact(&hand("nine", 0.8, 1.0)).unwrap();
        let parked = s.write_fact(&hand("ten", 0.3, 2.0)).unwrap();
        assert_eq!(parked.action, "contested");
        let again = FactWrite {
            confidence: 0.3,
            ..dream("ten", 28.0, 5.0)
        };
        assert_eq!(s.write_fact(&again).unwrap().action, "contested");
        assert_eq!(
            s.write_fact(&dream("ten", 30.0, 15.0)).unwrap().action,
            "superseded"
        );
        s.records.iter_mut().for_each(|r| r.provenance.sort());
        assert_eq!(
            s.write_fact(&dream("six", 31.0, 16.0)).unwrap().action,
            "superseded"
        );
    }

    /// Signs, units, decimals and versions that differ only in what a word
    /// comparison drops, and texts that say it shorter (#2637).
    #[test]
    fn a_deliberate_write_keeps_its_exact_text() {
        for (cur, new) in [
            ("-5 degrees", "5 degrees"),
            ("2-5 percent", "2.5 percent"),
            ("1 to 5 hours", "1.5 hours"),
            ("versions 1.2 and 3.4", "1.2.3.4"),
            ("5 °F", "5 °C"),
            ("€5", "$5"),
            ("10 gbps", "10 mbps"),
            ("Miter angle is 45° for this cut", "Miter angle is 45°"),
            (
                "Battery charge is 5%. Reading verified.",
                "Battery charge is 5%",
            ),
            ("Lunch costs 5€ for this meal", "Lunch costs 5€."),
            ("Lunch costs €5 for this meal", "Lunch costs € 5"),
        ] {
            let mut s = store(vec![]);
            for (value, now) in [(cur, 1.0), (new, 2.0)] {
                let w = FactWrite {
                    deliberate: true,
                    ..write("d", "a", value, "agent", 0.8, now)
                };
                s.write_fact(&w).unwrap();
            }
            assert_eq!(s.lookup("d", "a").unwrap().value, new);
        }
    }

    /// Only the named caller's write counts by its exact text. The dream and
    /// a promoted note say the same thing in other words and change nothing,
    /// also after somebody respelled or shortened the value.
    #[test]
    fn only_a_deliberate_write_replaces_a_near_repeat() {
        for (cur, near) in [
            ("docs/manual.md", "docs/MANUAL.md"),
            ("Dana and Robin may deploy", "Dana may deploy"),
        ] {
            for (deliberate, dream) in [(true, false), (false, false), (false, true)] {
                let mut s = store(vec![]);
                s.write_fact(&write("d", "a", cur, "agent", 0.8, 1.0))
                    .unwrap();
                let w = FactWrite {
                    deliberate,
                    dream,
                    ..write("d", "a", near, "agent", 0.8, 2.0)
                };
                let got = s.write_fact(&w).unwrap();
                let want = if deliberate {
                    ("superseded", near)
                } else {
                    ("confirmed", cur)
                };
                let value = s.records[got.record].value.as_str();
                assert_eq!((got.action, value), want, "{near} {deliberate} {dream}");
            }
        }
        // The dream reads the old spelling again.
        let mut s = store(vec![]);
        let deliberate = |v, t| FactWrite {
            deliberate: true,
            ..write("d", "a", v, "agent", 0.8, t)
        };
        s.write_fact(&deliberate("docs/manual.md", 1.0)).unwrap();
        s.write_fact(&deliberate("docs/MANUAL.md", 2.0)).unwrap();
        let w = FactWrite {
            dream: true,
            ..write("d", "a", "docs/manual.md", "agent", 0.8, 3.0)
        };
        let got = s.write_fact(&w).unwrap();
        assert_eq!(got.action, "confirmed");
        assert_eq!(s.records[got.record].value, "docs/MANUAL.md");
    }

    #[test]
    fn compression_echo_confirms_and_logs() {
        let mut s = CortexStore::default();
        s.write_fact(&write(
            "pipe",
            "schedule",
            "the deploy pipeline runs nightly on the bench box",
            "agent",
            0.7,
            1.0,
        ))
        .unwrap();
        let r = s
            .write_fact(&write(
                "pipe",
                "schedule",
                "deploy pipeline runs nightly",
                "agent",
                0.7,
                2.0,
            ))
            .unwrap();
        assert_eq!(r.action, "confirmed");
        assert_eq!(s.records.len(), 1);
        assert_eq!(
            log_reasons(&s),
            [("confirm".into(), "compression_echo".into())]
        );
        assert!(s.meta_dirty);
    }

    #[test]
    fn echo_rules_match_python() {
        // Values from cortex._is_compression_echo on CPython 3.11.
        assert!(is_compression_echo(
            "deploy pipeline runs nightly",
            "the deploy pipeline runs nightly on the bench box"
        ));
        assert!(!is_compression_echo(
            "pipeline runs",
            "the pipeline runs nightly"
        ));
        assert!(!is_compression_echo(
            "pipeline not running now",
            "the pipeline not running now really"
        ));
        assert!(!is_compression_echo(
            "api port 9090 open",
            "the api port 8080 open today"
        ));
        assert!(!is_compression_echo("the same text", "the same text"));
        assert!(!is_compression_echo(
            "alpha beta gamma delta",
            "alpha beta zeta theta omega x"
        ));
    }

    // #1924: a shorter correction that changes a number written as a word
    // was confirmed as an echo and the old value kept.
    const SIX_MONTHS: &str = "Parents have been living with user for about six months";
    const NINE_MONTHS: &str = "Parents have been staying with user for nine months";

    #[test]
    fn a_number_word_correction_supersedes() {
        let mut s = CortexStore::default();
        let a = "parents-stay-duration";
        s.write_fact(&write("user", a, SIX_MONTHS, "user", 0.9, 1.0))
            .unwrap();
        let r = s
            .write_fact(&write("user", a, NINE_MONTHS, "user", 0.9, 2.0))
            .unwrap();
        assert_eq!(r.action, "superseded");
        assert_eq!(s.lookup("user", a).unwrap().value, NINE_MONTHS);
        let old = s.records.iter().find(|r| r.value == SIX_MONTHS).unwrap();
        assert_eq!(old.status, "superseded");
        assert_eq!(old.superseded_by_value.as_deref(), Some(NINE_MONTHS));
        assert!(
            !log_reasons(&s)
                .iter()
                .any(|(_, reason)| reason == "compression_echo")
        );
    }

    #[test]
    fn a_shorter_rewording_with_the_same_values_stays_an_echo() {
        for (new, cur) in [
            // The issue's legitimate rewording and its number-word near miss.
            (
                "Plans to run a triathlon next year",
                "Planning to run a triathlon next year",
            ),
            (
                "Parents have been staying with user for six months",
                SIX_MONTHS,
            ),
            // The three other echoes the retained regression gate's
            // baseline records (evals/results/rust-quality).
            (
                "get a cobbler to fix brown leather boots",
                "Plans to find a cobbler via online reviews and asking friends for \
                 recommendations to repair loose heel on brown leather boots",
            ),
            (
                "brown leather boots needing repair",
                "Brown leather boots with a loose heel needing repair",
            ),
            (
                "Plans to sign up for a triathlon in the fall",
                "Planning to sign up for a triathlon in the fall",
            ),
            // A state word dropped, not changed: the richer value is kept.
            (
                "get a cobbler for the boots",
                "get a cobbler online for the brown boots",
            ),
            // A spelled cardinal for its digits, an initialism for the words
            // it abbreviates, an initial that is not a contraction.
            (
                "Parents have been living with user for six months",
                "Parents have been living with user for 6 months while their house is renovated",
            ),
            (
                "User manages storage in AWS",
                "User manages storage in Amazon Web Services using encrypted buckets",
            ),
            (
                "User listens to T. Rex on vinyl",
                "User listens to T. Rex on vinyl through a restored turntable",
            ),
        ] {
            assert!(is_compression_echo(new, cur), "{new:?} vs {cur:?}");
        }
    }

    #[test]
    fn a_shorter_value_that_changes_a_value_word_is_not_an_echo() {
        assert!(!is_compression_echo(NINE_MONTHS, SIX_MONTHS));
        // Each word below is the only novel token of a value that is
        // otherwise an echo; the control word proves the frame echoes.
        let cur = "alpha beta gamma delta epsilon zeta eta";
        assert!(is_compression_echo("alpha beta gamma delta omega", cur));
        for word in [
            // cardinals, scale words and their plurals
            "zero",
            "one",
            "nine",
            "eleven",
            "nineteen",
            "twenty",
            "ninety",
            "hundred",
            "thousand",
            "million",
            "billion",
            "dozen",
            "hundreds",
            "dozens",
            "nineties",
            // ordinals and fractions
            "first",
            "second",
            "third",
            "twelfth",
            "twentieth",
            "hundredth",
            "thirds",
            "half",
            "quarter",
            // multipliers and quantifiers
            "double",
            "twice",
            "thrice",
            "once",
            "triple",
            "couple",
            "several",
            "few",
            "most",
            "all",
            "some",
            "more",
            "less",
            // calendar names and relative days
            "january",
            "may",
            "sept",
            "monday",
            "thurs",
            "weekend",
            "autumn",
            "fall",
            "tomorrow",
            "tonight",
            "morning",
            // time units and frequencies
            "seconds",
            "minutes",
            "hours",
            "days",
            "weeks",
            "fortnight",
            "years",
            "decade",
            "daily",
            "weekly",
            "monthly",
            "annually",
            "always",
            "sometimes",
            // order in time
            "before",
            "after",
            "next",
            "last",
            "previous",
            "ago",
            "later",
            // measurement units and currencies
            "km",
            "miles",
            "kg",
            "pounds",
            "gb",
            "percent",
            "dollars",
            "euros",
            "usd",
            // states and opposites
            "true",
            "false",
            "yes",
            "on",
            "off",
            "enabled",
            "disabled",
            "open",
            "closed",
            "active",
            "inactive",
            "online",
            "offline",
            "up",
            "down",
            "passed",
            "failed",
            "valid",
            "invalid",
            "required",
            "optional",
            "public",
            "private",
            "new",
            "old",
            "higher",
            "lower",
            "increased",
            "decreased",
            // tense and modality
            "was",
            "were",
            "had",
            "will",
            "would",
            "might",
            "could",
            "should",
            "must",
            "can",
        ] {
            assert!(
                !is_compression_echo(&format!("alpha beta gamma delta {word}"), cur),
                "{word}"
            );
        }
        // Compound number words split on the hyphen into number tokens.
        assert!(!is_compression_echo(
            "lease runs for twenty-two months",
            "the lease runs for about twenty months in total"
        ));
        // A number shortened by dropping part of it changes it, and so does
        // dropping a date, frequency or unit: the drop can be the correction.
        for (new, cur) in [
            (
                "the lease runs for twenty months",
                "the lease runs for twenty-one months",
            ),
            (
                "python version 3 installed",
                "python version 3.11 installed",
            ),
            (
                "budget is one hundred dollars",
                "budget is one hundred fifty dollars",
            ),
            (
                "visits on the day each month",
                "visits on the second day each month",
            ),
            (
                "Meeting moved to Monday",
                "Meeting moved from Monday to Friday",
            ),
            (
                "team meets on friday",
                "the whole team meets on monday and friday",
            ),
            (
                "backup runs weekly",
                "backup runs daily, it ran weekly before",
            ),
            (
                "Parents have been living with user for nine months",
                "Parents have been living with user for 6 months while their house is renovated",
            ),
        ] {
            assert!(!is_compression_echo(new, cur), "{new:?} vs {cur:?}");
        }
        let quantity = "alpha beta gamma delta";
        assert!(is_compression_echo(
            quantity,
            "alpha beta gamma delta omega"
        ));
        for word in [
            "one", "seven", "fifteen", "sixty", "thousand", "fifth", "twice", "half", "friday",
            "june", "weekly", "hours", "km", "dollars",
        ] {
            assert!(
                !is_compression_echo(quantity, &format!("alpha beta gamma delta {word}")),
                "{word}"
            );
        }
        // A new name is a new value, also as the first word unless it shares
        // its first four letters with a word of the current value.
        for (new, cur) in [
            (
                "User lives in Perth near the city",
                "User lives in Melbourne near the city centre",
            ),
            (
                "deploy pipeline runs on AWS nightly",
                "the deploy pipeline runs nightly on the bench box",
            ),
            (
                "User manages storage in GCP",
                "User manages storage in Amazon Web Services using encrypted buckets",
            ),
            (
                "Neovim with vim keybindings",
                "Visual Studio Code with vim keybindings",
            ),
            (
                "Perth, near the beach",
                "Melbourne, near the beach in St Kilda",
            ),
        ] {
            assert!(!is_compression_echo(new, cur), "{new:?} vs {cur:?}");
        }
        // Contracted negation flips the value like the spelled negators.
        for (new, cur) in [
            ("User does like cats", "User doesn't like cats at all"),
            (
                "User does like cats",
                "User doesn\u{2019}t like cats at all",
            ),
            ("User doesnt like cats", "User does like cats a lot"),
        ] {
            assert!(!is_compression_echo(new, cur), "{new:?} vs {cur:?}");
        }
        let liked = "they like the new design a lot";
        assert!(is_compression_echo("we like the new design", liked));
        for negator in ["nobody", "nothing", "neither", "cannot", "dont", "wont"] {
            assert!(
                !is_compression_echo(&format!("{negator} like the new design"), liked),
                "{negator}"
            );
        }
    }

    /// A shorter value that moves its numbers changes the fact: swapped date
    /// parts or score digits are not an echo (#2357). The keys compared as
    /// sets, so each pair here was confirmed and the old value kept.
    #[test]
    fn a_shorter_value_that_reorders_its_numbers_is_not_an_echo() {
        for (new, cur) in [
            (
                "Meeting due 2026-12-11",
                "Meeting is due on 2026-11-12 please",
            ),
            (
                "Lost to Chelsea 1-2 at home",
                "Lost to Chelsea 2-1 at home last season",
            ),
            (
                "Runs 10 km in 5 minutes",
                "Runs 5 km in 10 minutes along the river",
            ),
            (
                "Works from Friday to Monday",
                "Works from Monday to Friday at the clinic",
            ),
            (
                "Stays ten nights in room two",
                "Stays two nights in room ten by the lift",
            ),
            // The current value holds both orders.
            (
                "Meeting moved to 2026-11-12",
                "Meeting moved from 2026-11-12 to 2026-12-11",
            ),
            (
                "Upgraded to release 0.1.0",
                "Upgraded from release 0.1.0 to release 0.1.1",
            ),
            (
                "Chelsea score 1 - 2; Leeds score 1 - 2",
                "Chelsea score 1 - 2; Leeds score 2 - 1 with 2 players injured",
            ),
            (
                "Runs 5 km on Monday, 10 km on Friday and Sunday",
                "Runs 5 km on Monday, 10 km on Friday and 5 km on Sunday",
            ),
            // The same numbers, one of them more or less often.
            (
                "Pinned to release 1.2.2 here",
                "Pinned to release 1.1.2 here for now",
            ),
            (
                "Pinned to release 1.2 here",
                "Pinned to release 1.2.2 here for now",
            ),
            (
                "Guests number one hundred",
                "Guests number one hundred and one at the last count",
            ),
            (
                "Alice sits at desk 5 on floor 5",
                "Alice sits at desk 5 on the floor by the window",
            ),
        ] {
            assert!(!is_compression_echo(new, cur), "{new:?} vs {cur:?}");
        }
    }

    /// The same numbers in the same places stay an echo, also when the two
    /// values repeat one or write them another way.
    #[test]
    fn a_shorter_value_with_its_numbers_in_place_stays_an_echo() {
        for (new, cur) in [
            (
                "Meeting due 2026-11-12",
                "Meeting is due on 2026-11-12 please",
            ),
            (
                "Lost to Chelsea 2-1 at home",
                "Lost to Chelsea 2-1 at home in the rain",
            ),
            (
                "Drew 2-2 with Chelsea at home",
                "Drew 2-2 with Chelsea at home in the rain",
            ),
            (
                "Alice sits at desk 5 on floor 5",
                "Alice sits at desk 5 on floor 5 by the window",
            ),
            (
                "Runs 5 km in ten minutes",
                "Runs 5 km in 10 minutes along the river",
            ),
            (
                "Meeting due 2026/11/12",
                "Meeting is due on 2026-11-12 please",
            ),
            (
                "Trip takes 5-10 minutes",
                "Trip takes 5 to 10 minutes by tram",
            ),
        ] {
            assert!(is_compression_echo(new, cur), "{new:?} vs {cur:?}");
        }
    }

    /// Order and count decide, not meaning: a shorter value that names the
    /// same day and hour the other way round, or leaves out a number the
    /// longer one says again, replaces it, as one that leaves out any other
    /// number does. The longer value stays in the slot's history.
    #[test]
    fn a_shorter_value_that_moves_or_omits_a_number_is_not_an_echo() {
        for (new, cur) in [
            (
                "Standup at 9 on Monday",
                "Standup is on Monday at 9 in the big room",
            ),
            (
                "Due December 11, 2026",
                "Due on 11 December 2026 at the office",
            ),
            (
                "Runs 5 km on Monday and Friday",
                "Runs 5 km on Monday and 5 km on Friday",
            ),
            (
                "Lost to Chelsea 2-1 at home",
                "Lost to Chelsea 2-1 at home with 2 injured",
            ),
            (
                "Lost to Chelsea 2-1 at home",
                "Lost to Chelsea 2-1 at home with 3 injured",
            ),
        ] {
            assert!(!is_compression_echo(new, cur), "{new:?} vs {cur:?}");
        }
    }

    #[test]
    fn a_shorter_correction_that_swaps_a_date_supersedes() {
        let old = "Meeting is due on 2026-11-12 please";
        for (new, action, reason) in [
            ("Meeting due 2026-12-11", "superseded", "newer_wins"),
            ("Meeting due 2026-11-12", "confirmed", "compression_echo"),
        ] {
            let mut s = CortexStore::default();
            s.write_fact(&write("team", "meeting", old, "user", 0.9, 1.0))
                .unwrap();
            let r = s
                .write_fact(&write("team", "meeting", new, "user", 0.9, 2.0))
                .unwrap();
            assert_eq!(r.action, action, "{new}");
            let kept = if action == "superseded" { new } else { old };
            assert_eq!(s.lookup("team", "meeting").unwrap().value, kept);
            let reasons: Vec<String> = log_reasons(&s).into_iter().map(|(_, r)| r).collect();
            assert_eq!(reasons, [reason], "{new}");
        }
    }

    #[test]
    fn the_echo_quantity_words_cover_every_spelled_number() {
        for (word, _) in crate::dream::gates::SPELLED_NUMBERS {
            assert!(ECHO_QUANTITY_WORDS.contains(&word), "{word}");
        }
        let lists = [
            &ECHO_NEGATORS[..],
            &ECHO_QUANTITY_WORDS[..],
            &ECHO_MEASURE_WORDS[..],
            &ECHO_VALUE_WORDS[..],
        ];
        let mut seen = std::collections::BTreeSet::new();
        for word in lists.iter().flat_map(|l| l.iter()) {
            assert!(
                !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()),
                "{word:?} can never equal a casefolded value token"
            );
            assert!(seen.insert(*word), "{word:?} is in two echo lists");
        }
    }

    #[test]
    fn newer_user_write_supersedes_and_inherits_labels() {
        let mut s = CortexStore::default();
        let mut first = write("db", "host", "10.0.0.5", "agent", 0.8, 1.0);
        first.authority = Resolved::Set(Some("directive".into()));
        s.write_fact(&first).unwrap();
        let r = s
            .write_fact(&write("db", "host", "10.0.0.9", "user", 0.8, 2.0))
            .unwrap();
        assert_eq!(r.action, "superseded");
        let old = &s.records[0];
        assert_eq!(old.status, "superseded");
        assert_eq!(old.superseded_by_value.as_deref(), Some("10.0.0.9"));
        assert_eq!(old.superseded_at, Some(2.0));
        let new = &s.records[r.record];
        assert_eq!(new.supersedes_value.as_deref(), Some("10.0.0.5"));
        assert_eq!(new.authority.as_deref(), Some("directive"));
        assert_eq!(s.lookup("db", "host").unwrap().value, "10.0.0.9");
        assert_eq!(log_reasons(&s), [("supersede".into(), "newer_wins".into())]);
        assert_eq!(s.supersession_log[0]["confidence_delta"], json!(0.0));
    }

    #[test]
    fn weaker_tier_and_low_confidence_park_one_contender() {
        let mut s = CortexStore::default();
        s.write_fact(&write("db", "host", "a", "user", 0.9, 1.0))
            .unwrap();
        let r = s
            .write_fact(&write("db", "host", "b", "agent", 0.9, 2.0))
            .unwrap();
        assert_eq!(r.action, "contested");
        assert_eq!(s.records[r.record].status, "contested");
        // The same value again refreshes the contender.
        let r2 = s
            .write_fact(&write("db", "host", "B ", "agent", 0.5, 3.0))
            .unwrap();
        assert_eq!(r2, r);
        assert!((s.records[r.record].confidence - (0.9 + 0.1 * 0.34)).abs() < 1e-12);
        // A user write below the margin parks a new value and retires the old contender.
        let r3 = s
            .write_fact(&write("db", "host", "c", "user", 0.5, 4.0))
            .unwrap();
        assert_eq!(r3.action, "contested");
        assert_ne!(r3.record, r.record);
        assert_eq!(s.records[r.record].status, "superseded");
        assert_eq!(s.records[r3.record].supersedes_value.as_deref(), Some("b"));
        assert_eq!(s.contenders_for("db", "host").len(), 1);
        assert_eq!(s.lookup("db", "host").unwrap().value, "a");
        assert_eq!(
            log_reasons(&s),
            [
                ("contested".into(), "tier_downgrade".into()),
                ("contested".into(), "contender_confirmed".into()),
                ("contested".into(), "below_confidence_margin".into()),
            ]
        );
        // Writing the contender's value with enough weight settles it.
        let r4 = s
            .write_fact(&write("db", "host", "c", "user", 0.9, 5.0))
            .unwrap();
        assert_eq!(r4.action, "superseded");
        assert_eq!(s.records[r3.record].status, "superseded");
        assert_eq!(
            s.records[r3.record].superseded_by_value.as_deref(),
            Some("c")
        );
        assert!(s.contenders_for("db", "host").is_empty());
        assert_eq!(
            log_reasons(&s).last().unwrap().1,
            "contender_value_now_current"
        );
    }

    #[test]
    fn protect_provenance_off_drops_the_low_confidence_value() {
        let mut s = CortexStore {
            protect_provenance: false,
            ..CortexStore::default()
        };
        s.write_fact(&write("db", "host", "a", "user", 0.9, 1.0))
            .unwrap();
        // Tier is ignored: an agent write supersedes.
        assert_eq!(
            s.write_fact(&write("db", "host", "b", "agent", 0.9, 2.0))
                .unwrap()
                .action,
            "superseded"
        );
        let r = s
            .write_fact(&write("db", "host", "c", "agent", 0.1, 3.0))
            .unwrap();
        assert_eq!(r.action, "contested");
        assert_eq!(s.records[r.record].value, "b");
        assert_eq!(s.records.len(), 2);
        assert!(s.contenders_for("db", "host").is_empty());
    }

    #[test]
    fn an_older_hlc_never_supersedes() {
        let mut s = CortexStore::default();
        let mut first = write("db", "host", "a", "agent", 0.8, 10.0);
        first.hlc = (5000, 3);
        s.write_fact(&first).unwrap();
        let mut late = write("db", "host", "b", "agent", 0.8, 20.0);
        late.hlc = (5000, 2);
        assert_eq!(s.write_fact(&late).unwrap().action, "contested");
        assert_eq!(log_reasons(&s)[0].1, "below_confidence_margin");
    }

    #[test]
    fn a_set_slot_refuses_and_stays_clean() {
        let mut m = rec("box", "users", "alice");
        m.kind = "member".into();
        let mut s = store(vec![m]);
        assert_eq!(
            s.write_fact(&write("Box", "Users", "bob", "user", 0.8, 1.0)),
            Err(SET_SLOT_REFUSAL)
        );
        assert!(s.dirty_slots.is_empty());
        // Only removed members: a scalar write is accepted.
        s.records[0].status = "removed".into();
        s.reindex();
        assert_eq!(
            s.write_fact(&write("Box", "Users", "bob", "user", 0.8, 1.0))
                .unwrap()
                .action,
            "inserted"
        );
    }

    #[test]
    fn the_log_keeps_the_newest_two_hundred() {
        let mut s = CortexStore::default();
        s.write_fact(&write("e", "a", "v0", "user", 0.9, 1.0))
            .unwrap();
        for i in 1..=205 {
            let v = format!("v{i}");
            s.write_fact(&write("e", "a", &v, "user", 0.9, 1.0 + i as f64))
                .unwrap();
        }
        assert_eq!(s.supersession_log.len(), SUPERSESSION_LOG_CAP);
        assert_eq!(s.supersession_log[199]["new_value"], json!("v205"));
        assert_eq!(s.supersession_log[0]["new_value"], json!("v6"));
    }

    #[test]
    fn a_direct_confirm_clears_the_dream_mark() {
        let mut r0 = rec("e", "a", "v");
        r0.support = vec!["user".into()];
        r0.provenance = vec!["dream:user".into(), "ep1".into()];
        let mut s = store(vec![r0]);
        s.write_fact(&write("e", "a", "v", "user", 0.5, 2000.0))
            .unwrap();
        assert_eq!(s.records[0].provenance, ["ep1"]);
    }

    #[test]
    fn support_and_freshness_normalise_like_python() {
        assert_eq!(norm_support(Some(" User ")), Some("user"));
        assert_eq!(norm_support(Some("boss")), None);
        assert_eq!(norm_support(None), None);
        assert_eq!(norm_freshness("Volatile"), "volatile");
        assert_eq!(norm_freshness("weekly"), "evergreen");
    }

    /// Write sequences recorded from `memory/cortex.py` on CPython 3.11
    /// (`harness/gen_w2e_cortex_write_goldens.py`): every action, record,
    /// final record field, slot index and audit row must match. Ops `add`
    /// and `remove` replay `add_member` / `remove_member`
    /// (`cortex_members.rs`); op `resolve` replays `resolve`
    /// (`cortex_resolve.rs`), whose None answer is a null action. The
    /// dream and quarantine inputs are optional keys, absent meaning the
    /// neutral value the MCP tools pass. The members and member_guards
    /// sequences were re-recorded from this daemon when #2285 removed the
    /// member cosine confirm, so they are Rust regression snapshots.
    const GOLDEN: &str = include_str!("../../harness/goldens/w2e-cortex-write.json");

    fn label(v: &Value) -> Resolved {
        match v {
            Value::String(s) if s == "inherit" => Resolved::Inherit,
            Value::Object(o) => Resolved::Set(o["set"].as_str().map(str::to_string)),
            other => panic!("bad label {other}"),
        }
    }

    fn record_json(r: &CortexRecord) -> Value {
        let sorted = |v: &[String]| {
            let mut v = v.to_vec();
            v.sort();
            json!(v)
        };
        json!({
            "entity": r.entity, "attribute": r.attribute, "value": r.value,
            "polarity": r.polarity, "status": r.status, "kind": r.kind,
            "confidence": r.confidence, "asserted_at": r.asserted_at,
            "last_confirmed": r.last_confirmed, "supersedes_value": r.supersedes_value,
            "superseded_by_value": r.superseded_by_value, "superseded_at": r.superseded_at,
            "tx_time": r.tx_time, "valid_time": r.valid_time, "hlc_phys": r.hlc_phys,
            "hlc_logical": r.hlc_logical, "writer_id": r.writer_id,
            "session_id": r.session_id, "freshness_class": r.freshness_class,
            "stance": r.stance, "authority": r.authority,
            "distortion_tolerance": r.distortion_tolerance,
            "support": sorted(&r.support), "provenance": sorted(&r.provenance),
            "slot_embedding": r.slot_embedding.is_some(),
            "embedding": r.embedding.as_deref().map(|e| e.iter().map(|&x| f64::from(x)).collect::<Vec<_>>()),
        })
    }

    fn embedding(v: &Value) -> Arc<[f32]> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_f64().unwrap() as f32)
            .collect::<Vec<_>>()
            .into()
    }

    fn strings(v: &Value) -> Vec<String> {
        v.as_array()
            .map(|a| a.iter().map(|s| s.as_str().unwrap().to_string()).collect())
            .unwrap_or_default()
    }

    /// One golden write: `(action, record, members_count)`.
    fn replay(
        s: &mut CortexStore,
        x: &Value,
    ) -> (Option<&'static str>, Option<usize>, Option<usize>) {
        use crate::stores::cortex_members::MemberWrite;
        let text = |k: &str| x[k].as_str().unwrap().to_string();
        let (e, a) = (text("entity"), text("attribute"));
        let now = x["now"].as_f64().unwrap();
        let count = |s: &CortexStore| Some(s.members(&e, &a).len());
        let op = x["op"].as_str().unwrap_or("fact");
        let dream = x["dream"].as_bool().unwrap_or(false);
        if op == "resolve" {
            let hlc = x["hlc"]
                .as_array()
                .map(|h| (h[0].as_i64().unwrap(), h[1].as_i64().unwrap()));
            let got = s.resolve(
                &e,
                &a,
                x["accept"].as_bool().unwrap(),
                now,
                x["support"].as_str().unwrap_or("user"),
                hlc,
                dream,
                x["expect_value"].as_str(),
                &Default::default(),
            );
            return (got.map(|g| g.action), got.map(|g| g.record), None);
        }
        let v = text("value");
        let (action, record, count) = match op {
            "add" => {
                let mw = MemberWrite {
                    entity: &e,
                    attribute: &a,
                    member: &v,
                    embedding: embedding(&x["embedding"]),
                    confidence: x["confidence"].as_f64().unwrap(),
                    now,
                    hlc: (x["hlc"][0].as_i64().unwrap(), x["hlc"][1].as_i64().unwrap()),
                    writer_id: x["writer_id"].as_str().map(str::to_string),
                    session_id: x["session_id"].as_str().map(str::to_string),
                    support: x["support"].as_str().map(str::to_string),
                    provenance: strings(&x["provenance"]),
                    source: Default::default(),
                    dream,
                    said_at: None,
                    deliberate: false,
                    confirm_only: false,
                };
                let got = s.add_member(&mw);
                (got.action, got.record, count(s))
            }
            "remove" => {
                let got = s.remove_member(&e, &a, &v, now, x["support"].as_str(), dream);
                (got.action, got.record, count(s))
            }
            _ => {
                let emb = if x["embedding"].is_null() {
                    vec![1.0, 0.0].into()
                } else {
                    embedding(&x["embedding"])
                };
                let fw = FactWrite {
                    entity: &e,
                    attribute: &a,
                    value: &v,
                    raw: Map::new(),
                    embedding: emb,
                    slot_embedding: Some(vec![0.0, 1.0].into()),
                    confidence: x["confidence"].as_f64().unwrap(),
                    support: norm_support(x["support"].as_str()),
                    now,
                    hlc: (x["hlc"][0].as_i64().unwrap(), x["hlc"][1].as_i64().unwrap()),
                    writer_id: x["writer_id"].as_str().map(str::to_string),
                    session_id: x["session_id"].as_str().map(str::to_string),
                    freshness_class: text("freshness_class"),
                    authority: label(&x["authority"]),
                    distortion_tolerance: label(&x["distortion_tolerance"]),
                    provenance: strings(&x["provenance"]),
                    source: Default::default(),
                    stance: x["stance"].as_str().map(str::to_string),
                    force_contend: x["force_contend"].as_bool().unwrap_or(false),
                    dream,
                    said_at: None,
                    deliberate: false,
                };
                let got = s.write_fact(&fw).unwrap();
                (got.action, Some(got.record), None)
            }
        };
        (Some(action), record, count)
    }

    /// The golden reaches every dream, quarantine, assistant and
    /// `expect_value` branch (each reason, refusal and mark at least once).
    #[test]
    fn the_golden_covers_the_dream_inputs() {
        let golden: Value = serde_json::from_str(GOLDEN).unwrap();
        let mut reasons = std::collections::BTreeSet::new();
        let mut actions = std::collections::BTreeSet::new();
        let mut marks = std::collections::BTreeSet::new();
        let mut stances = 0;
        for seq in golden.as_object().unwrap().values() {
            for row in seq["log"].as_array().unwrap() {
                reasons.insert(row["reason"].as_str().unwrap().to_string());
            }
            for r in seq["results"].as_array().unwrap() {
                if let Some(a) = r["action"].as_str() {
                    actions.insert(a.to_string());
                }
            }
            for r in seq["records"].as_array().unwrap() {
                for p in r["provenance"].as_array().unwrap() {
                    if let Some(m) = p.as_str().filter(|p| p.starts_with("dream:")) {
                        marks.insert(m.to_string());
                    }
                }
                stances += usize::from(r["stance"].is_string());
            }
        }
        for reason in [
            "quarantine_low_trust",
            "direct_write",
            "assistant_origin",
            "member_add_blocked_assistant",
            "member_add_blocked_tier",
            "member_add_blocked_direct",
        ] {
            assert!(reasons.contains(reason), "{reason}");
        }
        for action in ["member_remove_refused", "refused_changed", "refused_direct"] {
            assert!(actions.contains(action), "{action}");
        }
        assert_eq!(
            marks.into_iter().collect::<Vec<_>>(),
            ["dream:action", "dream:user"]
        );
        assert!(stances >= 3);
    }

    #[test]
    fn write_sequences_match_python() {
        let golden: Value = serde_json::from_str(GOLDEN).unwrap();
        let golden = golden.as_object().unwrap();
        assert!(golden.len() >= 3);
        for (name, seq) in golden {
            let c = &seq["config"];
            let mut s = CortexStore {
                protect_provenance: c["protect_provenance"].as_bool().unwrap(),
                supersede_confidence_margin: c["supersede_confidence_margin"].as_f64().unwrap(),
                reinforce_rate: c["reinforce_rate"].as_f64().unwrap(),
                ..CortexStore::default()
            };
            for (i, x) in seq["writes"].as_array().unwrap().iter().enumerate() {
                let (action, record, count) = replay(&mut s, x);
                let want = &seq["results"][i];
                assert_eq!(json!(action), want["action"], "{name} write {i}");
                assert_eq!(
                    record.map(|r| r as u64),
                    want["record"].as_u64(),
                    "{name} write {i}"
                );
                assert_eq!(
                    count.map(|c| c as u64),
                    want["members_count"].as_u64(),
                    "{name} write {i}"
                );
            }
            let records: Vec<Value> = s.records.iter().map(record_json).collect();
            let want_records = seq["records"].as_array().unwrap();
            assert_eq!(records.len(), want_records.len(), "{name}");
            for (i, (got, want)) in records.iter().zip(want_records).enumerate() {
                assert_eq!(got, want, "{name} record {i}");
            }
            assert_eq!(
                Value::Array(s.supersession_log.clone()),
                seq["log"],
                "{name} log"
            );
            let dirty: Vec<Value> = s.dirty_slots.iter().map(|k| json!([k.0, k.1])).collect();
            assert_eq!(
                Value::Array(dirty),
                seq["dirty_slots"],
                "{name} dirty slots"
            );
            assert_eq!(json!(s.meta_dirty), seq["meta_dirty"], "{name}");
            let mut current: Vec<_> = s.current.iter().collect();
            current.sort();
            let current: Vec<Value> = current
                .into_iter()
                .map(|(k, i)| json!([[k.0, k.1], i]))
                .collect();
            assert_eq!(Value::Array(current), seq["current"], "{name} current");
            let mut members: Vec<_> = s.members.iter().collect();
            members.sort();
            let members: Vec<Value> = members
                .into_iter()
                .map(|(k, v)| json!([[k.0, k.1], v]))
                .collect();
            assert_eq!(Value::Array(members), seq["members"], "{name} members");
        }
    }
}
