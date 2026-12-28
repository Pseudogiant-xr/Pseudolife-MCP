//! `memory_search` on the MCP surface (`mcp_server.memory_search`,
//! `_project_search`, `_compact_entry`): the search and cortex-first block
//! the REST route runs (`search_route::search_with_facts`), sized to the
//! caller, then the MCP payload projection. Spec W2-D "memory_search over
//! MCP"; explain appends the independently retrieved trace, as Python does.

use super::search_route::{Request, search_with_facts, unknown_bands};
use crate::mcp::dispatch::{ToolCall, ToolError, ToolFn, ToolFuture};
use serde_json::{Map, Value, json};

/// `CORRECTION_NOTE` (`mcp_server.py:984-990`).
pub(crate) const CORRECTION_NOTE: &str = "Facts flagged correct_with above are aged or contested. If an aged fact contradicts what you observe, run its call NOW with the verified value (re-assert the same value if it checks out) \u{2014} noticing without writing leaves the error for the next session. For a contested fact, read the contenders; resolve only once the human decides.";

/// `_REPLACED_BY_PREVIEW_CHARS`.
const REPLACED_BY_PREVIEW_CHARS: i64 = 120;

pub fn mcp_tools() -> Vec<(&'static str, ToolFn)> {
    vec![("memory_search", mcp_memory_search)]
}

pub(crate) fn strings(v: Option<&Value>) -> Option<Vec<String>> {
    // `list(x) if x else None`: an empty list is no filter.
    let items = v?.as_array().filter(|a| !a.is_empty())?;
    Some(
        items
            .iter()
            .map(|s| s.as_str().unwrap_or_default().to_string())
            .collect(),
    )
}

fn mcp_memory_search<'a>(app: &'a crate::http::App, call: ToolCall<'a>) -> ToolFuture<'a> {
    Box::pin(async move {
        let started = std::time::Instant::now();
        let a = call.args;
        let flag = |k: &str| a.get(k).and_then(Value::as_bool).unwrap_or(false);
        let (verbose, explain) = (flag("verbose"), flag("explain"));
        let ready = app
            .service
            .ensure_init()
            .await
            .map_err(|e| ToolError::Internal(anyhow::anyhow!(e)))?;
        let cfg = &app.service.config.memory;
        let bands = strings(a.get("bands"));
        if let Some(msg) = unknown_bands(cfg, bands.as_deref()) {
            return Err(ToolError::Invalid(msg));
        }
        let episodes = match strings(a.get("episodes")) {
            Some(ids) => Some(ready.write.lock().await.log.episode_subtree(&ids)),
            None => None,
        };
        let raw_q = a.get("query").and_then(Value::as_str).unwrap_or_default();
        let query = crate::http::py_strip(raw_q);
        let compact = !(verbose || explain);
        let text_chars = cfg.mcp.compact_payloads.then_some(cfg.mcp.entry_text_chars);
        if query.is_empty() {
            let blank = json!({"entries": [], "query": "", "count": 0, "low_confidence": true});
            let Value::Object(blank) = blank else {
                unreachable!()
            };
            let mut result = project(blank, &[], compact, text_chars, None)?;
            if explain {
                result["trace"] = Value::Null;
            }
            return Ok(result);
        }
        // The binder took `ge=1`; a value past i64 asks for every hit.
        let top_k = a
            .get("top_k")
            .and_then(|n| n.to_string().parse::<i64>().ok())
            .unwrap_or(i64::MAX);
        let fact_k = if cfg.mcp.compact_payloads {
            top_k.clamp(1, 5) as usize
        } else {
            5
        };
        let req = Request {
            query: query.to_string(),
            top_k,
            top_k_beyond: a.get("top_k").filter(|n| n.as_i64().is_none()).cloned(),
            sources: strings(a.get("sources")),
            bands,
            tags: strings(a.get("tags")),
            episodes,
            min_score: a.get("min_score").and_then(crate::mcp::binding::float_arg),
            disable_recency_boost: flag("disable_recency_boost"),
            rerank: a.get("rerank").and_then(Value::as_bool),
            bm25: a.get("bm25").and_then(Value::as_bool),
            count_access: true,
            header_session: call.ident.header_session.clone(),
            transport_session: call.ident.transport_session.clone(),
            episode_handle: a.get("episode").and_then(Value::as_str).map(str::to_string),
        };
        // Python searches first, then traces independently. Trace takes the
        // original episode list (no subtree), the configured score floor and
        // recency policy, even when search overrides those two settings.
        let trace_req = explain.then(|| Request {
            episodes: strings(a.get("episodes")),
            min_score: None,
            disable_recency_boost: false,
            ..req.clone()
        });
        let (searched, facts) = search_with_facts(&app.service, &ready, req, raw_q, fact_k)
            .await
            .map_err(ToolError::Internal)?;
        let mut displayed = searched.event_id.map(|_| Vec::new());
        let mut result = project(
            searched.body,
            &facts,
            compact,
            text_chars,
            displayed.as_mut(),
        )?;
        if let Some(req) = trace_req {
            let traced = super::trace::trace(&app.service, &ready, req)
                .await
                .map_err(|e| ToolError::Internal(anyhow::anyhow!(e)))?;
            let mut trace = traced.get("trace").cloned().unwrap_or(Value::Null);
            mcp_trace_numbers(&mut trace);
            result["trace"] = trace;
        }
        if let (Some(event_id), Some(entries)) = (searched.event_id, displayed) {
            let observation = json!({
                "version": 1, "entries": entries, "top_k": top_k,
                "elapsed_ms": started.elapsed().as_secs_f64() * 1000.0,
            });
            attach_projection(ready.storage.clone(), event_id, observation).await;
        }
        Ok(result)
    })
}

