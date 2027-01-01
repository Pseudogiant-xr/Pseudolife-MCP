//! The dream extractor client (`memory/dream.py`): endpoint resolution, the
//! extractor builders, the endpoint probes, and the OpenAI-compatible
//! `/chat/completions` calls with their reply parsing.
//!
//! The request body is Python's `json.dumps` byte for byte
//! (`crate::pyjson::dumps`): the stub-extractor differential compares the
//! two daemons' outbound bodies exactly. Reply parsing follows Python's
//! coercions: `str()` of any JSON value, `float()` / `int()` with their
//! error classes, `strip()`, and the code-point caps.
//!
//! Python raises an `ExtractorError` from inside each method's `try`, and
//! a few coercions sit outside it (`int(source)` of an infinity, `float()`
//! of an integer too large for a float), which escape as their own
//! exception. [`ExtractFailure::Uncaught`] carries those.
//!
//! The outcome-inference, lesson and digest calls (`infer_outcomes`,
//! `extract_lessons` / `extract_rules`, `summarize_session`) are the
//! `Compat` methods in `stage_calls.rs`, over the same request.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::members_hint::{HintSlot, members_hint};
use super::prompts;
use super::served::{self, Answered, Served};
use crate::config::DreamConfig;
use crate::pyjson;

/// `_EXTRACTOR_MODES` (`memory/dream.py:1996`).
pub const EXTRACTOR_MODES: [&str; 3] = ["auto", "primary", "fallback"];
/// `_probe_retry_delay` (`memory/dream.py:2127`).
pub const PROBE_RETRY_DELAY: f64 = 2.0;
/// `_ALIAS_MODEL_NAMES` (`memory/dream.py:2134`).
pub const ALIAS_MODEL_NAMES: [&str; 2] = ["extractor", "bench"];
/// `_SERVED_MODEL_TTL` (`memory/dream.py:2140`).
const SERVED_MODEL_TTL: f64 = 300.0;
/// `_AUTH_BODY_PEEK` (`memory/dream.py:1211`).
const AUTH_BODY_PEEK: usize = 4096;
/// How much of a failed call's answer is read to find OpenAI's refusal in its
/// error line; everything else looks at the first `AUTH_BODY_PEEK` of it.
const ERROR_BODY_PEEK: usize = 64 * 1024;
/// How long all of it past the first `AUTH_BODY_PEEK` may take: a slow or
/// broken rest is left, and what came before it stands.
const ERROR_REST_WAIT: Duration = Duration::from_secs(1);
/// The most of an extractor answer the daemon buffers. A chat completion of
/// a few thousand tokens is tens of KiB and a provider's `/models` listing a
/// few MiB; an endpoint that sends more is refused rather than held whole.
const MAX_ANSWER_BODY: usize = 32 * 1024 * 1024;
/// The only two speaker labels a claim may carry (`_SPEAKERS`).
const SPEAKERS: [&str; 2] = ["user", "assistant"];

// ---------------------------------------------------------------------------
// Python value coercions
// ---------------------------------------------------------------------------

/// An exception Python lets escape the method (not an `ExtractorError`).
#[derive(Debug, Clone, PartialEq)]
pub struct Uncaught {
    pub type_name: &'static str,
    pub message: String,
}

fn overflow(message: &str) -> Uncaught {
    Uncaught {
        type_name: "OverflowError",
        message: message.to_string(),
    }
}

/// A JSON number as Python's `json.loads` holds it.
enum PyNum {
    Int(String),
    Float(f64),
}

fn py_num(n: &serde_json::Number) -> PyNum {
    let raw = n.to_string();
    if raw == "NaN" {
        return PyNum::Float(f64::NAN);
    }
    if raw.contains(['.', 'e', 'E']) {
        PyNum::Float(raw.parse().unwrap_or(f64::NAN))
    } else {
        PyNum::Int(pyjson::number_text(n))
    }
}

/// `str(x)` for a float: `inf`, `-inf`, `nan`, else `repr`.
fn float_str(x: f64) -> String {
    if x.is_nan() {
        "nan".into()
    } else if x.is_infinite() {
        if x > 0.0 { "inf".into() } else { "-inf".into() }
    } else {
        pyjson::float_repr(x)
    }
}

// ---------------------------------------------------------------------------
// Lone surrogates in a reply
// ---------------------------------------------------------------------------

/// The lone surrogate a reply string's character stands in for
/// ([`crate::mcp::py_loads::loads_reply`]), or None for a real character.
pub fn lone_surrogate(c: char) -> Option<u32> {
    let n = c as u32;
    (n >= crate::mcp::py_loads::LONE_SURROGATE_BASE)
        .then(|| 0xD800 + (n - crate::mcp::py_loads::LONE_SURROGATE_BASE))
}

/// The `UnicodeEncodeError` psycopg raises when a parameter holds a lone
/// surrogate (its first one, in the first such field), or None when every
/// field encodes. Python reaches it on the database write (or the embedder
/// refuses the string first); the dream pass fails that write the same way.
pub fn unencodable(fields: &[&str]) -> Option<String> {
    encode_error(fields).map(|e| format!("UnicodeEncodeError: {e}"))
}

/// `str(exc)` of that `UnicodeEncodeError`, without the type prefix: what
/// a caller reporting `str(exc)` says. The position counts within the
/// field as psycopg received it.
pub fn encode_error(fields: &[&str]) -> Option<String> {
    for f in fields {
        for (pos, c) in f.chars().enumerate() {
            if let Some(s) = lone_surrogate(c) {
                return Some(format!(
                    "'utf-8' codec can't encode character '\\u{s:04x}' \
                     in position {pos}: surrogates not allowed"
                ));
            }
        }
    }
    None
}

/// `str(exc)` of the `TypeError` the embedder's tokenizer raises
/// (tokenizers 0.22 `encode_batch`, CPython 3.11) on a string holding a
/// lone surrogate.
pub const EMBED_REFUSED: &str =
    "TextEncodeInput must be Union[TextInputSequence, Tuple[InputSequence, InputSequence]]";

/// [`EMBED_REFUSED`] when a text the embedder would encode holds a reply's
/// lone surrogate, or None.
pub fn embed_refused(texts: &[&str]) -> Option<&'static str> {
    texts
        .iter()
        .any(|t| t.chars().any(|c| lone_surrogate(c).is_some()))
        .then_some(EMBED_REFUSED)
}

/// `repr(s)`, where a lone-surrogate stand-in prints as Python prints the
/// surrogate (`'\ud83d'`), so the `str()` of a coerced list or dict value is
/// the ASCII text Python builds.
pub(super) fn str_repr(s: &str) -> String {
    pseudolife_shared::py_repr::repr_points(
        s.chars().map(|c| lone_surrogate(c).unwrap_or(u32::from(c))),
    )
}

fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => match py_num(n) {
            PyNum::Int(text) => text,
            PyNum::Float(x) => float_str(x),
        },
        Value::String(s) => str_repr(s),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(py_repr).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", str_repr(k), py_repr(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

/// Python `str(value)` for a value `json.loads` produced.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// Python truthiness of a JSON value.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => match py_num(n) {
            PyNum::Int(text) => text != "0",
            PyNum::Float(x) => x != 0.0,
        },
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// CPython's `_PyUnicode_TransformDecimalAndSpaceToASCII`, the first step
/// of `float(str)` and `int(str)`: a character below U+007F stays, any
/// other Unicode whitespace becomes a space, any Unicode decimal digit
/// (`Nd`, Unicode 14) its ASCII digit, and anything else `?`, which no
/// numeric grammar accepts.
fn py_numeric_ascii(text: &str) -> String {
    text.chars()
        .map(|c| {
            if (c as u32) < 0x7f {
                c
            } else if crate::board::text::py_space(c) {
                ' '
            } else if let Some(d) = crate::graph_review::decimal_value(c)
                && !crate::mutants::active("mcp-dream-extractor-ascii-digits")
            {
                char::from_digit(d, 10).unwrap_or('?')
            } else {
                '?'
            }
        })
        .collect()
}

/// `Py_ISSPACE`: the ASCII whitespace `float()` and `int()` strip after
/// the transform (not U+001C-U+001F, which `str.strip()` would take).
fn py_isspace_ascii(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// `_Py_string_to_number_with_underscores`: an underscore only between
/// two ASCII digits, then removed; None where it is misplaced.
fn drop_underscores(s: &str) -> Option<String> {
    if !s.contains('_') {
        return Some(s.to_string());
    }
    let mut out = String::with_capacity(s.len());
    let mut prev = '\0';
    for c in s.chars() {
        if c == '_' {
            if !prev.is_ascii_digit() {
                return None;
            }
        } else {
            if prev == '_' && !c.is_ascii_digit() {
                return None;
            }
            out.push(c);
        }
        prev = c;
    }
    (prev != '_').then_some(out)
}

/// Python `float(text)` for a `str`: None where it raises ValueError.
/// Unicode digits and whitespace fold first (`float("١٧") == 17.0`), so
/// every caller (the literal gate, the judge confidences, the env and
/// meta floats) reads a number exactly as Python does.
pub fn py_float_str(text: &str) -> Option<f64> {
    let s = drop_underscores(&py_numeric_ascii(text))?;
    let t = s.trim_matches(py_isspace_ascii);
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    let special = ["inf", "infinity", "nan"]
        .iter()
        .any(|w| body.eq_ignore_ascii_case(w));
    // Past the sign, Python's grammar starts with a digit or a point;
    // Rust's parser then accepts exactly the rest of it.
    if !special && !body.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    if !special
        && !body
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
    {
        return None;
    }
    t.parse().ok()
}

/// CPython's `int()` digit limit (`sys.int_info.default_max_str_digits`).
const MAX_INT_DIGITS: usize = 4300;

/// Python `int(text)` for a `str` (base 10): None where it raises,
/// Unicode digits and whitespace folded as for `float`. Saturates at the
/// `i128` range, far past any batch index or token count.
pub fn py_int_str(text: &str) -> Option<i128> {
    let s = drop_underscores(&py_numeric_ascii(text))?;
    let t = s.trim_matches(py_isspace_ascii);
    let (neg, digits) = match t.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if digits.len() > MAX_INT_DIGITS {
        return None;
    }
    let value = digits.parse::<i128>().unwrap_or(i128::MAX);
    Some(if neg { -value } else { value })
}

/// Python `float(v)`: `Ok(None)` where it raises TypeError/ValueError.
pub(super) fn py_float(v: &Value) -> Result<Option<f64>, Uncaught> {
    match v {
        Value::Bool(b) => Ok(Some(if *b { 1.0 } else { 0.0 })),
        Value::Number(n) => match py_num(n) {
            PyNum::Float(x) => Ok(Some(x)),
            PyNum::Int(text) => {
                let x: f64 = text.parse().unwrap_or(f64::INFINITY);
                if x.is_infinite() {
                    Err(overflow("int too large to convert to float"))
                } else {
                    Ok(Some(x))
                }
            }
        },
        Value::String(s) => Ok(py_float_str(s)),
        _ => Ok(None),
    }
}

/// Python `int(v)`: `Ok(None)` where it raises TypeError/ValueError.
pub(super) fn py_int(v: &Value) -> Result<Option<i128>, Uncaught> {
    match v {
        Value::Bool(b) => Ok(Some(i128::from(*b))),
        Value::Number(n) => match py_num(n) {
            PyNum::Int(text) => Ok(Some(text.parse::<i128>().unwrap_or(
                if text.starts_with('-') {
                    i128::MIN
                } else {
                    i128::MAX
                },
            ))),
            PyNum::Float(x) if x.is_nan() => Ok(None),
            PyNum::Float(x) if x.is_infinite() => {
                Err(overflow("cannot convert float infinity to integer"))
            }
            PyNum::Float(x) => Ok(Some(x.trunc() as i128)),
        },
        Value::String(s) => Ok(py_int_str(s)),
        _ => Ok(None),
    }
}

/// `max(0.0, min(1.0, x))` with Python's argument order (NaN lands on 1.0).
fn clamp01(x: f64) -> f64 {
    let low = if x < 1.0 { x } else { 1.0 };
    if low > 0.0 { low } else { 0.0 }
}

/// `max(0.0, min(1.0, float(v.get(key, default))))`, the default on a
/// TypeError/ValueError.
pub(super) fn confidence(obj: &Map<String, Value>, default: f64) -> Result<f64, Uncaught> {
    let x = match obj.get("confidence") {
        None => Some(default),
        Some(v) => py_float(v)?,
    };
    Ok(x.map(clamp01).unwrap_or(default))
}

/// `int(c.get("source")) - 1`, a bool refused, kept only inside `0..n`.
fn source_index(obj: &Map<String, Value>, n: usize) -> Result<Option<usize>, Uncaught> {
    let raw = obj.get("source").unwrap_or(&Value::Null);
    let idx = match py_int(raw)? {
        Some(i) if !raw.is_boolean() => i.saturating_sub(1),
        _ => -1,
    };
    Ok((0..n as i128).contains(&idx).then_some(idx as usize))
}

/// `str(obj.get(key, "")).strip()`.
pub(super) fn field(obj: &Map<String, Value>, key: &str) -> String {
    match obj.get(key) {
        None => String::new(),
        Some(v) => crate::storage::py_strip(&py_str(v)).to_string(),
    }
}

fn cap(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ---------------------------------------------------------------------------
// Parsed records
// ---------------------------------------------------------------------------

/// `Claim` (`memory/dream.py:23-69`), with its optional keys.
#[derive(Debug, Clone, PartialEq)]
pub struct Claim {
    pub entity: String,
    pub attribute: String,
    pub value: String,
    pub confidence: f64,
    pub origin: String,
    pub value_coerced: bool,
    pub op: Option<String>,
    pub stance: Option<String>,
    pub quote: Option<String>,
    pub speaker: Option<String>,
    pub source: Option<usize>,
}

impl Claim {
    /// The dict Python builds, in its key order.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("entity".into(), json!(self.entity));
        m.insert("attribute".into(), json!(self.attribute));
        m.insert("value".into(), json!(self.value));
        m.insert("confidence".into(), json!(self.confidence));
        m.insert("origin".into(), json!(self.origin));
        if self.value_coerced {
            m.insert("value_coerced".into(), json!(true));
        }
        for (key, v) in [
            ("op", &self.op),
            ("stance", &self.stance),
            ("quote", &self.quote),
            ("speaker", &self.speaker),
        ] {
            if let Some(v) = v {
                m.insert(key.into(), json!(v));
            }
        }
        if let Some(s) = self.source {
            m.insert("source".into(), json!(s));
        }
        Value::Object(m)
    }
}

/// A chronicle event (`events_from_parsed`, `memory/dream.py:669-716`).
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub description: String,
    pub actor: String,
    pub date: Option<String>,
    pub date_phrase: Option<String>,
    pub source: Option<usize>,
}

impl Event {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("kind".into(), json!("event"));
        m.insert("description".into(), json!(self.description));
        m.insert("actor".into(), json!(self.actor));
        m.insert("date".into(), json!(self.date));
        m.insert("date_phrase".into(), json!(self.date_phrase));
        if let Some(s) = self.source {
            m.insert("source".into(), json!(s));
        }
        Value::Object(m)
    }
}

/// One item `extract` returns: claims first, then the events riding the
/// same call (`claims + events`).
#[derive(Debug, Clone, PartialEq)]
pub enum Extracted {
    Claim(Claim),
    Event(Event),
}

impl Extracted {
    pub fn to_json(&self) -> Value {
        match self {
            Extracted::Claim(c) => c.to_json(),
            Extracted::Event(e) => e.to_json(),
        }
    }
}

/// `RelationClaim` (`memory/dream.py:93-97`).
#[derive(Debug, Clone, PartialEq)]
pub struct RelationClaim {
    pub src: String,
    pub relation: String,
    pub dst: String,
    pub confidence: f64,
}

impl RelationClaim {
    pub fn to_json(&self) -> Value {
        json!({"src": self.src, "relation": self.relation, "dst": self.dst,
               "confidence": self.confidence})
    }
}

/// `datetime.strptime(date, "%Y-%m-%d")` succeeds. `_strptime` matches
/// `(?P<Y>\d\d\d\d)-(?P<m>1[0-2]|0[1-9]|[1-9])-(?P<d>3[01]|[12]\d|0[1-9]|[1-9]| [1-9])`
/// with `re.match`, then refuses unconverted data: `\d` is any Unicode
/// decimal digit, so the year and the second digit of a `[12]\d` day may
/// be non-ASCII (`int()` folds them); every other position is ASCII.
fn strptime_ymd(s: &str) -> bool {
    use crate::graph_review::decimal_value;
    let c: Vec<char> = s.chars().collect();
    let at = |i: usize| c.get(i).copied().unwrap_or('\0');
    let in_ = |ch: char, lo: char, hi: char| (lo..=hi).contains(&ch);
    let Some(y) = c.get(..4).and_then(|ys| {
        ys.iter()
            .try_fold(0u32, |acc, &ch| Some(acc * 10 + decimal_value(ch)?))
    }) else {
        return false;
    };
    if at(4) != '-' {
        return false;
    }
    // The month alternatives in order; the pattern's `-` after the month
    // makes the engine backtrack to the next alternative.
    let (m, i) = if at(5) == '1' && in_(at(6), '0', '2') && at(7) == '-' {
        (10 + at(6).to_digit(10).unwrap_or(0), 8)
    } else if at(5) == '0' && in_(at(6), '1', '9') && at(7) == '-' {
        (at(6).to_digit(10).unwrap_or(0), 8)
    } else if in_(at(5), '1', '9') && at(6) == '-' {
        (at(5).to_digit(10).unwrap_or(0), 7)
    } else {
        return false;
    };
    // The day: the first alternative that matches wins (nothing follows
    // it in the pattern), then the whole string must be consumed.
    let (d, len) = if at(i) == '3' && in_(at(i + 1), '0', '1') {
        (30 + at(i + 1).to_digit(10).unwrap_or(0), 2)
    } else if in_(at(i), '1', '2')
        && let Some(v) = decimal_value(at(i + 1))
    {
        (at(i).to_digit(10).unwrap_or(0) * 10 + v, 2)
    } else if at(i) == '0' && in_(at(i + 1), '1', '9') {
        (at(i + 1).to_digit(10).unwrap_or(0), 2)
    } else if in_(at(i), '1', '9') {
        (at(i).to_digit(10).unwrap_or(0), 1)
    } else if at(i) == ' ' && in_(at(i + 1), '1', '9') {
        (at(i + 1).to_digit(10).unwrap_or(0), 2)
    } else {
        return false;
    };
    if i + len != c.len() || y == 0 {
        return false;
    }
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    d <= days
}

/// `events_from_parsed` (`memory/dream.py:669-716`).
pub fn events_from_parsed(parsed: &Value, n_texts: usize) -> Result<Vec<Event>, Uncaught> {
    let raw = match parsed {
        Value::Object(m) => m.get("events").cloned().unwrap_or(Value::Array(vec![])),
        _ => Value::Array(vec![]),
    };
    let mut out = Vec::new();
    let Value::Array(items) = raw else {
        return Ok(out);
    };
    for ev in &items {
        let Value::Object(ev) = ev else { continue };
        let description = field(ev, "description");
        if description.is_empty() {
            continue;
        }
        let date = match ev.get("date") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let d = crate::storage::py_strip(&py_str(v)).to_string();
                strptime_ymd(&d).then_some(d)
            }
        };
        let date_phrase = match ev.get("date_phrase") {
            None | Some(Value::Null) => None,
            Some(v) => {
                Some(crate::storage::py_strip(&py_str(v)).to_string()).filter(|s| !s.is_empty())
            }
        };
        let actor = match ev.get("actor") {
            Some(v) if truthy(v) => crate::storage::py_strip(&py_str(v)).to_string(),
            _ => "user".to_string(),
        };
        let actor = if actor.is_empty() {
            "user".into()
        } else {
            actor
        };
        out.push(Event {
            description,
            actor,
            date,
            date_phrase,
            source: source_index(ev, n_texts)?,
        });
    }
    Ok(out)
}

/// The claim loop of `OpenAICompatExtractor.extract` (`memory/dream.py:1347-1396`).
pub fn parse_claims(raw: &Value, n_texts: usize) -> Result<Vec<Claim>, Uncaught> {
    let mut out = Vec::new();
    let Value::Array(items) = raw else {
        return Ok(out);
    };
    for c in items {
        let Value::Object(c) = c else { continue };
        let raw_value = match c.get("value") {
            None | Some(Value::Null) => continue,
            Some(v) => v,
        };
        let entity = field(c, "entity");
        let attribute = field(c, "attribute");
        let value = crate::storage::py_strip(&py_str(raw_value)).to_string();
        if entity.is_empty() || attribute.is_empty() || value.is_empty() {
            continue;
        }
        let confidence = confidence(c, 0.7)?;
        let op = match c.get("op") {
            Some(Value::String(op)) if op == "add" || op == "remove" => Some(op.clone()),
            _ => None,
        };
        let capped = |key: &str, n: usize| match c.get(key) {
            Some(Value::String(s)) if !crate::storage::py_strip(s).is_empty() => {
                Some(cap(crate::storage::py_strip(s), n))
            }
            _ => None,
        };
        let speaker = match c.get("speaker") {
            Some(Value::String(s)) => {
                let who = crate::storage::py_strip(s).to_lowercase();
                SPEAKERS.contains(&who.as_str()).then_some(who)
            }
            _ => None,
        };
        let stance = capped("stance", 48);
        let quote = capped("quote", 200);
        out.push(Claim {
            entity,
            attribute,
            value,
            confidence,
            origin: "agent".into(),
            value_coerced: !raw_value.is_string(),
            op,
            stance,
            quote,
            speaker,
            source: source_index(c, n_texts)?,
        });
    }
    Ok(out)
}

/// The relation loop of `extract_relations` (`memory/dream.py:1644-1659`).
pub fn parse_relations(raw: &Value) -> Result<Vec<RelationClaim>, Uncaught> {
    let mut out = Vec::new();
    let Value::Array(items) = raw else {
        return Ok(out);
    };
    for r in items {
        let Value::Object(r) = r else { continue };
        let (src, relation, dst) = (field(r, "src"), field(r, "relation"), field(r, "dst"));
        if src.is_empty() || relation.is_empty() || dst.is_empty() {
            continue;
        }
        let confidence = confidence(r, 0.6)?;
        out.push(RelationClaim {
            src,
            relation,
            dst,
            confidence,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Prompts
// ---------------------------------------------------------------------------

/// `_vocab_hint` (`memory/dream.py:619-631`).
pub fn vocab_hint(vocab: &[String]) -> String {
    if vocab.is_empty() {
        return String::new();
    }
    let keys: Vec<&str> = vocab.iter().take(60).map(String::as_str).collect();
    format!("{}{}", prompts::VOCAB_HINT_HEAD, keys.join(", "))
}

/// `_facts_hint` (`memory/dream.py:890-894`).
pub fn facts_hint(known: Option<&[(String, String, String)]>) -> String {
    match known {
        Some(facts) if !facts.is_empty() => {
            let lines: Vec<String> = facts
                .iter()
                .map(|(e, a, v)| format!("- {e} \u{2014} {a}: {v}"))
                .collect();
            format!("{}{}", prompts::FACTS_HINT_HEAD, lines.join("\n"))
        }
        _ => String::new(),
    }
}

/// `_relations_prompt` (`memory/dream.py:1067-1069`).
pub fn relations_prompt(relations: &[(String, String)]) -> String {
    let body: Vec<String> = relations
        .iter()
        .map(|(n, d)| format!("- {n}: {d}"))
        .collect();
    format!(
        "{}{}{}",
        prompts::RELATIONS_PROMPT_HEAD,
        body.join("\n"),
        prompts::RELATIONS_PROMPT_TAIL
    )
}

/// The numbered user message: `"\n\n".join(f"[{i + 1}] {t}" ...)`.
fn numbered(texts: &[&str]) -> String {
    texts
        .iter()
        .enumerate()
        .map(|(i, t)| format!("[{}] {t}", i + 1))
        .collect::<Vec<_>>()
        .join("\n\n")
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// What an `ExtractorError` was raised from: the parts of its exception
/// chain `classify_extractor_error` reads.
#[derive(Debug, Clone, PartialEq)]
pub enum Cause {
    /// `urllib.error.HTTPError` (a non-2xx answer or a refused redirect).
    Http(u16),
    /// `socket.timeout` / `TimeoutError`.
    Timeout,
    /// `ConnectionRefusedError`.
    Refused,
    /// Any other `URLError` / `OSError`, by the inner exception's type name.
    Unreachable(String),
    /// Anything else, by the innermost exception's type name.
    Other(String),
}

/// `ExtractorError` (`memory/dream.py:1189-1199`).
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractorError {
    /// `str(exc)`: `"<label> failed: <cause>"`, which the auth words are
    /// read from as Python reads them. Credentials a Python message would
    /// carry (an extractor URL's userinfo) are redacted out of it.
    pub message: String,
    pub auth_failure: bool,
    /// Whether the auth words appeared in a part of Python's message that
    /// `message` redacts.
    pub redacted_auth_words: bool,
    pub cause: Cause,
    /// The refused answer's own error line, scrubbed with the daemon's keys
    /// redacted (`stall_text::safe_detail_with`).
    pub detail: Option<String>,
    /// The model the call asked for, when the refused answer named it as
    /// one the endpoint does not serve.
    pub model_unserved: Option<String>,
    /// The answer quotes OpenAI refusing the Codex CLI the model.
    pub codex_refused: bool,
    /// The provider explicitly refused the length of the input.
    pub input_too_long: bool,
    /// Which part of an answer that arrived could not be read.
    pub read: Option<ReadPart>,
    /// A transport failure (a timeout or an unreachable endpoint) that
    /// struck after the connection was made: the endpoint was there, so a
    /// healthy `/health` answer does not disprove it.
    pub connected: bool,
}

/// Where reading an answer that arrived failed: its chat-completion
/// envelope (the endpoint is not OpenAI-compatible), or the model's content
/// (not the JSON the stage asked for).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadPart {
    Envelope,
    Content,
}

impl std::fmt::Display for ExtractorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn auth_words() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:oauth|session expired|not logged in|log ?in|unauthori[sz]ed|401)\b",
        )
        .expect("auth words")
    })
}

impl ExtractorError {
    fn auth(&self) -> bool {
        self.auth_failure || self.redacted_auth_words || auth_words().is_match(&self.message)
    }

    /// The dream-stall record's `cause` (`stall_text::cause`).
    pub fn stall_cause(&self) -> &'static str {
        use super::stall_text::cause;
        if self.auth() {
            return cause::AUTH_REFUSED;
        }
        match &self.cause {
            Cause::Http(_) if self.model_unserved.is_some() => cause::MODEL_NOT_SERVED,
            Cause::Http(_) if self.codex_refused => cause::CODEX_REFUSED_MODEL,
            Cause::Http(_) => cause::HTTP_ERROR,
            Cause::Other(name) if READ_FAILURES.contains(&name.as_str()) => match self.read {
                Some(ReadPart::Envelope) => cause::BAD_REPLY,
                Some(ReadPart::Content) => cause::BAD_OUTPUT,
                // A read failure the daemon cannot place.
                None => cause::UNKNOWN,
            },
            other => transport_stall_cause(other),
        }
    }

    /// `classify_extractor_error` (`memory/dream.py:2278-2308`):
    /// `(reason, error)` for the dream-stall record.
    pub fn classify(&self) -> (&'static str, String) {
        let auth = self.auth();
        let failed = if auth {
            "login_expired"
        } else {
            "extractor_error"
        };
        match &self.cause {
            Cause::Http(code) => (failed, format!("HTTP {code}")),
            Cause::Timeout => ("extractor_unreachable", "timed out".into()),
            Cause::Refused => ("extractor_unreachable", "connection refused".into()),
            Cause::Unreachable(name) => ("extractor_unreachable", format!("unreachable ({name})")),
            Cause::Other(name) => (failed, name.clone()),
        }
    }
}

/// The stall cause of a failure that is not an HTTP answer.
fn transport_stall_cause(c: &Cause) -> &'static str {
    use super::stall_text::cause;
    match c {
        Cause::Http(_) => cause::HTTP_ERROR,
        Cause::Timeout => cause::TIMEOUT,
        Cause::Refused => cause::CONNECTION_REFUSED,
        Cause::Unreachable(name) if name == "gaierror" => cause::UNRESOLVED,
        Cause::Unreachable(_) => cause::UNREACHABLE,
        Cause::Other(_) => cause::UNKNOWN,
    }
}

