//! What an extractor endpoint says it serves (`GET {base_url}/models`), and
//! the models OpenAI retires from Codex.
//!
//! A Codex CLI shim that knows the retirements serves the successors itself
//! and says so (`model_notes`). One started from an earlier release asks
//! OpenAI for its launch model until somebody replaces it, which `update`
//! cannot do for a shim it did not register. Every such shim takes a
//! concrete `gpt-*` name from the request, so the daemon asks it for the
//! successor instead: `Compat::post` does, for every call the daemon makes.
//!
//! One rule decides. Only a list read for the call itself makes a server an
//! older Codex shim; such a shim is asked for the successor under every name
//! it would answer with a retired model; anything unclear leaves the request
//! as it is and is asked again soon.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

/// The names every shim answers with its launch model and lists.
const ALIASES: [&str; 2] = super::extractor::ALIAS_MODEL_NAMES;
/// How long an unclear answer to `/models` stands (nobody answered, or an
/// error that is not "no such page"): long enough not to ask in a loop.
const UNCLEAR_TTL: Duration = Duration::from_secs(30);
/// How long the last word on an older shim's successor stands in for the
/// shim's own health: as long as a list when it answered, less when not.
const YES_TTL: Duration = Duration::from_secs(300);
const NO_TTL: Duration = Duration::from_secs(60);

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

/// The names a shim is set up with that can reach a retired model: a
/// launch-model alias or a retired id.
pub(super) fn may_be_retired(model: &str) -> bool {
    ALIASES.contains(&model) || model == "judge" || Retired::find(model).is_some()
}

/// Whether `model` is what the daemon or a shim serves for a retired one.
pub(super) fn is_successor(model: &str) -> bool {
    RETIRED.iter().any(|(_, successor, _)| *successor == model)
}

/// One `/models` answer.
#[derive(Debug, Clone, Default)]
pub(super) struct Served {
    /// The first listed id, which a shim answers its aliases with; its
    /// successor when the daemon asks an older Codex shim for that instead.
    pub first: Option<String>,
    /// The first listed id as it is.
    listed: Option<String>,
    /// What a shim says about names it answers with another model.
    notes: Map<String, Value>,
    /// The launch model of a Codex CLI shim from before the retirements.
    older_codex_shim: Option<String>,
}

impl Served {
    /// `None` when the body has no `data` array or an `error` field, whatever
    /// is in it, so is no list: an error a proxy sends with a 200 says nothing
    /// about the server.
    pub(super) fn read(body: &[u8]) -> Option<Self> {
        let first = super::extractor::served_id(body);
        let Ok(Value::Object(mut answer)) = serde_json::from_slice::<Value>(body) else {
            return None;
        };
        if answer.contains_key("error") {
            return None;
        }
        let ids: Vec<&str> = answer
            .get("data")?
            .as_array()?
            .iter()
            .filter_map(|entry| entry.get("id")?.as_str())
            .collect();
        // Field for field what every Codex shim from before the retirements
        // sends, v0.15.0 to v0.31.0, native and Python: nothing beside the
        // ids, both aliases last, and a model retired since. A server of
        // somebody's own says more of its models (`created`, `owned_by`), the
        // Claude shim lists no GPT model, and a shim that knows the
        // retirements adds `model_notes`.
        let only = |object: &Map<String, Value>, keys: [&str; 2], kind: &str| {
            object.len() == 2
                && keys.iter().all(|key| object.contains_key(*key))
                && object.get("object").and_then(Value::as_str) == Some(kind)
        };
        let entries = answer.get("data")?.as_array()?;
        let older = only(&answer, ["object", "data"], "list")
            && entries.iter().all(|entry| {
                let entry = entry.as_object();
                entry.is_some_and(|entry| only(entry, ["object", "id"], "model"))
            })
            && ids.len() == entries.len()
            && ids.ends_with(&ALIASES)
            && ids.iter().any(|id| Retired::find(id).is_some());
        let listed = first.clone();
        let older_codex_shim = first.clone().filter(|_| older);
        let first = match older_codex_shim.as_deref().and_then(Retired::find) {
            Some(gone) => Some(gone.successor.to_string()),
            None => first,
        };
        let notes = match answer.remove("model_notes") {
            Some(Value::Object(notes)) => notes,
            _ => Map::new(),
        };
        Some(Served {
            first,
            listed,
            notes,
            older_codex_shim,
        })
    }

    /// What the daemon keeps of a list that was asked for with a key: whether
    /// an older Codex shim sent it, and which retired model it launches. Both
    /// are said in the daemon's own constants, so no text of the answer is
    /// kept, and nothing a server puts there, an echoed key say, goes anywhere.
    pub(super) fn in_own_words(self) -> Self {
        let Some(launch) = self.older_codex_shim else {
            return Served::default();
        };
        let gone = Retired::find(&launch);
        Served {
            first: gone.map(|gone| gone.successor.to_string()),
            listed: gone.map(|gone| gone.id.to_string()),
            notes: Map::new(),
            older_codex_shim: Some(gone.map_or("", |gone| gone.id).to_string()),
        }
    }

    /// What the status and the judges are told of an endpoint with a key, from
    /// its `own` answer (`None`: unclear) and `public`, the list read without
    /// the key. That one names the model behind an alias only for an endpoint
    /// that is no older shim, as it always did, or for a shim it shows too:
    /// what an older shim is asked for is not what it lists, so where the own
    /// answer cannot say, nothing is told.
    pub(super) fn with_key(own: Option<Served>, public: Served, seen_older: bool) -> Self {
        let shows_a_shim = public.older_codex_shim.is_some();
        match own {
            Some(own) if own.launch_retired() => own,
            Some(own) if own.older_codex_shim.is_some() => {
                let same_kind = shows_a_shim && !public.launch_retired();
                let first = public.listed.filter(|_| same_kind);
                Served { first, ..own }
            }
            None if shows_a_shim || seen_older => Served::default(),
            _ => Served {
                first: public.listed.clone(),
                older_codex_shim: None,
                ..public
            },
        }
    }

