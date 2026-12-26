//! The knob table keeps its promise (#2550): each setting of `GET
//! /api/config` is saved through `POST /api/config` as the Console saves it,
//! read back through the route and compared with what the daemon runs with. A
//! setting the table calls live must be taken over at once, exactly as a
//! restart would read it from the file; every other one must say that it
//! waits. Then each live setting is seen in the code that acts on it.
//!
//! Interleave: a save happens between two readers' snapshots, or beside
//! another save. A save in the middle of a run is `live_dream_tests`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::Request;
use serde_json::{Map, Value, json};

use super::{Knob, knob, knobs, py_eq, running};
use crate::config::{Config, DaemonEnv};
use crate::http::{App, handle};
use crate::service::Service;

struct Daemon {
    app: Arc<App>,
    svc: Arc<Service>,
    dir: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A tokenless daemon without a bank, started from `yaml` in a data directory
/// of its own.
fn daemon(label: &str, yaml: &str) -> Daemon {
    let dir = std::env::temp_dir().join(format!("pl-live-table-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.yaml"), yaml).unwrap();
    // Refused before a connection is tried (`sslmode` has no such value). On
    // hosted Windows a refused connection takes about two seconds, and the
    // judges' 57 attempts took one test 118 to 120 s, the limit a test has
    // there (20 runs, 24 December 2026).
    let dsn = "postgresql://unused@127.0.0.1:1/pl_cf_unused?sslmode=none".to_string();
    let svc = Arc::new(Service::new(
        loaded(&dir),
        DaemonEnv::from_env(&|_| None).unwrap(),
        dir.clone(),
        dsn.clone(),
        false,
    ));
    let store = Arc::new(crate::auth::PrincipalStore::new());
    store.refresh(vec![], None, &[], std::time::Instant::now());
    let board = Arc::new(crate::board::Board::new(
        svc.config.coordination.clone(),
        dsn,
        svc.clone(),
        store.clone(),
    ));
    let app = Arc::new(App::new(
        svc.clone(),
        crate::auth::EnvTokens::from_lookup(&|_| None),
        store,
        None,
        board,
    ));
    Daemon { app, svc, dir }
}

/// What a start would read from the file as it is now.
fn loaded(dir: &Path) -> Config {
    crate::config::load(&dir.join("config.yaml")).unwrap_or_else(|e| panic!("{e:?}"))
}

/// One request of a browser on the daemon's own machine.
async fn send(d: &Daemon, method: &str, body: &Value) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri("/api/config")
        .header("host", "127.0.0.1:8765")
        .header("origin", "http://127.0.0.1:8765")
        .header("content-type", "application/json")
        .body(Body::from(if method == "GET" {
            String::new()
        } else {
            body.to_string()
        }))
        .unwrap();
    let response = handle(State(d.app.clone()), request).await;
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// Save one setting as the Console does; the daemon's answer.
async fn save(d: &Daemon, path: &str, value: &Value) -> Value {
    let mut patch = Map::new();
    patch.insert(path.into(), value.clone());
    let (status, answer) = send(d, "POST", &json!({ "patch": patch })).await;
    assert_eq!(status, 200, "{path} <- {value}: {answer}");
    answer
}

/// The setting as the Console reads it.
async fn read(d: &Daemon, path: &str) -> Value {
    let (status, body) = send(d, "GET", &Value::Null).await;
    assert_eq!(status, 200, "{body}");
    body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["knobs"].as_array().unwrap())
        .find(|k| k["path"] == path)
        .unwrap_or_else(|| panic!("{path} is not served"))
        .clone()
}

