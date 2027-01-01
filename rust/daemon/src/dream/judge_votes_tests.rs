//! What the merge judge's votes decide, tick by tick: which opinions it
//! asks for, what it records, and when it rejects, merges or leaves a pair.
//!
//! The tests name the w2e scenarios they replace (`judge-merge-*` in
//! `rust/daemon/harness/w2e.py` at `feb45ef00`, issue #2547). What they
//! expect rests on the ledger's JM7 to JM23 (`rust/daemon/spec.md`) and "The
//! merge judge" to "Status blocks" in `docs/guide/dreaming.md`, and on those
//! alone for the forms of a rule no scenario had. The scenarios
//! let the sweep's timer run until the judge was idle; here every tick is
//! one call of `deep_dream_judge`, and the tests check the model calls it
//! made and the rows of the review tables it writes ([`Bench::state`]).
//!
//! The majority and model rules are plain unit tests. The rest are run by
//! `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank each, against a
//! model server in the test process.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use tokio_postgres::Client;

use super::super::{
    JudgeEx, deep_dream_judge, second_opinion_distinct, third_model_taken, tiebreak_majority,
    tiebreak_refusal,
};
use super::{Compat, Review, Row, edge, entity, in_txn, rj, sql_exec, sql_one};
use crate::config::{Config, DeepDreamConfig};
use crate::storage::graph::norm_name;
use crate::store::gate_tests::{Fixture, open};

/// The proposed pairs: key, both names, and the score that orders the queue.
const PAIRS: [(&str, &str, &str, f32); 7] = [
    ("A", "Alpha Node", "Alpha Service", 0.95),
    ("B", "Beta Node", "Beta Store", 0.9),
    ("G", "Gamma Node", "Gamma Tool", 0.85),
    ("D", "Delta Node", "Delta Unit", 0.8),
    // A name veto, and no other: the two differ by a number alone.
    ("L", "Locker 12", "Locker 34", 0.75),
    ("E", "Epsilon Node", "Epsilon Box", 0.7),
    ("Z", "Zeta Node", "Zeta Service", 0.65),
];

/// The key of the pair with these two names, in either order.
fn key_of(a: &str, b: &str) -> &'static str {
    PAIRS
        .iter()
        .find(|p| (p.1 == a && p.2 == b) || (p.1 == b && p.2 == a))
        .map_or("?", |p| p.0)
}

// ── the model server ─────────────────────────────────────────────────────

/// One verdict of a reply. `None` is a pair the model says nothing about.
#[derive(Clone, Copy)]
struct Vote {
    verdict: Option<(&'static str, f64)>,
    relation: Option<&'static str>,
    note: &'static str,
}

fn vote(verdict: &'static str, confidence: f64) -> Vote {
    Vote {
        verdict: Some((verdict, confidence)),
        relation: None,
        note: "",
    }
}

fn accept(confidence: f64) -> Vote {
    vote("accept", confidence)
}

fn reject(confidence: f64) -> Vote {
    vote("reject", confidence)
}

fn leave(confidence: f64) -> Vote {
    vote("leave", confidence)
}

const SILENT: Vote = Vote {
    verdict: None,
    relation: None,
    note: "",
};

impl Vote {
    fn relation(mut self, name: &'static str) -> Vote {
        self.relation = Some(name);
        self
    }

    fn note(mut self, text: &'static str) -> Vote {
        self.note = text;
        self
    }
}

/// An endpoint's answer to one request.
enum Reply {
    /// The model the reply says it is from, and its verdict on each pair.
    Votes(Option<&'static str>, Vec<(&'static str, Vote)>),
    /// An HTTP error.
    Down(u16),
}

fn votes<const N: usize>(model: &'static str, of: [(&'static str, Vote); N]) -> Reply {
    Reply::Votes(Some(model), of.to_vec())
}