    /// The retired model an older Codex shim would ask OpenAI for when the
    /// request says `model`: that name when it is of the shim's own family,
    /// else its launch model (the rule of every released one).
    pub(super) fn retired_for(&self, model: &str) -> Option<Retired> {
        let launch = self.older_codex_shim.as_deref()?;
        Retired::find(model).or_else(|| {
            let launch = Retired::find(launch)?;
            (!served_as_named(model)).then_some(launch)
        })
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

// ── what is remembered ───────────────────────────────────────────────────
//
// A model name is changed only on a list read for that very call
// (`Compat::post`), never on anything below: a remembered list feeds the
// status and the judges' observed model, and says whether a call has a
// reason to read a new one first.

struct Remembered {
    served: Served,
    asked: Instant,
    ttl: Duration,
    /// The server said what it lists.
    clear: bool,
    /// The last list that could be read was an older Codex shim's. An
    /// unclear answer leaves it: it says nothing about the server.
    older: bool,
}

fn remembered() -> &'static Mutex<HashMap<String, Remembered>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Remembered>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The endpoint's last answer while it is fresh; no request.
pub(super) fn known(base_url: &str) -> Option<Served> {
    last(base_url).map(Option::unwrap_or_default)
}

/// The same with an unclear answer told apart: `Some(None)`.
pub(super) fn last(base_url: &str) -> Option<Option<Served>> {
    let cache = remembered().lock().expect("served cache");
    let last = cache.get(base_url.trim_end_matches('/'))?;
    let fresh = last.asked.elapsed() < last.ttl;
    fresh.then(|| last.clear.then(|| last.served.clone()))
}

/// Whether a call for `model` reads the list first. An older Codex shim
/// answers any name but its own family's with its launch model, so once one
/// was seen every such name does; else only the aliases and the retired ids,
/// unless a fresh list already said that this is another server.
pub(super) fn ask_first(base_url: &str, model: &str) -> bool {
    if served_as_named(model) {
        return false;
    }
    let cache = remembered().lock().expect("served cache");
    match cache.get(base_url.trim_end_matches('/')) {
        Some(last) if last.older => true,
        Some(last) if last.clear && last.asked.elapsed() < last.ttl => false,
        _ => may_be_retired(model),
    }
}

/// Whether the last list that could be read was an older Codex shim's.
pub(super) fn seen_older(base_url: &str) -> bool {
    let cache = remembered().lock().expect("served cache");
    let last = cache.get(base_url.trim_end_matches('/'));
    last.is_some_and(|last| last.older)
}

/// A live model of the shim's own family: every Codex shim runs it as named.
pub(super) fn served_as_named(model: &str) -> bool {
    (model.starts_with("gpt-") || model.starts_with("codex-")) && Retired::find(model).is_none()
}

/// Keep what a read begun at `asked` said (`None`: unclear) and return what
/// now stands: the read's own answer, or that of a read begun later that has
/// answered since, because the server may have changed in between.
pub(super) fn remember(
    base_url: &str,
    list: Option<Served>,
    asked: Instant,
    ttl: Duration,
) -> Option<Served> {
    let mut cache = remembered().lock().expect("served cache");
    let key = base_url.trim_end_matches('/').to_string();
    let last = cache.get(&key);
    if let Some(later) = last.filter(|last| last.asked > asked) {
        return later.clear.then(|| later.served.clone());
    }
    let entry = match &list {
        Some(list) => Remembered {
            served: list.clone(),
            asked,
            ttl,
            clear: true,
            older: list.older_codex_shim.is_some(),
        },
        None => Remembered {
            served: Served::default(),
            asked,
            ttl: UNCLEAR_TTL,
            clear: false,
            older: last.is_some_and(|last| last.older),
        },
    };
    cache.insert(key, entry);
    list
}

/// What the last calls for a model of an older shim said, for a shim whose
/// own health cannot: it answered, or the short check failed for this cause.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Answered {
    Yes,
    No(super::extractor::ProbeCause),
}

/// The last word per endpoint and model name, and when it was said.
type Answers = Mutex<HashMap<(String, String), (Answered, Instant)>>;

fn answers() -> &'static Answers {
    static CACHE: OnceLock<Answers> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Note what a call said. A failed ordinary call only takes back a yes
/// (`None`): why it failed says too little to give up the shim, so the next
/// choice asks.
pub(super) fn note_answered(base_url: &str, model: &str, said: Option<Answered>) {
    let key = (
        base_url.trim_end_matches('/').to_string(),
        model.to_string(),
    );
    let older = {
        let cache = remembered().lock().expect("served cache");
        cache.get(&key.0).is_some_and(|last| last.older)
    };
    let mut cache = answers().lock().expect("answers");
    match said.filter(|_| older) {
        Some(said) => cache.insert(key, (said, Instant::now())),
        None => cache.remove(&key),
    };
}

/// The last word on `model`, while it is recent enough to stand.
pub(super) fn answered(base_url: &str, model: &str) -> Option<Answered> {
    let cache = answers().lock().expect("answers");
    let (said, at) = cache.get(&(base_url.trim_end_matches('/').into(), model.into()))?;
    let ttl = match said {
        Answered::Yes => YES_TTL,
        Answered::No(_) => NO_TTL,
    };
    (at.elapsed() < ttl).then(|| said.clone())
}

#[cfg(test)]
#[path = "served_tests.rs"]
mod tests;
#[cfg(test)]
pub(super) use tests::{listing, shim_0_31};