/// A value the setting takes and does not have.
fn another(knob: &Knob, now: &Value) -> Value {
    match knob.kind() {
        "bool" => json!(!now.as_bool().unwrap()),
        "enum" => knob.item["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| *o != now)
            .unwrap()
            .clone(),
        "int" => {
            let (n, step) = (now.as_i64().unwrap(), knob.item["step"].as_i64().unwrap());
            let up = knob.item.get("max").and_then(Value::as_i64);
            json!(if up.is_some_and(|m| n + step > m) {
                n - step
            } else {
                n + step
            })
        }
        "float" => {
            let (n, step) = (now.as_f64().unwrap(), knob.item["step"].as_f64().unwrap());
            let up = knob.item.get("max").and_then(Value::as_f64);
            json!(if up.is_some_and(|m| n + step > m) {
                n - step
            } else {
                n + step
            })
        }
        _ if knob.item.get("format").is_some() => json!("http://127.0.0.1:9/other/v1"),
        _ => json!("another-model"),
    }
}

/// Every group a save can touch equals what a start would read.
fn as_after_a_restart(d: &Daemon, what: &str) {
    let (live, start) = (d.svc.runtime_config(), loaded(&d.dir));
    assert_eq!(live.dream, start.dream, "{what}");
    assert_eq!(live.deep_dream, start.deep_dream, "{what}");
    assert_eq!(live.memory, start.memory, "{what}");
    assert_eq!(live.user_leaves, start.user_leaves, "{what}");
}

#[tokio::test]
async fn a_save_does_what_the_table_says_for_every_setting() {
    for knob in knobs() {
        let path = knob.path();
        let d = daemon("walk", "");
        let start = d.svc.runtime_config();
        let old = running(&start, knob);
        let new = another(knob, &old);
        let answer = save(&d, path, &new).await;
        let item = read(&d, path).await;
        assert_eq!(item["restart"], json!(knob.restart()), "{path}");
        if knob.restart() {
            assert_eq!(answer["applied"], json!([]), "{path}");
            assert_eq!(answer["restart_required"], json!([path]), "{path}");
            assert!(py_eq(&item["value"], &old), "{path}: {item}");
            assert!(py_eq(&item["saved"], &new), "{path}: {item}");
            assert_eq!(*d.svc.runtime_config(), *start, "{path}");
            // Saved back to what the daemon runs with, nothing waits.
            let answer = save(&d, path, &old).await;
            assert_eq!(answer["restart_required"], json!([]), "{path}");
            assert_eq!(answer["applied"], json!([path]), "{path}");
            assert_eq!(read(&d, path).await.get("saved"), None, "{path}");
        } else {
            assert_eq!(answer["applied"], json!([path]), "{path}");
            assert_eq!(answer["restart_required"], json!([]), "{path}");
            assert!(py_eq(&item["value"], &new), "{path}: {item}");
            assert_eq!(item.get("saved"), None, "{path}: {item}");
            as_after_a_restart(&d, path);
            if knob.kind() == "string" {
                save(&d, path, &Value::Null).await;
                assert_eq!(read(&d, path).await["value"], Value::Null, "{path}");
                as_after_a_restart(&d, &format!("{path} cleared"));
            }
        }
    }
}

/// The three groups the Console calls live as a whole.
#[test]
fn the_extractor_dream_and_deep_dream_groups_are_live() {
    for knob in knobs() {
        if ["Extractor", "Dream", "Deep dream"].contains(&knob.group.as_str()) {
            assert!(!knob.restart(), "{}", knob.path());
        }
    }
}

// ── the consumers ──────────────────────────────────────────────────────────

/// How a live setting is seen at work. `Skips`: what each judge answers
/// before it does anything.
#[derive(Clone, Copy, Debug)]
enum Seen {
    /// The endpoint a dream would call, and how.
    Extractor,
    /// The three opinions' endpoints.
    Judges,
    /// Which judges run at all.
    Skips,
    /// When the sweep ticks.
    Sweep,
    /// How much of a note the merge judge is shown.
    Snippet,
    /// Whether two agreeing link votes are applied.
    TwoVotes,
    /// Whether a two-to-one vote on a merge is applied.
    Tiebreak,
}

const STUB: &str = "memory:
  retrieval_log:
    enabled: false
  dream:
    extractor_source: config
    extractor_mode: primary
    extractor_base_url: http://127.0.0.1:9/v1
    extractor_model: started-with
    fallback_base_url: http://127.0.0.1:9/fallback/v1
    fallback_model: fallback
";

/// Each live setting that shows without a bank: how, the file it starts
/// from, and the value saved.
fn seen_without_a_bank() -> Vec<(&'static str, Seen, String, Value)> {
    let fallback = STUB.replace("extractor_mode: primary", "extractor_mode: fallback");
    let env = STUB.replace("extractor_source: config", "extractor_source: env");
    let judges = |lines: &str| format!("{STUB}  deep_dream:\n{lines}");
    let url = json!("http://127.0.0.1:9/other/v1");
    let model = json!("another-model");
    let second = judges("    judge_second_model: second\n");
    let third = judges("    judge_third_model: third\n");
    let two_votes = judges(
        "    link_judge_mode: auto\n    link_judge_two_vote: auto\n    link_two_vote_min_confidence: 0.9\n",
    );
    use Seen::*;
    vec![
        (
            "memory.dream.extractor_model_override",
            Extractor,
            STUB.into(),
            model.clone(),
        ),
        (
            "memory.dream.extractor_reasoning_effort",
            Extractor,
            STUB.into(),
            json!("high"),
        ),
        (
            "memory.dream.extractor_source",
            Extractor,
            env,
            json!("config"),
        ),
        (
            "memory.dream.extractor_base_url",
            Extractor,
            STUB.into(),
            url.clone(),
        ),
        (
            "memory.dream.extractor_model",
            Extractor,
            STUB.into(),
            model.clone(),
        ),
        (
            "memory.dream.extractor_timeout_seconds",
            Extractor,
            STUB.into(),
            json!(30.0),
        ),
        (
            "memory.dream.extractor_max_tokens",
            Extractor,
            STUB.into(),
            json!(4096),
        ),
        (
            "memory.dream.extractor_mode",
            Extractor,
            STUB.into(),
            json!("fallback"),
        ),
        (
            "memory.dream.fallback_base_url",
            Extractor,
            fallback.clone(),
            url.clone(),
        ),
        (
            "memory.dream.fallback_model",
            Extractor,
            fallback,
            model.clone(),
        ),
        ("memory.dream.enabled", Sweep, STUB.into(), json!(false)),
        (
            "memory.dream.sweep_interval_seconds",
            Sweep,
            STUB.into(),
            json!(30.0),
        ),
        (
            "memory.deep_dream.judge_url",
            Judges,
            STUB.into(),
            url.clone(),
        ),
        (
            "memory.deep_dream.judge_model",
            Judges,
            judges("    judge_url: http://127.0.0.1:9/judge/v1\n"),
            model.clone(),
        ),
        (
            "memory.deep_dream.judge_second_model",
            Judges,
            STUB.into(),
            model.clone(),
        ),
        (
            "memory.deep_dream.judge_second_url",
            Judges,
            second,
            url.clone(),
        ),
        (
            "memory.deep_dream.judge_third_model",
            Judges,
            STUB.into(),
            model,
        ),
        ("memory.deep_dream.judge_third_url", Judges, third, url),
        (
            "memory.deep_dream.judges_enabled",
            Skips,
            STUB.into(),
            json!(false),
        ),
        (
            "memory.deep_dream.judge_mode",
            Skips,
            STUB.into(),
            json!("off"),
        ),
        (
            "memory.deep_dream.link_judge_mode",
            Skips,
            STUB.into(),
            json!("off"),
        ),
        (
            "memory.deep_dream.junk_judge_mode",
            Skips,
            STUB.into(),
            json!("off"),
        ),
        (
            "memory.deep_dream.curation_judge_mode",
            Skips,
            STUB.into(),
            json!("off"),
        ),
        (
            "memory.deep_dream.candidate_judge_mode",
            Skips,
            STUB.into(),
            json!("shadow"),
        ),
        (
            "memory.deep_dream.judge_snippet_max_chars",
            Snippet,
            STUB.into(),
            json!(500),
        ),
        (
            "memory.deep_dream.link_judge_two_vote",
            TwoVotes,
            two_votes
                .replace("two_vote: auto", "two_vote: shadow")
                .replace("0.9", "0.7"),
            json!("auto"),
        ),
        (
            "memory.deep_dream.link_two_vote_min_confidence",
            TwoVotes,
            two_votes,
            json!(0.7),
        ),
        (
            "memory.deep_dream.judge_tiebreak_mode",
            Tiebreak,
            judges("    judge_mode: auto\n"),
            json!("auto"),
        ),
    ]
}

/// What the consumer makes of the settings the daemon runs with.
async fn observe(svc: &Arc<Service>, seen: Seen) -> Value {
    use crate::dream::{candidates, curation_judge, extractor, judge, queue_judges};
    let config = svc.runtime_config();
    let endpoint = |x: &extractor::Compat| {
        json!({"url": x.base_url, "model": x.model, "max_tokens": x.max_tokens,
               "timeout": x.timeout, "extra": x.extra_body})
    };
    match seen {
        Seen::Extractor => {
            // An environment that names another endpoint, as compose sets one:
            // it counts while the settings source is `env`.
            let env = |name: &str| match name {
                "PSEUDOLIFE_DREAM_BASE_URL" => Some("http://127.0.0.1:9/env/v1".to_string()),
                "PSEUDOLIFE_DREAM_MODEL" => Some("from-the-environment".to_string()),
                _ => None,
            };
            let built = extractor::build_extractor_with_fallback_using(&config.dream, &env, 0.0)
                .await
                .unwrap();
            json!({"which": built.1, "calls": built.0.as_compat().map(endpoint)})
        }
        Seen::Judges => {
            let first = judge::judge_extractor(&config, None).await;
            let second = judge::judge_second_extractor(&config).await;
            let third = judge::judge_third_extractor(&config).await;
            let shown = [first, second, third].map(|x| x.map(|x| endpoint(&x.compat)));
            json!(shown)
        }
        Seen::Skips => {
            let (_stop, stop) = tokio::sync::watch::channel(false);
            // A judge that runs meets the missing bank instead.
            let skipped = |m: Map<String, Value>| m.get("skipped").cloned();
            json!([
                skipped(judge::deep_dream_judge(svc, &config, &stop).await),
                skipped(queue_judges::deep_dream_judge_links(svc, &config, &stop).await),
                skipped(queue_judges::deep_dream_judge_junk(svc, &config, &stop).await),
                skipped(curation_judge::deep_dream_judge_curation(svc, &config, &stop).await),
                skipped(candidates::deep_dream_judge_candidates(svc, &config, &stop).await),
            ])
        }
        Seen::Sweep => json!(crate::background::sweep_interval(&config).map(|d| d.as_secs_f64())),
        Seen::Snippet => {
            let shown = judge::proposals_of(&[Map::new()], &config.deep_dream);
            shown[0]["snippet_chars"].clone()
        }
        Seen::TwoVotes => {
            let row = json!({"judge_verdict": "accept", "judge_confidence": 0.75,
                             "judge2_verdict": "accept", "judge2_confidence": 0.75});
            let cfg = &config.deep_dream;
            json!(queue_judges::link_two_vote_action(
                row.as_object().unwrap(),
                cfg,
                &cfg.link_judge_mode
            ))
        }
        Seen::Tiebreak => {
            let row = json!({"judge_verdict": "accept", "judge_confidence": 0.9,
                             "judge2_verdict": "reject", "judge2_confidence": 0.9,
                             "judge3_verdict": "accept", "judge3_confidence": 0.9});
            // An accept also needs evidence that tells the two sides apart.
            let evidence = json!({"low_differential": false});
            let applied = judge::tiebreak_majority(
                row.as_object().unwrap(),
                evidence.as_object().unwrap(),
                &config.deep_dream,
            );
            json!(applied.map(|(action, _)| action))
        }
    }
}

/// Without a restart the consumer does what it does after one, and not what
/// it did before the save.
#[tokio::test]
async fn a_live_setting_reaches_the_code_that_acts_on_it() {
    for (path, seen, yaml, value) in seen_without_a_bank() {
        let d = daemon("seen", &yaml);
        let before = observe(&d.svc, seen).await;
        let answer = save(&d, path, &value).await;
        assert_eq!(answer["applied"], json!([path]), "{path}");
        let after = observe(&d.svc, seen).await;
        assert_ne!(after, before, "{path}: the save changed nothing");
        // The next start, from the file the save wrote.
        let restarted = daemon(
            "seen-restarted",
            &std::fs::read_to_string(d.dir.join("config.yaml")).unwrap(),
        );
        assert_eq!(after, observe(&restarted.svc, seen).await, "{path}");
    }
}

/// Every live setting is seen at work somewhere: here, or on a bank.
#[test]
fn every_live_setting_has_a_consumer_test() {
    let here = seen_without_a_bank().into_iter().map(|(path, ..)| path);
    let on_a_bank = super::live_dream_tests::SEEN
        .iter()
        .chain(&super::live_tests::SEEN)
        .copied();
    let tested: BTreeSet<&str> = here.chain(on_a_bank).collect();
    let live: BTreeSet<&str> = knobs()
        .iter()
        .filter(|k| !k.restart())
        .map(Knob::path)
        .collect();
    assert_eq!(tested, live);
}

// ── writes beside each other ───────────────────────────────────────────────

/// Two tabs save the same setting at the same moment, many times over: one of
/// the two values wins, and it is the same one in the file and in the daemon.
#[test]
fn two_saves_at_once_leave_the_file_and_the_daemon_with_one_value() {
    const PATH: &str = "memory.dream.extractor_model_override";
    let d = daemon("race", "");
    let mut won = BTreeSet::new();
    for round in 0..40 {
        let gate = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            for tab in ["a", "b"] {
                let (svc, gate) = (&d.svc, &gate);
                s.spawn(move || {
                    gate.wait();
                    super::write_config(svc, &|_| None, &json!({PATH: format!("{tab}-{round}")}))
                        .unwrap();
                });
            }
        });
        let live = d
            .svc
            .runtime_config()
            .dream
            .extractor_model_override
            .clone();
        assert_eq!(live, loaded(&d.dir).dream.extractor_model_override);
        let live = live.unwrap();
        assert!(
            live.ends_with(&format!("-{round}")),
            "{live} in round {round}"
        );
        won.insert(live[..1].to_string());
    }
    eprintln!("tabs that won a round: {won:?}");
}

