//! The Console's config editor: `GET` and `POST /api/config`
//! (`web/config_io.py` `read_config`, `write_config`, `_coerce`,
//! `config_path_for`, `_saved_file`, `_nested_set`).
//!
//! The knob table's source is `config_io/config-knobs.json`. The same file
//! holds the defaults, coercions, reads and writes expected of it, which
//! `config_io_tests.rs` checks and, when asked, records
//! (`harness/gen_config_knobs.py` runs that check). A knob's
//! `value` is the running one: the value config.yaml set at load, as YAML
//! typed it (Python's dataclasses keep it uncoerced), else this daemon's
//! default for the setting. A restart knob whose saved value differs also
//! carries `saved`.
//!
//! A write validates and persists the patch as Python does (backup, atomic
//! replace, PyYAML's `safe_dump` bytes: `yaml_dump.rs`, over the file as
//! PyYAML reads it: `yaml_load.rs`). The live knobs (`apply_live`, `restart:
//! false` in the table) go into a new runtime snapshot, built before the file
//! changes and published after it: `applied`. Other knobs answer
//! `restart_required` and show their `saved` value until the next start.
//!
//! The table's `restart` flags are this daemon's own since the Console's
//! promise was checked against them (#2550); `live_table_tests` holds them to
//! what a save does.

pub(crate) mod yaml_dump;
pub(crate) mod yaml_load;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{Map, Value, json};

use crate::config::{Config, Node, node_json};
use crate::pyjson::{float_repr, number_text, py_str};

const KNOBS_JSON: &str = include_str!("config_io/config-knobs.json");

/// One knob: its group and the metadata item `read_config` serves.
pub(crate) struct Knob {
    pub group: String,
    pub item: Map<String, Value>,
}

impl Knob {
    pub fn path(&self) -> &str {
        self.item["path"].as_str().expect("knob path")
    }

    fn kind(&self) -> &str {
        self.item["type"].as_str().expect("knob type")
    }

    fn restart(&self) -> bool {
        self.item.get("restart").and_then(Value::as_bool) == Some(true)
    }
}

/// Whether any of these variables is set. An empty value is no key.
fn any_set(env: Env, names: &[&str]) -> bool {
    names
        .iter()
        .any(|name| env(name).is_some_and(|v| !v.is_empty()))
}

/// Whether the extractor or its fallback has a key.
fn extractor_key(cfg: &Config, env: Env) -> bool {
    let file = |key: &Option<String>| key.as_deref().is_some_and(|k| !k.is_empty());
    any_set(
        env,
        &[
            "PSEUDOLIFE_DREAM_API_KEY",
            "PSEUDOLIFE_DREAM_FALLBACK_API_KEY",
        ],
    ) || file(&cfg.dream.extractor_api_key)
        || file(&cfg.dream.fallback_api_key)
}

/// Whether a saved value of `path` waits for a restart because a key is set
/// for its endpoint. The daemon reads its keys only when it starts, and an
/// address takes effect together with its key. What describes one endpoint
/// waits together: a new model name must not reach the old address either.
///
/// The extractor and its fallback count as one, because the settings source,
/// the mode and the limits belong to both. The judges count as one, and wait
/// for the extractor's key too: a judge without a URL of its own is asked at
/// the first judge's or the extractor's. The Dreamer card's model and effort
/// are not among them (but see [`clear_waits`]).
fn keyed(cfg: &Config, env: Env, path: &str) -> bool {
    match path {
        "memory.dream.extractor_source"
        | "memory.dream.extractor_base_url"
        | "memory.dream.extractor_model"
        | "memory.dream.extractor_timeout_seconds"
        | "memory.dream.extractor_max_tokens"
        | "memory.dream.extractor_mode"
        | "memory.dream.fallback_base_url"
        | "memory.dream.fallback_model" => extractor_key(cfg, env),
        "memory.deep_dream.judge_url"
        | "memory.deep_dream.judge_model"
        | "memory.deep_dream.judge_second_url"
        | "memory.deep_dream.judge_second_model"
        | "memory.deep_dream.judge_third_url"
        | "memory.deep_dream.judge_third_model" => {
            extractor_key(cfg, env)
                || any_set(
                    env,
                    &[
                        "PSEUDOLIFE_JUDGE_API_KEY",
                        "PSEUDOLIFE_JUDGE_SECOND_API_KEY",
                        "PSEUDOLIFE_JUDGE_THIRD_API_KEY",
                    ],
                )
        }
        _ => false,
    }
}

/// The Dreamer card's model: live, also while the endpoint settings wait.
const CARD_MODEL: &str = "memory.dream.extractor_model_override";

/// Whether clearing the Dreamer card's model waits for a restart with the
/// endpoint settings: a key is set for the extractor, and without that model
/// the running settings leave dreams no extractor. A dream would go through
/// new memories without extracting facts, and a model name saved beside the
/// clearing does not count before the restart. Whatever else decides this
/// waits itself while the key is set, so the answer holds until the restart
/// or another pick on the card.
fn clear_waits(cfg: &Config, env: Env) -> bool {
    use crate::dream::extractor::builds_none;
    let mut cleared = cfg.dream.clone();
    cleared.extractor_model_override = None;
    extractor_key(cfg, env) && !builds_none(&cfg.dream, env) && builds_none(&cleared, env)
}

/// A string setting without a value: null in the file, and possibly "" in
/// the running settings.
fn unset(v: &Value) -> bool {
    v.is_null() || v.as_str() == Some("")
}