/// A reply that does not say which model it is from.
fn unnamed<const N: usize>(of: [(&'static str, Vote); N]) -> Reply {
    Reply::Votes(None, of.to_vec())
}

/// What the endpoints were asked since the last look, and anything they
/// were asked that the test did not expect.
#[derive(Default)]
struct Log {
    /// One line per request: the endpoint, then the pairs in its order.
    calls: Vec<String>,
    wrong: Vec<String>,
}

/// The endpoints `first`, `second` and `third`, each with its replies in
/// order. The last reply answers every later request too.
fn serve(script: Vec<(&'static str, Vec<Reply>)>) -> (String, Arc<Mutex<Log>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let log = Arc::new(Mutex::new(Log::default()));
    let seen = log.clone();
    let mut script: HashMap<&str, VecDeque<Reply>> = script
        .into_iter()
        .map(|(endpoint, replies)| (endpoint, replies.into()))
        .collect();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let Some((target, body)) = read_request(&stream) else {
                continue;
            };
            let (status, answer) = match target
                .strip_prefix("POST /")
                .and_then(|t| t.strip_suffix("/v1/chat/completions"))
            {
                Some(endpoint) => answer(&mut script, endpoint, &body, &seen),
                None if target == "GET /first/v1/models" && script.contains_key("public-list") => {
                    (200, json!({"data":[{"id":"public-model"}]}).to_string())
                }
                // The daemon may look for a model list after a failed call.
                None => (404, String::new()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    (url, log)
}

/// `(method and path, body)` of one request.
pub(super) fn read_request(stream: &TcpStream) -> Option<(String, Vec<u8>)> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let target = line.split(' ').take(2).collect::<Vec<_>>().join(" ");
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 {
            return None;
        }
        let header = header.trim().to_ascii_lowercase();
        if header.is_empty() {
            break;
        }
        if let Some(n) = header.strip_prefix("content-length:") {
            length = n.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((target, body))
}

/// The pairs a judge request shows, each with the number it has there. The
/// judge orders a pair by its evidence, so either name can come first.
fn asked(user: &str) -> Vec<(u64, &'static str)> {
    let name = |s: &str| s.split("' (degree ").next().unwrap_or("").to_string();
    let mut from: Option<(u64, String)> = None;
    let mut out = Vec::new();
    for line in user.lines() {
        if let Some((n, rest)) = line
            .strip_prefix('[')
            .and_then(|l| l.split_once("] FROM '"))
        {
            from = n.parse().ok().map(|n| (n, name(rest)));
        } else if let Some(rest) = line.strip_prefix("    INTO '")
            && let Some((n, a)) = from.take()
        {
            out.push((n, key_of(&a, &name(rest))));
        }
    }
    out
}

fn answer(
    script: &mut HashMap<&str, VecDeque<Reply>>,
    endpoint: &str,
    body: &[u8],
    log: &Mutex<Log>,
) -> (u16, String) {
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    let user = body["messages"][1]["content"].as_str().unwrap_or("");
    let pairs = asked(user);
    let keys: Vec<&str> = pairs.iter().map(|p| p.1).collect();
    let mut log = log.lock().unwrap();
    log.calls.push(format!("{endpoint} {}", keys.join(" ")));
    if user.contains("LOW-DIFFERENTIAL") {
        // An accept never counts on such a row, so a test would prove
        // nothing about accepts.
        log.wrong.push(format!(
            "{endpoint}: a row's evidence cannot tell its sides apart"
        ));
    }
    let Some(replies) = script.get_mut(endpoint) else {
        log.wrong.push(format!("{endpoint}: no such endpoint"));
        return (404, String::new());
    };
    let next = match replies.len() {
        0 | 1 => None,
        _ => replies.pop_front(),
    };
    let (model, given) = match next.as_ref().or(replies.front()) {
        Some(Reply::Votes(model, given)) => (*model, given),
        Some(Reply::Down(status)) => return (*status, r#"{"error": "down"}"#.into()),
        None => return (404, String::new()),
    };
    let mut verdicts = Vec::new();
    for (n, key) in pairs {
        let Some((_, vote)) = given.iter().find(|(k, _)| *k == key) else {
            log.wrong.push(format!("{endpoint}: asked about {key}"));
            continue;
        };
        if let Some((verdict, confidence)) = vote.verdict {
            verdicts.push(
                json!({"id": n, "verdict": verdict, "confidence": confidence,
                                 "relation": vote.relation, "note": vote.note}),
            );
        }
    }
    let content = json!({"verdicts": verdicts}).to_string();
    let mut reply = json!({"choices": [{"message": {"content": content}}]});
    if let Some(model) = model {
        reply["model"] = json!(model);
    }
    (200, reply.to_string())
}

// ── the bank and its judge ───────────────────────────────────────────────

/// The judge's settings. The first opinion is `judge-one`; an empty second
/// or third model is not configured.
#[derive(Clone, Copy)]
struct Judges {
    mode: &'static str,
    tiebreak: &'static str,
    second: &'static str,
    third: &'static str,
    batch: i64,
}

/// A second opinion and no third.
fn judges(mode: &'static str) -> Judges {
    Judges {
        mode,
        tiebreak: "off",
        second: "judge-two",
        third: "",
        batch: 8,
    }
}

impl Judges {
    fn tiebreak(self, mode: &'static str, third: &'static str) -> Judges {
        Judges {
            tiebreak: mode,
            third,
            ..self
        }
    }

    /// The `config.yaml` a daemon would boot with.
    fn yaml(&self, url: &str) -> String {
        let mut yaml = format!(
            "memory:\n  deep_dream:\n    auto_tick: false\n    \
             analyzer_file_duplicates: false\n    judge_url: \"{url}/first/v1\"\n    \
             judge_model: \"judge-one\"\n    judge_mode: \"{}\"\n    \
             judge_tiebreak_mode: \"{}\"\n    judge_batch: {}\n",
            self.mode, self.tiebreak, self.batch
        );
        for (opinion, model) in [("second", self.second), ("third", self.third)] {
            if !model.is_empty() {
                yaml.push_str(&format!(
                    "    judge_{opinion}_url: \"{url}/{opinion}/v1\"\n    \
                     judge_{opinion}_model: \"{model}\"\n"
                ));
            }
        }
        yaml
    }
}

struct Bench {
    fixture: Option<Fixture>,
    url: String,
    log: Arc<Mutex<Log>>,
    entities: HashMap<&'static str, i64>,
    /// What each tick was asked and answered, for a failure's message.
    trace: Vec<String>,
    fails: Vec<String>,
}

/// Run `steps` on a fresh bank holding every pair's entities, each with a
/// note of its own, and no proposal yet. Reports every failed check.
async fn scenario(
    name: &str,
    judges: Judges,
    script: Vec<(&'static str, Vec<Reply>)>,
    steps: impl AsyncFnOnce(&mut Bench),
) {
    let (url, log) = serve(script);
    let fixture = open(name, &judges.yaml(&url)).await;
    let c = fixture.ready.storage.client();
    let mut entities = HashMap::new();
    let names = PAIRS.iter().flat_map(|p| [p.1, p.2]);
    for display in names.chain(["Hub"]) {
        entities.insert(display, entity(c, display).await);
        sql_exec(
            c,
            "INSERT INTO entries (band, text, embedding, ts, source) VALUES ('flat', $1, \
             (ARRAY[1::real] || array_fill(0::real, ARRAY[1023]))::vector, 1, 'user')",
            &[&format!("{display} has a note of its own.")],
        )
        .await;
    }
    let mut bench = Bench {
        fixture: Some(fixture),
        url,
        log,
        entities,
        trace: Vec::new(),
        fails: Vec::new(),
    };
    steps(&mut bench).await;
    assert!(
        bench.fails.is_empty(),
        "{name}: {} failed check(s)\n{}\n\nthe ticks:\n{}",
        bench.fails.len(),
        bench.fails.join("\n"),
        bench.trace.join("\n")
    );
}

impl Bench {
    fn alias_config(&self) -> Config {
        let mut cfg = (*self.fixture().svc.runtime_config()).clone();
        cfg.deep_dream.judge_url = None;
        cfg.dream.extractor_source = "config".into();
        cfg.dream.extractor_mode = "primary".into();
        cfg.dream.extractor_base_url = Some(format!("{}/first/v1", self.url));
        cfg.dream.extractor_model = Some("judge".into());
        cfg.dream.extractor_api_key = None;
        cfg
    }

    fn fixture(&self) -> &Fixture {
        self.fixture.as_ref().expect("a running service")
    }

    fn client(&self) -> &Client {
        self.fixture().ready.storage.client()
    }

    /// File a pending merge proposal for each pair.
    async fn propose(&self, keys: &[&str]) {
        for (key, from, into, score) in PAIRS.iter().filter(|p| keys.contains(&p.0)) {
            sql_exec(
                self.client(),
                "INSERT INTO entity_proposals (kind, entity_id, into_id, score, reason, \
                 created_at) VALUES ('merge', $1, $2, $3, $4, 1)",
                &[&self.entities[from], &self.entities[into], score, key],
            )
            .await;
        }
    }

    /// New evidence about one entity: an edge to the hub.
    async fn new_edge(&self, display: &str) {
        edge(self.client(), self.entities[display], self.entities["Hub"]).await;
    }

    /// A person closes the pair as two different things.
    async fn dismiss(&self, key: &str) {
        let p = PAIRS.iter().find(|p| p.0 == key).unwrap();
        let mut pair = [norm_name(p.1), norm_name(p.2)];
        pair.sort();
        sql_exec(
            self.client(),
            "INSERT INTO dismissed_pairs (a_norm, b_norm, dismissed_at) VALUES ($1, $2, 1)",
            &[&pair[0], &pair[1]],
        )
        .await;
    }

    /// Restart the daemon on the same bank with other settings.
    async fn restart(&mut self, judges: Judges) {
        let fixture = self.fixture.take().expect("a running service");
        let config = fixture.svc.data_dir.join("config.yaml");
        std::fs::write(config, judges.yaml(&self.url)).unwrap();
        self.fixture = Some(fixture.reopen().await);
    }

    fn check(&mut self, what: &str, got: Vec<String>, want: Vec<String>) {
        if got != want {
            self.fails.push(format!(
                "after tick {}: {what}\n  got  {}\n  want {}",
                self.trace.len(),
                got.join("\n       "),
                want.join("\n       ")
            ));
        }
    }

    /// One tick of the judge. `calls` are the model calls it must make, and
    /// `counts` numbers its answer must hold (0 when it leaves one out).
    async fn tick(&mut self, calls: &[&str], counts: &[(&str, i64)]) -> Map<String, Value> {
        let (_running, stop) = tokio::sync::watch::channel(false);
        let svc = &self.fixture().svc;
        let out = deep_dream_judge(svc, &svc.runtime_config(), Default::default(), &stop).await;
        let log = std::mem::take(&mut *self.log.lock().unwrap());
        self.trace.push(format!(
            "{}: asked {:?}, answered {}",
            self.trace.len() + 1,
            log.calls,
            Value::Object(out.clone())
        ));
        self.check("the model server was misused", log.wrong, Vec::new());
        let error: Vec<String> = out.get("error").map(Value::to_string).into_iter().collect();
        self.check("the tick failed", error, Vec::new());
        let owned = |lines: &[&str]| lines.iter().map(|s| s.to_string()).collect();
        self.check("the model calls", log.calls, owned(calls));
        for (key, want) in counts {
            let value = match *key {
                "reopened" => out.get("reconsideration").and_then(|r| r.get(key)),
                key => out.get(key),
            };
            let got = value.and_then(Value::as_i64).unwrap_or(0);
            self.check(key, vec![got.to_string()], vec![want.to_string()]);
        }
        out
    }

    /// One sweep, and the model calls it must make.
    async fn sweep(&mut self, calls: &[&str]) {
        let (_running, stop) = tokio::sync::watch::channel(false);
        let f = self.fixture();
        let done = crate::dream::ticks::sweep(&f.svc, &f.ready, &stop).await;
        let failing = self.failing();
        let log = std::mem::take(&mut *self.log.lock().unwrap());
        self.trace.push(format!(
            "{}: a sweep asked {:?}, and then {failing:?} failed",
            self.trace.len() + 1,
            log.calls
        ));
        let error: Vec<String> = done.err().into_iter().collect();
        self.check("the sweep failed", error, Vec::new());
        self.check("the model server was misused", log.wrong, Vec::new());
        let calls = calls.iter().map(|s| s.to_string()).collect();
        self.check("the model calls", log.calls, calls);
    }

    /// Each failing judge, how many sweeps in a row, and the minutes its
    /// pause still lasts.
    fn failing(&self) -> Vec<String> {
        let f = self.fixture();
        let failures = &f.ready.dream_run.judge_failures;
        let minutes = |at: f64| ((at - crate::episodes::now()) / 60.0).round();
        failures
            .failing(&f.svc.runtime_config())
            .into_iter()
            .map(|(judge, f)| format!("{judge} {} {:?}", f.consecutive, f.retry_at.map(minutes)))
            .collect()
    }

    /// The sweeps' failures are these ([`Self::failing`]).
    fn fails(&mut self, want: &[&str]) {
        let want = want.iter().map(|s| s.to_string()).collect();
        self.check("the failures", self.failing(), want);
    }

    /// As if the minutes had gone by, for the pauses of failing judges.
    fn wait(&self, minutes: u64) {
        let failures = &self.fixture().ready.dream_run.judge_failures;
        failures.wait(minutes * 60);
    }

    /// A tick with nothing to do: no model call, and no row changes.
    async fn idle_tick(&mut self) {
        let before = self.state().await;
        self.tick(&[], &[("judged", 0), ("reopened", 0)]).await;
        let after = self.state().await;
        self.check("an idle tick changed the bank", after, before);
    }

    /// The bank holds exactly these rows ([`Self::state`]).
    async fn holds(&mut self, want: &[&str]) {
        let got = self.state().await;
        let want = want.iter().map(|s| s.to_string()).collect();
        self.check("the rows", got, want);
    }

    /// The review tables the judge writes, as text: the proposals by score
    /// with their votes and note, the audited decisions, the records that let
    /// a reject be reopened, the dismissed pairs and the proposed links. A
    /// merge shows as a proposal gone and a decision.
    async fn state(&self) -> Vec<String> {
        crate::txn::with_client(self.client(), |c| async move {
            let mut out = Vec::new();
            for r in c
                .query(
                    "SELECT reason, status, decided_by, judge_note, \
                     judge_verdict, judge_confidence::text, judge_model, judge_served_model, \
                     judge2_verdict, judge2_confidence::text, judge2_model, judge2_served_model, \
                     judge3_verdict, judge3_confidence::text, judge3_model, judge3_served_model \
                     FROM entity_proposals ORDER BY score DESC",
                    &[],
                )
                .await?
            {
                let s = |i: usize| r.get::<_, Option<String>>(i);
                let mut line = format!("{} {}", r.get::<_, String>(0), decided(s(1), s(2)));
                let given: Vec<String> = [4, 8, 12]
                    .into_iter()
                    .filter_map(|i| {
                        let model = s(i + 2).unwrap_or_default();
                        let unnamed = if s(i + 3).is_none() { " (unnamed)" } else { "" };
                        Some(format!("{} {} {model}{unnamed}", s(i)?, s(i + 1)?))
                    })
                    .collect();
                if !given.is_empty() {
                    line.push_str(&format!(": {}", given.join(", ")));
                }
                if let Some(note) = s(3).filter(|n| !n.is_empty()) {
                    line.push_str(&format!(" // {}", note.trim()));
                }
                out.push(line);
            }
            for r in c
                .query(
                    "SELECT entity_display, into_display, status, decided_by \
                     FROM merge_decisions ORDER BY id",
                    &[],
                )
                .await?
            {
                out.push(format!(
                    "decision {} {}",
                    key_of(r.get(0), r.get(1)),
                    decided(r.get(2), r.get(3))
                ));
            }
            for r in c
                .query(
                    "SELECT value FROM meta WHERE key LIKE 'automatic_review_decision_v1:%' \
                     ORDER BY (value->>'seq')::bigint",
                    &[],
                )
                .await?
            {
                let record: Value = r.get(0);
                let s = |v: &Value| v.as_str().unwrap_or("none").to_string();
                let mut line = format!(
                    "record {} {}",
                    s(&record["proposal"]["reason"]),
                    s(&record["state"])
                );
                // The later judges a reject rests on: the model each answered
                // as, and whether the policy of its endpoint is kept with it.
                for opinion in ["second", "third"] {
                    let model = &record[format!("{opinion}_model")];
                    let policy = &record[format!("{opinion}_policy")];
                    if !(model.is_null() && policy.is_null()) {
                        let bare = if policy.is_null() { " (no policy)" } else { "" };
                        line.push_str(&format!(", {opinion} {}{bare}", s(model)));
                    }
                }
                out.push(line);
            }
            for r in c
                .query(
                    "SELECT a_norm, b_norm FROM dismissed_pairs ORDER BY a_norm",
                    &[],
                )
                .await?
            {
                let (a, b): (String, String) = (r.get(0), r.get(1));
                let key = PAIRS
                    .iter()
                    .find(|p| {
                        let (x, y) = (norm_name(p.1), norm_name(p.2));
                        (x == a && y == b) || (x == b && y == a)
                    })
                    .map_or("?", |p| p.0);
                out.push(format!("dismissed {key}"));
            }
            for r in c
                .query(
                    "SELECT s.display, p.relation, d.display, p.source, p.status \
                     FROM edge_proposals p JOIN entities s ON s.id = p.src_id \
                     JOIN entities d ON d.id = p.dst_id ORDER BY p.id",
                    &[],
                )
                .await?
            {
                let s = |i: usize| r.get::<_, String>(i);
                out.push(format!(
                    "link {} {} {} ({}, {})",
                    s(0),
                    s(1),
                    s(2),
                    s(3),
                    s(4)
                ));
            }
            Ok::<_, tokio_postgres::Error>(out)
        })
        .await
        .unwrap()
    }
}

/// A status and who decided it.
fn decided(status: Option<String>, by: Option<String>) -> String {
    let status = status.unwrap_or_default();
    match by {
        Some(by) => format!("{status} by {by}"),
        None => status,
    }
}

// ── the rules ────────────────────────────────────────────────────────────

/// `judge-merge-tiebreak`: which majority of three votes applies, by the
/// judge's mode, the tiebreak's mode and the mean confidence of the
/// majority alone. The bars are the shipped ones, 0.7 for two rejects and
/// 0.6 for two accepts.
#[test]
fn a_majority_of_three_applies_only_in_the_modes_and_above_the_bars() {
    type Given = [(&'static str, f64); 3];
    let decide = |mode: &str, tiebreak: &str, low: Value, given: Given| {
        let cfg = DeepDreamConfig {
            judge_mode: mode.into(),
            judge_tiebreak_mode: tiebreak.into(),
            ..Default::default()
        };
        let mut row = Row::new();
        for ((verdict, confidence), n) in given.into_iter().zip(["", "2", "3"]) {
            if !verdict.is_empty() {
                row.insert(format!("judge{n}_verdict"), json!(verdict));
                row.insert(format!("judge{n}_confidence"), json!(confidence));
            }
        }
        let mut pack = Row::new();
        pack.insert("low_differential".into(), low);
        tiebreak_majority(&row, &pack, &cfg).map(|(action, votes)| (action, votes.len()))
    };
    let clear = json!(false);
    let rejects = [("accept", 0.99), ("reject", 0.8), ("reject", 0.6)];
    let accepts = [("accept", 0.7), ("reject", 0.99), ("accept", 0.5)];
    let some = |action| Some((action, 2));
    for (mode, tiebreak, given, want) in [
        // Two rejects, at the bar: in both automatic modes.
        ("auto-reject", "auto", rejects, some("reject")),
        ("auto", "auto", rejects, some("reject")),
        ("shadow", "auto", rejects, None),
        ("auto", "shadow", rejects, None),
        ("auto", "off", rejects, None),
        // Two accepts, at the bar: only where a pair of accepts merges.
        ("auto", "auto", accepts, some("accept")),
        ("auto-reject", "auto", accepts, None),
        ("shadow", "auto", accepts, None),
        ("auto", "shadow", accepts, None),
        // Below the bar, whatever the outvoted judge's confidence.
        (
            "auto",
            "auto",
            [("accept", 0.99), ("reject", 0.8), ("reject", 0.59)],
            None,
        ),
        (
            "auto",
            "auto",
            [("accept", 0.7), ("reject", 0.99), ("accept", 0.49)],
            None,
        ),
        // A relate vote is a reject.
        (
            "auto-reject",
            "auto",
            [("relate", 0.9), ("accept", 0.9), ("reject", 0.9)],
            some("reject"),
        ),
        // One vote each, and a third not given yet.
        (
            "auto",
            "auto",
            [("accept", 0.9), ("reject", 0.9), ("leave", 0.9)],
            None,
        ),
        (
            "auto",
            "auto",
            [("reject", 0.9), ("reject", 0.9), ("", 0.0)],
            None,
        ),
    ] {
        assert_eq!(
            decide(mode, tiebreak, clear.clone(), given),
            want,
            "{mode}, tiebreak {tiebreak}: {given:?}"
        );
    }
    // Two accepts need evidence that tells the two sides apart.
    for low in [json!(true), Value::Null] {
        assert_eq!(decide("auto", "auto", low.clone(), accepts), None, "{low}");
        assert_eq!(decide("auto", "auto", low, rejects), some("reject"));
    }
}

/// A judge that is set to `model` and has not answered yet.
fn judge_set_to(model: &str) -> JudgeEx {
    let url = "http://127.0.0.1:9/v1";
    JudgeEx::new(Compat::new(url, model, None, 1, 1.0, None))
}

/// `judge-merge-tiebreak-skip`: a third judge is not asked when it is
/// configured with a model that already voted on the row or would have. A
/// launch alias names no model, so it is asked and checked by its reply.
#[test]
fn a_third_judge_set_to_an_earlier_model_is_taken() {
    let mut row = Row::new();
    row.insert("judge_model".into(), json!("first-served"));
    row.insert("judge2_model".into(), json!("second-stamp"));
    row.insert("judge2_served_model".into(), json!("second-served"));
    let first = judge_set_to("first-set");
    for (third, taken) in [
        ("first-set", true),
        ("first-served", true),
        ("second-stamp", true),
        ("second-served", true),
        ("second-set", true),
        ("another", false),
        ("judge", false),
    ] {
        assert_eq!(
            third_model_taken(&row, &first, &judge_set_to(third), Some("second-set")),
            taken,
            "{third}"
        );
    }
    assert!(third_model_taken(&row, &first, &first, None));
}

// ── the ticks ────────────────────────────────────────────────────────────

/// `judge-merge-shadow`: trial mode records three opinions, applies none,
/// and asks about a pair again once its evidence changed.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn trial_mode_records_every_vote_and_applies_none() {
    let script = vec![
        (
            "first",
            vec![votes(
                "judge-one",
                [
                    ("A", accept(0.9).note("same service")),
                    ("B", reject(0.9).note("different roles")),
                    ("G", accept(0.7)),
                    ("D", SILENT),
                ],
            )],
        ),
        (
            "second",
            vec![votes(
                "judge-two",
                [
                    ("A", accept(0.8)),
                    ("B", reject(0.85).relation("part-of")),
                    ("G", reject(0.8)),
                    ("D", accept(0.6)),
                ],
            )],
        ),
        (
            "third",
            vec![votes(
                "judge-three",
                [("G", reject(0.9)), ("D", leave(0.5))],
            )],
        ),
    ];
    let set = judges("shadow").tiebreak("shadow", "judge-three");
    scenario("judge-merge-shadow", set, script, async |b| {
        b.propose(&["A", "B", "G", "D"]).await;
        b.tick(&["first A B G D"], &[("judged", 4)]).await;
        b.holds(&[
            "A pending: accept 0.9 judge-one // same service",
            "B pending: reject 0.9 judge-one // different roles",
            "G pending: accept 0.7 judge-one",
            "D pending: leave 0 judge-one // model returned no verdict",
        ])
        .await;
        b.tick(&["second A B G D"], &[("second_opinions", 4)]).await;
        b.tick(&["third G D"], &[("third_opinions", 2)]).await;
        let a = "A pending: accept 0.9 judge-one, accept 0.8 judge-two \
                 // same service | 2nd (judge-two): accept 0.80 [agree]";
        let others = [
            "B pending: reject 0.9 judge-one, relate 0.85 judge-two \
             // different roles | 2nd (judge-two): relate:part-of 0.85 [agree]",
            "G pending: accept 0.7 judge-one, reject 0.8 judge-two, reject 0.9 judge-three \
             // | 2nd (judge-two): reject 0.80 [split] | 3rd (judge-three): reject 0.90 \
             [2-1 reject]",
            "D pending: leave 0 judge-one, accept 0.6 judge-two, leave 0.5 judge-three \
             // model returned no verdict | 2nd (judge-two): accept 0.60 [split] \
             | 3rd (judge-three): leave 0.50 [no majority]",
        ];
        b.holds(&[a, others[0], others[1], others[2]]).await;
        b.idle_tick().await;

        b.new_edge("Alpha Node").await;
        b.tick(&["first A"], &[("judged", 1)]).await;
        let once = "A pending: accept 0.9 judge-one // same service";
        b.holds(&[once, others[0], others[1], others[2]]).await;
        b.tick(&["second A"], &[("second_opinions", 1)]).await;
        b.holds(&[a, others[0], others[1], others[2]]).await;
        b.idle_tick().await;
    })
    .await;
}

/// `judge-merge-auto-reject`: one reject at 0.8 applies at once, two that
/// average 0.7 apply together, each at exactly its bar too. Below the bars,
/// or beside an accept, the pair waits for a person.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_reject_applies_on_one_confident_vote_or_two_agreeing_ones() {
    let script = vec![
        (
            "first",
            vec![votes(
                "judge-one",
                [
                    (
                        "A",
                        reject(0.8).relation("uses").note("a host and a service"),
                    ),
                    ("B", reject(0.79)),
                    ("G", accept(0.9)),
                    ("D", reject(0.6)),
                    ("E", reject(0.7)),
                ],
            )],
        ),
        (
            "second",
            vec![votes(
                "judge-two",
                [
                    ("B", reject(0.7)),
                    ("G", reject(0.9)),
                    ("D", reject(0.6)),
                    ("E", reject(0.7)),
                ],
            )],
        ),
    ];
    scenario(
        "judge-merge-auto-reject",
        judges("auto-reject"),
        script,
        async |b| {
            b.propose(&["A", "B", "G", "D", "E"]).await;
            b.tick(
                &["first A B G D E"],
                &[
                    ("judged", 5),
                    ("auto_rejected", 1),
                    ("relate_links_filed", 1),
                ],
            )
            .await;
            let a = "A rejected by dream-judge: relate 0.8 judge-one \
                 // relate:uses | a host and a service";
            let link = "link Alpha Node uses Alpha Service (merge-judge-relate, pending)";
            b.holds(&[
                a,
                "B pending: reject 0.79 judge-one",
                "G pending: accept 0.9 judge-one",
                "D pending: reject 0.6 judge-one",
                "E pending: reject 0.7 judge-one",
                "decision A rejected by dream-judge",
                "record A active",
                "dismissed A",
                link,
            ])
            .await;
            b.tick(
                &["second B G D E"],
                &[("second_opinions", 4), ("auto_rejected", 2)],
            )
            .await;
            b.holds(&[
                a,
                "B rejected by dream-judge: reject 0.79 judge-one, reject 0.7 judge-two \
             // | 2nd (judge-two): reject 0.70 [agree]",
                "G pending: accept 0.9 judge-one, reject 0.9 judge-two \
             // | 2nd (judge-two): reject 0.90 [split]",
                "D pending: reject 0.6 judge-one, reject 0.6 judge-two \
             // | 2nd (judge-two): reject 0.60 [agree]",
                "E rejected by dream-judge: reject 0.7 judge-one, reject 0.7 judge-two \
             // | 2nd (judge-two): reject 0.70 [agree]",
                "decision A rejected by dream-judge",
                "decision B rejected by dream-judge",
                "decision E rejected by dream-judge",
                "record A active",
                "record B active, second judge-two",
                "record E active, second judge-two",
                "dismissed A",
                "dismissed B",
                "dismissed E",
                link,
            ])
            .await;
            b.idle_tick().await;
        },
    )
    .await;
}

/// `judge-merge-same-model`: a second judge set to the first's model
/// authorises neither a merge nor a reject, even when its endpoint names
/// another model in the reply.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn two_votes_of_one_configured_model_authorise_nothing() {
    let script = vec![
        (
            "first",
            vec![votes(
                "judge-one",
                [("A", accept(0.9)), ("B", reject(0.75))],
            )],
        ),
        (
            "second",
            vec![votes(
                "judge-one-b",
                [("A", accept(0.9)), ("B", reject(0.9))],
            )],
        ),
    ];
    let set = Judges {
        second: "judge-one",
        ..judges("auto")
    };
    scenario("judge-merge-same-model", set, script, async |b| {
        b.propose(&["A", "B"]).await;
        b.tick(&["first A B"], &[("judged", 2)]).await;
        b.tick(
            &["second A B"],
            &[
                ("second_opinions", 2),
                ("auto_accept_refused", 1),
                ("auto_reject_refused_same_model", 1),
                ("auto_accepted", 0),
                ("auto_rejected", 0),
            ],
        )
        .await;
        b.holds(&[
            "A pending: accept 0.9 judge-one, accept 0.9 judge-one-b \
             // | 2nd (judge-one-b): accept 0.90 [agree] \
             | auto-accept needs a distinct second model",
            "B pending: reject 0.75 judge-one, reject 0.9 judge-one-b \
             // | 2nd (judge-one-b): reject 0.90 [agree] \
             | auto-reject needs a distinct second model",
        ])
        .await;
        b.idle_tick().await;
    })
    .await;
}

/// `judge-merge-unknown-served`: when the first judge did not say which
/// model answered, two rejects cannot be told from one model asked twice.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn two_rejects_need_to_know_which_models_answered() {
    let script = vec![
        ("first", vec![unnamed([("B", reject(0.75))])]),
        ("second", vec![votes("judge-two", [("B", reject(0.9))])]),
    ];
    scenario(
        "judge-merge-unknown-served",
        judges("auto-reject"),
        script,
        async |b| {
            b.propose(&["B"]).await;
            b.tick(&["first B"], &[("judged", 1)]).await;
            b.tick(
                &["second B"],
                &[("auto_reject_refused_same_model", 1), ("auto_rejected", 0)],
            )
            .await;
            b.holds(&[
                "B pending: reject 0.75 judge-one (unnamed), reject 0.9 judge-two \
                   // | 2nd (judge-two): reject 0.90 [agree] \
                   | auto-reject needs a distinct second model",
            ])
            .await;
            b.idle_tick().await;
        },
    )
    .await;
}

/// `judge-merge-tiebreak`: a third judge settles a split. Two rejects of
/// three apply and file the relation the third named; two accepts do not
/// merge under `auto-reject`; without a majority the pair waits.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_third_vote_settles_a_split_as_the_mode_allows() {
    let script = vec![
        (
            "first",
            vec![votes(
                "judge-one",
                [("B", reject(0.7)), ("G", accept(0.8)), ("D", accept(0.9))],
            )],
        ),
        (
            "second",
            vec![votes(
                "judge-two",
                [("B", accept(0.9)), ("G", reject(0.8)), ("D", reject(0.9))],
            )],
        ),
        (
            "third",
            vec![votes(
                "judge-three",
                [
                    ("B", accept(0.8)),
                    ("G", reject(0.9).relation("part-of")),
                    ("D", leave(0.5)),
                ],
            )],
        ),
    ];
    let set = judges("auto-reject").tiebreak("auto", "judge-three");
    scenario("judge-merge-tiebreak", set, script, async |b| {
        b.propose(&["B", "G", "D"]).await;
        b.tick(&["first B G D"], &[("judged", 3)]).await;
        b.tick(
            &["second B G D"],
            &[("second_opinions", 3), ("auto_rejected", 0)],
        )
        .await;
        b.tick(
            &["third B G D"],
            &[
                ("third_opinions", 3),
                ("tiebreak_applied", 1),
                ("auto_rejected", 1),
                ("auto_accepted", 0),
                ("relate_links_filed", 1),
            ],
        )
        .await;
        b.holds(&[
            "B pending: reject 0.7 judge-one, accept 0.9 judge-two, accept 0.8 judge-three \
             // | 2nd (judge-two): accept 0.90 [split] | 3rd (judge-three): accept 0.80 \
             [2-1 accept]",
            "G rejected by dream-judge: accept 0.8 judge-one, reject 0.8 judge-two, \
             relate 0.9 judge-three // | 2nd (judge-two): reject 0.80 [split] \
             | 3rd (judge-three): relate:part-of 0.90 [2-1 reject]",
            "D pending: accept 0.9 judge-one, reject 0.9 judge-two, leave 0.5 judge-three \
             // | 2nd (judge-two): reject 0.90 [split] | 3rd (judge-three): leave 0.50 \
             [no majority]",
            "decision G rejected by dream-judge",
            "record G active, second judge-two, third judge-three",
            "dismissed G",
            "link Gamma Node part-of Gamma Tool (merge-judge-relate, pending)",
        ])
        .await;
        b.idle_tick().await;
    })
    .await;
}

/// A 2-1 reject whose first and third judge answered as `first` and
/// `third`, `None` for a reply that names no model. The second is
/// `judge-two`. The third vote is recorded and settles nothing.
async fn a_tiebreak_refused_for_its_models(
    name: &str,
    first: Option<&'static str>,
    third: Option<&'static str>,
) {
    let script = vec![
        ("first", vec![Reply::Votes(first, vec![("G", accept(0.8))])]),
        ("second", vec![votes("judge-two", [("G", reject(0.8))])]),
        ("third", vec![Reply::Votes(third, vec![("G", reject(0.9))])]),
    ];
    let set = judges("auto-reject").tiebreak("auto", "judge-three");
    scenario(name, set, script, async |b| {
        b.propose(&["G"]).await;
        b.tick(&["first G"], &[("judged", 1)]).await;
        b.tick(&["second G"], &[("second_opinions", 1)]).await;
        b.tick(
            &["third G"],
            &[
                ("third_opinions", 1),
                ("tiebreak_refused_same_model", 1),
                ("tiebreak_applied", 0),
            ],
        )
        .await;
        // A vote is stamped with the model that answered, else the one set.
        let one = first.unwrap_or("judge-one (unnamed)");
        let three = third.unwrap_or("judge-three (unnamed)");
        let stamp = third.unwrap_or("judge-three");
        b.holds(&[&format!(
            "G pending: accept 0.8 {one}, reject 0.8 judge-two, reject 0.9 {three} \
             // | 2nd (judge-two): reject 0.80 [split] | 3rd ({stamp}): reject 0.90 \
             [2-1 reject] | tiebreak needs a distinct third model"
        )])
        .await;
        b.idle_tick().await;
    })
    .await;
}

/// `judge-merge-tiebreak-same-model`: the third endpoint, set to a model of
/// its own, answered with the first judge's.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_tiebreak_by_the_first_judges_model_is_refused() {
    let (first, third) = (Some("judge-one"), Some("judge-one"));
    a_tiebreak_refused_for_its_models("judge-merge-tiebreak-same-model", first, third).await;
}

/// The same with the second judge's model.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_tiebreak_by_the_second_judges_model_is_refused() {
    let (first, third) = (Some("judge-one"), Some("judge-two"));
    a_tiebreak_refused_for_its_models("tiebreak-by-the-second-model", first, third).await;
}

/// The third endpoint did not say which model answered.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_tiebreak_by_an_unnamed_model_is_refused() {
    a_tiebreak_refused_for_its_models("tiebreak-unnamed-third", Some("judge-one"), None).await;
}

/// The first endpoint did not say which model answered.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_tiebreak_beside_an_unnamed_first_model_is_refused() {
    a_tiebreak_refused_for_its_models("tiebreak-unnamed-first", None, Some("judge-three")).await;
}

