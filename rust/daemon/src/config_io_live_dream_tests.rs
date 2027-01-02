//! A save beside a dream, a judge and a sweep tick, on a running service over
//! a disposable bank with an endpoint that writes down every request
//! (#2550). The run that is going finishes with the settings it started with,
//! and the next one, also in the same tick, uses the new ones. The settings
//! whose consumers need a bank are each seen at work here too (`SEEN`).
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank each.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex};

use serde_json::{Value, json};

use crate::dream::prompts;
use crate::store::gate_tests::{Fixture, Who, call_from, count, execute, open};

/// The live settings these tests see at work.
pub(super) const SEEN: [&str; 19] = [
    "memory.dream.min_batch",
    "memory.dream.idle_seconds",
    "memory.dream.max_batch",
    "memory.dream.chronicle",
    "memory.dream.extract_relations",
    "memory.dream.relation_quarantine_below",
    "memory.dream.min_relation_confidence",
    "memory.dream.retype_quarantined_max",
    "memory.dream.write_dedup_min_jaccard",
    "memory.dream.alias_candidate_min_cosine",
    "memory.dream.literal_gate",
    "memory.dream.literal_gate_scope",
    "memory.dream.span_gate",
    "memory.dream.digest_enabled",
    "memory.dream.digest_target_chars",
    "memory.dream.digest_context_chars",
    "memory.deep_dream.analyzer_file_duplicates",
    "memory.deep_dream.orphan_sweep",
    "memory.deep_dream.judge_second_opinion",
];

const MODEL: &str = "memory.dream.extractor_model_override";

// ── the endpoint ───────────────────────────────────────────────────────────

/// What a request asks for, by its system prompt.
fn kind(body: &Value) -> &'static str {
    let system = body["messages"][0]["content"].as_str().unwrap_or("");
    [
        ("events", prompts::EVENTS_SYSTEM_PROMPT),
        ("claims", prompts::SYSTEM_PROMPT),
        ("relations", prompts::RELATIONS_PROMPT_HEAD),
        ("digest", prompts::DIGEST_SYSTEM_PROMPT_HEAD),
        ("merges", prompts::JUDGE_SYSTEM_PROMPT),
        ("junk", prompts::JUNK_JUDGE_SYSTEM_PROMPT),
    ]
    .into_iter()
    .find(|(_, prompt)| system.starts_with(prompt))
    .map_or("other", |(name, _)| name)
}

#[derive(Default)]
struct Shared {
    /// The JSON text answered to each kind; `{}` for any other.
    replies: Mutex<HashMap<&'static str, String>>,
    requests: Mutex<Vec<Value>>,
    /// The kind (or `health`) whose next request is held, and whether one is
    /// held now.
    hold: Mutex<(Option<&'static str>, bool)>,
    moved: Condvar,
}

struct Endpoint {
    url: String,
    shared: Arc<Shared>,
}

impl Endpoint {
    fn start() -> Endpoint {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let shared = Arc::new(Shared::default());
        let served = shared.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let shared = served.clone();
                std::thread::spawn(move || shared.serve(&mut stream));
            }
        });
        Endpoint { url, shared }
    }

    fn reply(&self, kind: &'static str, content: Value) {
        let mut replies = self.shared.replies.lock().unwrap();
        replies.insert(kind, content.to_string());
    }

    /// The requests since the last look: what each asked for, of which model,
    /// at which effort.
    fn seen(&self) -> Vec<(&'static str, String, Value)> {
        self.bodies()
            .iter()
            .map(|b| {
                let model = b["model"].as_str().unwrap().to_string();
                (kind(b), model, b["reasoning_effort"].clone())
            })
            .collect()
    }

    fn kinds(&self) -> Vec<&'static str> {
        self.bodies().iter().map(kind).collect()
    }

    fn bodies(&self) -> Vec<Value> {
        std::mem::take(&mut self.shared.requests.lock().unwrap())
    }

    /// Hold the next request of this kind until `release`.
    fn hold(&self, kind: &'static str) {
        *self.shared.hold.lock().unwrap() = (Some(kind), false);
    }

    async fn held(&self) {
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || {
            let hold = shared.hold.lock().unwrap();
            let wait = std::time::Duration::from_secs(30);
            let (hold, _) = shared
                .moved
                .wait_timeout_while(hold, wait, |h| !h.1)
                .unwrap();
            assert!(hold.1, "no request arrived to hold");
        })
        .await
        .unwrap();
    }

    fn release(&self) {
        *self.shared.hold.lock().unwrap() = (None, false);
        self.shared.moved.notify_all();
    }
}