/// A page opened before the change still holds the old value and saves it
/// again, together with another setting: the last save stands, everywhere.
#[tokio::test]
async fn an_older_page_saving_the_old_value_ends_in_one_value_everywhere() {
    const MODEL: &str = "memory.dream.extractor_model_override";
    let d = daemon("older-page", "");
    save(&d, MODEL, &json!("claude-opus-5-6")).await;
    let (status, answer) = send(
        &d,
        "POST",
        &json!({MODEL: "claude-opus-5", "memory.top_k": 9}),
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["applied"], json!([MODEL]));
    assert_eq!(answer["restart_required"], json!(["memory.top_k"]));
    assert_eq!(read(&d, MODEL).await["value"], "claude-opus-5");
    assert_eq!(d.svc.runtime_config().dream, loaded(&d.dir).dream);
    assert_eq!(d.svc.runtime_config().memory.top_k, 8);
}

// ── a save that cannot be used ─────────────────────────────────────────────

/// Dreaming was off at the start, so nothing refused an interval that is no
/// number. Switching it on would leave a sweep that never ticks (and a daemon
/// that does not start again): the save is refused with the reason, and
/// neither the file nor the daemon changes.
#[tokio::test]
async fn switching_dreaming_on_over_an_unusable_interval_is_refused() {
    let yaml = "memory:\n  retrieval_log:\n    enabled: false\n  dream:\n    enabled: false\n    sweep_interval_seconds: soon\n";
    let d = daemon("interval", yaml);
    let before = d.svc.runtime_config();
    let (status, answer) = send(&d, "POST", &json!({"memory.dream.enabled": true})).await;
    assert_eq!(status, 400, "{answer}");
    assert_eq!(
        answer["error"],
        "memory.dream.sweep_interval_seconds is not a number; save a number for it first"
    );
    assert!(Arc::ptr_eq(&before, &d.svc.runtime_config()));
    let file = std::fs::read_to_string(d.dir.join("config.yaml")).unwrap();
    assert_eq!(file, yaml);
    // Broken by hand since the start, which read a good one: the next start
    // would refuse the file this save leaves. Either switch asks for it.
    let good = yaml.replace("soon", "60");
    for switch in ["memory.dream.enabled", "memory.retrieval_log.enabled"] {
        let by_hand = daemon("interval-by-hand", &good);
        std::fs::write(by_hand.dir.join("config.yaml"), yaml).unwrap();
        let (status, answer) = send(&by_hand, "POST", &json!({switch: true})).await;
        assert_eq!(status, 400, "{switch}: {answer}");
        assert_eq!(
            answer["error"],
            "memory.dream.sweep_interval_seconds is not a number in config.yaml; correct it \
             there, or save a number other than the running one for it first"
        );
        let file = std::fs::read_to_string(by_hand.dir.join("config.yaml")).unwrap();
        assert_eq!(file, yaml, "{switch}");
        // A save about something else is not held up by it.
        let (status, answer) = send(&by_hand, "POST", &json!({"memory.top_k": 9})).await;
        assert_eq!(status, 200, "{switch}: {answer}");
    }
    // Switching off is never held up, also while the other switch keeps the
    // sweep on: it leaves the next start no worse than it was.
    let on = good.replace("enabled: false", "enabled: true");
    for (switch, other) in [
        ("memory.dream.enabled", "memory.retrieval_log.enabled"),
        ("memory.retrieval_log.enabled", "memory.dream.enabled"),
    ] {
        let by_hand = daemon("interval-off", &on);
        std::fs::write(by_hand.dir.join("config.yaml"), on.replace("60", "10m")).unwrap();
        let (status, answer) = send(&by_hand, "POST", &json!({switch: false})).await;
        assert_eq!(status, 200, "{switch}: {answer}");
        // The retrieval log's switch waits for a restart.
        let waits = knob(switch).unwrap().restart();
        let field = if waits { "saved" } else { "value" };
        assert_eq!(read(&by_hand, switch).await[field], false, "{switch}");
        // One off and the other on in the same save switches the sweep on.
        let swap = json!({switch: false, other: true});
        let (status, answer) = send(&by_hand, "POST", &swap).await;
        assert_eq!(status, 400, "{switch}: {answer}");
        // The step the refusal names.
        let number = json!({"memory.dream.sweep_interval_seconds": 61});
        assert_eq!(send(&by_hand, "POST", &number).await.0, 200, "{switch}");
        assert_eq!(send(&by_hand, "POST", &swap).await.0, 200, "{switch}");
    }
    // Both in one save, or the number first, are fine.
    let both = json!({"memory.dream.enabled": true, "memory.dream.sweep_interval_seconds": 60});
    let (status, answer) = send(&d, "POST", &both).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(
        crate::background::sweep_interval(&d.svc.runtime_config()),
        Some(std::time::Duration::from_secs(60))
    );
}