/// The names a row's votes carry, by judge: the model it answered as (`None`
/// when its reply names none) and the stamp on its vote. `set` is the model
/// the last judge is set to.
struct Names {
    served: [Option<&'static str>; 3],
    stamp: [&'static str; 3],
    set: &'static str,
}

/// Every name another one, so that a case can make two of them equal.
const ALL_DIFFERENT: Names = Names {
    served: [Some("served-1"), Some("served-2"), Some("served-3")],
    stamp: ["stamp-1", "stamp-2", "stamp-3"],
    set: "set-last",
};

impl Names {
    /// The pending row with these votes. The first judge's answer is not on
    /// it: the judge keeps that name in its memo ([`Review::record`]).
    fn row(&self) -> Row {
        let mut row = Row::new();
        row.insert("id".into(), json!(1));
        row.insert("judge_model".into(), json!(self.stamp[0]));
        row.insert("judge2_model".into(), json!(self.stamp[1]));
        row.insert("judge2_served_model".into(), json!(self.served[1]));
        row.insert("judge3_model".into(), json!(self.stamp[2]));
        row.insert("judge3_served_model".into(), json!(self.served[2]));
        row
    }
}

/// What makes a case of [`ALL_DIFFERENT`].
type Change = fn(&mut Names);

/// The rule behind the refusals. Each judge's answer is unknown once, and
/// each name of the last judge is equal to an earlier judge's once: JM14 for
/// two votes, JM18 for three, and "Distinct models" in the guide, which lets
/// the first two of three share a model.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn votes_count_only_from_known_and_different_models() {
    // Three votes: the case, its names and the refusal.
    let same = Some("same_model");
    let mut shared = ALL_DIFFERENT;
    shared.served[1] = shared.served[0];
    shared.stamp[1] = shared.stamp[0];
    let mut three: Vec<(String, Names, Option<&str>)> = vec![
        ("all different".into(), ALL_DIFFERENT, None),
        ("the first two share a model".into(), shared, None),
    ];
    for (judge, refusal) in [same, Some("unknown_second"), same].into_iter().enumerate() {
        for unknown in [None, Some("")] {
            let mut names = ALL_DIFFERENT;
            names.served[judge] = unknown;
            three.push((
                format!("judge {} answered as {unknown:?}", judge + 1),
                names,
                refusal,
            ));
        }
    }
    for last in ["answer", "stamp", "setting"] {
        for (earlier, judge) in [("answer", 0), ("stamp", 0), ("answer", 1), ("stamp", 1)] {
            let mut names = ALL_DIFFERENT;
            match last {
                "answer" => names.served[2] = Some("equal"),
                "stamp" => names.stamp[2] = "equal",
                _ => names.set = "equal",
            }
            match earlier {
                "answer" => names.served[judge] = Some("equal"),
                _ => names.stamp[judge] = "equal",
            }
            let case = format!("the third's {last} is judge {}'s {earlier}", judge + 1);
            three.push((case, names, same));
        }
    }
    // Two votes: the case, its names, whether the second judge has an
    // endpoint of its own, and whether both votes count.
    let mut two = vec![
        ("all different", ALL_DIFFERENT, true, true),
        ("one endpoint asked twice", ALL_DIFFERENT, false, false),
    ];
    let refused: [(&str, Change); 7] = [
        ("the first is unnamed", |n| n.served[0] = None),
        ("the first is empty", |n| n.served[0] = Some("")),
        ("the second is unnamed", |n| n.served[1] = None),
        ("the second is empty", |n| n.served[1] = Some("")),
        ("one answer", |n| n.served[1] = n.served[0]),
        ("one stamp", |n| n.stamp[1] = n.stamp[0]),
        ("the second is set to the first's stamp", |n| {
            n.set = n.stamp[0]
        }),
    ];
    for (case, change) in refused {
        let mut names = ALL_DIFFERENT;
        change(&mut names);
        two.push((case, names, true, false));
    }
    scenario("vote-models", judges("auto"), Vec::new(), async |b| {
        let c = b.client();
        let first = judge_set_to("set-first");
        let merge = rj::Queue::Merge;
        let review = Review::new(&Config::default(), &first.compat, merge, Vec::new(), None);
        let (mut got, mut want) = (Vec::new(), Vec::new());
        for (case, names, refusal) in &three {
            let (review, row) = (&review, &names.row());
            let out = in_txn(c, |c| async move {
                review.record(c, row, names.served[0]).await?;
                tiebreak_refusal(c, review, row, Some(names.set)).await
            })
            .await
            .unwrap();
            got.push(format!("three votes, {case}: {out:?}"));
            want.push(format!("three votes, {case}: {refusal:?}"));
        }
        for (case, names, own_endpoint, counts) in &two {
            let mut second = judge_set_to(names.set);
            second.served = names.served[1].map(str::to_string);
            // Without an endpoint of its own, the first one gave this answer.
            let (own, asked_first) = if *own_endpoint {
                (Some(&second), &first)
            } else {
                (None, &second)
            };
            let (review, row) = (&review, &names.row());
            let out = in_txn(c, |c| async move {
                review.record(c, row, names.served[0]).await?;
                second_opinion_distinct(c, review, row, own, asked_first, names.stamp[1]).await
            })
            .await
            .unwrap();
            got.push(format!("two votes, {case}: {out}"));
            want.push(format!("two votes, {case}: {counts}"));
        }
        b.check("which votes count", got, want);
    })
    .await;
}

/// `judge-merge-tiebreak-unknown-second`, and `judge-merge-unknown-served`
/// for the second judge: its endpoint did not say which model answered, so
/// a reject beside the first's may be one model asked twice, and so may a
/// majority it is part of. Neither applies.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn nothing_applies_on_the_vote_of_an_unnamed_second_model() {
    let script = vec![
        (
            "first",
            vec![votes(
                "judge-one",
                [("B", reject(0.75)), ("G", accept(0.8))],
            )],
        ),
        (
            "second",
            vec![unnamed([("B", reject(0.9)), ("G", reject(0.8))])],
        ),
        ("third", vec![votes("judge-three", [("G", reject(0.9))])]),
    ];
    let set = judges("auto-reject").tiebreak("auto", "judge-three");
    scenario(
        "judge-merge-tiebreak-unknown-second",
        set,
        script,
        async |b| {
            b.propose(&["B", "G"]).await;
            b.tick(&["first B G"], &[("judged", 2)]).await;
            b.tick(
                &["second B G"],
                &[
                    ("second_opinions", 2),
                    ("auto_reject_refused_same_model", 1),
                    ("auto_rejected", 0),
                ],
            )
            .await;
            b.tick(
                &["third G"],
                &[
                    ("third_opinions", 1),
                    ("tiebreak_refused_unknown_second", 1),
                    ("tiebreak_applied", 0),
                ],
            )
            .await;
            b.holds(&[
                "B pending: reject 0.75 judge-one, reject 0.9 judge-two (unnamed) \
                 // | 2nd (judge-two): reject 0.90 [agree] \
                 | auto-reject needs a distinct second model",
                "G pending: accept 0.8 judge-one, reject 0.8 judge-two (unnamed), \
                 reject 0.9 judge-three // | 2nd (judge-two): reject 0.80 [split] \
                 | 3rd (judge-three): reject 0.90 [2-1 reject] \
                 | tiebreak needs the second vote's served model",
            ])
            .await;
            b.idle_tick().await;
        },
    )
    .await;
}

