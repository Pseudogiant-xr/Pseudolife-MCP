use super::*;
use crate::{
    config::DreamConfig,
    dream::extractor::{self, Compat, JudgeEffect},
    release_check::ReleaseCheck,
};
use proxy_for_tests::{BANK, ELSEWHERE, Server, ask, reaches_the_bank, test_of, wait};
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[path = "../../shared/loopback_cases.rs"]
mod loopback_cases;
#[path = "../../shared/proxy_for_tests.rs"]
mod proxy_for_tests;

fn model(server: &str, key: Option<&str>) -> Compat {
    let base = format!("{server}/v1");
    Compat::new(&base, "m", key.map(Into::into), 64, 5.0, None)
}

/// A dream's settings from the config file, with `server` as the primary and
/// as the fallback.
fn dreams_on(server: &str, mode: &str) -> DreamConfig {
    let base = Some(format!("{server}/v1"));
    DreamConfig {
        enabled: true,
        extractor_source: "config".into(),
        extractor_mode: mode.into(),
        extractor_base_url: base.clone(),
        extractor_model: Some("extractor".into()),
        fallback_base_url: base,
        fallback_model: Some("f".into()),
        ..DreamConfig::default()
    }
}

/// One dream's question to the extractor that `mode` chooses.
async fn extracts(server: String, mode: &str) {
    let cfg = dreams_on(&server, mode);
    let built = extractor::build_extractor_with_fallback(&cfg).await;
    let (chosen, which, _) = built.unwrap();
    assert_eq!(which, if mode == "fallback" { mode } else { "primary" });
    let notes = ["The ledger is blue".to_string()];
    let taken = chosen.extract(&notes, &[], None, &[]).await;
    assert!(taken.is_ok(), "{taken:?}");
}

#[test]
fn a_dreams_extraction() {
    reaches_the_bank(|server| wait(extracts(server, "auto")));
}
#[test]
fn a_dreams_extraction_by_the_fallback() {
    reaches_the_bank(|server| wait(extracts(server, "fallback")));
}
#[test]
fn a_judges_question() {
    reaches_the_bank(|server| {
        let judge = model(&server, Some("fixture"));
        let effect = JudgeEffect::Additive;
        let read = |_: &[serde_json::Value]| Ok(Vec::<()>::new());
        let (answered, _) = wait(judge.judge_request("s", "u", 1, "judge", effect, read));
        assert!(answered.is_some(), "no reply");
    });
}
#[test]
fn a_question_of_the_multi_hop_recall() {
    reaches_the_bank(|server| {
        let reply = wait(model(&server, None).post_reply_bytes("{}".into()));
        assert!(reply.is_some());
    });
}
#[test]
fn the_list_of_models() {
    reaches_the_bank(|server| {
        let first = wait(model(&server, None).served_model());
        assert_eq!(first.as_deref(), Some("m"));
    });
}
#[test]
fn the_check_of_a_model_server() {
    reaches_the_bank(|server| {
        for key in [None, Some("fixture")] {
            let base = format!("{server}/v1");
            let fault = wait(extractor::probe_endpoint_cause(&base, 5.0, key, &[]));
            assert!(fault.is_none(), "{fault:?}");
        }
    });
}
#[test]
fn the_check_that_doctor_asks_for() {
    reaches_the_bank(|server| {
        let found = wait(extractor::check::check(&dreams_on(&server, "auto"), false));
        assert_eq!(found["state"], "answers", "{found}");
    });
}
#[test]
fn the_dream_status() {
    reaches_the_bank(|server| {
        let cfg = dreams_on(&server, "auto");
        let status = wait(extractor::status_extractor_fields(&cfg, None));
        assert_eq!(status["primary_healthy"], json!(true), "{status:?}");
        assert_eq!(status["primary_model_served"], json!("m"), "{status:?}");
    });
}