/// The exception types reading an answer raises: it arrived, and it was
/// not a reply.
const READ_FAILURES: [&str; 12] = [
    NO_CLAIMS_LIST,
    "JSONDecodeError",
    "StopIteration",
    "RecursionError",
    "UnicodeDecodeError",
    "KeyError",
    "TypeError",
    "IndexError",
    "BadStatusLine",
    "IncompleteRead",
    "OverflowError",
    "ExtractorError",
];

/// What the stall record says of a failure beyond its reason: the cause,
/// the upstream error's scrubbed first line, and the model an endpoint said
/// it does not serve.
pub fn failure_cause(e: &ExtractFailure) -> (&'static str, Option<String>, Option<String>) {
    use super::stall_text::cause;
    match e {
        ExtractFailure::Extractor(x) => {
            (x.stall_cause(), x.detail.clone(), x.model_unserved.clone())
        }
        ExtractFailure::Uncaught(u) if auth_words().is_match(&u.message) => {
            (cause::AUTH_REFUSED, None, None)
        }
        // Raised outside the extractor's reads: the daemon cannot say which
        // part of the answer it came from.
        ExtractFailure::Uncaught(_) => (cause::UNKNOWN, None, None),
    }
}

/// Whether a failure struck after the connection was made
/// ([`ExtractorError::connected`]).
pub fn failure_connected(e: &ExtractFailure) -> bool {
    matches!(e, ExtractFailure::Extractor(x) if x.connected)
}

/// `classify_extractor_error` for any failure a method returns: an
/// `ExtractorError` by its chain, an escaped exception by its type name.
pub fn classify_failure(e: &ExtractFailure) -> (&'static str, String) {
    match e {
        ExtractFailure::Extractor(x) => x.classify(),
        ExtractFailure::Uncaught(u) => {
            let auth = auth_words().is_match(&u.message);
            (
                if auth {
                    "login_expired"
                } else {
                    "extractor_error"
                },
                u.type_name.to_string(),
            )
        }
    }
}

/// A method's failure: Python's `ExtractorError`, or an exception raised
/// outside the method's `try`.
#[derive(Debug, Clone, PartialEq)]
pub enum ExtractFailure {
    Extractor(ExtractorError),
    Uncaught(Uncaught),
}

/// Only an error about this input can set a lone memory aside. An
/// ambiguous refusal needs a successful extraction on a different note. An
/// unreadable answer is one or the other: `RunState::blame` decides.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Fault {
    Input,
    Unreadable,
    Ambiguous,
    Service,
}

impl ExtractFailure {
    pub(super) fn fault(&self) -> Fault {
        use super::stall_text::cause;
        let Self::Extractor(error) = self else {
            return Fault::Service;
        };
        match error.stall_cause() {
            cause::BAD_OUTPUT => Fault::Unreadable,
            cause::HTTP_ERROR if error.input_too_long => Fault::Input,
            cause::HTTP_ERROR if matches!(error.cause, Cause::Http(400 | 500)) => Fault::Ambiguous,
            _ => Fault::Service,
        }
    }
}

/// Read only positive evidence from the error itself, before the detail
/// is shortened for display. A generic 400 can mean a bad configuration.
fn input_too_long(body: &[u8]) -> bool {
    let Some(reply) = crate::mcp::py_loads::loads(&String::from_utf8_lossy(body)) else {
        return false;
    };
    let error = &reply["error"];
    if matches!(
        error["code"].as_str(),
        Some("context_length_exceeded" | "input_too_long")
    ) {
        return true;
    }
    let message = error["message"]
        .as_str()
        .or_else(|| error.as_str())
        .or_else(|| reply["detail"].as_str())
        .or_else(|| reply["message"].as_str());
    message.is_some_and(|s| {
        let lower = s.to_ascii_lowercase();
        // llama.cpp can report the two token counts without a code.
        if lower.starts_with("request (")
            && lower.contains(") exceeds the available context size (")
        {
            return true;
        }
        [
            "input too long",
            "input is too long",
            "prompt too long",
            "prompt is too long",
        ]
        .iter()
        .any(|start| lower.starts_with(start))
    })
}

impl From<ExtractorError> for ExtractFailure {
    fn from(e: ExtractorError) -> Self {
        ExtractFailure::Extractor(e)
    }
}

impl From<Uncaught> for ExtractFailure {
    fn from(e: Uncaught) -> Self {
        ExtractFailure::Uncaught(e)
    }
}

/// A failure inside the request's `try`, before it is labelled.
pub(super) struct Raised {
    pub(super) text: String,
    auth: bool,
    /// Auth words in text Python's message has and `text` redacts.
    redacted_auth_words: bool,
    pub(super) cause: Cause,
    detail: Option<String>,
    model_unserved: Option<String>,
    codex_refused: bool,
    input_too_long: bool,
    read: Option<ReadPart>,
    connected: bool,
}

impl Raised {
    fn new(cause: Cause, text: impl Into<String>) -> Self {
        Raised {
            text: text.into(),
            auth: false,
            redacted_auth_words: false,
            cause,
            detail: None,
            model_unserved: None,
            codex_refused: false,
            input_too_long: false,
            read: None,
            connected: false,
        }
    }

    /// The same failure, placed: a read failure of `part` of the answer.
    pub(super) fn reading(mut self, part: ReadPart) -> Self {
        if matches!(self.cause, Cause::Other(_)) {
            self.read = Some(part);
        }
        self
    }

    pub(super) fn other(type_name: &str, text: impl Into<String>) -> Self {
        Raised::new(Cause::Other(type_name.into()), text)
    }

    pub(super) fn label(self, label: &str, keep_auth: bool) -> ExtractorError {
        ExtractorError {
            message: format!("{label} failed: {}", self.text),
            // Only `extract` copies the HTTP auth hint onto its error.
            auth_failure: keep_auth && self.auth,
            redacted_auth_words: self.redacted_auth_words,
            cause: self.cause,
            detail: self.detail,
            model_unserved: self.model_unserved,
            codex_refused: self.codex_refused,
            input_too_long: self.input_too_long,
            read: self.read,
            connected: self.connected,
        }
    }
}

/// `json.loads(text)` of a reply (lone surrogates kept, as
/// [`crate::mcp::py_loads::loads_reply`] documents), with the exception
/// class Python's chain ends in.
pub(super) fn loads(text: &str) -> Result<Value, Raised> {
    let parsed = if crate::mutants::active("mcp-dream-extractor-strict-surrogates") {
        crate::mcp::py_loads::loads(text)
    } else {
        crate::mcp::py_loads::loads_reply(text)
    };
    if let Some(v) = parsed {
        return Ok(v);
    }
    // `str(exc)`: Python's own message, which the lesson stage reports.
    let message = super::py_json_error::message(text).unwrap_or_else(|| "invalid JSON".into());
    Err(match json_error_kind(text) {
        JsonFail::ExpectingValue => Raised::other("StopIteration", message),
        JsonFail::Decode => Raised::other("JSONDecodeError", message),
        JsonFail::Recursion => Raised::other("RecursionError", message),
    })
}

/// How CPython's C scanner fails a reply.
#[derive(Debug, PartialEq)]
enum JsonFail {
    /// "Expecting value": a value position, top-level or nested, that
    /// starts no value. Its `StopIteration` reaches `raw_decode`, which
    /// leaves it as the `JSONDecodeError`'s context.
    ExpectingValue,
    /// Any other `JSONDecodeError` (a delimiter, a property name, a
    /// string, extra data or a BOM).
    Decode,
    /// Nesting past the scanner's recursion limit: a bare `RecursionError`
    /// (`raw_decode` catches only `StopIteration`).
    Recursion,
}

/// The [`JsonFail`] of a reply the parse refused, the first failure left
/// to right deciding. Only called once the parse has failed.
fn json_error_kind(text: &str) -> JsonFail {
    #[derive(PartialEq)]
    enum Fail {
        Value,
        Other,
        Depth,
    }
    /// `py_loads`' nesting cap (`mcp/py_loads.rs` `MAX_DEPTH`).
    const MAX_NESTING: usize = 900;
    fn ws(s: &[char], mut i: usize) -> usize {
        while i < s.len() && matches!(s[i], ' ' | '\t' | '\n' | '\r') {
            i += 1;
        }
        i
    }
    fn lit(s: &[char], i: usize, word: &str) -> bool {
        let w: Vec<char> = word.chars().collect();
        s.len() >= i + w.len() && s[i..i + w.len()] == w[..]
    }
    fn string(s: &[char], mut i: usize) -> Result<usize, Fail> {
        i += 1;
        while i < s.len() {
            match s[i] {
                '"' => return Ok(i + 1),
                '\\' => {
                    let Some(&e) = s.get(i + 1) else {
                        return Err(Fail::Other);
                    };
                    if e == 'u' {
                        if s.len() < i + 6 || !s[i + 2..i + 6].iter().all(char::is_ascii_hexdigit) {
                            return Err(Fail::Other);
                        }
                        i += 6;
                    } else if matches!(e, '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't') {
                        i += 2;
                    } else {
                        return Err(Fail::Other);
                    }
                }
                c if (c as u32) < 0x20 => return Err(Fail::Other),
                _ => i += 1,
            }
        }
        Err(Fail::Other)
    }
    fn number(s: &[char], i: usize) -> Option<usize> {
        let digit = |k: usize| s.get(k).is_some_and(char::is_ascii_digit);
        let mut k = i;
        if s.get(k) == Some(&'-') {
            k += 1;
        }
        if s.get(k) == Some(&'0') {
            k += 1;
        } else if digit(k) {
            while digit(k) {
                k += 1;
            }
        } else {
            return None;
        }
        if s.get(k) == Some(&'.') && digit(k + 1) {
            k += 1;
            while digit(k) {
                k += 1;
            }
        }
        if matches!(s.get(k), Some('e' | 'E')) {
            let mut e = k + 1;
            if matches!(s.get(e), Some('+' | '-')) {
                e += 1;
            }
            if digit(e) {
                while digit(e) {
                    e += 1;
                }
                k = e;
            }
        }
        Some(k)
    }
    // Nesting past the depth `py_loads` caps (its `MAX_DEPTH`) stops here,
    // as CPython's scanner stops with a RecursionError, and never recurses
    // unbounded on untrusted model output.
    fn value(s: &[char], i: usize, depth: usize) -> Result<usize, Fail> {
        if depth > MAX_NESTING {
            return Err(Fail::Depth);
        }
        let Some(&c) = s.get(i) else {
            return Err(Fail::Value);
        };
        match c {
            '"' => string(s, i),
            '{' => {
                let mut i = ws(s, i + 1);
                if s.get(i) == Some(&'}') {
                    return Ok(i + 1);
                }
                loop {
                    if s.get(i) != Some(&'"') {
                        return Err(Fail::Other);
                    }
                    i = ws(s, string(s, i)?);
                    if s.get(i) != Some(&':') {
                        return Err(Fail::Other);
                    }
                    i = ws(s, value(s, ws(s, i + 1), depth + 1)?);
                    match s.get(i) {
                        Some('}') => return Ok(i + 1),
                        Some(',') => i = ws(s, i + 1),
                        _ => return Err(Fail::Other),
                    }
                }
            }
            '[' => {
                let mut i = ws(s, i + 1);
                if s.get(i) == Some(&']') {
                    return Ok(i + 1);
                }
                loop {
                    i = ws(s, value(s, i, depth + 1)?);
                    match s.get(i) {
                        Some(']') => return Ok(i + 1),
                        Some(',') => i = ws(s, i + 1),
                        _ => return Err(Fail::Other),
                    }
                }
            }
            _ => {
                for word in ["null", "true", "false", "NaN", "Infinity", "-Infinity"] {
                    if lit(s, i, word) {
                        return Ok(i + word.chars().count());
                    }
                }
                number(s, i).ok_or(Fail::Value)
            }
        }
    }
    let s: Vec<char> = text.chars().collect();
    if s.first() == Some(&'\u{feff}') {
        return JsonFail::Decode;
    }
    match value(&s, ws(&s, 0), 0) {
        Err(Fail::Value) => JsonFail::ExpectingValue,
        Err(Fail::Depth) => JsonFail::Recursion,
        Err(Fail::Other) | Ok(_) => JsonFail::Decode,
    }
}

// ---------------------------------------------------------------------------
// Transport: urllib's failures, by type
// ---------------------------------------------------------------------------

/// A name resolution failure, typed so the error chain can name it: urllib
/// raises `URLError(socket.gaierror)`.
#[derive(Debug)]
struct DnsFailure(std::io::Error);

impl std::fmt::Display for DnsFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for DnsFailure {}

/// getaddrinfo, as `socket.create_connection` resolves, with its failure
/// typed ([`DnsFailure`]).
struct GaiResolver;

impl reqwest::dns::Resolve for GaiResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            match tokio::net::lookup_host((host.as_str(), 0)).await {
                Ok(addrs) => {
                    let addrs: Vec<std::net::SocketAddr> = addrs.collect();
                    Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
                }
                Err(e) => Err(Box::new(DnsFailure(e)) as Box<dyn std::error::Error + Send + Sync>),
            }
        })
    }
}

/// The client every extractor call uses: `no_redirect.urlopen` for the
/// credentialed chat calls (`follow` false), plain `urlopen` for probes.
fn http_client(timeout: Duration, follow: bool) -> Result<reqwest::Client, Raised> {
    let policy = if follow {
        reqwest::redirect::Policy::limited(10)
    } else {
        reqwest::redirect::Policy::none()
    };
    reqwest::Client::builder()
        .redirect(policy)
        .timeout(timeout)
        .dns_resolver(GaiResolver)
        .build()
        .map_err(|_| Raised::other("OSError", "could not build the HTTP client"))
}

/// `str(OSError)`'s class for an I/O error, as CPython maps errno (and
/// Windows' WSA codes) onto `OSError` subclasses; the two classes
/// `classify_extractor_error` names on their own become their causes.
fn io_failure(io: &std::io::Error, wrapped: bool) -> Raised {
    use std::io::ErrorKind as K;
    let shown = |t: String| {
        if wrapped {
            format!("<urlopen error {t}>")
        } else {
            t
        }
    };
    let name = match io.kind() {
        K::ConnectionRefused => return Raised::new(Cause::Refused, shown(io.to_string())),
        K::TimedOut => return Raised::new(Cause::Timeout, shown("timed out".into())),
        K::ConnectionReset => "ConnectionResetError",
        K::ConnectionAborted => "ConnectionAbortedError",
        K::BrokenPipe => "BrokenPipeError",
        K::PermissionDenied => "PermissionError",
        K::Interrupted => "InterruptedError",
        K::WouldBlock => "BlockingIOError",
        K::NotFound => "FileNotFoundError",
        _ => "OSError",
    };
    Raised::new(Cause::Unreachable(name.into()), shown(io.to_string()))
}

/// Where a reqwest failure struck: sending the request and reading the
/// head (`h.request`, wrapped in `URLError`, then `getresponse`), or
/// reading the body (`resp.read()`).
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Send,
    Body,
}

/// The exception urllib raises for a reqwest failure, found by type along
/// the error's source chain. The text never comes from reqwest's own
/// `Display`, which names the URL (and so any userinfo in it). A timeout or
/// unreachable failure is `connected` unless reqwest says it struck while
/// connecting: the whole-request timeout is not a connect error even when
/// it fires before a connection, so a timeout counts as unconnected only
/// when the daemon knows it was.
fn transport_failure(e: &reqwest::Error, phase: Phase) -> Raised {
    let mut raised = transport_failure_of(e, phase);
    raised.connected = match &raised.cause {
        Cause::Timeout => !e.is_connect(),
        Cause::Unreachable(name) => name != "gaierror" && !e.is_connect(),
        _ => false,
    };
    raised
}

fn transport_failure_of(e: &reqwest::Error, phase: Phase) -> Raised {
    if e.is_timeout() {
        return Raised::new(Cause::Timeout, "timed out");
    }
    let mut incomplete = false;
    let mut parse = false;
    let mut source: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(e);
    while let Some(s) = source {
        if let Some(d) = s.downcast_ref::<DnsFailure>() {
            return Raised::new(
                Cause::Unreachable("gaierror".into()),
                format!("<urlopen error {d}>"),
            );
        }
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            // An end of stream is no OSError in Python: the body's is
            // IncompleteRead, the head's RemoteDisconnected (below).
            if io.kind() == std::io::ErrorKind::UnexpectedEof {
                incomplete = true;
                break;
            }
            // Connecting is inside `h.request`, which wraps in URLError.
            return io_failure(io, e.is_connect());
        }
        if let Some(h) = s.downcast_ref::<hyper::Error>() {
            incomplete |= h.is_incomplete_message();
            parse |= h.is_parse();
        }
        source = s.source();
    }
    if incomplete {
        return match phase {
            // The connection closed before a status line arrived.
            Phase::Send => Raised::new(
                Cause::Unreachable("RemoteDisconnected".into()),
                "Remote end closed connection without response",
            ),
            Phase::Body => Raised::other("IncompleteRead", "IncompleteRead"),
        };
    }
    if parse {
        return Raised::other("BadStatusLine", "BadStatusLine");
    }
    if e.is_builder() {
        return Raised::other("ValueError", "invalid URL");
    }
    if phase == Phase::Body {
        return Raised::other("IncompleteRead", "IncompleteRead");
    }
    Raised::new(
        Cause::Unreachable("OSError".into()),
        "<urlopen error connection failed>",
    )
}

/// What urllib makes of a URL whose authority carries userinfo
/// (`user:pass@host`): `http.client` takes the whole netloc as
/// `host[:port]`, so it never connects. A colon in the userinfo with no
/// numeric port after the last colon is `InvalidURL("nonnumeric port:
/// ...")` raised from `int()`'s ValueError (the chain ends in ValueError);
/// otherwise the host `user:pass@host` fails getaddrinfo (`gaierror`).
/// None for a URL without userinfo. The returned text redacts the
/// userinfo, which Python's message would carry.
fn userinfo_refusal(url: &str) -> Option<Raised> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let netloc = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let at = netloc.rfind('@')?;
    let colon = netloc.rfind(':');
    let bracket = netloc.rfind(']');
    if let Some(i) = colon
        && bracket.is_none_or(|j| i > j)
    {
        let port = &netloc[i + 1..];
        if !port.is_empty() && py_int_str(port).is_none() {
            let words = auth_words().is_match(port);
            let shown = if i < at {
                format!("<redacted>{}", &netloc[at..])
            } else {
                port.to_string()
            };
            let mut r = Raised::other("ValueError", format!("nonnumeric port: '{shown}'"));
            r.redacted_auth_words = words && !auth_words().is_match(&shown);
            return Some(r);
        }
    }
    Some(Raised::new(
        Cause::Unreachable("gaierror".into()),
        "<urlopen error getaddrinfo failed>",
    ))
}

/// A URL with any userinfo replaced, for a log line.
fn redact_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://<redacted>{}", &rest[at..]),
        None => url.to_string(),
    }
}

/// The reason phrase urllib's `HTTPError` carries: the server's own
/// (`str(line, "iso-8859-1")`, stripped), which hyper keeps as a
/// `ReasonPhrase` whenever it is not the canonical one.
fn reason_phrase(resp: &reqwest::Response) -> String {
    let custom = resp
        .extensions()
        .get::<hyper::ext::ReasonPhrase>()
        .filter(|_| !crate::mutants::active("mcp-dream-extractor-canonical-reason"));
    match custom {
        Some(r) => {
            let latin: String = r.as_bytes().iter().map(|&b| char::from(b)).collect();
            crate::storage::py_strip(&latin).to_string()
        }
        None => resp.status().canonical_reason().unwrap_or("").to_string(),
    }
}

/// `str(HTTPError)` for a refused answer. A redirect `HTTPRedirectHandler`
/// handles (301, 302, 303, 307, 308 with a `Location` or `URI`) reaches
/// `NoRedirectHandler.redirect_request`, whose message names the target;
/// any other status keeps the plain reason. The auth words are read from
/// this text, so a target such as `.../oauth/...` reads as a failed login,
/// as it does in Python.
fn http_error_text(
    code: u16,
    reason: &str,
    full_url: &str,
    headers: &reqwest::header::HeaderMap,
) -> String {
    let plain = format!("HTTP Error {code}: {reason}");
    if !matches!(code, 301 | 302 | 303 | 307 | 308) {
        return plain;
    }
    let target = headers
        .get(reqwest::header::LOCATION)
        .or_else(|| headers.get("uri"))
        .map(|v| {
            v.as_bytes()
                .iter()
                .map(|&b| char::from(b))
                .collect::<String>()
        });
    let Some(target) = target else {
        return plain;
    };
    let scheme = target
        .split_once(':')
        .filter(|(s, _)| {
            !s.is_empty()
                && s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        })
        .map_or(String::new(), |(s, _)| s.to_ascii_lowercase());
    if !matches!(scheme.as_str(), "http" | "https" | "ftp" | "") {
        return format!(
            "HTTP Error {code}: {reason} - Redirection to url '{target}' is not allowed"
        );
    }
    let joined = reqwest::Url::parse(full_url)
        .and_then(|base| base.join(&target))
        .map_or(target.clone(), |u| u.to_string());
    format!(
        "HTTP Error {code}: {reason}; redirect to {joined} refused -- configure the final URL \
         directly"
    )
}

/// Up to `ERROR_BODY_PEEK` bytes of an error answer's body. The first
/// `AUTH_BODY_PEEK` are what `exc.read(_AUTH_BODY_PEEK)` reads, and a read
/// failure among them is no hint (`_http_auth_failure` returns False). What
/// follows is read for at most `ERROR_REST_WAIT`.
async fn peek_body(mut resp: reqwest::Response) -> Vec<u8> {
    let mut out = Vec::new();
    let mut until = None;
    while out.len() < ERROR_BODY_PEEK {
        let next = if out.len() < AUTH_BODY_PEEK {
            Ok(resp.chunk().await)
        } else {
            let start = tokio::time::Instant::now();
            let until = *until.get_or_insert(start + ERROR_REST_WAIT);
            tokio::time::timeout_at(until, resp.chunk()).await
        };
        match next {
            Ok(Ok(Some(chunk))) => out.extend_from_slice(&chunk),
            Ok(Err(_)) if until.is_none() => return Vec::new(),
            _ => break,
        }
    }
    out.truncate(ERROR_BODY_PEEK);
    out
}

/// A refused answer's own error line, scrubbed with the daemon's extractor
/// keys redacted (`stall_text::safe_detail_with`).
fn answer_detail(body: &[u8], keys: &[String]) -> Option<String> {
    super::stall_text::safe_detail_with(&answer_line(body)?, keys)
}

/// That line whole and as sent, so never for a record: the JSON body's
/// `detail`, `error` (a string, or an object's `message`) or `message`.
fn answer_line(body: &[u8]) -> Option<String> {
    let answer = crate::mcp::py_loads::loads(&String::from_utf8_lossy(body))?;
    let obj = answer.as_object()?;
    obj.get("detail")
        .and_then(Value::as_str)
        .or_else(|| match obj.get("error")? {
            Value::String(s) => Some(s.as_str()),
            Value::Object(e) => e.get("message").and_then(Value::as_str),
            _ => None,
        })
        .or_else(|| obj.get("message").and_then(Value::as_str))
        .map(str::to_string)
}

/// Whether the error line quotes OpenAI refusing the shim's Codex CLI the
/// model: both sentences it has for a CLI too old for the model, the second
/// also for a plan without it. Read before the line is cut for the record,
/// since Codex may print the sentence inside an error object.
fn codex_refused(body: &[u8]) -> bool {
    answer_line(body).is_some_and(|line| {
        line.contains("requires a newer version of Codex")
            || line.contains("model is not supported when using Codex")
    })
}

/// Whether a shim's `/health` failed on that: its `cli_error` answer, which
/// tests the shim's own model.
fn shim_model_refused(body: &[u8]) -> bool {
    let body = &body[..body.len().min(ERROR_BODY_PEEK)];
    let answer = crate::mcp::py_loads::loads(&String::from_utf8_lossy(body));
    let status = answer.as_ref().and_then(|a| a.get("status")?.as_str());
    status == Some("cli_error") && codex_refused(body)
}