/// `judge-merge-tiebreak-skip`: a third judge set to the first's model is
/// never called, on any tick, and the answer counts the row it skipped.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_third_judge_set_to_the_first_model_is_never_called() {
    let script = vec![
        ("first", vec![votes("judge-one", [("G", accept(0.8))])]),
        ("second", vec![votes("judge-two", [("G", reject(0.8))])]),
        ("third", vec![votes("judge-three", [("G", reject(0.9))])]),
    ];
    let set = judges("auto-reject").tiebreak("auto", "judge-one");
    scenario("judge-merge-tiebreak-skip", set, script, async |b| {
        b.propose(&["G"]).await;
        b.tick(&["first G"], &[("judged", 1)]).await;
        b.tick(&["second G"], &[("second_opinions", 1)]).await;
        for _ in 0..2 {
            b.tick(&[], &[("third_opinion_skipped_same_model", 1)])
                .await;
            b.holds(&["G pending: accept 0.8 judge-one, reject 0.8 judge-two \
                       // | 2nd (judge-two): reject 0.80 [split]"])
                .await;
        }
    })
    .await;
}

/// `judge-merge-endpoint-errors`: a second or third endpoint that fails
/// costs its own rows one tick. They are asked again, and first opinions
/// use the failed call's share of the batch meanwhile.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_failed_later_opinion_is_asked_again_and_holds_nothing_up() {
    let script = vec![
        (
            "first",
            vec![votes(
                "judge-one",
                [
                    ("A", accept(0.9)),
                    ("B", reject(0.9)),
                    ("G", accept(0.8)),
                    ("D", accept(0.9)),
                ],
            )],
        ),
        (
            "second",
            vec![
                Reply::Down(500),
                votes(
                    "judge-two",
                    [
                        ("A", accept(0.8)),
                        ("B", accept(0.7)),
                        ("G", reject(0.9)),
                        ("D", accept(0.8)),
                    ],
                ),
            ],
        ),
        (
            "third",
            vec![
                Reply::Down(503),
                votes("judge-three", [("B", reject(0.8)), ("G", accept(0.6))]),
            ],
        ),
    ];
    let set = Judges {
        batch: 2,
        ..judges("shadow").tiebreak("shadow", "judge-three")
    };
    scenario("judge-merge-endpoint-errors", set, script, async |b| {
        b.propose(&["A", "B", "G"]).await;
        b.tick(&["first A B"], &[("judged", 2), ("pending_unjudged", 1)])
            .await;
        // The second endpoint is down: G's first opinion goes ahead.
        let out = b
            .tick(
                &["second A B", "first G"],
                &[("second_opinions", 0), ("judged", 1)],
            )
            .await;
        let named = out.contains_key("second_opinion_error");
        b.check(
            "the error is reported",
            vec![named.to_string()],
            vec!["true".into()],
        );
        b.holds(&[
            "A pending: accept 0.9 judge-one",
            "B pending: reject 0.9 judge-one",
            "G pending: accept 0.8 judge-one",
        ])
        .await;
        b.tick(&["second A B"], &[("second_opinions", 2)]).await;
        // The third endpoint is down: D's first opinion goes ahead.
        b.propose(&["D"]).await;
        let out = b
            .tick(
                &["second G", "third B", "first D"],
                &[("second_opinions", 1), ("third_opinions", 0), ("judged", 1)],
            )
            .await;
        let named = out.contains_key("third_opinion_error");
        b.check(
            "the error is reported",
            vec![named.to_string()],
            vec!["true".into()],
        );
        let a = "A pending: accept 0.9 judge-one, accept 0.8 judge-two \
                 // | 2nd (judge-two): accept 0.80 [agree]";
        b.holds(&[
            a,
            "B pending: reject 0.9 judge-one, accept 0.7 judge-two \
             // | 2nd (judge-two): accept 0.70 [split]",
            "G pending: accept 0.8 judge-one, reject 0.9 judge-two \
             // | 2nd (judge-two): reject 0.90 [split]",
            "D pending: accept 0.9 judge-one",
        ])
        .await;
        b.tick(
            &["second D", "third B"],
            &[("second_opinions", 1), ("third_opinions", 1)],
        )
        .await;
        b.tick(&["third G"], &[("third_opinions", 1)]).await;
        b.holds(&[
            a,
            "B pending: reject 0.9 judge-one, accept 0.7 judge-two, reject 0.8 judge-three \
             // | 2nd (judge-two): accept 0.70 [split] | 3rd (judge-three): reject 0.80 \
             [2-1 reject]",
            "G pending: accept 0.8 judge-one, reject 0.9 judge-two, accept 0.6 judge-three \
             // | 2nd (judge-two): reject 0.90 [split] | 3rd (judge-three): accept 0.60 \
             [2-1 accept]",
            "D pending: accept 0.9 judge-one, accept 0.8 judge-two \
             // | 2nd (judge-two): accept 0.80 [agree]",
        ])
        .await;
        b.idle_tick().await;
    })
    .await;
}