/// Only a completed projection (including any requested trace) gets a record.
/// One statement makes interruption indistinguishable from an older writer
/// until the whole record commits. Never replace the ranking or credit inputs.
async fn attach_projection(
    storage: std::sync::Arc<crate::storage::Storage>,
    event_id: i64,
    observation: Value,
) {
    // Bound the reply wait, including the writer queue. Once sent, the
    // statement must keep the writer guard until PostgreSQL answers so
    // the session probe skips a busy connection even after a timeout.
    const BUDGET: std::time::Duration = std::time::Duration::from_millis(500);
    let deadline = tokio::time::Instant::now() + BUDGET;
    let write = tokio::spawn(async move {
        crate::txn::with_client(storage.client(), |db| async move {
            if tokio::time::Instant::now() >= deadline {
                return Ok(0);
            }
            let update = db
                .prepare(
                    "UPDATE retrieval_events SET params = jsonb_set(params, '{mcp_serve}', $1) \
                     WHERE id = $2 AND jsonb_typeof(params) = 'object'",
                )
                .await?;
            // Preparation can wait on a table lock past the reply deadline.
            if tokio::time::Instant::now() >= deadline {
                return Ok(0);
            }
            db.execute(&update, &[&observation, &event_id]).await
        })
        .await
    });
    if !matches!(
        tokio::time::timeout_at(deadline, write).await,
        Ok(Ok(Ok(1)))
    ) {
        crate::read::stats::record_retrieval_log_error();
        eprintln!("MCP search projection write unconfirmed for event {event_id}");
    }
}

/// Pydantic serializes the MCP trace's non-finite floats as null; the REST
/// trace keeps Python JSON's Infinity/NaN spelling. Integer widths survive.
fn mcp_trace_numbers(value: &mut Value) {
    match value {
        Value::Number(n)
            if {
                let text = n.to_string();
                // Large integer top_k values remain arbitrary-precision ints.
                let float = text.contains(['.', 'e', 'E'])
                    || matches!(text.as_str(), "Infinity" | "-Infinity" | "NaN");
                float && text.parse::<f64>().is_ok_and(|n| !n.is_finite())
            } =>
        {
            *value = Value::Null;
        }
        Value::Array(items) => items.iter_mut().for_each(mcp_trace_numbers),
        Value::Object(fields) => fields.values_mut().for_each(mcp_trace_numbers),
        _ => {}
    }
}