/// The extractor keys the daemon may send, primary and fallback, from the
/// environment and the config file alike, so an answer quoted in a stall
/// record (`upstream_said`) never carries one.
pub(crate) fn extractor_keys_with(
    cfg: &DreamConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for key in [
        env("PSEUDOLIFE_DREAM_API_KEY"),
        cfg.extractor_api_key.clone(),
        env("PSEUDOLIFE_DREAM_FALLBACK_API_KEY"),
        cfg.fallback_api_key.clone(),
    ]
    .into_iter()
    .flatten()
    {
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// The requested model, when a 400 or 404 answer says that model is not
/// served: the body carries `model_not_found`, or names the model right
/// before "not found" / "does not exist" or right after "unknown model" /
/// "no such model". A refusal that only mentions the model (an unsupported
/// option "for model x", a proxy's "Model Group=x") is not one.
fn model_unserved(code: u16, body: &str, model: &str) -> Option<String> {
    if !matches!(code, 400 | 404) || model.is_empty() {
        return None;
    }
    let lower = body.to_lowercase();
    let m = model.to_lowercase();
    // The body is JSON text, so a quoted name inside a string is `\"x\"`.
    let quote = |c: char| matches!(c, '"' | '\'' | '`' | ':' | '\\') || c.is_whitespace();
    let says = lower.contains("model_not_found")
        || lower.match_indices(&m).any(|(at, _)| {
            let after = lower[at + m.len()..].trim_start_matches(quote);
            let after = after.strip_prefix("was ").unwrap_or(after);
            let after = after.strip_prefix("is ").unwrap_or(after);
            let before = lower[..at].trim_end_matches(quote);
            ["not found", "does not exist"]
                .iter()
                .any(|w| after.starts_with(w))
                || ["unknown model", "no such model"]
                    .iter()
                    .any(|w| before.ends_with(w))
        });
    says.then(|| model.to_string())
}

/// A whole answer body, refused once it passes `limit` bytes.
async fn capped_body(mut resp: reqwest::Response, limit: usize) -> Result<Vec<u8>, Raised> {
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| transport_failure(&e, Phase::Body))?
    {
        if out.len() + chunk.len() > limit {
            return Err(Raised::other(
                "ValueError",
                format!("the extractor's answer exceeds {limit} bytes"),
            ));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// The OpenAI-compatible extractor
// ---------------------------------------------------------------------------

/// `OpenAICompatExtractor` (`memory/dream.py:1231-1284`) as the daemon
/// builds it (no prompt overrides, no judge-thinking knob). Its `Debug`
/// redacts the API key and the base URL's userinfo.
#[derive(Clone, PartialEq)]
pub struct Compat {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub max_tokens: i64,
    pub timeout: f64,
    pub extra_body: Map<String, Value>,
    pub system_prompt: String,
    pub events_prompt: String,
    /// The daemon's other extractor keys, redacted from a quoted answer
    /// beside this endpoint's own (`knowing_keys`).
    known_keys: Vec<String>,
    replied: Replied,
}

/// A model id as providers write them: `org/name:tag` at most, and short.
fn model_id_shape(model: &str) -> bool {
    (1..=128).contains(&model.len())
        && model
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/@".contains(c))
}

/// The models named by the replies whose claims were taken, each once. No
/// part of what the extractor is, so two that differ only here are equal.
#[derive(Clone, Default)]
struct Replied(std::sync::Arc<Mutex<Vec<String>>>);

impl PartialEq for Replied {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for Compat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compat")
            .field("base_url", &redact_url(&self.base_url))
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("max_tokens", &self.max_tokens)
            .field("timeout", &self.timeout)
            .field("extra_body", &self.extra_body)
            .finish_non_exhaustive()
    }
}

impl Compat {
    pub fn new(
        base_url: &str,
        model: &str,
        api_key: Option<String>,
        max_tokens: i64,
        timeout: f64,
        extra_body: Option<Map<String, Value>>,
    ) -> Self {
        Compat {
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
            api_key: api_key.filter(|k| !k.is_empty()),
            max_tokens,
            timeout,
            extra_body: extra_body.unwrap_or_default(),
            system_prompt: prompts::SYSTEM_PROMPT.to_string(),
            events_prompt: prompts::EVENTS_SYSTEM_PROMPT.to_string(),
            known_keys: Vec::new(),
            replied: Replied::default(),
        }
    }

    /// The daemon's extractor keys (`extractor_keys_with`), which a quoted
    /// answer never carries; this endpoint's own key always counts.
    pub fn knowing_keys(mut self, keys: Vec<String>) -> Self {
        self.known_keys = keys;
        self
    }

    /// The request body every call sends: `{**extra_body, "model", "messages",
    /// "response_format", "max_tokens", "temperature", "chat_template_kwargs"}`
    /// as `json.dumps(...).encode()`.
    pub fn body(&self, system: &str, user: &str) -> String {
        let mut m = self.extra_body.clone();
        m.insert("model".into(), json!(self.model));
        m.insert(
            "messages".into(),
            json!([{"role": "system", "content": system}, {"role": "user", "content": user}]),
        );
        m.insert("response_format".into(), json!({"type": "json_object"}));
        m.insert("max_tokens".into(), json!(self.max_tokens));
        m.insert("temperature".into(), json!(0));
        m.insert(
            "chat_template_kwargs".into(),
            json!({"enable_thinking": false}),
        );
        pyjson::dumps(&Value::Object(m))
    }

    /// The claims request body, or None when no non-empty text remains.
    pub fn extract_body(
        &self,
        texts: &[String],
        vocab: &[String],
        known_facts: Option<&[(String, String, String)]>,
        members: &[HintSlot],
    ) -> Option<String> {
        let texts: Vec<&str> = texts
            .iter()
            .map(String::as_str)
            .filter(|t| !t.is_empty())
            .collect();
        if texts.is_empty() {
            return None;
        }
        let system = format!(
            "{}{}{}{}",
            self.system_prompt,
            vocab_hint(vocab),
            facts_hint(known_facts),
            members_hint(members)
        );
        Some(self.body(&system, &numbered(&texts)))
    }

    pub fn events_body(&self, texts: &[String]) -> Option<String> {
        let texts: Vec<&str> = texts
            .iter()
            .map(String::as_str)
            .filter(|t| !t.is_empty())
            .collect();
        if texts.is_empty() {
            return None;
        }
        Some(self.body(&self.events_prompt, &numbered(&texts)))
    }

    pub fn relations_body(
        &self,
        texts: &[String],
        relations: &[(String, String)],
    ) -> Option<String> {
        let texts: Vec<&str> = texts
            .iter()
            .map(String::as_str)
            .filter(|t| !t.is_empty())
            .collect();
        if texts.is_empty() {
            return None;
        }
        Some(self.body(&relations_prompt(relations), &texts.join("\n\n")))
    }

    /// POST the body, then `data["choices"][0]["message"]["content"] or ""`:
    /// the reply's message content, which each pass then reads itself. Every
    /// step sits inside the method's `try`.
    pub(super) async fn content(&self, body: String) -> Result<String, Raised> {
        let data = self
            .post_json(body)
            .await
            .map_err(|r| r.reading(ReadPart::Envelope))?;
        content_of(&data).map_err(|r| r.reading(ReadPart::Envelope))
    }

    /// POST the body and `json.loads` the reply (`data`).
    pub(super) async fn post_json(&self, body: String) -> Result<Value, Raised> {
        let bytes = self.post(body).await?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| Raised::other("UnicodeDecodeError", "'utf-8' codec can't decode"))?;
        loads(text)
    }

    /// Remember which model a reply names, once its claims are taken. The
    /// name is taken when the set one is one a shim answers with another (an
    /// alias, a retired id, or any name an older Codex shim was asked for a
    /// successor under). It is the endpoint's text and agents read the
    /// record, so only what has the shape of a model id is.
    fn took_claims_of(&self, reply: &Value) {
        let named = reply.get("model").and_then(Value::as_str).unwrap_or("");
        let another = served::may_be_retired(&self.model) || served::is_successor(named);
        let known = another && model_id_shape(named) && super::stall_text::nameable_model(named);
        let named = if known { named } else { &self.model };
        let mut models = self.replied.0.lock().expect("replied models");
        if !models.iter().any(|m| m == named) {
            models.push(named.to_string());
        }
    }

    /// What a run records as its extractor: every model whose claims it took,
    /// or the set one when it took none.
    pub(super) fn recorded_model(&self) -> String {
        let models = self.replied.0.lock().expect("replied models");
        match models.is_empty() {
            true => self.model.clone(),
            false => models.join(", "),
        }
    }

    /// The raw bytes of a 2xx reply to the body, None on any failure: for
    /// `memory/recall.py` `simple_complete`, which maps every failure to ""
    /// and `json.loads` the bytes itself.
    pub(crate) async fn post_reply_bytes(&self, body: String) -> Option<Vec<u8>> {
        self.post(body).await.ok()
    }

    /// POST the body and read a 2xx reply's bytes. Every call the daemon
    /// makes to a model passes here, so here a retired one is asked for by
    /// its successor when an older Codex shim would not do it itself
    /// (`served`): the list is read before the call when the name or the
    /// endpoint gives a reason, else after the endpoint failed it.
    async fn post(&self, body: String) -> Result<Vec<u8>, Raised> {
        if !self.may_be_older_shim() {
            return self.send(&body, None).await;
        }
        let mut retired = None;
        if served::ask_first(&self.base_url, &self.model) {
            retired = self.retired_here().await;
        }
        let mut reply = self.send(&body, retired).await;
        let failed = matches!(&reply, Err(e) if matches!(e.cause, Cause::Http(500..=599)));
        if failed && retired.is_none() && !served::served_as_named(&self.model) {
            retired = self.retired_here().await;
            if retired.is_some() {
                reply = self.send(&body, retired).await;
            }
        }
        let worked = reply.is_ok().then_some(Answered::Yes);
        served::note_answered(&self.base_url, &self.model, worked);
        reply
    }

    /// The retired model this endpoint would run for this extractor's name,
    /// by a list read now.
    async fn retired_here(&self) -> Option<served::Retired> {
        let list = read_served(&self.base_url).await?;
        list.retired_for(&self.model)
    }

    /// Whether the endpoint can be taken for an older Codex shim. One with an
    /// API key never is: the list is read without the key, and a proxy may
    /// send the calls that carry it to another server than the rest. A shim
    /// needs no key.
    fn may_be_older_shim(&self) -> bool {
        self.api_key.is_none()
    }

    /// What `list` says of this endpoint: with a key only what it lists.
    fn told_by(&self, list: Served) -> Served {
        match self.may_be_older_shim() {
            true => list,
            false => list.into_listed(),
        }
    }

    /// `fetch_served_model` (`memory/dream.py:2143-2166`): the first model id
    /// of `GET {base_url}/models`, which is what a shim answers its aliases
    /// with; cached for five minutes, an unclear answer for less.
    pub async fn served_model(&self) -> Option<String> {
        self.told_by(fetch_served(&self.base_url).await).first
    }

    /// POST the body as `no_redirect.urlopen` sends it, for `retired`'s
    /// successor when one is given.
    async fn send(&self, body: &str, retired: Option<served::Retired>) -> Result<Vec<u8>, Raised> {
        let asked = retired.map_or(self.model.as_str(), |gone| gone.successor);
        let body = retired
            .and_then(|gone| served::with_model(body, gone.successor))
            .unwrap_or_else(|| body.to_string());
        let timeout = Duration::try_from_secs_f64(self.timeout)
            .map_err(|_| Raised::other("ValueError", "Timeout value must be positive"))?;
        let url = format!("{}/chat/completions", self.base_url);
        if let Some(refused) = userinfo_refusal(&url) {
            return Err(refused);
        }
        // `no_redirect.urlopen`: a redirect is an HTTPError with its own code.
        let client = http_client(timeout, false)?;
        let mut req = client
            .post(&url)
            .header("content-type", "application/json")
            .body(body);
        if let Some(key) = &self.api_key {
            req = req.header("authorization", format!("Bearer {key}"));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| transport_failure(&e, Phase::Send))?;
        let status = resp.status();
        if !status.is_success() {
            let code = status.as_u16();
            let text = http_error_text(code, &reason_phrase(&resp), &url, resp.headers());
            // Only the first bytes count for the auth hint, the stall
            // notice's quoted error line, and whether the answer names the
            // requested model as one the endpoint does not serve. OpenAI's
            // refusal of a Codex CLI may stand in a longer one.
            let answer = peek_body(resp).await;
            let peek = &answer[..answer.len().min(AUTH_BODY_PEEK)];
            let peeked = String::from_utf8_lossy(peek);
            let mut raised = Raised::new(Cause::Http(code), text);
            raised.auth = code == 401 || code == 403 || auth_words().is_match(&peeked);
            let keys: Vec<String> = self
                .api_key
                .iter()
                .chain(&self.known_keys)
                .cloned()
                .collect();
            raised.detail = answer_detail(peek, &keys);
            raised.model_unserved = model_unserved(code, &peeked, asked);
            raised.codex_refused = codex_refused(&answer);
            raised.input_too_long =
                code == 413 || (matches!(code, 400 | 422) && input_too_long(peek));
            return Err(raised);
        }
        capped_body(resp, MAX_ANSWER_BODY).await
    }

    /// Whether the older Codex shim that sent `list` answers this extractor's
    /// model, and why not: what its last call said, else one short call, as a
    /// shim's health check makes it. The list says which model to ask for, so
    /// what it answers is about that model. It waits as long as a dream's
    /// call would, since it queues behind the call the shim is making.
    async fn answers(&self, list: &Served) -> Answered {
        if let Some(said) = served::answered(&self.base_url, &self.model) {
            return said;
        }
        let body = self.body("Reply with exactly: OK", "ping");
        let sent = self.send(&body, list.retired_for(&self.model)).await;
        let Err(raised) = sent else {
            served::note_answered(&self.base_url, &self.model, Some(Answered::Yes));
            return Answered::Yes;
        };
        let refused = matches!(raised.cause, Cause::Http(_));
        let failed = raised.label("probe", true);
        let (reason, error) = failed.classify();
        let mut cause = ProbeCause::plain(reason, failed.stall_cause(), error);
        cause.detail = failed.detail;
        let said = Answered::No(cause);
        // Only an answer is a no to remember; silence is asked again.
        if refused {
            served::note_answered(&self.base_url, &self.model, Some(said.clone()));
        }
        said
    }

    /// The judge request body (`_judge_request`, `memory/dream.py:1752-1800`):
    /// `extra_body` without `reasoning_effort`, then the shipped fields, with
    /// the 120-per-row token floor. The daemon never sets `judge_thinking`.
    pub fn judge_body(&self, system: &str, user: &str, n_rows: usize) -> String {
        let mut m = self.extra_body.clone();
        m.shift_remove("reasoning_effort");
        m.insert("model".into(), json!(self.model));
        m.insert(
            "messages".into(),
            json!([{"role": "system", "content": system}, {"role": "user", "content": user}]),
        );
        m.insert("response_format".into(), json!({"type": "json_object"}));
        let floor = 120i64.saturating_mul(n_rows as i64);
        m.insert("max_tokens".into(), json!(self.max_tokens.max(floor)));
        m.insert("temperature".into(), json!(0));
        m.insert(
            "chat_template_kwargs".into(),
            json!({"enable_thinking": false}),
        );
        pyjson::dumps(&Value::Object(m))
    }

    /// `_judge_request`: one JSON-object judge call, its `verdicts` read by
    /// the judge's own row parser `parse` as its `effect` allows
    /// ([`judge_reply`]), and the served model the reply named when the
    /// reply decoded (`Some(None)`: it named none), which Python stores on
    /// the extractor before reading the content. A failure is the labelled
    /// `ExtractorError`'s message, or the parser's own error.
    pub async fn judge_request<T>(
        &self,
        system: &str,
        user: &str,
        n_rows: usize,
        label: &str,
        effect: JudgeEffect,
        parse: impl Fn(&[Value]) -> Result<Vec<T>, String>,
    ) -> (Option<Option<String>>, Result<Vec<T>, String>) {
        let body = self.judge_body(system, user, n_rows);
        let data = match self.post_json(body).await {
            Ok(d) => d,
            Err(e) => return (None, Err(e.label(label, false).message)),
        };
        let served = match &data {
            Value::Object(m) => m.get("model").filter(|v| truthy(v)).map(py_str),
            _ => None,
        };
        let result = match content_of(&data) {
            Err(e) => Err(e.label(label, false).message),
            Ok(content) => judge_reply(&content, label, effect, parse),
        };
        (Some(served), result)
    }

    /// `extract` (`memory/dream.py:1286-1397`): claims, then the events the
    /// same reply carries; a bare list reply is its claims ([`pass_reply`]).
    pub async fn extract(
        &self,
        texts: &[String],
        vocab: &[String],
        known_facts: Option<&[(String, String, String)]>,
        members: &[HintSlot],
    ) -> Result<Vec<Extracted>, ExtractFailure> {
        let Some(body) = self.extract_body(texts, vocab, known_facts, members) else {
            return Ok(Vec::new());
        };
        let n = texts.iter().filter(|t| !t.is_empty()).count();
        let failed = |e: Raised| e.reading(ReadPart::Envelope).label("extract", true);
        let reply = self.post_json(body).await.map_err(failed)?;
        let content = content_of(&reply).map_err(failed)?;
        let taken = claims_reply(&content, n)?;
        if !taken.is_empty() {
            self.took_claims_of(&reply);
        }
        Ok(taken)
    }

    /// `extract_events` (`memory/dream.py:1399-1443`); a bare list reply is
    /// its events ([`pass_reply`]).
    pub async fn extract_events(&self, texts: &[String]) -> Result<Vec<Event>, ExtractFailure> {
        let Some(body) = self.events_body(texts) else {
            return Ok(Vec::new());
        };
        let n = texts.iter().filter(|t| !t.is_empty()).count();
        let content = self
            .content(body)
            .await
            .map_err(|e| e.label("events pass", false))?;
        events_reply(&content, n)
    }

    /// `extract_relations` (`memory/dream.py:1603-1659`); a bare list reply
    /// is its relations ([`pass_reply`]).
    pub async fn extract_relations(
        &self,
        texts: &[String],
        relations: &[(String, String)],
    ) -> Result<Vec<RelationClaim>, ExtractFailure> {
        let Some(body) = self.relations_body(texts, relations) else {
            return Ok(Vec::new());
        };
        let content = self
            .content(body)
            .await
            .map_err(|e| e.label("extract_relations", false))?;
        relations_reply(&content)
    }
}

/// What an accepted verdict of a judge can do to the bank, which decides how
/// much of a reply [`judge_reply`] may read. A verdict the model did not give
/// must never delete, fold, merge or supersede data.
///
/// - Destructive: the merge judge (an accept merges two entities), the junk
///   judge (a delete removes an entity) and the slot judge (a duplicate folds
///   one fact into the other, superseding it), in any mode that applies.
/// - Additive: the link judge (an accept adds or revives one edge, a reject
///   closes the proposal) and the candidate judge (a propose files a link
///   proposal for review, a dismiss closes the pair). Neither deletes, folds,
///   merges or supersedes anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JudgeEffect {
    Destructive,
    Additive,
}

/// How much of a reply [`read_reply`] may read beyond the cut: one value
/// decides both of its further readings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    /// Both readings as [`pass_reply`] documents them, as every
    /// non-destructive call takes them.
    Tolerant,
    /// Only a reply that is wholly its answer. The cut is taken only when
    /// it is the whole reply ([`whole_cut`]), the bare-list reading only
    /// when the list is ([`whole_reply`]), and the first-object reading
    /// never, since the object it reads has text after it. A cut that
    /// decodes but is not the whole reply is refused with an error; a cut
    /// that fails keeps its decode error.
    Whole,
}

/// The next step a judge's `error` ends with when its reply was refused
/// ([`not_whole_next_step`]): the daemon's own sentence, not a part of the
/// error's text, which can quote the endpoint.
pub(super) fn refused_next_step(error: &str) -> Option<String> {
    ["judge_merges", "judge_junk", "judge_slot_pairs"]
        .into_iter()
        .map(not_whole_next_step)
        .find(|step| error.ends_with(step.as_str()))
        .map(|step| step.trim_start_matches(". ").to_string())
}

/// A judge reply's content as `judge_request` reads it ([`read_reply`]
/// under `verdicts`, a reading taken only when the judge's own row parser
/// `parse` keeps at least one verdict from it without failing; a
/// destructive judge reads only a reply that is wholly its answer,
/// [`Reading::Whole`]: an object or list with text around it is refused with
/// an error naming the judge's settings, or fails to decode as before), its
/// `verdicts` list (empty for any other shape) read by `parse`. A decode
/// failure is `<label> failed: <cause>`.
///
/// The cost of that refusal: a model that always follows its answer with a
/// quoted example, or wraps it in any other text, stalls destructive judging
/// with a visible error (the tick answers judged 0 with it, writes no
/// verdict, and asks the same rows again) instead of applying a verdict.
pub(super) fn judge_reply<T>(
    content: &str,
    label: &str,
    effect: JudgeEffect,
    parse: impl Fn(&[Value]) -> Result<Vec<T>, String>,
) -> Result<Vec<T>, String> {
    let yields = |v: &Value| match v.get("verdicts") {
        Some(Value::Array(items)) => parse(items).is_ok_and(|rows| !rows.is_empty()),
        _ => false,
    };
    let reading = match effect {
        JudgeEffect::Destructive => Reading::Whole,
        JudgeEffect::Additive => Reading::Tolerant,
    };
    let parsed = read_reply(content, &["verdicts"], yields, reading).map_err(|e| {
        let refused = matches!(&e.cause, Cause::Other(name) if name == NOT_WHOLE);
        let mut message = e.label(label, false).message;
        if refused {
            message.push_str(&not_whole_next_step(label));
        }
        message
    })?;
    match parsed.get("verdicts") {
        Some(Value::Array(items)) => parse(items),
        _ => parse(&[]),
    }
}

/// The cause [`read_reply`] gives a reply it refuses under
/// [`Reading::Whole`]: one whose cut parses but is not the whole reply.
const NOT_WHOLE: &str = "NotWholeReply";

/// What a refused reply's error says of the cause.
const NOT_WHOLE_TEXT: &str = "the reply has text around its JSON, so its answer cannot be told \
     from an example; a merge, junk or slot judge reads only a reply that is wholly its JSON \
     answer (whitespace or one code fence around it), so nothing was applied and these rows \
     are asked again on a later tick";

/// The next step a refused reply's error names: the settings that choose
/// the model of the judge `label` names (`judge_extractor` reads
/// `judge_model` only beside `judge_url`, else the judge runs on the dream
/// extractor's model; the merge judge's other opinions have their own), and
/// the setting that turns that judge off. The reading does not depend on
/// the judge's mode, so shadow mode refuses the same reply.
fn not_whole_next_step(label: &str) -> String {
    const FIRST: &str = "memory.deep_dream.judge_url with judge_model; without judge_url the \
         judges use the dream extractor's model";
    let (models, off) = match label {
        "judge_merges" => (
            format!("{FIRST}; judge_second_model and judge_third_model for the other opinions"),
            "memory.deep_dream.judge_mode to off",
        ),
        "judge_junk" => (FIRST.into(), "memory.deep_dream.junk_judge_mode to off"),
        "judge_slot_pairs" => (FIRST.into(), "memory.deep_dream.curation_judge_mode to off"),
        // Every destructive judge has an arm above (stage_calls tests pin
        // the set); a new one names its own mode before it ships.
        _ => (
            FIRST.into(),
            "this judge's mode in memory.deep_dream to off",
        ),
    };
    format!(
        ". Use a judge model that answers with JSON only ({models}), or set {off}; shadow \
         mode reads replies the same way"
    )
}

/// The claims pass's reading of a reply's content (`extract`'s `try`):
/// claims, then the events the same reply carries.
fn claims_reply(content: &str, n: usize) -> Result<Vec<Extracted>, ExtractFailure> {
    let parsed = pass_reply(content, &["claims", "events"], |v| {
        match (parse_claims(&v["claims"], n), events_from_parsed(v, n)) {
            (Ok(c), Ok(e)) => !c.is_empty() || !e.is_empty(),
            _ => false,
        }
    })
    .map_err(|r| r.reading(ReadPart::Content).label("extract", true))?;
    let raw = match &parsed {
        Value::Object(m) => m.get("claims").cloned().unwrap_or(Value::Array(vec![])),
        _ => Value::Array(vec![]),
    };
    // `events_from_parsed` runs inside the try: its escape is an
    // ExtractorError here.
    let events = events_from_parsed(&parsed, n)
        .map_err(|u| Raised::other(u.type_name, u.message).label("extract", true))?;
    let mut out: Vec<Extracted> = parse_claims(&raw, n)?
        .into_iter()
        .map(Extracted::Claim)
        .collect();
    out.extend(events.into_iter().map(Extracted::Event));
    if out.is_empty() && !says_nothing(content, &parsed) {
        return Err(Raised::other(
            NO_CLAIMS_LIST,
            "the answer holds neither a readable claim nor an empty claims list",
        )
        .reading(ReadPart::Content)
        .label("extract", true)
        .into());
    }
    Ok(out)
}

/// The error class of an answer that is JSON of another form.
const NO_CLAIMS_LIST: &str = "NoClaimsList";

/// Whether an answer without a readable item says that the notes hold no
/// facts: its claims list is empty (or, without one, its events list), or it
/// is an empty list itself. A dream marks the notes as read on that word, so
/// an answer of any other form is no answer, and neither is the empty example
/// that a refusal quotes ([`mid_sentence`], #2503).
fn says_nothing(content: &str, parsed: &Value) -> bool {
    let list = match parsed {
        Value::Object(_) if mid_sentence(content.split('{').next().unwrap_or_default()) => None,
        Value::Object(m) => ["claims", "events"]
            .into_iter()
            .find_map(|k| m.get(k).filter(|v| !v.is_null())),
        other => Some(other),
    };
    matches!(list, Some(Value::Array(items)) if items.is_empty())
}

/// Whether `before`, the text in front of a reply's object, breaks off in
/// the middle of a sentence on the object's own line (`The format is {...}`).
/// A sentence or a label that ended (`Output: {...}`) does not, nor does a
/// fence with its tag.
fn mid_sentence(before: &str) -> bool {
    let line = before.rsplit('\n').next().unwrap_or_default();
    let text = line.trim_end_matches([' ', '\t', '\r', '`', '"']);
    !text.ends_with("```json") && text.ends_with(|c: char| c.is_alphanumeric() || c == ',')
}

/// The events pass's reading of a reply's content.
fn events_reply(content: &str, n: usize) -> Result<Vec<Event>, ExtractFailure> {
    let parsed = pass_reply(content, &["events"], |v| {
        events_from_parsed(v, n).is_ok_and(|e| !e.is_empty())
    })
    .map_err(|r| r.reading(ReadPart::Content).label("events pass", false))?;
    Ok(events_from_parsed(&parsed, n)?)
}

/// The relations pass's reading of a reply's content.
fn relations_reply(content: &str) -> Result<Vec<RelationClaim>, ExtractFailure> {
    let parsed = pass_reply(content, &["relations"], |v| {
        parse_relations(&v["relations"]).is_ok_and(|r| !r.is_empty())
    })
    .map_err(|r| {
        r.reading(ReadPart::Content)
            .label("extract_relations", false)
    })?;
    let raw = match &parsed {
        Value::Object(m) => m.get("relations").cloned().unwrap_or(Value::Array(vec![])),
        _ => Value::Array(vec![]),
    };
    Ok(parse_relations(&raw)?)
}

/// The one reader of a model reply's content for every dream call that asks
/// for a JSON object: the extraction passes (claims, events, relations), the
/// judges ([`judge_reply`]), the lesson calls, outcome inference and the
/// digest (`stage_calls`). The pass's list sits under `keys[0]` (the claims
/// pass also reads `events`; the digest's value is a string, so only the
/// first-object reading below can yield for it): the content cut from the
/// first `{` to the last `}` and parsed, exactly as every call read it
/// before this reader, unless that is not an object carrying one of `keys`.
/// Then two more
/// readings are tried, each taken only when `yields` says the pass's own
/// item parsing gets at least one item from it without failing:
///
/// - a reply whose outermost value is a list (its first `[` before any `{`,
///   its last `]` after any `}`) that parses as one, read as that pass's
///   list, `{keys[0]: list}`, unless an item carries one of `keys` (a list
///   of wrapped replies, not of items) or the text after it may hold
///   another answer ([`answer_may_follow`], such as an answer cut off
///   after an echoed list). A model that answers `[{...}, {...}]` instead
///   of `{"events": [{...}, {...}]}` is then not cut to `{...}, {...}`
///   (`Extra data`) or to its one item (no key, so nothing);
/// - the first complete JSON value at the first `{`, when no `[` comes
///   before it (so never an item of a list) and it begins its line (after
///   only indentation, backticks and list or quote markers, as a fenced
///   answer does: an object quoted mid-sentence may be an echoed example,
///   and a wrong read writes an invented item where a refusal only keeps
///   today's error); `yields` holds only for an object carrying the pass's
///   key with an item under it. A fenced object followed by prose that
///   itself holds a `}` (a quoted `{"events": []}`) is then not cut inside
///   the prose (`Extra data`). It is not read when the text after it may
///   hold another answer ([`answer_may_follow`]): such a reply is ambiguous
///   (an example echoed from the prompt, then the answer, even an empty one
///   on its own line), and reading the first would write the example. An
///   empty answer quoted mid-sentence after an example on its own line
///   cannot be told from the quoted empty example this reading exists for,
///   so it is passed over. A cut that parses starts at the same `{` and is
///   this same value, so this reading changes only a cut that failed.
///
/// Anything else keeps the cut's own result or error, so a reply the pass
/// gets nothing from fails the pass as before (the claims pass holding its
/// batch for a retry) instead of succeeding with nothing.
pub(super) fn pass_reply(
    content: &str,
    keys: &[&str],
    yields: impl Fn(&Value) -> bool,
) -> Result<Value, Raised> {
    read_reply(content, keys, yields, Reading::Tolerant)
}

/// [`pass_reply`] under [`Reading::Tolerant`]. Under [`Reading::Whole`],
/// in order:
///
/// 1. the cut, when it is an object carrying one of `keys` and the whole
///    reply ([`whole_cut`] of the text before and after it);
/// 2. a bare list that is the whole reply (so `[{...}]` and
///    `[{...}, {...}]`, whose cut is an item or fails to decode, still read);
/// 3. a cut that fails to decode keeps its decode error;
/// 4. a cut that decodes but is not the whole reply is refused
///    ([`NOT_WHOLE`]): what it holds may be an example, a quoted prompt or a
///    draft the model revised, and only an error, never an empty reading,
///    leaves the rows unjudged;
/// 5. anything else (a whole reply with no key, such as `{}` or
///    `[{"foo": 1}]`) keeps the cut's result.
fn read_reply(
    content: &str,
    keys: &[&str],
    yields: impl Fn(&Value) -> bool,
    reading: Reading,
) -> Result<Value, Raised> {
    let span = match (content.find('{'), content.rfind('}')) {
        (Some(s), Some(e)) if e > s => Some((s, e)),
        _ => None,
    };
    let cut = span.map_or(content, |(s, e)| &content[s..=e]);
    // With no span the cut is the whole content.
    let whole = span.is_none_or(|(s, e)| whole_cut(&content[..s], &content[e + 1..]));
    let parsed = loads(cut);
    if let Ok(Value::Object(m)) = &parsed
        && carries(m, keys)
        && (reading == Reading::Tolerant || whole)
    {
        return parsed;
    }
    if let Some((items, start, end)) = outermost_list(content, keys)
        && !answer_may_follow(&content[end + 1..], keys, &yields)
        && (reading == Reading::Tolerant || whole_reply(&content[..start], &content[end + 1..]))
    {
        let mut m = Map::new();
        m.insert(keys[0].to_string(), Value::Array(items));
        let listed = Value::Object(m);
        if yields(&listed) {
            return Ok(listed);
        }
    }
    if reading == Reading::Tolerant
        && let Some((first, rest)) = first_object(content)
        && yields(&first)
        && !answer_may_follow(rest, keys, &yields)
    {
        return Ok(first);
    }
    if reading == Reading::Whole && parsed.is_ok() && !whole {
        return Err(Raised::other(NOT_WHOLE, NOT_WHOLE_TEXT));
    }
    parsed
}