/// A save that changes the schedule starts the overdue rule's wait again, and
/// one that does not leaves it alone.
#[test]
fn a_new_schedule_starts_the_overdue_wait_again() {
    for (patch, anew) in [
        (json!({"memory.dream.sweep_interval_seconds": 30}), true),
        (json!({"memory.dream.enabled": false}), true),
        (json!({"memory.dream.extractor_model_override": "m"}), false),
    ] {
        let d = daemon("overdue", "");
        // Seconds waited so far, by the rule itself: a wait that began long
        // ago is too long for any interval.
        let overdue = |ago: f64| {
            let interval = d.svc.runtime_config().dream.sweep_interval_seconds;
            let mut stall = d.svc.dream_run().stall.lock().unwrap();
            stall.check_overdue_since(10, 1, true, interval, ago);
            stall.snapshot().0.is_object()
        };
        assert!(!overdue(100_000.0), "the wait begins");
        super::write_config(&d.svc, &|_| None, &patch).unwrap();
        assert_eq!(overdue(0.0), !anew, "{patch}");
    }
}

/// The page that puts a broken value right must open: a hand-edited infinite
/// number under a restart setting is not shown as saved, and the route
/// answers.
#[tokio::test]
async fn a_broken_saved_value_never_keeps_the_page_from_opening() {
    let d = daemon("infinite", "");
    std::fs::write(d.dir.join("config.yaml"), "memory:\n  top_k: .inf\n").unwrap();
    let item = read(&d, "memory.top_k").await;
    assert_eq!(item["value"], 8);
    assert_eq!(item.get("saved"), None);
    assert!(knob("memory.top_k").unwrap().restart());
}

