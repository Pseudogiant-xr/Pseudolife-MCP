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

use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::{Value, json};

use super::cortex::{CortexRecord, CortexStore, SlotKey, py_isspace, slot_key};
use super::cortex_write::{
    FactWrite, LogAnchor, LogRow, add_unique, clean_prov, direct_backed, mark_new_record,
    mark_tier, norm_support, norm_value, py_max, py_min, rank, union_prov,
};
use crate::labels::Resolved;

/// `MEMBER_DEDUP_COSINE` (`cortex.py:157`).
pub const MEMBER_DEDUP_COSINE: f64 = 0.9;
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

/// The sum of float32 products, accumulated in f64 and rounded once to
/// f32: torch's float32 `dot` and `norm` run a BLAS reduction (FMA, its own
/// summation order) that this cannot reproduce; f64 accumulation lands
/// within one f32 step of it (measured on 2,000 unit 1024-vectors: 37%
/// identical, the rest at most 4.5e-8 apart in the cosine).
fn sum_products(a: &[f32], b: &[f32]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| f64::from(x * y))
        .sum::<f64>() as f32
}

/// The dedup cosine (`cortex.py:975-977`): float32 `m @ e / (m.norm() *
/// e.norm() + 1e-12)`, or 0.0 when the member has no embedding.
pub fn member_cosine(member: Option<&[f32]>, emb: &[f32]) -> f64 {
    let Some(m) = member else {
        return 0.0;
    };
    let denom = sum_products(m, m).sqrt() * sum_products(emb, emb).sqrt() + 1e-12_f32;
    f64::from(sum_products(m, emb) / denom)
}

/// Articles: a rewording may add, drop or swap one ("Owns a bicycle" is
/// "Owns the bicycle").
const MEMBER_ARTICLES: [&str; 3] = ["a", "an", "the"];

/// Present-tense `be`/`do`/`have` and their class. A rewording may add or
/// drop them ("Is a vegetarian" is "Vegetarian"), but two members that both
/// have some must have the same classes at the same places ("Is a doctor"
/// is not "Has a doctor"). Past and modal forms (was, did, had, will,
/// could) stay content words, because they change the fact (#2285).
#[rustfmt::skip]
const MEMBER_AUXILIARIES: [(&str, &str); 10] = [
    ("is", "is"), ("are", "is"), ("am", "is"), ("be", "be"), ("been", "been"),
    ("being", "being"), ("do", "do"), ("does", "do"), ("has", "has"), ("have", "has"),
];

/// Possessive determiners and pronouns. A rewording may add or drop them
/// ("Visits his parents" is "Visits parents"), but two members that both
/// have some must have the same ones at the same places ("his dog" is not
/// "her dog").
#[rustfmt::skip]
const MEMBER_POSSESSIVES: [&str; 12] = [
    "his", "her", "hers", "their", "theirs", "my", "mine", "our", "ours", "your", "yours", "its",
];

/// Word forms that name the same thing: unit names, their plurals and their
/// usual abbreviations, so "5 km" is "five kilometres", and "each" for
/// "every". One-letter symbols ("m", "g", "h") are left out, because each
/// names more than one unit (metres, minutes, million) and a false merge
/// loses a fact. Only member dedup reads these; the scalar echo check keeps
/// its own keys.
#[rustfmt::skip]
const MEMBER_FOLDS: [(&str, &str); 59] = [
    ("each", "every"),
    ("kilometre", "km"), ("kilometres", "km"), ("kilometer", "km"), ("kilometers", "km"),
    ("metre", "meter"), ("metres", "meter"), ("meters", "meter"),
    ("centimetre", "cm"), ("centimetres", "cm"), ("centimeter", "cm"), ("centimeters", "cm"),
    ("millimetre", "mm"), ("millimetres", "mm"), ("millimeter", "mm"), ("millimeters", "mm"),
    ("miles", "mile"), ("feet", "foot"), ("ft", "foot"), ("inches", "inch"),
    ("kilogram", "kg"), ("kilograms", "kg"), ("kilo", "kg"), ("kilos", "kg"),
    ("grams", "gram"), ("lbs", "lb"), ("pound", "lb"), ("pounds", "lb"),
    ("litres", "litre"), ("liter", "litre"), ("liters", "litre"),
    ("millilitre", "ml"), ("millilitres", "ml"), ("milliliter", "ml"), ("milliliters", "ml"),
    ("seconds", "second"), ("sec", "second"), ("secs", "second"),
    ("minutes", "minute"), ("min", "minute"), ("mins", "minute"),
    ("hours", "hour"), ("hr", "hour"), ("hrs", "hour"),
    ("days", "day"), ("weeks", "week"), ("months", "month"), ("years", "year"),
    ("yr", "year"), ("yrs", "year"), ("decades", "decade"),
    ("dollars", "dollar"), ("cents", "cent"), ("euros", "euro"),
    ("degrees", "degree"),
    ("tonnes", "tonne"), ("tons", "ton"), ("kms", "km"), ("kgs", "kg"),
];