/// Whether the text after [`pass_reply`]'s first object may hold another
/// answer, so reading the first could write an example instead. Prose may
/// quote an empty example mid-sentence (`{"events": []}`)
/// and cite note numbers (`[1]`); any other JSON that may start there
/// counts as an answer. With JSON whitespace (spaces, tabs, line breaks)
/// skipped after the bracket:
///
/// - a `[` that decodes as a list that is not a non-empty list of numbers
///   (`[]`, `[null]`, `[{...}]`), or that does not decode and is followed
///   by `{` or has no `]` after it (a truncated list); any other `[`
///   (`[Note]`, `[[Daily notes]]`, a link wrapped after its `[`) is prose,
///   passed over one byte;
/// - a `{` followed by `"`, `}` or nothing that does not decode as an
///   object (a truncated answer), or decodes as one that is not
///   [`hollow`] (an item, readable or not, or an answer with content), that
///   the pass would read as one of its items (`{"description": []}`), or
///   that begins its line ([`line_lead`]; the rest of the first object's
///   own line counts as a line), as an empty answer on its own line does.
///   Any other `{` (`{x}`) is prose.
///
/// A decoded list of numbers or hollow object is skipped whole, and a
/// line's start is read only up to its first bracket, so the scan is linear
/// in `rest`: only a `[` that fails to decode is parsed again from the next
/// bracket, and the parser's depth cap bounds how many such parses overlap.
fn answer_may_follow(rest: &str, keys: &[&str], yields: &impl Fn(&Value) -> bool) -> bool {
    // Where the current line begins, and whether a bracket came before on
    // it. `met` only bounds the cost (an earlier bracket on the line already
    // keeps `line_lead` false), so no test can tell it is missing.
    let mut line = 0;
    let mut met = false;
    // A list that does not decode and has no `]` after it is cut off.
    let last_close = rest.rfind(']');
    let mut i = 0;
    while let Some(off) = rest[i..].find(['{', '[']) {
        let at = i + off;
        if let Some(n) = rest[i..at].rfind('\n') {
            line = i + n + 1;
            met = false;
        }
        let leads = !met && line_lead(&rest[line..at]);
        let next = rest[at + 1..]
            .trim_start_matches([' ', '\t', '\n', '\r'])
            .chars()
            .next();
        let len = if rest[at..].starts_with('[') {
            match value_prefix(&rest[at..]) {
                Some((Value::Array(items), len))
                    if !items.is_empty() && items.iter().all(Value::is_number) =>
                {
                    len
                }
                Some(_) => return true,
                None if next == Some('{') || last_close.is_none_or(|c| c < at) => {
                    return true;
                }
                None => 1,
            }
        } else if matches!(next, None | Some('"' | '}')) {
            let Some((object @ Value::Object(_), len)) = value_prefix(&rest[at..]) else {
                return true;
            };
            if leads || !hollow(&object) || is_item(&object, keys, yields) {
                return true;
            }
            len
        } else {
            1
        };
        met = true;
        i = at + len;
    }
    false
}

/// Whether `text`, a line's start before a bracket, leaves the bracket
/// beginning its line: once indentation and code-span backticks are
/// trimmed, nothing but list markers and quote marks (`-`, `*`, `+`, `>`,
/// `1.`, `1)`), each its own word, as nested lists leave them (`1. - `). A
/// date or a number (`2026-12-07`, `1.5`) is prose.
fn line_lead(text: &str) -> bool {
    text.trim_matches([' ', '\t', '\r', '`'])
        .split_whitespace()
        .all(|word| {
            matches!(word, "-" | "*" | "+" | ">")
                || word
                    .strip_suffix(['.', ')'])
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// Whether every value of an object is an empty list or object, as in a
/// quoted empty example (`{"events": []}`). An answer with content is
/// not; [`is_item`] catches an item made only of empty lists.
fn hollow(object: &Value) -> bool {
    object.as_object().is_some_and(|m| {
        m.values().all(|v| match v {
            Value::Array(items) => items.is_empty(),
            Value::Object(inner) => inner.is_empty(),
            _ => false,
        })
    })
}

/// Whether the pass would read `object` as one of its items, under any of
/// its `keys`: a hollow object can be one, since a field reads an empty
/// list as the text `[]`.
fn is_item(object: &Value, keys: &[&str], yields: &impl Fn(&Value) -> bool) -> bool {
    keys.iter().any(|k| {
        let mut m = Map::new();
        m.insert((*k).to_string(), Value::Array(vec![object.clone()]));
        yields(&Value::Object(m))
    })
}

/// Whether a reply object carries one of the pass's `keys`.
fn carries(m: &Map<String, Value>, keys: &[&str]) -> bool {
    keys.iter().any(|k| m.contains_key(*k))
}

/// The first complete JSON value at `content`'s first `{`, as
/// [`pass_reply`] reads it (an object with no `[` before it, that begins
/// its line as [`line_lead`] has it), and the text after it.
fn first_object(content: &str) -> Option<(Value, &str)> {
    let start = content.find('{')?;
    let line = content[..start].rfind('\n').map_or(0, |n| n + 1);
    if content.find('[').is_some_and(|i| i < start) || !line_lead(&content[line..start]) {
        return None;
    }
    let (value, len) = object_prefix(&content[start..])?;
    Some((value, &content[start + len..]))
}

/// The object `text` starts with, as the reply's `json.loads` reads it, and
/// its byte length.
fn object_prefix(text: &str) -> Option<(Value, usize)> {
    match value_prefix(text)? {
        (object @ Value::Object(_), len) => Some((object, len)),
        _ => None,
    }
}

/// The JSON value `text` starts with, as the reply's `json.loads` reads it,
/// and its byte length.
fn value_prefix(text: &str) -> Option<(Value, usize)> {
    let lone = !crate::mutants::active("mcp-dream-extractor-strict-surrogates");
    crate::mcp::py_loads::loads_reply_prefix(text, lone)
}

/// Whether `before` and `after`, the text around a reply's outermost list,
/// leave that list the whole reply. Recognised, and nothing else:
///
/// - nothing but JSON whitespace (spaces, tabs, line breaks) on both sides;
/// - or one code fence around it: before the list, whitespace, three
///   backticks, an optional language tag (ASCII letters, digits, `_`, `+`,
///   `-`, `.`), spaces or tabs, then a line break and whitespace; after it,
///   whitespace holding a line break, three backticks, then whitespace.
///
/// So prose or a mark on either side (a sentence, a full stop, a quote or
/// list marker, a byte order mark), a fence on one side only, a fence of
/// four backticks or tildes, a tag holding a space, the list on the fence
/// line and a closing fence on the list's line are all refused.
fn whole_reply(before: &str, after: &str) -> bool {
    const SPACE: [char; 4] = [' ', '\t', '\n', '\r'];
    let (before, after) = (
        before.trim_start_matches(SPACE),
        after.trim_end_matches(SPACE),
    );
    if before.trim_end_matches(SPACE).is_empty() && after.trim_start_matches(SPACE).is_empty() {
        return true;
    }
    let opened = before.strip_prefix("```").is_some_and(|rest| {
        rest.split_once('\n').is_some_and(|(tag, gap)| {
            tag.trim_end_matches([' ', '\t', '\r'])
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'.'))
                && gap.trim_start_matches(SPACE).is_empty()
        })
    });
    let closed = after
        .strip_suffix("```")
        .is_some_and(|gap| gap.contains('\n') && gap.trim_start_matches(SPACE).is_empty());
    opened && closed
}

/// Whether `before` and `after`, the text around a reply's cut, leave the
/// cut the whole reply: [`whole_reply`] of them, or of them with one list's
/// `[` and `]` (and JSON whitespace inside them) taken off, as a one-item
/// list holding the cut is wholly that one value.
fn whole_cut(before: &str, after: &str) -> bool {
    const SPACE: [char; 4] = [' ', '\t', '\n', '\r'];
    if whole_reply(before, after) {
        return true;
    }
    match (
        before.trim_end_matches(SPACE).strip_suffix('['),
        after.trim_start_matches(SPACE).strip_prefix(']'),
    ) {
        (Some(b), Some(a)) => whole_reply(b, a),
        _ => false,
    }
}

/// The items of `content`'s outermost list, as [`pass_reply`] reads it,
/// and the indexes of its opening `[` and closing `]`.
fn outermost_list(content: &str, keys: &[&str]) -> Option<(Vec<Value>, usize, usize)> {
    let (start, end) = (content.find('[')?, content.rfind(']')?);
    if end <= start
        || content.find('{').is_some_and(|i| i < start)
        || content.rfind('}').is_some_and(|i| i > end)
    {
        return None;
    }
    let Ok(Value::Array(items)) = loads(&content[start..=end]) else {
        return None;
    };
    let wrapped = items
        .iter()
        .any(|item| item.as_object().is_some_and(|m| carries(m, keys)));
    (!wrapped).then_some((items, start, end))
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "'NoneType'",
        Value::Bool(_) => "'bool'",
        Value::Number(n) => match py_num(n) {
            PyNum::Int(_) => "'int'",
            PyNum::Float(_) => "'float'",
        },
        Value::String(_) => "'str'",
        Value::Array(_) => "'list'",
        Value::Object(_) => "'dict'",
    }
}

/// `data["choices"][0]["message"]["content"]` with Python's failures.
fn envelope_content(data: &Value) -> Result<&Value, Raised> {
    let key = |v: &'_ Value, k: &str| -> Raised {
        match v {
            Value::Object(_) => Raised::other("KeyError", format!("'{k}'")),
            Value::String(_) => {
                Raised::other("TypeError", "string indices must be integers, not 'str'")
            }
            Value::Array(_) => Raised::other(
                "TypeError",
                "list indices must be integers or slices, not str",
            ),
            other => Raised::other(
                "TypeError",
                format!("{} object is not subscriptable", type_name(other)),
            ),
        }
    };
    let choices = match data {
        Value::Object(m) if m.contains_key("choices") => &m["choices"],
        other => return Err(key(other, "choices")),
    };
    let first = match choices {
        Value::Array(items) => items
            .first()
            .ok_or_else(|| Raised::other("IndexError", "list index out of range"))?,
        Value::Object(_) => return Err(Raised::other("KeyError", "0")),
        Value::String(s) => {
            // `"..."[0]` is a one-character string; indexing it next fails.
            if s.is_empty() {
                return Err(Raised::other("IndexError", "string index out of range"));
            }
            return Err(Raised::other(
                "TypeError",
                "string indices must be integers, not 'str'",
            ));
        }
        other => {
            return Err(Raised::other(
                "TypeError",
                format!("{} object is not subscriptable", type_name(other)),
            ));
        }
    };
    let message = match first {
        Value::Object(m) if m.contains_key("message") => &m["message"],
        other => return Err(key(other, "message")),
    };
    match message {
        Value::Object(m) if m.contains_key("content") => Ok(&m["content"]),
        other => Err(key(other, "content")),
    }
}

/// `data["choices"][0]["message"]["content"]`, None where Python raises.
pub(crate) fn reply_content(data: &Value) -> Option<&Value> {
    envelope_content(data).ok()
}

/// `data["choices"][0]["message"]["content"] or ""`, which must then be a
/// string (`.find` is called on it).
fn content_of(data: &Value) -> Result<String, Raised> {
    let content = envelope_content(data)?;
    match content {
        c if !truthy(c) => Ok(String::new()),
        Value::String(s) => Ok(s.clone()),
        other => Err(Raised::other(
            "AttributeError",
            format!("{} object has no attribute 'find'", type_name(other)),
        )),
    }
}

/// What `build_extractor` returns: the OpenAI-compatible client, or none
/// where the settings name no usable model server.
#[derive(Debug, Clone, PartialEq)]
pub enum Extractor {
    NoOp,
    Compat(Box<Compat>),
}

impl Extractor {
    pub fn as_compat(&self) -> Option<&Compat> {
        match self {
            Extractor::Compat(c) => Some(c),
            Extractor::NoOp => None,
        }
    }

    /// `extract` on either kind. Without a client nothing reads the notes, so
    /// that is a failure, never an empty answer.
    pub async fn extract(
        &self,
        texts: &[String],
        vocab: &[String],
        known_facts: Option<&[(String, String, String)]>,
        members: &[HintSlot],
    ) -> Result<Vec<Extracted>, ExtractFailure> {
        match self {
            Extractor::NoOp => Err(Raised::other("NoExtractor", "no extractor is configured")
                .label("extract", true)
                .into()),
            Extractor::Compat(c) => c.extract(texts, vocab, known_facts, members).await,
        }
    }
}

// ---------------------------------------------------------------------------
// Endpoint resolution and the builders
// ---------------------------------------------------------------------------

/// `resolve_endpoints`' dict (`memory/dream.py:1999-2053`).
#[derive(Debug, Clone, PartialEq)]
pub struct Endpoints {
    pub mode: String,
    pub primary_url: Option<String>,
    pub primary_model: Option<String>,
    pub fallback_url: Option<String>,
    pub fallback_model: Option<String>,
    pub max_tokens: i64,
    pub timeout: f64,
}

fn set(v: &Option<String>) -> bool {
    v.as_deref().is_some_and(|s| !s.is_empty())
}

impl Endpoints {
    pub fn has_primary(&self) -> bool {
        set(&self.primary_url) && set(&self.primary_model)
    }

    pub fn has_fallback(&self) -> bool {
        set(&self.fallback_url) && set(&self.fallback_model)
    }

    /// No address at all: nobody set an extractor up. That is a choice, and
    /// everything else [`Self::missing`] finds is a fault.
    pub fn unset(&self) -> bool {
        !set(&self.primary_url) && !set(&self.fallback_url)
    }

    /// The stall cause of the setting without which the mode leaves dreams no
    /// model, `None` when they have one.
    pub fn missing(&self) -> Option<&'static str> {
        use super::stall_text::cause;
        let (url, model) = match self.mode.as_str() {
            "fallback" => (&self.fallback_url, &self.fallback_model),
            "auto" if self.has_fallback() => return None,
            _ => (&self.primary_url, &self.primary_model),
        };
        if !set(url) {
            return Some(cause::MISSING_URL);
        }
        (!set(model)).then_some(cause::MISSING_MODEL)
    }
}

/// The line for a setting without which no dream can run ([`Endpoints::missing`]):
/// the cause and the one fix.
pub(super) fn missing_line(cfg: &DreamConfig) -> Option<String> {
    let r = resolve_endpoints(cfg);
    let cause = r.missing()?;
    Some(missing_setting_line(&r, cause))
}

fn missing_setting_line(r: &Endpoints, cause: &str) -> String {
    let mut record = Map::new();
    record.insert("cause".into(), json!(cause));
    if r.mode == "fallback" {
        record.insert(super::stall_text::ENDPOINT_ROLE.into(), json!("fallback"));
    }
    super::stall_text::check_line(&record)
}

/// The process environment, as `os.environ.get` reads it.
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// `resolve_endpoints` over a given environment.
pub fn resolve_endpoints_with(
    cfg: &DreamConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Endpoints {
    // `os.environ.get(name) or default`: an empty value falls through.
    let pick = |name: &str, default: &Option<String>| {
        env(name)
            .filter(|v| !v.is_empty())
            .or_else(|| default.clone())
    };
    let mut out = if cfg.extractor_source == "config" {
        Endpoints {
            mode: cfg.extractor_mode.clone(),
            primary_url: cfg.extractor_base_url.clone(),
            primary_model: cfg.extractor_model.clone(),
            fallback_url: cfg.fallback_base_url.clone(),
            fallback_model: cfg.fallback_model.clone(),
            max_tokens: cfg.extractor_max_tokens,
            timeout: cfg.extractor_timeout_seconds,
        }
    } else {
        let max_tokens = env("PSEUDOLIFE_DREAM_MAX_TOKENS")
            .filter(|v| !v.is_empty())
            .map_or(cfg.extractor_max_tokens, |raw| {
                py_int_str(&raw)
                    .and_then(|v| i64::try_from(v).ok())
                    .unwrap_or(cfg.extractor_max_tokens)
            });
        let timeout = env("PSEUDOLIFE_DREAM_TIMEOUT_SECONDS")
            .filter(|v| !v.is_empty())
            .map_or(cfg.extractor_timeout_seconds, |raw| {
                py_float_str(&raw).unwrap_or(cfg.extractor_timeout_seconds)
            });
        Endpoints {
            mode: env("PSEUDOLIFE_DREAM_EXTRACTOR_MODE")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| cfg.extractor_mode.clone()),
            primary_url: pick("PSEUDOLIFE_DREAM_BASE_URL", &cfg.extractor_base_url),
            primary_model: pick("PSEUDOLIFE_DREAM_MODEL", &cfg.extractor_model),
            fallback_url: pick("PSEUDOLIFE_DREAM_FALLBACK_BASE_URL", &cfg.fallback_base_url),
            fallback_model: pick("PSEUDOLIFE_DREAM_FALLBACK_MODEL", &cfg.fallback_model),
            max_tokens,
            timeout,
        }
    };
    if !EXTRACTOR_MODES.contains(&out.mode.as_str()) {
        out.mode = "auto".into();
    }
    // The model-only override wins over both owners, primary only.
    if set(&cfg.extractor_model_override) {
        out.primary_model = cfg.extractor_model_override.clone();
    }
    out
}

/// `resolve_endpoints(cfg)` with the process environment.
pub fn resolve_endpoints(cfg: &DreamConfig) -> Endpoints {
    resolve_endpoints_with(cfg, &process_env)
}

/// `_cache_extra_body` (`memory/dream.py:2181-2189`).
pub fn cache_extra_body(cfg: &DreamConfig) -> Option<Map<String, Value>> {
    cfg.extractor_cache_prompt.map(|v| {
        let mut m = Map::new();
        m.insert("cache_prompt".into(), json!(v));
        m
    })
}

/// `_primary_extra_body` (`memory/dream.py:2192-2204`).
pub fn primary_extra_body(cfg: &DreamConfig) -> Option<Map<String, Value>> {
    let mut body = cache_extra_body(cfg).unwrap_or_default();
    if let Some(effort) = cfg
        .extractor_reasoning_effort
        .as_deref()
        .filter(|e| !e.is_empty())
    {
        body.insert("reasoning_effort".into(), json!(effort));
    }
    (!body.is_empty()).then_some(body)
}

/// The key a dream's extract calls and health checks send the primary. An
/// empty value is no key.
///
/// No key for a primary without a URL and a model: its settings are not
/// complete, so no dream runs there. The rule sits here because a dream's
/// calls and checks all take the key from here (the checks through
/// [`check_key_with`]).
fn primary_key_with(cfg: &DreamConfig, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if !resolve_endpoints_with(cfg, env).has_primary() {
        return None;
    }
    env("PSEUDOLIFE_DREAM_API_KEY")
        .filter(|v| !v.is_empty())
        .or_else(|| cfg.extractor_api_key.clone())
        .filter(|v| !v.is_empty())
}

/// The key every health check of the primary sends: [`primary_key_with`],
/// and none in mode `fallback`, where no dream goes to the primary. Not a
/// rule of the key itself: the client the status builds must still know that
/// the primary has one (`Compat::may_be_older_shim`).
fn check_key_with(cfg: &DreamConfig, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if resolve_endpoints_with(cfg, env).mode == "fallback" {
        return None;
    }
    primary_key_with(cfg, env)
}

/// The address, model and key a dream's calls to the primary use, for a
/// caller outside the dream that asks the same provider (`memory_recall`'s
/// `llm` driver). None while no dream goes there: the settings are not
/// complete, or the mode is `fallback`.
pub(crate) fn dream_primary_with(
    cfg: &DreamConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<(String, String, Option<String>)> {
    let r = resolve_endpoints_with(cfg, env);
    if r.mode == "fallback" || !r.has_primary() {
        return None;
    }
    Some((r.primary_url?, r.primary_model?, primary_key_with(cfg, env)))
}

/// `build_extractor` (`memory/dream.py:2366-2395`) over a given environment.
pub fn build_extractor_with(cfg: &DreamConfig, env: &dyn Fn(&str) -> Option<String>) -> Extractor {
    let r = resolve_endpoints_with(cfg, env);
    let api_key = primary_key_with(cfg, env);
    if r.has_primary() {
        return Extractor::Compat(Box::new(
            Compat::new(
                r.primary_url.as_deref().unwrap_or(""),
                r.primary_model.as_deref().unwrap_or(""),
                api_key,
                r.max_tokens,
                r.timeout,
                primary_extra_body(cfg),
            )
            .knowing_keys(extractor_keys_with(cfg, env)),
        ));
    }
    Extractor::NoOp
}

pub fn build_extractor(cfg: &DreamConfig) -> Extractor {
    build_extractor_with(cfg, &process_env)
}

fn fallback_key_with(cfg: &DreamConfig, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if crate::mutants::active("mcp-dream-extractor-shared-key") {
        primary_key_with(cfg, env)
    } else {
        env("PSEUDOLIFE_DREAM_FALLBACK_API_KEY")
            .filter(|v| !v.is_empty())
            .or_else(|| cfg.fallback_api_key.clone())
    }
}

/// What a stall can say about the route without keeping the key.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct StallSettings {
    pub fallback_only: bool,
    pub keyed_model: bool,
}