/// A judge whose model is down is asked in three sweeps and left out of the
/// fourth. After the pause one answer ends it (#2610).
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_judge_that_keeps_failing_waits_and_one_answer_ends_the_pause() {
    let down = || Reply::Down(500);
    let answers = votes("judge-one", [("A", accept(0.9)), ("B", accept(0.9))]);
    let script = vec![("first", vec![down(), down(), down(), down(), answers])];
    let set = Judges {
        second: "",
        ..judges("shadow")
    };
    scenario("judge-pause", set, script, async |b| {
        b.propose(&["A"]).await;
        b.sweep(&["first A"]).await;
        b.sweep(&["first A"]).await;
        b.fails(&["merge 2 None"]);
        b.sweep(&["first A"]).await;
        b.fails(&["merge 3 Some(20.0)"]);
        b.sweep(&[]).await;
        b.fails(&["merge 3 Some(20.0)"]);
        b.wait(20);
        b.sweep(&["first A"]).await;
        b.fails(&["merge 4 Some(40.0)"]);
        b.wait(20);
        b.sweep(&[]).await;
        b.wait(20);
        b.sweep(&["first A"]).await;
        b.fails(&[]);
        b.propose(&["B"]).await;
        b.sweep(&["first B"]).await;
        b.holds(&[
            "A pending: accept 0.9 judge-one",
            "B pending: accept 0.9 judge-one",
        ])
        .await;
    })
    .await;
}

