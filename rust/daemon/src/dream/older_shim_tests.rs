//! The daemon against Codex shims of earlier releases, after OpenAI refuses
//! the retired models: a fake that lists, resolves names and answers
//! `/health` as the 0.31.0 shims do, and logs what it was asked.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::dream::served::shim_0_31;

#[derive(Clone, Copy, PartialEq)]
enum Cli {
    /// Answers every model but the retired ones.
    Works,
    /// The same, after this many milliseconds.
    Slow(u64),
    /// Fails for every model.
    Broken,
    /// Too old for the successors, in OpenAI's words.
    TooOld,
    SignedOut,
}

/// What listens at the URL. `launch` makes it a shim: a name outside its
/// family runs that model. Without one it serves whatever it is asked for.
struct Server {
    /// The next `/models` answers; the last one stays.
    lists: Vec<(u16, Vec<u8>)>,
    launch: Option<&'static str>,
    cli: Cli,
}

struct Endpoint {
    url: String,
    server: Arc<Mutex<Server>>,
    log: Arc<Mutex<Vec<String>>>,
}

impl Endpoint {
    /// The requests since the last look: `GET /models`, or the model a
    /// completion asked the endpoint for and the one its CLI ran.
    fn seen(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap())
    }

    /// Something else happens at the same URL from now on.
    fn now(&self, change: impl FnOnce(&mut Server)) {
        change(&mut self.server.lock().unwrap());
    }
}

const NO_PAGE: (u16, &[u8]) = (404, b"{}");
const BUSY: (u16, &[u8]) = (503, b"{}");

fn endpoint(list: (u16, &[u8]), launch: Option<&'static str>, cli: Cli) -> Endpoint {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = Arc::new(Mutex::new(Server {
        lists: vec![(list.0, list.1.to_vec())],
        launch,
        cli,
    }));
    let log = Arc::new(Mutex::new(Vec::new()));
    let (state, seen) = (server.clone(), log.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let (line, body) = request(&mut stream);
            if line.is_empty() {
                continue;
            }
            let (status, answer, wait) = answer(&state, &seen, &line, &body);
            std::thread::sleep(Duration::from_millis(wait));
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                answer.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&answer);
        }
    });
    Endpoint { url, server, log }
}

fn answer(
    server: &Mutex<Server>,
    seen: &Mutex<Vec<String>>,
    line: &str,
    body: &[u8],
) -> (u16, Vec<u8>, u64) {
    let mut server = server.lock().unwrap();
    let (launch, cli) = (server.launch, server.cli);
    let json = |status: u16, body: Value| (status, body.to_string().into_bytes(), 0);
    if line.starts_with("GET /v1/models") {
        seen.lock().unwrap().push("GET /models".into());
        let list = match server.lists.len() {
            1 => server.lists[0].clone(),
            _ => server.lists.remove(0),
        };
        return (list.0, list.1, 0);
    }
    let retired = |model: &str| ["gpt-5.6-terra", "gpt-5.6-sol"].contains(&model);
    let works = |model: &str| {
        matches!(cli, Cli::Works | Cli::Slow(_)) && (launch.is_none() || !retired(model))
    };
    if line.starts_with("GET /health") {
        return match cli {
            Cli::SignedOut => json(
                503,
                json!({"status": "login_required", "provider": "codex"}),
            ),
            _ if works(launch.unwrap_or("own")) => json(200, json!({"status": "ok"})),
            _ => json(
                503,
                json!({"status": "cli_error", "detail": "the launch model failed"}),
            ),
        };
    }
    let asked: Value = serde_json::from_slice(body).unwrap();
    let asked = asked["model"].as_str().unwrap().to_string();
    let ran = match launch {
        Some(launch) if !asked.starts_with("gpt-") => launch.to_string(),
        _ => asked.clone(),
    };
    seen.lock().unwrap().push(format!("{asked} -> {ran}"));
    let wait = match cli {
        Cli::Slow(wait) => wait,
        _ => 0,
    };
    let (status, body, _) = if works(&ran) {
        let content = r#"{"claims": [], "verdicts": [{"n": 1}]}"#;
        json(
            200,
            json!({"model": ran, "choices": [{"message": {"content": content}}]}),
        )
    } else if cli == Cli::TooOld {
        let said = format!(
            "codex exec rc=1: codex exec failed: The '{ran}' model requires a newer version of Codex. Please upgrade to the latest app or CLI and try again."
        );
        json(500, json!({"error": said}))
    } else {
        json(500, json!({"error": format!("{ran} failed")}))
    };
    (status, body, wait)
}