/// The stall names the primary even when its failed probe selected a
/// fallback. Only forced fallback mode reports the fallback's settings.
pub(super) fn stall_settings(
    cfg: &DreamConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> StallSettings {
    let r = resolve_endpoints_with(cfg, env);
    let fallback_only = r.mode == "fallback";
    let (key, model) = if fallback_only {
        (fallback_key_with(cfg, env), r.fallback_model)
    } else {
        (primary_key_with(cfg, env), r.primary_model)
    };
    let keyed = set(&key)
        && model.as_deref().is_some_and(|m| {
            served::may_be_retired(m) || (r.mode == "auto" && served::is_successor(m))
        });
    StallSettings {
        fallback_only,
        keyed_model: keyed,
    }
}

fn fallback_extractor(
    cfg: &DreamConfig,
    r: &Endpoints,
    key: Option<String>,
    keys: Vec<String>,
) -> Extractor {
    Extractor::Compat(Box::new(
        Compat::new(
            r.fallback_url.as_deref().unwrap_or(""),
            r.fallback_model.as_deref().unwrap_or(""),
            key,
            r.max_tokens,
            r.timeout,
            cache_extra_body(cfg),
        )
        .knowing_keys(keys),
    ))
}

/// `build_extractor_with_fallback` (`memory/dream.py`): the extractor,
/// which endpoint it is (`primary` / `fallback`) and, in auto mode, the
/// failed primary probe. A fallback whose host does not resolve is never
/// dialled. `Err` is the ValueError for mode `fallback` with no fallback
/// endpoint.
pub async fn build_extractor_with_fallback_using(
    cfg: &DreamConfig,
    env: &(dyn Fn(&str) -> Option<String> + Sync),
    retry_delay: f64,
) -> Result<Built, String> {
    let r = resolve_endpoints_with(cfg, env);
    let keys = extractor_keys_with(cfg, env);
    let fallback_key = fallback_key_with(cfg, env);
    if let Some(e) = unbuildable_endpoints(&r) {
        return Err(e);
    }
    if r.mode == "fallback" {
        return Ok((
            fallback_extractor(cfg, &r, fallback_key, keys),
            "fallback",
            None,
        ));
    }
    if !r.has_fallback() || r.mode == "primary" {
        return Ok((build_extractor_with(cfg, env), "primary", None));
    }
    let cause = match r.primary_url.as_deref().filter(|u| !u.is_empty()) {
        // It may answer its check, but no dream can use it.
        Some(_) if !r.has_primary() => Some(ProbeCause::plain(
            "extractor_error",
            super::stall_text::cause::UNKNOWN,
            "no primary model".to_string(),
        )),
        Some(url) => {
            let key = check_key_with(cfg, env);
            probe_primary(url, retry_delay, key.as_deref(), &keys).await
        }
        None => Some(ProbeCause::plain(
            "extractor_error",
            super::stall_text::cause::UNKNOWN,
            "no primary endpoint".to_string(),
        )),
    };
    // An older Codex shim's `/health` tests its launch model. When that is
    // retired the daemon asks the shim for the successor, so that is what has
    // to answer, and what the record names when it does not.
    let primary = build_extractor_with(cfg, env);
    let cause = match (cause, primary.as_compat()) {
        (Some(cause), Some(primary)) => {
            match tests_a_retired_model(primary, &cause, retry_delay).await {
                Some(list) => match primary.answers(&list).await {
                    Answered::Yes => None,
                    Answered::No(cause) => Some(cause),
                },
                None => Some(cause),
            }
        }
        (cause, _) => cause,
    };
    let Some(cause) = cause else {
        return Ok((build_extractor_with(cfg, env), "primary", None));
    };
    let fallback_url = r.fallback_url.as_deref().unwrap_or("");
    let probe = PrimaryProbe {
        reason: cause.reason.to_string(),
        cause: cause.cause.to_string(),
        error: cause.error,
        detail: cause.detail,
        url: r
            .primary_url
            .as_deref()
            .and_then(super::stall_text::safe_url),
        fallback_resolves: url_resolves(fallback_url).await,
        shim_host: cause
            .provider
            .as_ref()
            .and_then(|_| shim_host(r.primary_url.as_deref())),
        provider: cause.provider,
        shim_user: cause.shim_user,
    };
    if !probe.fallback_resolves && r.has_primary() {
        // A fallback that cannot resolve is a misconfiguration, not a
        // transient fault: never dialled; the dream runs on the primary.
        // Only with a usable primary: without one no dream could run.
        static WARNED: std::sync::OnceLock<Mutex<std::collections::HashSet<String>>> =
            std::sync::OnceLock::new();
        let first = WARNED
            .get_or_init(|| Mutex::new(std::collections::HashSet::new()))
            .lock()
            .expect("fallback warned")
            .insert(fallback_url.to_string());
        if first {
            eprintln!(
                "dream primary extractor {} failed its probe ({}) and {}; dreams run on the primary",
                redact_url(r.primary_url.as_deref().unwrap_or("None")),
                probe.error,
                FALLBACK_UNRESOLVED.replacen(
                    "the dream fallback",
                    &format!("the fallback {}", redact_url(fallback_url)),
                    1
                )
            );
        }
        return Ok((build_extractor_with(cfg, env), "primary", Some(probe)));
    }
    eprintln!(
        "dream primary extractor {} unreachable — using fallback {}",
        redact_url(r.primary_url.as_deref().unwrap_or("None")),
        redact_url(r.fallback_url.as_deref().unwrap_or("None"))
    );
    Ok((
        fallback_extractor(cfg, &r, fallback_key, keys),
        "fallback",
        Some(probe),
    ))
}

/// The list of an older Codex shim whose failed probe says nothing about the
/// calls the daemon makes: it reports its CLI's own error for a retired
/// launch model. Any other failure (a sign-in it needs, no answer) fails
/// every model. The list is read now, and once more after `delay` when the
/// answer is unclear.
async fn tests_a_retired_model(primary: &Compat, cause: &ProbeCause, delay: f64) -> Option<Served> {
    use super::stall_text::cause::{CLI_ERROR, CODEX_REFUSED_SHIM_MODEL};
    let own_model = [CLI_ERROR, CODEX_REFUSED_SHIM_MODEL].contains(&cause.cause);
    if !own_model || !primary.may_be_older_shim() {
        return None;
    }
    let mut list = read_served(&primary.base_url).await;
    if let (None, Ok(delay)) = (&list, Duration::try_from_secs_f64(delay)) {
        tokio::time::sleep(delay).await;
        list = read_served(&primary.base_url).await;
    }
    list.filter(Served::launch_retired)
}

/// The error [`build_extractor_with_fallback`] returns for settings no
/// extractor can be built from (`extractor_mode` `fallback` with no
/// fallback endpoint), decided from the settings alone.
fn unbuildable_endpoints(r: &Endpoints) -> Option<String> {
    (r.mode == "fallback" && !r.has_fallback()).then(|| {
        "extractor_mode=fallback but no fallback endpoint is configured \
         (fallback_base_url/fallback_model)"
            .to_string()
    })
}

/// [`unbuildable_endpoints`] with the process environment: checked before a
/// dream takes the single flight, with no network work, so a misconfigured
/// run answers its error and never shows as running.
pub fn unbuildable(cfg: &DreamConfig) -> Option<String> {
    unbuildable_endpoints(&resolve_endpoints(cfg))
}

/// The auto-mode builder's failed primary probe (Python's
/// `extractor.primary_probe`): the dream-stall record names the primary's
/// own cause from it, not only the fallback's.
#[derive(Debug, Clone, PartialEq)]
pub struct PrimaryProbe {
    pub reason: String,
    /// The stall record's `cause` (`stall_text::cause`).
    pub cause: String,
    pub error: String,
    /// The answer's own error line, scrubbed.
    pub detail: Option<String>,
    /// The primary's URL as the stall line may show it.
    pub url: Option<String>,
    pub fallback_resolves: bool,
    /// A signed-out shim's provider and OS user (its `login_required`
    /// answer), for the signed-out notice.
    pub provider: Option<String>,
    pub shim_user: Option<String>,
    /// The primary shim's host when it runs on another machine than the
    /// daemon's (`_shim_host`).
    pub shim_host: Option<String>,
}

/// `loopback_host` (`memory/dream.py`): `localhost` or a loopback IP
/// literal, IPv4-mapped included.
fn loopback_host(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback(),
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// `_shim_host` (`memory/dream.py`): the primary shim's host when it runs
/// on another machine than the daemon's; `host.docker.internal` and
/// loopback are the daemon's own machine.
fn shim_host(primary_url: Option<&str>) -> Option<String> {
    let host = url_host(primary_url.unwrap_or(""))?;
    (host != "host.docker.internal" && !loopback_host(&host)).then_some(host)
}

/// `signed_out_probe` (`memory/dream.py`): after a primary dream no
/// auto-mode probe chose failed with `login_expired`, ask the primary's
/// `/health` once for the signed-out shim's provider and user.
pub async fn signed_out_probe(
    cfg: &DreamConfig,
    result: &Map<String, Value>,
) -> Option<PrimaryProbe> {
    signed_out_probe_with(cfg, result, &process_env).await
}

/// [`signed_out_probe`] over a given environment.
async fn signed_out_probe_with(
    cfg: &DreamConfig,
    result: &Map<String, Value>,
    env: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Option<PrimaryProbe> {
    // The tracker's failure rule: a held extraction (not a write hold), or
    // a run whose per-memory retry set aside every memory it pulled.
    let held = result
        .get("extractor_failed")
        .is_some_and(|v| v.as_bool().unwrap_or(false) || v.as_i64().is_some_and(|n| n != 0));
    let pulled = result.get("pulled").and_then(Value::as_i64).unwrap_or(0);
    let quarantined = result
        .get("quarantined")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let failed = if held {
        result.get("hold_phase").and_then(Value::as_str) != Some("write")
    } else {
        pulled > 0 && quarantined >= pulled
    };
    let reason = result
        .get("extractor_error")
        .and_then(Value::as_object)
        .and_then(|e| e.get("reason"))
        .and_then(Value::as_str);
    if !failed || reason != Some("login_expired") {
        return None;
    }
    let r = resolve_endpoints_with(cfg, env);
    let url = r.primary_url.as_deref().filter(|u| !u.is_empty())?;
    let keys = extractor_keys_with(cfg, env);
    let key = check_key_with(cfg, env);
    let cause = probe_endpoint_cause(url, 3.0, key.as_deref(), &keys).await?;
    let provider = cause.provider?;
    Some(PrimaryProbe {
        reason: cause.reason.to_string(),
        cause: cause.cause.to_string(),
        error: cause.error,
        detail: cause.detail,
        url: super::stall_text::safe_url(url),
        fallback_resolves: true,
        provider: Some(provider),
        shim_user: cause.shim_user,
        shim_host: shim_host(Some(url)),
    })
}

/// The extractor, which endpoint it is, and the failed primary probe that
/// chose it (auto mode only).
pub type Built = (Extractor, &'static str, Option<PrimaryProbe>);

pub async fn build_extractor_with_fallback(cfg: &DreamConfig) -> Result<Built, String> {
    build_extractor_with_fallback_using(cfg, &process_env, PROBE_RETRY_DELAY).await
}

// ---------------------------------------------------------------------------
// Probes
// ---------------------------------------------------------------------------

/// A plain `urllib.request.urlopen` GET: redirects followed. A URL with
/// userinfo fails as urllib fails it, without connecting.
async fn get(url: &str, timeout: f64) -> Result<(u16, Vec<u8>), Raised> {
    let (status, body, _) = get_keyed(url, timeout, None).await?;
    Ok((status, body?))
}

/// [`get`] sending `key` as the extract call does: the answer's status, its
/// body or why that could not be read, and whether the request that was
/// answered carried the key. The key goes to `url` alone. A redirect
/// answered to it is not followed: its address was written by a server that
/// had seen the key. The GET is made again from the start without the key,
/// redirects followed, as for an endpoint that has none.
async fn get_keyed(
    url: &str,
    timeout: f64,
    key: Option<&str>,
) -> Result<(u16, Result<Vec<u8>, Raised>, bool), Raised> {
    let started = Instant::now();
    let timeout = Duration::try_from_secs_f64(timeout)
        .map_err(|_| Raised::other("ValueError", "invalid timeout"))?;
    if let Some(refused) = userinfo_refusal(url) {
        return Err(refused);
    }
    if let Some(key) = key.filter(|k| !k.is_empty()) {
        let resp = http_client(timeout, false)?
            .get(url)
            .bearer_auth(key)
            .send()
            .await
            .map_err(|e| transport_failure(&e, Phase::Send))?;
        let redirected = matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308)
            && resp.headers().contains_key(reqwest::header::LOCATION);
        if !redirected {
            let status = resp.status().as_u16();
            return Ok((status, capped_body(resp, MAX_ANSWER_BODY).await, true));
        }
    }
    // Both requests share the one time limit.
    let left = timeout.saturating_sub(started.elapsed());
    let resp = http_client(left, true)?
        .get(url)
        .send()
        .await
        .map_err(|e| transport_failure(&e, Phase::Send))?;
    let status = resp.status().as_u16();
    Ok((status, capped_body(resp, MAX_ANSWER_BODY).await, false))
}

/// Whether the primary at `url` (`cfg`'s own) answers its health check:
/// [`probe_endpoint_cause`] is `None`. The check sends the primary's key, and
/// none in mode `fallback` ([`check_key_with`]). Only HTTP 200 counts.
pub async fn primary_answers(cfg: &DreamConfig, url: &str, timeout: f64) -> bool {
    primary_cause_with(cfg, url, timeout, &process_env)
        .await
        .is_none()
}

/// What that check found (`None`: it answers), over a given environment.
async fn primary_cause_with(
    cfg: &DreamConfig,
    url: &str,
    timeout: f64,
    env: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Option<ProbeCause> {
    let key = check_key_with(cfg, env);
    // The callers quote no line of the answer, so none is redacted.
    probe_endpoint_cause(url, timeout, key.as_deref(), &[]).await
}

/// `_HEALTH_STATUS_RE` (`memory/dream.py`): the `/health` status token a
/// probe may quote.
fn health_status_token(token: &str) -> bool {
    let mut chars = token.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && token.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c == '_')
}

/// `_probe_answer_cause` (`memory/dream.py`): `login_expired` for 401/403
/// or a shim's `"status": "login_required"`, else `extractor_error`; the
/// error names the path, the HTTP status and a status token of the fixed
/// shape, read from the first `_AUTH_BODY_PEEK` bytes of the answer; its
/// quoted line has the daemon's extractor `keys` redacted. `keyed`: the
/// request it answers carried the endpoint's key, so a 401/403 refuses it.
fn probe_answer_cause(
    path: &str,
    code: u16,
    body: &[u8],
    keyed: bool,
    keys: &[String],
) -> ProbeCause {
    let peek = &body[..body.len().min(4096)];
    let answer = crate::mcp::py_loads::loads(&String::from_utf8_lossy(peek));
    let obj = answer.as_ref().and_then(Value::as_object);
    let status = obj
        .and_then(|o| o.get("status")?.as_str().map(String::from))
        .filter(|s| health_status_token(s) && !super::stall_text::carries_key(s, keys));
    let error = match &status {
        Some(s) => format!("{path} HTTP {code} ({s})"),
        None => format!("{path} HTTP {code}"),
    };
    let login_required = status.as_deref() == Some("login_required");
    let provider = obj
        .filter(|_| login_required)
        .and_then(|o| o.get("provider")?.as_str())
        .filter(|p| matches!(*p, "claude" | "codex"))
        .map(String::from);
    let shim_user = obj
        .filter(|_| provider.is_some())
        .and_then(|o| o.get("user")?.as_str())
        .filter(|u| shim_user_shape(u) && !super::stall_text::carries_key(u, keys))
        .map(String::from);
    let login = matches!(code, 401 | 403) || login_required;
    use super::stall_text::cause as c;
    let cause = if login && provider.is_some() {
        c::SIGNED_OUT
    } else if login_required {
        // A shim's sign-in failure that named no CLI: its own login, not
        // the daemon's key.
        c::SIGNED_OUT
    } else if login && keyed {
        c::AUTH_REFUSED
    } else if login {
        // A bare 401/403 to a GET that carried no key: none is set, or the
        // check was redirected.
        c::PROBE_REFUSED
    } else if shim_model_refused(body) {
        c::CODEX_REFUSED_SHIM_MODEL
    } else if status.as_deref() == Some("cli_error") {
        c::CLI_ERROR
    } else {
        c::HTTP_ERROR
    };
    ProbeCause {
        reason: if login {
            "login_expired"
        } else {
            "extractor_error"
        },
        cause,
        error,
        detail: answer_detail(peek, keys),
        provider,
        shim_user,
    }
}

/// `_SHIM_USER_RE` (`memory/dream.py`): an OS user name's shape, a Windows
/// `DOMAIN\user` included.
fn shim_user_shape(user: &str) -> bool {
    // POSIX caps a user name at 32 characters.
    (1..=32).contains(&user.len())
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '\\' | '-'))
}

/// `ProbeCause` (`memory/dream.py`): a failed probe's reason and error,
/// with a signed-out shim's `provider` and `shim_user` when its answer was
/// `login_required` and of the fixed shapes.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeCause {
    pub reason: &'static str,
    /// The stall record's `cause` (`stall_text::cause`).
    pub cause: &'static str,
    pub error: String,
    /// The answer's own error line (a shim's CLI output), scrubbed.
    pub detail: Option<String>,
    pub provider: Option<String>,
    pub shim_user: Option<String>,
}

impl ProbeCause {
    fn plain(reason: &'static str, cause: &'static str, error: String) -> Self {
        ProbeCause {
            reason,
            cause,
            error,
            detail: None,
            provider: None,
            shim_user: None,
        }
    }
}

/// Where an endpoint's `/health` is: its base URL without a trailing `/v1`.
/// Not when that would name another host, or none: `http://v1` is a host
/// called `v1`.
fn health_root(base: &str) -> &str {
    match base.strip_suffix("/v1") {
        Some(root) if url_host(root) == url_host(base) => root,
        _ => base,
    }
}

/// `probe_endpoint_cause` (`memory/dream.py`): `None` when the endpoint is
/// alive, else the cause in the dream-stall vocabulary.
/// `GET {root}/health` (any trailing `/v1` stripped); a 404 there retries
/// `GET {base}/models`. Only HTTP 200 counts. `key` is this endpoint's own
/// key, sent as its extract calls send it ([`get_keyed`]); `keys` are only
/// redacted from a quoted answer.
pub async fn probe_endpoint_cause(
    base_url: &str,
    timeout: f64,
    key: Option<&str>,
    keys: &[String],
) -> Option<ProbeCause> {
    let base = base_url.trim_end_matches('/');
    let root = health_root(base);
    for (path, url) in [
        ("/health", format!("{root}/health")),
        ("/models", format!("{base}/models")),
    ] {
        // A refusal keeps its status when its body fails: the status is the
        // finding, the body only a hint.
        let answer = match get_keyed(&url, timeout, key).await {
            Ok((status, Err(raised), _)) if (200..300).contains(&status) => Err(raised),
            Ok((status, body, keyed)) => Ok((status, body.unwrap_or_default(), keyed)),
            Err(raised) => Err(raised),
        };
        match answer {
            Ok((200, ..)) => return None,
            Ok((status, ..)) if (200..300).contains(&status) => {
                return Some(ProbeCause::plain(
                    "extractor_error",
                    super::stall_text::cause::HTTP_ERROR,
                    format!("{path} HTTP {status}"),
                ));
            }
            Ok((404, ..)) if path == "/health" => continue,
            Ok((status, body, keyed)) => {
                return Some(probe_answer_cause(path, status, &body, keyed, keys));
            }
            Err(raised) => {
                let labelled = raised.label("probe", false);
                let (reason, error) = labelled.classify();
                return Some(ProbeCause::plain(reason, labelled.stall_cause(), error));
            }
        }
    }
    Some(ProbeCause::plain(
        "extractor_error",
        super::stall_text::cause::UNKNOWN,
        "no answer".into(),
    ))
}

/// `_probe_primary` (`memory/dream.py`): the primary's probe cause
/// (`None`: healthy), with one retry after the delay; it sends the primary's
/// `key`, and a quoted answer has the daemon's extractor `keys` redacted.
pub async fn probe_primary(
    url: &str,
    delay: f64,
    key: Option<&str>,
    keys: &[String],
) -> Option<ProbeCause> {
    probe_endpoint_cause(url, 3.0, key, keys).await?;
    if let Ok(d) = Duration::try_from_secs_f64(delay) {
        tokio::time::sleep(d).await;
    }
    probe_endpoint_cause(url, 3.0, key, keys).await
}

/// `FALLBACK_UNRESOLVED` (`memory/dream.py`).
pub const FALLBACK_UNRESOLVED: &str = "the dream fallback does not resolve from the daemon, \
     so it is never used and dreams fail whenever the primary is down: remove the fallback \
     (PSEUDOLIFE_DREAM_FALLBACK_BASE_URL/_MODEL, or the Console's Extractor panel) or start \
     the extractor it names";

/// `_RESOLVES_TTL` (`memory/dream.py`).
const RESOLVES_TTL: f64 = 60.0;

type ResolvesCache = Mutex<HashMap<String, (bool, Instant)>>;

fn resolves_cache() -> &'static ResolvesCache {
    static CACHE: std::sync::OnceLock<ResolvesCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `_url_resolves` (`memory/dream.py`): whether the URL's host resolves,
/// cached per host for a minute; any lookup failure counts as not
/// resolving, a URL with no host as resolving.
pub async fn url_resolves(url: &str) -> bool {
    let Some(host) = url_host(url) else {
        return true;
    };
    if proxied(url, &process_env) {
        return true;
    }
    if let Some((ok, at)) = resolves_cache().lock().expect("resolves cache").get(&host)
        && at.elapsed().as_secs_f64() < RESOLVES_TTL
    {
        return *ok;
    }
    let started = Instant::now();
    let ok = match tokio::net::lookup_host((host.as_str(), 0)).await {
        Ok(_) => true,
        Err(e) => !definitely_not_found(&e),
    };
    resolves_cache()
        .lock()
        .expect("resolves cache")
        .insert(host, (ok, started));
    ok
}

/// `_host_resolves`' definitive not-found (`memory/dream.py`):
/// `EAI_NONAME` / `EAI_NODATA`. Windows reports them as WSA codes
/// (`WSAHOST_NOT_FOUND`, `WSANO_DATA`); Unix std reports
/// `gai_strerror`'s text (glibc, musl, macOS wordings). Anything else is a
/// temporary failure that cannot be judged.
fn definitely_not_found(e: &std::io::Error) -> bool {
    if cfg!(windows) && matches!(e.raw_os_error(), Some(11001 | 11004)) {
        return true;
    }
    let text = e.to_string();
    [
        "Name or service not known",
        "No address associated with hostname",
        "Name does not resolve",
        "nodename nor servname provided",
    ]
    .iter()
    .any(|w| text.contains(w))
}

/// `_url_host` (`memory/dream.py`): the host this daemon's transport
/// dials, so the check never judges a name the transport would not look
/// up. Python's is `urlsplit().hostname`, the host urllib connects to;
/// here it is reqwest's parsed host (percent-decoded, IDNA-mapped), with
/// IPv6 brackets dropped. The two differ only where the transports do
/// (`http:///v1`, a percent-encoded or out-of-range-port URL).
fn url_host(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']');
    Some(host.to_lowercase()).filter(|h| !h.is_empty())
}

/// `_proxied` (`memory/dream.py`): a `<scheme>_proxy` or `all_proxy`
/// variable, either case, non-empty.
fn proxied(url: &str, env: &dyn Fn(&str) -> Option<String>) -> bool {
    let scheme = url.split_once("://").map(|(s, _)| s.to_lowercase());
    let mut names = Vec::new();
    if let Some(s) = scheme.filter(|s| !s.is_empty()) {
        names.push(format!("{s}_proxy"));
    }
    names.push("all_proxy".into());
    let set = |n: &str| env(n).is_some_and(|v| !v.is_empty());
    names.iter().any(|n| set(n) || set(&n.to_uppercase()))
}

/// `FALLBACK_UNRESOLVED_DIALLED` (`memory/dream.py`).
pub const FALLBACK_UNRESOLVED_DIALLED: &str = "the dream fallback does not resolve from the \
     daemon and dreams are sent to it, so they fail: start the extractor it names, or point \
     the fallback (PSEUDOLIFE_DREAM_FALLBACK_BASE_URL/_MODEL, or the Console's Extractor panel) \
     at one that runs";

/// `fallback_warning` (`memory/dream.py`): the text for a configured
/// fallback that does not resolve, by what the mode does with it.
pub async fn fallback_warning(r: &Endpoints) -> Option<&'static str> {
    if !r.has_fallback() || r.mode == "primary" {
        return None;
    }
    if url_resolves(r.fallback_url.as_deref().unwrap_or("")).await {
        return None;
    }
    Some(fallback_warning_text(&r.mode, r.has_primary()))
}

fn fallback_warning_text(mode: &str, primary_usable: bool) -> &'static str {
    if mode == "auto" && primary_usable {
        FALLBACK_UNRESOLVED
    } else {
        FALLBACK_UNRESOLVED_DIALLED
    }
}

/// The endpoint's list, from memory while that is fresh.
async fn fetch_served(base_url: &str) -> Served {
    match served::known(base_url) {
        Some(served) => served,
        None => read_served(base_url).await.unwrap_or_default(),
    }
}

/// `GET {base_url}/models` now, without a key, also when the endpoint has one
/// (`Compat::may_be_older_shim`). `None` when the answer is unclear, a broken
/// one included; a server that has no such page has an empty list.
async fn read_served(base_url: &str) -> Option<Served> {
    let asked = Instant::now();
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let list = match get(&url, 1.5).await {
        Ok((status, body)) if (200..300).contains(&status) => Served::read(&body),
        Ok((404 | 405 | 501, _)) => Some(Served::default()),
        _ => None,
    };
    let ttl = Duration::from_secs_f64(SERVED_MODEL_TTL);
    served::remember(base_url, list, asked, ttl)
}

/// `data.get("data") or []`, then the first entry's truthy `id` as `str()`.
pub(super) fn served_id(body: &[u8]) -> Option<String> {
    let data = crate::mcp::py_loads::loads(&String::from_utf8_lossy(body))?;
    let entries = data.as_object()?.get("data").filter(|v| truthy(v))?;
    let first = match entries {
        Value::Array(items) => items.first()?,
        _ => return None,
    };
    let id = first.as_object()?.get("id").filter(|v| truthy(v))?;
    Some(py_str(id))
}

/// `_status_extractor_fields` (`memory/dream.py:2250-2275`), in its key order.
pub async fn status_extractor_fields(
    cfg: &DreamConfig,
    last_dream_extractor: Option<&Value>,
) -> Map<String, Value> {
    status_extractor_fields_with(cfg, last_dream_extractor, &process_env).await
}

