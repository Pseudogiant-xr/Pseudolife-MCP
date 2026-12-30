use super::*;
use crate::{
    board::{Board, Options, adapter::Adapter, adapter::Config, host::Detected},
    credentials::CredentialProvider,
    lifecycle::{self, Runtime, SessionIdentity},
};
use serde_json::json;
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const VARIABLES: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];
/// Set in a test's child process: the bank it asks.
const BANK: &str = "PSEUDOLIFE_TEST_ASKED_BANK";
/// Another computer's address (TEST-NET-1). Nothing leaves this one: the
/// proxy answers.
const ELSEWHERE: &str = "http://192.0.2.1:8765";

/// An HTTP server on loopback that records each request line and gives every
/// request the same answer.
struct Server {
    url: String,
    asked: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Server {
    fn start(answer: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (log, stopping) = (asked.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::Acquire) {
                    return;
                }
                let mut stream = stream.unwrap();
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    request.push(byte[0]);
                }
                let request = String::from_utf8_lossy(&request).to_lowercase();
                if request.is_empty() {
                    continue;
                }
                log.lock()
                    .unwrap()
                    .push(request.lines().next().unwrap_or_default().to_owned());
                let length = request
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |length| length.parse().unwrap());
                let _ = stream.read_exact(&mut vec![0; length]);
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        Self {
            url,
            asked,
            stop,
            thread: Some(thread),
        }
    }
    fn healthy() -> Self {
        let body = r#"{"status":"ok","ready":true,"entries":[]}"#;
        Self::start(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: one\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    }
    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = std::net::TcpStream::connect(self.url.trim_start_matches("http://"));
        let _ = self.thread.take().unwrap().join();
    }
}

/// The path of the test that `request`, a closure written in it, belongs to.
fn test_of<F>(_request: &F) -> &'static str {
    let path = std::any::type_name::<F>();
    path.split_once("::")
        .unwrap()
        .1
        .trim_end_matches("::{{closure}}")
}

/// Runs the calling test again in a process of its own with these proxy
/// variables, to ask `bank`.
fn ask(test: &str, bank: &str, variables: &[(&str, &str)]) {
    let mut child = Command::new(std::env::current_exe().unwrap());
    for name in VARIABLES {
        child.env_remove(name);
    }
    let output = child
        .args(["--exact", test])
        .env(BANK, bank)
        .envs(variables.iter().copied())
        .output()
        .unwrap();
    let told = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && told.contains("1 passed"),
        "{test}: {told}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// `request` asks a bank for something the way one of our programs does.
/// With a proxy in the environment it reaches a bank on loopback directly,
/// and one elsewhere through the proxy. The variables are set only on a
/// child process, which runs the calling test again.
pub(crate) fn reaches_the_bank<F: Fn(String)>(request: F) {
    if let Ok(bank) = std::env::var(BANK) {
        return request(bank);
    }
    let test = test_of(&request);
    let (bank, proxy) = (Server::healthy(), Server::healthy());
    let variables = VARIABLES[..6].iter().map(|name| (*name, &*proxy.url));
    let variables: Vec<_> = variables.collect();
    ask(test, &bank.url, &variables);
    assert_eq!(proxy.asked(), [""; 0], "asked the proxy for a bank here");
    assert!(!bank.asked().is_empty(), "the bank was not asked");
    let here = bank.asked().len();
    ask(test, ELSEWHERE, &variables);
    let through = proxy.asked();
    assert!(
        !through.is_empty(),
        "a bank elsewhere: not through the proxy"
    );
    for line in through {
        assert!(line.contains(&format!(" {ELSEWHERE}/")), "{line}");
    }
    assert_eq!(bank.asked().len(), here);
}

/// Runs `future` as a program's main thread does.
pub(crate) fn wait<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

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

/// Every way to write a loopback address, under every way to name a proxy.
#[test]
fn a_loopback_address_is_never_asked_for_through_a_proxy() {
    let request = |_: &str| {};
    if std::env::var(BANK).is_ok() {
        let get = |url: &str| {
            wait(async {
                let client = builder().timeout(Duration::from_millis(500)).build();
                client.unwrap().get(url).send().await.is_ok()
            })
        };
        for host in [
            "127.0.0.1",
            "localhost",
            "LOCALHOST",
            "127.0.0.2",
            "127.1",
            "[::1]",
            "[::ffff:127.0.0.1]",
        ] {
            // Whether something listens there does not matter here.
            for scheme in ["http", "https"] {
                let url = format!("{scheme}://{host}:9/health");
                assert!(!proxied(&url), "{url}");
                get(&url);
            }
        }
        assert!(proxied(ELSEWHERE));
        assert!(get(ELSEWHERE), "the proxy did not answer for elsewhere");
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

/// `clippy.toml` cannot name the client's `Default`, which is `new` by
/// another name.
#[test]
fn no_client_of_this_crate_is_made_by_default() {
    let made = |line: &str| {
        ["Client::default", "ClientBuilder::default"]
            .iter()
            .flat_map(|name| line.match_indices(name))
            .any(|(at, _)| !line[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
    };
    let source = |name: &str| format!("    let made = {name}::{}();", "default");
    assert!(made(&source("reqwest::Client")) && made(&source("ClientBuilder")));
    assert!(!made(&source("BoardClient")));
    let mut folders = vec![std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    let mut read = 0;
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|kind| kind == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                read += 1;
                assert!(
                    path.ends_with("http_client_tests.rs") || !source.lines().any(made),
                    "{}",
                    path.display()
                );
            }
        }
    }
    assert!(read > 100, "{read}");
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