/// Every request a recorder got: its path and its `Authorization` header.
type Asked = Arc<std::sync::Mutex<Vec<(String, String)>>>;

/// A model server that answers everything and writes down who asked with what.
fn recorder() -> (String, Asked) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let asked: Asked = Arc::default();
    let log = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { return };
            let (mut buf, mut chunk) = (Vec::new(), [0u8; 65536]);
            loop {
                let n = s.read(&mut chunk).unwrap_or(0);
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let field = |name: &str| {
                        head.lines().find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
                        })
                    };
                    let length = field("content-length").map_or(0, |v| v.parse().unwrap());
                    if body.len() >= length {
                        let path = head.split(' ').nth(1).unwrap_or("").to_string();
                        let key = field("authorization").unwrap_or_default();
                        log.lock().unwrap().push((path, key));
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let body = r#"{"choices":[{"message":{"content":"[]"}}]}"#;
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (base, asked)
}

/// One way a key and an address belong together.
struct KeyCase {
    name: &'static str,
    /// The daemon's environment and its config.yaml at the start; `A` and `B`
    /// stand for the two addresses.
    env: &'static [(&'static str, &'static str)],
    yaml: &'static str,
    /// The save that moves the endpoint from A to B.
    patch: &'static str,
}

const OF_A: &str = "the-key-of-a";