impl Shared {
    fn wait_if_held(&self, kind: &'static str) {
        let mut hold = self.hold.lock().unwrap();
        if hold.0 == Some(kind) {
            hold.1 = true;
            self.moved.notify_all();
            drop(self.moved.wait_while(hold, |h| h.0.is_some()).unwrap());
        }
    }

    fn serve(&self, stream: &mut std::net::TcpStream) {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let (head, body) = loop {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                return;
            }
            raw.extend_from_slice(&chunk[..n]);
            let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map_or(0, |v| v.trim().parse().unwrap());
            if raw.len() >= end + 4 + length {
                break (head, raw[end + 4..end + 4 + length].to_vec());
            }
        };
        let answer = if head.starts_with("post") {
            let body: Value = serde_json::from_slice(&body).unwrap();
            let kind = kind(&body);
            let model = body["model"].clone();
            self.requests.lock().unwrap().push(body);
            self.wait_if_held(kind);
            let replies = self.replies.lock().unwrap();
            let nothing = match kind {
                "claims" => r#"{"claims": []}"#,
                _ => "{}",
            };
            let content = replies.get(kind).map_or(nothing, String::as_str);
            json!({"model": model, "choices": [{"message": {"content": content}}]})
        } else {
            self.wait_if_held("health");
            json!({"status": "ok"})
        }
        .to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{answer}",
            answer.len()
        );
    }
}

// ── the daemon ─────────────────────────────────────────────────────────────

/// A daemon whose dreams make one call each, to `endpoint`: every other
/// stage and gate is off until a test saves otherwise.
async fn quiet(label: &str, endpoint: &Endpoint, more: &str) -> Fixture {
    open(
        label,
        &format!(
            "memory:
  graph_insight:
    enabled: false
  lessons:
    enabled: false
  dream:
    enabled: false
    stall_notice: false
    extractor_source: config
    extractor_mode: primary
    extractor_base_url: {}
    extractor_model: started-with
    chronicle: false
    extract_relations: false
    literal_gate: 'off'
    span_gate: 'off'
    write_dedup_min_jaccard: 0
    alias_candidate_min_cosine: 0
    retype_quarantined_max: 0
{more}",
            endpoint.url
        ),
    )
    .await
}

/// One save, as the Console sends it; every path is live.
fn save(f: &Fixture, patch: &Value) {
    let answer = super::write_config(&f.svc, &|_| None, patch).unwrap();
    assert_eq!(answer["restart_required"], json!([]), "{answer}");
}

async fn note(f: &Fixture, text: &str) {
    note_in(f, "fixture-session", text).await;
}

async fn note_in(f: &Fixture, session: &str, text: &str) {
    let from = Who {
        writer: None,
        session: Some(session),
    };
    let args = json!({"text": text, "source": "conversation"});
    let out = call_from(&f.app, "memory_store", args, from).await;
    assert_eq!(out["stored"], true, "fixture: {out}");
}

/// One dream, as the Console's button runs it.
async fn dream(f: &Fixture) -> Value {
    let out = crate::dream::run::run_auto(
        &f.svc,
        f.svc.runtime_config(),
        f.ready.clone(),
        crate::episodes::Caller::default(),
        "fixture".into(),
        None,
        crate::dream::flight::Trigger::Rest,
    )
    .await
    .unwrap();
    assert!(out.get("error").is_none(), "{out}");
    out
}

