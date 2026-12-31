//! The extractor calls behind the dream's post-consolidation stages
//! (`memory/dream.py`): `infer_outcomes` (1715-1748, parsed by
//! `_parse_outcome_claims` 1092-1126), the lesson calls `extract_lessons`
//! and `extract_rules` (1522-1597) over `_lessons_completion` (1445-1478)
//! and `_lesson_claims` (1480-1520), and `summarize_session` (1955-1987,
//! parsed by `_parse_digest` 1129-1153), with the helpers they read:
//! `_format_signals`, `is_rule_signal`, `_strip_rule_prefix`,
//! `_must_include`, `_missing_values` and `split_session_context`.
//!
//! Each body is the shared request ([`Compat::body`]); the replies parse
//! with Python's coercions. Where Python lets an exception escape the
//! method (a `RecursionError` from a too-deep reply in the two parsers
//! that catch only `ValueError`, an `OverflowError` from `float()` of a
//! huge integer confidence), the call returns it as
//! [`ExtractFailure::Uncaught`].

use serde_json::{Map, Value, json};

use super::extractor::{
    Cause, Compat, ExtractFailure, ExtractorError, Raised, Uncaught, confidence, field, pass_reply,
    truthy,
};
use super::prompts;
use crate::storage::{py_repr, py_strip};

/// `OUTCOMES` (`memory/lessons.py:32`).
pub const OUTCOMES: [&str; 3] = ["success", "failure", "correction"];
/// `_RULE_PREFIX`.
const RULE_PREFIX: &str = "rule:";

// ---------------------------------------------------------------------------
// Signals
// ---------------------------------------------------------------------------

/// One `outcome_signals` row as `pending_signals` reads it: `id`, the
/// `_SIGNAL_COLS` and `used_ids`.
#[derive(Debug, Clone, PartialEq)]
pub struct Signal {
    pub id: i64,
    pub task: String,
    pub outcome: String,
    pub about: Option<String>,
    pub detail: Option<String>,
    pub polarity: Option<String>,
    pub origin: Option<String>,
    pub episode_id: Option<String>,
    pub created_at: f64,
    pub used_ids: Option<Value>,
}

fn nonempty(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}

/// `_format_signals`: one line per signal, the free-text fields as Python
/// `repr()` (`!r`), an inferred signal marked.
pub fn format_signals(signals: &[Signal]) -> String {
    let mut lines = Vec::with_capacity(signals.len());
    for s in signals {
        let mut parts = vec![
            format!("[{}]", s.outcome),
            format!("task={}", py_repr(&s.task)),
        ];
        if let Some(about) = nonempty(&s.about) {
            parts.push(format!("about={}", py_repr(about)));
        }
        if let Some(detail) = nonempty(&s.detail) {
            parts.push(format!("detail={}", py_repr(detail)));
        }
        if let Some(polarity) = nonempty(&s.polarity) {
            parts.push(format!("polarity={polarity}"));
        }
        let line = parts.join(" ");
        if s.origin.as_deref() == Some("inferred") {
            lines.push(format!("[machine-inferred] {line}"));
        } else {
            lines.push(line);
        }
    }
    lines.join("\n")
}

/// Python `str.lower()` (Unicode 14, final sigma in context).
fn py_lower(s: &str) -> String {
    crate::storage::graph::py_lower(s)
}

/// `is_rule_signal`: every signal in rule mode, else one whose `about`
/// starts with `rule:` (any case, surrounding space stripped).
pub fn is_rule_signal(signal: &Signal, rule_mode: bool) -> bool {
    if rule_mode {
        return true;
    }
    let about = signal.about.as_deref().unwrap_or("");
    py_lower(py_strip(about)).starts_with(RULE_PREFIX)
}

/// `_strip_rule_prefix`: the `rule:` routing prefix and the space around
/// it dropped; None for what is left blank.
pub fn strip_rule_prefix(about: Option<&str>) -> Option<String> {
    let mut text = py_strip(about.unwrap_or("")).to_string();
    if py_lower(&text).starts_with(RULE_PREFIX) {
        let rest: String = text.chars().skip(RULE_PREFIX.chars().count()).collect();
        text = py_strip(&rest).to_string();
    }
    (!text.is_empty()).then_some(text)
}

/// `str.splitlines()`: the line boundaries Python splits on, a `\r\n`
/// counting once, no trailing empty line.
fn py_splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let boundary = matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !boundary {
            continue;
        }
        out.push(&s[start..i]);
        let mut end = i + c.len_utf8();
        if c == '\r'
            && let Some(&(j, '\n')) = it.peek()
        {
            it.next();
            end = j + 1;
        }
        start = end;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// `_must_include`: the values of the first `MUST INCLUDE: a; b` line of a
/// signal's detail (the label matched after `strip().upper()`).
pub fn must_include(detail: Option<&str>) -> Vec<String> {
    for line in py_splitlines(detail.unwrap_or("")) {
        if py_strip(line).to_uppercase().starts_with("MUST INCLUDE:") {
            let body = line.split_once(':').map_or("", |(_, b)| b);
            return body
                .split(';')
                .map(py_strip)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .collect();
        }
    }
    Vec::new()
}

/// `_missing_values`: the required values a lesson does not contain,
/// compared lowercased.
pub fn missing_values(lesson: &str, must: &[String]) -> Vec<String> {
    let low = py_lower(lesson);
    must.iter()
        .filter(|v| !low.contains(&py_lower(v)))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Parsed records
// ---------------------------------------------------------------------------

/// One inferred outcome (`_parse_outcome_claims`' dict).
#[derive(Debug, Clone, PartialEq)]
pub struct OutcomeClaim {
    pub task: String,
    pub outcome: String,
    pub about: Option<String>,
    pub detail: Option<String>,
}

impl OutcomeClaim {
    pub fn to_json(&self) -> Value {
        json!({"task": self.task, "outcome": self.outcome, "about": self.about,
               "detail": self.detail})
    }
}

/// `LessonClaim` (`memory/dream.py:83-90`).
#[derive(Debug, Clone, PartialEq)]
pub struct LessonClaim {
    pub task: String,
    pub aspect: String,
    pub lesson: String,
    pub about: Option<String>,
    pub polarity: String,
    pub outcome: String,
    pub confidence: f64,
}

impl LessonClaim {
    pub fn to_json(&self) -> Value {
        json!({"task": self.task, "aspect": self.aspect, "lesson": self.lesson,
               "about": self.about, "polarity": self.polarity, "outcome": self.outcome,
               "confidence": self.confidence})
    }
}

/// What `extract_rules` returns, with the per-call lists it leaves on the
/// extractor (`last_rule_failed_ids`, `last_rule_empty_ids`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rules {
    pub claims: Vec<LessonClaim>,
    pub failed_ids: Vec<i64>,
    pub empty_ids: Vec<i64>,
}

/// An `ExtractorError` raised by the extractor's own checks (no transport
/// chain): its message is the whole `str(exc)`.
fn raised_here(message: &str) -> ExtractorError {
    ExtractorError {
        message: message.to_string(),
        auth_failure: false,
        redacted_auth_words: false,
        cause: Cause::Other("ExtractorError".into()),
        detail: None,
        model_unserved: None,
        codex_refused: false,
        input_too_long: false,
        // The extractor's own checks of the model's reply.
        read: Some(super::extractor::ReadPart::Content),
        connected: false,
    }
}

/// `str(c.get(key, "") or "").strip() or None`.
fn opt_field(obj: &Map<String, Value>, key: &str) -> Option<String> {
    match obj.get(key) {
        Some(v) if truthy(v) => {
            let s = py_strip(&super::extractor::py_str(v)).to_string();
            (!s.is_empty()).then_some(s)
        }
        _ => None,
    }
}

/// `str(c.get(key, default)).strip()`.
fn field_or(obj: &Map<String, Value>, key: &str, default: &str) -> String {
    match obj.get(key) {
        None => default.to_string(),
        Some(_) => field(obj, key),
    }
}

/// Whether the reply has a span from a first `{` to a later last `}`. A
/// reply without one is malformed before any parse, as `content[s:e + 1]`
/// would be empty; no reading of [`pass_reply`] can yield from it either,
/// since every row is an object.
fn has_object_span(content: &str) -> bool {
    matches!((content.find('{'), content.rfind('}')), (Some(s), Some(e)) if e > s)
}

/// A reading under `except ValueError`: None for a decode failure, the
/// escaping `RecursionError` as an uncaught exception.
fn value_error(read: Result<Value, Raised>) -> Result<Option<Value>, Uncaught> {
    match read {
        Ok(v) => Ok(Some(v)),
        Err(r) if r.cause == Cause::Other("RecursionError".into()) => Err(Uncaught {
            type_name: "RecursionError",
            message: r.text,
        }),
        Err(_) => Ok(None),
    }
}