/// Whether a saved value is what the daemon runs with.
fn as_running(saved: &Value, running: &Value) -> bool {
    py_eq(saved, running) || (unset(saved) && unset(running))
}

/// What the Console says beside a setting that waits because of a key.
fn keyed_help(path: &str) -> String {
    let whose = if path.starts_with("memory.dream.") {
        "the extractor or its fallback"
    } else {
        "a judge or the extractor"
    };
    format!(
        " A key is set for {whose}, and the daemon reads its keys only when it starts, so a change \
         here waits for a restart. If a new address has another key, or none, change the key before \
         you restart; one in a Docker env file changes only when the container is recreated."
    )
}

/// Said beside the Dreamer card's model while clearing it would wait.
const CLEAR_HELP: &str = " Clearing it waits for a restart: until then nothing else names a model, \
                          and a key is set, so the endpoint settings wait too. Another model \
                          counts at once.";

pub(crate) fn knobs() -> &'static [Knob] {
    static KNOBS: OnceLock<Vec<Knob>> = OnceLock::new();
    KNOBS.get_or_init(|| {
        let table: Value = serde_json::from_str(KNOBS_JSON).expect("knob table");
        table["knobs"]
            .as_array()
            .expect("knob list")
            .iter()
            .map(|k| Knob {
                group: k["group"].as_str().expect("knob group").to_string(),
                item: k["item"].as_object().expect("knob item").clone(),
            })
            .collect()
    })
}

pub(crate) fn knob(path: &str) -> Option<&'static Knob> {
    knobs().iter().find(|k| k.path() == path)
}

// ── running values ─────────────────────────────────────────────────────────

/// The value a knob runs with: config.yaml's value when the file set it,
/// else this daemon's setting, as `_get_by_path` reads the dataclass.
pub(crate) fn running(cfg: &Config, knob: &Knob) -> Value {
    let path = knob.path();
    if let Some(v) = cfg.user_leaves.get(path)
        && !crate::mutants::active("config-read-typed-values")
    {
        return v.clone();
    }
    let v = setting(cfg, path).unwrap_or_else(|| panic!("no setting for knob {path}"));
    // An int knob some settings hold as a float (`retention_days`).
    match (knob.kind(), int_of(&v), v.as_f64()) {
        ("int", None, Some(f)) => json!(f as i64),
        _ => v,
    }
}

/// This daemon's setting under a knob's dotted path.
fn setting(cfg: &Config, path: &str) -> Option<Value> {
    let m = &cfg.memory;
    let d = &cfg.dream;
    let opt = |v: &Option<String>| v.as_deref().map_or(Value::Null, |s| json!(s));
    if let Some(field) = path.strip_prefix("memory.deep_dream.") {
        return cfg.deep_dream.as_dict.get(field).cloned();
    }
    Some(match path {
        "memory.surprise_threshold" => json!(m.surprise_threshold),
        "memory.search_confidence_floor" => json!(m.search_confidence_floor),
        "memory.top_k" => json!(m.top_k),
        "memory.hide_superseded" => json!(m.hide_superseded),
        "memory.reranker.enabled" => json!(m.reranker_enabled),
        "memory.reranker.fusion_weight" => json!(m.reranker.fusion_weight),
        "memory.reranker.top_n" => json!(m.reranker.top_n),
        "memory.reranker.skip_margin" => json!(m.reranker.skip_margin),
        "memory.bm25.enabled" => json!(m.bm25.enabled),
        "memory.bm25.weight" => json!(m.bm25.weight),
        "memory.bm25.cortex_enabled" => json!(m.bm25.cortex_enabled),
        "memory.retrieval_log.enabled" => json!(m.retrieval_log_enabled),
        "memory.retrieval_log.retention_days" => json!(m.retrieval_retention_days),
        "memory.retrieval_log.use_window_seconds" => json!(m.retrieval_log_use_window_seconds),
        "memory.mcp.compact_payloads" => json!(m.mcp.compact_payloads),
        "memory.mcp.entry_text_chars" => json!(m.mcp.entry_text_chars),
        "memory.cortex.search_first" => json!(m.cortex.search_first),
        "memory.cortex.guard_min_score" => json!(m.cortex.guard_min_score),
        "memory.cortex.protect_provenance" => json!(m.cortex.protect_provenance),
        "memory.cortex.supersede_confidence_margin" => {
            json!(m.cortex.supersede_confidence_margin)
        }
        "memory.cortex.auto_promote" => json!(m.cortex_auto_promote),
        "memory.cortex.dream_slot_match_threshold" => json!(m.cortex.dream_slot_match_threshold),
        "memory.cortex.pin_constraints" => json!(m.cortex.pin_constraints),
        "memory.dream.enabled" => json!(d.enabled),
        "memory.dream.min_batch" => json!(d.min_batch),
        "memory.dream.idle_seconds" => json!(d.idle_seconds),
        "memory.dream.max_batch" => json!(d.max_batch),
        "memory.dream.sweep_interval_seconds" => json!(d.sweep_interval_seconds),
        "memory.dream.extract_relations" => json!(d.extract_relations),
        "memory.dream.write_dedup_min_jaccard" => json!(d.write_dedup_min_jaccard),
        "memory.dream.alias_candidate_min_cosine" => json!(d.alias_candidate_min_cosine),
        "memory.dream.min_relation_confidence" => json!(d.min_relation_confidence),
        "memory.dream.relation_quarantine_below" => json!(d.relation_quarantine_below),
        "memory.dream.retype_quarantined_max" => json!(d.retype_quarantined_max),
        "memory.dream.literal_gate" => json!(d.literal_gate),
        "memory.dream.literal_gate_scope" => json!(d.literal_gate_scope),
        "memory.dream.span_gate" => json!(d.span_gate),
        "memory.dream.chronicle" => json!(d.chronicle),
        "memory.dream.digest_enabled" => json!(d.digest_enabled),
        "memory.dream.digest_target_chars" => json!(d.digest_target_chars),
        "memory.dream.digest_context_chars" => json!(d.digest_context_chars),
        "memory.dream.extractor_model_override" => opt(&d.extractor_model_override),
        "memory.dream.extractor_reasoning_effort" => opt(&d.extractor_reasoning_effort),
        "memory.dream.extractor_source" => json!(d.extractor_source),
        "memory.dream.extractor_base_url" => opt(&d.extractor_base_url),
        "memory.dream.extractor_model" => opt(&d.extractor_model),
        "memory.dream.extractor_timeout_seconds" => json!(d.extractor_timeout_seconds),
        "memory.dream.extractor_max_tokens" => json!(d.extractor_max_tokens),
        "memory.dream.extractor_mode" => json!(d.extractor_mode),
        "memory.dream.fallback_base_url" => opt(&d.fallback_base_url),
        "memory.dream.fallback_model" => opt(&d.fallback_model),
        "memory.dream.runs_keep" => json!(d.runs_keep),
        "memory.lessons.enabled" => json!(m.lessons_enabled),
        "memory.lessons.top_k" => json!(m.lessons_top_k),
        "memory.lessons.signal_retention_days" => json!(m.lessons_signal_retention_days),
        "memory.lessons.synthesize_in_dream" => json!(m.lessons_synthesize_in_dream),
        "memory.lessons.infer_outcomes" => json!(m.lessons_infer_outcomes),
        "memory.lessons.infer_outcomes_max_signals" => {
            json!(m.lessons_infer_outcomes_max_signals)
        }
        "memory.recall.driver" => json!(m.recall.driver),
        "memory.recall.default_hops" => json!(m.recall.default_hops),
        "memory.recall.default_top_k" => json!(m.recall.default_top_k),
        "memory.recall.max_searches_per_hop" => json!(m.recall.max_searches_per_hop),
        "memory.recall.max_total_searches" => json!(m.recall.max_total_searches),
        "memory.recall.time_budget_seconds" => json!(m.recall.time_budget_seconds),
        "memory.recall.skip_part_of_expansion" => json!(m.recall.skip_part_of_expansion),
        "memory.compaction.enabled" => json!(m.compaction_enabled),
        "memory.compaction.keep_per_slot" => json!(m.compaction_keep_per_slot),
        "memory.compaction.min_age_days" => json!(m.compaction_min_age_days),
        "time.relative_age" => json!(cfg.time.relative_age),
        _ => return None,
    })
}

