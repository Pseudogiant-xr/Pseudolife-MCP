//! The daemon against Codex shims of earlier releases, after OpenAI refuses
//! the retired models: a fake that lists, resolves names and answers
//! `/health` as the 0.31.0 shims do, and logs what it was asked.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::*;
use crate::dream::served::shim_0_31;

#[derive(Clone, Copy, PartialEq)]
enum Cli {
    /// Answers every model but the retired ones.
    Works,
    /// Fails for every model.
    Broken,
    SignedOut,
}

struct Endpoint {
    url: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl Endpoint {
    /// The requests since the last look: `GET <path>`, or the model a
    /// completion asked the endpoint for and the one its CLI ran.
    fn seen(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap())
    }
}

/// `models` is the `/models` answer (`None`: 404). `launch` makes it a shim:
/// a name outside its family runs that model. Without one the endpoint
/// serves whatever it is asked for.
fn endpoint(models: Option<Vec<u8>>, launch: Option<&'static str>, cli: Cli) -> Endpoint {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let (line, body) = request(&mut stream);
            let runs = |model: &str| match launch {
                Some(launch) if !model.starts_with("gpt-") => launch.to_string(),
                _ => model.to_string(),
            };
            let works = |model: &str| match launch {
                Some(_) => cli == Cli::Works && !["gpt-5.6-terra", "gpt-5.6-sol"].contains(&model),
                None => cli == Cli::Works,
            };
            let (status, answer) = if line.starts_with("GET /v1/models") {
                seen.lock().unwrap().push("GET /models".into());
                match &models {
                    Some(list) => (200, list.clone()),
                    None => (404, b"{}".to_vec()),
                }
            } else if line.starts_with("GET /health") {
                match cli {
                    Cli::SignedOut => (
                        503,
                        json!({"status": "login_required", "provider": "codex"})
                            .to_string()
                            .into_bytes(),
                    ),
                    _ if works(launch.unwrap_or("own")) => (200, br#"{"status": "ok"}"#.to_vec()),
                    _ => (503, br#"{"status": "cli_error"}"#.to_vec()),
                }
            } else if line.is_empty() {
                continue;
            } else {
                let asked: Value = serde_json::from_slice(&body).unwrap();
                let asked = asked["model"].as_str().unwrap().to_string();
                let ran = runs(&asked);
                seen.lock().unwrap().push(format!("{asked} -> {ran}"));
                if works(&ran) {
                    let content = r#"{"claims": [], "verdicts": [{"n": 1}]}"#;
                    let reply = json!({"model": ran,
                        "choices": [{"message": {"content": content}}]});
                    (200, reply.to_string().into_bytes())
                } else {
                    (500, br#"{"error": "model is not supported"}"#.to_vec())
                }
            };
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                answer.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&answer);
        }
    });
    Endpoint { url, log }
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
    endpoint(Some(shim_0_31("gpt-5.6-terra")), Some("gpt-5.6-terra"), cli)
}

fn calls(url: &str, model: &str) -> Compat {
    Compat::new(url, model, None, 64, 10.0, None)
}

fn text() -> Vec<String> {
    vec!["Ada moved the controller to port 8100.".to_string()]
}

#[tokio::test]
async fn every_call_asks_an_older_shim_for_the_successor() {
    let shim = older_shim(Cli::Works);
    let primary = calls(&shim.url, "extractor");
    primary.extract(&text(), &[], None, &[]).await.unwrap();
    assert_eq!(
        shim.seen(),
        ["GET /models", "gpt-6.1-terra -> gpt-6.1-terra"]
    );
    // The list is read once for all of them.
    let _ = primary.extract_events(&text()).await;
    let _ = primary.extract_relations(&text(), &[]).await;
    let _ = primary.post_reply_bytes(primary.body("s", "u")).await;
    assert_eq!(shim.seen(), ["gpt-6.1-terra -> gpt-6.1-terra"; 3]);
    // A judge's own model, and the model its verdicts are recorded under.
    let (served, verdicts) = calls(&shim.url, "gpt-5.6-sol")
        .judge_request("s", "u", 1, "judge", JudgeEffect::Additive, |rows| {
            Ok(rows.to_vec())
        })
        .await;
    assert_eq!(served.unwrap().as_deref(), Some("gpt-6.2-sol"));
    assert_eq!(verdicts.unwrap().len(), 1);
    // A live model is asked for as set.
    let live = calls(&shim.url, "gpt-6.2-sol");
    live.extract(&text(), &[], None, &[]).await.unwrap();
    assert_eq!(shim.seen(), ["gpt-6.2-sol -> gpt-6.2-sol"; 2]);
    // One judge on the alias and one on its successor are one model, so the
    // two-vote check must see the same name for both.
    assert_eq!(
        fetch_served_model(&shim.url).await.as_deref(),
        Some("gpt-6.1-terra")
    );
}

/// The Console's override can still name a Claude model from before the
/// host moved to GPT: the shim runs its launch model for it.
#[tokio::test]
async fn a_claude_name_an_older_codex_shim_answers_is_asked_again_as_the_successor() {
    let shim = older_shim(Cli::Works);
    let primary = calls(&shim.url, "claude-opus-5-5");
    primary.extract(&text(), &[], None, &[]).await.unwrap();
    assert_eq!(
        shim.seen(),
        [
            "claude-opus-5-5 -> gpt-5.6-terra",
            "GET /models",
            "gpt-6.1-terra -> gpt-6.1-terra"
        ]
    );
    // Known from then on, so the next call does not fail first.
    primary.extract(&text(), &[], None, &[]).await.unwrap();
    assert_eq!(shim.seen(), ["gpt-6.1-terra -> gpt-6.1-terra"]);
}

