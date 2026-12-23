//! What an extractor endpoint says it serves (`GET {base_url}/models`), and
//! the models OpenAI retires from Codex.
//!
//! A Codex CLI shim that knows the retirements serves the successors itself
//! and says so (`model_notes`). One started from an earlier release asks
//! OpenAI for its launch model until somebody replaces it, which `update`
//! cannot do for a shim it did not register. Every such shim takes a
//! concrete `gpt-*` name from the request, so the daemon asks it for the
//! successor instead: `Compat::post` does, for every call the daemon makes.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

/// The names every shim answers with its launch model and lists.
const ALIASES: [&str; 2] = super::extractor::ALIAS_MODEL_NAMES;
/// A read that failed is tried again after this long: a daemon that starts
/// before the shim must not keep asking for a retired model for the five
/// minutes an answer is kept.
const FAILED_READ_TTL: Duration = Duration::from_secs(30);
/// How long the last answer to a successor stands in for the shim's own
/// health: as long as a `/models` answer when it worked, less when not.
const WORKED_TTL: Duration = Duration::from_secs(300);
const FAILED_TTL: Duration = Duration::from_secs(60);

/// A model OpenAI retires from Codex, the one it names in its place and the
/// date as the messages say it. No date is checked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Retired {
    pub id: &'static str,
    pub successor: &'static str,
    on: &'static str,
}

const RETIRED: &[(&str, &str, &str)] = &[
    // >>> extractor catalogue: retired models >>>
    ("gpt-5.6-terra", "gpt-6.1-terra", "23 December 2026"),
    ("gpt-5.6-sol", "gpt-6.2-sol", "23 December 2026"),
    // <<< extractor catalogue: retired models <<<
];

impl Retired {
    fn find(model: &str) -> Option<Self> {
        RETIRED
            .iter()
            .find(|(id, ..)| *id == model)
            .map(|&(id, successor, on)| Retired { id, successor, on })
    }

    /// The dream status' sentence for a shim that does not say it itself.
    fn note(&self) -> String {
        format!(
            "OpenAI's retirement date for {} in Codex is {}, so the daemon asks this shim for {} in its place.",
            self.id, self.on, self.successor
        )
    }
}

/// Whether a request for `model` can reach a retired one: a launch-model
/// alias or a retired id. Only for these is `/models` read before a call.
pub(super) fn may_be_retired(model: &str) -> bool {
    ALIASES.contains(&model) || model == "judge" || Retired::find(model).is_some()
}

/// One `/models` answer.
#[derive(Debug, Clone, Default)]
pub(super) struct Served {
    /// The first listed id, which a shim answers its aliases with; its
    /// successor when the daemon asks an older Codex shim for that instead.
    pub first: Option<String>,
    /// What a shim says about names it answers with another model.
    notes: Map<String, Value>,
    /// The launch model of a Codex CLI shim from before the retirements.
    older_codex_shim: Option<String>,
}