// ── Python semantics ───────────────────────────────────────────────────────

/// Python `==` over decoded JSON: numbers and booleans by value
/// (`True == 1`, `1 == 1.0`), containers element by element.
pub(crate) fn py_eq(a: &Value, b: &Value) -> bool {
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::Bool(b) => Some(f64::from(u8::from(*b))),
            Value::Number(n) => n.as_f64(),
            _ => None,
        }
    }
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, p)| y.get(k).is_some_and(|q| py_eq(p, q)))
        }
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => match (int_of(a), int_of(b)) {
                (Some(i), Some(j)) => i == j,
                _ => x == y,
            },
            _ => a == b,
        },
    }
}

/// An integer-valued JSON int or boolean, exactly.
fn int_of(v: &Value) -> Option<i128> {
    match v {
        Value::Bool(b) => Some(i128::from(*b)),
        Value::Number(n) => {
            let text = number_text(n);
            if text.contains(['.', 'e', 'n', 'N', 'I']) {
                None
            } else {
                text.parse().ok()
            }
        }
        _ => None,
    }
}

/// Python's type name for a value `int()` / `float()` refuse.
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
        Value::String(_) => "str",
        Value::Bool(_) => "bool",
        Value::Number(_) => "float",
    }
}

/// Why `_coerce` raised, with the exception's text. The POST route
/// answers a `ValueError` 400 and the others 500; `read_config` skips the
/// value.
#[derive(Debug, PartialEq)]
pub(crate) enum Refused {
    Value(String),
    Type(String),
    Overflow(String),
}

/// A number as `_coerce` compares it with a knob bound.
#[derive(Clone, Copy)]
enum Num {
    Int(i128),
    Float(f64),
}

impl Num {
    fn lt(self, other: Num) -> bool {
        match (self, other) {
            (Num::Int(a), Num::Int(b)) => a < b,
            (a, b) => a.f() < b.f(),
        }
    }

    fn f(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }

    /// `str(v)`.
    fn text(self) -> String {
        match self {
            Num::Int(i) => i.to_string(),
            Num::Float(f) => float_repr(f),
        }
    }

    fn json(self) -> Value {
        match self {
            Num::Int(i) => serde_json::from_str(&i.to_string()).expect("integer"),
            Num::Float(f) => json!(f),
        }
    }
}

fn bound(v: &Value) -> Num {
    match int_of(v) {
        Some(i) => Num::Int(i),
        None => Num::Float(v.as_f64().expect("numeric knob bound")),
    }
}