const KEY_CASES: &[KeyCase] = &[
    KeyCase {
        name: "primary, key in the environment",
        env: &[("PSEUDOLIFE_DREAM_API_KEY", OF_A)],
        yaml: "{memory: {dream: {extractor_source: config, extractor_base_url: 'A', \
               extractor_model: m}}}",
        patch: r#"{"memory.dream.extractor_base_url": "B"}"#,
    },
    KeyCase {
        name: "primary, key in the file",
        env: &[],
        yaml: "{memory: {dream: {extractor_source: config, extractor_base_url: 'A', \
               extractor_model: m, extractor_api_key: the-key-of-a}}}",
        patch: r#"{"memory.dream.extractor_base_url": "B", "memory.dream.extractor_model": "n"}"#,
    },
    KeyCase {
        name: "primary, the source switched",
        env: &[
            ("PSEUDOLIFE_DREAM_API_KEY", OF_A),
            ("PSEUDOLIFE_DREAM_BASE_URL", "A"),
            ("PSEUDOLIFE_DREAM_MODEL", "m"),
        ],
        yaml: "{memory: {dream: {extractor_base_url: 'B', extractor_model: n}}}",
        patch: r#"{"memory.dream.extractor_source": "config"}"#,
    },
    KeyCase {
        name: "primary beside a fallback, with the status check",
        env: &[("PSEUDOLIFE_DREAM_API_KEY", OF_A)],
        yaml: "{memory: {dream: {extractor_source: config, extractor_base_url: 'A', \
               extractor_model: m, fallback_base_url: 'A', fallback_model: f}}}",
        patch: r#"{"memory.dream.extractor_base_url": "B"}"#,
    },
    // In mode `fallback` no dream, judge or check goes to the primary.
    KeyCase {
        name: "memory_recall alone",
        env: &[("PSEUDOLIFE_DREAM_API_KEY", OF_A)],
        yaml: "{memory: {dream: {extractor_source: config, extractor_mode: fallback, \
               extractor_base_url: 'A', extractor_model: m, fallback_base_url: 'A', \
               fallback_model: f}}}",
        patch: r#"{"memory.dream.extractor_base_url": "B"}"#,
    },
    KeyCase {
        name: "fallback",
        env: &[("PSEUDOLIFE_DREAM_FALLBACK_API_KEY", OF_A)],
        yaml: "{memory: {dream: {extractor_source: config, extractor_mode: fallback, \
               fallback_base_url: 'A', fallback_model: m}}}",
        patch: r#"{"memory.dream.fallback_base_url": "B"}"#,
    },
    KeyCase {
        name: "judge",
        env: &[("PSEUDOLIFE_JUDGE_API_KEY", OF_A)],
        yaml: "{memory: {deep_dream: {judge_url: 'A', judge_model: m}}}",
        patch: r#"{"memory.deep_dream.judge_url": "B"}"#,
    },
    KeyCase {
        name: "judge, second opinion",
        env: &[("PSEUDOLIFE_JUDGE_SECOND_API_KEY", OF_A)],
        yaml: "{memory: {deep_dream: {judge_second_url: 'A', judge_second_model: m}}}",
        patch: r#"{"memory.deep_dream.judge_second_url": "B"}"#,
    },
    KeyCase {
        name: "judge, third opinion",
        env: &[("PSEUDOLIFE_JUDGE_THIRD_API_KEY", OF_A)],
        yaml: "{memory: {deep_dream: {judge_third_url: 'A', judge_third_model: m}}}",
        patch: r#"{"memory.deep_dream.judge_third_url": "B"}"#,
    },
];

/// The daemon's side of [`KEY_CASES`], in a process of its own because the
/// keys come from its environment: ask every endpoint, save, ask again.
#[tokio::test]
#[ignore = "started by a_key_goes_only_to_the_address_it_was_set_for"]
async fn the_daemon_of_one_key_case() {
    let var = |name: &str| std::env::var(name).unwrap();
    let case = &KEY_CASES[var("PL_KEY_CASE").parse::<usize>().unwrap()];
    let (a, b) = (var("PL_KEY_A"), var("PL_KEY_B"));
    let named = |s: &str| {
        s.replace("'A'", &format!("'{a}'"))
            .replace("'B'", &format!("'{b}'"))
            .replace("\"B\"", &format!("\"{b}\""))
    };
    let d = daemon(&format!("key-{}", var("PL_KEY_CASE")), &named(case.yaml));
    let patch: Value = serde_json::from_str(&named(case.patch)).unwrap();
    let mut marked = Vec::new();
    for path in patch.as_object().unwrap().keys() {
        marked.push(read(&d, path).await["restart"].clone());
    }
    for saved in [false, true] {
        if saved {
            let (status, answer) = send(&d, "POST", &json!({ "patch": patch })).await;
            assert_eq!(status, 200, "{answer}");
            println!("marked before the save: {marked:?}, answered: {answer}");
        }
        let config = d.svc.runtime_config();
        use crate::dream::{extractor, judge};
        extractor::status_extractor_fields(&config.dream, None).await;
        if let Ok((x, _, _)) = extractor::build_extractor_with_fallback(&config.dream).await
            && let Some(x) = x.as_compat()
        {
            x.post_reply_bytes("{}".into()).await;
        }
        for judge in [
            judge::judge_extractor(&config, None).await,
            judge::judge_second_extractor(&config).await,
            judge::judge_third_extractor(&config).await,
        ]
        .into_iter()
        .flatten()
        {
            judge.compat.post_reply_bytes("{}".into()).await;
        }
        crate::recall::ask_llm(&config.dream).await;
    }
}

/// A key the daemon read at its start belongs to the address it was set for:
/// a save that moves the endpoint never sends it to the new one.
#[test]
fn a_key_goes_only_to_the_address_it_was_set_for() {
    let mut wrong = Vec::new();
    for (n, case) in KEY_CASES.iter().enumerate() {
        let ((a, at_a), (b, at_b)) = (recorder(), recorder());
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "config_io::live_table_tests::the_daemon_of_one_key_case",
            "--ignored",
            "--nocapture",
        ]);
        for (name, _) in std::env::vars().filter(|(k, _)| {
            k.starts_with("PSEUDOLIFE_DREAM_") || k.starts_with("PSEUDOLIFE_JUDGE_")
        }) {
            child.env_remove(name);
        }
        for (name, value) in case.env {
            child.env(name, if *value == "A" { a.as_str() } else { value });
        }
        child.envs([("PL_KEY_A", &a), ("PL_KEY_B", &b)]);
        let out = child.env("PL_KEY_CASE", n.to_string()).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(out.status.success(), "{}: {said}", case.name);
        assert!(said.contains("1 passed"), "{}: {said}", case.name);
        let bearer = format!("Bearer {OF_A}");
        let with_key = |asked: &Asked| -> BTreeSet<String> {
            let asked = asked.lock().unwrap();
            asked
                .iter()
                .filter(|(_, k)| *k == bearer)
                .map(|(p, _)| p.clone())
                .collect()
        };
        assert!(
            !with_key(&at_a).is_empty(),
            "{}: A never got its key",
            case.name
        );
        let at_b = with_key(&at_b);
        let line = said.lines().find(|l| l.starts_with("marked")).unwrap_or("");
        println!("{}: at B with the key of A: {at_b:?}; {line}", case.name);
        if !at_b.is_empty() {
            wrong.push(format!("{}: {at_b:?}", case.name));
        }
    }
    assert!(
        wrong.is_empty(),
        "requests at B with the key of A:\n{}",
        wrong.join("\n")
    );
}

