use super::json::{Text, Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;

#[derive(Debug)]
pub struct Failure {
    pub text: String,
    pub transient: bool,
    pub fatal_input: bool,
    pub code: Option<String>,
}
impl Failure {
    fn refused(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            transient: false,
            fatal_input: false,
            code: None,
        }
    }
    fn forbidden(field: &str) -> Self {
        Self {
            text: format!("HTTP_FORBIDDEN_INPUT_REFUSED: invalid {field} header"),
            fatal_input: true,
            ..Self::refused("")
        }
    }
    pub fn report(&self) -> i32 {
        super::say(&format!("lease: {}", self.text));
        1
    }
}
fn forbidden(value: &Text) -> bool {
    value.chars().any(|c| c < '\u{20}' || c == '\u{7f}')
}
fn instance_header(field: &str, value: &Text) -> Result<reqwest::header::HeaderValue, Failure> {
    if forbidden(value) {
        return Err(Failure::forbidden(field));
    }
    reqwest::header::HeaderValue::from_str(value)
        .map_err(|_| Failure::refused("the board header is not understood"))
}
struct Session {
    agent: Option<Text>,
    credential: Option<Text>,
    answered: bool,
}
pub struct Board {
    pub url: String,
    client: reqwest::Client,
    session: Mutex<Session>,
}
impl Board {
    async fn post(
        &self,
        action: &str,
        body: Value,
        instance: bool,
        timeout: u64,
    ) -> Result<Value, Failure> {
        let mut session = self.session.lock().await;
        let mut request = self
            .client
            .post(format!("{}/api/coordination/{action}", self.url))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .timeout(Duration::from_secs(timeout));
        if instance && let (Some(agent), Some(key)) = (&session.agent, &session.credential) {
            // Board instance headers must be ASCII before sending.
            // Registration retains the address, so cleanup fails the same way.
            if agent.chars().chain(key.chars()).any(|c| !c.is_ascii()) {
                return Err(Failure::refused("registration headers are not understood"));
            }
            request = request
                .header("X-PL-Agent", instance_header("agent_id", agent)?)
                .header("X-PL-Agent-Key", instance_header("credential", key)?);
        }
        let failure = |e: reqwest::Error| Failure {
            text: format!(
                "the daemon at {} is unreachable ({})",
                self.url,
                if e.is_timeout() && e.is_connect() {
                    "connection timed out"
                } else if e.is_timeout() {
                    "response timed out"
                } else if e.is_connect() {
                    "connection failed"
                } else {
                    "HTTP exchange failed"
                }
            ),
            transient: session.answered,
            fatal_input: false,
            code: None,
        };
        let response = request.send().await.map_err(&failure)?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(failure)?;
        session.answered = true;
        let payload = super::json::from_slice(&bytes);
        if status == 200 && payload.is_err() {
            return Err(Failure {
                text: "HTTP_REPLY_NOT_UNDERSTOOD".into(),
                fatal_input: true,
                ..Failure::refused("")
            });
        }
        decode(status, payload.ok())
    }
    pub async fn register(&self, task: &str, project: &str) -> Result<(), Failure> {
        self.register_as(task, project, "lease-run", "").await
    }
    pub async fn register_as(
        &self,
        task: &str,
        project: &str,
        label: &str,
        status: &str,
    ) -> Result<(), Failure> {
        if self.session.lock().await.agent.is_some() {
            return Ok(());
        }
        let reply=self.post("register",json!({"label":label,"project":project,"task":task,"status":status,"capabilities":json!({"resumable":false}),"wake_enabled":false}),false,10).await?;
        for field in ["agent_id", "credential"] {
            if let Value::String(value) = &reply[field]
                && forbidden(value)
            {
                return Err(Failure::forbidden(field));
            }
        }
        let (agent, key) = match (&reply["agent_id"], &reply["credential"]) {
            (Value::String(agent), Value::String(key)) if !agent.is_empty() && !key.is_empty() => {
                (agent, key)
            }
            _ => {
                return Err(Failure::refused(
                    "the daemon's registration reply carried no address",
                ));
            }
        };
        let mut session = self.session.lock().await;
        session.agent = Some(agent.to_owned());
        session.credential = Some(key.to_owned());
        Ok(())
    }
    pub async fn lease(&self, args: &super::args::Args) -> Result<Value, Failure> {
        let mut body = json!({"name":args.name.as_ref(),"ttl":args.ttl});
        if let Some(expect) = args.expect {
            body["expect"] = json!(expect);
        }
        if let Some(purpose) = args.purpose.as_ref().filter(|p| !p.is_empty()) {
            body["purpose"] = json!(purpose);
        }
        let reply = self.post("lease", body, true, 10).await?;
        if !matches!(reply["state"].as_str(), Some("held" | "queued")) {
            return Err(Failure::refused(
                "the daemon's lease reply was not understood",
            ));
        }
        Ok(reply)
    }
    pub async fn release(&self, name: &str) {
        if self.session.lock().await.agent.is_some() {
            let _ = self.post("release", json!({"name":name}), true, 5).await;
        }
    }
    pub async fn forget(&self) {
        let mut session = self.session.lock().await;
        session.agent = None;
        session.credential = None;
    }
    pub async fn agent_id(&self) -> Option<String> {
        self.session.lock().await.agent.clone()
    }
    pub async fn send(&self, to: &str, text: &str, request_id: &str) -> Result<(), Failure> {
        self.post(
            "send",
            json!({"to":to,"text":text,"request_id":request_id}),
            true,
            5,
        )
        .await?;
        Ok(())
    }
    pub async fn leases(&self, name: Option<&str>) -> Result<(Vec<Value>, bool), Failure> {
        let reply = self
            .post(
                "leases",
                name.filter(|v| !v.is_empty())
                    .map_or_else(|| json!({"limit":50}), |name| json!({"name":name})),
                false,
                10,
            )
            .await?;
        let Some(leases) = reply["leases"].as_array() else {
            return Err(Failure::refused(
                "the daemon's leases reply was not understood",
            ));
        };
        Ok((
            leases
                .iter()
                .filter(|v| v.is_object() && v["name"].is_string())
                .cloned()
                .collect(),
            reply["truncated"] == true,
        ))
    }
    /// The listed peers and whether the page was cut short: a peer
    /// missing from a cut page may still be on the board.
    pub async fn agents_page(&self) -> Result<(Vec<Value>, bool), Failure> {
        let reply = self.post("agents", json!({"limit":50}), true, 5).await?;
        Ok((page(&reply)?, reply["truncated"] == true))
    }
    /// The peer page and, when `episode` is given, the daemon's count of the
    /// live rows besides this one that carry it (idle rows included), both
    /// from one database snapshot so they agree. When the request with the
    /// episode fails for any reason (a daemon older than the count refuses
    /// the parameter, any daemon refuses an episode no row can carry, a slow
    /// board times out), the page is fetched again without it and the count
    /// is `None`, so nobody is skipped and the notices go out whenever the
    /// plain page answers.
    pub async fn peers_and_rows(
        &self,
        episode: Option<&str>,
    ) -> Result<(Vec<Value>, Option<i64>), Failure> {
        if let Some(episode) = episode
            && let Ok(reply) = self
                .post("agents", json!({"limit":50,"episode":episode}), true, 5)
                .await
            && let Ok(peers) = page(&reply)
        {
            return Ok((peers, reply["episode_rows"].as_i64()));
        }
        Ok((self.agents_page().await?.0, None))
    }
    /// A message that rings a recipient parked on `clears`.
    pub async fn send_clearing(
        &self,
        to: &str,
        text: &str,
        request_id: &str,
        clears: &str,
    ) -> Result<(), Failure> {
        self.post(
            "send",
            json!({"to":to,"text":text,"request_id":request_id,"clears":clears}),
            true,
            5,
        )
        .await?;
        Ok(())
    }
    /// This address's status; `expect` (seconds) marks it overdue once it
    /// is not renewed in time.
    pub async fn update_status(&self, status: &str, expect: Option<u64>) -> Result<(), Failure> {
        let mut body = json!({"status":status});
        if let Some(expect) = expect {
            body["expect"] = json!(expect);
        }
        self.post("update", body, true, 5).await?;
        Ok(())
    }
    /// Attach (or renew) `attachment_id`; returns its generation. While the
    /// attachment's lease runs, the board shows this address as live.
    pub async fn attach(&self, attachment_id: &str) -> Result<i64, Failure> {
        let reply = self
            .post(
                "attach",
                json!({"attachment_id":attachment_id,"wake_enabled":false}),
                true,
                5,
            )
            .await?;
        reply["generation"]
            .as_i64()
            .ok_or_else(|| Failure::refused("the daemon's attach reply was not understood"))
    }
    /// Renew an attachment's lease.
    pub async fn heartbeat(&self, attachment_id: &str, generation: i64) -> Result<(), Failure> {
        self.post(
            "heartbeat",
            json!({"attachment_id":attachment_id,"generation":generation,"active":true}),
            true,
            5,
        )
        .await?;
        Ok(())
    }
    /// End an attachment: the board shows this address as detached.
    pub async fn detach(&self, attachment_id: &str, generation: i64) -> Result<(), Failure> {
        self.post(
            "detach",
            json!({"attachment_id":attachment_id,"generation":generation}),
            true,
            5,
        )
        .await?;
        Ok(())
    }
}