/// [`status_extractor_fields`] over a given environment.
async fn status_extractor_fields_with(
    cfg: &DreamConfig,
    last_dream_extractor: Option<&Value>,
    env: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Map<String, Value> {
    let r = resolve_endpoints_with(cfg, env);
    let has_fallback = r.has_fallback();
    let primary = build_extractor_with(cfg, env);
    let (served, note) = match (primary.as_compat(), &r.primary_model) {
        // An alias or a retired id: the names a shim is set up with. For
        // any other the endpoint is not asked, and what a call already
        // learned of it is told.
        (Some(primary), Some(model)) => {
            let served = primary.told_by(match served::may_be_retired(model) {
                true => fetch_served(&primary.base_url).await,
                false => served::known(&primary.base_url).unwrap_or_default(),
            });
            let note = served.note(model);
            let alias = ALIAS_MODEL_NAMES.contains(&model.as_str());
            (served.first.filter(|_| alias), note)
        }
        _ => (None, None),
    };
    let mut m = Map::new();
    m.insert("extractor_mode".into(), json!(r.mode));
    m.insert("primary_url".into(), json!(r.primary_url));
    m.insert("primary_model".into(), json!(r.primary_model));
    m.insert("primary_model_served".into(), json!(served));
    // Only when the endpoint serves another model than the one set.
    if let Some(note) = note {
        m.insert("primary_model_note".into(), note);
    }
    m.insert(
        "fallback_url".into(),
        json!(if has_fallback {
            r.fallback_url.clone()
        } else {
            None
        }),
    );
    m.insert(
        "fallback_model".into(),
        json!(if has_fallback {
            r.fallback_model.clone()
        } else {
            None
        }),
    );
    m.insert("fallback_warning".into(), json!(fallback_warning(&r).await));
    m.insert("extractor_source".into(), json!(cfg.extractor_source));
    m.insert("model_override".into(), json!(cfg.extractor_model_override));
    m.insert(
        "reasoning_effort".into(),
        json!(
            cfg.extractor_reasoning_effort
                .as_deref()
                .filter(|e| !e.is_empty())
        ),
    );
    use super::stall_text::cause;
    let healthy = match r.primary_url.as_deref() {
        Some(_) if has_fallback && crate::mutants::active("mcp-dream-status-no-probe") => {
            Some(true)
        }
        // In auto mode a primary without a model serves no dream, whatever
        // its check answers: the fallback does.
        Some(url) if has_fallback && !url.is_empty() && r.mode == "auto" && !r.has_primary() => {
            Some(false)
        }
        Some(url) if has_fallback && !url.is_empty() => {
            match primary_cause_with(cfg, url, 2.0, env).await {
                None => Some(true),
                // The status makes no model call: what the last one said, or
                // not known yet.
                Some(cause) => match primary.as_compat() {
                    Some(primary)
                        if [cause::CLI_ERROR, cause::CODEX_REFUSED_SHIM_MODEL]
                            .contains(&cause.cause)
                            && primary.told_by(fetch_served(url).await).launch_retired() =>
                    {
                        let said = served::answered(&primary.base_url, &primary.model);
                        said.map(|said| said == Answered::Yes)
                    }
                    _ => Some(false),
                },
            }
        }
        _ => None,
    };
    m.insert("primary_healthy".into(), json!(healthy));
    m.insert("last_dream_extractor".into(), json!(last_dream_extractor));
    m
}

#[path = "extractor_check.rs"]
pub mod check;

#[cfg(test)]
#[path = "older_shim_tests.rs"]
mod older_shim_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[tokio::test]
    async fn answers_are_read_whole_up_to_the_cap_and_refused_past_it() {
        let answer = |n: usize| reqwest::Response::from(axum::http::Response::new(vec![b'x'; n]));
        assert_eq!(
            capped_body(answer(1024), 1024).await.ok().map(|b| b.len()),
            Some(1024)
        );
        let Err(refused) = capped_body(answer(1025), 1024).await else {
            panic!("a body past the cap was read");
        };
        assert_eq!(refused.cause, Cause::Other("ValueError".into()));
        assert!(
            refused.text.contains("exceeds 1024 bytes"),
            "{}",
            refused.text
        );
        // The cap leaves room for any real answer, a large /models listing included.
        const { assert!(MAX_ANSWER_BODY >= 16 * 1024 * 1024) };
    }

    #[test]
    fn deeply_nested_replies_neither_recurse_unbounded_nor_read_as_expecting_value() {
        // A hostile or broken model reply nested far past the cap must not
        // overflow the stack; CPython stops it with a RecursionError, which
        // is not "Expecting value".
        // CPython 3.11: json.loads of each raises a bare RecursionError
        // (no context), so classify_extractor_error names RecursionError.
        for open in ["[", "{\"k\":", "[1, ["] {
            let text = open.repeat(100_000);
            assert_eq!(json_error_kind(&text), JsonFail::Recursion);
            assert_eq!(
                loads(&text).err().map(|r| r.cause),
                Some(Cause::Other("RecursionError".into()))
            );
        }
        assert_eq!(json_error_kind(&"[".repeat(10)), JsonFail::ExpectingValue);
        // A syntax error before the nesting gets deep is found first.
        assert_eq!(
            json_error_kind(&format!("[1 2, {}", "[".repeat(5000))),
            JsonFail::Decode
        );
    }

    #[test]
    fn json_errors_classify_like_the_c_scanner() {
        // CPython 3.11: `json.loads(s)` and whether the error's context is
        // a StopIteration ("Expecting value").
        let value = [
            "not json at all",
            "nope",
            "[nope]",
            "[1,]",
            "{\"a\": }",
            "",
            "  ",
            "-",
            "-x",
            "tru",
            "-Inf",
            "[",
            "{\"claims\": [}",
            "x",
            "]",
            ".5",
        ];
        let other = [
            "{\"a\" 1}",
            "{a:1}",
            "null x",
            "\"abc",
            "[1 2]",
            "1e",
            "01",
            "{",
            "\u{feff}{}",
            "1.",
        ];
        for s in value {
            assert_eq!(json_error_kind(s), JsonFail::ExpectingValue, "{s:?}");
        }
        for s in other {
            assert_eq!(json_error_kind(s), JsonFail::Decode, "{s:?}");
        }
    }

    const GOLDEN: &str = include_str!("../../harness/goldens/dream-extractor.json");

    fn golden() -> Value {
        serde_json::from_str(GOLDEN).expect("golden file")
    }

    fn ctor(name: &str, base: &str) -> Compat {
        match name {
            "primary" => {
                let mut extra = Map::new();
                extra.insert("cache_prompt".into(), json!(false));
                extra.insert("reasoning_effort".into(), json!("high"));
                Compat::new(base, "qwen-27b", Some("k".into()), 2048, 30.0, Some(extra))
            }
            _ => Compat::new(base, "m", None, 7, 30.0, None),
        }
    }

    #[test]
    fn request_bodies_match_python_byte_for_byte() {
        let g = golden();
        let texts: Vec<String> = [
            "we moved the deploy target to prod-eu",
            "",
            "caf\u{e9} \u{2014} \u{fc}n\u{ef}code \u{1F600} \"q\" \\ tab\t",
            "line\nbreak\u{7f}",
        ]
        .map(String::from)
        .to_vec();
        let vocab: Vec<String> = (0..65).map(|i| format!("entity-{i}.attr-{i}")).collect();
        let known = vec![
            (
                "deploy target".to_string(),
                "environment".to_string(),
                "prod-eu".to_string(),
            ),
            ("u".to_string(), "a".to_string(), "v\u{e9}".to_string()),
        ];
        let members = [
            HintSlot {
                entity: "user".into(),
                attribute: "bikes owned".into(),
                members: vec!["gravel bike".into(), "caf\u{e9} racer".into()],
                total: 2,
            },
            HintSlot {
                entity: "user".into(),
                attribute: "board games".into(),
                members: vec!["Catan".into()],
                total: 47,
            },
        ];
        let relations = vec![
            ("depends-on".to_string(), "src needs dst".to_string()),
            ("uses".to_string(), "src makes use of dst".to_string()),
        ];
        let cases = g["bodies"].as_array().unwrap();
        assert_eq!(cases.len(), 9);
        for case in cases {
            let ex = ctor(case["ctor"].as_str().unwrap(), "http://127.0.0.1:1/v1");
            let body = match case["method"].as_str().unwrap() {
                "extract" => ex.extract_body(&texts, &vocab, Some(&known), &[]),
                "extract_no_hints" => ex.extract_body(&texts, &[], None, &[]),
                // #2352 step 3: the members hint after the vocab and facts
                // hints, one slot whole and one partial.
                "extract_members" => ex.extract_body(&texts, &vocab, Some(&known), &members),
                "events" => ex.events_body(&texts),
                _ => ex.relations_body(&texts, &relations),
            };
            assert_eq!(
                body.as_deref(),
                case["body"].as_str(),
                "{} {}",
                case["ctor"],
                case["method"]
            );
        }
        let ex = ctor("plain", "http://h");
        assert_eq!(ex.extract_body(&[String::new()], &[], None, &[]), None);
    }

    /// One fixed reply per connection, as the oracle's endpoint answered.
    fn serve(status: u16, body: Vec<u8>, headers: Vec<(String, String)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .map_or(0, |v| v.trim().parse().unwrap_or(0));
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let mut head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in &headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&body);
            }
        });
        format!("http://127.0.0.1:{port}/v1")
    }

    #[tokio::test]
    async fn replies_parse_and_fail_as_python() {
        let g = golden();
        let notes: Vec<String> = ["n1", "n2", "n3"].map(String::from).to_vec();
        for case in g["replies"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let body: Vec<u8> = case["body"]
                .as_str()
                .unwrap()
                .chars()
                .map(|c| c as u32 as u8)
                .collect();
            let headers = case["headers"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect();
            let base = serve(case["status"].as_u64().unwrap() as u16, body, headers);
            let ex = ctor("primary", &base);
            let got: Result<Vec<Value>, ExtractFailure> = match case["method"].as_str().unwrap() {
                "extract" => ex
                    .extract(&notes, &[], None, &[])
                    .await
                    .map(|v| v.iter().map(Extracted::to_json).collect()),
                "events" => ex
                    .extract_events(&notes)
                    .await
                    .map(|v| v.iter().map(Event::to_json).collect()),
                _ => ex
                    .extract_relations(&notes[..2], &[("uses".into(), "u".into())])
                    .await
                    .map(|v| v.iter().map(RelationClaim::to_json).collect()),
            };
            match (&case["ok"], got) {
                (Value::String(want), Ok(items)) => {
                    assert_eq!(&pyjson::dumps(&Value::Array(items)), want, "{name}");
                }
                (Value::Null, Err(ExtractFailure::Extractor(e))) => {
                    let (reason, error) = e.classify();
                    assert_eq!(
                        json!([reason, error]),
                        case["error"],
                        "{name}: {}",
                        e.message
                    );
                }
                (_, other) => panic!("{name}: {other:?}"),
            }
        }
    }

    /// A raw HTTP answer (`HTTP/1.1 {status_line}`), its Content-Length
    /// declared as `length` (default: the body's).
    fn raw_response(
        status_line: &str,
        body: &[u8],
        headers: &[(&str, &str)],
        length: Option<usize>,
    ) -> Vec<u8> {
        let mut head = format!(
            "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n",
            length.unwrap_or(body.len())
        );
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// Reads each request whole, then writes `raw` and closes, or (for an
    /// empty `raw`) closes without answering.
    fn serve_raw(raw: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 65536];
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .map_or(0, |v| v.trim().parse().unwrap_or(0));
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                if !raw.is_empty() {
                    let _ = s.write_all(&raw);
                }
            }
        });
        format!("http://127.0.0.1:{port}/v1")
    }

    fn envelope(content: &str) -> Vec<u8> {
        pyjson::dumps(&json!({"choices": [{"message": {"content": content}}]})).into_bytes()
    }

    async fn classify_at(base: &str) -> Result<Vec<Extracted>, (String, String)> {
        let notes: Vec<String> = ["n1", "n2", "n3"].map(String::from).to_vec();
        ctor("primary", base)
            .extract(&notes, &[], None, &[])
            .await
            .map_err(|e| {
                let (r, e) = classify_failure(&e);
                (r.to_string(), e)
            })
    }

    #[tokio::test]
    async fn transport_failures_classify_as_python() {
        // Expected: CPython 3.11, OpenAICompatExtractor.extract against the
        // same raw answers, then classify_extractor_error.
        let mut far = vec![b'x'; 5000];
        far.extend_from_slice(b" please log in again");
        let mut near = b"please log in again".to_vec();
        near.extend(vec![b'x'; 9000]);
        let cases: Vec<(&str, Vec<u8>, (&str, &str))> = vec![
            (
                "reason_login",
                raw_response("500 Login Required", b"{}", &[], None),
                ("login_expired", "HTTP 500"),
            ),
            (
                "reason_plain",
                raw_response("500 Internal Server Error", b"{}", &[], None),
                ("extractor_error", "HTTP 500"),
            ),
            (
                "reason_empty",
                raw_response("500 ", b"{}", &[], None),
                ("extractor_error", "HTTP 500"),
            ),
            (
                "redirect_oauth",
                raw_response(
                    "302 Found",
                    b"",
                    &[("Location", "http://elsewhere.example/oauth/authorize")],
                    None,
                ),
                ("login_expired", "HTTP 302"),
            ),
            (
                "redirect_relative",
                raw_response("302 Found", b"", &[("Location", "/v1/next")], None),
                ("extractor_error", "HTTP 302"),
            ),
            (
                "redirect_nolocation",
                raw_response("302 Found", b"", &[], None),
                ("extractor_error", "HTTP 302"),
            ),
            (
                "redirect_scheme",
                raw_response(
                    "307 Temporary Redirect",
                    b"",
                    &[("Location", "javascript:login()")],
                    None,
                ),
                ("login_expired", "HTTP 307"),
            ),
            (
                "redirect_300",
                raw_response(
                    "300 Multiple Choices",
                    b"",
                    &[("Location", "/oauth/x")],
                    None,
                ),
                ("extractor_error", "HTTP 300"),
            ),
            // Only the first 4,096 bytes of an error body are read.
            (
                "body_auth_far",
                raw_response("500 Internal Server Error", &far, &[], None),
                ("extractor_error", "HTTP 500"),
            ),
            (
                "body_auth_near",
                raw_response("500 Internal Server Error", &near, &[], None),
                ("login_expired", "HTTP 500"),
            ),
            (
                "close_no_response",
                Vec::new(),
                ("extractor_unreachable", "unreachable (RemoteDisconnected)"),
            ),
            (
                "incomplete_body",
                raw_response("200 OK", b"{\"choices\": [", &[], Some(200)),
                ("extractor_error", "IncompleteRead"),
            ),
            (
                "deep",
                raw_response(
                    "200 OK",
                    &envelope(&format!("{{\"claims\": {}", "[".repeat(100_000))),
                    &[],
                    None,
                ),
                ("extractor_error", "RecursionError"),
            ),
        ];
        for (name, raw, (reason, error)) in cases {
            let base = serve_raw(raw);
            let got = classify_at(&base).await;
            assert_eq!(
                got.err(),
                Some((reason.to_string(), error.to_string())),
                "{name}"
            );
        }
        // A port nothing listens on, a name that does not resolve, and URLs
        // with userinfo, which urllib never connects with.
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = dead.local_addr().unwrap().port();
        drop(dead);
        let urls = [
            (
                format!("http://127.0.0.1:{port}/v1"),
                ("extractor_unreachable", "connection refused"),
            ),
            (
                "http://dns-box.invalid/v1".to_string(),
                ("extractor_unreachable", "unreachable (gaierror)"),
            ),
            (
                format!("http://user:pass@127.0.0.1:{port}/v1"),
                ("extractor_unreachable", "unreachable (gaierror)"),
            ),
            (
                "http://user:pass@127.0.0.1/v1".to_string(),
                ("extractor_error", "ValueError"),
            ),
            (
                "http://user:login@127.0.0.1/v1".to_string(),
                ("login_expired", "ValueError"),
            ),
            (
                format!("http://user@127.0.0.1:{port}/v1"),
                ("extractor_unreachable", "unreachable (gaierror)"),
            ),
        ];
        for (url, (reason, error)) in urls {
            let got = classify_at(&url).await;
            assert_eq!(
                got.err(),
                Some((reason.to_string(), error.to_string())),
                "{url}"
            );
        }
    }

    #[tokio::test]
    async fn userinfo_never_reaches_a_message_or_debug() {
        let ex = Compat::new(
            "http://user:s3cret@127.0.0.1/v1",
            "m",
            Some("sk-live".into()),
            7,
            5.0,
            None,
        );
        let debug = format!("{ex:?}");
        assert!(
            !debug.contains("s3cret") && !debug.contains("sk-live"),
            "{debug}"
        );
        let notes = vec!["n1".to_string()];
        let err = ex.extract(&notes, &[], None, &[]).await.unwrap_err();
        let shown = format!(
            "{err:?} {}",
            match &err {
                ExtractFailure::Extractor(e) => e.to_string(),
                ExtractFailure::Uncaught(u) => u.message.clone(),
            }
        );
        assert!(!shown.contains("s3cret"), "{shown}");
        assert_eq!(
            redact_url("https://a:b@h:1/v1?x"),
            "https://<redacted>@h:1/v1?x"
        );
        assert_eq!(redact_url("http://h/v1"), "http://h/v1");
    }

    #[test]
    fn io_errors_take_python_class_names() {
        use std::io::{Error, ErrorKind as K};
        let named = |k: K| io_failure(&Error::from(k), false).cause;
        assert_eq!(named(K::ConnectionRefused), Cause::Refused);
        assert_eq!(named(K::TimedOut), Cause::Timeout);
        for (k, name) in [
            (K::ConnectionReset, "ConnectionResetError"),
            (K::ConnectionAborted, "ConnectionAbortedError"),
            (K::BrokenPipe, "BrokenPipeError"),
            (K::PermissionDenied, "PermissionError"),
            (K::AddrNotAvailable, "OSError"),
        ] {
            assert_eq!(named(k), Cause::Unreachable(name.into()), "{k:?}");
        }
    }

    #[tokio::test]
    async fn lone_surrogates_in_replies_parse_as_python() {
        // CPython 3.11: a lone surrogate in an unwritten field consolidates;
        // in a coerced list value, str() escapes it.
        let lone = |s: u32| {
            char::from_u32(crate::mcp::py_loads::LONE_SURROGATE_BASE + s - 0xD800).unwrap()
        };
        let reply = |claims: &str| raw_response("200 OK", &envelope(claims), &[], None);
        let base = serve_raw(reply(
            r#"{"claims": [{"entity": "E", "attribute": "a", "value": "v", "quote": "q\ud83d", "source": 1}]}"#,
        ));
        let got = classify_at(&base).await.unwrap();
        let Extracted::Claim(c) = &got[0] else {
            panic!("{got:?}")
        };
        assert_eq!(
            c.quote.as_deref(),
            Some(format!("q{}", lone(0xd83d)).as_str())
        );
        assert_eq!(unencodable(&[&c.value, &c.entity]), None);
        assert!(unencodable(&[c.quote.as_deref().unwrap()]).is_some());
        let base = serve_raw(reply(
            r#"{"claims": [{"entity": "E", "attribute": "a", "value": ["\ud83d", "a'"], "source": 1}]}"#,
        ));
        let got = classify_at(&base).await.unwrap();
        assert_eq!(
            pyjson::dumps(&Value::Array(got.iter().map(Extracted::to_json).collect())),
            r#"[{"entity": "E", "attribute": "a", "value": "['\\ud83d', \"a'\"]", "confidence": 0.7, "origin": "agent", "value_coerced": true, "source": 0}]"#
        );
    }

    fn config_from(v: &Value) -> DreamConfig {
        let mut c = DreamConfig::default();
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(String::from);
        if let Some(x) = s("extractor_source") {
            c.extractor_source = x;
        }
        if let Some(x) = s("extractor_mode") {
            c.extractor_mode = x;
        }
        c.extractor_base_url = s("extractor_base_url");
        c.extractor_model = s("extractor_model");
        c.fallback_base_url = s("fallback_base_url");
        c.fallback_model = s("fallback_model");
        c.extractor_model_override = s("extractor_model_override");
        c.extractor_api_key = s("extractor_api_key");
        c.fallback_api_key = s("fallback_api_key");
        c.extractor_reasoning_effort = s("extractor_reasoning_effort");
        if let Some(x) = v.get("extractor_max_tokens").and_then(Value::as_i64) {
            c.extractor_max_tokens = x;
        }
        if let Some(x) = v.get("extractor_timeout_seconds").and_then(Value::as_f64) {
            c.extractor_timeout_seconds = x;
        }
        if let Some(x) = v.get("extractor_cache_prompt") {
            c.extractor_cache_prompt = x.as_bool();
        }
        c
    }

    #[tokio::test]
    async fn endpoints_and_builders_match_python() {
        let g = golden();
        for case in g["endpoints"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let cfg = config_from(&case["config"]);
            let env_map = case["env"].as_object().unwrap().clone();
            let env = move |k: &str| env_map.get(k).and_then(Value::as_str).map(String::from);
            let r = resolve_endpoints_with(&cfg, &env);
            let want = &case["resolved"];
            assert_eq!(json!(r.mode), want["mode"], "{name}");
            assert_eq!(json!(r.primary_url), want["primary_url"], "{name}");
            assert_eq!(json!(r.primary_model), want["primary_model"], "{name}");
            assert_eq!(json!(r.fallback_url), want["fallback_url"], "{name}");
            assert_eq!(json!(r.fallback_model), want["fallback_model"], "{name}");
            assert_eq!(json!(r.max_tokens), want["max_tokens"], "{name}");
            assert_eq!(r.timeout, want["timeout"].as_f64().unwrap(), "{name}");
            let built = build_extractor_with_fallback_using(&cfg, &env, 0.0).await;
            let want = &case["built"];
            match built {
                Err(e) => assert_eq!(json!(e), want["error"], "{name}"),
                Ok((Extractor::NoOp, which, _)) => {
                    assert_eq!(want["kind"], "noop", "{name}");
                    assert_eq!(json!(which), want["which"], "{name}");
                }
                Ok((Extractor::Compat(c), which, _)) => {
                    assert_eq!(want["kind"], "compat", "{name}");
                    assert_eq!(json!(which), want["which"], "{name}");
                    assert_eq!(json!(c.base_url), want["base_url"], "{name}");
                    assert_eq!(json!(c.model), want["model"], "{name}");
                    assert_eq!(json!(c.api_key), want["api_key"], "{name}");
                    assert_eq!(json!(c.max_tokens), want["max_tokens"], "{name}");
                    assert_eq!(c.timeout, want["timeout"].as_f64().unwrap(), "{name}");
                    assert_eq!(
                        Value::Object(c.extra_body.clone()),
                        want["extra_body"],
                        "{name}"
                    );
                }
            }
        }
    }

    /// `_probe_answer_cause` (`tests/test_extractor_fallback.py`'s probe
    /// cases): only a status token of the fixed shape is quoted, and only
    /// 401/403 or `login_required` reads as a sign-in failure.
    #[test]
    fn probe_answer_cause_matches_python() {
        let pair = |path: &str, code: u16, body: &[u8]| {
            let c = probe_answer_cause(path, code, body, false, &[]);
            (c.reason, c.error)
        };
        let signed_out = br#"{"status": "login_required", "detail": "OAuth session expired"}"#;
        assert_eq!(
            pair("/health", 503, signed_out),
            ("login_expired", "/health HTTP 503 (login_required)".into())
        );
        let other = br#"{"status": "cli_error", "detail": "/home/someone/secret"}"#;
        assert_eq!(
            pair("/health", 503, other),
            ("extractor_error", "/health HTTP 503 (cli_error)".into())
        );
        for body in [
            &br#"{"status": "Bearer abc.def", "detail": "x"}"#[..],
            b"not json at all",
            br#"{"detail": "OAuth session expired"}"#,
        ] {
            assert_eq!(
                pair("/health", 503, body),
                ("extractor_error", "/health HTTP 503".into())
            );
        }
        assert_eq!(
            pair("/models", 401, b"{}"),
            ("login_expired", "/models HTTP 401".into())
        );
        assert!(health_status_token("login_required"));
        assert_eq!(pair("/health", 503, &[b'x'; 5000]).1, "/health HTTP 503");
        assert!(!health_status_token("_x"));
        assert!(!health_status_token(""));
        assert!(!health_status_token(&"a".repeat(33)));
        assert!(health_status_token(&"a".repeat(32)));
    }

    /// The signed-out shim's identity (`test_extractor_fallback.py`'s
    /// identity cases): only for `login_required`, only of the fixed shapes.
    #[test]
    fn probe_answer_identity_matches_python() {
        let id = |body: &str| {
            let c = probe_answer_cause("/health", 503, body.as_bytes(), false, &[]);
            (c.provider, c.shim_user)
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            id(r#"{"status": "login_required", "provider": "claude", "user": "svc-user"}"#),
            (some("claude"), some("svc-user"))
        );
        assert_eq!(
            id(r#"{"status": "cli_error", "provider": "claude", "user": "svc"}"#),
            (None, None)
        );
        assert_eq!(
            id(r#"{"status": "login_required", "provider": "other", "user": "svc"}"#),
            (None, None)
        );
        for (user, kept) in [
            // JSON `DOMAIN\\alice` is the user DOMAIN\alice.
            (r"DOMAIN\\alice", some(r"DOMAIN\alice")),
            ("a b", None),
            (&*"x".repeat(33), None),
            (&*"x".repeat(32), some(&"x".repeat(32))),
            ("", None),
        ] {
            let body =
                format!(r#"{{"status": "login_required", "provider": "codex", "user": "{user}"}}"#);
            assert_eq!(id(&body), (some("codex"), kept), "{user}");
        }
    }

    /// `_shim_host` and `loopback_host` (`test_extractor_fallback.py`'s
    /// shim-host cases): the daemon's own machine is no named host.
    #[test]
    fn shim_host_matches_python() {
        for (url, host) in [
            ("http://host.docker.internal:8082/v1", None),
            ("http://127.0.0.1:8082/v1", None),
            ("http://localhost:8082/v1", None),
            ("http://[::1]:8082/v1", None),
            ("http://[::ffff:127.0.0.1]:8082/v1", None),
            ("http://gpu-box.example:8082/v1", Some("gpu-box.example")),
            ("http://127.example.com:8082/v1", Some("127.example.com")),
        ] {
            assert_eq!(shim_host(Some(url)).as_deref(), host, "{url}");
        }
        assert_eq!(shim_host(None), None);
    }

    /// `_url_host`, `_proxied` and the warning wording
    /// (`tests/test_extractor_fallback.py`'s review-fix cases).
    #[test]
    fn fallback_resolution_helpers_match_python() {
        for (url, host) in [
            (
                "http://pseudolife-extractor:8081/v1",
                Some("pseudolife-extractor"),
            ),
            ("http://User:Pass@Host.Example:1/v1", Some("host.example")),
            ("http://[::1]:8/v1", Some("::1")),
            // Codex review of ef2c6389: the transport decodes this host
            // and reaches it, so the check must judge the decoded name.
            ("http://127%2e0%2e0%2e1:8081/v1", Some("127.0.0.1")),
            // Where reqwest's parse differs from urlsplit, the check
            // follows the transport that will dial it.
            ("http:///v1", Some("v1")),
            ("http://h:99999/v1", None),
            ("pseudolife-extractor:8081", None),
        ] {
            assert_eq!(url_host(url).as_deref(), host, "{url}");
        }
        let env_with = |var: &'static str| {
            move |n: &str| (n == var).then(|| "http://proxy.example:3128".to_string())
        };
        for var in ["HTTP_PROXY", "http_proxy", "ALL_PROXY"] {
            assert!(proxied("http://f:1/v1", &env_with(var)), "{var}");
        }
        assert!(!proxied("http://f:1/v1", &env_with("HTTPS_PROXY")));
        assert!(!proxied("http://f:1/v1", &|_: &str| Some(String::new())));
        assert_eq!(fallback_warning_text("auto", true), FALLBACK_UNRESOLVED);
        assert_eq!(
            fallback_warning_text("auto", false),
            FALLBACK_UNRESOLVED_DIALLED
        );
        assert_eq!(
            fallback_warning_text("fallback", true),
            FALLBACK_UNRESOLVED_DIALLED
        );
        let refused = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        assert!(!definitely_not_found(&refused));
        if cfg!(windows) {
            assert!(definitely_not_found(&std::io::Error::from_raw_os_error(
                11001
            )));
        }
    }

    #[test]
    fn python_coercions() {
        assert_eq!(py_float_str(" 1_0 "), Some(10.0));
        assert_eq!(py_float_str("1__0"), None);
        assert_eq!(py_float_str("-inf"), Some(f64::NEG_INFINITY));
        assert!(py_float_str("NaN").unwrap().is_nan());
        assert_eq!(py_float_str("1e"), None);
        assert_eq!(py_float_str("--1"), None);
        assert_eq!(py_int_str(" +7 "), Some(7));
        assert_eq!(py_int_str("1.0"), None);
        assert_eq!(py_int_str("_1"), None);
        assert_eq!(clamp01(f64::NAN), 1.0);
        assert_eq!(clamp01(-0.0).to_bits(), 0.0f64.to_bits());
        assert!(strptime_ymd("2024-02-29"));
        assert!(!strptime_ymd("2023-02-29"));
        assert!(strptime_ymd("2023-1- 9"));
        assert!(!strptime_ymd("2023-13-01"));
        let inf = crate::mcp::py_loads::loads("[Infinity, -Infinity, NaN, 1e400]").unwrap();
        assert_eq!(py_str(&inf), "[inf, -inf, nan, inf]");
    }

    #[test]
    fn unicode_digits_fold_as_python() {
        // CPython 3.11 `float(s)`, `int(s)` and `datetime.strptime(s, "%Y-%m-%d")`.
        let nan = f64::NAN;
        let inf = f64::INFINITY;
        let floats: [(&str, Option<f64>); 35] = [
            ("\u{661}\u{667}", Some(17.0_f64)),
            ("\u{661}\u{667}.\u{665}", Some(17.5_f64)),
            ("\u{1c}1", None),
            ("1\u{1c}", None),
            ("\u{a0}1\u{a0}", Some(1.0_f64)),
            ("\u{2002}1", Some(1.0_f64)),
            ("1_\u{661}", Some(11.0_f64)),
            ("\u{661}_1", Some(11.0_f64)),
            ("+\u{661}", Some(1.0_f64)),
            ("\u{ff11}\u{ff17}", Some(17.0_f64)),
            ("\u{1d7cf}\u{1d7d5}", Some(17.0_f64)),
            ("\u{b2}", None),
            ("1e\u{661}", Some(10.0_f64)),
            ("\u{e51}e5", Some(100000.0_f64)),
            ("inf\u{661}", None),
            (" 1_0 ", Some(10.0_f64)),
            ("1__0", None),
            ("_1", None),
            ("1_", None),
            ("-inf", Some(-inf)),
            ("1e", None),
            ("--1", None),
            ("+-1", None),
            (".5", Some(0.5_f64)),
            ("5.", Some(5.0_f64)),
            ("5.e3", Some(5000.0_f64)),
            ("\u{b}7\u{c}", Some(7.0_f64)),
            ("7\u{7f}", None),
            ("1\u{0}", None),
            (" -nan ", Some(nan)),
            ("InFiNiTy", Some(inf)),
            ("1.5E+3", Some(1500.0_f64)),
            ("0x10", None),
            ("", None),
            (" ", None),
        ];
        for (s, want) in floats {
            let got = py_float_str(s);
            assert_eq!(got.map(f64::is_nan), want.map(f64::is_nan), "{s:?}");
            if let (Some(g), Some(w)) = (got, want)
                && !w.is_nan()
            {
                assert_eq!(g, w, "{s:?}");
            }
        }
        let ints: [(&str, Option<i128>); 15] = [
            ("\u{661}\u{667}", Some(17)),
            (" +7 ", Some(7)),
            ("1.0", None),
            ("_1", None),
            ("1_000", Some(1000)),
            ("1__0", None),
            ("-_1", None),
            ("\u{968}\u{966}", Some(20)),
            ("\u{ff18}\u{ff10}", Some(80)),
            ("\u{1c}5", None),
            ("5\u{85}", Some(5)),
            ("00", Some(0)),
            ("-0", Some(0)),
            ("+", None),
            ("1 _0", None),
        ];
        for (s, want) in ints {
            assert_eq!(py_int_str(s), want, "{s:?}");
        }
        assert!(py_int_str(&"1".repeat(4300)).is_some());
        assert_eq!(py_int_str(&"1".repeat(4301)), None);
        let dates: [(&str, bool); 18] = [
            ("2024-02-29", true),
            ("2023-02-29", false),
            ("2023-1- 9", true),
            ("2023-13-01", false),
            ("\u{662}\u{660}\u{662}\u{664}-01-05", true),
            ("2024-\u{660}\u{661}-05", false),
            ("2024-01-1\u{665}", true),
            ("2024-01-\u{663}1", false),
            ("2024-01-0\u{665}", false),
            ("2024-1-5", true),
            ("2024-10-5", true),
            ("2024-01-35", false),
            ("2024-01-31x", false),
            ("0000-01-01", false),
            ("2024-1\u{660}-05", false),
            ("\u{1d7d0}\u{1d7ce}\u{1d7d0}\u{1d7d2}-12-2\u{1d7d7}", true),
            ("2024-02-2\u{669}", true),
            ("2024-02-30", false),
        ];
        for (s, want) in dates {
            assert_eq!(strptime_ymd(s), want, "{s:?}");
        }
        // The literal gate's numeric backing: Arabic-Indic 17 backs "17".
        assert!(
            super::super::gates::literal_violations("PostgreSQL \u{661}\u{667}", "PostgreSQL 17")
                .is_empty()
        );
    }

    #[test]
    fn an_unknown_failure_never_counts_against_the_note() {
        let fault = |e: Raised| ExtractFailure::Extractor(e.label("extract", true)).fault();
        let bad = || Raised::other("JSONDecodeError", "bad JSON");
        assert_eq!(fault(bad().reading(ReadPart::Content)), Fault::Unreadable);
        for error in [
            bad().reading(ReadPart::Envelope),
            bad(),
            Raised::other("NewError", "unknown").reading(ReadPart::Content),
            Raised::new(Cause::Timeout, "timeout"),
            Raised::new(Cause::Refused, "refused"),
            Raised::new(Cause::Unreachable("gaierror".into()), "unreachable"),
            Raised::new(Cause::Http(401), "login"),
            Raised::new(Cause::Http(429), "rate limited"),
            Raised::new(Cause::Http(503), "service down"),
        ] {
            assert_eq!(fault(error), Fault::Service);
        }
        assert_eq!(
            fault(Raised::new(Cause::Http(500), "server error")),
            Fault::Ambiguous
        );
        assert_eq!(
            ExtractFailure::Uncaught(overflow("unknown")).fault(),
            Fault::Service
        );
        assert!(input_too_long(
            br#"{"error":{"code":"context_length_exceeded"}}"#
        ));
        assert!(input_too_long(br#"{"detail":"Prompt is too long"}"#));
        assert!(!input_too_long(br#"{"error":"model name too long"}"#));
    }

    #[test]
    fn auth_words_are_whole_words() {
        let e = |m: &str| ExtractorError {
            message: m.into(),
            auth_failure: false,
            redacted_auth_words: false,
            cause: Cause::Other("KeyError".into()),
            detail: None,
            model_unserved: None,
            codex_refused: false,
            input_too_long: false,
            read: None,
            connected: false,
        };
        assert_eq!(
            e("extract failed: not logged in").classify().0,
            "login_expired"
        );
        assert_eq!(
            e("extract failed: author catalog index").classify().0,
            "extractor_error"
        );
    }

    /// The stall cause, scrubbed upstream line and unserved model an extract
    /// failure carries, from the answer the endpoint gave.
    #[tokio::test]
    async fn extract_failures_carry_their_stall_cause() {
        use super::super::stall_text::cause as c;
        let cause_at = |base: String| async move {
            let notes: Vec<String> = ["n1"].map(String::from).to_vec();
            let e = ctor("primary", &base)
                .extract(&notes, &[], None, &[])
                .await
                .expect_err("the call fails");
            failure_cause(&e)
        };
        let unserved = br#"{"error": {"message": "The model `qwen-27b` does not exist.", "type": "invalid_request_error", "code": "model_not_found"}}"#;
        assert_eq!(
            cause_at(serve_raw(raw_response(
                "404 Not Found",
                unserved,
                &[],
                None
            )))
            .await,
            (
                c::MODEL_NOT_SERVED,
                Some("The model `qwen-27b` does not exist.".to_string()),
                Some("qwen-27b".to_string())
            )
        );
        // vLLM's and Ollama's wording names the model without the code.
        let named = br#"{"error": "model \"qwen-27b\" not found, try pulling it first"}"#;
        assert_eq!(
            cause_at(serve_raw(raw_response("404 Not Found", named, &[], None)))
                .await
                .0,
            c::MODEL_NOT_SERVED
        );
        // Near misses: a 404 that does not name the model is a wrong path,
        // and a 500 naming it is no claim that it is not served.
        assert_eq!(
            cause_at(serve_raw(raw_response(
                "404 Not Found",
                b"404 page not found",
                &[],
                None
            )))
            .await,
            (c::HTTP_ERROR, None, None)
        );
        // A 400 that names the model while refusing an option the client
        // sent is not "model not served" (a proxy's error appends the model).
        for refused in [
            &br#"{"error": {"message": "response_format is not supported for model qwen-27b"}}"#[..],
            &br#"{"error": {"message": "litellm.BadRequestError: reasoning_effort is not supported. Received Model Group=qwen-27b"}}"#[..],
        ] {
            assert_eq!(
                cause_at(serve_raw(raw_response("400 Bad Request", refused, &[], None)))
                    .await
                    .0,
                c::HTTP_ERROR
            );
        }
        let busy = br#"{"error": "qwen-27b not found in cache, retry"}"#;
        assert_eq!(
            cause_at(serve_raw(raw_response(
                "500 Internal Server Error",
                busy,
                &[],
                None
            )))
            .await,
            (
                c::HTTP_ERROR,
                Some("qwen-27b not found in cache, retry".to_string()),
                None
            )
        );
        // A shim's CLI failure: its first line, scrubbed.
        let cli = br#"{"error": "claude -p rc=1: stderr: Credit balance is too low\n  at /home/alice/x.js"}"#;
        assert_eq!(
            cause_at(serve_raw(raw_response(
                "500 Internal Server Error",
                cli,
                &[],
                None
            )))
            .await,
            (
                c::HTTP_ERROR,
                Some("claude -p rc=1: stderr: Credit balance is too low".to_string()),
                None
            )
        );
        assert_eq!(
            cause_at(serve_raw(raw_response(
                "401 Unauthorized",
                b"{}",
                &[],
                None
            )))
            .await
            .0,
            c::AUTH_REFUSED
        );
        assert_eq!(cause_at(serve_raw(Vec::new())).await.0, c::UNREACHABLE);
        let truncated = raw_response("200 OK", b"{\"choices\": [", &[], Some(200));
        assert_eq!(cause_at(serve_raw(truncated)).await.0, c::BAD_REPLY);
        // A chat reply whose content is prose, not JSON: the model, not the
        // endpoint.
        let prose = br#"{"choices": [{"message": {"content": "I cannot help with that."}}]}"#;
        assert_eq!(
            cause_at(serve_raw(raw_response("200 OK", prose, &[], None)))
                .await
                .0,
            "bad_output"
        );
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            drop(l);
            format!("http://127.0.0.1:{port}/v1")
        };
        assert_eq!(cause_at(closed).await.0, c::CONNECTION_REFUSED);
    }

    /// A probe's answer names the stall cause and quotes a shim's CLI line.
    #[test]
    fn probe_answers_carry_their_stall_cause() {
        use super::super::stall_text::cause as c;
        let answered = |code: u16, body: &[u8], keyed: bool| {
            let p = probe_answer_cause("/health", code, body, keyed, &[]);
            (p.cause, p.detail)
        };
        let of = |code: u16, body: &[u8]| answered(code, body, false);
        assert_eq!(
            of(503, br#"{"status": "login_required", "provider": "claude", "user": "root", "detail": "Not logged in"}"#),
            (c::SIGNED_OUT, Some("Not logged in".to_string()))
        );
        assert_eq!(
            of(
                503,
                br#"{"status": "login_required", "detail": "Not logged in"}"#
            )
            .0,
            c::SIGNED_OUT
        );
        assert_eq!(
            of(503, br#"{"status": "cli_error", "detail": "claude -p rc=1: stderr: API Error: 529 Overloaded\nmore"}"#),
            (
                c::CLI_ERROR,
                Some("claude -p rc=1: stderr: API Error: 529 Overloaded".to_string())
            )
        );
        assert_eq!(of(503, b"<html>bad gateway</html>"), (c::HTTP_ERROR, None));
        // A 401 to a check that carried no key says nothing of a key; one
        // to a check that did refuses it. A shim's sign-in stays its own.
        assert_eq!(of(401, b"{}").0, c::PROBE_REFUSED);
        for code in [401, 403] {
            assert_eq!(answered(code, b"{}", true).0, c::AUTH_REFUSED, "{code}");
        }
        assert_eq!(
            answered(503, br#"{"status": "login_required"}"#, true).0,
            c::SIGNED_OUT
        );
    }

    /// A quoted answer (`upstream_said`) never carries the daemon's
    /// extractor keys, the called endpoint's own or the other one's, set in
    /// the environment or only in the config file: each builder hands its
    /// extractor both (the fallback chosen in auto mode too), and the
    /// auto-mode probe and the signed-out probe after a primary dream redact
    /// them too. Each key is short of the token shapes, so only the exact
    /// match can catch it.
    #[tokio::test]
    async fn a_quoted_answer_never_carries_the_daemons_keys() {
        // Built at run time, so the tracked tree holds no key-shaped text.
        let primary = format!("plum{}", "tree7walrus");
        let fallback = format!("fig{}", "leaf3heron");
        let said =
            format!(r#""error": {{"message": "client {primary} not allowed; try {fallback}"}}"#);
        let base = serve(401, format!("{{{said}}}").into_bytes(), Vec::new());
        // A signed-out shim's `/health`, which the signed-out probe reads.
        let signed_out = serve(
            503,
            format!(r#"{{"status": "login_required", "provider": "claude", {said}}}"#).into_bytes(),
            Vec::new(),
        );
        let want = "client <redacted> not allowed; try <redacted>";
        for from_env in [true, false] {
            let source = if from_env { "env" } else { "config file" };
            let env_for = |base: &String, mode: &'static str| {
                let (base, p, f) = (base.clone(), primary.clone(), fallback.clone());
                move |k: &str| match k {
                    "PSEUDOLIFE_DREAM_BASE_URL" | "PSEUDOLIFE_DREAM_FALLBACK_BASE_URL" => {
                        Some(base.clone())
                    }
                    "PSEUDOLIFE_DREAM_MODEL" | "PSEUDOLIFE_DREAM_FALLBACK_MODEL" => {
                        Some("m".into())
                    }
                    "PSEUDOLIFE_DREAM_API_KEY" if from_env => Some(p.clone()),
                    "PSEUDOLIFE_DREAM_FALLBACK_API_KEY" if from_env => Some(f.clone()),
                    "PSEUDOLIFE_DREAM_EXTRACTOR_MODE" => Some(mode.into()),
                    _ => None,
                }
            };
            let mut cfg = DreamConfig::default();
            if !from_env {
                cfg.extractor_api_key = Some(primary.clone());
                cfg.fallback_api_key = Some(fallback.clone());
            }
            // The extract call, to the primary and (mode `fallback`) to the
            // fallback.
            for mode in ["primary", "fallback"] {
                let built =
                    build_extractor_with_fallback_using(&cfg, &env_for(&base, mode), 0.0).await;
                let Ok((Extractor::Compat(c), which, _)) = built else {
                    panic!("{source} {mode}: no extractor");
                };
                assert_eq!(which, mode);
                let Err(raised) = c.post(String::new()).await else {
                    panic!("{source} {mode}: the 401 was not refused");
                };
                assert_eq!(raised.detail.as_deref(), Some(want), "{source} {mode}");
            }
            // Auto mode: the probe of the primary quotes its answer, and so
            // does the fallback it chose when its own extract call fails.
            let built =
                build_extractor_with_fallback_using(&cfg, &env_for(&base, "auto"), 0.0).await;
            let Ok((Extractor::Compat(c), "fallback", Some(probe))) = built else {
                panic!("{source} auto: the probe did not choose the fallback");
            };
            assert_eq!(probe.detail.as_deref(), Some(want), "{source} auto probe");
            let Err(raised) = c.post(String::new()).await else {
                panic!("{source} auto: the fallback's 401 was not refused");
            };
            assert_eq!(
                raised.detail.as_deref(),
                Some(want),
                "{source} auto fallback"
            );
            // A primary-mode dream that failed signed out: the probe of the
            // primary's `/health` that names who to sign in.
            let mut result = Map::new();
            result.insert("extractor_failed".into(), Value::Bool(true));
            result.insert("pulled".into(), json!(1));
            result.insert("extractor_error".into(), json!({"reason": "login_expired"}));
            let probe = signed_out_probe_with(&cfg, &result, &env_for(&signed_out, "primary"))
                .await
                .unwrap_or_else(|| panic!("{source}: no signed-out probe"));
            assert_eq!(probe.detail.as_deref(), Some(want), "{source} signed out");
        }
    }

    // ---- The health check's key (#2180) -------------------------------------

    // These tests never read the process environment, which may hold a real
    // key, and a stand-in keeps only a label for the key it was sent, so no
    // failure can print one.

    /// What a stand-in server was asked: each request's path (without its
    /// query) and [`label`] of its `Authorization`.
    type Asked = std::sync::Arc<Mutex<Vec<(String, &'static str)>>>;

    const NO_KEY: &str = "no key";
    const THE_KEY: &str = "the primary's key";
    const THE_FALLBACKS: &str = "the fallback's key";

    fn label(auth: Option<&str>) -> &'static str {
        match auth.map(|a| a.strip_prefix("Bearer ").unwrap_or("")) {
            None => NO_KEY,
            Some(OWN_KEY) => THE_KEY,
            Some(FALLBACK_KEY) => THE_FALLBACKS,
            Some(_) => "another key",
        }
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    /// A server that answers by what it was asked (path, `Authorization`):
    /// status, extra header line and body. Returns its origin and its log.
    fn serve_by(
        answer: impl Fn(&str, Option<&str>) -> (u16, String, String) + Send + 'static,
    ) -> (String, Asked) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let asked = Asked::default();
        let log = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut chunk) {
                        Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                        _ => break,
                    }
                }
                let head = String::from_utf8_lossy(&buf).into_owned();
                let path = head.split(' ').nth(1).unwrap_or("").to_string();
                let auth = head.lines().find_map(|l| {
                    let (name, value) = l.split_once(':')?;
                    name.eq_ignore_ascii_case("authorization")
                        .then(|| value.trim().to_string())
                });
                let bare = path.split('?').next().unwrap_or("").to_string();
                log.lock().unwrap().push((bare, label(auth.as_deref())));
                let (status, header, body) = answer(&path, auth.as_deref());
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\
                         {header}\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        (origin, asked)
    }

    const OWN_KEY: &str = "plum-tree-walrus";
    const FALLBACK_KEY: &str = "fig-leaf-heron";

    /// A server that wants [`OWN_KEY`] on every path; with it, `/health` has
    /// the given status and everything else answers 200.
    fn key_protected(health: u16) -> (String, Asked) {
        serve_by(move |path, auth| {
            let status = match (auth, path) {
                (Some(a), _) if a != format!("Bearer {OWN_KEY}") => 401,
                (None, _) => 401,
                (Some(_), "/health") => health,
                _ => 200,
            };
            (status, String::new(), "{}".into())
        })
    }

    fn open_server() -> (String, Asked) {
        serve_by(|_, _| (200, String::new(), "{}".into()))
    }

    /// Settings for a primary and a fallback in auto mode, every value from
    /// the config file.
    fn beside_a_fallback(primary: &str, key: Option<&str>, fallback: &str) -> DreamConfig {
        DreamConfig {
            extractor_source: "config".into(),
            extractor_mode: "auto".into(),
            extractor_base_url: Some(format!("{primary}/v1")),
            extractor_model: Some("m".into()),
            extractor_api_key: key.map(str::to_string),
            fallback_base_url: Some(format!("{fallback}/v1")),
            fallback_model: Some("f".into()),
            fallback_api_key: Some(FALLBACK_KEY.into()),
            ..DreamConfig::default()
        }
    }

    async fn chosen(cfg: &DreamConfig, env_key: Option<&str>) -> Built {
        let env_key = env_key.map(str::to_string);
        let env = move |k: &str| env_key.clone().filter(|_| k == "PSEUDOLIFE_DREAM_API_KEY");
        build_extractor_with_fallback_using(cfg, &env, 0.0)
            .await
            .expect("an extractor")
    }

    fn sent(asked: &Asked) -> Vec<(String, &'static str)> {
        asked.lock().unwrap().clone()
    }

    /// A primary that wants its key even for its health check serves the
    /// dream: on `/health`, and on `/models` where it has no `/health`; the
    /// key set in the environment or the config file. The status reads it
    /// as healthy too, and the fallback is asked nothing.
    #[tokio::test]
    async fn a_primary_that_needs_its_key_serves_the_dream() {
        for health in [200, 404] {
            for from_env in [true, false] {
                let (primary, asked) = key_protected(health);
                let (fallback, fallback_asked) = open_server();
                let in_file = (!from_env).then_some(OWN_KEY);
                let cfg = beside_a_fallback(&primary, in_file, &fallback);
                let (_, which, probe) = chosen(&cfg, from_env.then_some(OWN_KEY)).await;
                assert_eq!((which, probe), ("primary", None), "{health} {from_env}");
                if !from_env {
                    let status = status_extractor_fields_with(&cfg, None, &no_env).await;
                    assert_eq!(status["primary_healthy"], json!(true), "{health}");
                }
                let asked = sent(&asked);
                assert!(!asked.is_empty());
                assert!(asked.iter().all(|(_, a)| *a == THE_KEY), "{asked:?}");
                assert_eq!(sent(&fallback_asked), [], "{health} {from_env}");
            }
        }
    }

    /// A key the primary refuses reads as refused, the fallback serves with
    /// its own key, and neither the record nor the fallback sees the key.
    #[tokio::test]
    async fn a_refused_key_reads_as_refused_and_the_fallback_serves() {
        let wrong = "plum-tree-weasel";
        let (primary, _) = key_protected(200);
        let (fallback, fallback_asked) = open_server();
        let cfg = beside_a_fallback(&primary, Some(wrong), &fallback);
        let (extractor, which, probe) = chosen(&cfg, None).await;
        let probe = probe.expect("a failed probe");
        assert_eq!(which, "fallback");
        assert_eq!(
            (
                probe.cause.as_str(),
                probe.reason.as_str(),
                probe.error.as_str()
            ),
            ("auth_refused", "login_expired", "/health HTTP 401")
        );
        assert!(!format!("{probe:?}").contains(wrong));
        let Extractor::Compat(fallback) = extractor else {
            panic!("no fallback extractor");
        };
        let _ = fallback.post("{}".into()).await;
        assert_eq!(
            sent(&fallback_asked),
            [("/v1/chat/completions".to_string(), THE_FALLBACKS)]
        );
    }

    /// Each model server gets its own key and never the other's, for the
    /// check and for the dream's own requests, while the primary is up and
    /// while the fallback stands in; both keys from the environment or both
    /// from the config file.
    #[tokio::test]
    async fn each_model_server_gets_only_its_own_key() {
        for from_env in [true, false] {
            for (health, serving) in [(200, "primary"), (503, "fallback")] {
                let label = format!("{serving} serves, keys from the environment: {from_env}");
                let (primary, asked) = key_protected(health);
                let (fallback, fallback_asked) = open_server();
                let mut cfg =
                    beside_a_fallback(&primary, (!from_env).then_some(OWN_KEY), &fallback);
                if from_env {
                    cfg.fallback_api_key = None;
                }
                let env = move |k: &str| match k {
                    "PSEUDOLIFE_DREAM_API_KEY" if from_env => Some(OWN_KEY.to_string()),
                    "PSEUDOLIFE_DREAM_FALLBACK_API_KEY" if from_env => {
                        Some(FALLBACK_KEY.to_string())
                    }
                    _ => None,
                };
                let (extractor, which, _) = build_extractor_with_fallback_using(&cfg, &env, 0.0)
                    .await
                    .expect("an extractor");
                assert_eq!(which, serving, "{label}");
                let Extractor::Compat(client) = extractor else {
                    panic!("{label}: no model server chosen");
                };
                let _ = client.post("{}".into()).await;

                let chat = |key| ("/v1/chat/completions".to_string(), key);
                let (asked, fallback_asked) = (sent(&asked), sent(&fallback_asked));
                assert!(asked.contains(&("/health".into(), THE_KEY)), "{label}");
                assert!(
                    asked.iter().all(|(_, a)| *a == THE_KEY),
                    "{label}: {asked:?}"
                );
                if serving == "primary" {
                    assert_eq!(asked.last(), Some(&chat(THE_KEY)), "{label}");
                    assert_eq!(fallback_asked, [], "{label}");
                } else {
                    assert!(!asked.contains(&chat(THE_KEY)), "{label}");
                    assert_eq!(fallback_asked, [chat(THE_FALLBACKS)], "{label}");
                }
            }
        }
    }

    /// Without a key of its own the primary is asked without one: an open
    /// server stays healthy, one that wants a key reads as asked without
    /// one, and the fallback's key is never tried on it.
    #[tokio::test]
    async fn without_a_key_the_check_carries_none() {
        for (server, want, cause) in [
            (open_server(), "primary", None),
            (key_protected(200), "fallback", Some("probe_refused")),
        ] {
            let (primary, asked) = server;
            let (fallback, _) = open_server();
            // An empty value is no key.
            for key in [None, Some("")] {
                let cfg = beside_a_fallback(&primary, key, &fallback);
                let (_, which, probe) = chosen(&cfg, None).await;
                assert_eq!(which, want);
                assert_eq!(probe.map(|p| p.cause).as_deref(), cause);
            }
            let asked = sent(&asked);
            assert!(asked.iter().all(|(_, a)| *a == NO_KEY), "{asked:?}");
        }
    }

    /// The key goes no further than the primary's own check: a redirect of
    /// it is not followed, and the check is made again without the key from
    /// the start, whose answer decides, on another server and the same one.
    #[tokio::test]
    async fn a_redirected_check_is_made_again_without_the_key() {
        for code in [301, 302, 303, 307, 308] {
            for target_status in [200, 401] {
                for same_server in [false, true] {
                    let label = format!("{code} {target_status} same_server={same_server}");
                    let (other, other_asked) =
                        serve_by(move |_, _| (target_status, String::new(), "{}".into()));
                    let to = if same_server { String::new() } else { other };
                    let (primary, asked) = serve_by(move |path, _| match path {
                        "/health" => (code, format!("Location: {to}/moved\r\n"), String::new()),
                        _ => (target_status, String::new(), "{}".into()),
                    });
                    let (fallback, _) = open_server();
                    let cfg = beside_a_fallback(&primary, Some(OWN_KEY), &fallback);
                    let (_, which, probe) = chosen(&cfg, None).await;
                    let healthy = target_status == 200;
                    let want = if healthy { "primary" } else { "fallback" };
                    assert_eq!(which, want, "{label}");
                    assert_eq!(
                        probe.map(|p| p.cause).as_deref(),
                        (!healthy).then_some("probe_refused"),
                        "{label}"
                    );
                    let mut requests = sent(&asked);
                    requests.extend(sent(&other_asked));
                    assert_eq!(requests.first(), Some(&("/health".into(), THE_KEY)));
                    let keyless = |path: &str| (path.to_string(), NO_KEY);
                    assert!(requests.contains(&keyless("/health")), "{label}");
                    assert!(requests.contains(&keyless("/moved")), "{label}");
                    assert!(
                        requests
                            .iter()
                            .all(|(path, auth)| path == "/health" || *auth == NO_KEY),
                        "{label}: {requests:?}"
                    );
                }
            }
        }
    }

    /// An address the server wrote after seeing the key is never asked,
    /// whatever it repeats and however short the key: here the redirect of
    /// the keyed check names the key, and that of the keyless one does not.
    #[tokio::test]
    async fn an_address_answered_to_the_key_is_never_asked() {
        for key in [OWN_KEY, "abc"] {
            let long = key == OWN_KEY;
            let (other, other_asked) = serve_by(|path, _| {
                let clean = path == "/in?key=nobody";
                (if clean { 200 } else { 500 }, String::new(), "{}".into())
            });
            let (primary, _) = serve_by(move |_, auth| {
                let shown = auth.unwrap_or("nobody").replace("Bearer ", "");
                let to = format!("Location: {other}/in?key={shown}\r\n");
                (302, to, String::new())
            });
            let (fallback, _) = open_server();
            let cfg = beside_a_fallback(&primary, Some(key), &fallback);
            let (_, which, _) = chosen(&cfg, None).await;
            // The target answers 200 only to an address without the key.
            assert_eq!(which, "primary", "long key: {long}");
            assert_eq!(sent(&other_asked), [("/in".to_string(), NO_KEY)]);
        }
    }

    /// A primary with no model serves no dream, whatever its check answers:
    /// the fallback does. On the primary the no-op extractor would
    /// acknowledge the memories without reading them.
    #[tokio::test]
    async fn a_primary_without_a_model_leaves_the_dream_to_the_fallback() {
        for (server, key, open) in [
            (key_protected(200), Some(OWN_KEY), false),
            (open_server(), None, true),
        ] {
            let (fallback, _) = open_server();
            let mut cfg = beside_a_fallback(&server.0, key, &fallback);
            cfg.extractor_model = None;
            let (extractor, which, probe) = chosen(&cfg, None).await;
            assert_eq!(which, "fallback");
            assert!(extractor.as_compat().is_some_and(|c| c.model == "f"));
            assert_eq!(probe.expect("why").error, "no primary model");
            // Forced to the primary, the status reports the check, which
            // carries no key: only a server that needs none answers it.
            for (mode, healthy) in [("auto", false), ("primary", open)] {
                cfg.extractor_mode = mode.into();
                let status = status_extractor_fields_with(&cfg, None, &no_env).await;
                assert_eq!(status["primary_healthy"], json!(healthy), "{mode}");
            }
        }
    }

    /// A refusal keeps its status when the rest of its answer never comes.
    #[tokio::test]
    async fn a_refusal_with_a_broken_body_still_reads_as_refused() {
        let base = serve_raw(raw_response("401 Unauthorized", b"{", &[], Some(999)));
        let (fallback, _) = open_server();
        let cfg = beside_a_fallback(base.trim_end_matches("/v1"), Some(OWN_KEY), &fallback);
        let (_, which, probe) = chosen(&cfg, None).await;
        let probe = probe.expect("a failed probe");
        assert_eq!(
            (which, probe.cause.as_str(), probe.error.as_str()),
            ("fallback", "auth_refused", "/health HTTP 401")
        );
    }

    /// The fields a probe keeps from an answer as they are never hold a key
    /// the daemon sends; the quoted line is redacted on its own.
    #[test]
    fn a_probe_keeps_no_field_that_repeats_a_key() {
        let keys = ["plum_tree_walrus".to_string()];
        let body = br#"{"status": "plum_tree_walrus"}"#;
        let c = probe_answer_cause("/health", 500, body, true, &keys);
        assert_eq!(c.error, "/health HTTP 500");
        let body =
            br#"{"status": "login_required", "provider": "claude", "user": "plum_tree_walrus"}"#;
        let c = probe_answer_cause("/health", 503, body, true, &keys);
        assert_eq!((c.provider.as_deref(), c.shim_user), (Some("claude"), None));
    }

    /// The check a failed primary-only dream makes for who is signed out
    /// sends the key too: a proxy that wants one passes it to the shim.
    #[tokio::test]
    async fn the_signed_out_check_sends_the_key() {
        let (primary, _) = serve_by(|_, auth| match auth {
            Some(_) => (
                503,
                String::new(),
                r#"{"status": "login_required", "provider": "claude", "user": "svc"}"#.into(),
            ),
            None => (401, String::new(), "{}".into()),
        });
        let mut cfg = beside_a_fallback(&primary, Some(OWN_KEY), &primary);
        cfg.extractor_mode = "primary".into();
        let result = json!({"extractor_failed": true, "pulled": 1,
            "extractor_error": {"reason": "login_expired"}});
        let probe = signed_out_probe_with(&cfg, result.as_object().unwrap(), &|_| None).await;
        assert_eq!(probe.and_then(|p| p.provider).as_deref(), Some("claude"));
    }

    /// No model, no key: in each of the checks that can reach a primary (the
    /// status read, the signed-out check, the sweep's tick) and in every
    /// mode. With a model, each sends it, but none in mode `fallback`, where
    /// no dream goes to the primary.
    #[tokio::test]
    async fn a_primary_without_a_model_is_never_sent_the_key() {
        let failed = json!({"extractor_failed": true, "pulled": 1,
            "extractor_error": {"reason": "login_expired"}});
        // Every miss, so that one run names each check that breaks the rule.
        let mut misses = Vec::new();
        for mode in ["auto", "primary", "fallback"] {
            for model in [None, Some(""), Some("m")] {
                for check in ["status", "signed out", "tick"] {
                    let label = format!("{check}, mode {mode}, model {model:?}");
                    let (primary, asked) = open_server();
                    let (fallback, _) = open_server();
                    let mut cfg = beside_a_fallback(&primary, Some(OWN_KEY), &fallback);
                    cfg.extractor_mode = mode.into();
                    cfg.extractor_model = model.map(str::to_string);
                    let url = format!("{primary}/v1");
                    match check {
                        "status" => {
                            status_extractor_fields_with(&cfg, None, &no_env).await;
                        }
                        "signed out" => {
                            let result = failed.as_object().unwrap();
                            signed_out_probe_with(&cfg, result, &|_| None).await;
                        }
                        // What the tick calls (`ticks::stall_tick`).
                        _ => {
                            primary_cause_with(&cfg, &url, 3.0, &no_env).await;
                        }
                    }
                    let keys: Vec<_> = sent(&asked).into_iter().map(|(_, a)| a).collect();
                    let kept = if model == Some("m") && mode != "fallback" {
                        !keys.is_empty() && keys.iter().all(|a| *a == THE_KEY)
                    } else {
                        keys.iter().all(|a| *a == NO_KEY)
                    };
                    if !kept {
                        misses.push(format!("{label}: {keys:?}"));
                    }
                }
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    /// In mode `fallback` the status asks the primary without the key, set in
    /// the environment or the config file: a server that needs none reads as
    /// healthy, one that wants it does not, and neither is sent it.
    #[tokio::test]
    async fn in_fallback_mode_a_status_read_sends_no_key() {
        for from_env in [true, false] {
            for (server, healthy) in [(open_server(), true), (key_protected(200), false)] {
                let label = format!("healthy {healthy}, key from the environment {from_env}");
                let (primary, asked) = server;
                let (fallback, fallback_asked) = open_server();
                let mut cfg =
                    beside_a_fallback(&primary, (!from_env).then_some(OWN_KEY), &fallback);
                cfg.extractor_mode = "fallback".into();
                let env = move |k: &str| {
                    (from_env && k == "PSEUDOLIFE_DREAM_API_KEY").then(|| OWN_KEY.to_string())
                };
                let status = status_extractor_fields_with(&cfg, None, &env).await;
                assert_eq!(status["primary_healthy"], json!(healthy), "{label}");
                let asked = sent(&asked);
                assert_eq!(asked, [("/health".to_string(), NO_KEY)], "{label}");
                assert_eq!(sent(&fallback_asked), [], "{label}");
            }
        }
    }

    /// The check asks the host the base URL names, also when that is `v1`.
    #[test]
    fn the_health_check_stays_on_the_configured_host() {
        for (base, root) in [
            ("http://host:8082/v1", "http://host:8082"),
            ("https://host/api/v1", "https://host/api"),
            ("http://[::1]:8082/v1", "http://[::1]:8082"),
            ("http://host", "http://host"),
            ("http://v1/v1", "http://v1"),
            ("http://v1:8082/v1", "http://v1:8082"),
            // A host called `v1` with no path, in each spelling a URL allows.
            ("http://v1", "http://v1"),
            ("https://v1", "https://v1"),
            ("http:///v1", "http:///v1"),
            ("http:/v1", "http:/v1"),
        ] {
            assert_eq!(health_root(base), root, "{base}");
            let asked = format!("{}/health", health_root(base));
            assert_eq!(url_host(&asked), url_host(base), "{base}");
        }
    }

    /// An older Codex shim behind a gateway that wants the key. The check
    /// carries it, so the shim's own failure is seen instead of the
    /// gateway's refusal; the list stays unread, so the shim is not taken
    /// for one that needs a successor (#2527).
    #[tokio::test]
    async fn a_shim_behind_a_gateway_is_checked_with_the_key_and_never_renamed() {
        let list = String::from_utf8(served::shim_0_31("gpt-5.6-terra")).unwrap();
        for works in [false, true] {
            let list = list.clone();
            let (primary, asked) = serve_by(move |path, auth| {
                let (code, body) = match (label(auth) == THE_KEY, path) {
                    (false, _) => (401, "{}".to_string()),
                    (true, "/health") if works => (200, r#"{"status": "ok"}"#.into()),
                    (true, "/health") => (503, r#"{"status": "cli_error"}"#.into()),
                    (true, _) => (200, list.clone()),
                };
                (code, String::new(), body)
            });
            let (fallback, _) = open_server();
            let mut cfg = beside_a_fallback(&primary, Some(OWN_KEY), &fallback);
            cfg.extractor_model = Some("gpt-5.6-terra".into());
            let (built, which, probe) = chosen(&cfg, None).await;
            assert_eq!(which, if works { "primary" } else { "fallback" });
            let cause = probe.map(|p| p.cause);
            assert_eq!(cause.as_deref(), (!works).then_some("cli_error"));
            assert!(
                sent(&asked)
                    .iter()
                    .all(|a| *a == ("/health".into(), THE_KEY))
            );
            if works {
                assert_eq!(built.as_compat().unwrap().model, "gpt-5.6-terra");
            }
            // The status reads the list without the key, and learns nothing.
            let status = status_extractor_fields_with(&cfg, None, &no_env).await;
            assert_eq!(status["primary_healthy"], works);
            assert!(!status.contains_key("primary_model_note"));
            let keyless = |(path, auth): &(String, &str)| path == "/v1/models" && *auth == NO_KEY;
            let others = sent(&asked).into_iter().filter(|a| a.0 != "/health");
            assert!(others.collect::<Vec<_>>().iter().all(keyless));
        }
    }

    // ---- A reply whose outermost JSON value is a list ----------------------

    // The three passes' readings of a reply's content, as each `extract*`
    // method applies them once the reply's envelope is read: no server.

    fn events_at(content: &str) -> Result<Value, (String, String, String)> {
        events_reply(content, 3)
            .map(|v| Value::Array(v.iter().map(Event::to_json).collect()))
            .map_err(failure_parts)
    }

    fn extract_at(content: &str) -> Result<Value, (String, String, String)> {
        claims_reply(content, 3)
            .map(|v| Value::Array(v.iter().map(Extracted::to_json).collect()))
            .map_err(failure_parts)
    }

    fn relations_at(content: &str) -> Result<Value, (String, String, String)> {
        relations_reply(content)
            .map(|v| Value::Array(v.iter().map(RelationClaim::to_json).collect()))
            .map_err(failure_parts)
    }

    /// The failure's message, then its stall reason and error class.
    fn failure_parts(e: ExtractFailure) -> (String, String, String) {
        let ExtractFailure::Extractor(x) = &e else {
            panic!("uncaught: {e:?}")
        };
        let (reason, error) = classify_failure(&e);
        (x.message.clone(), reason.to_string(), error)
    }

    /// Pretty-printed JSON as a model writes it: two-space indent.
    fn pretty(v: &Value) -> String {
        let mut out = Vec::new();
        let fmt = serde_json::ser::PrettyFormatter::with_indent(b"  ");
        let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
        serde::Serialize::serialize(v, &mut ser).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn two_events() -> Value {
        json!([
            {"description": "moved to a new flat", "actor": "user",
             "date": "2024-03-01", "date_phrase": "in March", "source": 1},
            {"description": "started a pottery class", "actor": "user",
             "date": "2024-04-02", "date_phrase": "in April", "source": 2}
        ])
    }

    fn two_events_parsed() -> Value {
        json!([
            {"kind": "event", "description": "moved to a new flat", "actor": "user",
             "date": "2024-03-01", "date_phrase": "in March", "source": 0},
            {"kind": "event", "description": "started a pottery class", "actor": "user",
             "date": "2024-04-02", "date_phrase": "in April", "source": 1}
        ])
    }

    fn two_claims() -> Value {
        json!([
            {"entity": "deploy target", "attribute": "environment", "value": "prod-eu",
             "confidence": 0.9, "source": 1},
            {"entity": "build cache", "attribute": "size", "value": "40 GB",
             "confidence": 0.8, "source": 2}
        ])
    }

    fn two_claims_parsed() -> Value {
        json!([
            {"entity": "deploy target", "attribute": "environment", "value": "prod-eu",
             "confidence": 0.9, "origin": "agent", "source": 0},
            {"entity": "build cache", "attribute": "size", "value": "40 GB",
             "confidence": 0.8, "origin": "agent", "source": 1}
        ])
    }

    fn two_relations() -> Value {
        json!([
            {"src": "api server", "relation": "uses", "dst": "job queue", "confidence": 0.9},
            {"src": "worker", "relation": "uses", "dst": "object store", "confidence": 0.7}
        ])
    }

    fn two_relations_parsed() -> Value {
        json!([
            {"src": "api server", "relation": "uses", "dst": "job queue", "confidence": 0.9},
            {"src": "worker", "relation": "uses", "dst": "object store", "confidence": 0.7}
        ])
    }

    #[test]
    fn a_pretty_printed_list_cut_from_its_first_brace_is_extra_data_at_line_7() {
        // The signature the bare-list reply leaves when only its outermost
        // object span is parsed: the first item ends on line 7, and the
        // comma after it is extra data.
        let content = pretty(&two_events());
        let cut = &content[content.find('{').unwrap()..=content.rfind('}').unwrap()];
        let Err(err) = loads(cut) else {
            panic!("the cut is not one JSON value");
        };
        assert!(
            err.text.starts_with("Extra data: line 7 column 4 "),
            "{}",
            err.text
        );
    }

    /// Each pass's reply under `content`, as `pass` reads it.
    fn pass_at(pass: &str, content: &str) -> Result<Value, (String, String, String)> {
        match pass {
            "events" => events_at(content),
            "extract" => extract_at(content),
            _ => relations_at(content),
        }
    }

    /// Every (pass, shape) whose reply did not read as `want`, so one run
    /// names every pass and shape that fails, not only the first.
    fn bare_list_misses(shape: &str, render: impl Fn(&Value) -> String) -> Vec<String> {
        let mut misses = Vec::new();
        for (pass, items, want) in [
            ("events", two_events(), two_events_parsed()),
            ("extract", two_claims(), two_claims_parsed()),
            ("relations", two_relations(), two_relations_parsed()),
        ] {
            let got = pass_at(pass, &render(&items));
            if got != Ok(want.clone()) {
                misses.push(format!("{pass} {shape}: {got:?}"));
            }
        }
        misses
    }

    #[test]
    fn a_bare_list_reply_is_each_pass_s_list() {
        let mut misses = bare_list_misses("pretty-printed", pretty);
        misses.extend(bare_list_misses("one-line", pyjson::dumps));
        misses.extend(bare_list_misses("fenced after prose", |v| {
            format!("Here they are:\n```json\n{}\n```", pretty(v))
        }));
        assert!(misses.is_empty(), "{misses:#?}");
    }

    #[test]
    fn a_bare_list_reply_skips_its_non_items_as_the_object_did() {
        let content = r#"[{"description": "x"}, 3, {"what": "y"}]"#;
        assert_eq!(
            events_at(content),
            Ok(
                json!([{"kind": "event", "description": "x", "actor": "user",
                       "date": null, "date_phrase": null}])
            )
        );
    }

    #[test]
    fn a_one_item_bare_list_reply_is_that_item() {
        let mut misses = Vec::new();
        for (pass, items, want) in [
            ("events", two_events(), two_events_parsed()),
            ("extract", two_claims(), two_claims_parsed()),
            ("relations", two_relations(), two_relations_parsed()),
        ] {
            let content = pyjson::dumps(&json!([items[0]]));
            let got = pass_at(pass, &content);
            if got != Ok(json!([want[0]])) {
                misses.push(format!("{pass}: {got:?}"));
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    #[test]
    fn replies_the_bare_list_reading_does_not_touch() {
        let ev = json!([{"kind": "event", "description": "x", "actor": "user",
                         "date": null, "date_phrase": null}]);
        // A list wrapping the asked-for object: the object is read, as before.
        let wrapped = r#"[{"events": [{"description": "x"}]}]"#;
        assert_eq!(events_at(wrapped), Ok(ev.clone()));
        // The claims pass reads the events that ride its reply the same way.
        assert_eq!(extract_at(wrapped), Ok(ev.clone()));
        // The object is read first: a list before it is never reached.
        assert_eq!(
            events_at(r#"[1] {"events": [{"description": "x"}]}"#),
            Ok(ev.clone())
        );
        // A list followed by another answer cut off before it closes: the
        // first list may be an echoed example, so the cut's own reading (one
        // keyless item, nothing) stands.
        for cut_off in [
            "```json\n[{\"description\": \"adopted a kitten\"}]\n```\nMine:\n```json\n\
             [{\"description\": \"moved to a new flat\", \"date\": \"2024-",
            "[{\"description\": \"a\"}]\nActual answer: [{\"description\": \"started",
        ] {
            assert_eq!(events_at(cut_off), Ok(json!([])), "{cut_off}");
        }
        // An object with another key holding a list stays empty for the
        // events pass. The claims pass marks notes as read, so there it is
        // no answer (#2503).
        assert_eq!(
            events_at(r#"{"items": [{"description": "x"}]}"#),
            Ok(json!([]))
        );
        assert_eq!(
            extract_at(r#"{"facts": [{"entity": "e", "attribute": "a", "value": "v"}]}"#)
                .unwrap_err()
                .2,
            NO_CLAIMS_LIST
        );
        // Several wrapped objects are not a list of items: the old error.
        let several = r#"[{"events": [{"description": "x"}]}, {"events": []}]"#;
        let (message, reason, error) = events_at(several).unwrap_err();
        assert!(
            message.starts_with("events pass failed: Extra data: line 1 column 35 "),
            "{message}"
        );
        assert_eq!(
            (reason.as_str(), error.as_str()),
            ("extractor_error", "JSONDecodeError")
        );
        // An item carrying the key marks a wrapped reply even when it would
        // also read as an item: the old error.
        let marked = r#"[{"events": [], "description": "x"}, {"events": []}]"#;
        let (message, ..) = events_at(marked).unwrap_err();
        assert!(
            message.starts_with("events pass failed: Extra data: "),
            "{message}"
        );
        // A list of other objects gives the pass nothing to read, so the
        // reply keeps its error and the batch is held, not committed empty.
        let facts = r#"[{"facts": [{"entity": "e"}]}, {"facts": []}]"#;
        let (message, reason, error) = extract_at(facts).unwrap_err();
        assert_eq!(
            message,
            "extract failed: Extra data: line 1 column 29 (char 28)"
        );
        assert_eq!(
            (reason.as_str(), error.as_str()),
            ("extractor_error", "JSONDecodeError")
        );
        // ... and one such object still reads as nothing, as before.
        assert_eq!(events_at(r#"[{"what": "x"}]"#), Ok(json!([])));
        // An object before the list, or after it: not the outermost value.
        let (message, ..) = events_at(r#"{"note": 1} [{"description": "x"}]"#).unwrap_err();
        assert_eq!(
            message,
            "events pass failed: Extra data: line 1 column 13 (char 12)"
        );
        for after in [
            r#"[{"description": "x"}] {"note": 1}"#,
            r#"[{"description": "x"}] and {"y": 2}"#,
            r#"[{"description": "x"}] and {x}"#,
        ] {
            let (message, ..) = events_at(after).unwrap_err();
            assert_eq!(
                message, "events pass failed: Extra data: line 1 column 21 (char 20)",
                "{after}"
            );
        }
        // Prose with a bracket before the list: the old error.
        let prose = format!("[note] {}", pyjson::dumps(&two_events()));
        let (message, ..) = events_at(&prose).unwrap_err();
        assert!(
            message.starts_with("events pass failed: Extra data: "),
            "{message}"
        );
        let (message, reason, error) = extract_at(r#"{"claims": [1 2]}"#).unwrap_err();
        assert_eq!(
            message,
            "extract failed: Expecting ',' delimiter: line 1 column 15 (char 14)"
        );
        assert_eq!(
            (reason.as_str(), error.as_str()),
            ("extractor_error", "JSONDecodeError")
        );
        let mixed = concat!(
            "prose ```json\n{\"claims\": [{\"entity\": \"e\", \"attribute\": \"a\", ",
            "\"value\": \"v\"}]}\n``` [trailing]"
        );
        assert_eq!(
            extract_at(mixed),
            Ok(json!([{"entity": "e", "attribute": "a", "value": "v",
                       "confidence": 0.7, "origin": "agent"}]))
        );
    }

    /// A dream marks the notes as read on an answer without facts, so only
    /// one that says so is taken (#2503).
    #[test]
    fn only_an_empty_list_says_that_the_notes_hold_no_facts() {
        for nothing in [
            r#"{"claims": []}"#,
            r#"{"claims": [], "events": []}"#,
            r#"{"claims": null, "events": []}"#,
            r#"{"events": []}"#,
            "[]",
            "```json\n{\"claims\": []}\n```",
            "```json {\"claims\": []}```",
            "No facts here.\n\n  {\"claims\": []}",
            // The notes are numbered, and the prompt's examples say `Output:`.
            "Note [1] holds no durable fact.\n\n```json\n{\"claims\": []}\n```",
            "Notes [1] and [2] hold nothing. {\"claims\": []}",
            "Output: {\"claims\": []}",
            // The claims list decides: an event without a description is
            // dropped, as beside a readable claim.
            r#"{"claims": [], "events": [{"date": "2026-01-12"}]}"#,
        ] {
            assert_eq!(extract_at(nothing), Ok(json!([])), "{nothing}");
        }
        for (other, class) in [
            ("", "StopIteration"),
            ("I found no facts.", "StopIteration"),
            (
                r#"I can't process this note. The requested format is {"claims":[]}."#,
                NO_CLAIMS_LIST,
            ),
            (
                r#"I can't read note [1]; you asked for `{"claims": []}`."#,
                NO_CLAIMS_LIST,
            ),
            (r#"I can't. An empty answer would be []."#, "StopIteration"),
            ("null", NO_CLAIMS_LIST),
            ("{}", NO_CLAIMS_LIST),
            ("[1, 2]", NO_CLAIMS_LIST),
            (r#"{"claims": "none"}"#, NO_CLAIMS_LIST),
            (r#"{"claims": {"a": 1}, "events": "x"}"#, NO_CLAIMS_LIST),
            (
                r#"{"claims": [{"subject": "e"}], "events": []}"#,
                NO_CLAIMS_LIST,
            ),
            (r#"{"error": "I cannot do that"}"#, NO_CLAIMS_LIST),
        ] {
            assert_eq!(extract_at(other).unwrap_err().2, class, "{other}");
            assert_eq!(
                claims_reply(other, 3).unwrap_err().fault(),
                Fault::Unreadable,
                "{other}"
            );
        }
    }

    // ---- An object reply followed by more text ----------------------------

    /// A fenced object, then prose that quotes an empty example: a chatty
    /// model's answer.
    fn chatty(key: &str, object: &Value) -> String {
        format!(
            "```json\n{}\n```\n\nI found one item. If nothing had qualified I would \
             have answered `{{\"{key}\": []}}` instead.",
            pyjson::dumps(object)
        )
    }

    #[test]
    fn a_fenced_object_cut_to_the_prose_after_it_is_extra_data_at_line_2() {
        // The signature such a reply leaves when cut to its last `}`: the
        // object ends on the cut's first line, and the fence after it is
        // extra data.
        let content = chatty("events", &json!({"events": [two_events()[0].clone()]}));
        let cut = &content[content.find('{').unwrap()..=content.rfind('}').unwrap()];
        let Err(err) = loads(cut) else {
            panic!("the cut is not one JSON value");
        };
        assert!(
            err.text.starts_with("Extra data: line 2 column 1 "),
            "{}",
            err.text
        );
    }

    #[test]
    fn an_object_reply_followed_by_prose_is_read() {
        let mut misses = Vec::new();
        for (pass, key, items, want) in [
            ("events", "events", two_events(), two_events_parsed()),
            ("extract", "claims", two_claims(), two_claims_parsed()),
            (
                "relations",
                "relations",
                two_relations(),
                two_relations_parsed(),
            ),
        ] {
            let content = chatty(key, &json!({key: [items[0].clone()]}));
            let got = pass_at(pass, &content);
            if got != Ok(json!([want[0]])) {
                misses.push(format!("{pass} fenced then prose: {got:?}"));
            }
        }
        let a = json!([{"kind": "event", "description": "a", "actor": "user",
                        "date": null, "date_phrase": null}]);
        let many = format!(
            r#"{{"events": [{{"description": "a"}}]}} then {}"#,
            "{x}".repeat(17)
        );
        let flats = format!(
            r#"{{"events": [{{"description": "a"}}]}} then {}"#,
            r#"{"events": []} "#.repeat(200)
        );
        for (shape, content) in [
            (
                "an answer on its own line after a label line",
                "Here you go:\n{\"events\": [{\"description\": \"a\"}]}\nLet me know if {you} \
                 need more.",
            ),
            (
                "a bracketed note on its own line",
                "{\"events\": [{\"description\": \"a\"}]}\n[Note] If nothing qualified I \
                 would use {\"events\": []}.",
            ),
            (
                "a cited note number on its own line",
                "{\"events\": [{\"description\": \"a\"}]}\n[1] is the note it came from. \
                 See {x}.",
            ),
            (
                "CRLF lines",
                "```json\r\n{\"events\": [{\"description\": \"a\"}]}\r\n```\r\n\r\nIf \
                 nothing had qualified I would have answered `{\"events\": []}`.",
            ),
            ("many braces in the prose", many.as_str()),
            (
                "a wiki link before a quoted example",
                "{\"events\": [{\"description\": \"a\"}]}\nSee [[Daily notes]]. I would use \
                 {\"events\": []} if empty.",
            ),
            (
                "cited note numbers",
                "{\"events\": [{\"description\": \"a\"}]}\nAs noted in [1, 2] and [3]. {x}",
            ),
            ("many empty examples in the prose", flats.as_str()),
            (
                "a quoted example after a date",
                "{\"events\": [{\"description\": \"a\"}]}\n2026-12-07 {\"events\": []} was \
                 the empty example.",
            ),
            (
                "a quoted example after a cited note on its line",
                "{\"events\": [{\"description\": \"a\"}]}\n[1] {\"events\": []} is the empty \
                 example.",
            ),
            (
                "a link wrapped after its bracket",
                "{\"events\": [{\"description\": \"a\"}]}\nSee [\nDaily notes](notes.md). I \
                 would use {\"events\": []} if empty.",
            ),
            (
                "a quoted example after a word and a dash",
                "{\"events\": [{\"description\": \"a\"}]}\nNote - {\"events\": []} is the empty \
                 example.",
            ),
            (
                "a quoted example after a full stop",
                r#"{"events": [{"description": "a"}]}. {"events": []} would be empty."#,
            ),
            (
                "a quoted example after a number",
                "{\"events\": [{\"description\": \"a\"}]}\n1.5 {\"events\": []} is a quote.",
            ),
        ] {
            let got = events_at(content);
            if got != Ok(a.clone()) {
                misses.push(format!("events {shape}: {got:?}"));
            }
        }
        // The claims pass reads the events its object carries, with no claim.
        let got = extract_at(
            "{\"claims\": [], \"events\": [{\"description\": \"a\"}]}\nEmpty would be {\"claims\": []}.",
        );
        if got != Ok(a.clone()) {
            misses.push(format!("extract events only: {got:?}"));
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    #[test]
    fn object_replies_with_more_text_that_keep_their_error() {
        let mut misses = Vec::new();
        for (shape, pass, content, want) in [
            (
                "truncated",
                "events",
                r#"{"events": [{"description": "a"}"#,
                "events pass failed: Expecting ',' delimiter: line 1 column 33 (char 32)",
            ),
            (
                "a first object without the key",
                "events",
                "{\"note\": 1}\n{\"events\": [{\"description\": \"a\"}]}",
                "events pass failed: Extra data: line 2 column 1 (char 12)",
            ),
            (
                "a quoted empty example first",
                "events",
                "For example `{\"events\": []}` means none. Here:\n```json\n\
                 {\"events\": [{\"description\": \"a\"}]}\n```",
                "events pass failed: Extra data: line 1 column 15 (char 14)",
            ),
            (
                "a quoted empty example first",
                "extract",
                "For example `{\"claims\": []}` means none. Here:\n```json\n\
                 {\"claims\": [{\"entity\": \"e\", \"attribute\": \"a\", \"value\": \"v\"}]}\n```",
                "extract failed: Extra data: line 1 column 15 (char 14)",
            ),
            (
                "a list before the object",
                "events",
                r#"[1] {"events": [{"description": "a"}]} see {"y": 2}"#,
                "events pass failed: Extra data: line 1 column 36 (char 35)",
            ),
            (
                "braces in the prose before the object",
                "events",
                r#"Use {braces} here: {"events": [{"description": "a"}]} done {"y": 2}"#,
                "events pass failed: Expecting property name enclosed in double quotes: line 1 column 2 (char 1)",
            ),
            (
                "two objects that both give items",
                "events",
                "{\"events\": [{\"description\": \"a\"}]}\n{\"events\": [{\"description\": \"b\"}]}",
                "events pass failed: Extra data: line 2 column 1 (char 35)",
            ),
            (
                "an example echoed before the answer",
                "events",
                "Following the format `{\"events\": [{\"description\": \"adopted a kitten\"}]}`, \
                 here:\n```json\n{\"events\": [{\"description\": \"a\"}]}\n```",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty answer on its own line",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 {\"events\": []}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a fenced empty answer",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`. \
                 Mine:\n```json\n{\"events\": []}\n```",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a bare list answer on its own line",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`, \
                 but here:\n[{\"description\": \"real\"}]",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty answer on its own line",
                "extract",
                "For example `{\"claims\": [{\"entity\": \"e\", \"attribute\": \"a\", \
                 \"value\": \"v\"}]}`.\n{\"claims\": []}",
                "extract failed: Extra data: line 1 column 62 (char 61)",
            ),
            (
                "an empty object right after the first",
                "events",
                r#"{"events": [{"description": "a"}]} {"events": []}"#,
                "events pass failed: Extra data: line 1 column 36 (char 35)",
            ),
            (
                "an example, then a list answer mid-line",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`, \
                 but mine: [{\"description\": \"real\"}]",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an item mid-line",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`, \
                 but mine: {\"description\": \"real\"}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a truncated answer mid-line",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`. \
                 Mine: {\"events\": [{\"description\": \"real\"}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an answer with no readable item mid-line",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`. \
                 Mine: {\"events\": [{\"text\": \"real\"}]}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty answer in code on its own line",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 `{\"events\": []}`",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty list over two lines",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 [\n]\nSee {x}.",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty list mid-line",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`; \
                 mine is [] (not {x}).",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "a second object mid-line that gives items",
                "events",
                r#"{"events": [{"description": "a"}]} or maybe {"events": [{"description": "b"}]}"#,
                "events pass failed: Extra data: line 1 column 36 (char 35)",
            ),
            (
                "an example, then a pretty-printed item on its own lines",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`. \
                 Mine:\n{\n  \"description\": \"real\"\n}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty object over two lines",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 {\n}\nSee {x}.",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty object on its own line",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 {}\nSee {x}.",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a list of null",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 [null]\nSee {x}.",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a truncated list mid-line",
                "events",
                r#"For example `{"events": [{"description": "adopted a kitten"}]}`, mine: [{"text": "real"}, {"text""#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an object that does not decode",
                "events",
                r#"For example `{"events": [{"description": "adopted a kitten"}]}`. Mine: {"description": "real", "x": {y}"#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty answer after a list marker",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 - {\"events\": []}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a list cut off at its bracket",
                "events",
                r#"For example `{"events": [{"description": "adopted a kitten"}]}` and {x} ["#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a list cut off after its line",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}` and \
                 {x}.\n[\nnull",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a list cut off before its first item",
                "events",
                r#"For example `{"events": [{"description": "adopted a kitten"}]}`, see {x}, mine: [{"#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty answer after a numbered marker",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 1. {\"events\": []}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty answer after a parenthesised marker",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 1) {\"events\": []}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty answer in a quote",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 > {\"events\": []}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty answer after nested markers",
                "events",
                "For example `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 1. - {\"events\": []}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a list cut off on its line",
                "events",
                r#"For example `{"events": [{"description": "adopted a kitten"}]}` and {x}. Mine: [null"#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a broken list of items before a later bracket",
                "events",
                r#"For example `{"events": [{"description": "adopted a kitten"}]}`, mine: [{"text": "real"}, 1, x] {x}"#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an answer cut off at its brace",
                "events",
                concat!(
                    r#"For example `{"events": [{"description": "adopted a kitten"}]}` and {x}. "#,
                    "Actual answer:\n{"
                ),
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an item that fails to read mid-line",
                "events",
                r#"For example `{"events": [{"description": "adopted a kitten"}]}`. Mine: {"description": "moved", "source": 1e999} {x}"#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a broken list of items before a cited note",
                "events",
                r#"For example `{"events": [{"description": "adopted a kitten"}]}`. Mine: [null, {"text": "moved"} See [Note]."#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an answer that does not begin its line",
                "events",
                r#"Sure, here you go: {"events": [{"description": "a"}]} Let me know if {you} need more."#,
                "events pass failed: Extra data: line 1 column 36 (char 35)",
            ),
            (
                "a bracket on a line before the object",
                "events",
                "[1] is the note it came from.\n{\"events\": [{\"description\": \"a\"}]}\nSee {x}.",
                "events pass failed: Extra data: line 2 column 1 (char 35)",
            ),
            (
                "an example, then an empty answer quoted mid-sentence",
                "events",
                r#"The format is `{"events": [{"description": "adopted a kitten"}]}`; mine is `{"events": []}`. See {x}."#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty answer after a label",
                "events",
                "The format is `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 Actual answer: {\"events\": []}",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an empty answer in bold",
                "events",
                "The format is `{\"events\": [{\"description\": \"adopted a kitten\"}]}`.\n\
                 **{\"events\": []}**",
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then a broken list that opens with an empty example",
                "events",
                r#"For example `{"events": [{"description": "adopted a kitten"}]}`, mine: [{"events": []}, ...] and {x}"#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an item of empty lists mid-line",
                "events",
                r#"For example `{"events": [{"description": "adopted a kitten"}]}`. Mine: {"description": []} ok"#,
                "events pass failed: Extra data: line 1 column 50 (char 49)",
            ),
            (
                "an example, then an item of empty lists mid-line",
                "extract",
                r#"For example `{"claims": [{"entity": "e", "attribute": "a", "value": "v"}]}`. Mine: {"entity": [], "attribute": [], "value": []} ok"#,
                "extract failed: Extra data: line 1 column 62 (char 61)",
            ),
            (
                "an example, then an event item mid-line",
                "extract",
                r#"For example `{"claims": [{"entity": "e", "attribute": "a", "value": "v"}]}`, but mine: {"description": "real"}"#,
                "extract failed: Extra data: line 1 column 62 (char 61)",
            ),
            (
                "an item that fails beside one that reads",
                "extract",
                "{\"claims\": [{\"entity\": \"e\", \"attribute\": \"a\", \"value\": \"v\", \
                 \"source\": 1e999}], \"events\": [{\"description\": \"x\"}]}\n\
                 Empty would be {\"claims\": []}.",
                "extract failed: Extra data: line 2 column 1 (char 113)",
            ),
            (
                "a listed item that fails beside one that reads",
                "events",
                r#"[{"description": "a", "source": 1e999}, {"description": "b"}]"#,
                "events pass failed: Extra data: line 1 column 38 (char 37)",
            ),
            (
                "a list of other objects",
                "relations",
                r#"[{"src": "a"}, {"dst": "b"}]"#,
                "extract_relations failed: Extra data: line 1 column 13 (char 12)",
            ),
        ] {
            // An example quoted mid-sentence is refused by its place alone,
            // so each such row is also checked with the example beginning
            // its line, where only the text after it can refuse the reply.
            let own_line = content.replacen("For example `", "For example:\n`", 1);
            for (place, content) in [("", content), (" (own line)", own_line.as_str())] {
                match pass_at(pass, content) {
                    Err((message, reason, error))
                        if message == want
                            && reason == "extractor_error"
                            && error == "JSONDecodeError" => {}
                    got => misses.push(format!("{pass} {shape}{place}: {got:?}")),
                }
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }
}