/// While a key is set, everything that describes its endpoint says before the
/// save that it waits, waits, and is shown waiting; the Dreamer card's model
/// and effort count at once, and so does everything while no key is set.
#[test]
fn the_settings_of_an_endpoint_with_a_key_wait_together() {
    const DREAM: [&str; 8] = [
        "memory.dream.extractor_source",
        "memory.dream.extractor_base_url",
        "memory.dream.extractor_model",
        "memory.dream.extractor_timeout_seconds",
        "memory.dream.extractor_max_tokens",
        "memory.dream.extractor_mode",
        "memory.dream.fallback_base_url",
        "memory.dream.fallback_model",
    ];
    // One group: a judge without a URL of its own is asked at the first
    // judge's or the extractor's.
    const JUDGES: [&str; 6] = [
        "memory.deep_dream.judge_url",
        "memory.deep_dream.judge_model",
        "memory.deep_dream.judge_second_url",
        "memory.deep_dream.judge_second_model",
        "memory.deep_dream.judge_third_url",
        "memory.deep_dream.judge_third_model",
    ];
    let all = [&DREAM[..], &JUDGES[..]].concat();
    let cases: [(&str, &str, &[&str]); 9] = [
        ("PSEUDOLIFE_DREAM_API_KEY", "", &all),
        ("PSEUDOLIFE_DREAM_FALLBACK_API_KEY", "", &all),
        ("", "memory: {dream: {extractor_api_key: k}}\n", &all),
        ("", "memory: {dream: {fallback_api_key: k}}\n", &all),
        ("PSEUDOLIFE_JUDGE_API_KEY", "", &JUDGES),
        ("PSEUDOLIFE_JUDGE_SECOND_API_KEY", "", &JUDGES),
        ("PSEUDOLIFE_JUDGE_THIRD_API_KEY", "", &JUDGES),
        ("", "memory: {dream: {extractor_api_key: ''}}\n", &[]),
        ("", "", &[]),
    ];
    for (n, (key, yaml, waiting)) in cases.into_iter().enumerate() {
        let label = format!("{key} {yaml}");
        let d = daemon(&format!("keyed-{n}"), yaml);
        let env = |name: &str| (name == key).then(|| "k".to_string());
        let shown = |path: &str| -> Value {
            let page = super::read_config(&d.svc.runtime_config(), &env, &d.dir);
            let groups = page["groups"].as_array().unwrap();
            let mut all = groups.iter().flat_map(|g| g["knobs"].as_array().unwrap());
            all.find(|k| k["path"] == path).unwrap().clone()
        };
        let mut waited = BTreeSet::new();
        for k in knobs().iter().filter(|k| !k.restart()) {
            let (path, before) = (k.path(), running(&d.svc.runtime_config(), k));
            let new = another(k, &before);
            let said = shown(path)["restart"] == json!(true);
            let answer = super::write_config(&d.svc, &env, &json!({ path: new })).unwrap();
            let waits = answer["restart_required"] == json!([path]);
            assert_eq!(said, waits, "{label}: {path}: said before the save");
            let keyed = shown(path)["keyed"] == json!(true);
            assert_eq!(keyed, waits, "{label}: {path}: named the key");
            let now = running(&d.svc.runtime_config(), k);
            if waits {
                assert!(py_eq(&now, &before), "{label}: {path} did not wait");
                assert!(py_eq(&shown(path)["saved"], &new), "{label}: {path}");
                waited.insert(path.to_string());
                // Taken back, it waits for nothing.
                let back = json!({ path: before });
                let answer = super::write_config(&d.svc, &env, &back).unwrap();
                assert_eq!(answer["restart_required"], json!([]), "{label}: {path}");
                assert_eq!(shown(path).get("saved"), None, "{label}: {path}");
            } else {
                assert!(py_eq(&now, &new), "{label}: {path} did not count at once");
                assert_eq!(shown(path).get("saved"), None, "{label}: {path}");
            }
        }
        let waiting: BTreeSet<String> = waiting.iter().map(|p| (*p).to_string()).collect();
        assert_eq!(waited, waiting, "{label}");
    }
}