/// Every way to name a proxy, and every address on this computer that a
/// model server has: only the request to another computer arrives there.
#[test]
fn a_model_server_on_this_computer_is_never_asked_for_through_a_proxy() {
    let request = |_: &str| {};
    if std::env::var(BANK).is_ok() {
        let get = |url: String| async move {
            let client = builder().timeout(Duration::from_secs(5)).build();
            client.unwrap().get(url).send().await.is_ok()
        };
        // Whether something listens there does not matter here. All at once,
        // because Windows takes two seconds to refuse a connection.
        wait(async {
            let mut asked = tokio::task::JoinSet::new();
            let ways = ["127.0.0.1", "localhost", "[::1]"].into_iter().chain(HERE);
            for host in ways {
                for scheme in ["http", "https"] {
                    let url = format!("{scheme}://{host}:9/v1/models");
                    assert!(!proxied(&url), "{url}");
                    asked.spawn(get(url));
                }
            }
            asked.join_all().await;
        });
        assert!(proxied(ELSEWHERE));
        let elsewhere = wait(get(ELSEWHERE.to_owned()));
        assert!(elsewhere, "the proxy did not answer for elsewhere");
        return;
    }
    let proxy = Server::healthy();
    let url = &*proxy.url;
    let settings: &[&[(&str, &str)]] = &[
        &[("HTTP_PROXY", url), ("HTTPS_PROXY", url)],
        &[("http_proxy", url), ("https_proxy", url)],
        &[("ALL_PROXY", url)],
        &[("all_proxy", url)],
        &[("ALL_PROXY", url), ("NO_PROXY", "")],
        &[("ALL_PROXY", url), ("no_proxy", "")],
        &[("ALL_PROXY", url), ("NO_PROXY", "example.com,10.0.0.0/8")],
    ];
    for (index, variables) in settings.iter().enumerate() {
        ask(test_of(&request), "every form", variables);
        let asked = proxy.asked();
        assert_eq!(asked.len(), index + 1, "{variables:?}: {asked:?}");
        assert_eq!(asked[index], format!("get {ELSEWHERE}/ http/1.1"));
    }
}

#[test]
fn only_our_own_names_and_loopback_are_this_computer() {
    let here = |url: &str| on_this_computer(&Url::parse(url).unwrap());
    for (url, want) in loopback_cases::CASES {
        assert_eq!(here(url), want, "{url}");
    }
    for url in [
        "http://host.docker.internal:8082/v1",
        "http://HOST.docker.internal:1234/v1",
        "http://pseudolife-extractor:8081/v1",
    ] {
        assert!(here(url), "{url}");
    }
    for url in [
        "http://host.docker.internal.example.com:8082/v1",
        "http://gateway.docker.internal:8082/v1",
        "http://pseudolife-extractor.example.com:8081/v1",
        "http://my-pseudolife-extractor:8081/v1",
        "http://ollama:11434/v1",
    ] {
        assert!(!here(url), "{url}");
    }
}

/// A check follows a redirect as before, and each step goes the way of the
/// address it names.
#[test]
fn a_redirected_check_goes_by_each_address() {
    let request = |_: &str| {};
    if let Ok(server) = std::env::var(BANK) {
        let fault = wait(extractor::probe_endpoint_cause(&server, 5.0, None, &[]));
        assert!(fault.is_none(), "{fault:?}");
        return;
    }
    let to = |target: &str| {
        Server::start(format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}/health\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ))
    };
    let test = test_of(&request);
    // From this computer to another one.
    let (here, proxy) = (to(ELSEWHERE), Server::healthy());
    ask(test, &here.url, &[("ALL_PROXY", &proxy.url)]);
    assert_eq!(here.asked(), ["get /health http/1.1"]);
    assert_eq!(proxy.asked(), [format!("get {ELSEWHERE}/health http/1.1")]);
    // And back: the proxy hands out the redirect only.
    let here = Server::healthy();
    let proxy = to(&here.url);
    ask(test, ELSEWHERE, &[("ALL_PROXY", &proxy.url)]);
    assert_eq!(here.asked(), ["get /health http/1.1"]);
    assert_eq!(proxy.asked().len(), 1, "{:?}", proxy.asked());
}

/// Whether a fallback's name resolves is asked of this computer, unless the
/// proxy is the one to look it up: the same decision as the dream's.
#[test]
fn a_fallbacks_name_is_judged_unless_a_proxy_looks_it_up() {
    let request = |_: &str| {};
    let nowhere = "http://dream-fallback.invalid:8081/v1";
    if let Ok(case) = std::env::var(BANK) {
        let resolves = wait(extractor::url_resolves(nowhere));
        assert_eq!(resolves, case == "through the proxy");
        return;
    }
    let (test, proxy) = (test_of(&request), "http://127.0.0.1:9");
    ask(test, "through the proxy", &[("HTTP_PROXY", proxy)]);
    let excluded = [("HTTP_PROXY", proxy), ("NO_PROXY", "invalid")];
    ask(test, "directly", &excluded);
    ask(test, "directly", &[]);
}

/// The check for a new release is a question to another computer.
#[test]
fn the_release_check_keeps_the_proxy() {
    let request = |_: &str| {};
    if std::env::var(BANK).is_ok() {
        return wait(async {
            let (_stop, stopped) = tokio::sync::watch::channel(false);
            let check = Arc::new(ReleaseCheck::default());
            let run = check.start(true, None, 3600.0, stopped).unwrap();
            while check.snapshot().failed_at == 0.0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            run.abort();
        });
    }
    // The proxy refuses the tunnel, so nothing leaves this computer.
    let refusal = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let proxy = Server::start(refusal.into());
    ask(
        test_of(&request),
        "a release",
        &[("HTTPS_PROXY", &proxy.url)],
    );
    assert_eq!(proxy.asked(), ["connect api.github.com:443 http/1.1"]);
}