/// One tick of the sweep, as the background loop runs it.
async fn tick(f: &Fixture) {
    let (_stop, stopped) = tokio::sync::watch::channel(false);
    crate::background::Duties::sweep(f.svc.as_ref(), stopped)
        .await
        .unwrap();
}

async fn status(f: &Fixture) -> Value {
    crate::dream::service::status(&f.ready, &f.svc.runtime_config())
        .await
        .unwrap()
}

// ── a save in the middle of a run ──────────────────────────────────────────

/// The maintainer's click, on a dream that is running: the model, the effort
/// and the events stage it started with stay to its end, and the next dream
/// has the new ones. No restart.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_running_dream_finishes_as_it_started_and_the_next_one_uses_the_save() {
    let endpoint = Endpoint::start();
    let f = quiet("live-dream-click", &endpoint, "").await;
    save(
        &f,
        &json!({MODEL: "claude-opus-5", "memory.dream.extractor_reasoning_effort": "low",
                "memory.dream.chronicle": true}),
    );
    note(&f, "The relay listens on port 4001").await;
    endpoint.hold("claims");
    let running = {
        let (svc, ready) = (f.svc.clone(), f.ready.clone());
        tokio::spawn(async move {
            crate::dream::run::run_auto(
                &svc,
                svc.runtime_config(),
                ready,
                crate::episodes::Caller::default(),
                "fixture".into(),
                None,
                crate::dream::flight::Trigger::Rest,
            )
            .await
            .unwrap()
        })
    };
    endpoint.held().await;
    save(
        &f,
        &json!({MODEL: "claude-opus-5-6", "memory.dream.extractor_reasoning_effort": "high",
                "memory.dream.chronicle": false}),
    );
    // The page shows the new model at once, beside the dream that still runs.
    let shown = status(&f).await;
    assert_eq!(shown["primary_model"], "claude-opus-5-6", "{shown}");
    assert!(shown["running"].is_object(), "{shown}");
    endpoint.release();
    assert_eq!(running.await.unwrap()["pulled"], 1);
    let old = |kind| (kind, "claude-opus-5".to_string(), json!("low"));
    assert_eq!(endpoint.seen(), [old("claims"), old("events")]);

    note(&f, "The bridge listens on port 4002").await;
    dream(&f).await;
    let new = ("claims", "claude-opus-5-6".to_string(), json!("high"));
    assert_eq!(endpoint.seen(), [new]);
}

/// A merge proposal waits for the judge and a note waits for a dream, so one
/// tick judges and then dreams.
async fn judge_then_dream(label: &str, endpoint: &Endpoint) -> Fixture {
    let f = quiet(
        label,
        endpoint,
        "    min_batch: 1
  deep_dream:
    auto_tick: false
    analyzer_file_duplicates: false
    judge_mode: shadow
    link_judge_mode: 'off'
    junk_judge_mode: 'off'
    curation_judge_mode: 'off'
",
    )
    .await;
    save(&f, &json!({"memory.dream.enabled": true}));
    endpoint.reply(
        "merges",
        json!({"verdicts": [{"id": 1, "verdict": "leave", "confidence": 0.5, "note": ""}]}),
    );
    execute(
        &f.ready,
        "INSERT INTO entities (canonical, display, created_at) \
         VALUES ('relay', 'relay', 1), ('relays', 'relays', 1); \
         INSERT INTO entity_proposals (kind, entity_id, into_id, score, reason, created_at) \
         SELECT 'merge', a.id, b.id, 0.9, 'fixture', 1 FROM entities a, entities b \
         WHERE a.canonical = 'relays' AND b.canonical = 'relay'",
    )
    .await;
    note(&f, "The relay listens on port 4001").await;
    f
}