// The body-slice error type (`dispatch::ToolError`) is the large one.
#[allow(clippy::result_large_err)]
/// `_project_search`: the cortex whitelist, the correction note, restated
/// entries dropped, the low-confidence override, then compact entries.
fn project(
    mut result: Map<String, Value>,
    facts: &[Value],
    compact: bool,
    text_chars: Option<i64>,
    mut displayed: Option<&mut Vec<Value>>,
) -> Result<Value, ToolError> {
    if !result.contains_key("cortex") {
        result.insert("cortex".into(), json!([]));
    }
    if !facts.is_empty() {
        let served: Vec<Value> = facts.iter().map(project_fact).collect();
        let note = served.iter().any(|c| c.get("correct_with").is_some());
        result.insert("cortex".into(), Value::Array(served));
        if note {
            result.insert("correction_note".into(), json!(CORRECTION_NOTE));
        }
        // Against the underlying value, not a quarantine wrapper.
        let mut values = Vec::with_capacity(facts.len());
        for f in facts {
            let v = f
                .get("last_known_value")
                .or_else(|| f.get("value"))
                .cloned()
                .unwrap_or(json!(""));
            values.push(match v {
                Value::String(s) => s,
                Value::Null => String::new(),
                other => {
                    return Err(ToolError::Internal(anyhow::anyhow!(
                        "cortex value is not text: {other}"
                    )));
                }
            });
        }
        let entries = result
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let kept: Vec<Value> = entries
            .into_iter()
            .filter(|e| {
                let text = e.get("text").and_then(Value::as_str).unwrap_or_default();
                crate::mutants::active("mcp-search-no-dedup")
                    || !values.iter().any(|v| restates_fact(text, v))
            })
            .collect();
        result.insert("count".into(), json!(kept.len()));
        result.insert("entries".into(), Value::Array(kept));
    }
    let low = result
        .get("low_confidence")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let any_cortex = result
        .get("cortex")
        .and_then(Value::as_array)
        .is_some_and(|c| !c.is_empty());
    result.insert("low_confidence".into(), json!(low && !any_cortex));
    // Keep the original timestamp only until compaction replaces it with a
    // date. Reference chunks have a null id but still occupy a display rank.
    let served_at = now();
    if let Some(entries) = result.get_mut("entries").and_then(Value::as_array_mut) {
        for (rank, entry) in entries.iter_mut().enumerate() {
            let timestamp = entry["timestamp"].as_f64();
            if compact {
                *entry = compact_entry(entry, text_chars);
            }
            if let Some(rows) = &mut displayed {
                rows.push(json!({
                    "entry_id": entry["id"], "rank": rank,
                    "rendered_chars": entry["text"].as_str().map(|s| s.chars().count()),
                    "truncated": truthy(entry.get("truncated")),
                    "superseded": truthy(entry.get("superseded")),
                    "age_seconds": timestamp.map(|ts| served_at - ts),
                }));
            }
        }
    }
    Ok(Value::Object(result))
}

fn truthy(v: Option<&Value>) -> bool {
    v.is_some_and(crate::board::store::py_truthy)
}

fn get(f: &Value, k: &str) -> Value {
    f.get(k).cloned().unwrap_or(Value::Null)
}