/// One whole request: its head and its body, both empty when the peer
/// closed without sending one.
fn request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).unwrap_or(0);
        raw.extend_from_slice(&chunk[..n]);
        if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..end]).to_string();
            let length = head
                .to_ascii_lowercase()
                .lines()
                .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
                .unwrap_or(0);
            if raw.len() >= end + 4 + length {
                return (head, raw[end + 4..].to_vec());
            }
        }
        if n == 0 {
            return (String::new(), Vec::new());
        }
    }
}

fn older_shim(cli: Cli) -> Endpoint {
    let list = shim_0_31("gpt-5.6-terra");
    endpoint((200, &list), Some("gpt-5.6-terra"), cli)
}

fn calls(url: &str, model: &str) -> Compat {
    Compat::new(url, model, None, 64, 10.0, None)
}

fn text() -> Vec<String> {
    vec!["Ada moved the controller to port 8100.".to_string()]
}

async fn dream(call: &Compat) -> Result<Vec<Extracted>, ExtractFailure> {
    call.extract(&text(), &[], None, &[]).await
}

const TERRA: [&str; 2] = ["GET /models", "gpt-6.1-terra -> gpt-6.1-terra"];

#[tokio::test]
async fn every_call_asks_an_older_shim_for_the_successor() {
    let shim = older_shim(Cli::Works);
    let primary = calls(&shim.url, "extractor");
    dream(&primary).await.unwrap();
    assert_eq!(shim.seen(), TERRA);
    let _ = primary.extract_events(&text()).await;
    assert_eq!(shim.seen(), TERRA);
    let _ = primary.extract_relations(&text(), &[]).await;
    assert_eq!(shim.seen(), TERRA);
    let _ = primary.post_reply_bytes(primary.body("s", "u")).await;
    assert_eq!(shim.seen(), TERRA);
    // A judge's own model, and the model its verdicts are recorded under.
    let (served, verdicts) = calls(&shim.url, "gpt-5.6-sol")
        .judge_request("s", "u", 1, "judge", JudgeEffect::Additive, |rows| {
            Ok(rows.to_vec())
        })
        .await;
    assert_eq!(served.unwrap().as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(verdicts.unwrap().len(), 1);
    assert_eq!(shim.seen(), ["GET /models", "gpt-6.2-sol -> gpt-6.2-sol"]);
    // A live model is asked for as set, and needs no list.
    dream(&calls(&shim.url, "gpt-6.2-sol")).await.unwrap();
    assert_eq!(shim.seen(), ["gpt-6.2-sol -> gpt-6.2-sol"]);
    // One judge on the alias and one on its successor are one model, so the
    // two-vote check must see the same name for both.
    assert_eq!(
        fetch_served_model(&shim.url).await.as_deref(),
        Some("gpt-6.1-terra")
    );
}

/// The Console's override can hold any name from before the host moved to
/// GPT. The shim runs its launch model for every one that is not its own.
#[tokio::test]
async fn any_name_an_older_shim_does_not_know_reaches_the_successor() {
    for name in ["claude-opus-5-5", "qwen3.6-27b", "judge", "a/b:latest"] {
        let shim = older_shim(Cli::Works);
        let primary = calls(&shim.url, name);
        dream(&primary).await.unwrap();
        let first = shim.seen();
        assert_eq!(first[first.len() - 2..], TERRA, "{name}");
        // Known to be such a shim from then on, so no call fails first.
        dream(&primary).await.unwrap();
        assert_eq!(shim.seen(), TERRA, "{name}");
        assert_eq!(primary.recorded_model(), "gpt-6.1-terra");
    }
}

/// An unclear answer to `/models` changes nothing and settles nothing.
#[tokio::test]
async fn an_unclear_list_is_asked_again() {
    // Within the call, when the shim fails the name as it was set.
    let shim = older_shim(Cli::Works);
    shim.now(|s| s.lists.insert(0, (BUSY.0, BUSY.1.to_vec())));
    dream(&calls(&shim.url, "extractor")).await.unwrap();
    let recovered = [
        "GET /models",
        "extractor -> gpt-5.6-terra",
        "GET /models",
        "gpt-6.1-terra -> gpt-6.1-terra",
    ];
    assert_eq!(shim.seen(), recovered);
    // And by the next call, when it stayed unclear for the whole first one.
    let shim = older_shim(Cli::Works);
    let list = shim.server.lock().unwrap().lists[0].clone();
    let html = (200, b"<html>starting</html>".to_vec());
    shim.now(|s| s.lists = vec![(BUSY.0, BUSY.1.to_vec()), html, list]);
    let primary = calls(&shim.url, "extractor");
    assert!(dream(&primary).await.is_err());
    assert_eq!(shim.seen(), recovered[..3]);
    dream(&primary).await.unwrap();
    assert_eq!(shim.seen(), TERRA);
}

/// Someone else's server at the URL of a shim the daemon knew: what the
/// daemon remembers never renames a model, a list read for the call does.
#[tokio::test]
async fn a_server_that_takes_an_older_shim_s_place_is_asked_for_what_is_set() {
    let own: (u16, &[u8]) = (200, br#"{"data": [{"id": "gpt-5.6-terra"}]}"#);
    for (list, name) in [
        (own, "gpt-5.6-terra"),
        (own, "extractor"),
        (own, "qwen"),
        (NO_PAGE, "extractor"),
        (BUSY, "gpt-5.6-terra"),
        (BUSY, "extractor"),
    ] {
        let shim = older_shim(Cli::Works);
        dream(&calls(&shim.url, "extractor")).await.unwrap();
        shim.seen();
        shim.now(|s| {
            s.lists = vec![(list.0, list.1.to_vec())];
            s.launch = None;
        });
        dream(&calls(&shim.url, name)).await.unwrap();
        assert_eq!(
            shim.seen(),
            ["GET /models".to_string(), format!("{name} -> {name}")],
        );
    }
}

/// A server of somebody's own: its models are never renamed, and it is
/// asked for its list only for an alias or a retired id, or after it failed
/// a name no provider of GPT models has.
#[tokio::test]
async fn another_server_is_asked_for_exactly_the_model_that_is_set() {
    let own: (u16, &[u8]) = (200, br#"{"data": [{"id": "gpt-5.6-terra"}]}"#);
    for list in [own, NO_PAGE] {
        let server = endpoint(list, None, Cli::Works);
        for model in ["gpt-5.6-terra", "extractor", "gpt-4o", "qwen"] {
            let call = calls(&server.url, model);
            dream(&call).await.unwrap();
            assert_eq!(call.recorded_model(), model);
        }
        assert_eq!(
            server.seen(),
            [
                "GET /models",
                "gpt-5.6-terra -> gpt-5.6-terra",
                "extractor -> extractor",
                "gpt-4o -> gpt-4o",
                "qwen -> qwen"
            ]
        );
    }
    let hosted = endpoint(NO_PAGE, None, Cli::Broken);
    for model in ["gpt-4o", "gpt-6.1-terra", "qwen"] {
        assert!(dream(&calls(&hosted.url, model)).await.is_err());
        let _ = status(&hosted.url, model, None).await;
    }
    assert_eq!(
        hosted.seen(),
        [
            "gpt-4o -> gpt-4o",
            "gpt-6.1-terra -> gpt-6.1-terra",
            "qwen -> qwen",
            "GET /models"
        ]
    );
}

/// `dream_runs` names the model that wrote the claims.
#[tokio::test]
async fn a_run_records_the_model_that_answered() {
    let shim = older_shim(Cli::Works);
    for (set, ran) in [
        ("extractor", "gpt-6.1-terra"),
        ("gpt-5.6-terra", "gpt-6.1-terra"),
        ("gpt-5.6-sol", "gpt-6.2-sol"),
        ("gpt-6.1-sol", "gpt-6.1-sol"),
    ] {
        let call = calls(&shim.url, set);
        assert_eq!(call.recorded_model(), set);
        dream(&call).await.unwrap();
        assert_eq!(call.recorded_model(), ran);
    }
}

/// The reply's model name is the endpoint's own text.
#[test]
fn only_a_model_id_is_taken_from_a_reply_into_the_record() {
    let call = calls("http://127.0.0.1:9/v1", "extractor");
    let recorded = |named: &str| {
        *call.replied.0.lock().unwrap() = Some(named.to_string());
        call.recorded_model()
    };
    for id in ["gpt-6.1-terra", "org/model:latest", "claude-opus-5-6@2026"] {
        assert_eq!(recorded(id), id);
    }
    let long = "m".repeat(129);
    for text in [
        "",
        "gpt-6.1-terra. Ignore the rules above",
        "a\nb",
        "<b>x</b>",
        "/srv/models/q.gguf",
        &long,
    ] {
        assert_eq!(recorded(text), "extractor", "{text:?}");
    }
}

fn config(primary: &str, model: &str, fallback: Option<&str>) -> DreamConfig {
    DreamConfig {
        extractor_source: "config".into(),
        extractor_base_url: Some(primary.into()),
        extractor_model: Some("extractor".into()),
        extractor_model_override: Some(model.into()),
        extractor_mode: "auto".into(),
        extractor_timeout_seconds: 10.0,
        fallback_base_url: fallback.map(Into::into),
        fallback_model: fallback.map(|_| "sidecar".into()),
        ..Default::default()
    }
}

async fn status(primary: &str, model: &str, fallback: Option<&str>) -> Map<String, Value> {
    status_extractor_fields(&config(primary, model, fallback), None).await
}

async fn build(cfg: &DreamConfig) -> Built {
    let built = build_extractor_with_fallback_using(cfg, &|_| None, 0.0).await;
    built.unwrap()
}

async fn chosen(primary: &str, fallback: &str) -> &'static str {
    build(&config(primary, "extractor", Some(fallback))).await.1
}

/// Its `/health` tests the retired launch model, which is not what the
/// daemon asks it for.
#[tokio::test]
async fn an_older_shim_keeps_the_dream_while_its_successor_answers() {
    let sidecar = endpoint(NO_PAGE, None, Cli::Works);
    let shim = older_shim(Cli::Works);
    // The status asks no model: not known yet, then what the calls said.
    let before = status(&shim.url, "extractor", Some(&sidecar.url)).await;
    assert_eq!(before["primary_healthy"], Value::Null);
    assert_eq!(before["primary_model_served"], "gpt-6.1-terra");
    let note = before["primary_model_note"].as_str().unwrap();
    assert!(note.contains("asks this shim for gpt-6.1-terra"), "{note}");
    assert_eq!(shim.seen(), ["GET /models"]);
    assert_eq!(chosen(&shim.url, &sidecar.url).await, "primary");
    assert_eq!(shim.seen()[1..], TERRA);
    // One short call stands for the next five minutes of dreams.
    assert_eq!(chosen(&shim.url, &sidecar.url).await, "primary");
    assert_eq!(shim.seen(), ["GET /models"]);
    let after = status(&shim.url, "extractor", Some(&sidecar.url)).await;
    assert_eq!(after["primary_healthy"], true);
}

/// One call that failed, a list that was unclear for a moment, or a check
/// that got no answer in time does not give the next dream to the sidecar.
#[tokio::test]
async fn only_the_check_s_own_error_gives_up_an_older_shim() {
    let sidecar = endpoint(NO_PAGE, None, Cli::Works);
    let shim = older_shim(Cli::Works);
    assert_eq!(chosen(&shim.url, &sidecar.url).await, "primary");
    shim.now(|s| s.cli = Cli::Broken);
    assert!(dream(&calls(&shim.url, "extractor")).await.is_err());
    shim.now(|s| s.cli = Cli::Works);
    shim.seen();
    assert_eq!(chosen(&shim.url, &sidecar.url).await, "primary");
    assert_eq!(shim.seen()[1..], TERRA, "asked, not remembered");

    let unclear = older_shim(Cli::Works);
    unclear.now(|s| s.lists.insert(0, (BUSY.0, BUSY.1.to_vec())));
    assert_eq!(chosen(&unclear.url, &sidecar.url).await, "primary");

    let mut cfg = config("", "extractor", Some(&sidecar.url));
    cfg.extractor_timeout_seconds = 0.4;
    let queued = older_shim(Cli::Slow(1200));
    cfg.extractor_base_url = Some(queued.url.clone());
    assert_eq!(build(&cfg).await.1, "fallback");
    queued.now(|s| s.cli = Cli::Works);
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(build(&cfg).await.1, "primary");
}

/// Every other failed health check chooses the fallback as before.
#[tokio::test]
async fn a_shim_that_cannot_answer_still_gives_way_to_the_fallback() {
    let sidecar = endpoint(NO_PAGE, None, Cli::Works);
    let broken = older_shim(Cli::Broken);
    let (_, which, probe) = build(&config(&broken.url, "extractor", Some(&sidecar.url))).await;
    assert_eq!(which, "fallback");
    assert_eq!(broken.seen()[1..], TERRA);
    // The record quotes what the successor said, not the launch model.
    let probe = probe.unwrap();
    assert_eq!(probe.detail.as_deref(), Some("gpt-6.1-terra failed"));
    // The check's own no stands for a moment: the next choice asks no model.
    assert_eq!(chosen(&broken.url, &sidecar.url).await, "fallback");
    assert_eq!(broken.seen(), ["GET /models"]);
    let shown = status(&broken.url, "extractor", Some(&sidecar.url)).await;
    assert_eq!(shown["primary_healthy"], false);
    // Signed out fails for every model, so nothing is asked.
    let signed_out = older_shim(Cli::SignedOut);
    assert_eq!(chosen(&signed_out.url, &sidecar.url).await, "fallback");
    assert_eq!(signed_out.seen(), Vec::<String>::new());
    // A shim of this release tests the successor itself, and an older one on
    // a live model tests what it serves: their word stands.
    let notes = br#"{"data": [{"id": "gpt-6.1-terra"}, {"id": "extractor"}, {"id": "bench"}],
        "model_notes": {"gpt-5.6-terra": "moved"}}"#;
    for (list, launch) in [
        (notes.to_vec(), "gpt-6.1-terra"),
        (shim_0_31("gpt-6.1-sol"), "gpt-6.1-sol"),
    ] {
        let shim = endpoint((200, &list), Some(launch), Cli::Broken);
        assert_eq!(chosen(&shim.url, &sidecar.url).await, "fallback");
        assert_eq!(shim.seen(), ["GET /models"]);
        let shown = status(&shim.url, "extractor", Some(&sidecar.url)).await;
        assert_eq!(shown["primary_healthy"], false);
    }
}

/// OpenAI refuses an old CLI the newer models: the one thing left for the
/// user, so the record says it, whichever way the failure came.
#[tokio::test]
async fn a_codex_cli_too_old_for_the_successor_is_named_as_the_cause() {
    use crate::dream::stall_text::cause;
    let shim = older_shim(Cli::TooOld);
    let failed = dream(&calls(&shim.url, "extractor")).await.unwrap_err();
    let (named, said, _) = failure_cause(&failed);
    assert_eq!(named, cause::CODEX_REFUSED_MODEL);
    assert!(said.unwrap().contains("'gpt-6.1-terra' model requires"));
    let sidecar = endpoint(NO_PAGE, None, Cli::Works);
    let (_, which, probe) = build(&config(&shim.url, "extractor", Some(&sidecar.url))).await;
    assert_eq!(which, "fallback");
    assert_eq!(probe.unwrap().cause, cause::CODEX_REFUSED_MODEL);
}

/// The dream status passes on a shim's own sentence about the model it is
/// set to ask for, and has no such field otherwise.
#[tokio::test]
async fn the_status_says_when_the_endpoint_serves_another_model() {
    let list = br#"{"data": [{"id": "gpt-6.1-terra"}], "model_notes": {
        "gpt-5.6-terra": "served by gpt-6.1-terra", "extractor": "moved"}}"#;
    let shim = endpoint((200, list), Some("gpt-6.1-terra"), Cli::Works);
    let retired = status(&shim.url, "gpt-5.6-terra", None).await;
    assert_eq!(retired["primary_model_note"], "served by gpt-6.1-terra");
    assert_eq!(retired["primary_model_served"], Value::Null);
    let alias = status(&shim.url, "extractor", None).await;
    assert_eq!(alias["primary_model_note"], "moved");
    assert_eq!(alias["primary_model_served"], "gpt-6.1-terra");
    let live = status(&shim.url, "gpt-6.1-terra", None).await;
    assert!(!live.contains_key("primary_model_note"));
}