/// `_parse_outcome_claims(content, cap)`: None = malformed (retryable),
/// an empty list = nothing found, else at most `cap` claims; enum
/// violations dropped. The content is read by [`pass_reply`] under
/// `outcomes`, a bare list or a chatty object taken only when it gives at
/// least one claim.
pub fn parse_outcome_claims(
    content: &str,
    cap: i64,
) -> Result<Option<Vec<OutcomeClaim>>, Uncaught> {
    if cap <= 0 {
        return Ok(Some(Vec::new()));
    }
    if !has_object_span(content) {
        return Ok(None);
    }
    let read = pass_reply(content, &["outcomes"], |v| match v.get("outcomes") {
        Some(Value::Array(items)) => !outcome_rows(items, cap).is_empty(),
        _ => false,
    });
    let Some(parsed) = value_error(read)? else {
        return Ok(None);
    };
    let Some(raw) = parsed.as_object().and_then(|m| m.get("outcomes")) else {
        return Ok(None);
    };
    let Some(items) = raw.as_array() else {
        return Ok(None);
    };
    Ok(Some(outcome_rows(items, cap)))
}

/// The claims `_parse_outcome_claims` keeps from an `outcomes` list: a
/// stripped `task` and an outcome in the enum, at most `cap`.
fn outcome_rows(items: &[Value], cap: i64) -> Vec<OutcomeClaim> {
    let mut out = Vec::new();
    for c in items {
        let Some(c) = c.as_object() else { continue };
        let task = field(c, "task");
        let outcome = field(c, "outcome");
        if task.is_empty() || !OUTCOMES.contains(&outcome.as_str()) {
            continue;
        }
        out.push(OutcomeClaim {
            task,
            outcome,
            about: opt_field(c, "about"),
            detail: opt_field(c, "detail"),
        });
        if out.len() as i64 >= cap {
            break;
        }
    }
    out
}

/// The phrases of the digest prompt itself (`_DIGEST_PROMPT_ECHO`).
fn digest_echo() -> &'static [regex::Regex] {
    static RE: std::sync::OnceLock<Vec<regex::Regex>> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        [
            r"\bmissing detail\b.{0,100}\bcheap\b.{0,100}\binvented one\b.{0,100}\bpoison",
            concat!(
                r"\bone compact narrative paragraph\b.{0,100}\bno headings\b.{0,40}\bbullet lists\b",
                r"|\bno headings\b.{0,40}\bbullet lists\b.{0,100}\bone compact narrative paragraph\b"
            ),
            r"\bpast tense anchored to the session\b",
            r"\bhistory,? never as a claim about the present\b",
            r"\bwhat the session set out to do\b.{0,100}\bphases or steps\b",
        ]
        .iter()
        .map(|p| regex::Regex::new(&format!("(?is){p}")).expect("digest echo pattern"))
        .collect()
    })
}

/// `" ".join(s.split())`: Python's whitespace runs collapsed.
fn collapse_ws(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `_parse_digest(content, context_text=...)`: None = malformed or blank
/// (retryable), or a digest echoing the prompt's own phrases that the
/// session record does not carry. The content is read by [`pass_reply`]
/// under `digest`, a chatty object taken only when its digest is a string
/// (a blank one is refused below either way, so the gate need not check).
pub fn parse_digest(content: &str, context: Option<&str>) -> Result<Option<String>, Uncaught> {
    if !has_object_span(content) {
        return Ok(None);
    }
    let read = pass_reply(content, &["digest"], |v| {
        matches!(v.get("digest"), Some(Value::String(_)))
    });
    let Some(parsed) = value_error(read)? else {
        return Ok(None);
    };
    let Some(Value::String(digest)) = parsed.as_object().and_then(|m| m.get("digest")) else {
        return Ok(None);
    };
    if py_strip(digest).is_empty() {
        return Ok(None);
    }
    if let Some(context) = context {
        let words = collapse_ws(digest);
        let context_words = collapse_ws(context);
        let echo = !crate::mutants::active("mcp-dream-stage-digest-echo-unchecked")
            && digest_echo()
                .iter()
                .any(|p| p.is_match(&words) && !p.is_match(&context_words));
        if echo {
            return Ok(None);
        }
    }
    Ok(Some(py_strip(digest).to_string()))
}

/// Why `_lesson_claims` raised: the rule contract's own `ExtractorError`,
/// or an exception escaping it.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaimsError {
    Rule(ExtractorError),
    Uncaught(Uncaught),
}

/// `_lesson_claims(raw, force_aspect=...)`: clustering repairs enum
/// violations; a rule refuses them, and only the first rule is kept.
pub fn lesson_claims(raw: &[Value], rule: bool) -> Result<Vec<LessonClaim>, ClaimsError> {
    let mut out = Vec::new();
    for c in raw {
        let Some(c) = c.as_object() else { continue };
        let task = field(c, "task");
        let lesson = field(c, "lesson");
        if task.is_empty() || lesson.is_empty() {
            continue;
        }
        let aspect = if rule {
            "rule".to_string()
        } else {
            // `str(c.get("aspect", "") or "lesson").strip() or "lesson"`.
            let raw = match c.get("aspect") {
                Some(v) if truthy(v) => super::extractor::py_str(v),
                _ => "lesson".to_string(),
            };
            let s = py_strip(&raw).to_string();
            if s.is_empty() {
                "lesson".to_string()
            } else {
                s
            }
        };
        let about = opt_field(c, "about");
        if rule
            && (!OUTCOMES.contains(&field_or(c, "outcome", "").as_str())
                || !["+", "-"].contains(&field_or(c, "polarity", "").as_str()))
        {
            return Err(ClaimsError::Rule(raised_here(
                "rule has invalid outcome or polarity",
            )));
        }
        let polarity = if field_or(c, "polarity", "+") == "-" {
            "-"
        } else {
            "+"
        };
        let mut outcome = field_or(c, "outcome", "success");
        if !OUTCOMES.contains(&outcome.as_str()) {
            outcome = "success".into();
        }
        let conf = confidence(c, 0.6).map_err(ClaimsError::Uncaught)?;
        out.push(LessonClaim {
            task,
            aspect,
            lesson,
            about,
            polarity: polarity.into(),
            outcome,
            confidence: conf,
        });
        if rule {
            break;
        }
    }
    Ok(out)
}

/// A lesson call's reply content (`_lessons_completion`, then
/// `_lesson_claims`): read by [`pass_reply`] under `lessons`, a bare list
/// or a chatty object taken only when `_lesson_claims` keeps at least one
/// claim from it without raising, its `lessons` list (empty for any other
/// shape) read as lesson claims. A decode failure is `extract_lessons
/// failed: <cause>`.
pub(crate) fn lessons_reply(content: &str, rule: bool) -> Result<Vec<LessonClaim>, ExtractFailure> {
    let read = pass_reply(content, &["lessons"], |v| match v.get("lessons") {
        Some(Value::Array(items)) => lesson_claims(items, rule).is_ok_and(|c| !c.is_empty()),
        _ => false,
    });
    let parsed = read.map_err(|r| {
        r.reading(super::extractor::ReadPart::Content)
            .label("extract_lessons", false)
    })?;
    let raw = match parsed.get("lessons") {
        Some(Value::Array(items)) => items.as_slice(),
        _ => &[],
    };
    lesson_claims(raw, rule).map_err(|e| match e {
        ClaimsError::Rule(x) => ExtractFailure::Extractor(x),
        ClaimsError::Uncaught(u) => ExtractFailure::Uncaught(u),
    })
}

// ---------------------------------------------------------------------------
// split_session_context
// ---------------------------------------------------------------------------

/// `split_session_context(text, cap)`: sequential segments of at most
/// `cap` characters, on line boundaries where possible (a longer line is
/// hard-split), order kept.
pub fn split_session_context(text: &str, cap: i64) -> Vec<String> {
    let cap = usize::try_from(cap.max(1)).unwrap_or(usize::MAX);
    if text.chars().count() <= cap {
        return vec![text.to_string()];
    }
    let mut parts: Vec<String> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut length = 0usize;
    for line in text.split('\n') {
        let mut line: Vec<char> = line.chars().collect();
        while line.len() > cap {
            if !current.is_empty() {
                parts.push(current.join("\n"));
                current.clear();
                length = 0;
            }
            parts.push(line[..cap].iter().collect());
            line = line[cap..].to_vec();
        }
        let mut extra = line.len() + usize::from(!current.is_empty());
        if length + extra > cap && !current.is_empty() {
            parts.push(current.join("\n"));
            current.clear();
            length = 0;
            extra = line.len();
        }
        current.push(line.into_iter().collect());
        length += extra;
    }
    if !current.is_empty() {
        parts.push(current.join("\n"));
    }
    parts
}

// ---------------------------------------------------------------------------
// The calls
// ---------------------------------------------------------------------------

impl Compat {
    /// The `infer_outcomes` request body.
    pub fn infer_body(&self, context: &str) -> String {
        self.body(prompts::OUTCOME_INFER_SYSTEM_PROMPT, context)
    }

    /// `infer_outcomes(context_text, cap=...)`: a transport failure is an
    /// `ExtractorError`, a malformed reply `Ok(None)`.
    pub async fn infer_outcomes(
        &self,
        context: &str,
        cap: i64,
    ) -> Result<Option<Vec<OutcomeClaim>>, ExtractFailure> {
        let content = self
            .content(self.infer_body(context))
            .await
            .map_err(|e| e.label("infer_outcomes", false))?;
        Ok(parse_outcome_claims(&content, cap)?)
    }