/// A server of somebody's own: its models are never renamed, and one that
/// is not asked for an alias or a retired id is not asked for its list.
#[tokio::test]
async fn another_server_is_asked_for_exactly_the_model_that_is_set() {
    let own = br#"{"data": [{"id": "gpt-5.6-terra"}]}"#.to_vec();
    for models in [Some(own), None] {
        let server = endpoint(models, None, Cli::Works);
        for model in ["gpt-5.6-terra", "extractor", "gpt-4o"] {
            let call = calls(&server.url, model);
            call.extract(&text(), &[], None, &[]).await.unwrap();
        }
        assert_eq!(
            server.seen(),
            [
                "GET /models",
                "gpt-5.6-terra -> gpt-5.6-terra",
                "extractor -> extractor",
                "gpt-4o -> gpt-4o"
            ]
        );
    }
    let hosted = endpoint(None, None, Cli::Broken);
    for model in ["gpt-4o", "gpt-6.1-terra"] {
        let call = calls(&hosted.url, model);
        assert!(call.extract(&text(), &[], None, &[]).await.is_err());
        let _ = status(&hosted.url, model, None).await;
    }
    assert_eq!(
        hosted.seen(),
        ["gpt-4o -> gpt-4o", "gpt-6.1-terra -> gpt-6.1-terra"]
    );
}

fn config(primary: &str, model: &str, fallback: Option<&str>) -> DreamConfig {
    DreamConfig {
        extractor_source: "config".into(),
        extractor_base_url: Some(primary.into()),
        extractor_model: Some("extractor".into()),
        extractor_model_override: Some(model.into()),
        extractor_mode: "auto".into(),
        fallback_base_url: fallback.map(Into::into),
        fallback_model: fallback.map(|_| "sidecar".into()),
        ..Default::default()
    }
}

async fn status(primary: &str, model: &str, fallback: Option<&str>) -> Map<String, Value> {
    status_extractor_fields(&config(primary, model, fallback), None).await
}

async fn chosen(primary: &str, fallback: &str) -> &'static str {
    let cfg = config(primary, "extractor", Some(fallback));
    let built = build_extractor_with_fallback_using(&cfg, &|_| None, 0.0).await;
    built.unwrap().1
}

/// Its `/health` tests the retired launch model, which is not what the
/// daemon asks it for.
#[tokio::test]
async fn an_older_shim_keeps_the_dream_while_its_successor_answers() {
    let sidecar = endpoint(None, None, Cli::Works);
    let shim = older_shim(Cli::Works);
    // The status asks no model: not known yet, then what the calls said.
    let before = status(&shim.url, "extractor", Some(&sidecar.url)).await;
    assert_eq!(before["primary_healthy"], Value::Null);
    assert_eq!(before["primary_model_served"], "gpt-6.1-terra");
    let note = before["primary_model_note"].as_str().unwrap();
    assert!(note.contains("asks this shim for gpt-6.1-terra"), "{note}");
    assert_eq!(shim.seen(), ["GET /models"]);
    assert_eq!(chosen(&shim.url, &sidecar.url).await, "primary");
    assert_eq!(shim.seen(), ["gpt-6.1-terra -> gpt-6.1-terra"]);
    // One short call stands for the next five minutes of dreams.
    assert_eq!(chosen(&shim.url, &sidecar.url).await, "primary");
    assert_eq!(shim.seen(), Vec::<String>::new());
    let after = status(&shim.url, "extractor", Some(&sidecar.url)).await;
    assert_eq!(after["primary_healthy"], true);
}

/// Every other failed health check chooses the fallback as before.
#[tokio::test]
async fn a_shim_that_cannot_answer_still_gives_way_to_the_fallback() {
    let sidecar = endpoint(None, None, Cli::Works);
    let broken = older_shim(Cli::Broken);
    assert_eq!(chosen(&broken.url, &sidecar.url).await, "fallback");
    assert_eq!(
        broken.seen(),
        ["GET /models", "gpt-6.1-terra -> gpt-6.1-terra"]
    );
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
        let shim = endpoint(Some(list), Some(launch), Cli::Broken);
        assert_eq!(chosen(&shim.url, &sidecar.url).await, "fallback");
        assert_eq!(shim.seen(), ["GET /models"]);
        let shown = status(&shim.url, "extractor", Some(&sidecar.url)).await;
        assert_eq!(shown["primary_healthy"], false);
    }
}

/// The dream status passes on a shim's own sentence about the model it is
/// set to ask for, and has no such field otherwise.
#[tokio::test]
async fn the_status_says_when_the_endpoint_serves_another_model() {
    let list = br#"{"data": [{"id": "gpt-6.1-terra"}], "model_notes": {
        "gpt-5.6-terra": "served by gpt-6.1-terra", "extractor": "moved"}}"#;
    let shim = endpoint(Some(list.to_vec()), Some("gpt-6.1-terra"), Cli::Works);
    let retired = status(&shim.url, "gpt-5.6-terra", None).await;
    assert_eq!(retired["primary_model_note"], "served by gpt-6.1-terra");
    assert_eq!(retired["primary_model_served"], Value::Null);
    let alias = status(&shim.url, "extractor", None).await;
    assert_eq!(alias["primary_model_note"], "moved");
    assert_eq!(alias["primary_model_served"], "gpt-6.1-terra");
    let live = status(&shim.url, "gpt-6.1-terra", None).await;
    assert!(!live.contains_key("primary_model_note"));
}