/// A JSON number written as an integer, which `json.loads` makes an `int`
/// however long it is.
fn is_int_literal(n: &serde_json::Number) -> bool {
    !n.to_string().contains(['.', 'e', 'E'])
}

/// A JSON number as Python's `json.loads` holds it.
fn json_num(n: &serde_json::Number) -> Num {
    let v = Value::Number(n.clone());
    match int_of(&v) {
        Some(i) => Num::Int(i),
        None => Num::Float(
            n.to_string()
                .parse::<f64>()
                .expect("a JSON number parses as f64"),
        ),
    }
}

/// `_coerce(knob, value)`.
pub(crate) fn coerce(knob: &Knob, value: &Value) -> Result<Value, Refused> {
    let path = knob.path();
    let v = match knob.kind() {
        "bool" => {
            return Ok(Value::Bool(match value {
                Value::Bool(b) => *b,
                Value::String(s) => {
                    matches!(py_lower(py_strip(s)).as_str(), "1" | "true" | "yes" | "on")
                }
                other => truthy(other),
            }));
        }
        "int" => Num::Int(py_int(value)?),
        "float" => {
            let f = py_float(value)?;
            if !f.is_finite() {
                return Err(Refused::Value(format!("{path}: must be finite")));
            }
            Num::Float(f)
        }
        "enum" => {
            let v = py_str(value);
            let options: Vec<&str> = knob.item["options"]
                .as_array()
                .expect("enum options")
                .iter()
                .map(|o| o.as_str().expect("enum option"))
                .collect();
            if !options.contains(&v.as_str()) {
                let listed: Vec<String> =
                    options.iter().map(|o| crate::storage::py_repr(o)).collect();
                return Err(Refused::Value(format!(
                    "{path}: {} not in [{}]",
                    crate::storage::py_repr(&v),
                    listed.join(", ")
                )));
            }
            return Ok(json!(v));
        }
        _ => {
            if value.is_null() {
                return Ok(Value::Null);
            }
            let text = py_str(value);
            let v = py_strip(&text);
            if v.is_empty() {
                return Ok(Value::Null);
            }
            if knob.item.get("format").and_then(Value::as_str) == Some("url") {
                let lower = py_lower(v);
                if !(lower.starts_with("http://") || lower.starts_with("https://")) {
                    return Err(Refused::Value(format!("{path}: must be an http(s) URL")));
                }
            }
            return Ok(json!(v));
        }
    };
    if let Some(lo) = knob.item.get("min").map(bound)
        && v.lt(lo)
    {
        return Err(Refused::Value(format!(
            "{path}: {} < min {}",
            v.text(),
            lo.text()
        )));
    }
    if let Some(hi) = knob.item.get("max").map(bound)
        && hi.lt(v)
    {
        return Err(Refused::Value(format!(
            "{path}: {} > max {}",
            v.text(),
            hi.text()
        )));
    }
    Ok(v.json())
}

/// Python `int(value)` on a decoded JSON value.
fn py_int(value: &Value) -> Result<i128, Refused> {
    match value {
        Value::Bool(b) => Ok(i128::from(*b)),
        Value::Number(n) => match json_num(n) {
            Num::Int(i) => Ok(i),
            Num::Float(f) if f.is_nan() => {
                Err(Refused::Value("cannot convert float NaN to integer".into()))
            }
            Num::Float(f) if f.is_infinite() => Err(Refused::Overflow(
                "cannot convert float infinity to integer".into(),
            )),
            Num::Float(f) => Ok(f.trunc() as i128),
        },
        Value::String(s) => crate::dream::extractor::py_int_str(s).ok_or_else(|| {
            Refused::Value(format!(
                "invalid literal for int() with base 10: {}",
                crate::storage::py_repr(s)
            ))
        }),
        other => Err(Refused::Type(format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            type_name(other)
        ))),
    }
}

/// Python `float(value)` on a decoded JSON value.
fn py_float(value: &Value) -> Result<f64, Refused> {
    match value {
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        // `float(int)` past the float range.
        Value::Number(n) if is_int_literal(n) && json_num(n).f().is_infinite() => Err(
            Refused::Overflow("int too large to convert to float".into()),
        ),
        Value::Number(n) => Ok(json_num(n).f()),
        Value::String(s) => crate::dream::extractor::py_float_str(s).ok_or_else(|| {
            Refused::Value(format!(
                "could not convert string to float: {}",
                crate::storage::py_repr(s)
            ))
        }),
        other => Err(Refused::Type(format!(
            "float() argument must be a string or a real number, not '{}'",
            type_name(other)
        ))),
    }
}

/// Python truthiness of a decoded JSON value.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => json_num(n).f() != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python's `str.isspace` set: Rust's `White_Space` plus U+001C..U+001F.
fn py_is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub(crate) fn py_strip(s: &str) -> &str {
    s.trim_matches(py_is_space)
}

fn py_lower(s: &str) -> String {
    s.to_lowercase()
}

// ── read_config ────────────────────────────────────────────────────────────

/// The process environment, as the routes read it.
pub(crate) type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

pub(crate) fn process_env(name: &str) -> Option<String> {
    // The routes save to this file. A test daemon has a data directory of its
    // own and must never write to the one of whoever runs the tests.
    if cfg!(test) && name == "PSEUDOLIFE_MCP_CONFIG" {
        return None;
    }
    std::env::var(name).ok()
}