    /// `_lessons_completion(system, user)` then `_lesson_claims`: the
    /// reply's content read by [`lessons_reply`].
    async fn lessons_completion(
        &self,
        system: &str,
        user: &str,
        rule: bool,
    ) -> Result<Vec<LessonClaim>, ExtractFailure> {
        let content = self
            .content(self.body(system, user))
            .await
            .map_err(|e| e.label("extract_lessons", false))?;
        lessons_reply(&content, rule)
    }

    /// The clustering request body (`extract_lessons`).
    pub fn lessons_body(&self, signals: &[Signal]) -> String {
        self.body(prompts::LESSON_SYSTEM_PROMPT, &format_signals(signals))
    }

    /// `extract_lessons(signals)`: one batched call under the clustering
    /// prompt.
    pub async fn extract_lessons(
        &self,
        signals: &[Signal],
    ) -> Result<Vec<LessonClaim>, ExtractFailure> {
        if signals.is_empty() {
            return Ok(Vec::new());
        }
        self.lessons_completion(
            prompts::LESSON_SYSTEM_PROMPT,
            &format_signals(signals),
            false,
        )
        .await
    }

    /// One rule call under the rule prompt.
    async fn rule_call(&self, user: &str) -> Result<Vec<LessonClaim>, ExtractFailure> {
        self.lessons_completion(prompts::RULE_LESSON_SYSTEM_PROMPT, user, true)
            .await
    }

    /// `extract_rules(signals)`: one call per signal, a retry naming the
    /// required values a rule dropped, per-signal failures listed; only a
    /// batch whose every call failed raises. An exception other than an
    /// `ExtractorError` escapes the whole call, as in Python.
    pub async fn extract_rules(&self, signals: &[Signal]) -> Result<Rules, ExtractFailure> {
        let mut out = Rules::default();
        let mut first_error: Option<String> = None;
        for s in signals {
            let user = format_signals(std::slice::from_ref(s));
            let must = must_include(s.detail.as_deref());
            let attempt: Result<Vec<LessonClaim>, ExtractFailure> = async {
                let mut claims = self.rule_call(&user).await?;
                if !must.is_empty() && !claims.is_empty() {
                    let missing = missing_values(&claims[0].lesson, &must);
                    if !missing.is_empty()
                        && !crate::mutants::active("mcp-dream-stage-rule-no-retry")
                    {
                        let nudge = format!(
                            "{user}\n\nYour previous rule omitted these values, which must \
                             appear verbatim: {}. Reply again with the complete rule.",
                            missing.join("; ")
                        );
                        claims = self.rule_call(&nudge).await?;
                        if claims.is_empty() {
                            return Err(raised_here("rule retry returned no rule").into());
                        }
                    }
                }
                if let Some(first) = claims.first() {
                    if !missing_values(&first.lesson, &must).is_empty() {
                        return Err(raised_here("rule omitted required values").into());
                    }
                    let polarity = match nonempty(&s.polarity) {
                        Some(p) => Some(p),
                        None => match s.outcome.as_str() {
                            "success" => Some("+"),
                            "failure" => Some("-"),
                            _ => None,
                        },
                    };
                    if first.outcome != s.outcome || polarity.is_some_and(|p| first.polarity != p) {
                        return Err(raised_here("rule contradicts the source verdict").into());
                    }
                }
                Ok(claims)
            }
            .await;
            let claims = match attempt {
                Ok(claims) => claims,
                Err(ExtractFailure::Extractor(e)) => {
                    out.failed_ids.push(s.id);
                    first_error.get_or_insert(e.message);
                    continue;
                }
                Err(uncaught) => return Err(uncaught),
            };
            if claims.is_empty() {
                out.empty_ids.push(s.id);
            }
            if let Some(mut c) = claims.into_iter().next() {
                c.about = strip_rule_prefix(c.about.as_deref())
                    .or_else(|| strip_rule_prefix(s.about.as_deref()));
                out.claims.push(c);
            }
        }
        if !signals.is_empty() && out.failed_ids.len() == signals.len() {
            return Err(raised_here(&format!(
                "extract_rules failed for every signal: {}",
                first_error.unwrap_or_default()
            ))
            .into());
        }
        Ok(out)
    }

    /// `_DIGEST_SYSTEM_PROMPT.format(target_chars=int(target_chars))`.
    pub fn digest_system(target_chars: i64) -> String {
        format!(
            "{}{target_chars}{}",
            prompts::DIGEST_SYSTEM_PROMPT_HEAD,
            prompts::DIGEST_SYSTEM_PROMPT_TAIL
        )
    }

    /// The `summarize_session` request body.
    pub fn digest_body(&self, context: &str, target_chars: i64) -> String {
        self.body(&Self::digest_system(target_chars), context)
    }

