use super::*;
use crate::{
    board::{Board, Options, adapter::Adapter, adapter::Config, host::Detected},
    credentials::CredentialProvider,
    lifecycle::{self, Runtime, SessionIdentity},
};
use proxy_for_tests::{BANK, ELSEWHERE, Server, ask, test_of};
pub(crate) use proxy_for_tests::{reaches_the_bank, wait};
use serde_json::json;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::Arc,
    time::Duration,
};

#[path = "../../shared/loopback_cases.rs"]
mod loopback_cases;
#[path = "../../shared/proxy_for_tests.rs"]
mod proxy_for_tests;

fn provider() -> CredentialProvider {
    CredentialProvider::new(Some("fixture-token".into()), None).unwrap()
}
fn runtime(url: String) -> Arc<Runtime> {
    Arc::new(Runtime {
        url,
        provider: provider(),
        session: SessionIdentity::new(None, None),
        health: Some(json!({"status": "ok"})),
        instructions_note: String::new(),
        cache: None,
    })
}

#[test]
fn the_start_up_health_check() {
    reaches_the_bank(|url| {
        let health = wait(lifecycle::probe_health(&url, Duration::from_secs(5)));
        assert_eq!(health.unwrap()["status"], "ok");
    });
}
#[test]
fn a_session_episode() {
    reaches_the_bank(|url| {
        let body = json!({"session_key": "one"});
        wait(lifecycle::post_episode(
            &url,
            &provider(),
            "/api/episode/end",
            &body,
        ));
    });
}
#[test]
fn a_memory_call() {
    reaches_the_bank(|url| {
        let _ = wait(crate::upstream::Upstream::new(runtime(url)).instructions());
    });
}
#[test]
fn the_board_check_at_start() {
    reaches_the_bank(|url| {
        wait(async {
            let runtime = runtime(url);
            let mut options = Options::from_lookup(&runtime, false, |_| None);
            options.timing.probe = Duration::from_secs(5);
            Board::attach_options(runtime, options).await.close().await;
        });
    });
}
#[test]
fn the_board_registration() {
    reaches_the_bank(|url| {
        let _ = wait(Adapter::enter(Config {
            url,
            provider: provider(),
            state: None,
            digest: None,
            label: "fixture".into(),
            project: String::new(),
            task: String::new(),
            episode: "one".into(),
            codex: false,
            wake: false,
            ring: false,
            parent: None,
            initial_snapshot: None,
            legacy_state: None,
            host: Detected::None,
            bindings: None,
            attachment: None,
            stand_down: false,
            executor: None,
        }));
    });
}

#[test]
fn the_daemons_rule_and_this_one_know_the_same_loopback_addresses() {
    for (url, here) in loopback_cases::CASES {
        let dialled = reqwest::Url::parse(url).unwrap();
        assert_eq!(is_loopback(dialled.as_str()), here, "{url}");
    }
}

/// Every way to write a loopback address, under every way to name a proxy.
#[test]
fn a_loopback_address_is_never_asked_for_through_a_proxy() {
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
            for host in [
                "127.0.0.1",
                "localhost",
                "LOCALHOST",
                "127.0.0.2",
                "127.1",
                "[::1]",
                "[::ffff:127.0.0.1]",
            ] {
                for scheme in ["http", "https"] {
                    let url = format!("{scheme}://{host}:9/health");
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
fn an_environment_without_a_proxy_for_the_address_asks_directly() {
    let request = |_: &str| {};
    if std::env::var(BANK).is_ok() {
        for url in [ELSEWHERE, "http://127.0.0.1:8765"] {
            assert!(!proxied(url), "{url}");
        }
        return;
    }
    let proxy = "http://127.0.0.1:9";
    let settings: &[&[(&str, &str)]] = &[
        &[],
        &[("HTTPS_PROXY", proxy)],
        &[("HTTP_PROXY", proxy), ("NO_PROXY", "192.0.2.0/24")],
        &[("HTTP_PROXY", proxy), ("NO_PROXY", "192.0.2.1")],
    ];
    for variables in settings {
        ask(test_of(&request), "none", variables);
    }
}

/// The proxy's address keeps its user part, per scheme; and one that is no
/// address fails the request instead of skipping the proxy.
#[test]
fn a_proxy_address_is_used_as_it_is_written() {
    let request = |_: &str| {};
    if let Ok(case) = std::env::var(BANK) {
        let asked = wait(async {
            let client = builder().timeout(Duration::from_secs(5)).build();
            client.unwrap().get(ELSEWHERE).send().await
        });
        assert_eq!(asked.is_ok(), case == "user part", "{asked:?}");
        return;
    }
    let test = test_of(&request);
    // `*` excludes every name but no IP address, so the proxy is still asked.
    for excluded in ["example.com", "*"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let proxy = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                request.push(byte[0]);
            }
            let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
            String::from_utf8(request).unwrap()
        });
        let http = format!("http://us%3Aer:p%40ss@{address}");
        ask(
            test,
            "user part",
            &[
                ("HTTP_PROXY", &http),
                ("HTTPS_PROXY", "http://other:one@127.0.0.1:9"),
                ("NO_PROXY", excluded),
            ],
        );
        // us:er:p@ss
        let seen = proxy.join().unwrap().to_lowercase();
        assert!(
            seen.contains("\r\nproxy-authorization: basic dxm6zxi6cebzcw==\r\n"),
            "{excluded}: {seen}"
        );
    }
    ask(
        test,
        "mistyped",
        &[("HTTP_PROXY", "http://10.0.0.300:3128")],
    );
}

/// A bank on loopback may redirect its health check on loopback only; a
/// check that ended elsewhere would call healthy a bank whose every call
/// fails. `cli::hook_http` has the same rule and its own test.
#[test]
fn a_loopback_banks_health_check_stays_on_this_computer() {
    let request = |_: &str| {};
    if let Ok(bank) = std::env::var(BANK) {
        let health = wait(lifecycle::probe_health(&bank, Duration::from_secs(5)));
        assert_eq!(health.is_some(), !bank.ends_with("/away"), "{health:?}");
        return;
    }
    let to = |target: &str| {
        Server::start(format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}/health\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{{\"status\":\"ok\"}}"
        ))
    };
    let other = Server::healthy();
    let test = test_of(&request);
    let near = to(&other.url);
    ask(test, &near.url, &[("HTTP_PROXY", &other.url)]);
    assert_eq!(other.asked(), ["get /health http/1.1"]);
    let away = to(ELSEWHERE);
    ask(
        test,
        &format!("{}/away", away.url),
        &[("HTTP_PROXY", &other.url)],
    );
    assert_eq!(other.asked().len(), 1, "{:?}", other.asked());
}