/// The agent rows of an `agents` reply.
fn page(reply: &Value) -> Result<Vec<Value>, Failure> {
    let Some(agents) = reply["agents"].as_array() else {
        return Err(Failure::refused(
            "the daemon's agents reply was not understood",
        ));
    };
    Ok(agents
        .iter()
        .filter(|agent| agent.is_object() && agent["agent_id"].is_string())
        .cloned()
        .collect())
}
fn decode(status: u16, payload: Option<Value>) -> Result<Value, Failure> {
    let code = payload
        .as_ref()
        .and_then(|p| p.get("error"))
        .and_then(Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        });
    if status == 200 {
        let Some(payload) = payload.filter(Value::is_object) else {
            return Err(Failure::refused("the daemon's reply was not a JSON object"));
        };
        if payload["enabled"] == false {
            return Err(Failure::refused("coordination is disabled on the daemon"));
        }
        return Ok(payload);
    }
    let detail = format!(
        "HTTP {status}{}",
        code.map_or_else(String::new, |c| format!(" {c}"))
    );
    let transient = status == 429 || status >= 500 || code == Some("lease_queue_full");
    let reason = match code {
        Some("unauthorized") => "the daemon did not accept the bearer token",
        Some("authentication_required") => {
            "the daemon has no bearer authentication, which the board needs"
        }
        Some("principal_not_allowed") => "this bearer's principal is not allowed on the board",
        Some("coordination_requires_postgres") => "the daemon's board needs PostgreSQL",
        Some("unknown_coordination_action") => {
            "the daemon does not support leases (it predates them)"
        }
        Some("invalid_credential") => "the daemon did not accept this run's board address",
        Some("instance_not_found") => "the daemon no longer knows this run's board address",
        _ if status == 401 || status == 403 => "the daemon refused the bearer token",
        _ if status == 404 || status == 405 => "the daemon has no coordination API",
        _ => "the daemon did not accept the request",
    };
    Err(Failure {
        text: if transient {
            detail
        } else {
            format!("{reason} ({detail})")
        },
        transient,
        fatal_input: false,
        code: code.map(str::to_owned),
    })
}
pub fn connect(
    no_board: bool,
    environment: &super::super::host_connection::Environment,
) -> Result<Arc<Board>, Failure> {
    if no_board {
        return Err(Failure::refused("--no-board was given"));
    }
    let url=environment.daemon_url().map_err(|_|Failure::refused("PSEUDOLIFE_MCP_DAEMON_URL is not an http(s) origin (scheme, host and optional port only)"));
    // Environment tokens are header values, while private files may carry a
    // trailing line terminator that the credential decoder strips.
    if environment.lookup("PSEUDOLIFE_MCP_TOKEN_FILE").is_none()
        && environment
            .lookup("PSEUDOLIFE_MCP_TOKEN")
            .and_then(|value| value.into_string().ok())
            .is_some_and(|token| token.bytes().any(|c| c < 32 || c == 127))
    {
        return Err(Failure::forbidden("bearer"));
    }
    const FORBIDDEN_BEARER: &str = "HTTP_FORBIDDEN_INPUT_REFUSED: invalid bearer header";
    let unusable = |e: crate::credentials::CredentialError| {
        if e.0 == FORBIDDEN_BEARER {
            Failure::forbidden("bearer")
        } else {
            Failure::refused(format!("the bearer credential is unusable ({e})"))
        }
    };
    let address = url.as_deref().unwrap_or_default();
    let snapshot =
        crate::credentials::CredentialProvider::from_lookup(address, |key| environment.lookup(key))
            .and_then(|provider| {
                provider.snapshot_checked(|raw| {
                    let Ok(text) = std::str::from_utf8(raw) else {
                        return Ok(());
                    };
                    // Strip only the decoder's CR/LF file terminator, preserving TAB
                    // and every other C0 byte for forbidden-header admission.
                    let token = text.trim_end_matches(['\r', '\n']);
                    if token.bytes().any(|c| c < 32 || c == 127) {
                        Err(crate::credentials::CredentialError(FORBIDDEN_BEARER))
                    } else {
                        Ok(())
                    }
                })
            })
            .map_err(unusable);
    let snapshot = match snapshot {
        Err(failure) if failure.fatal_input => return Err(failure),
        snapshot => snapshot,
    };
    // Only forbidden admitted headers preempt URL errors. Ordinary credential
    // failures retain URL-first diagnostics, including failed file security.
    let url = url?;
    let snapshot = snapshot?;
    let Some(token) = snapshot.token() else {
        return Err(Failure::refused(
            "no bearer token (set PSEUDOLIFE_MCP_TOKEN or PSEUDOLIFE_MCP_TOKEN_FILE)",
        ));
    };
    let token = crate::credentials::decode_token(token.as_bytes()).map_err(unusable)?;
    connected(url, &token)
}
/// Hold connects only after local acquisition, matching BoardMirror._connect.
/// Its URL-first credential failures degrade mirroring and never release hold.
pub fn connect_hold(
    no_board: bool,
    environment: &super::super::host_connection::Environment,
) -> Result<Arc<Board>, Failure> {
    if no_board {
        return Err(Failure::refused("--no-board was given"));
    }
    let url = environment.daemon_url().map_err(|_| {
        Failure::refused("PSEUDOLIFE_MCP_DAEMON_URL is not an http(s) origin (scheme, host and optional port only)")
    })?;
    let snapshot =
        crate::credentials::CredentialProvider::from_lookup(&url, |key| environment.lookup(key))
            .and_then(|provider| provider.snapshot())
            .map_err(|error| {
                Failure::refused(format!("the bearer credential is unusable ({error})"))
            })?;
    let Some(token) = snapshot.token() else {
        return Err(Failure::refused(
            "no bearer token (set PSEUDOLIFE_MCP_TOKEN or PSEUDOLIFE_MCP_TOKEN_FILE)",
        ));
    };
    connected(url, token)
}
fn connected(url: String, token: &str) -> Result<Arc<Board>, Failure> {
    if !token.is_ascii() {
        return Err(Failure::refused("registration headers are not understood"));
    }
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| Failure::refused("the board header is not understood"))?,
    );
    let client = crate::http_client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .default_headers(headers)
        .build()
        .map_err(|_| Failure::refused("the HTTP client could not be initialized"))?;
    Ok(Arc::new(Board {
        url,
        client,
        session: Mutex::new(Session {
            agent: None,
            credential: None,
            answered: false,
        }),
    }))
}