/// Switching dreams off and on again ends the pause, as it does for the
/// extractor: the settings are then the ones the judge failed under. A save
/// of something else does not.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_setting_changed_and_changed_back_ends_a_judges_pause() {
    let script = vec![("first", vec![Reply::Down(500)])];
    let set = Judges {
        second: "",
        ..judges("shadow")
    };
    scenario("judge-pause-save", set, script, async |b| {
        b.propose(&["A"]).await;
        for _ in 1..=3 {
            b.sweep(&["first A"]).await;
        }
        let save = |b: &Bench, edit: fn(&mut Config)| {
            let svc = &b.fixture().svc;
            let mut config = (*svc.runtime_config()).clone();
            edit(&mut config);
            svc.publish_config(config);
        };
        save(b, |c| c.memory.top_k += 1);
        b.sweep(&[]).await;
        b.fails(&["merge 3 Some(20.0)"]);
        save(b, |c| c.dream.enabled = false);
        save(b, |c| c.dream.enabled = true);
        b.fails(&[]);
        b.sweep(&["first A"]).await;
        b.fails(&["merge 1 None"]);
    })
    .await;
}

/// A second model that is down pauses alone: the first is asked in every
/// sweep about what is new.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_second_opinion_that_keeps_failing_waits_without_the_first() {
    let all = |confidence| ["A", "B", "G", "D", "E", "Z"].map(|k| (k, accept(confidence)));
    let down = || Reply::Down(500);
    let script = vec![
        ("first", vec![votes("judge-one", all(0.9))]),
        (
            "second",
            vec![down(), down(), down(), votes("judge-two", all(0.8))],
        ),
    ];
    scenario("judge-pause-second", judges("shadow"), script, async |b| {
        for (new, calls) in [
            ("A", &["first A"][..]),
            ("B", &["second A", "first B"]),
            ("G", &["second A B", "first G"]),
            ("D", &["second A B G", "first D"]),
        ] {
            b.propose(&[new]).await;
            b.sweep(calls).await;
        }
        b.fails(&["merge 3 Some(20.0)"]);
        b.propose(&["E"]).await;
        b.sweep(&["first E"]).await;
        b.fails(&["merge 3 Some(20.0)"]);
        b.wait(20);
        b.sweep(&["second A B G D E"]).await;
        b.fails(&[]);
        b.propose(&["Z"]).await;
        b.sweep(&["first Z"]).await;
        b.sweep(&["second Z"]).await;
    })
    .await;
}