/// Minutes of judging lie between a tick's start and its dream. A model saved
/// in between is the one that dream uses, while the judge that was asked
/// before the save keeps its own.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_model_saved_while_a_tick_judges_is_the_one_its_dream_uses() {
    let endpoint = Endpoint::start();
    let f = judge_then_dream("live-dream-tick", &endpoint).await;
    endpoint.hold("merges");
    let ((), ()) = tokio::join!(tick(&f), async {
        endpoint.held().await;
        save(&f, &json!({MODEL: "claude-opus-5-6"}));
        endpoint.release();
    });
    let asked: Vec<_> = endpoint
        .seen()
        .into_iter()
        .map(|(kind, model, _)| (kind, model))
        .collect();
    assert_eq!(
        asked,
        [
            ("merges", "started-with".to_string()),
            ("claims", "claude-opus-5-6".to_string())
        ]
    );
}

/// Dreaming switched off while a tick judges: that judge finishes, and the
/// tick starts neither the next judge nor a dream.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn dreaming_switched_off_while_a_tick_judges_starts_no_dream() {
    let endpoint = Endpoint::start();
    let f = judge_then_dream("live-dream-off", &endpoint).await;
    save(&f, &json!({"memory.deep_dream.junk_judge_mode": "shadow"}));
    execute(
        &f.ready,
        "INSERT INTO entities (canonical, display, created_at) VALUES ('asdf', 'asdf', 1); \
         INSERT INTO entity_proposals (kind, entity_id, score, reason, created_at) \
         SELECT 'junk', id, 0.9, 'fixture', 1 FROM entities WHERE canonical = 'asdf'",
    )
    .await;
    endpoint.hold("merges");
    let ((), ()) = tokio::join!(tick(&f), async {
        endpoint.held().await;
        save(&f, &json!({"memory.dream.enabled": false}));
        endpoint.release();
    });
    assert_eq!(endpoint.kinds(), ["merges"]);
    // Off, the next tick does nothing; on again, it dreams.
    tick(&f).await;
    assert_eq!(endpoint.kinds(), [""; 0]);
    // Off since the tick began its maintenance: its first step, the
    // analyzer's filing pass, does not start either.
    const FILED: &str = "SELECT count(*) FROM meta WHERE key = 'analyzer_duplicate_cursor'";
    save(
        &f,
        &json!({"memory.deep_dream.analyzer_file_duplicates": true}),
    );
    let (_stop, stop) = tokio::sync::watch::channel(false);
    crate::dream::ticks::sweep(&f.svc, &f.ready, &stop)
        .await
        .unwrap();
    assert_eq!(count(&f.ready, FILED).await, 0);
    save(&f, &json!({"memory.dream.enabled": true}));
    tick(&f).await;
    assert_eq!(count(&f.ready, FILED).await, 1);
    let kinds = endpoint.kinds();
    assert!(
        kinds.contains(&"junk") && kinds.contains(&"claims"),
        "{kinds:?}"
    );
}

/// Asking whether a dream is due waits up to seconds for a health check. A
/// save in that time counts for the answer and for the dream: it uses the new
/// model, or does not start because it is switched off or no longer due.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_save_while_a_tick_asks_whether_a_dream_is_due_counts_for_that_dream() {
    let endpoint = Endpoint::start();
    let f = judge_then_dream("live-dream-due", &endpoint).await;
    // The status asks for the primary's health beside a fallback.
    save(
        &f,
        &json!({"memory.deep_dream.judge_mode": "off", "memory.dream.extractor_mode": "auto",
                "memory.dream.fallback_base_url": endpoint.url,
                "memory.dream.fallback_model": "fallback"}),
    );
    for (patch, asked) in [
        (json!({"memory.dream.enabled": false}), None),
        (json!({"memory.dream.min_batch": 100}), None),
        (json!({MODEL: "claude-opus-5-6"}), Some("claude-opus-5-6")),
    ] {
        save(
            &f,
            &json!({"memory.dream.enabled": true, "memory.dream.min_batch": 1}),
        );
        endpoint.hold("health");
        let ((), ()) = tokio::join!(tick(&f), async {
            endpoint.held().await;
            save(&f, &patch);
            endpoint.release();
        });
        let models: Vec<String> = endpoint.seen().into_iter().map(|(_, m, _)| m).collect();
        assert_eq!(models, Vec::from_iter(asked.map(str::to_string)), "{patch}");
    }
}