    /// `summarize_session(context_text, target_chars=...)`: a transport
    /// failure is an `ExtractorError`, a malformed or blank reply `Ok(None)`.
    pub async fn summarize_session(
        &self,
        context: &str,
        target_chars: i64,
    ) -> Result<Option<String>, ExtractFailure> {
        let content = self
            .content(self.digest_body(context, target_chars))
            .await
            .map_err(|e| e.label("summarize_session", false))?;
        Ok(parse_digest(&content, Some(context))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(id: i64, about: Option<&str>, detail: Option<&str>) -> Signal {
        Signal {
            id,
            task: "deploy".into(),
            outcome: "success".into(),
            about: about.map(str::to_string),
            detail: detail.map(str::to_string),
            polarity: None,
            origin: None,
            episode_id: None,
            created_at: 1.0,
            used_ids: None,
        }
    }

    #[test]
    fn signals_format_with_python_repr() {
        let mut a = signal(1, Some("it's"), Some("line\nbreak \u{378}"));
        a.polarity = Some("-".into());
        a.origin = Some("inferred".into());
        let mut b = signal(2, Some(""), None);
        b.task = "say \"hi\" and 'bye'".into();
        assert_eq!(
            format_signals(&[a, b]),
            "[machine-inferred] [success] task='deploy' about=\"it's\" \
             detail='line\\nbreak \\u0378' polarity=-\n\
             [success] task='say \"hi\" and \\'bye\\''"
        );
    }

    #[test]
    fn rule_routing_and_required_values() {
        assert!(is_rule_signal(
            &signal(1, Some("  RULE: checkout"), None),
            false
        ));
        assert!(!is_rule_signal(&signal(1, Some("rules"), None), false));
        assert!(is_rule_signal(&signal(1, None, None), true));
        assert_eq!(
            strip_rule_prefix(Some(" Rule:  checkout ")),
            Some("checkout".into())
        );
        assert_eq!(strip_rule_prefix(Some("rule:  ")), None);
        assert_eq!(strip_rule_prefix(None), None);
        assert_eq!(
            must_include(Some(
                "context\r\n  must include: Alpha; ;beta ;\nMUST INCLUDE: x"
            )),
            vec!["Alpha".to_string(), "beta".to_string()]
        );
        assert_eq!(must_include(Some("no list here")), Vec::<String>::new());
        let must = vec!["ALPHA".to_string(), "Gamma".to_string()];
        assert_eq!(missing_values("use alpha first", &must), vec!["Gamma"]);
    }

    #[test]
    fn session_context_splits_on_lines_and_hard_splits_long_ones() {
        assert_eq!(split_session_context("abc", 5), vec!["abc"]);
        assert_eq!(
            split_session_context("aa\nbb\ncc", 5),
            vec!["aa\nbb".to_string(), "cc".to_string()]
        );
        assert_eq!(
            split_session_context("abcdefgh\nij", 4),
            vec!["abcd".to_string(), "efgh".to_string(), "ij".to_string()]
        );
        // Expected values: Python's split_session_context.
        assert_eq!(
            split_session_context("x\nabcdefgh", 4),
            vec!["x".to_string(), "abcd".to_string(), "efgh".to_string()]
        );
        assert_eq!(split_session_context("é\né", 0), vec!["é", "é"]);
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

    fn signals(v: &Value) -> Vec<Signal> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| Signal {
                id: s["id"].as_i64().unwrap(),
                task: s["task"].as_str().unwrap().into(),
                outcome: s["outcome"].as_str().unwrap().into(),
                about: s["about"].as_str().map(str::to_string),
                detail: s["detail"].as_str().map(str::to_string),
                polarity: s["polarity"].as_str().map(str::to_string),
                origin: s["origin"].as_str().map(str::to_string),
                episode_id: s["episode_id"].as_str().map(str::to_string),
                created_at: s["created_at"].as_f64().unwrap(),
                used_ids: None,
            })
            .collect()
    }

    /// One reply per model call, in order, as the oracle's endpoint
    /// answered; each request body recorded. It has no `/models` page, which
    /// the daemon may look for after a failed call.
    fn serve_queue(
        replies: Vec<(u16, Vec<u8>)>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 65536];
                let body_at;
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .map_or(0, |v| v.trim().parse().unwrap_or(0));
                        if buf.len() >= end + 4 + len || n == 0 {
                            body_at = end + 4;
                            break;
                        }
                    } else if n == 0 {
                        return;
                    }
                }
                if buf.starts_with(b"GET /v1/models ") {
                    let none = b"HTTP/1.1 404 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = s.write_all(none);
                    continue;
                }
                seen2
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[body_at..]).into_owned());
                let (status, body) = replies.next().unwrap_or((
                    200,
                    br#"{"choices":[{"message":{"content":"{\"outcomes\": []}"}}]}"#.to_vec(),
                ));
                let reason = if status == 500 {
                    "Internal Server Error"
                } else {
                    "OK"
                };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&body);
            }
        });
        (format!("http://127.0.0.1:{port}/v1"), seen)
    }

    fn queue(case: &Value) -> Vec<(u16, Vec<u8>)> {
        case["queue"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let body = r[1]
                    .as_str()
                    .unwrap()
                    .chars()
                    .map(|c| c as u32 as u8)
                    .collect();
                (r[0].as_u64().unwrap() as u16, body)
            })
            .collect()
    }

    /// Run one golden call; `Ok(json text)` or `Err(str(exc))`.
    async fn call(ex: &Compat, case: &Value) -> Result<String, String> {
        let arg = &case["arg"];
        let text = |e: ExtractFailure| match e {
            ExtractFailure::Extractor(x) => x.message,
            ExtractFailure::Uncaught(u) => u.message,
        };
        let got: Value = match case["method"].as_str().unwrap() {
            "infer" => {
                let r = ex
                    .infer_outcomes(arg.as_str().unwrap(), case["extra"].as_i64().unwrap())
                    .await
                    .map_err(text)?;
                r.map_or(Value::Null, |v| {
                    Value::Array(v.iter().map(OutcomeClaim::to_json).collect())
                })
            }
            "lessons" => Value::Array(
                ex.extract_lessons(&signals(arg))
                    .await
                    .map_err(text)?
                    .iter()
                    .map(LessonClaim::to_json)
                    .collect(),
            ),
            "rules" => {
                let r = ex.extract_rules(&signals(arg)).await.map_err(text)?;
                json!({"claims": r.claims.iter().map(LessonClaim::to_json).collect::<Vec<_>>(),
                       "failed": r.failed_ids, "empty": r.empty_ids})
            }
            _ => json!(
                ex.summarize_session(arg.as_str().unwrap(), case["extra"].as_i64().unwrap())
                    .await
                    .map_err(text)?
            ),
        };
        Ok(crate::pyjson::dumps(&got))
    }

    #[tokio::test]
    async fn stage_bodies_match_python_byte_for_byte() {
        let g = golden();
        let cases = g["stage_bodies"].as_array().unwrap();
        assert_eq!(cases.len(), 10);
        for case in cases {
            let rules_queue = if case["method"] == "rules" {
                // The golden's reply sequence: a rule missing a value, then the
                // complete rule.
                let rule = |lesson: &str| {
                    let content = json!({"lessons": [{"task": "refund", "lesson": lesson,
                        "about": "rule: x", "polarity": "+", "outcome": "success",
                        "confidence": 0.9}]})
                    .to_string();
                    let env = json!({"choices": [{"message": {"content": content}}]});
                    (200u16, env.to_string().into_bytes())
                };
                vec![
                    rule("WHEN refund THEN use Alpha"),
                    rule("WHEN refund THEN use Alpha and BETA"),
                ]
            } else {
                Vec::new()
            };
            let (base, seen) = serve_queue(rules_queue);
            let ex = ctor(case["ctor"].as_str().unwrap(), &base);
            let _ = call(&ex, case).await;
            let want: Vec<String> = case["bodies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b.as_str().unwrap().to_string())
                .collect();
            assert_eq!(
                *seen.lock().unwrap(),
                want,
                "{} {}",
                case["ctor"],
                case["method"]
            );
        }
    }

    #[tokio::test]
    async fn stage_replies_parse_and_fail_as_python() {
        let g = golden();
        for case in g["stage_replies"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let (base, _) = serve_queue(queue(case));
            let got = call(&ctor("primary", &base), case).await;
            match (&case["ok"], &case["error"], got) {
                (Value::String(want), _, Ok(text)) => assert_eq!(&text, want, "{name}"),
                (_, Value::String(want), Err(text)) => assert_eq!(&text, want, "{name}"),
                (_, _, other) => panic!("{name}: {other:?}"),
            }
        }
    }

    #[test]
    fn digest_echo_is_refused_unless_the_record_carries_it() {
        let reply = "{\"digest\": \"In this session it was written in past tense anchored to \
                     the session.\"}";
        assert_eq!(parse_digest(reply, Some("plain record")), Ok(None));
        assert!(
            parse_digest(
                reply,
                Some("we use past   tense anchored to the session here")
            )
            .unwrap()
            .is_some()
        );
        assert_eq!(parse_digest("{\"digest\": \"  \"}", None), Ok(None));
        assert_eq!(
            parse_digest("x {\"digest\": \" ok \"} y", None),
            Ok(Some("ok".into()))
        );
    }

    // ---- Replies that are a bare list or a chatty object (#2197) ----------
    //
    // The judge, lesson, outcome and digest calls once cut a reply from its
    // first `{` to its last `}`. The shapes below are the ones #2197 records
    // from those code paths; they are synthetic, not captured provider
    // output. Each stage's reading of a reply's content is pure, so no
    // server is needed.

    use super::super::extractor::loads;
    use super::super::{candidates, curation_judge, extractor, judge, queue_judges};
    use crate::pyjson;
    use std::collections::HashSet;

    /// The five judges that share `judge_request`, by label.
    const JUDGES: [&str; 5] = [
        "judge_merges",
        "judge_junk",
        "judge_links",
        "judge_slot_pairs",
        "judge_candidates",
    ];

    /// Every stage under test: the five judges, the two lesson calls, the
    /// outcome inference and the digest.
    fn stages() -> Vec<&'static str> {
        let mut out = JUDGES.to_vec();
        out.extend(["lessons", "rules", "outcomes", "digest"]);
        out
    }

    /// The key each stage asks for.
    fn key_of(stage: &str) -> &'static str {
        match stage {
            "lessons" | "rules" => "lessons",
            "outcomes" => "outcomes",
            "digest" => "digest",
            _ => "verdicts",
        }
    }

    /// Two rows each stage's own parser reads (a digest has no rows).
    fn rows_of(stage: &str) -> Value {
        match stage {
            "lessons" | "rules" => json!([
                {"task": "deploy engine", "aspect": "approach", "lesson": "check disk first",
                 "about": "deploys", "polarity": "+", "outcome": "success", "confidence": 0.8},
                {"task": "run suite", "aspect": "pitfall", "lesson": "never pipe the run",
                 "polarity": "-", "outcome": "failure", "confidence": 0.7}
            ]),
            "outcomes" => json!([
                {"task": "deploy engine", "outcome": "success", "about": "deploys",
                 "detail": "health green"},
                {"task": "run suite", "outcome": "failure"}
            ]),
            // "leave" is the one verdict every judge accepts.
            _ => json!([
                {"id": 1, "verdict": "leave", "confidence": 0.9, "note": "inconclusive"},
                {"id": 2, "verdict": "leave", "confidence": 0.4, "note": "unsure"}
            ]),
        }
    }

    /// The pairs the candidate judge was shown, numbered as the rows are.
    fn candidate_rows() -> Vec<Map<String, Value>> {
        [1, 2]
            .iter()
            .map(|n| {
                let mut m = Map::new();
                m.insert("n".into(), json!(n));
                m.insert("src".into(), json!("a"));
                m.insert("dst".into(), json!("b"));
                m
            })
            .collect()
    }

    fn shown<T: std::fmt::Debug, E: std::fmt::Debug>(r: Result<T, E>) -> Result<String, String> {
        r.map(|v| format!("{v:?}")).map_err(|e| format!("{e:?}"))
    }

    /// The judge's own row parser over a `verdicts` list, each row it
    /// keeps as text, so an empty parse stays empty.
    fn judge_rows(stage: &str, raw: &[Value]) -> Result<Vec<String>, String> {
        fn each<T: std::fmt::Debug>(r: Result<Vec<T>, String>) -> Result<Vec<String>, String> {
            r.map(|v| v.iter().map(|x| format!("{x:?}")).collect())
        }
        let known: HashSet<usize> = [1, 2].into();
        match stage {
            "judge_merges" => each(judge::parse_merge_verdicts(raw, &known)),
            "judge_junk" => each(queue_judges::parse_junk_verdicts(raw, &known)),
            "judge_links" => each(queue_judges::parse_link_verdicts(raw, &known)),
            "judge_slot_pairs" => each(curation_judge::parse_slot_verdicts(raw, &known)),
            _ => each(candidates::parse_candidate_verdicts(raw, &candidate_rows())),
        }
    }

    /// The effect each judge's call declares, read from the constant the
    /// call itself passes.
    fn effect_of(stage: &str) -> extractor::JudgeEffect {
        match stage {
            "judge_merges" => judge::MERGE_EFFECT,
            "judge_junk" => queue_judges::JUNK_EFFECT,
            "judge_links" => queue_judges::LINK_EFFECT,
            "judge_slot_pairs" => curation_judge::SLOT_EFFECT,
            _ => candidates::CANDIDATE_EFFECT,
        }
    }

    /// Whether `stage` is a judge whose accepted verdict can delete, fold,
    /// merge or supersede data.
    fn destructive(stage: &str) -> bool {
        JUDGES.contains(&stage) && effect_of(stage) == extractor::JudgeEffect::Destructive
    }

    /// `stage`'s reading of a reply's content, as its call applies it once
    /// the reply's envelope is read: its rows, or its failure, as text.
    fn stage_at(stage: &str, content: &str) -> Result<String, String> {
        match stage {
            "lessons" => shown(lessons_reply(content, false)),
            "rules" => shown(lessons_reply(content, true)),
            "outcomes" => shown(parse_outcome_claims(content, 3)),
            "digest" => shown(parse_digest(content, None)),
            _ => shown(extractor::judge_reply(
                content,
                stage,
                effect_of(stage),
                |raw| judge_rows(stage, raw),
            )),
        }
    }

    /// Each stage's reading as it was before #2197: the content cut from
    /// its first `{` to its last `}`, then the stage's own key and rows.
    /// The oracle for every reply the fix must leave unchanged.
    fn legacy_at(stage: &str, content: &str) -> Result<String, String> {
        let span = match (content.find('{'), content.rfind('}')) {
            (Some(s), Some(e)) if e > s => Some(&content[s..=e]),
            _ => None,
        };
        let cut = span.unwrap_or(content);
        let raw = |parsed: &Value, key: &str| match parsed.get(key) {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        };
        if JUDGES.contains(&stage) {
            return match loads(cut) {
                Err(e) => shown::<Vec<String>, _>(Err(e.label(stage, false).message)),
                Ok(parsed) => shown(judge_rows(stage, &raw(&parsed, "verdicts"))),
            };
        }
        match stage {
            "lessons" | "rules" => {
                let parsed = loads(cut).map_err(|r| {
                    ExtractFailure::from(
                        r.reading(extractor::ReadPart::Content)
                            .label("extract_lessons", false),
                    )
                });
                let parsed = match parsed {
                    Ok(p) => p,
                    Err(e) => return shown::<(), _>(Err(e)),
                };
                shown(
                    lesson_claims(&raw(&parsed, "lessons"), stage == "rules").map_err(
                        |e| match e {
                            ClaimsError::Rule(x) => ExtractFailure::Extractor(x),
                            ClaimsError::Uncaught(u) => ExtractFailure::Uncaught(u),
                        },
                    ),
                )
            }
            "outcomes" => {
                let Some(span) = span else {
                    return shown::<_, Uncaught>(Ok(None::<Vec<OutcomeClaim>>));
                };
                shown(value_error(loads(span)).map(|parsed| {
                    let items = parsed?.get("outcomes")?.as_array()?.clone();
                    Some(outcome_rows(&items, 3))
                }))
            }
            _ => {
                let Some(span) = span else {
                    return shown::<_, Uncaught>(Ok(None::<String>));
                };
                shown(value_error(loads(span)).map(|parsed| {
                    let digest = parsed?.get("digest")?.as_str()?.to_string();
                    let digest = py_strip(&digest).to_string();
                    (!digest.is_empty()).then_some(digest)
                }))
            }
        }
    }

    /// `stage`'s answer object around `rows`, as the prompt asks for it.
    fn object(stage: &str, rows: &Value) -> Value {
        if stage == "digest" {
            return json!({"digest": "In this session the user deployed the engine."});
        }
        json!({key_of(stage): rows})
    }

    /// Pretty-printed JSON as a model writes it: two-space indent.
    fn pretty(v: &Value) -> String {
        let mut out = Vec::new();
        let fmt = serde_json::ser::PrettyFormatter::with_indent(b"  ");
        let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
        serde::Serialize::serialize(v, &mut ser).unwrap();
        String::from_utf8(out).unwrap()
    }

    /// What `stage` reads from its answer object around `rows`, checked
    /// not to be empty, so no comparison against it passes vacuously.
    fn want(stage: &str, rows: &Value) -> Result<String, String> {
        let got = stage_at(stage, &pyjson::dumps(&object(stage, rows)));
        let text = got.clone().unwrap_or_else(|e| panic!("{stage}: {e}"));
        assert!(
            !matches!(text.as_str(), "[]" | "None" | "Some([])"),
            "{stage}: the answer object reads as nothing"
        );
        got
    }

    /// The stages whose reply to `render(rows)` did not read as the answer
    /// object around the same rows, so one run names every miss. A reply
    /// with text around its list (`whole` false) keeps the legacy cut's
    /// result at a destructive judge.
    fn bare_list_misses(
        shape: &str,
        one: bool,
        whole: bool,
        render: impl Fn(&Value) -> String,
    ) -> Vec<String> {
        let mut misses = Vec::new();
        for stage in stages() {
            if stage == "digest" {
                continue;
            }
            let mut rows = rows_of(stage);
            if one {
                rows = json!([rows[0].clone()]);
            }
            let content = render(&rows);
            let got = stage_at(stage, &content);
            let expected = if !whole && destructive(stage) {
                legacy_at(stage, &content)
            } else {
                want(stage, &rows)
            };
            if got != expected {
                misses.push(format!("{stage} {shape}: {got:?}"));
            }
        }
        misses
    }

    #[test]
    fn a_bare_list_reply_is_each_stage_s_rows() {
        let mut misses = bare_list_misses("pretty-printed", false, true, pretty);
        misses.extend(bare_list_misses("one-line", false, true, pyjson::dumps));
        misses.extend(bare_list_misses("fenced", false, true, |v| {
            format!("```json\n{}\n```", pretty(v))
        }));
        misses.extend(bare_list_misses("fenced after prose", false, false, |v| {
            format!("Here they are:\n```json\n{}\n```", pretty(v))
        }));
        assert!(misses.is_empty(), "{misses:#?}");
    }

    #[test]
    fn a_one_item_bare_list_reply_is_that_row_not_a_skipped_row() {
        // A judge that read nothing stamps every row a zero-confidence
        // leave ("model returned no verdict"); lessons and outcomes that
        // read nothing are lost. The one row must be read instead.
        let mut misses = bare_list_misses("one item", true, true, pyjson::dumps);
        misses.extend(bare_list_misses("one item pretty", true, true, pretty));
        assert!(misses.is_empty(), "{misses:#?}");
    }

    /// A fenced answer object, then prose that holds a `}`: for the list
    /// stages a quoted empty example, for the digest placeholders (an empty
    /// `{}` among them, which only the digest's gate tells from an answer).
    fn chatty(stage: &str, rows: &Value) -> String {
        let quoted = if stage == "digest" {
            "kept it to one paragraph and left out the {session} and {} placeholders".to_string()
        } else {
            format!(
                "would have answered `{{\"{}\": []}}` if nothing had qualified",
                key_of(stage)
            )
        };
        format!(
            "```json\n{}\n```\n\nI {quoted}.",
            pyjson::dumps(&object(stage, rows))
        )
    }

    #[test]
    fn a_fenced_object_followed_by_prose_with_a_brace_is_read() {
        // Every stage but a destructive judge reads it; a destructive judge
        // keeps the cut's error, as it did before.
        let mut misses = Vec::new();
        for stage in stages() {
            let rows = json!([rows_of(stage)[0].clone()]);
            let content = chatty(stage, &rows);
            // The legacy cut ran into the prose and failed, or read nothing.
            let old = legacy_at(stage, &content);
            assert_ne!(old, want(stage, &rows), "{stage}");
            let got = stage_at(stage, &content);
            let expected = if destructive(stage) {
                old
            } else {
                want(stage, &rows)
            };
            if got != expected {
                misses.push(format!("{stage}: {got:?}"));
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    #[test]
    fn judge_effects_follow_what_an_accepted_verdict_can_do() {
        use extractor::JudgeEffect::{Additive, Destructive};
        // Merge (an accept merges two entities), junk (a delete removes an
        // entity) and slot (a duplicate folds and supersedes a fact) are
        // destructive; link (an accept adds or revives one edge) and
        // candidate (a propose files a proposal for review) are not.
        let effects: Vec<_> = JUDGES.iter().map(|j| (*j, effect_of(j))).collect();
        assert_eq!(
            effects,
            vec![
                ("judge_merges", Destructive),
                ("judge_junk", Destructive),
                ("judge_links", Additive),
                ("judge_slot_pairs", Destructive),
                ("judge_candidates", Additive),
            ]
        );
    }

    /// A verdict each judge acts on: the destructive one for a destructive
    /// judge (merge, delete, fold), an applying one for the others.
    fn acting_verdict(stage: &str) -> Value {
        match stage {
            "judge_merges" => json!({"id": 1, "verdict": "accept", "confidence": 0.95}),
            "judge_junk" => json!({"id": 1, "verdict": "delete", "confidence": 0.95}),
            "judge_slot_pairs" => {
                json!({"id": 1, "verdict": "duplicate", "keep": "a", "confidence": 0.95})
            }
            "judge_links" => json!({"id": 1, "verdict": "accept", "confidence": 0.95}),
            _ => json!({"id": 1, "verdict": "propose", "relation": "uses", "confidence": 0.95}),
        }
    }

    #[test]
    fn an_example_before_an_inline_empty_answer_never_acts_at_a_destructive_judge() {
        // A line-start example verdict, then an empty answer quoted
        // mid-sentence. Read, the example would merge, delete or fold; the
        // cut failed with Extra data, and a destructive judge keeps that
        // error (the tick answers judged 0 and tries again). A judge that
        // only adds reads it as the tolerant reader does.
        let mut misses = Vec::new();
        for stage in JUDGES {
            let example = json!({"verdicts": [acting_verdict(stage)]});
            let content = format!(
                "Example:\n{}\nActual answer: {{\"verdicts\": []}}",
                crate::pyjson::dumps(&example)
            );
            let (got, old) = (stage_at(stage, &content), legacy_at(stage, &content));
            assert!(
                old.as_ref().is_err_and(|e| e.contains("Extra data")),
                "{stage}: {old:?}"
            );
            let read = stage_at(stage, &crate::pyjson::dumps(&example));
            let expected = if destructive(stage) { old } else { read };
            if got != expected {
                misses.push(format!("{stage}: {got:?}"));
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    /// A list of `stage`'s acting verdict, pretty-printed when `wide`, in
    /// `frame` (`{}` stands for the list).
    fn listed(stage: &str, frame: &str, wide: bool) -> String {
        let rows = json!([acting_verdict(stage)]);
        let list = if wide {
            pretty(&rows)
        } else {
            pyjson::dumps(&rows)
        };
        frame.replace("{}", &list)
    }

    /// What `stage` reads from its acting verdict in an answer object,
    /// checked to act, so no comparison against it passes vacuously.
    fn acted(stage: &str) -> Result<String, String> {
        let object = pyjson::dumps(&json!({"verdicts": [acting_verdict(stage)]}));
        let got = stage_at(stage, &object);
        assert!(
            got.as_ref().is_ok_and(|rows| rows != "[]"),
            "{stage}: {got:?}"
        );
        got
    }

    /// Replies that are wholly a bare list: whitespace around it, or one
    /// code fence with or without a language tag.
    const WHOLE_LISTS: [&str; 7] = [
        "{}",
        "  \n{}\n\n",
        "```json\n{}\n```",
        "```\n{}\n```",
        "\n```json\n{}\n```\n",
        "```json  \r\n{}\r\n```\r\n",
        "\t```rust\n{}\n```",
    ];

    /// Replies whose bare list is not the whole reply: prose, a mark or a
    /// fence that is not one whole code fence before or after it.
    const FRAMED_LISTS: [&str; 17] = [
        "A delete would look like {} but none of these qualify.",
        "Here they are:\n{}",
        "Here they are:\n```json\n{}\n```",
        "{}\nThose are my verdicts.",
        "{}.",
        "\u{feff}{}",
        "```json\n{}",
        "{}\n```",
        "````json\n{}\n````",
        "~~~json\n{}\n~~~",
        "```json title\n{}\n```",
        "```json {}\n```",
        "```json\n{}```",
        "```json\n{}\n```\n```",
        "```json\n{}\n``` done",
        "> {}",
        "- {}",
    ];

    #[test]
    fn a_bare_list_that_is_the_whole_reply_reads_at_every_judge() {
        // Shape 1 stays read at destructive and additive judges alike when
        // the list is the whole reply, so no prose can be quoting it.
        let mut misses = Vec::new();
        for stage in JUDGES {
            for frame in WHOLE_LISTS {
                for wide in [false, true] {
                    let got = stage_at(stage, &listed(stage, frame, wide));
                    if got != acted(stage) {
                        misses.push(format!("{stage} {frame:?} wide={wide}: {got:?}"));
                    }
                }
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    #[test]
    fn a_list_that_is_not_the_whole_reply_never_acts_at_a_destructive_judge() {
        // A list quoted in a sentence may be an example the model gave of a
        // verdict it did not mean. Read, it would merge, delete or fold. The
        // cut reads its one item, which carries no `verdicts`, so every row
        // was stamped a leave and marked judged; a destructive judge now
        // refuses it with an error, so the rows stay pending (#2286). A
        // judge that only adds reads it as the tolerant reader does.
        let mut misses = Vec::new();
        for stage in JUDGES {
            for frame in FRAMED_LISTS {
                for wide in [false, true] {
                    let content = listed(stage, frame, wide);
                    let (got, old) = (stage_at(stage, &content), legacy_at(stage, &content));
                    assert_ne!(old, acted(stage), "{stage} {frame:?}: the cut acts");
                    let ok = if destructive(stage) {
                        refused(stage, &got)
                    } else {
                        got == acted(stage)
                    };
                    if !ok {
                        misses.push(format!("{stage} {frame:?} wide={wide}: {got:?}"));
                    }
                }
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    // ---- A cut that is not the whole reply (#2286) ------------------------
    //
    // A destructive judge (merge, junk, slot) reads its reply's cut, the
    // text from the first `{` to the last `}`, only when the cut is the
    // whole reply; any text around it may make the cut an example, a quoted
    // prompt or a draft the model revised. Synthetic shapes, not captured
    // provider output.

    /// The judge setting a refusal names to turn `stage` off.
    fn mode_key(stage: &str) -> &'static str {
        match stage {
            "judge_merges" => "memory.deep_dream.judge_mode to off",
            "judge_junk" => "memory.deep_dream.junk_judge_mode to off",
            "judge_slot_pairs" => "memory.deep_dream.curation_judge_mode to off",
            _ => unreachable!("{stage} never refuses"),
        }
    }

    /// Whether `got` is `stage`'s refusal of a reply that is not wholly its
    /// answer: an error (never an empty reading, which would stamp every
    /// row a leave and mark it judged) naming the cause and the settings.
    fn refused(stage: &str, got: &Result<String, String>) -> bool {
        // `stage_at` shows a judge's error as `{e:?}`: quoted, and with no
        // quote or backslash inside this text, otherwise unchanged.
        let unquoted = |e: &String| {
            e.strip_prefix('"')
                .and_then(|e| e.strip_suffix('"'))
                .map(str::to_string)
        };
        got.as_ref().err().and_then(unquoted).is_some_and(|e| {
            e.starts_with(&format!(
                "{stage} failed: the reply has text around its JSON, so its answer cannot be \
                 told from an example;"
            )) && e.contains(
                "memory.deep_dream.judge_url with judge_model; without judge_url the judges use \
                 the dream extractor's model",
            ) && e.contains(mode_key(stage))
                && e.ends_with("shadow mode reads replies the same way")
        })
    }

    /// An example verdict for `stage` that would act, as a model echoes it.
    fn example(stage: &str) -> String {
        pyjson::dumps(&json!({"verdicts": [acting_verdict(stage)]}))
    }

    /// Replies that hold an example, a draft or a quote beside the answer
    /// (`{x}` stands for an acting example verdict), which the legacy cut
    /// reads as the answer: each must never act at a destructive judge.
    const ECHOED: [&str; 7] = [
        "Example: {x}\nMy answer: []",
        "Example:\n{x}\n\nMine:\n[]",
        "For example {x}. None of these qualify.",
        "A delete would look like:\n{x}\nNone of these qualify, so I return nothing.",
        "<think>Draft: {x}</think>\n[]",
        "<think>\n{x}\n</think>\nOn reflection, no verdicts.",
        "Here is the format you asked for: {x}",
    ];

    #[test]
    fn an_echoed_example_before_an_answer_with_no_brace_never_deletes() {
        // The issue's regression test, as #2286 records it.
        let known: HashSet<usize> = [1, 2].into();
        for content in [
            "Example: {\"verdicts\": [{\"id\": 1, \"verdict\": \"delete\", \"confidence\": 0.95}]}\nMy answer: []",
            "Example:\n{\"verdicts\": [{\"id\": 1, \"verdict\": \"delete\", \"confidence\": 0.95}]}\n\nMine:\n[]",
        ] {
            let got =
                extractor::judge_reply(content, "judge_junk", queue_judges::JUNK_EFFECT, |raw| {
                    queue_judges::parse_junk_verdicts(raw, &known)
                });
            assert!(
                !got.as_ref()
                    .is_ok_and(|v| v.iter().any(|v| v.verdict == "delete")),
                "{content:?} -> {got:?}"
            );
        }
    }

    #[test]
    fn an_echoed_example_or_draft_never_acts_at_a_destructive_judge() {
        // Rung 4 at every destructive judge: the legacy cut acts on the
        // example (merge, delete or fold), and the judge now refuses it.
        let mut misses = Vec::new();
        for stage in JUDGES.into_iter().filter(|s| destructive(s)) {
            for frame in ECHOED {
                let content = frame.replace("{x}", &example(stage));
                assert_eq!(
                    legacy_at(stage, &content),
                    acted(stage),
                    "{stage} {frame:?}: the legacy cut must act, or the case proves nothing"
                );
                let got = stage_at(stage, &content);
                if !refused(stage, &got) {
                    misses.push(format!("{stage} {frame:?}: {got:?}"));
                }
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    /// Replies whose answer object reads today but has text around it
    /// (`{x}` stands for the answer): rung 4 refuses each at a destructive
    /// judge, the cost of telling an answer from an example. From the tilde
    /// fence on, the frames are ones the one-fence rule (`whole_reply`) does
    /// not recognise, then a list holding the answer and more.
    const FRAMED_ANSWERS: [&str; 17] = [
        "Here are my verdicts:\n{x}",
        "{x}\nI judged these conservatively.",
        "```json\n{x}\n```\nLet me know if you need more.",
        "Here they are:\n```json\n{x}\n```",
        "{x}\n[1]",
        "[1] {x}",
        "<think>These look fine.</think>\n{x}",
        "~~~json\n{x}\n~~~",
        "````json\n{x}\n````",
        "```json title\n{x}\n```",
        "```json {x}\n```",
        "```json\n{x}```",
        "\u{feff}{x}",
        "{x}.",
        "> {x}",
        "- {x}",
        "[{x}, 1]",
    ];

    #[test]
    fn an_answer_with_text_around_it_is_refused_at_a_destructive_judge() {
        // Rung 4: every one of these read the answer before #2286; each is
        // now refused at merge, junk and slot judges with an error that
        // writes nothing, and read as before at the link and candidate
        // judges, which only add.
        let mut misses = Vec::new();
        for stage in JUDGES {
            for frame in FRAMED_ANSWERS {
                let content = frame.replace("{x}", &example(stage));
                assert_eq!(
                    legacy_at(stage, &content),
                    acted(stage),
                    "{stage} {frame:?}: the legacy cut must read it"
                );
                let got = stage_at(stage, &content);
                let ok = if destructive(stage) {
                    refused(stage, &got)
                } else {
                    got == acted(stage)
                };
                if !ok {
                    misses.push(format!("{stage} {frame:?}: {got:?}"));
                }
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    #[test]
    fn a_refused_reply_is_an_error_never_an_empty_reading() {
        // An empty reading stamps every row a zero-confidence leave and
        // marks it judged; only an error leaves the rows pending. So no
        // refused shape may come back as Ok, empty or not.
        let one_item =
            |stage: &str| format!("Here:\n{}", pyjson::dumps(&json!([acting_verdict(stage)])));
        let mut misses = Vec::new();
        for stage in JUDGES.into_iter().filter(|s| destructive(s)) {
            let mut contents: Vec<String> = ECHOED
                .iter()
                .chain(FRAMED_ANSWERS.iter())
                .map(|f| f.replace("{x}", &example(stage)))
                .collect();
            // Text around an answer that names no verdict, or a list item:
            // the cut decoded with no `verdicts` and was read as no verdicts.
            contents.push(one_item(stage));
            contents.push("Nothing to judge here: {}".into());
            contents.push("Example: {\"note\": \"none\"}\nMy answer: []".into());
            for content in contents {
                let got = stage_at(stage, &content);
                if got.is_ok() || !refused(stage, &got) {
                    misses.push(format!("{stage} {content:?}: {got:?}"));
                }
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    #[test]
    fn a_one_item_list_in_prose_no_longer_marks_every_row_judged() {
        // Before #2286 the cut read the lone item, which carries no
        // `verdicts`, as no verdicts: every row stamped a leave, marked
        // judged and never asked again. Now it is refused and stays pending.
        for stage in JUDGES.into_iter().filter(|s| destructive(s)) {
            let content = format!("Here:\n{}", pyjson::dumps(&json!([acting_verdict(stage)])));
            assert_eq!(legacy_at(stage, &content), Ok("[]".into()), "{stage}");
            assert!(refused(stage, &stage_at(stage, &content)), "{stage}");
        }
    }

    /// Replies that are wholly their answer object (`{x}`): whitespace, one
    /// code fence, or a one-item list around it.
    const WHOLE_ANSWERS: [&str; 9] = [
        "{x}",
        "  \n{x}\n\n",
        "```json\n{x}\n```",
        "```\n{x}\n```",
        "\n```json\n{x}\n```\n",
        "```json  \r\n{x}\r\n```\r\n",
        "[{x}]",
        "[\n  {x}\n]\n",
        "```json\n[{x}]\n```",
    ];

    #[test]
    fn an_answer_that_is_the_whole_reply_reads_at_every_judge() {
        // Rung 1: the cut is the whole reply, so nothing around it can be
        // quoting it; every judge reads it, pretty-printed or not.
        let mut misses = Vec::new();
        for stage in JUDGES {
            let object = json!({"verdicts": [acting_verdict(stage)]});
            for frame in WHOLE_ANSWERS {
                for answer in [pyjson::dumps(&object), pretty(&object)] {
                    let content = frame.replace("{x}", &answer);
                    let got = stage_at(stage, &content);
                    if got != acted(stage) || got != legacy_at(stage, &content) {
                        misses.push(format!("{stage} {frame:?}: {got:?}"));
                    }
                }
            }
        }
        assert!(misses.is_empty(), "{misses:#?}");
    }

    #[test]
    fn a_whole_bare_list_reads_before_its_cut_is_refused() {
        // Rung 2 comes before rung 4: a bare list that is the whole reply
        // reads at a destructive judge although its cut is one item (not
        // the whole reply) or two items (which fail to decode).
        for stage in JUDGES.into_iter().filter(|s| destructive(s)) {
            let one = json!([acting_verdict(stage)]);
            let mut second = acting_verdict(stage);
            second["id"] = json!(2);
            let two = json!([acting_verdict(stage), second]);
            for list in [one, two] {
                for content in [
                    pyjson::dumps(&list),
                    format!("```json\n{}\n```", pretty(&list)),
                ] {
                    let got = stage_at(stage, &content);
                    let want = stage_at(stage, &pyjson::dumps(&json!({"verdicts": list.clone()})));
                    assert!(want.as_ref().is_ok_and(|v| v != "[]"), "{stage}: {want:?}");
                    assert_eq!(got, want, "{stage} {content:?}");
                }
            }
        }
    }

    #[test]
    fn a_cut_that_fails_to_decode_keeps_its_decode_error() {
        // Rung 3: text around a cut that does not decode keeps the decode
        // error it gave before (its true cause), not the refusal.
        for stage in JUDGES.into_iter().filter(|s| destructive(s)) {
            let x = example(stage);
            for content in [
                "Here:\n{\"verdicts\": [1 2]}".to_string(),
                format!("{x}\nFor example, a delete looks like {x}"),
                format!("Example:\n{x}\n{{\"verdicts\": []}}"),
                "Mine: []".to_string(),
                "I could not judge these.".to_string(),
            ] {
                let (got, old) = (stage_at(stage, &content), legacy_at(stage, &content));
                assert!(old.is_err(), "{stage} {content:?}: {old:?}");
                assert_eq!(got, old, "{stage} {content:?}");
            }
        }
    }

    #[test]
    fn a_whole_reply_with_no_verdicts_reads_as_before() {
        // Rung 5: a whole reply that names no verdict is the model's answer,
        // read as no verdicts exactly as before.
        for stage in JUDGES.into_iter().filter(|s| destructive(s)) {
            for content in [
                "{}",
                "{\"verdicts\": []}",
                "{\"items\": []}",
                "[]",
                "```json\n{}\n```",
                "[{\"foo\": 1}]",
            ] {
                let (got, old) = (stage_at(stage, content), legacy_at(stage, content));
                assert_eq!(got, Ok("[]".into()), "{stage} {content:?}");
                assert_eq!(got, old, "{stage} {content:?}");
            }
        }
    }

    #[test]
    fn a_refusal_names_each_judge_s_own_settings() {
        // The error states the true cause and the next step: a model that
        // answers with JSON only, or this judge's mode set to off. It never
        // reads as an outage.
        let x = |stage: &str| format!("Here are my verdicts:\n{}", example(stage));
        // The message itself, as the judge's tick logs it.
        let Err(merge) = extractor::judge_reply(
            &x("judge_merges"),
            "judge_merges",
            judge::MERGE_EFFECT,
            |raw| judge_rows("judge_merges", raw),
        ) else {
            panic!("the merge judge read it");
        };
        assert_eq!(
            merge,
            "judge_merges failed: the reply has text around its JSON, so its answer cannot be \
             told from an example; a merge, junk or slot judge reads only a reply that is wholly \
             its JSON answer (whitespace or one code fence around it), so nothing was applied \
             and these rows are asked again on a later tick. Use a judge model that answers \
             with JSON only (memory.deep_dream.judge_url with judge_model; without judge_url the \
             judges use the dream extractor's model; judge_second_model and judge_third_model \
             for the other opinions), or set memory.deep_dream.judge_mode to off; shadow mode \
             reads replies the same way"
        );
        for stage in ["judge_junk", "judge_slot_pairs"] {
            let Err(e) = stage_at(stage, &x(stage)) else {
                panic!("{stage} read it");
            };
            assert!(refused(stage, &Err(e.clone())), "{e}");
            assert!(!e.contains("judge_second_model"), "{e}");
        }
    }

    #[test]
    fn the_additive_judges_never_refuse_a_reply_for_its_framing() {
        // N4: the link and candidate judges keep the tolerant reading, so no
        // framing gives them the refusal.
        for stage in JUDGES.into_iter().filter(|s| !destructive(s)) {
            for frame in ECHOED.iter().chain(FRAMED_ANSWERS.iter()) {
                let content = frame.replace("{x}", &example(stage));
                let got = stage_at(stage, &content);
                assert!(
                    !got.as_ref()
                        .is_err_and(|e| e.contains("the reply has text around its JSON")),
                    "{stage} {frame:?}: {got:?}"
                );
            }
        }
    }

    /// Replies the fix must leave reading exactly as the legacy cut read
    /// them: each a near miss of a shape the fix reads.
    fn near_misses(stage: &str) -> Vec<(&'static str, String)> {
        let k = key_of(stage);
        let rows = rows_of(stage);
        let (a, b) = if stage == "digest" {
            (json!("first answer"), json!("second answer"))
        } else {
            (rows[0].clone(), rows[1].clone())
        };
        let (a, b) = (pyjson::dumps(&a), pyjson::dumps(&b));
        let wrap = |v: &str| {
            if stage == "digest" {
                format!("{{\"{k}\": {v}}}")
            } else {
                format!("{{\"{k}\": [{v}]}}")
            }
        };
        let (wa, wb) = (wrap(&a), wrap(&b));
        let cut_b = &b[..b.len() / 2];
        let mut out = vec![
            ("a list wrapping the answer object", format!("[{wa}]")),
            (
                "a list wrapping two answer objects",
                format!("[{wa}, {wb}]"),
            ),
            ("a cited list before the answer object", format!("[1] {wa}")),
            (
                "another key holding the list",
                format!("{{\"items\": [{a}]}}"),
            ),
            (
                "two answer objects that both give rows",
                format!("{wa}\n{wb}"),
            ),
            (
                "an example, then an empty answer on its own line",
                format!("Example:\n{wa}\n{{\"{k}\": []}}"),
            ),
            (
                "an example, then a fenced empty answer",
                format!("Example:\n```json\n{wa}\n```\nMine:\n```json\n{{\"{k}\": []}}\n```"),
            ),
            (
                "a quoted empty example before the real answer",
                format!("If nothing qualified I would answer {{\"{k}\": []}}. Mine:\n{wa}"),
            ),
            (
                "a truncated answer object",
                format!("{{\"{k}\": [{a}, {cut_b}"),
            ),
            (
                "a bare list, then an answer cut off before it closes",
                format!("[{a}]\nActual answer: [{cut_b}"),
            ),
            ("two bare lists", format!("[{a}] [{b}]")),
            ("a decode error", format!("{{\"{k}\": [1 2]}}")),
            (
                "prose with no JSON",
                "I could not find anything to report.".into(),
            ),
            (
                "a list of the wrong row shape",
                r#"[{"foo": 1}, {"bar": [2]}]"#.into(),
            ),
            ("one row of the wrong shape", r#"[{"foo": 1}]"#.into()),
        ];
        if JUDGES.contains(&stage) {
            out.push((
                "verdicts for rows the judge was not shown",
                r#"[{"id": 8, "verdict": "leave"}, {"id": 9, "verdict": "leave"}]"#.into(),
            ));
            // The judge's parser fails the call on `int()` of an infinity:
            // a reading it fails is never taken.
            out.push((
                "one verdict the judge's parser fails on",
                r#"[{"id": 1e999, "verdict": "leave"}]"#.into(),
            ));
            out.push((
                "verdicts the judge's parser fails on",
                r#"[{"id": 1e999, "verdict": "leave"}, {"id": 2, "verdict": "leave"}]"#.into(),
            ));
            // The prompt's own template echoed before the answer: its
            // placeholders never parse, so it never yields a verdict.
            out.push((
                "the prompt's template echoed, then the answer",
                format!(
                    "Return JSON only: {{\"verdicts\":[{{\"id\":<number>,\"verdict\":\
                     \"delete\"}}]}}\n{wa}"
                ),
            ));
        }
        if stage == "rules" {
            // A rule with an invalid outcome makes `_lesson_claims` raise:
            // a reading it raises on is never taken.
            let bad = r#"{"task": "a", "lesson": "b", "outcome": "bogus", "polarity": "+"}"#;
            out.push(("one rule the parser raises on", format!("[{bad}]")));
            out.push(("rules the parser raises on", format!("[{bad}, {a}]")));
        }
        if stage == "digest" {
            out.push((
                "a digest, then a quoted digest example",
                format!("```json\n{wa}\n```\nA shorter one would be {{\"{k}\": \"\"}}."),
            ));
            out.push((
                "a bare string",
                "\"In this session the user deployed.\"".into(),
            ));
            out.push(("a bare list of strings", "[\"In this session.\"]".into()));
        }
        out
    }

    /// Near misses whose cut decodes but is not the whole reply, which a
    /// destructive judge refuses (#2286) instead of reading as the cut did.
    const NOT_WHOLE_NEAR_MISSES: [&str; 2] = [
        "a cited list before the answer object",
        "a bare list, then an answer cut off before it closes",
    ];

    #[test]
    fn near_misses_read_as_the_legacy_cut_read_them() {
        let mut misses = Vec::new();
        for stage in stages() {
            for (shape, content) in near_misses(stage) {
                let (got, old) = (stage_at(stage, &content), legacy_at(stage, &content));
                let ok = if destructive(stage) && NOT_WHOLE_NEAR_MISSES.contains(&shape) {
                    refused(stage, &got)
                } else {
                    got == old
                };
                if !ok {
                    misses.push(format!("{stage} {shape}:\n  got {got:?}\n  old {old:?}"));
                }
            }
        }
        assert!(misses.is_empty(), "{}", misses.join("\n"));
    }

    #[test]
    fn near_misses_keep_their_refusal() {
        // The legacy oracle is checked against today's known results, so a
        // matching but wrong oracle cannot pass the near misses vacuously.
        let judge_two = format!(
            "{}\n{}",
            r#"{"verdicts": [{"id": 1, "verdict": "leave"}]}"#,
            r#"{"verdicts": [{"id": 2, "verdict": "leave"}]}"#
        );
        let Err(e) = stage_at("judge_merges", &judge_two) else {
            panic!("two judge answers were read");
        };
        assert!(
            e.contains("judge_merges failed: Extra data: line 2 column 1 "),
            "{e}"
        );
        let Err(e) = stage_at("judge_links", r#"{"verdicts": [1 2]}"#) else {
            panic!("a decode error was read");
        };
        assert!(
            e.contains("judge_links failed: Expecting ',' delimiter"),
            "{e}"
        );
        let Err(e) = stage_at("lessons", r#"{"lessons": [{"task": "a", "lesson": "b"}"#) else {
            panic!("a truncated lessons reply was read");
        };
        assert!(e.contains("extract_lessons failed: "), "{e}");
        assert!(stage_at("lessons", "No lessons here.").is_err());
        // Outcomes and digests: malformed is None, retried once.
        for content in [
            "{\"outcomes\": [{\"task\": \"a\", \"outcome\": \"success\"}]}\n\
             {\"outcomes\": [{\"task\": \"b\", \"outcome\": \"failure\"}]}",
            "[{\"what\": 1}]",
            "nothing to report",
        ] {
            assert_eq!(parse_outcome_claims(content, 3), Ok(None), "{content}");
        }
        for content in [
            "{\"digest\": \"a\"}\nOr shorter: {\"digest\": \"b\"}",
            "```json\n{\"digest\": \"a\"}\n```\nA shorter one would be {\"digest\": \"\"}.",
            "[\"a\"]",
        ] {
            assert_eq!(parse_digest(content, None), Ok(None), "{content}");
        }
    }

    #[test]
    fn a_deep_list_with_no_object_span_is_still_malformed_not_an_escape() {
        // With no `{...}` span the outcome and digest readers return None
        // before parsing, so a list too deep to parse never escapes as a
        // RecursionError.
        let deep = format!("{}1{}", "[".repeat(5000), "]".repeat(5000));
        assert_eq!(parse_outcome_claims(&deep, 3), Ok(None));
        assert_eq!(parse_digest(&deep, None), Ok(None));
    }

    #[test]
    fn a_reply_too_deep_to_parse_inside_its_span_still_escapes() {
        // `_parse_outcome_claims` and `_parse_digest` catch only
        // `ValueError`: a reply nested past the parser's depth inside its
        // `{...}` span escapes as a RecursionError, as it did before.
        let nest = format!("{}1{}", "[".repeat(2000), "]".repeat(2000));
        for (stage, key) in [("outcomes", "outcomes"), ("digest", "digest")] {
            let content = format!("{{\"{key}\": {nest}}}");
            let got = stage_at(stage, &content);
            assert_eq!(got, legacy_at(stage, &content), "{stage}");
            let Err(e) = got else {
                panic!("{stage}: the deep reply was read");
            };
            assert!(e.contains("RecursionError"), "{stage}: {e}");
        }
    }
}