/// One served cortex fact (`_project_search`'s whitelist, in its key order).
fn project_fact(f: &Value) -> Value {
    let mut out = Map::new();
    for k in ["entity", "attribute", "value"] {
        out.insert(k.into(), get(f, k));
    }
    out.insert(
        "origin".into(),
        f.get("origin").cloned().unwrap_or(json!("")),
    );
    out.insert("confidence".into(), get(f, "confidence"));
    out.insert("score".into(), get(f, "score"));
    out.insert(
        "contested".into(),
        f.get("contested").cloned().unwrap_or(json!(false)),
    );
    out.insert("asserted_at".into(), opt(iso_seconds(f.get("asserted_at"))));
    out.insert(
        "last_confirmed".into(),
        opt(iso_seconds(f.get("last_confirmed"))),
    );
    out.insert("age".into(), get(f, "age"));
    let class = f
        .get("freshness_class")
        .filter(|v| truthy(Some(v)))
        .and_then(Value::as_str)
        .unwrap_or("evergreen");
    if class != "evergreen" {
        out.insert("freshness_class".into(), get(f, "freshness_class"));
        out.insert(
            "effective_confidence".into(),
            get(f, "effective_confidence"),
        );
        out.insert(
            "stale".into(),
            f.get("stale").cloned().unwrap_or(json!(false)),
        );
    }
    if truthy(f.get("contested")) {
        out.insert("contender_value".into(), get(f, "contender_value"));
        out.insert(
            "contender_origin".into(),
            f.get("contender_origin").cloned().unwrap_or(json!("")),
        );
    }
    if truthy(f.get("warning")) {
        out.insert("warning".into(), get(f, "warning"));
    }
    if let Some(v) = f.get("last_known_value") {
        out.insert("last_known_value".into(), v.clone());
    }
    if truthy(f.get("re_verify")) {
        out.insert("re_verify".into(), json!(true));
        out.insert("re_verify_reason".into(), get(f, "re_verify_reason"));
    }
    for k in ["authority", "distortion_tolerance"] {
        if truthy(f.get(k)) {
            out.insert(k.into(), get(f, k));
        }
    }
    if truthy(f.get("pinned")) {
        out.insert("pinned".into(), json!(true));
    }
    if let Some(cw) = correct_with(f) {
        out.insert("correct_with".into(), json!(cw));
    }
    Value::Object(out)
}

fn opt(s: Option<String>) -> Value {
    s.map_or(Value::Null, Value::String)
}

fn number(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        n @ Value::Number(_) => crate::mcp::binding::float_arg(n),
        _ => None,
    }
}

/// `_cortex_correct_with`: the resolve path for a contested fact, else the
/// re-assert call for a stale or aged one. At a slot that holds a set
/// (`kind: "set"`), where `memory_fact_resolve` refuses an accept, the
/// resolve path is the add of the parked value or its discard (#2270).
pub(crate) fn correct_with(f: &Value) -> Option<String> {
    let repr = |k: &str| crate::labels::py_repr(f.get(k).and_then(Value::as_str).unwrap_or(""));
    if truthy(f.get("contested")) {
        let slot = format!("entity={}, attribute={}", repr("entity"), repr("attribute"));
        if f.get("kind").and_then(Value::as_str) == Some("set") {
            return Some(set_resolve_path(&slot, f.get("contender_value")));
        }
        return Some(format!(
            "memory_fact_get({slot}) to read the contenders; once the human decides, \
             memory_fact_resolve({slot}, accept=<the human's decision>) (core tier)"
        ));
    }
    let class = f
        .get("freshness_class")
        .filter(|v| truthy(Some(v)))
        .and_then(Value::as_str)
        .unwrap_or("evergreen");
    // `last_confirmed or asserted_at`: the second even when falsy.
    let anchor = number(if truthy(f.get("last_confirmed")) {
        f.get("last_confirmed")
    } else {
        f.get("asserted_at")
    });
    let aged = match (super::cortex_search::ttl(class), anchor) {
        (Some(ttl), Some(at)) => now() - at > ttl / 3.0,
        _ => false,
    };
    if !(truthy(f.get("stale")) || aged) || crate::mutants::active("mcp-search-no-correct-with") {
        return None;
    }
    Some(format!(
        "memory_fact_set(entity={}, attribute={}, value=<the verified current value>)",
        repr("entity"),
        repr("attribute")
    ))
}