impl Served {
    pub(super) fn read(body: &[u8]) -> Self {
        let first = super::extractor::served_id(body);
        let Ok(Value::Object(mut answer)) = serde_json::from_slice::<Value>(body) else {
            return Served {
                first,
                ..Default::default()
            };
        };
        let ids: Vec<&str> = answer
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.get("id")?.as_str())
            .collect();
        // Exactly what every released Codex shim lists: both aliases and the
        // models retired since. A server of somebody's own lists no aliases,
        // the Claude shim no GPT model, and a shim that knows the
        // retirements has `model_notes`, whatever its launch model.
        let older = !answer.contains_key("model_notes")
            && ALIASES.iter().all(|alias| ids.contains(alias))
            && ids.iter().any(|id| Retired::find(id).is_some());
        let older_codex_shim = first.clone().filter(|_| older);
        let first = match older_codex_shim.as_deref().and_then(Retired::find) {
            Some(gone) => Some(gone.successor.to_string()),
            None => first,
        };
        let notes = match answer.remove("model_notes") {
            Some(Value::Object(notes)) => notes,
            _ => Map::new(),
        };
        Served {
            first,
            notes,
            older_codex_shim,
        }
    }

    /// The retired model an older Codex shim would ask OpenAI for when the
    /// request says `model`: that name when it is of the shim's own family,
    /// else its launch model (the rule of every released one).
    pub(super) fn retired_for(&self, model: &str) -> Option<Retired> {
        let launch = self.older_codex_shim.as_deref()?;
        let own = model.starts_with("gpt-") || model.starts_with("codex-");
        Retired::find(if own { model } else { launch })
    }

    /// An older Codex shim whose own launch model is retired, which is the
    /// model its `/health` tests.
    pub(super) fn launch_retired(&self) -> bool {
        self.older_codex_shim
            .as_deref()
            .is_some_and(|launch| Retired::find(launch).is_some())
    }

    /// The sentence about `model` when another model answers it.
    pub(super) fn note(&self, model: &str) -> Option<Value> {
        self.notes
            .get(model)
            .filter(|note| note.is_string())
            .cloned()
            .or_else(|| self.retired_for(model).map(|gone| json!(gone.note())))
    }
}

/// `body` with its `model` replaced and every other byte's meaning kept.
pub(super) fn with_model(body: &str, model: &str) -> Option<String> {
    let mut request = crate::mcp::py_loads::loads_reply(body)?;
    request
        .as_object_mut()?
        .insert("model".into(), json!(model));
    Some(crate::pyjson::dumps(&request))
}

// ── the two caches ───────────────────────────────────────────────────────

type ServedCache = Mutex<HashMap<String, (Served, Instant, Duration)>>;

fn served_cache() -> &'static ServedCache {
    static CACHE: OnceLock<ServedCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The endpoint's last answer while it is fresh; no request.
pub(super) fn known(base_url: &str) -> Option<Served> {
    let cache = served_cache().lock().expect("served cache");
    let (served, at, ttl) = cache.get(base_url.trim_end_matches('/'))?;
    (at.elapsed() < *ttl).then(|| served.clone())
}

/// Keep an answer (`None`: the read failed) and return what now stands: a
/// failed read leaves what the endpoint said before, since a busy shim that
/// misses one read is still the same shim.
pub(super) fn keep(
    base_url: &str,
    answer: Option<Served>,
    asked: Instant,
    ttl: Duration,
) -> Served {
    let mut cache = served_cache().lock().expect("served cache");
    let key = base_url.trim_end_matches('/').to_string();
    let (served, ttl) = match answer {
        Some(served) => (served, ttl),
        None => (
            cache.remove(&key).map(|(old, ..)| old).unwrap_or_default(),
            FAILED_READ_TTL,
        ),
    };
    cache.insert(key, (served.clone(), asked, ttl));
    served
}

type AnsweredCache = Mutex<HashMap<(String, String), (bool, Instant)>>;

fn answered_cache() -> &'static AnsweredCache {
    static CACHE: OnceLock<AnsweredCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Note whether a call answered, for a shim whose own health cannot say it.
pub(super) fn note_answered(base_url: &str, model: &str, worked: bool) {
    if known(base_url).is_some_and(|served| served.launch_retired()) {
        answered_cache().lock().expect("answered cache").insert(
            (base_url.trim_end_matches('/').into(), model.into()),
            (worked, Instant::now()),
        );
    }
}

/// Whether that shim last answered a call for `model`; `None` when no call
/// is recent enough to say.
pub(super) fn answered(base_url: &str, model: &str) -> Option<bool> {
    let cache = answered_cache().lock().expect("answered cache");
    let (worked, at) = cache.get(&(base_url.trim_end_matches('/').into(), model.into()))?;
    let ttl = if *worked { WORKED_TTL } else { FAILED_TTL };
    (at.elapsed() < ttl).then_some(*worked)
}

#[cfg(test)]
#[path = "served_tests.rs"]
mod tests;
#[cfg(test)]
pub(super) use tests::shim_0_31;