/// A negated auxiliary written as one word, and the word it negates:
/// "doesnt" is "does not", "cannot" is "can not".
#[rustfmt::skip]
const MEMBER_BARE_NEGATIONS: [(&str, &str); 21] = [
    ("cannot", "can"), ("dont", "do"), ("doesnt", "does"), ("didnt", "did"), ("isnt", "is"),
    ("arent", "are"), ("wasnt", "was"), ("werent", "were"), ("hasnt", "has"),
    ("havent", "have"), ("hadnt", "had"), ("cant", "can"), ("couldnt", "could"),
    ("wouldnt", "would"), ("shouldnt", "should"), ("wont", "will"), ("mustnt", "must"),
    ("aint", "is"), ("neednt", "need"), ("mightnt", "might"), ("shant", "shall"),
];

/// The stem a "n't" contraction leaves before its `t` ("doesn't" tokenises
/// to `doesn` and `t`, "can't" to `can` and `t`), and the word it negates.
#[rustfmt::skip]
const MEMBER_CONTRACTION_STEMS: [(&str, &str); 20] = [
    ("don", "do"), ("doesn", "does"), ("didn", "did"), ("isn", "is"), ("aren", "are"),
    ("wasn", "was"), ("weren", "were"), ("hasn", "has"), ("haven", "have"), ("hadn", "had"),
    ("can", "can"), ("couldn", "could"), ("wouldn", "would"), ("shouldn", "should"),
    ("won", "will"), ("mustn", "must"), ("ain", "is"), ("needn", "need"),
    ("mightn", "might"), ("shan", "shall"),
];

/// What a word after an apostrophe stands for: "'ve" is "have", "'re" "are",
/// "'m" "am" and "'s" "is" (or "has", or a possessive), all then dropped as
/// function words; "'ll" is "will". "'d" (had or would) stays a word.
#[rustfmt::skip]
const MEMBER_APOSTROPHE_SUFFIXES: [(&str, &str); 5] = [
    ("s", "is"), ("ve", "have"), ("re", "are"), ("m", "am"), ("ll", "will"),
];

/// The apostrophes a contraction is written with, typographic and mistyped
/// ones included.
const MEMBER_APOSTROPHES: [char; 5] = ['\'', '\u{2019}', '\u{2bc}', '\u{2018}', '\u{b4}'];

/// Punctuation that only separates words: it makes no word of its own, but
/// a spelled number does not join across it ("twenty, five" is not 25). A
/// full stop or comma between digits, and a hyphen not between two letters,
/// are symbols instead (`member_pieces`).
#[rustfmt::skip]
const MEMBER_BREAKS: [char; 22] = [
    ',', ';', ':', '!', '?', '.', '"', '(', ')', '[', ']', '{', '}', '\u{201c}', '\u{201d}',
    '\u{ab}', '\u{bb}', '\u{2026}', '\u{2013}', '\u{2014}', '\u{bf}', '\u{a1}',
];

fn lookup<'a>(table: &[(&'a str, &'a str)], t: &str) -> Option<&'a str> {
    table.iter().find(|(k, _)| *k == t).map(|(_, v)| *v)
}

/// One piece of a member's text (`member_pieces`).
#[derive(Debug, PartialEq)]
enum Piece {
    /// Letters or digits. `apos` when an apostrophe inside a word stands
    /// right before it ("doesn't" is `doesn`, then `t`); `glued` when it was
    /// split from the word before at a change between digit and letter
    /// ("5a" is `5`, then a glued `a`, which is never a function word).
    Word {
        text: String,
        apos: bool,
        glued: bool,
    },
    /// A character that carries meaning and is a word of its own: a sign, a
    /// currency, `#`, `%`, `/`, a decimal point or a hyphen next to a digit.
    Symbol(char),
    /// Separating punctuation (`MEMBER_BREAKS`).
    Break,
}

/// A member's text in pieces: NFC, casefolded (`norm_value`), split on
/// whitespace and punctuation and between a digit and a letter ("5km" is
/// "5 km"). A combining mark stays in its word. A comma before exactly three
/// digits groups a number ("5,000" is 5000); a hyphen between two letters
/// only joins them ("twenty-five", like "twenty five").
fn member_pieces(value: &str) -> Vec<Piece> {
    use unicode_normalization::UnicodeNormalization;
    use unicode_normalization::char::canonical_combining_class;
    let chars: Vec<char> = norm_value(value).nfc().collect();
    let digit = |i: usize| chars.get(i).is_some_and(|c| c.is_numeric());
    let letter = |i: usize| chars.get(i).is_some_and(|c| c.is_alphabetic());
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut apos, mut glued, mut pending_apos) = (false, false, false);
    let flush = |cur: &mut String, out: &mut Vec<Piece>, apos: bool, glued: bool| {
        if !cur.is_empty() {
            out.push(Piece::Word {
                text: std::mem::take(cur),
                apos,
                glued,
            });
        }
    };
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1);
        if c.is_alphanumeric() || (!cur.is_empty() && canonical_combining_class(c) != 0) {
            // The word's own last character, not `prev`: a grouping comma
            // stands between the digits of one number.
            if c.is_alphanumeric() && cur.ends_with(|p: char| p.is_numeric() != c.is_numeric()) {
                flush(&mut cur, &mut out, apos, glued);
                (apos, glued) = (false, true);
            } else if cur.is_empty() {
                (apos, glued) = (pending_apos, false);
            }
            cur.push(c);
            pending_apos = false;
            continue;
        }
        let between_digits = prev.is_some_and(digit) && digit(i + 1);
        if c == ',' && between_digits && (1..=3).all(|k| digit(i + k)) && !digit(i + 4) {
            continue;
        }
        flush(&mut cur, &mut out, apos, glued);
        pending_apos = false;
        if c.is_whitespace() {
            continue;
        }
        let in_word = prev.is_some_and(|p| chars[p].is_alphanumeric())
            && chars.get(i + 1).is_some_and(|n| n.is_alphanumeric());
        if MEMBER_APOSTROPHES.contains(&c) && in_word {
            pending_apos = true;
            continue;
        }
        if c == '-' && prev.is_some_and(letter) && letter(i + 1) {
            continue;
        }
        let symbol = (between_digits && (c == ',' || c == '.'))
            || (c == '.' && digit(i + 1))
            || c == '-'
            || !(MEMBER_BREAKS.contains(&c) || MEMBER_APOSTROPHES.contains(&c));
        out.push(if symbol {
            Piece::Symbol(c)
        } else {
            Piece::Break
        });
    }
    flush(&mut cur, &mut out, apos, glued);
    out
}