/// `config_path_for`: `PSEUDOLIFE_MCP_CONFIG` when set and non-empty, else
/// `<data_dir>/config.yaml`, as `str(Path(...))` prints it.
pub(crate) fn config_path_for(env: Env, data_dir: &Path) -> String {
    match env("PSEUDOLIFE_MCP_CONFIG") {
        Some(path) if !path.is_empty() => crate::documents::py_path(&path).shown,
        _ => {
            let dir = crate::documents::py_path(&data_dir.to_string_lossy()).shown;
            let joined = if dir == "." {
                "config.yaml".to_string()
            } else {
                format!("{dir}{}config.yaml", std::path::MAIN_SEPARATOR)
            };
            crate::documents::py_path(&joined).shown
        }
    }
}

/// `_saved_file`: config.yaml as last written, or an empty mapping when it
/// is absent, unreadable or not a mapping.
fn saved_file(path: &str) -> Vec<(Node, Node)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    match yaml_load::load_reading(&text) {
        Ok(Some(Node::Map(entries))) => entries,
        _ => Vec::new(),
    }
}

/// `_nested_get`.
fn nested_get<'a>(entries: &'a [(Node, Node)], path: &str) -> Option<&'a Node> {
    let mut cur: Option<&Node> = None;
    let mut level = entries;
    for part in path.split('.') {
        let found = level.iter().find_map(|(k, v)| match k {
            Node::Str(s) if s == part => Some(v),
            _ => None,
        })?;
        cur = Some(found);
        level = match found {
            Node::Map(inner) => inner,
            _ => &[],
        };
    }
    cur
}

/// A loaded YAML value as `_coerce` receives it; infinities stay numbers.
fn node_value(node: &Node) -> Value {
    match node {
        Node::Float(f) if f.is_infinite() => {
            serde_json::from_str(if *f > 0.0 { "1e400" } else { "-1e400" }).expect("number")
        }
        other => node_json(other),
    }
}

/// `read_config`: every knob with its running value, grouped in first-seen
/// order. A saved value that is none of its knob's (a hand edit since the
/// start) is not shown: the page must still open, since it is where such a
/// value is put right. (Python answered 500 for an infinite one under a
/// restart int knob.)
pub(crate) fn read_config(cfg: &Config, env: Env, data_dir: &Path) -> Value {
    let config_path = config_path_for(env, data_dir);
    let saved = saved_file(&config_path);
    let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
    for knob in knobs() {
        let current = running(cfg, knob);
        let mut item = knob.item.clone();
        item.insert("value".into(), current.clone());
        let keyed = keyed(cfg, env, knob.path());
        if keyed {
            item.insert("restart".into(), json!(true));
            item.insert("keyed".into(), json!(true));
            if let Some(Value::String(help)) = item.get_mut("help") {
                help.push_str(&keyed_help(knob.path()));
            }
        }
        let clear_waits = knob.path() == CARD_MODEL && clear_waits(cfg, env);
        if clear_waits {
            item.insert("clear_waits".into(), json!(true));
            if let Some(Value::String(help)) = item.get_mut("help") {
                help.push_str(CLEAR_HELP);
            }
        }
        if (knob.restart() || keyed || clear_waits)
            && !crate::mutants::active("config-read-no-saved")
        {
            let shown = nested_get(&saved, knob.path())
                .and_then(|node| coerce(knob, &node_value(node)).ok())
                // Of the card's model only the clearing waits.
                .filter(|v| !clear_waits || unset(v));
            if let Some(v) = shown
                && !as_running(&v, &current)
            {
                item.insert("saved".into(), v);
            }
        }
        match groups.iter_mut().find(|(name, _)| *name == knob.group) {
            Some((_, list)) => list.push(Value::Object(item)),
            None => groups.push((knob.group.clone(), vec![Value::Object(item)])),
        }
    }
    json!({
        "config_path": config_path,
        "groups": groups
            .into_iter()
            .map(|(name, knobs)| json!({"name": name, "knobs": knobs}))
            .collect::<Vec<_>>(),
    })
}

// ── write_config ───────────────────────────────────────────────────────────

/// Why a write refused: a `ValueError` (400) or another exception (500),
/// each answered `{"error": text}`.
#[derive(Debug, PartialEq)]
pub(crate) enum WriteError {
    Invalid(String),
    Failed(String),
}

impl From<Refused> for WriteError {
    fn from(r: Refused) -> Self {
        match r {
            Refused::Value(t) => WriteError::Invalid(t),
            Refused::Type(t) | Refused::Overflow(t) => WriteError::Failed(t),
        }
    }
}

/// `str(path).strip().casefold()` names `coordination.maintainer` or a key
/// under it. Lower-casing equals case folding here: no character folds to
/// the target's ASCII letters except their own upper and lower case.
fn protected(path: &str) -> bool {
    let folded = py_strip(path).to_lowercase();
    folded == "coordination.maintainer"
        || folded.starts_with("coordination.maintainer.")
        // v59: whose principals are the owner's, config.yaml only.
        || folded == "coordination.not_owner_principals"
        || folded.starts_with("coordination.not_owner_principals.")
}

/// A coerced value as YAML writes it. An integer past i64 (an int knob
/// without a `max`) is refused; Python writes it.
fn value_node(path: &str, v: &Value) -> Result<Node, WriteError> {
    Ok(match v {
        Value::Null => Node::Null,
        Value::Bool(b) => Node::Bool(*b),
        Value::String(s) => Node::Str(s.clone()),
        Value::Number(n) => match int_of(v) {
            Some(i) => Node::Int(
                i64::try_from(i)
                    .map_err(|_| WriteError::Invalid(format!("{path}: {i} is out of range")))?,
            ),
            None => Node::Float(n.as_f64().expect("a coerced float")),
        },
        other => unreachable!("coerce returns scalars, not {other}"),
    })
}