/// Another provider in one save: new address, new model name, and the Dreamer
/// card, the only one that names a model, cleared. Address and name wait for
/// the restart; if the clearing counted at once, dreams would have no
/// extractor until then and acknowledge memories without facts. So it waits
/// too, wherever nothing else would serve; elsewhere it stays live.
#[tokio::test]
async fn clearing_the_card_model_waits_where_nothing_else_names_one() {
    use crate::dream::extractor::{Extractor, build_extractor_with_fallback_using};
    const CARD: &str = "memory.dream.extractor_model_override";
    const URL: &str = "memory.dream.extractor_base_url";
    const MODEL: &str = "memory.dream.extractor_model";
    const KEY: (&str, &str) = ("PSEUDOLIFE_DREAM_API_KEY", "k");
    const FALLBACK: &str = "fallback_base_url: 'http://127.0.0.1:9/f/v1', fallback_model: f";
    let named = "extractor_source: config, extractor_base_url: 'http://127.0.0.1:9/v1'";
    // The environment, the endpoint settings, and whether the clearing waits.
    type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], String, bool);
    let cases: [Case; 12] = [
        ("key in the environment", &[KEY], named.into(), true),
        (
            "key in the file",
            &[],
            format!("{named}, extractor_api_key: k"),
            true,
        ),
        (
            "the fallback's key",
            &[("PSEUDOLIFE_DREAM_FALLBACK_API_KEY", "k")],
            named.into(),
            true,
        ),
        (
            "half a fallback",
            &[KEY],
            format!("{named}, fallback_base_url: 'http://127.0.0.1:9/f/v1'"),
            true,
        ),
        (
            "a fallback that mode primary never asks",
            &[KEY],
            format!("{named}, extractor_mode: primary, {FALLBACK}"),
            true,
        ),
        (
            "the environment's address without a model",
            &[KEY, ("PSEUDOLIFE_DREAM_BASE_URL", "http://127.0.0.1:9/v1")],
            "extractor_source: env".into(),
            true,
        ),
        (
            "the environment's model",
            &[
                KEY,
                ("PSEUDOLIFE_DREAM_BASE_URL", "http://127.0.0.1:9/v1"),
                ("PSEUDOLIFE_DREAM_MODEL", "m"),
            ],
            "extractor_source: env".into(),
            false,
        ),
        (
            "a model in the endpoint settings",
            &[KEY],
            format!("{named}, extractor_model: m"),
            false,
        ),
        (
            "a fallback in mode auto",
            &[KEY],
            format!("{named}, {FALLBACK}"),
            false,
        ),
        (
            "mode fallback",
            &[KEY],
            format!("{named}, extractor_mode: fallback, {FALLBACK}"),
            false,
        ),
        (
            "no address either",
            &[KEY],
            "extractor_source: config".into(),
            false,
        ),
        ("no key", &[], named.into(), false),
    ];
    let away = |card: Value| {
        [
            (URL, json!("http://127.0.0.1:9/new/v1")),
            (MODEL, json!("n")),
            (CARD, card),
        ]
    };
    for (n, (label, vars, yaml, waits)) in cases.into_iter().enumerate() {
        let env = |name: &str| {
            let var = vars.iter().find(|(k, _)| *k == name);
            var.map(|(_, v)| (*v).to_string())
        };
        let object = |pairs: &[(&str, Value)]| -> Value {
            let pairs = pairs.iter().map(|(k, v)| ((*k).to_string(), v.clone()));
            Value::Object(pairs.collect())
        };
        let mut backwards = away(Value::Null);
        backwards.reverse();
        // In one save, in either order, or the endpoint first and then the
        // card, as the page advises; or the card alone.
        let ways: [Vec<Value>; 4] = [
            vec![object(&away(Value::Null))],
            vec![object(&backwards)],
            vec![object(&away(Value::Null)[..2]), json!({CARD: null})],
            vec![json!({CARD: ""})],
        ];
        for (way, saves) in ways.into_iter().enumerate() {
            let said = format!("{label}, way {way}");
            let yaml = format!("memory: {{dream: {{{yaml}, extractor_model_override: m}}}}\n");
            let d = daemon(&format!("card-{n}-{way}"), &yaml);
            let write = |patch: &Value| super::write_config(&d.svc, &env, patch).unwrap();
            let shown = || -> Value {
                let page = super::read_config(&d.svc.runtime_config(), &env, &d.dir);
                let groups = page["groups"].as_array().unwrap();
                let mut all = groups.iter().flat_map(|g| g["knobs"].as_array().unwrap());
                all.find(|k| k["path"] == CARD).unwrap().clone()
            };
            let card = || {
                d.svc
                    .runtime_config()
                    .dream
                    .extractor_model_override
                    .clone()
            };
            let nothing = |x: &Extractor| x.as_compat().is_none();
            assert_eq!(
                shown().get("clear_waits").is_some(),
                waits,
                "{said}: before"
            );
            assert_eq!(shown()["restart"], false, "{said}: another model is live");
            let mut answer = Value::Null;
            for save in &saves {
                answer = write(save);
            }
            let held = answer["restart_required"].as_array().unwrap();
            assert_eq!(held.contains(&json!(CARD)), waits, "{said}: {answer}");
            assert_eq!(card().is_some(), waits, "{said}");
            if waits {
                let config = d.svc.runtime_config();
                let built = build_extractor_with_fallback_using(&config.dream, &env, 0.0).await;
                assert!(!nothing(&built.unwrap().0), "{said}: no extractor");
                assert_eq!(shown().get("saved"), Some(&Value::Null), "{said}");
                // Taken back, it waits for nothing.
                assert_eq!(
                    write(&json!({CARD: "m"}))["restart_required"],
                    json!([]),
                    "{said}"
                );
                assert_eq!(shown().get("saved"), None, "{said}: taken back");
                assert_eq!(write(&json!({CARD: null}))["applied"], json!([]), "{said}");
            } else {
                assert_eq!(shown().get("saved"), None, "{said}");
            }
            // After the restart the clearing counts, with what was saved beside it.
            assert_eq!(
                loaded(&d.dir).dream.extractor_model_override,
                None,
                "{said}"
            );
            // Another model counts at once, also over a clearing that waits.
            assert_eq!(
                write(&json!({CARD: "other"}))["applied"],
                json!([CARD]),
                "{said}"
            );
            assert_eq!(card().as_deref(), Some("other"), "{said}");
            assert_eq!(shown().get("saved"), None, "{said}: another");
        }
    }
}