/// What a member states, for the dedup: its content words and symbols in
/// order, repeats kept, and per place (one entry per word, then one for
/// any after the last) the possessives and the auxiliaries that stood
/// there. Articles are dropped; spelled cardinals become digits, a tens
/// word and a unit one number ("twenty-five" is 25) and a number before
/// "hundred" or "thousand" its product ("two hundred" is 200), only across
/// whitespace or a hyphen; units and "each" are folded; a negation is the
/// word `not` at its place ("doesn't" and "doesnt" are "does not").
#[derive(Debug, PartialEq)]
struct MemberContent {
    words: Vec<String>,
    possessives: Vec<Vec<String>>,
    auxiliaries: Vec<Vec<String>>,
}

fn member_content(value: &str) -> MemberContent {
    // Contractions and one-word negations to plain words first; `None` is a
    // break, `Some((word, free))` a word that may be a function word when
    // `free` (a glued piece never is).
    let mut plain: Vec<Option<(String, bool)>> = Vec::new();
    let word = |w: &str| Some((w.to_string(), true));
    for piece in member_pieces(value) {
        match piece {
            Piece::Break => plain.push(None),
            Piece::Symbol(c) => plain.push(Some((c.to_string(), false))),
            Piece::Word { text, apos, glued } => {
                if apos {
                    let stem = match plain.last() {
                        Some(Some((p, _))) => lookup(&MEMBER_CONTRACTION_STEMS, p),
                        _ => None,
                    };
                    if text == "t"
                        && let Some(base) = stem
                    {
                        plain.pop();
                        plain.extend([word(base), word("not")]);
                        continue;
                    }
                    if let Some(full) = lookup(&MEMBER_APOSTROPHE_SUFFIXES, &text) {
                        plain.push(word(full));
                        continue;
                    }
                }
                match lookup(&MEMBER_BARE_NEGATIONS, &text).filter(|_| !glued) {
                    Some(base) => plain.extend([word(base), word("not")]),
                    None => plain.push(Some((text, !glued))),
                }
            }
        }
    }
    let mut content = MemberContent {
        words: Vec::new(),
        possessives: Vec::new(),
        auxiliaries: Vec::new(),
    };
    let (mut poss, mut aux): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    // The last word pushed, when it is a spelled number with nothing
    // between it and here: its value and whether a unit may still join it.
    let mut last_spelled: Option<(u64, bool)> = None;
    for item in plain {
        let Some((t, free)) = item else {
            last_spelled = None;
            continue;
        };
        if free {
            if MEMBER_ARTICLES.contains(&t.as_str()) {
                last_spelled = None;
                continue;
            }
            if MEMBER_POSSESSIVES.contains(&t.as_str()) {
                poss.push(t);
                last_spelled = None;
                continue;
            }
            if let Some(class) = lookup(&MEMBER_AUXILIARIES, &t) {
                aux.push(class.to_string());
                last_spelled = None;
                continue;
            }
        }
        let spelled =
            lookup(&crate::dream::gates::SPELLED_NUMBERS, &t).and_then(|d| d.parse::<u64>().ok());
        if let (Some(n), Some((prev, tens))) = (spelled, last_spelled) {
            let joined = if tens && (1..=9).contains(&n) {
                Some(prev + n)
            } else if (n == 100 || n == 1000) && prev < n {
                Some(prev * n)
            } else {
                None
            };
            if let (Some(v), Some(w)) = (joined, content.words.last_mut()) {
                *w = v.to_string();
                last_spelled = Some((v, false));
                continue;
            }
        }
        last_spelled = spelled.map(|n| (n, (20..=90).contains(&n) && n % 10 == 0));
        content.words.push(match spelled {
            Some(n) => n.to_string(),
            None => lookup(&MEMBER_FOLDS, &t).map_or(t, str::to_string),
        });
        content.possessives.push(std::mem::take(&mut poss));
        content.auxiliaries.push(std::mem::take(&mut aux));
    }
    content.possessives.push(poss);
    content.auxiliaries.push(aux);
    content
}