/// `judge-merge-reconsider`: new evidence about a pair the judge rejected
/// by itself reopens that pair alone and has it judged again. The pair
/// stays open when the new verdict no longer rejects it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn new_evidence_reopens_an_automatic_reject() {
    let script = vec![(
        "first",
        vec![
            votes("judge-one", [("A", reject(0.9)), ("B", reject(0.9))]),
            votes("judge-one", [("A", reject(0.85))]),
            votes("judge-one", [("A", accept(0.9))]),
        ],
    )];
    let set = Judges {
        second: "",
        ..judges("auto-reject")
    };
    scenario("judge-merge-reconsider", set, script, async |b| {
        let rejected = "decision A rejected by dream-judge";
        let (b_row, b_decision) = (
            "B rejected by dream-judge: reject 0.9 judge-one",
            "decision B rejected by dream-judge",
        );
        b.propose(&["A", "B"]).await;
        b.tick(&["first A B"], &[("judged", 2), ("auto_rejected", 2)])
            .await;
        b.holds(&[
            "A rejected by dream-judge: reject 0.9 judge-one",
            b_row,
            rejected,
            b_decision,
            "record A active",
            "record B active",
            "dismissed A",
            "dismissed B",
        ])
        .await;
        b.idle_tick().await;

        b.new_edge("Alpha Node").await;
        b.tick(
            &["first A"],
            &[("reopened", 1), ("judged", 1), ("auto_rejected", 1)],
        )
        .await;
        b.holds(&[
            "A rejected by dream-judge: reject 0.85 judge-one",
            b_row,
            rejected,
            b_decision,
            rejected,
            "record A reopened",
            "record B active",
            "record A active",
            "dismissed A",
            "dismissed B",
        ])
        .await;
        b.idle_tick().await;

        b.new_edge("Alpha Service").await;
        b.tick(
            &["first A"],
            &[("reopened", 1), ("judged", 1), ("auto_rejected", 0)],
        )
        .await;
        b.holds(&[
            "A pending: accept 0.9 judge-one",
            b_row,
            rejected,
            b_decision,
            rejected,
            "record A reopened",
            "record B active",
            "record A reopened",
            "dismissed B",
        ])
        .await;
    })
    .await;
}

/// `judge-merge-moved`: the second endpoint starts to serve another model.
/// A tiebreak resting on its old vote does not apply, a reject resting on
/// one is reopened, and both pairs are asked again. A vote the new model
/// gave stays.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn votes_of_a_replaced_second_model_are_cleared_and_asked_again() {
    let script = vec![
        (
            "first",
            vec![votes(
                "judge-one",
                [("B", reject(0.75)), ("G", accept(0.8)), ("D", accept(0.9))],
            )],
        ),
        (
            "second",
            vec![
                Reply::Down(500),
                votes("judge-two", [("B", reject(0.9)), ("G", reject(0.8))]),
                votes(
                    "judge-two-b",
                    [("B", reject(0.9)), ("G", reject(0.8)), ("D", accept(0.8))],
                ),
            ],
        ),
        (
            "third",
            vec![votes(
                "judge-three",
                [("G", reject(0.9).relation("part-of"))],
            )],
        ),
    ];
    let set = Judges {
        batch: 2,
        ..judges("auto-reject").tiebreak("auto", "judge-three")
    };
    scenario("judge-merge-moved", set, script, async |b| {
        b.propose(&["B", "G", "D"]).await;
        b.tick(&["first B G"], &[("judged", 2)]).await;
        // One failed call, so that D's second opinion comes a tick later
        // than the others', beside G's third.
        b.tick(&["second B G", "first D"], &[("judged", 1)]).await;
        b.tick(
            &["second B G"],
            &[("second_opinions", 2), ("auto_rejected", 1)],
        )
        .await;
        let old_b = "B rejected by dream-judge: reject 0.75 judge-one, reject 0.9 judge-two \
                     // | 2nd (judge-two): reject 0.90 [agree]";
        let decision_b = "decision B rejected by dream-judge";
        let record_b = "record B active, second judge-two";
        b.holds(&[
            old_b,
            "G pending: accept 0.8 judge-one, reject 0.8 judge-two \
             // | 2nd (judge-two): reject 0.80 [split]",
            "D pending: accept 0.9 judge-one",
            decision_b,
            record_b,
            "dismissed B",
        ])
        .await;

        // The endpoint names its new model on D, before G's third vote.
        b.tick(
            &["second D", "third G"],
            &[
                ("second_opinions", 1),
                ("third_opinions", 1),
                ("tiebreak_applied", 0),
                ("auto_rejected", 0),
            ],
        )
        .await;
        let d = "D pending: accept 0.9 judge-one, accept 0.8 judge-two-b \
                 // | 2nd (judge-two-b): accept 0.80 [agree]";
        b.holds(&[
            old_b,
            "G pending: accept 0.8 judge-one, reject 0.8 judge-two, relate 0.9 judge-three \
             // | 2nd (judge-two): reject 0.80 [split] \
             | 3rd (judge-three): relate:part-of 0.90 [2-1 reject]",
            d,
            decision_b,
            record_b,
            "dismissed B",
        ])
        .await;

        b.tick(
            &["second G", "first B"],
            &[("reopened", 1), ("second_opinions", 1), ("judged", 1)],
        )
        .await;
        b.holds(&[
            "B pending: reject 0.75 judge-one",
            "G pending: accept 0.8 judge-one, reject 0.8 judge-two-b \
             // | 2nd (judge-two-b): reject 0.80 [split]",
            d,
            decision_b,
            "record B reopened, second judge-two",
        ])
        .await;

        b.tick(
            &["second B", "third G"],
            &[("auto_rejected", 2), ("tiebreak_applied", 1)],
        )
        .await;
        b.holds(&[
            "B rejected by dream-judge: reject 0.75 judge-one, reject 0.9 judge-two-b \
             // | 2nd (judge-two-b): reject 0.90 [agree]",
            "G rejected by dream-judge: accept 0.8 judge-one, reject 0.8 judge-two-b, \
             relate 0.9 judge-three // | 2nd (judge-two-b): reject 0.80 [split] \
             | 3rd (judge-three): relate:part-of 0.90 [2-1 reject]",
            d,
            decision_b,
            decision_b,
            "decision G rejected by dream-judge",
            "record B reopened, second judge-two",
            "record B active, second judge-two-b",
            "record G active, second judge-two-b, third judge-three",
            "dismissed B",
            "dismissed G",
            "link Gamma Node part-of Gamma Tool (merge-judge-relate, pending)",
        ])
        .await;
        b.idle_tick().await;
    })
    .await;
}

/// `judge-merge-first-moved`: the first endpoint starts to serve another
/// model. The verdict its old model gave is cleared with the second
/// opinion that rests on it, and both are asked again.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_verdict_of_a_replaced_first_model_is_cleared_and_asked_again() {
    let script = vec![
        (
            "first",
            vec![
                votes("judge-one", [("A", accept(0.9))]),
                votes("judge-one-b", [("A", accept(0.85)), ("B", accept(0.8))]),
            ],
        ),
        (
            "second",
            vec![votes(
                "judge-two",
                [("A", accept(0.7)), ("B", accept(0.75))],
            )],
        ),
    ];
    let set = Judges {
        batch: 1,
        ..judges("shadow")
    };
    scenario("judge-merge-first-moved", set, script, async |b| {
        b.propose(&["A", "B"]).await;
        b.tick(&["first A"], &[("judged", 1)]).await;
        b.tick(&["second A"], &[("second_opinions", 1)]).await;
        b.tick(&["first B"], &[("judged", 1)]).await;
        b.holds(&[
            "A pending: accept 0.9 judge-one, accept 0.7 judge-two \
             // | 2nd (judge-two): accept 0.70 [agree]",
            "B pending: accept 0.8 judge-one-b",
        ])
        .await;
        b.tick(&["second B"], &[("second_opinions", 1)]).await;
        let new_b = "B pending: accept 0.8 judge-one-b, accept 0.75 judge-two \
                     // | 2nd (judge-two): accept 0.75 [agree]";
        b.holds(&["A pending", new_b]).await;
        b.tick(&["first A"], &[("judged", 1)]).await;
        b.tick(&["second A"], &[("second_opinions", 1)]).await;
        b.holds(&[
            "A pending: accept 0.85 judge-one-b, accept 0.7 judge-two \
             // | 2nd (judge-two): accept 0.70 [agree]",
            new_b,
        ])
        .await;
        b.idle_tick().await;
    })
    .await;
}

