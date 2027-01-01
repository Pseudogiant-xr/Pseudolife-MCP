//! Requests beside a proxy setting, for the tests of the daemon and the client.
//! The variables are set only on a child process, which runs the calling test
//! again. The proxy counts the requests that arrive at it.
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub const VARIABLES: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];
/// Set in a test's child process: the bank or model server it asks.
pub const BANK: &str = "PSEUDOLIFE_TEST_ASKED_BANK";
/// Another computer's address (TEST-NET-1). Nothing leaves this one: the
/// proxy answers.
pub const ELSEWHERE: &str = "http://192.0.2.1:8765";

/// An HTTP server on loopback that records each request line and gives every
/// request the same answer.
pub struct Server {
    pub url: String,
    asked: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Server {
    pub fn start(answer: String) -> Self {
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
    /// A bank, or a model server that finds nothing to say, in good health.
    pub fn healthy() -> Self {
        let body = r#"{"status":"ok","ready":true,"entries":[],"data":[{"id":"m"}],"choices":[{"message":{"content":"{\"claims\":[]}"}}]}"#;
        Self::start(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: one\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    }
    pub fn asked(&self) -> Vec<String> {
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
pub fn test_of<F>(_request: &F) -> &'static str {
    let path = std::any::type_name::<F>();
    path.split_once("::")
        .unwrap()
        .1
        .trim_end_matches("::{{closure}}")
}

/// Runs the calling test again in a process of its own with these proxy
/// variables, to ask `bank`.
pub fn ask(test: &str, bank: &str, variables: &[(&str, &str)]) {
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

/// `request` asks a bank, or a model server, for something the way one of our
/// programs does. With a proxy in the environment it reaches one on loopback
/// directly, and one elsewhere through the proxy. The variables are set only on a
/// child process, which runs the calling test again.
pub fn reaches_the_bank<F: Fn(String)>(request: F) {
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
pub fn wait<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}