/// Whether one member's per-place possessives (or auxiliaries) fit the
/// other's: a member with none fits any, and two that both have some must
/// have the same at the same places ("his cat and the dog" is not "the cat
/// and his dog").
fn same_places(a: &[Vec<String>], b: &[Vec<String>]) -> bool {
    let none = |s: &[Vec<String>]| s.iter().all(Vec::is_empty);
    none(a) || none(b) || a == b
}

/// Whether two members state the same fact as far as their words show: the
/// same content words and symbols in the same order (`member_content`), and
/// possessives and auxiliaries that fit (`same_places`). A cosine
/// near-match alone is not enough, since under the default embedder members
/// that differ in one word ("Has a cat", "Has a dog"; "six" and "nine"
/// months) embed at 0.92-0.98 once the entity and attribute are prefixed
/// (#2285, measured through a daemon on 12 December 2026).
pub fn same_member_content(a: &str, b: &str) -> bool {
    let (a, b) = (member_content(a), member_content(b));
    a.words == b.words
        && same_places(&a.possessives, &b.possessives)
        && same_places(&a.auxiliaries, &b.auxiliaries)
}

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
    /// A dream member op.
    pub dream: bool,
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
            stance: None,
            force_contend: false,
            dream: self.dream,
        }
    }
}

/// `WriteResult` of a member write: the action and the record it names,
/// None for a record Python never stores (invalid, capped, not found).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemberOutcome {
    pub action: &'static str,
    pub record: Option<usize>,
}