// ── each setting at work ───────────────────────────────────────────────────

/// What one dream did, before a save and after it: a fresh note each time.
async fn before_and_after(f: &Fixture, patch: Value, text: &str) -> (Value, Value) {
    note(f, &format!("{text}, first")).await;
    let before = dream(f).await;
    save(f, &patch);
    note(f, &format!("{text}, second")).await;
    (before, dream(f).await)
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_dream_settings_reach_the_next_dream() {
    let endpoint = Endpoint::start();
    let f = quiet("live-dream-settings", &endpoint, "").await;
    let set = |path: &str, value: Value| {
        let mut patch = serde_json::Map::new();
        patch.insert(format!("memory.dream.{path}"), value);
        Value::Object(patch)
    };

    // When a dream is due: `dream_status`, as the sweep asks it.
    save(&f, &set("enabled", json!(true)));
    note(&f, "One note is waiting").await;
    let due = |s: Value| s["would_fire"].clone();
    assert_eq!(due(status(&f).await), false);
    save(&f, &set("min_batch", json!(1)));
    assert_eq!(due(status(&f).await), true, "min_batch");
    save(&f, &set("min_batch", json!(8)));
    assert_eq!(due(status(&f).await), false);
    save(&f, &set("idle_seconds", json!(0)));
    assert_eq!(due(status(&f).await), true, "idle_seconds");
    save(&f, &set("enabled", json!(false)));

    // How much one dream takes.
    note(&f, "A second note is waiting").await;
    save(&f, &set("max_batch", json!(1)));
    assert_eq!(dream(&f).await["pulled"], 1, "max_batch");
    save(&f, &set("max_batch", json!(40)));
    dream(&f).await;
    endpoint.bodies();

    // Which calls it makes.
    before_and_after(&f, set("chronicle", json!(true)), "Chronicle").await;
    assert_eq!(endpoint.kinds(), ["claims", "claims", "events"]);
    save(&f, &set("chronicle", json!(false)));
    before_and_after(&f, set("extract_relations", json!(true)), "Relations").await;
    assert_eq!(endpoint.kinds(), ["claims", "claims", "relations"]);

    // Where a relation goes. An untyped one stands at confidence 0.45.
    let related = |src: &str, dst: &str| json!({"relations": [{"src": src, "relation": "related-to", "dst": dst}]});
    const PARKED: &str = "SELECT count(*) FROM edge_proposals WHERE status = 'pending'";
    endpoint.reply("relations", related("gateway", "ledger"));
    note(&f, "The gateway and the ledger").await;
    assert_eq!(dream(&f).await["relations"], 0);
    assert_eq!(
        count(&f.ready, PARKED).await,
        1,
        "below the quarantine line"
    );
    save(&f, &set("relation_quarantine_below", json!(0)));
    endpoint.reply("relations", related("scheduler", "archive"));
    note(&f, "The scheduler and the archive").await;
    assert_eq!(dream(&f).await["relations"], 1, "relation_quarantine_below");
    save(&f, &set("min_relation_confidence", json!(0.6)));
    endpoint.reply("relations", related("printer", "scanner"));
    note(&f, "The printer and the scanner").await;
    assert_eq!(dream(&f).await["relations"], 0, "min_relation_confidence");
    assert_eq!(count(&f.ready, PARKED).await, 1);
    save(&f, &set("min_relation_confidence", json!(0.2)));

    // The parked one is offered for a better name only when asked to.
    endpoint.reply("relations", json!({"relations": []}));
    let (before, after) =
        before_and_after(&f, set("retype_quarantined_max", json!(3)), "Retype").await;
    assert_eq!(before["retyped"]["considered"], 0);
    assert_eq!(after["retyped"]["considered"], 1, "retype_quarantined_max");

    // A new name close to a known one is proposed as its double.
    const DOUBLES: &str = "SELECT count(*) FROM entity_proposals WHERE reason LIKE 'write-dedup%'";
    endpoint.reply("relations", related("backup vault", "backup vaults"));
    note(&f, "The backup vault").await;
    dream(&f).await;
    assert_eq!(count(&f.ready, DOUBLES).await, 0);
    save(&f, &set("write_dedup_min_jaccard", json!(0.3)));
    endpoint.reply("relations", related("search index", "search index node"));
    note(&f, "The search index").await;
    dream(&f).await;
    assert!(
        count(&f.ready, DOUBLES).await > 0,
        "write_dedup_min_jaccard"
    );
    save(&f, &set("extract_relations", json!(false)));

    // The claim gates, by what each counts. The value's number is in no note.
    let claim = |entity: &str, value: &str, source: usize| {
        json!({"claims": [{"entity": entity, "attribute": "port", "value": value,
                           "confidence": 0.9, "source": source}]})
    };
    let tally = |out: &Value, k: &str| out[k].as_i64().unwrap_or(0);
    endpoint.reply("claims", claim("relay", "7001", 1));
    let (before, after) = before_and_after(&f, set("literal_gate", json!("log")), "Gate").await;
    assert_eq!(tally(&before, "literal_flagged"), 0);
    assert_eq!(tally(&after, "literal_flagged"), 1, "literal_gate");
    assert_eq!(tally(&after, "literal_dropped"), 0);
    // Stated by the batch's other note: fine for the batch, not for the source.
    for (scope, flagged) in [("batch", 0), ("source", 1)] {
        save(&f, &set("literal_gate_scope", json!(scope)));
        endpoint.reply("claims", claim("bridge", "7002", 1));
        note(&f, &format!("The bridge has a port ({scope})")).await;
        note(&f, &format!("Port 7002 is taken ({scope})")).await;
        let out = dream(&f).await;
        assert_eq!(
            tally(&out, "literal_flagged"),
            flagged,
            "literal_gate_scope {scope}"
        );
    }
    save(&f, &set("literal_gate", json!("off")));
    endpoint.reply("claims", claim("tunnel", "open", 1));
    let (before, after) = before_and_after(&f, set("span_gate", json!("log")), "Span").await;
    assert_eq!(tally(&before, "span_flagged"), 0);
    assert_eq!(tally(&after, "span_flagged"), 1, "span_gate");

    // The offline embedder places every unknown word alike, so any new name
    // is close to a known one once the screen is on.
    endpoint.reply("claims", claim("lantern", "lit", 1));
    note(&f, "The lantern").await;
    assert_eq!(dream(&f).await["alias_candidates"], 0);
    save(&f, &set("alias_candidate_min_cosine", json!(0.5)));
    endpoint.reply("claims", claim("compass", "north", 1));
    note(&f, "The compass").await;
    let screened = dream(&f).await;
    assert!(
        screened["alias_candidates"].as_i64().unwrap() > 0,
        "alias_candidate_min_cosine: {screened}"
    );
}

/// Store a note in a session of its own, close it, and dream once over the
/// note and once over the closed session: the digest requests.
async fn digests(f: &Fixture, endpoint: &Endpoint, session: &str) -> Vec<Value> {
    // Longer than the smallest context a digest call may be given.
    let long = format!("{session} {}", "word ".repeat(300));
    note_in(f, session, &long).await;
    let bands: Vec<String> = f.svc.config.memory.bands.clone();
    crate::session_close::close_session(&f.ready, session, false, &bands, true).await;
    dream(f).await;
    dream(f).await;
    endpoint
        .bodies()
        .into_iter()
        .filter(|b| kind(b) == "digest")
        .collect()
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_digest_settings_reach_the_next_dream() {
    let endpoint = Endpoint::start();
    let f = quiet("live-dream-digests", &endpoint, "").await;
    endpoint.reply(
        "digest",
        json!({"digest": "In this session one note was stored."}),
    );
    assert_eq!(digests(&f, &endpoint, "alpha").await.len(), 0);

    // The first session is caught up with the second.
    save(&f, &json!({"memory.dream.digest_enabled": true}));
    let sent = digests(&f, &endpoint, "beta").await;
    assert_eq!(sent.len(), 2, "digest_enabled");
    let system = |b: &Value| b["messages"][0]["content"].as_str().unwrap().to_string();
    let asked = |n: i64| crate::dream::extractor::Compat::digest_system(n);
    assert_eq!(system(&sent[0]), asked(1200));

    save(&f, &json!({"memory.dream.digest_target_chars": 400}));
    let sent = digests(&f, &endpoint, "gamma").await;
    assert_eq!(sent.len(), 1);
    assert_eq!(system(&sent[0]), asked(400), "digest_target_chars");

    // A record longer than the limit goes in parts, and once more to join them.
    save(&f, &json!({"memory.dream.digest_context_chars": 1000}));
    let sent = digests(&f, &endpoint, "delta").await;
    assert!(sent.len() >= 3, "digest_context_chars: {}", sent.len());
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_deep_dream_settings_reach_the_next_run() {
    let endpoint = Endpoint::start();
    let f = judge_then_dream("live-deep-dream", &endpoint).await;

    // The analyzer's filing pass.
    let analyzer = || async {
        crate::dream::deep::analyzer_duplicate_tick(&f.svc.runtime_config().deep_dream, &f.ready)
            .await
            .unwrap()["fired"]
            .clone()
    };
    assert_eq!(analyzer().await, false);
    save(
        &f,
        &json!({"memory.deep_dream.analyzer_file_duplicates": true}),
    );
    assert_eq!(analyzer().await, true, "analyzer_file_duplicates");

    // The second opinion: asked of the second model, once the first is given.
    save(
        &f,
        &json!({"memory.deep_dream.judge_second_model": "second",
                "memory.deep_dream.judge_second_opinion": false}),
    );
    let judge = || async {
        let (_stop, stop) = tokio::sync::watch::channel(false);
        let (config, all) = (f.svc.runtime_config(), Default::default());
        let out = crate::dream::judge::deep_dream_judge(&f.svc, &config, all, &stop).await;
        assert!(out.get("error").is_none(), "{out:?}");
        let models = endpoint.seen().into_iter().map(|(_, model, _)| model);
        models.collect::<Vec<_>>()
    };
    assert_eq!(judge().await, ["started-with"], "the first opinion");
    assert_eq!(judge().await, [""; 0], "no second one");
    save(&f, &json!({"memory.deep_dream.judge_second_opinion": true}));
    let mut asked = judge().await;
    // The changed settings are part of what a verdict rests on, so the first
    // opinion may be asked again before the second one follows.
    asked.extend(judge().await);
    assert!(
        asked.contains(&"second".to_string()),
        "judge_second_opinion: {asked:?}"
    );

    // The orphan sweep: an old entity nothing refers to.
    execute(
        &f.ready,
        "INSERT INTO entities (canonical, display, created_at) VALUES ('stray', 'stray', 1)",
    )
    .await;
    const STRAY: &str = "SELECT count(*) FROM entities WHERE canonical = 'stray'";
    let deep = || async {
        let config = f.svc.runtime_config();
        crate::dream::deep::deep_dream(&f.svc, &config, &f.ready, true, false)
            .await
            .unwrap()
    };
    deep().await;
    assert_eq!(count(&f.ready, STRAY).await, 1);
    save(&f, &json!({"memory.deep_dream.orphan_sweep": true}));
    deep().await;
    assert_eq!(count(&f.ready, STRAY).await, 0, "orphan_sweep");
}

#[path = "dream/sweep_tests.rs"]
mod sweeps;