/// The resolve path at a contested set slot (`slot` as `entity=...,
/// attribute=...`): the parked value joins as a member, which settles it,
/// or `accept=False` discards it. An add that only confirms a member with
/// the same text settles nothing, so the hint says the discard follows it.
fn set_resolve_path(slot: &str, value: Option<&Value>) -> String {
    let member = value
        .and_then(Value::as_str)
        .map_or_else(|| "<the contender's value>".into(), crate::labels::py_repr);
    format!(
        "memory_fact_get({slot}) to read the contenders; the slot holds a set, so once the \
         human decides, memory_set_add({slot}, member={member}) adds the parked value, or \
         memory_fact_resolve({slot}, accept=False) (core tier) discards it, as after an add \
         that answers member_confirmed (a member with the same text already holds the value)"
    )
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// `_iso_seconds`: epoch seconds to local ISO-8601 to the second, None for a
/// missing or zero stamp or one `datetime.fromtimestamp` refuses.
fn iso_seconds(v: Option<&Value>) -> Option<String> {
    use chrono::{Datelike, TimeZone};
    let ts = number(v.filter(|v| truthy(Some(v))))?;
    if !ts.is_finite() {
        return None;
    }
    // fromtimestamp rounds to microseconds, half to even, before isoformat
    // drops them.
    let mut secs = ts.floor();
    if ((ts - secs) * 1e6).round_ties_even() >= 1e6 {
        secs += 1.0;
    }
    if !(-1e13..1e13).contains(&secs) {
        return None;
    }
    let local = chrono::Local.timestamp_opt(secs as i64, 0).earliest()?;
    (1..=9999)
        .contains(&local.year())
        .then(|| local.naive_local().format("%Y-%m-%dT%H:%M:%S").to_string())
}

/// `_truncate`: `t[:cap] + "…"` in code points, and whether it cut.
fn truncate(t: &str, cap: i64) -> (String, bool) {
    if cap <= 0 || t.chars().count() as i64 <= cap {
        return (t.to_string(), false);
    }
    let mut out: String = t.chars().take(cap as usize).collect();
    out.push('\u{2026}');
    (out, true)
}

/// `_replaced_by`: the pointer a superseded hit carries.
pub(crate) fn replaced_by(e: &Value) -> Value {
    let at = iso_seconds(e.get("superseded_at")).map(|s| s[..10].to_string());
    let text = e
        .get("superseded_by_text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    json!({
        "id": get(e, "superseded_by_id"),
        "at": at,
        "preview": truncate(text, REPLACED_BY_PREVIEW_CHARS).0,
        "verified": truthy(e.get("supersession_verified")),
        "current": truthy(e.get("superseded_by_current")),
    })
}

/// `_compact_entry`.
pub(crate) fn compact_entry(e: &Value, text_chars: Option<i64>) -> Value {
    let mut out = Map::new();
    for k in ["id", "text", "source", "tags", "score"] {
        if let Some(v) = e.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    if let Some(written) = iso_seconds(e.get("timestamp")) {
        out.insert("date".into(), json!(written[..10]));
    }
    if truthy(e.get("superseded")) {
        out.insert("superseded".into(), json!(true));
    }
    if truthy(e.get("superseded_by_text")) {
        out.insert("replaced_by".into(), replaced_by(e));
    }
    for k in ["authority", "distortion_tolerance"] {
        if truthy(e.get(k)) {
            out.insert(k.into(), get(e, k));
        }
    }
    if let (Some(cap), Some(Value::String(text))) = (text_chars, out.get("text")) {
        let (text, cut) = truncate(text, cap);
        out.insert("text".into(), json!(text));
        if cut {
            out.insert("truncated".into(), json!(true));
        }
    }
    Value::Object(out)
}

/// Python `str.isalnum` for one character: a letter (L*) or a number
/// (N*). Rust's `is_alphanumeric` also counts Other_Alphabetic marks such as
/// Devanagari vowel signs, which Python does not.
fn py_isalnum(c: char) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^[\p{L}\p{N}]$").expect("static pattern"))
        .is_match(c.encode_utf8(&mut [0; 4]))
}