/// `judge-merge-replay`: votes recorded while the tiebreak was on trial
/// apply once it is set to automatic, with no new model call: a reject, a
/// merge behind a snapshot of the graph, and a merge vote on a pair a
/// person has closed, which closes the row. A row the tiebreak refused
/// stays a person's to decide.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn recorded_votes_apply_once_the_tiebreak_is_automatic() {
    let script = vec![
        (
            "first",
            vec![votes(
                "judge-one",
                [
                    ("G", accept(0.8)),
                    ("E", accept(0.9)),
                    ("Z", accept(0.9)),
                    ("L", accept(0.9)),
                ],
            )],
        ),
        (
            "second",
            vec![votes(
                "judge-two",
                [
                    ("G", reject(0.8)),
                    ("E", reject(0.7)),
                    ("Z", reject(0.7)),
                    ("L", reject(0.7)),
                ],
            )],
        ),
        (
            "third",
            vec![votes(
                "judge-three",
                [
                    ("G", reject(0.9).relation("part-of")),
                    ("E", accept(0.8)),
                    ("Z", accept(0.8)),
                    ("L", accept(0.8)),
                ],
            )],
        ),
    ];
    let set = judges("auto").tiebreak("shadow", "judge-three");
    scenario("judge-merge-replay", set, script, async |b| {
        let split = "// | 2nd (judge-two): reject 0.70 [split] \
                     | 3rd (judge-three): accept 0.80 [2-1 accept]";
        let accepts = "accept 0.9 judge-one, reject 0.7 judge-two, accept 0.8 judge-three";
        let g = "accept 0.8 judge-one, reject 0.8 judge-two, relate 0.9 judge-three \
                 // | 2nd (judge-two): reject 0.80 [split] \
                 | 3rd (judge-three): relate:part-of 0.90 [2-1 reject]";
        b.dismiss("E").await;
        b.propose(&["G", "E", "Z"]).await;
        b.tick(&["first G E Z"], &[("judged", 3)]).await;
        b.tick(&["second G E Z"], &[("second_opinions", 3)]).await;
        b.tick(&["third G E Z"], &[("third_opinions", 3)]).await;
        b.holds(&[
            &format!("G pending: {g}"),
            &format!("E pending: {accepts} {split}"),
            &format!("Z pending: {accepts} {split}"),
            "dismissed E",
        ])
        .await;
        b.idle_tick().await;
        let dir = b.fixture().svc.data_dir.join("graph_snapshots");
        // The Zeta entities each graph snapshot holds.
        let snapshots = || -> Vec<String> {
            let files = std::fs::read_dir(&dir).into_iter().flatten().flatten();
            files
                .map(|file| {
                    let text = std::fs::read_to_string(file.path()).unwrap();
                    let tables: Value = serde_json::from_str(&text).unwrap();
                    let names = tables["entities"].as_array().into_iter().flatten();
                    names
                        .filter_map(|e| e["display"].as_str())
                        .filter(|name| name.starts_with("Zeta"))
                        .collect::<Vec<_>>()
                        .join(" and ")
                })
                .collect()
        };
        b.check("no snapshot yet", snapshots(), Vec::new());

        b.restart(judges("auto").tiebreak("auto", "judge-three"))
            .await;
        b.tick(
            &[],
            &[
                ("tiebreak_applied", 2),
                ("auto_rejected", 2),
                ("auto_accepted", 1),
                ("auto_accept_refused", 1),
                ("relate_links_filed", 1),
            ],
        )
        .await;
        let settled = [
            format!("G rejected by dream-judge: {g}"),
            format!("E rejected by dream-judge: {accepts} {split}"),
            "decision G rejected by dream-judge".into(),
            "decision E rejected by dream-judge".into(),
            "decision Z accepted by dream-judge".into(),
            "record G active, second judge-two, third judge-three".into(),
            "dismissed E".into(),
            "dismissed G".into(),
            "link Gamma Node part-of Gamma Tool (merge-judge-relate, pending)".into(),
        ];
        let settled: Vec<&str> = settled.iter().map(String::as_str).collect();
        b.holds(&settled).await;
        // Written before the merge: it still holds both.
        b.check(
            "the graph snapshot",
            snapshots(),
            vec!["Zeta Node and Zeta Service".into()],
        );
        let left = sql_one(
            b.client(),
            "SELECT count(*) FROM entities WHERE display IN ('Zeta Node', 'Zeta Service')",
            &[],
        )
        .await;
        b.check(
            "Zeta is one entity",
            vec![left.to_string()],
            vec!["1".into()],
        );
        b.idle_tick().await;

        b.propose(&["L"]).await;
        b.tick(&["first L"], &[("judged", 1)]).await;
        b.tick(&["second L"], &[("second_opinions", 1)]).await;
        b.tick(
            &["third L"],
            &[("auto_accept_refused", 1), ("tiebreak_applied", 0)],
        )
        .await;
        let refused = format!("L pending: {accepts} {split} | auto-accept refused: name veto");
        let mut with_l = settled.clone();
        with_l.insert(1, &refused);
        b.holds(&with_l).await;
        // Closing the pair now would close the row, had it not been refused.
        b.dismiss("L").await;
        b.idle_tick().await;
    })
    .await;
}

/// Two accepts merge a pair in automatic mode, but not one the deep dream
/// queued because its names have the same words and are not one name.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_same_words_pair_is_never_accepted_by_the_judge() {
    let yes = |model| vec![votes(model, [("A", accept(0.95)), ("D", accept(0.95))])];
    let script = vec![("first", yes("judge-one")), ("second", yes("judge-two"))];
    scenario(
        "judge-merge-same-words",
        judges("auto"),
        script,
        async |b| {
            b.propose(&["A", "D"]).await;
            sql_exec(
                b.client(),
                "UPDATE entity_proposals SET reason = 'same-words: fixture' WHERE reason = 'A'",
                &[],
            )
            .await;
            b.tick(&["first A D"], &[("judged", 2), ("auto_accepted", 0)])
                .await;
            b.tick(
                &["second A D"],
                &[("second_opinions", 2), ("auto_accepted", 1)],
            )
            .await;
            let left = super::entity_rows(b.client()).await;
            assert_eq!(left.len(), 1, "{left:?}");
            assert!(super::entity_exists(b.client(), b.entities["Alpha Node"]).await);
            assert!(super::entity_exists(b.client(), b.entities["Alpha Service"]).await);
        },
    )
    .await;
}

/// A gateway's public list and its keyed chat route can name different
/// models. The list remains evidence on the unkeyed route only.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_public_model_list_cannot_disqualify_a_keyed_vote() {
    let script = vec![
        ("public-list", vec![]),
        ("first", vec![votes("private-model", [("A", accept(0.9))])]),
    ];
    let set = Judges {
        second: "",
        ..judges("shadow")
    };
    scenario("judge-keyed-alias", set, script, async |b| {
        b.propose(&["A"]).await;
        let mut cfg = b.alias_config();
        b.fixture().svc.publish_config(cfg.clone());
        b.tick(&["first A"], &[("judged", 0)]).await;
        b.holds(&["A pending"]).await;
        cfg.dream.extractor_api_key = Some("fixture".into());
        b.fixture().svc.publish_config(cfg);
        b.tick(&["first A"], &[("judged", 1)]).await;
        b.holds(&["A pending: accept 0.9 private-model"]).await;
        b.idle_tick().await;
    })
    .await;
}

/// The daemon remembers who answered a keyed call across a restart.
/// A changed public list cannot reopen a reject, but a new answer can.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_public_model_list_cannot_reopen_a_keyed_reject() {
    use crate::dream::served::{Served, remember};
    use std::time::{Duration, Instant};

    let script = vec![(
        "first",
        vec![
            votes("original", [("A", reject(0.9))]),
            votes("replacement", [("B", accept(0.9))]),
            votes("replacement", [("A", accept(0.9))]),
        ],
    )];
    let set = Judges {
        second: "",
        ..judges("auto-reject")
    };
    scenario("judge-keyed-reopen", set, script, async |b| {
        let mut cfg = b.alias_config();
        cfg.dream.extractor_api_key = Some("fixture".into());
        let url = cfg.dream.extractor_base_url.clone().unwrap();
        let list = |name: &str| {
            let data = json!({"data":[{"id":name}]}).to_string();
            remember(
                &url,
                Served::read(data.as_bytes()),
                Instant::now(),
                Duration::MAX,
            )
            .unwrap();
        };
        list("original");
        b.fixture().svc.publish_config(cfg.clone());
        b.propose(&["A"]).await;
        b.tick(&["first A"], &[("auto_rejected", 1)]).await;
        let rejected = [
            "A rejected by dream-judge: reject 0.9 original",
            "decision A rejected by dream-judge",
            "record A active",
            "dismissed A",
        ];
        b.holds(&rejected).await;

        b.restart(set).await;
        b.fixture().svc.publish_config(cfg);
        list("other-public-model");
        b.idle_tick().await;
        b.holds(&rejected).await;

        b.propose(&["B"]).await;
        b.tick(&["first B"], &[("judged", 1), ("reopened", 0)])
            .await;
        b.tick(&["first A"], &[("judged", 1), ("reopened", 1)])
            .await;
        b.holds(&[
            "A pending: accept 0.9 replacement",
            "B pending: accept 0.9 replacement",
            "decision A rejected by dream-judge",
            "record A reopened",
        ])
        .await;
        b.idle_tick().await;
    })
    .await;
}