/// Python's type name for a document `_nested_set` cannot index.
fn node_type(node: &Node) -> &'static str {
    match node {
        Node::Null => "NoneType",
        Node::Bool(_) => "bool",
        Node::Int(_) => "int",
        Node::Float(_) => "float",
        Node::Str(_) | Node::MergeKey => "str",
        Node::Seq(_) => "list",
        Node::Map(_) => "dict",
        Node::Unsupported { .. } => unreachable!("startup-only YAML scalar"),
    }
}

/// `_nested_set`: walk (or create) the mappings, replacing a non-mapping on
/// the way, and set the leaf in place or at the end.
fn nested_set(entries: &mut Vec<(Node, Node)>, path: &str, value: Node) {
    let parts: Vec<&str> = path.split('.').collect();
    let (leaf, walk) = parts.split_last().expect("a dotted path");
    let mut cur = entries;
    for part in walk {
        let at = match cur
            .iter()
            .position(|(k, _)| matches!(k, Node::Str(s) if s == part))
        {
            Some(at) => at,
            None => {
                cur.push((Node::Str((*part).to_string()), Node::Map(Vec::new())));
                cur.len() - 1
            }
        };
        if !matches!(cur[at].1, Node::Map(_)) {
            cur[at].1 = Node::Map(Vec::new());
        }
        let Node::Map(next) = &mut cur[at].1 else {
            unreachable!("made a mapping above")
        };
        cur = next;
    }
    match cur
        .iter_mut()
        .find(|(k, _)| matches!(k, Node::Str(s) if s == leaf))
    {
        Some(slot) => slot.1 = value,
        None => cur.push((Node::Str((*leaf).to_string()), value)),
    }
}

/// `tempfile.mkstemp(dir=..., prefix=..., suffix=...)`: a new file with a
/// random 8-character name part, created exclusively, mode 0600.
fn mkstemp(dir: &Path, prefix: &str, suffix: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789_";
    for _ in 0..100 {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).expect("system randomness");
        let name: String = bytes
            .iter()
            .map(|b| LETTERS[usize::from(*b) % LETTERS.len()] as char)
            .collect();
        let path = dir.join(format!("{prefix}{name}{suffix}"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "No usable temporary file name found",
    ))
}

/// `os.path.abspath`, as `mkstemp` returns its name.
fn abspath(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    crate::documents::py_path(&abs.to_string_lossy()).shown
}

fn io_text(e: &std::io::Error) -> String {
    e.to_string()
}

/// `write_config`: validate the `{dotted.path: value}` patch, merge it into
/// config.yaml (a timestamped backup first, then an atomic replace), and
/// answer `{applied, restart_required, config_path, backup}`.
pub(crate) fn write_config(
    service: &crate::service::Service,
    env: Env,
    patch: &Value,
) -> Result<Value, WriteError> {
    write_config_inner(env, &service.data_dir, patch, Some(service))
}

/// File-only oracle cases exercise persistence without a running service.
#[cfg(test)]
fn write_config_with(env: Env, data_dir: &Path, patch: &Value) -> Result<Value, WriteError> {
    write_config_inner(env, data_dir, patch, None)
}