/// `_restates_fact`: an entry that only restates a served cortex value.
fn restates_fact(entry_text: &str, value: &str) -> bool {
    let norm = |s: &str| {
        s.to_lowercase()
            .split(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let (t, v) = (norm(entry_text), norm(value));
    let (tc, vc): (Vec<char>, Vec<char>) = (t.chars().collect(), v.chars().collect());
    if vc.len() < 5 || tc.is_empty() {
        return false;
    }
    let Some(byte) = t.find(&v) else {
        return false;
    };
    let i = t[..byte].chars().count();
    if (i > 0 && py_isalnum(tc[i - 1])) || (i + vc.len() < tc.len() && py_isalnum(tc[i + vc.len()]))
    {
        return false;
    }
    vc.len() as f64 >= 0.5 * tc.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_trace_nulls_nonfinite_floats_without_narrowing_integers() {
        let mut trace = json!({"top_k": serde_json::from_str::<Value>("999999999999999999999999999999").unwrap(),
                               "tiers": [{"half_life_s": null}], "label": "Infinity"});
        for token in ["Infinity", "-Infinity", "NaN", "1e400", "-1e400"] {
            trace["tiers"][0]["half_life_s"] =
                Value::Number(serde_json::Number::from_string_unchecked(token.into()));
            mcp_trace_numbers(&mut trace);
            assert!(trace["tiers"][0]["half_life_s"].is_null(), "{token}");
        }
        assert_eq!(trace["top_k"].to_string(), "999999999999999999999999999999");
        assert_eq!(trace["label"], "Infinity");
    }

    #[test]
    fn truncation_counts_code_points() {
        assert_eq!(
            truncate("\u{e9}\u{e9}\u{e9}", 2),
            ("\u{e9}\u{e9}\u{2026}".into(), true)
        );
        assert_eq!(truncate("abc", 3), ("abc".into(), false));
        assert_eq!(truncate("abc", 0), ("abc".into(), false));
    }

    #[test]
    fn default_cap_serves_entries_up_to_1200_code_points_whole() {
        let cap = crate::config::Config::default().memory.mcp.entry_text_chars;
        let whole = json!({"id": 1, "text": "\u{e9}".repeat(1200)});
        let out = compact_entry(&whole, Some(cap));
        assert_eq!(out["text"], whole["text"]);
        assert!(out.get("truncated").is_none());
        let long = json!({"id": 2, "text": "\u{e9}".repeat(1201)});
        let out = compact_entry(&long, Some(cap));
        let served = out["text"].as_str().unwrap();
        assert_eq!(served, format!("{}\u{2026}", "\u{e9}".repeat(1200)));
        assert_eq!(out["truncated"], json!(true));
    }

    #[test]
    fn projection_records_only_rendered_rows_even_when_scores_tie() {
        let body = json!({"entries": [
            {"id": 7, "score": 0.8, "text": "cursor", "timestamp": 10.0},
            {"id": null, "score": 0.8, "text": "doc", "timestamp": 11.0},
            {"id": 8, "score": 0.8, "text": "cursoré💡more", "timestamp": 12.0,
             "superseded": true}
        ]});
        let Value::Object(body) = body else {
            unreachable!()
        };
        let facts = [json!({"value": "cursor"})];
        for compact in [true, false] {
            let mut rows = vec![];
            let reply = project(body.clone(), &facts, compact, Some(8), Some(&mut rows)).unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0]["entry_id"], Value::Null);
            assert_eq!(rows[0]["rank"], 0);
            assert_eq!(rows[1]["entry_id"], 8);
            assert_eq!(rows[1]["rank"], 1);
            assert_eq!(rows[1]["superseded"], true);
            assert_eq!(rows[1]["truncated"], compact);
            assert_eq!(rows[1]["rendered_chars"], if compact { 9 } else { 12 });
            assert_eq!(
                reply["entries"][1]["text"],
                if compact {
                    "cursoré💡…"
                } else {
                    "cursoré💡more"
                }
            );
            assert_eq!(
                rows[0]["age_seconds"].as_f64().unwrap() - rows[1]["age_seconds"].as_f64().unwrap(),
                1.0
            );
            assert!(!json!(rows).to_string().contains("cursor"));
        }
    }

    #[test]
    fn restated_values_need_a_bounded_dominant_match() {
        assert!(restates_fact("PostgreSQL 18", "postgresql 18"));
        assert!(!restates_fact("postgresql is the store", "postgres"));
        assert!(!restates_fact(
            "claude code is the client we use daily",
            "claude"
        ));
        assert!(!restates_fact(
            "the daemon runs on port 8765 behind caddy",
            "8765"
        ));
        assert!(restates_fact("  Port   8765 ", "port 8765"));
    }

    #[test]
    fn combining_marks_bound_a_restated_value_as_python_does() {
        // U+0940 is Mc, not alphanumeric to Python: the match is bounded.
        assert!(restates_fact(
            "\u{92d}\u{93e}\u{930}\u{924} \u{926}\u{947}\u{936}\u{940} \u{932}\u{94b}\u{917}",
            "\u{92d}\u{93e}\u{930}\u{924} \u{926}\u{947}\u{936}"
        ));
        assert!(py_isalnum('\u{2460}')); // circled digit one: No
        assert!(!py_isalnum('\u{940}'));
    }

    #[test]
    fn blank_query_projects_to_the_documented_shape() {
        let blank = json!({"entries": [], "query": "", "count": 0, "low_confidence": true});
        let Value::Object(m) = blank else {
            unreachable!()
        };
        let out = project(m, &[], true, Some(600), None).unwrap();
        assert_eq!(
            out.to_string(),
            r#"{"entries":[],"query":"","count":0,"low_confidence":true,"cortex":[]}"#
        );
    }

    #[test]
    fn contested_facts_get_the_resolve_path_and_the_note() {
        let fact = json!({"entity": "pl", "attribute": "port", "value": "8765",
                          "contested": true, "contender_value": "8766"});
        let m = json!({"query": "q", "count": 1, "low_confidence": true,
                       "entries": [{"id": 1, "text": "8765", "score": 0.9}]});
        let Value::Object(m) = m else { unreachable!() };
        let out = project(m, &[fact], true, Some(600), None).unwrap();
        let cw = out["cortex"][0]["correct_with"].as_str().unwrap();
        assert!(
            cw.starts_with("memory_fact_get(entity='pl', attribute='port')"),
            "{cw}"
        );
        assert_eq!(out["correction_note"], json!(CORRECTION_NOTE));
        assert_eq!(out["low_confidence"], json!(false));
        assert_eq!(out["cortex"][0]["contender_origin"], json!(""));
    }

    /// At a contested set slot the resolve path is the add of the parked
    /// value or its discard, never an accept the slot refuses (#2270); a
    /// scalar keeps the accept, byte for byte.
    #[test]
    fn a_contested_set_slot_gets_the_calls_that_work_there() {
        let set = json!({"kind": "set", "entity": "Atlas Cluster", "attribute": "operators",
                         "contested": true, "contender_value": "bob"});
        let cw = correct_with(&set).unwrap();
        let slot = "entity='Atlas Cluster', attribute='operators'";
        assert_eq!(
            cw,
            format!(
                "memory_fact_get({slot}) to read the contenders; the slot holds a set, so once \
                 the human decides, memory_set_add({slot}, member='bob') adds the parked value, \
                 or memory_fact_resolve({slot}, accept=False) (core tier) discards it, as after \
                 an add that answers member_confirmed (a member with the same text already holds \
                 the value)"
            )
        );
        let unknown = json!({"kind": "set", "entity": "a", "attribute": "b", "contested": true});
        assert!(
            correct_with(&unknown)
                .unwrap()
                .contains("member=<the contender's value>")
        );
        let scalar = json!({"kind": "scalar", "entity": "Atlas Cluster",
                            "attribute": "operators", "contested": true,
                            "contender_value": "bob"});
        assert_eq!(
            correct_with(&scalar).unwrap(),
            format!(
                "memory_fact_get({slot}) to read the contenders; once the human decides, \
                 memory_fact_resolve({slot}, accept=<the human's decision>) (core tier)"
            )
        );
        let settled = json!({"kind": "set", "entity": "a", "attribute": "b", "contested": false});
        assert_eq!(correct_with(&settled), None);
    }
}