fn outcome(action: &'static str, record: Option<usize>) -> MemberOutcome {
    MemberOutcome { action, record }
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

    /// The one-way scalar-to-set conversion (`cortex.py:936-970`): the
    /// scalar is superseded and logged, the drops of a non-default class
    /// and of its labels are stamped on that log row, and the old value
    /// rides on as a member with its own support, provenance and clocks.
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
        self.push_member(rec);
    }

    /// The guarded add equals the current scalar (`cortex.py:875-882`,
    /// `:915-923`): confirm it (last_confirmed, provenance, support and
    /// confidence; tx_time, hlc and writer are not advanced).
    fn confirm_scalar_by_member(&mut self, idx: usize, w: &MemberWrite<'_>) -> MemberOutcome {
        let conf = self.confirmed_confidence(self.records[idx].confidence, w.confidence);
        let cur = &mut self.records[idx];
        cur.last_confirmed = w.now;
        union_prov(cur, &w.provenance);
        if let Some(sup) = w.sup() {
            mark_tier(cur, sup, w.dream);
            add_unique(&mut cur.support, sup);
        }
        cur.confidence = conf;
        outcome("confirmed", Some(idx))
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
        let sup = w.sup();
        if let Some(idx) = self.current.get(&key).copied() {
            if is_aggregate_value(&self.records[idx].value) {
                // A number-led total is protected, never converted.
                self.dirty_slots.insert(key.clone());
                if nv == norm_value(&self.records[idx].value) {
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
                if nv == norm_value(&self.records[idx].value) {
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
        // Dedup against the current members: the same normalised value, or a
        // restatement (`same_member_content`). The words decide; the cosine
        // (at least MEMBER_DEDUP_COSINE, kept from Python) is a pre-filter
        // that a restatement clears in practice, and it no longer confirms on
        // its own (#2285: it merged members that differ in one word, and the
        // new one was lost).
        let members = self.members.get(&key).cloned().unwrap_or_default();
        for &i in &members {
            let m = &self.records[i];
            let same_norm = norm_value(&m.value) == nv;
            let near = !crate::mutants::active("mcp-set-add-no-cosine-dedup")
                && member_cosine(m.embedding.as_deref(), &w.embedding) >= MEMBER_DEDUP_COSINE
                && (crate::mutants::active("mcp-set-add-no-content-check")
                    || same_member_content(&m.value, w.member));
            if same_norm || near {
                self.dirty_slots.insert(key.clone());
                let m = &mut self.records[i];
                m.last_confirmed = w.now;
                union_prov(m, &w.provenance);
                // The confirming tier accumulates (a dream confirm only on
                // an exact match); an assistant corroboration never does.
                if let Some(sup) = sup.filter(|s| *s != "assistant")
                    && (same_norm || !w.dream)
                {
                    mark_tier(m, sup, w.dream);
                    add_unique(&mut m.support, sup);
                }
                m.confidence = py_min(1.0, py_max(m.confidence, w.confidence));
                return outcome("member_confirmed", Some(i));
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
            let parked = self.contend(None, &w.as_fact(None), "member_add_blocked_assistant");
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
        if let Some(raw) = w.support.as_ref().filter(|s| !s.is_empty()) {
            rec.support = vec![raw.clone()];
        }
        mark_new_record(&mut rec, sup, w.dream);
        let i = self.push_member(rec);
        self.settle_matching_contender(&key, i, &w.as_fact(None));
        outcome("member_added", Some(i))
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::cortex::tests::{rec, store};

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
            dream: false,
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
    fn cosine_is_float32_and_zero_without_an_embedding() {
        // Python: 0.9000000357627869 for these float32 vectors.
        let c = member_cosine(Some(&[0.9, 0.435_889_9]), &[1.0, 0.0]);
        assert_eq!(c, 0.900_000_035_762_786_9);
        assert_eq!(member_cosine(None, &[1.0, 0.0]), 0.0);
        assert_eq!(member_cosine(Some(&[0.0, 0.0]), &[0.0, 0.0]), 0.0);
    }

    #[test]
    fn a_hydrated_member_without_an_embedding_never_dedups_by_cosine() {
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
    /// settles the contender; an add that only confirms a near-identical
    /// member, or is capped, leaves it parked, which is why the hint and
    /// the `slot_holds_set` refusal also offer the discard.
    #[test]
    fn an_add_of_the_parked_value_settles_it_unless_it_only_confirms_or_is_capped() {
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

        // A member near the parked value that restates it ("the gamma"):
        // adding the parked value then only confirms that member (a near
        // member with other content words is a new member, #2285).
        assert_eq!(
            s.add_member(&join("gamma", one_hot(2), 4.0)).action,
            "contested"
        );
        let mut near = one_hot(2);
        near[3] = 0.1;
        assert_eq!(
            s.add_member(&add("box", "tags", "the gamma", near, 5.0))
                .action,
            "member_added"
        );
        let r = s.add_member(&add("box", "tags", "gamma", one_hot(2), 6.0));
        assert_eq!(r.action, "member_confirmed");
        assert_eq!(s.contenders_for("box", "tags").len(), 1);
        let got = s
            .resolve("box", "tags", false, 7.0, "user", None, false, None)
            .unwrap();
        assert_eq!(got.action, "contested");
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
            (10.0, Some(10.0), Some(10.0))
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

    /// Two embeddings at cosine 0.95, above `MEMBER_DEDUP_COSINE`: under the
    /// default embedder, members that differ in one value word embed this
    /// close once the entity and attribute are prefixed (#2285).
    fn near_pair() -> (Vec<f32>, Vec<f32>) {
        (vec![1.0, 0.0], vec![0.95, 0.312_249_9])
    }

    /// Adds `first` then `second` at the near pair's cosine, in that order
    /// and reversed; returns the second add's action and the member count
    /// for each order.
    fn near_add(first: &str, second: &str) -> [(&'static str, usize); 2] {
        let (e1, e2) = near_pair();
        assert!(member_cosine(Some(&e1), &e2) >= MEMBER_DEDUP_COSINE);
        [(first, second), (second, first)].map(|(a, b)| {
            let mut s = CortexStore::default();
            assert_eq!(
                s.add_member(&add("Alex", "routines", a, e1.clone(), 1.0))
                    .action,
                "member_added"
            );
            let r = s.add_member(&add("Alex", "routines", b, e2.clone(), 2.0));
            (r.action, s.members("Alex", "routines").len())
        })
    }

    /// #2285: a near member that changes the number is a new member; a
    /// rewording of the first is still a confirmation.
    #[test]
    fn a_near_member_that_changes_a_spelled_number_is_added() {
        let (e1, e2) = near_pair();
        let mut s = CortexStore::default();
        let six = "Visits parents every six months";
        s.add_member(&add("Alex", "routines", six, e1.clone(), 1.0));
        let r = s.add_member(&add(
            "Alex",
            "routines",
            "Visits parents every nine months",
            e2.clone(),
            2.0,
        ));
        assert_eq!(r.action, "member_added");
        assert_eq!(s.members("Alex", "routines").len(), 2);
        let r = s.add_member(&add(
            "Alex",
            "routines",
            "Visits his parents every six months",
            e1,
            3.0,
        ));
        assert_eq!(r.action, "member_confirmed");
        assert_eq!(s.records[r.record.unwrap()].value, six);
        assert_eq!(s.members("Alex", "routines").len(), 2);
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

    /// The near-misses of #2285: a rewording, and a number written as a
    /// word beside the same number as digits, stay one member.
    #[test]
    fn near_members_that_restate_the_same_fact_are_confirmed() {
        for (a, b) in [
            (
                "Visits parents every six months",
                "Visits his parents every six months",
            ),
            (
                "Visits parents every 6 months",
                "Visits parents every six months",
            ),
            (
                "Runs 5 km every morning",
                "Runs five kilometres every morning",
            ),
            ("Does not eat meat", "Doesn't eat meat"),
            ("Runs each morning", "Runs every morning"),
            (
                "Runs 25 km every morning",
                "Runs twenty-five kilometres every morning",
            ),
            ("Runs 5km every morning", "Runs 5 km every morning"),
            (
                "We have backed up the database",
                "We've backed up the database",
            ),
            ("Looks after the dog", "Looks after his dog"),
            (
                "Walks 5,000 steps every morning",
                "Walks 5000 steps every morning",
            ),
            ("Caf\u{e9} de Flore", "Cafe\u{301} de Flore"),
        ] {
            assert_eq!(
                near_add(a, b),
                [("member_confirmed", 1); 2],
                "{a:?} / {b:?}"
            );
        }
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
    /// another fact (the conductor's review of #2285: comparing content as a
    /// set merged each of these).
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

    /// Two different possessives at one place are two facts; one against
    /// none is a rewording.
    #[test]
    fn near_members_with_different_possessives_are_both_kept() {
        assert_eq!(
            near_add("Looks after his dog", "Looks after her dog"),
            [("member_added", 2); 2]
        );
        assert_eq!(
            near_add("Looks after his dog", "Looks after the dog"),
            [("member_confirmed", 1); 2]
        );
    }

    /// Symbols, auxiliaries and possessives that differ state different
    /// facts (the opener's review of #2285: each merged when they were
    /// dropped).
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

    /// The cosine is still a necessary condition: a restatement whose
    /// embedding is below MEMBER_DEDUP_COSINE is a new member.
    #[test]
    fn a_restatement_at_a_distant_embedding_is_added() {
        let mut s = CortexStore::default();
        s.add_member(&add("Alex", "routines", "Runs 5 km", vec![1.0, 0.0], 1.0));
        let r = s.add_member(&add(
            "Alex",
            "routines",
            "Runs five kilometres",
            vec![0.0, 1.0],
            2.0,
        ));
        assert_eq!(r.action, "member_added");
        assert_eq!(s.members("Alex", "routines").len(), 2);
    }

    /// A rewording that adds a content word is a second member: a duplicate
    /// to tidy later, never a lost fact (the ruled trade-off, #2285).
    #[test]
    fn a_near_member_that_adds_a_content_word_is_added() {
        assert_eq!(
            near_add("Jellyfin media server", "Jellyfin media streaming server"),
            [("member_added", 2); 2]
        );
    }

    #[test]
    fn member_content_drops_function_words_only() {
        // Articles, a lone possessive and present-tense be/do/have.
        for (a, b) in [
            (
                "Visits parents every six months",
                "Visits his parents every six months",
            ),
            ("Owns bicycle", "Owns a bicycle"),
            ("Owns the bicycle", "Owns an bicycle"),
            ("Alex's bike", "Alex bike"),
            ("Keeps keys in the drawer", "Keeps her keys in the drawer"),
            ("Is a vegetarian", "Vegetarian"),
            ("Has a cat", "cat"),
            ("Have been to Japan", "To Japan"),
        ] {
            assert!(same_member_content(a, b), "{a:?} / {b:?}");
            assert!(same_member_content(b, a), "{b:?} / {a:?}");
        }
        // Near misses: past, modal and other content words count.
        for (a, b) in [
            ("Has a cat", "Had a cat"),
            ("Does yoga", "Did yoga"),
            ("Is vegetarian", "Was vegetarian"),
            ("Travels in May", "Will travel in May"),
            ("Owns a bicycle", "Owns a bicycle and a car"),
            ("Flies to Sydney", "Flies from Sydney"),
        ] {
            assert!(!same_member_content(a, b), "{a:?} / {b:?}");
            assert!(!same_member_content(b, a), "{b:?} / {a:?}");
        }
    }

    #[test]
    fn member_content_folds_numbers_units_and_each() {
        for (a, b) in [
            (
                "Visits parents every 6 months",
                "Visits parents every six months",
            ),
            (
                "Runs 5 km every morning",
                "Runs five kilometres every morning",
            ),
            ("Runs 5 kilometers", "runs 5 KM"),
            ("Sleeps 8 hours", "Sleeps eight hrs"),
            ("Walks 2 miles daily", "Walks two mile daily"),
            ("Runs each morning", "Runs every morning"),
            ("Budget of twenty dollars", "Budget of 20 dollar"),
            ("Runs 5km every morning", "Runs 5 km every morning"),
        ] {
            assert!(same_member_content(a, b), "{a:?} / {b:?}");
            assert!(same_member_content(b, a), "{b:?} / {a:?}");
        }
        for (a, b) in [
            (
                "Visits parents every six months",
                "Visits parents every nine months",
            ),
            ("Runs 5 km", "Runs 10 km"),
            ("Runs 5 km", "Runs 5 miles"),
            ("Sleeps 8 hours", "Sleeps 8 minutes"),
            ("Runs 2.5 km", "Runs 25 km"),
            ("Backup runs daily", "Backup runs weekly"),
            ("Team standup on Monday", "Team standup on Friday"),
        ] {
            assert!(!same_member_content(a, b), "{a:?} / {b:?}");
            assert!(!same_member_content(b, a), "{b:?} / {a:?}");
        }
    }

    #[test]
    fn member_content_keeps_different_possessives_apart() {
        for (a, b) in [
            ("Looks after his dog", "Looks after dog"),
            ("Looks after his dog", "Looks after his dog"),
            ("The dog is mine", "The dog"),
        ] {
            assert!(same_member_content(a, b), "{a:?} / {b:?}");
            assert!(same_member_content(b, a), "{b:?} / {a:?}");
        }
        for (a, b) in [
            ("Looks after his dog", "Looks after her dog"),
            (
                "Keeps their keys in the drawer",
                "Keeps her keys in the drawer",
            ),
            ("The dog is mine", "The dog is yours"),
            ("My car", "Your car"),
            // A possessive moved to another word.
            ("Feeds his cat and the dog", "Feeds the cat and his dog"),
        ] {
            assert!(!same_member_content(a, b), "{a:?} / {b:?}");
            assert!(!same_member_content(b, a), "{b:?} / {a:?}");
        }
    }

    #[test]
    fn member_content_keeps_word_order_and_repeats() {
        for (a, b) in [
            ("Runs 5 km in 10 minutes", "Runs 10 km in 5 minutes"),
            ("Meeting on 12/11", "Meeting on 11/12"),
            ("Due 2026-11-12", "Due 2026-12-11"),
            ("Runs 2.5 km", "Runs 5.2 km"),
            ("Version 1.2", "Version 2.1"),
            ("Version 1.2", "Version 12"),
            ("Lost to Chelsea 2-1", "Lost to Chelsea 1-2"),
            ("Flight from Sydney to Perth", "Flight from Perth to Sydney"),
            ("Alice manages Bob", "Bob manages Alice"),
            ("Bye", "Bye bye"),
        ] {
            assert!(!same_member_content(a, b), "{a:?} / {b:?}");
            assert!(!same_member_content(b, a), "{b:?} / {a:?}");
        }
        // The same words in the same order, other separators.
        for (a, b) in [
            (
                "Flight from Sydney to Perth",
                "Flight: from Sydney, to Perth",
            ),
            ("Lives in Perth", "Lives in Perth."),
        ] {
            assert!(same_member_content(a, b), "{a:?} / {b:?}");
            assert!(same_member_content(b, a), "{b:?} / {a:?}");
        }
    }

    #[test]
    fn member_content_keeps_symbols_that_carry_meaning() {
        for (a, b) in [
            ("Prefers C++", "Prefers C#"),
            ("Prefers C++", "Prefers C"),
            ("Timezone UTC+10", "Timezone UTC-10"),
            ("Low of -5 degrees", "Low of 5 degrees"),
            ("Costs $5", "Costs \u{20ac}5"),
            ("Dose 2.5 mg", "Dose 2-5 mg"),
            ("Takes 1/2 cup", "Takes 1.2 cup"),
            ("Blood type A+", "Blood type A-"),
            // A letter split from a number is never an article.
            ("Apartment 5A", "Apartment 5"),
            // Another separator between digits is another symbol.
            ("Meeting on 12/11", "Meeting on 12-11"),
            ("Scores 2,1", "Scores 21"),
            // A combining mark stays in its word.
            ("pe\u{301}che\u{301}", "pe\u{302}che"),
        ] {
            assert!(!same_member_content(a, b), "{a:?} / {b:?}");
            assert!(!same_member_content(b, a), "{b:?} / {a:?}");
        }
        for (a, b) in [
            (
                "Flight from Sydney to Perth",
                "Flight: from Sydney, to Perth!",
            ),
            ("Walks 5,000 steps", "Walks 5000 steps"),
            ("Population 1,234,567", "Population 1234567"),
            ("Five thousand steps", "5,000 steps"),
            ("Caf\u{e9} de Flore", "Cafe\u{301} de Flore"),
            ("Twenty-five", "Twenty five"),
            ("Runs 5km", "Runs 5 km"),
        ] {
            assert!(same_member_content(a, b), "{a:?} / {b:?}");
            assert!(same_member_content(b, a), "{b:?} / {a:?}");
        }
    }

    #[test]
    fn member_content_compares_auxiliaries_by_place() {
        for (a, b) in [
            ("Is a vegetarian", "Vegetarian"),
            ("Has been promoted", "Promoted"),
            ("Parents are visiting", "Parents is visiting"),
            ("Does not eat meat", "Doesn't eat meat"),
        ] {
            assert!(same_member_content(a, b), "{a:?} / {b:?}");
            assert!(same_member_content(b, a), "{b:?} / {a:?}");
        }
        for (a, b) in [
            ("Is a doctor", "Has a doctor"),
            ("Is a manager", "Has a manager"),
            ("Has been promoted", "Is being promoted"),
            ("He's finished", "He has finished"),
        ] {
            assert!(!same_member_content(a, b), "{a:?} / {b:?}");
            assert!(!same_member_content(b, a), "{b:?} / {a:?}");
        }
    }

    #[test]
    fn member_content_expands_apostrophe_contractions() {
        for (a, b) in [
            (
                "We have backed up the database",
                "We've backed up the database",
            ),
            ("The backups are encrypted", "The backups're encrypted"),
            ("I am home", "I\u{2019}m home"),
            ("It is raining", "It's raining"),
            ("We will travel", "We'll travel"),
            ("Alex's bike", "Alex bike"),
        ] {
            assert!(same_member_content(a, b), "{a:?} / {b:?}");
            assert!(same_member_content(b, a), "{b:?} / {a:?}");
        }
        for (a, b) in [
            // "'d" is had or would: a word of its own.
            ("We'd left early", "We left early"),
            // A suffix counts only after an apostrophe inside a word.
            ("Plan S", "Plan"),
            ("We ve backed up", "We backed up"),
        ] {
            assert!(!same_member_content(a, b), "{a:?} / {b:?}");
            assert!(!same_member_content(b, a), "{b:?} / {a:?}");
        }
    }

    #[test]
    fn member_content_joins_spelled_compound_numbers() {
        for (a, b) in [
            ("Runs twenty-five kilometres", "Runs 25 km"),
            ("Twenty five", "25"),
            ("Two hundred dollars", "200 dollars"),
            ("Five thousand steps", "5000 steps"),
            ("A hundred days", "100 days"),
            ("Twenty-five thousand", "25000"),
        ] {
            assert!(same_member_content(a, b), "{a:?} / {b:?}");
            assert!(same_member_content(b, a), "{b:?} / {a:?}");
        }
        for (a, b) in [
            ("Runs twenty-five km", "Runs 20 km"),
            ("Runs twenty-five km", "Runs 5 km"),
            ("Twenty five", "Five twenty"),
            // Only a tens word takes a unit, and only a smaller number is
            // multiplied: no other spelled run is summed.
            ("Ten five", "15"),
            ("One two three", "6"),
            ("Thousand hundred", "100000"),
            ("Two hundred fifty", "250"),
            // Only across whitespace or a hyphen, with nothing dropped.
            ("Kids aged twenty, five and two", "Kids aged 25 and 2"),
            ("Twenty, a hundred", "2000"),
            ("Twenty a hundred", "2000"),
        ] {
            assert!(!same_member_content(a, b), "{a:?} / {b:?}");
            assert!(!same_member_content(b, a), "{b:?} / {a:?}");
        }
    }

    #[test]
    fn member_content_compares_negation_at_its_place() {
        for (a, b) in [
            ("Does not eat meat", "Doesn't eat meat"),
            ("Does not eat meat", "Doesn\u{2019}t eat meat"),
            ("Does not eat meat", "Doesnt eat meat"),
            ("Cannot swim", "Can't swim"),
            ("Can not swim", "Cant swim"),
            ("Will not travel", "Won't travel"),
            ("Did not finish", "Didn't finish"),
            ("Is not home", "Isn't home"),
            ("Need not worry", "Neednt worry"),
            ("Does not eat meat", "Doesn\u{b4}t eat meat"),
            ("Does not eat meat", "Doesn\u{2018}t eat meat"),
        ] {
            assert!(same_member_content(a, b), "{a:?} / {b:?}");
            assert!(same_member_content(b, a), "{b:?} / {a:?}");
        }
        for (a, b) in [
            ("Eats meat", "Does not eat meat"),
            ("Eats meat", "Doesn't eat meat"),
            ("Can swim", "Cannot swim"),
            ("Will travel", "Won't travel"),
            ("Feature flag enabled", "Feature flag not enabled"),
            ("Coffee with sugar", "Coffee without sugar"),
            // A contraction stem is folded only before its `t`.
            ("Won the race", "Will the race"),
            // The negation's place counts, not only its presence.
            ("Eats fish but not meat", "Eats meat but not fish"),
            ("Not lunch but dinner", "Lunch but not dinner"),
            // Another negating word is another word.
            ("Coffee without sugar", "Coffee no sugar"),
        ] {
            assert!(!same_member_content(a, b), "{a:?} / {b:?}");
            assert!(!same_member_content(b, a), "{b:?} / {a:?}");
        }
    }

    /// A dream adds members through the same `add_member` (dream/run.rs
    /// calls `set_members::set_add` with `dream: true`): the same check.
    #[test]
    fn a_dream_member_add_takes_the_same_content_check() {
        let (e1, e2) = near_pair();
        let dream = |m: &'static str, emb: Vec<f32>, t: f64| {
            let mut w = add("Alex", "routines", m, emb, t);
            w.support = Some("agent".into());
            w.dream = true;
            w
        };
        let mut s = CortexStore::default();
        let six = "Visits parents every six months";
        assert_eq!(
            s.add_member(&dream(six, e1.clone(), 1.0)).action,
            "member_added"
        );
        let r = s.add_member(&dream("Visits parents every nine months", e2.clone(), 2.0));
        assert_eq!(r.action, "member_added");
        let r = s.add_member(&dream("Visits his parents every six months", e2, 3.0));
        assert_eq!(r.action, "member_confirmed");
        assert_eq!(s.records[r.record.unwrap()].value, six);
        assert_eq!(s.members("Alex", "routines").len(), 2);
    }

    /// A dream's near confirm (same content, other words) adds no tier; its
    /// exact confirm does, with the `dream:` mark. The `member_guards`
    /// golden covered the near case with "wrench set", which now adds a
    /// content word and so is a new member (#2285).
    #[test]
    fn a_dream_near_confirm_accumulates_no_tier() {
        let (e1, e2) = near_pair();
        let mut s = CortexStore::default();
        s.add_member(&add("garage", "tools", "wrench", e1.clone(), 1.0));
        let mut near = add("garage", "tools", "the wrench", e2, 2.0);
        near.support = Some("user".into());
        near.dream = true;
        let r = s.add_member(&near);
        assert_eq!(r.action, "member_confirmed");
        let m = &s.records[r.record.unwrap()];
        assert!(m.support.is_empty() && m.provenance.is_empty(), "{m:?}");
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
    /// up to the cap (#2285).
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
        }
        assert_eq!(s.members("cap box", "tags").len(), MAX_CURRENT_MEMBERS);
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
}