/// The renewer owns no OS lock. Stopping it is awaited after that lock is closed.
pub struct Renewer {
    stop: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}
impl Renewer {
    pub fn start(board: Arc<Board>, args: Arc<super::args::Args>) -> Self {
        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move {
            let interval = Duration::from_secs_f64(args.ttl as f64 / 3.0);
            let mut delay = interval;
            let warned = AtomicBool::new(false);
            loop {
                tokio::select! { _=stopped.changed()=>break,_=tokio::time::sleep(delay)=>() }
                delay = interval;
                let why = match board.lease(&args).await {
                    Ok(reply) if reply["state"] == "held" => continue,
                    Ok(_) => "it has this run queued behind another holder".to_owned(),
                    Err(f) if f.transient => {
                        delay = interval.min(Duration::from_secs(5));
                        continue;
                    }
                    Err(f) => {
                        if !warned.swap(true, Ordering::Relaxed) {
                            super::say(&format!(
                                "lease: warning: the board no longer shows this run holding {} ({}); the command keeps running under the local lock, which is what excludes other runs",
                                super::repr(args.name.as_deref().unwrap_or("")),
                                f.text
                            ));
                        }
                        break;
                    }
                };
                if !warned.swap(true, Ordering::Relaxed) {
                    super::say(&format!(
                        "lease: warning: the board no longer shows this run holding {} ({why}); the command keeps running under the local lock, which is what excludes other runs",
                        super::repr(args.name.as_deref().unwrap_or(""))
                    ));
                }
            }
        });
        Self { stop, task }
    }
    pub async fn stop(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

/// A loopback board for the lease tests. They run off Windows only: what
/// they test is platform-neutral, and a hosted windows-latest test resting on
/// real sockets and timing needs 10 clean stress runs first (CLAUDE.md).
#[cfg(all(test, not(windows)))]
pub(crate) mod stub {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A board that answers each request with `answer(body)` after `delay`
    /// and keeps every request body it read; `registered` signs the client
    /// in as a registered run, as a hold is once its lease is held.
    pub(crate) async fn board(
        answer: fn(&str) -> (u16, Value),
        delay: Duration,
        registered: bool,
    ) -> (Arc<Board>, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = bodies.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];
                let split = loop {
                    if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                    }
                };
                let head = String::from_utf8_lossy(&request[..split]).to_lowercase();
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map_or(0, |v| v.trim().parse().unwrap());
                while request.len() < split + length {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                    }
                }
                let body = String::from_utf8_lossy(&request[split..]).to_string();
                let (status, reply) = answer(&body);
                seen.lock().unwrap().push(body);
                tokio::time::sleep(delay).await;
                let reply = reply.to_string();
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                            reply.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        // Never through a proxy the host's environment names.
        let board = Arc::new(Board {
            url: format!("http://127.0.0.1:{port}"),
            client: crate::http_client::builder().no_proxy().build().unwrap(),
            session: Mutex::new(Session {
                agent: registered.then(|| "stub-run".into()),
                credential: registered.then(|| "stub-key".into()),
                answered: false,
            }),
        });
        (board, bodies)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leases_board() {
        use crate::http_client::tests::{reaches_the_bank, wait};
        reaches_the_bank(|url| {
            let board = connected(url, "fixture-token").unwrap();
            let _ = wait(board.register("fixture", "fixture"));
        });
    }

    #[cfg(not(windows))]
    async fn stub(
        answer: fn(&str) -> (u16, Value),
    ) -> (Arc<Board>, Arc<std::sync::Mutex<Vec<String>>>) {
        stub::board(answer, Duration::ZERO, false).await
    }
    #[cfg(not(windows))]
    fn page_and(rows: Value) -> Value {
        json!({"agents": [{"agent_id": "peer"}], "truncated": false, "episode_rows": rows})
    }

    /// #2390: the page and the count come back in one request; when that
    /// request fails (a daemon older than the count, an episode no row can
    /// carry, a server error) the plain page is asked for, with no count, so
    /// nobody is skipped; only the plain page's own failure fails the list.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn the_launcher_count_rides_on_the_page_and_its_absence_skips_nobody() {
        let (board, bodies) = stub(|_| (200, page_and(json!(1)))).await;
        let (peers, rows) = board.peers_and_rows(Some("session-a")).await.unwrap();
        assert_eq!((peers.len(), rows), (1, Some(1)));
        let sent = bodies.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].contains("\"episode\":\"session-a\""), "{sent:?}");

        let (board, bodies) = stub(|_| (200, page_and(json!(1)))).await;
        let (_, rows) = board.peers_and_rows(None).await.unwrap();
        assert_eq!(rows, None);
        assert!(!bodies.lock().unwrap()[0].contains("episode"));

        for refusal in ["unexpected_parameter", "invalid_episode"] {
            let answer: fn(&str) -> (u16, Value) = if refusal == "unexpected_parameter" {
                |body| {
                    if body.contains("episode") {
                        (400, json!({"error": "unexpected_parameter"}))
                    } else {
                        (200, page_and(Value::Null))
                    }
                }
            } else {
                |body| {
                    if body.contains("episode") {
                        (400, json!({"error": "invalid_episode"}))
                    } else {
                        (200, page_and(Value::Null))
                    }
                }
            };
            let (board, bodies) = stub(answer).await;
            let (peers, rows) = board.peers_and_rows(Some("session-a")).await.unwrap();
            assert_eq!((peers.len(), rows), (1, None), "{refusal}");
            let sent = bodies.lock().unwrap().clone();
            assert_eq!(sent.len(), 2, "{refusal}: {sent:?}");
            assert!(!sent[1].contains("episode"), "{refusal}: {sent:?}");
        }

        let (board, bodies) = stub(|body| {
            if body.contains("episode") {
                (500, json!({"error": "internal"}))
            } else {
                (200, page_and(Value::Null))
            }
        })
        .await;
        let (peers, rows) = board.peers_and_rows(Some("session-a")).await.unwrap();
        assert_eq!((peers.len(), rows), (1, None));
        assert_eq!(bodies.lock().unwrap().len(), 2);

        let (board, bodies) = stub(|_| (500, json!({"error": "internal"}))).await;
        assert!(board.peers_and_rows(Some("session-a")).await.is_err());
        assert_eq!(bodies.lock().unwrap().len(), 2);
    }
    #[test]
    fn refused_and_transient_never_echo_arbitrary_error_text() {
        let failure = decode(403, Some(json!({"error":"secret\ncredential"}))).unwrap_err();
        assert_eq!(
            failure.text,
            "the daemon refused the bearer token (HTTP 403)"
        );
        assert!(
            decode(429, Some(json!({"error":"lease_queue_full"})))
                .unwrap_err()
                .transient
        );
        assert!(
            !decode(200, Some(json!({"enabled":false})))
                .unwrap_err()
                .transient
        );
    }
}