fn write_config_inner(
    env: Env,
    data_dir: &Path,
    patch: &Value,
    service: Option<&crate::service::Service>,
) -> Result<Value, WriteError> {
    static WRITE_LOCK: Mutex<()> = Mutex::new(());
    let _held = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let patch = match patch {
        Value::Object(p) if !p.is_empty() => p,
        _ => return Err(WriteError::Invalid("empty patch".into())),
    };
    if patch.keys().any(|path| protected(path))
        && !crate::mutants::active("config-write-unprotected")
    {
        return Err(WriteError::Invalid("config_protected".into()));
    }
    let mut coerced: Vec<(&str, Node)> = Vec::new();
    for (path, raw) in patch {
        let knob =
            knob(path).ok_or_else(|| WriteError::Invalid(format!("unknown knob: {path}")))?;
        let v = coerce(knob, raw)?;
        coerced.push((path, value_node(path, &v)?));
    }

    let shown = config_path_for(env, data_dir);
    let cfg_path = PathBuf::from(&shown);
    let exists = cfg_path.exists();
    let mut existing = Vec::new();
    if exists {
        let bytes = std::fs::read(&cfg_path).map_err(|e| WriteError::Failed(io_text(&e)))?;
        let text = String::from_utf8(bytes).map_err(|e| {
            let at = e.utf8_error().valid_up_to();
            WriteError::Invalid(format!(
                "'utf-8' codec can't decode byte 0x{:02x} in position {at}: invalid start byte",
                e.as_bytes()[at]
            ))
        })?;
        let loaded = if crate::mutants::active("config-write-yaml12") {
            crate::config::safe_load(&text)
        } else {
            yaml_load::load_rewriting(&text)
        };
        match loaded.map_err(WriteError::Failed)? {
            // `yaml.safe_load(f) or {}`.
            Some(Node::Map(entries)) => existing = entries,
            Some(node) if node_truthy(&node) => {
                return Err(WriteError::Failed(format!(
                    "'{}' object has no attribute 'get'",
                    node_type(&node)
                )));
            }
            _ => {}
        }
    }
    for (path, value) in &coerced {
        nested_set(&mut existing, path, value.clone());
    }
    // The settings this save will publish, whole before the file changes:
    // what can fail fails here, with the file and the daemon untouched. The
    // write lock keeps any other save from publishing in between.
    let next = service.map(|service| {
        let mut next = (*service.runtime_config()).clone();
        let kept = clear_waits(&next, env);
        let waits = |path: &str, node: &Node| {
            keyed(&next, env, path) || (kept && path == CARD_MODEL && unset(&node_value(node)))
        };
        let now: Vec<_> = coerced
            .iter()
            .filter(|(path, node)| !waits(path, node))
            .cloned()
            .collect();
        let applied = apply_live(&mut next, &now);
        (service, next, applied)
    });
    let text = yaml_dump::safe_dump(&Node::Map(existing));
    if let Some((_, next, _)) = &next
        && coerced.iter().any(|(path, value)| {
            SWEEP_SWITCHES.contains(path) && node_value(value) == Value::Bool(true)
        })
        && let Some(refusal) = unusable_interval(next, &text)
    {
        return Err(WriteError::Invalid(refusal));
    }

    let parent = match cfg_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let name = cfg_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    std::fs::create_dir_all(&parent).map_err(|e| WriteError::Failed(io_text(&e)))?;
    let mut backup = Value::Null;
    if exists {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let (path, file) = mkstemp(&parent, &format!("{name}.{stamp}."), ".bak")
            .map_err(|e| WriteError::Failed(io_text(&e)))?;
        drop(file);
        if let Err(e) = std::fs::copy(&cfg_path, &path) {
            let _ = std::fs::remove_file(&path);
            return Err(WriteError::Failed(io_text(&e)));
        }
        backup = json!(abspath(&path));
    }

    // Text mode: Windows writes each newline as CRLF.
    #[cfg(windows)]
    let text = text.replace('\n', "\r\n");
    let (tmp, mut file) = mkstemp(&parent, &format!("{name}."), ".tmp")
        .map_err(|e| WriteError::Failed(io_text(&e)))?;
    let written =
        std::io::Write::write_all(&mut file, text.as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    let replaced = written.and_then(|()| std::fs::rename(&tmp, &cfg_path));
    let _ = std::fs::remove_file(&tmp);
    replaced.map_err(|e| WriteError::Failed(io_text(&e)))?;

    let applied = next.map_or_else(Vec::new, |(service, next, mut applied)| {
        // A restart knob saved back to the value the daemon runs with waits
        // for nothing.
        applied.extend(coerced.iter().filter_map(|(path, node)| {
            let knob = knob(path).filter(|k| k.restart() || keyed(&next, env, path))?;
            as_running(&node_value(node), &running(&next, knob)).then(|| (*path).to_string())
        }));
        service.publish_config(next);
        applied
    });
    let restart: Vec<&str> = coerced
        .iter()
        .map(|(path, _)| *path)
        .filter(|path| !applied.iter().any(|p| p == path))
        .collect();
    Ok(json!({
        "applied": applied,
        "restart_required": restart,
        "config_path": shown,
        "backup": backup,
    }))
}

/// The knobs that switch the sweep on.
const SWEEP_SWITCHES: [&str; 2] = ["memory.dream.enabled", "memory.retrieval_log.enabled"];

/// Why a save that switches the sweep on cannot stand, and what to do: the
/// interval the daemon would run with (`next`), or the one it would start
/// with (`text`, the file as this save writes it), is no number. A start
/// checks the interval only while a switch is on, so one can lie there
/// unnoticed until then, from before the start or from a hand edit since. Of
/// the latter the Console shows nothing, and it sends no value that equals the
/// running one. A file with another fault is not this check's business.
fn unusable_interval(next: &Config, text: &str) -> Option<String> {
    let refusal = crate::config_check::sweep_refusal;
    if let Some(reason) = refusal(next) {
        return Some(format!("{reason}; save a number for it first"));
    }
    let reason = refusal(&crate::config::load_str(text).ok()?)?;
    Some(format!(
        "{reason} in config.yaml; correct it there, or save a number other than the running \
         one for it first"
    ))
}

/// Set the live knobs of a save in `config`, each as `config::load` reads it
/// from the written file, and answer their paths. Only knobs whose every
/// consumer reads the runtime snapshot belong here: the Extractor, Dream and
/// Deep dream groups, whose readers cannot reach the boot copy
/// (`BootConfig`), and seven others. The values have passed `coerce`, so each
/// has its knob's type.
fn apply_live(config: &mut Config, changes: &[(&str, Node)]) -> Vec<String> {
    let mut applied = Vec::new();
    for (path, node) in changes {
        let value = node_value(node);
        let flag = || value.as_bool().expect("a bool knob");
        let int = || value.as_i64().expect("an int knob");
        let float = || value.as_f64().expect("a float knob");
        let choice = || value.as_str().expect("an enum knob").to_string();
        // A cleared string is YAML null.
        let text = || value.as_str().map(str::to_string);
        let d = &mut config.dream;
        let dd = &mut config.deep_dream;
        match *path {
            "memory.surprise_threshold" => {
                config.memory.surprise_threshold = float();
            }
            "memory.compaction.enabled" => {
                config.memory.compaction_enabled = flag();
            }
            "memory.compaction.keep_per_slot" => {
                config.memory.compaction_keep_per_slot = int();
            }
            "memory.compaction.min_age_days" => {
                config.memory.compaction_min_age_days = float();
            }
            "memory.retrieval_log.retention_days" => {
                config.memory.retrieval_retention_days = float();
            }
            "memory.lessons.signal_retention_days" => {
                config.memory.lessons_signal_retention_days = int();
            }
            "memory.dream.runs_keep" => d.runs_keep = int(),
            "memory.dream.enabled" => d.enabled = flag(),
            "memory.dream.min_batch" => d.min_batch = int(),
            "memory.dream.idle_seconds" => d.idle_seconds = float(),
            "memory.dream.max_batch" => d.max_batch = int(),
            "memory.dream.sweep_interval_seconds" => {
                d.sweep_interval_seconds = float();
                d.sweep_interval_ok = true;
            }
            "memory.dream.extract_relations" => d.extract_relations = flag(),
            "memory.dream.write_dedup_min_jaccard" => d.write_dedup_min_jaccard = float(),
            "memory.dream.alias_candidate_min_cosine" => d.alias_candidate_min_cosine = float(),
            "memory.dream.min_relation_confidence" => d.min_relation_confidence = float(),
            "memory.dream.relation_quarantine_below" => d.relation_quarantine_below = float(),
            "memory.dream.retype_quarantined_max" => d.retype_quarantined_max = int(),
            "memory.dream.literal_gate" => d.literal_gate = choice(),
            "memory.dream.literal_gate_scope" => d.literal_gate_scope = choice(),
            "memory.dream.span_gate" => d.span_gate = choice(),
            "memory.dream.chronicle" => d.chronicle = flag(),
            "memory.dream.digest_enabled" => d.digest_enabled = flag(),
            "memory.dream.digest_target_chars" => d.digest_target_chars = int(),
            "memory.dream.digest_context_chars" => d.digest_context_chars = int(),
            "memory.dream.extractor_model_override" => d.extractor_model_override = text(),
            "memory.dream.extractor_reasoning_effort" => d.extractor_reasoning_effort = text(),
            "memory.dream.extractor_source" => d.extractor_source = choice(),
            "memory.dream.extractor_base_url" => d.extractor_base_url = text(),
            "memory.dream.extractor_model" => d.extractor_model = text(),
            "memory.dream.extractor_timeout_seconds" => d.extractor_timeout_seconds = float(),
            "memory.dream.extractor_max_tokens" => d.extractor_max_tokens = int(),
            "memory.dream.extractor_mode" => d.extractor_mode = choice(),
            "memory.dream.fallback_base_url" => d.fallback_base_url = text(),
            "memory.dream.fallback_model" => d.fallback_model = text(),
            "memory.deep_dream.judge_mode" => dd.judge_mode = choice(),
            "memory.deep_dream.judges_enabled" => dd.judges_enabled = flag(),
            "memory.deep_dream.judge_snippet_max_chars" => dd.judge_snippet_max_chars = int(),
            "memory.deep_dream.judge_second_opinion" => dd.judge_second_opinion = flag(),
            "memory.deep_dream.judge_second_model" => dd.judge_second_model = text(),
            "memory.deep_dream.judge_url" => dd.judge_url = text(),
            "memory.deep_dream.judge_model" => dd.judge_model = text(),
            "memory.deep_dream.judge_second_url" => dd.judge_second_url = text(),
            "memory.deep_dream.link_judge_mode" => dd.link_judge_mode = choice(),
            "memory.deep_dream.link_judge_two_vote" => dd.link_judge_two_vote = choice(),
            "memory.deep_dream.link_two_vote_min_confidence" => {
                dd.link_two_vote_min_confidence = float();
            }
            "memory.deep_dream.judge_tiebreak_mode" => dd.judge_tiebreak_mode = choice(),
            "memory.deep_dream.judge_third_model" => dd.judge_third_model = text(),
            "memory.deep_dream.judge_third_url" => dd.judge_third_url = text(),
            "memory.deep_dream.junk_judge_mode" => dd.junk_judge_mode = choice(),
            "memory.deep_dream.curation_judge_mode" => dd.curation_judge_mode = choice(),
            "memory.deep_dream.candidate_judge_mode" => dd.candidate_judge_mode = choice(),
            "memory.deep_dream.analyzer_file_duplicates" => dd.analyzer_file_duplicates = flag(),
            "memory.deep_dream.orphan_sweep" => dd.orphan_sweep = flag(),
            _ => continue,
        }
        // The review fingerprints sign the group as the file spells it.
        if let Some(field) = path.strip_prefix("memory.deep_dream.") {
            dd.as_dict.insert(field.into(), value.clone());
        }
        config.user_leaves.insert((*path).into(), value);
        applied.push((*path).to_string());
    }
    applied
}

/// Python truthiness of a loaded document.
fn node_truthy(node: &Node) -> bool {
    match node {
        Node::Null => false,
        Node::Bool(b) => *b,
        Node::Int(i) => *i != 0,
        Node::Float(f) => *f != 0.0,
        Node::Str(s) => !s.is_empty(),
        Node::Seq(items) => !items.is_empty(),
        Node::Map(entries) => !entries.is_empty(),
        Node::MergeKey => true,
        Node::Unsupported { .. } => unreachable!("startup-only YAML scalar"),
    }
}

#[cfg(test)]
#[path = "config_io_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "config_io_live_tests.rs"]
mod live_tests;

#[cfg(test)]
#[path = "config_io_live_table_tests.rs"]
mod live_table_tests;

#[cfg(test)]
#[path = "config_io_live_dream_tests.rs"]
mod live_dream_tests;
