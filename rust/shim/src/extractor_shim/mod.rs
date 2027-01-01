//! Opt-in OpenAI-compatible completion endpoints backed by isolated CLI calls.
mod autostart;
mod caller;
mod cli;
mod config;
mod json;
pub(crate) mod restart;
mod tools;

use bytes::Bytes;
use config::{Config, Kind, Retired};
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    ffi::OsString,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

struct Health {
    body: Value,
    ok: bool,
    at: Instant,
    refreshing: bool,
}
struct Shim {
    config: Config,
    calls: tokio::sync::Mutex<cli::Calls>,
    health: Mutex<Option<Health>>,
    override_misses: Mutex<std::collections::HashSet<String>>,
    unlisted_models: Mutex<std::collections::HashSet<String>>,
    /// The retired models requests have named since the shim started.
    retired_requests: Mutex<std::collections::BTreeSet<&'static str>>,
}

/// Stops the autostart registered as `name` and removes it. Unlike
/// `extractor-shim uninstall-autostart` it never takes the task of an earlier
/// name along, which can be one that the user changed.
pub(crate) fn remove_autostart(kind: &str, name: &str) -> Result<(), String> {
    match autostart::remove_alone(kind, name) {
        Ok(()) => Ok(()),
        Err(autostart::Failure::Locked) => Err(format!(
            "the scheduled task '{name}' was not removed; see above"
        )),
        Err(autostart::Failure::Other(why)) => Err(why),
    }
}

/// How long a signed-out `/health` answer is served before a read starts a
/// new check: 30 seconds, or the shorter `--health-ttl` for Codex.
fn login_ttl(kind: Kind, ttl: std::time::Duration) -> std::time::Duration {
    let cap = std::time::Duration::from_secs(30);
    if kind == Kind::Claude {
        cap
    } else {
        ttl.min(cap)
    }
}

/// The fix a signed-out `/health` answer carries. `health()` serves a cached
/// answer and refreshes it in the background, so the text says when a new
/// check starts and which reads see it, not a recovery deadline.
fn sign_in_fix(kind: Kind, who: &str, ttl: std::time::Duration) -> String {
    // `--health-ttl` takes fractions: say the wait as the shim keeps it.
    let secs = (login_ttl(kind, ttl).as_secs_f64() * 1000.0).round() / 1000.0;
    let unit = if secs == 1.0 { "second" } else { "seconds" };
    let when = format!(
        "no restart needed: the first /health read {secs} {unit} after this check starts a new one, and the reads after it finishes answer from it"
    );
    if kind == Kind::Claude {
        format!(
            "sign in to the Claude CLI on the shim host {who}: run `claude auth login` (or `claude`, then `/login`); {when}"
        )
    } else {
        format!(
            "sign in to the Codex CLI on the shim host {who}: run `codex login` (or `codex login --with-api-key` for an API key); {when}"
        )
    }
}

// Ignored bodies are not needed by the endpoint. Give a split write time to
// finish, but cap total drain time even when a sender keeps supplying bytes.
const IGNORED_BODY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

impl Shim {
    /// A request can name a retired model the settings do not (the Console's
    /// override, a judge's model): `/health` says so from then on. Nothing is
    /// logged here, so a stalled reader of the log cannot hold up the request.
    fn note_retired_request(&self, requested: Option<&str>) {
        if let Some(gone) = requested
            .filter(|_| self.config.kind == Kind::Codex)
            .and_then(Retired::find)
        {
            self.retired_requests
                .lock()
                .expect("retired requests")
                .insert(gone.id);
        }
    }
    /// The retired models this shim was asked for: by its settings, then by
    /// requests.
    fn retired_in_use(&self) -> Vec<Retired> {
        let asked = self.retired_requests.lock().expect("retired requests");
        let mut used: Vec<Retired> = self.config.retired.into_iter().collect();
        used.extend(
            Retired::all()
                .filter(|gone| asked.contains(gone.id) && Some(*gone) != self.config.retired),
        );
        used
    }
    /// The effort a call runs at: the request's, then the shim's own, then
    /// the default of the model it asks for. `None` leaves it to the CLI.
    fn effort<'a>(&'a self, model: &str, requested: Option<&'a str>) -> Option<&'a str> {
        requested
            .or(self.config.effort.as_deref().filter(|e| !e.is_empty()))
            .or_else(|| self.config.kind.default_effort(model))
    }
    async fn chat(
        &self,
        system: &str,
        user: &str,
        model: &str,
        effort: Option<&str>,
    ) -> Result<String, cli::Failure> {
        config::validate_cli_token("model", model)?;
        let effort = self.effort(model, effort);
        if let Some(effort) = effort {
            config::validate_cli_token("reasoning-effort", effort)?;
        }
        if !self.config.kind.models().contains(&model)
            && self
                .unlisted_models
                .lock()
                .expect("model warnings")
                .insert(model.to_owned())
        {
            cli::log(
                &self.config,
                &format!(
                    "{} shim: unlisted model {model}; passing it through to the CLI",
                    self.config.kind.name()
                ),
            );
        }
        if self.config.kind == Kind::Claude
            && self.config.system.as_ref().is_some_and(|s| !s.is_empty())
            && !system.is_empty()
            && !system.starts_with(
                &include_str!("../../../../evals/prompts/assistant_facts_provenance.txt")
                    .replace("\r\n", "\n"),
            )
        {
            let head = json::head(system, 60);
            if self
                .override_misses
                .lock()
                .expect("override warnings")
                .insert(head.clone())
            {
                cli::log(
                    &self.config,
                    &format!(
                        "--system-prompt-file did not apply: this prompt does not start with dream._SYSTEM_PROMPT, so the shipped text was sent unchanged (prompt begins {}). Expected for every non-claims prompt (events, relations, lessons, digest, outcome inference, the review-queue judges); for claims extraction it means the variant never reached the model.",
                        json::repr(&head)
                    ),
                );
            }
        }
        let mut calls = self.calls.lock().await;
        cli::call(&self.config, &mut calls, system, user, model, effort).await
    }
    async fn refresh(&self) -> (bool, Value) {
        let c = &self.config;
        let (system, user) = if c.kind == Kind::Claude {
            ("", "Reply with exactly: OK")
        } else {
            ("Reply with exactly: OK", "ping")
        };
        let (ok, body) = match self.chat(system, user, &c.model, None).await {
            Ok(_) => (true, json!({"status":"ok"})),
            Err(e) => {
                let detail = json::head(&e.message, 600);
                let body = if e.sign_in {
                    let user = ["LOGNAME", "USER", "LNAME", "USERNAME"]
                        .into_iter()
                        .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()));
                    let who = user
                        .as_ref()
                        .map(|u| format!("as {u}"))
                        .unwrap_or_else(|| "as the user the shim runs as".into());
                    let fix = sign_in_fix(c.kind, &who, c.ttl);
                    let mut v = json!({"status":"login_required","detail":detail,"fix":fix,"provider":c.kind.name()});
                    if let Some(user) = user {
                        v["user"] = json!(user);
                    }
                    v
                } else {
                    json!({"status":"cli_error","detail":detail})
                };
                (false, body)
            }
        };
        *self.health.lock().expect("health mutex") = Some(Health {
            ok,
            body: body.clone(),
            at: Instant::now(),
            refreshing: false,
        });
        (ok, body)
    }
    async fn health(self: &Arc<Self>) -> (bool, Value) {
        let cached = {
            let mut guard = self.health.lock().expect("health mutex");
            guard.as_mut().map(|h| {
                let ttl = if h.body["status"] == "login_required" {
                    login_ttl(self.config.kind, self.config.ttl)
                } else {
                    self.config.ttl
                };
                if h.at.elapsed() >= ttl && !h.refreshing {
                    h.refreshing = true;
                    let this = self.clone();
                    tokio::spawn(async move {
                        this.refresh().await;
                    });
                }
                (h.ok, h.body.clone())
            })
        };
        if let Some(v) = cached {
            v
        } else {
            self.refresh().await
        }
    }
    async fn completion(&self, req: Value) -> Result<Value, String> {
        if !req.is_object() {
            return Err(format!(
                "'{}' object has no attribute 'get'",
                json::typename(&req)
            ));
        }
        let empty = vec![];
        let msgs = match req.get("messages") {
            None => &empty,
            Some(Value::Array(a)) => a,
            Some(v) => return Err(format!("'{}' object is not iterable", json::typename(v))),
        };
        let c = &self.config;
        let (mut system, user) = if c.emulate {
            tools::fold(msgs)
        } else {
            plain_messages(msgs)?
        };
        if c.emulate && tools::enabled(&req["tool_choice"]) {
            let rendered = tools::render(&req["tools"]);
            if !rendered.is_empty() {
                if !system.is_empty() {
                    system.push_str("\n\n");
                }
                system.push_str(&rendered);
            }
        }
        let requested = match req.get("model").filter(|v| json::truth(v)) {
            None => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(v) => {
                return Err(format!(
                    "'{}' object has no attribute 'startswith'",
                    json::typename(v)
                ));
            }
        };
        self.note_retired_request(requested);
        let model = c.kind.resolve_model(requested, &c.model);
        let effort = req["reasoning_effort"]
            .as_str()
            .map(|s| s.trim_matches(' '))
            .filter(|s| !s.is_empty());
        let reply = self
            .chat(&system, &user, &model, effort)
            .await
            .map_err(|e| e.message)?;
        let mut calls = if c.emulate {
            tools::parse(&reply)
        } else {
            None
        };
        if c.emulate && calls.is_none() && tools::looks_like(&reply) {
            calls = tools::parse(
                &self
                    .chat(
                        &system,
                        &format!("{user}\n\n{}", tools::RETRY),
                        &model,
                        effort,
                    )
                    .await
                    .map_err(|e| e.message)?,
            );
        }
        let (message, finish) = if let Some(calls) = calls {
            (
                json!({"role":"assistant","content":null,"tool_calls":calls}),
                "tool_calls",
            )
        } else {
            (json!({"role":"assistant","content":reply}), "stop")
        };
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Ok(
            json!({"id":format!("{}-shim-{ms}",c.kind.name()),"object":"chat.completion","model":model,"choices":[{"index":0,"message":message,"finish_reason":finish}],"usage":{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}}),
        )
    }
    async fn request(
        self: Arc<Self>,
        req: Request<Incoming>,
        connection_closed: CancellationToken,
    ) -> Result<Response<Full<Bytes>>, Infallible> {
        let (parts, body) = req.into_parts();
        let refused = caller::refusal(&parts, &self.config.host);
        let req = Request::from_parts(parts, ());
        let mut completion_body = Some(body);
        if refused.is_some()
            || req.method() != hyper::Method::POST
            || !matches!(
                req.uri().path_and_query().map(|path| path.as_str()),
                Some("/chat/completions" | "/v1/chat/completions")
            )
        {
            // Keep Incoming alive while separately sent bytes arrive; dropping
            // it makes Hyper close early. Preserve Python's immediate response
            // for ignored bodies rather than waiting for the sender to finish.
            let mut ignored = completion_body.take().expect("request body");
            tokio::spawn(async move {
                let drain = async {
                    while let Some(frame) = ignored.frame().await {
                        if frame.is_err() {
                            break;
                        }
                    }
                };
                tokio::select! {
                    _ = connection_closed.cancelled() => {},
                    result = tokio::time::timeout(IGNORED_BODY_TIMEOUT, drain) => {
                        if result.is_err() {
                            connection_closed.cancel();
                        }
                    },
                }
            });
        }
        if let Some((status, text)) = refused {
            return Ok(answer(status, &json!({"error": text})));
        }
        if !matches!(req.method().as_str(), "GET" | "POST") {
            let method = req
                .method()
                .as_str()
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let body = format!(
                "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <title>Error response</title>\n    </head>\n    <body>\n        <h1>Error response</h1>\n        <p>Error code: 501</p>\n        <p>Message: Unsupported method ('{method}').</p>\n        <p>Error code explanation: 501 - Server does not support this operation.</p>\n    </body>\n</html>\n"
            );
            let length = body.len();
            return Ok(Response::builder()
                .status(501)
                .header("content-type", "text/html;charset=utf-8")
                .header("content-length", length)
                .header("connection", "close")
                .body(Full::new(Bytes::from(if method == "HEAD" {
                    String::new()
                } else {
                    body
                })))
                .expect("method error"));
        }
        let path = req
            .uri()
            .path_and_query()
            .map(|s| s.as_str())
            .unwrap_or("/");
        let (status, body) = match (req.method().as_str(), path) {
            ("GET", "/health") => {
                let (ok, body) = self.health().await;
                (
                    if ok { 200 } else { 503 },
                    noted(body, &self.retired_in_use()),
                )
            }
            ("GET", "/models" | "/v1/models") => {
                let mut models = vec![self.config.model.as_str()];
                for m in self
                    .config
                    .kind
                    .models()
                    .iter()
                    .copied()
                    .chain(["extractor", "bench"])
                {
                    if !models.contains(&m) {
                        models.push(m);
                    }
                }
                let mut body = json!({"object":"list","data":models.into_iter().map(|m|json!({"id":m,"object":"model"})).collect::<Vec<_>>()});
                if self.config.kind == Kind::Codex {
                    body["model_notes"] = model_notes(self.config.retired);
                }
                (200, body)
            }
            ("POST", "/chat/completions" | "/v1/chat/completions") => {
                let result =
                    match read_completion_body(completion_body.take().expect("completion body"))
                        .await
                    {
                        BodyRead::Read(raw) => {
                            let text = String::from_utf8_lossy(&raw);
                            match serde_json::from_slice(&raw) {
                                Ok(v) => self.completion(v).await.map_err(|e| (500, e)),
                                Err(e) => Err((500, decode_error(&text, e))),
                            }
                        }
                        BodyRead::TooLarge => Err((
                            413,
                            format!(
                                "request body exceeds {MAX_COMPLETION_BODY} bytes; no chat \
                                 completion request is that large"
                            ),
                        )),
                        BodyRead::Failed(e) => Err((500, e)),
                    };
                match result {
                    Ok(v) => (200, v),
                    Err((status, e)) => {
                        cli::log(
                            &self.config,
                            &format!("{}_shim: request failed: {e}", self.config.kind.name()),
                        );
                        (status, json!({"error":e}))
                    }
                }
            }
            _ => (404, json!({"error":"not found"})),
        };
        Ok(answer(status, &body))
    }
}

fn answer(status: u16, body: &Value) -> Response<Full<Bytes>> {
    let body = json::dumps(body, true);
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("content-length", body.len())
        .body(Full::new(Bytes::from(body)))
        .expect("HTTP response")
}

/// The largest chat completion body the shim reads. A dream batch is tens of
/// KiB, and even a 1M-token context is about 4 MiB of JSON, so a larger body
/// is refused with 413 instead of being buffered whole.
const MAX_COMPLETION_BODY: usize = 16 * 1024 * 1024;

enum BodyRead {
    Read(Bytes),
    TooLarge,
    Failed(String),
}

async fn read_completion_body<B>(body: B) -> BodyRead
where
    B: hyper::body::Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    match http_body_util::Limited::new(body, MAX_COMPLETION_BODY)
        .collect()
        .await
    {
        Ok(collected) => BodyRead::Read(collected.to_bytes()),
        Err(e) if e.is::<http_body_util::LengthLimitError>() => BodyRead::TooLarge,
        Err(e) => BodyRead::Failed(e.to_string()),
    }
}

/// A `/health` answer naming the retired models this shim was asked for.
fn noted(mut body: Value, retired: &[Retired]) -> Value {
    if !retired.is_empty() {
        let notes: Vec<String> = retired.iter().map(Retired::note).collect();
        body["note"] = json!(notes.join(" "));
    }
    body
}

/// `/models`' `model_notes`: what a request for each of these names gets
/// instead of what it says. Every retired id, and the launch-model aliases
/// when the settings still name a retired model. The daemon's dream status
/// shows the note of the model it is set to ask for.
fn model_notes(launch: Option<Retired>) -> Value {
    let mut notes = serde_json::Map::new();
    for gone in Retired::all() {
        notes.insert(gone.id.into(), json!(gone.note()));
    }
    if let Some(gone) = launch {
        for alias in ["extractor", "bench"] {
            notes.insert(alias.into(), json!(gone.note()));
        }
    }
    Value::Object(notes)
}

fn plain_messages(msgs: &[Value]) -> Result<(String, String), String> {
    let mut system = vec![];
    let mut user = vec![];
    for msg in msgs {
        if !msg.is_object() {
            return Err(format!(
                "'{}' object has no attribute 'get'",
                json::typename(msg)
            ));
        }
        let content = &msg["content"];
        if !json::truth(content) {
            continue;
        }
        let target = if msg["role"] == "system" {
            &mut system
        } else {
            &mut user
        };
        match content.as_str() {
            Some(s) => target.push(s),
            None => {
                return Err(format!(
                    "sequence item {}: expected str instance, {} found",
                    target.len(),
                    json::typename(content)
                ));
            }
        }
    }
    Ok((system.join("\n\n"), user.join("\n\n")))
}

fn decode_error(raw: &str, error: serde_json::Error) -> String {
    let reason = error.to_string();
    let mut pos = raw
        .lines()
        .take(error.line().saturating_sub(1))
        .map(|s| s.chars().count() + 1)
        .sum::<usize>()
        + error.column().saturating_sub(1);
    let message = if reason.starts_with("key must be a string") {
        "Expecting property name enclosed in double quotes"
    } else if reason.starts_with("expected `,` or `}`") || reason.starts_with("expected `,` or `]`")
    {
        "Expecting ',' delimiter"
    } else if reason.starts_with("expected `:`") {
        "Expecting ':' delimiter"
    } else if reason.starts_with("trailing characters") {
        "Extra data"
    } else if reason.starts_with("EOF while parsing an object") {
        pos = raw.chars().count();
        "Expecting property name enclosed in double quotes"
    } else if reason.starts_with("EOF while parsing a string") {
        pos = raw.rfind('"').unwrap_or(0);
        "Unterminated string starting at"
    } else {
        if raw.trim().is_empty() {
            pos = raw.chars().count();
        }
        "Expecting value"
    };
    let prefix = raw.chars().take(pos).collect::<String>();
    let line = prefix.chars().filter(|c| *c == '\n').count() + 1;
    let col = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    format!("{message}: line {line} column {col} (char {pos})")
}

/// The value `env_file` gives the shim setting `key` of `provider` (`claude`
/// or `codex`), read as the shim reads it at start; `None` when unset or empty.
pub fn configured_setting(env_file: &std::path::Path, provider: &str, key: &str) -> Option<String> {
    let name = format!("PSEUDOLIFE_{}_SHIM_{key}", provider.to_uppercase());
    config::env_file(env_file)
        .remove(&name)
        .filter(|v| !v.is_empty())
}

/// Synchronous dispatch keeps this mode outside the MCP runtime and its bank.
pub fn dispatch_if_requested(args: &[OsString]) {
    if args.first().is_some_and(|a| a == "extractor-shim") {
        std::process::exit(i32::from(run(args[1..].to_vec())));
    }
}

pub fn run(mut args: Vec<OsString>) -> u8 {
    if args.first().is_some_and(|a| a == "restart-autostart") {
        return restart::command(&args[1..]);
    }
    if args
        .first()
        .is_some_and(|a| a == "install-autostart" || a == "uninstall-autostart")
    {
        return match autostart::install(&args[1..], args[0] == "uninstall-autostart") {
            Ok(()) => 0,
            Err(autostart::Failure::Locked) => autostart::TASK_LOCKED_EXIT,
            Err(autostart::Failure::Other(e)) => {
                eprintln!("extractor-shim: {e}");
                1
            }
        };
    }
    // Local-only check, used after the registration helper proves socket
    // ownership. Neither loaded settings nor their hash cross the HTTP API.
    let verify_pid = if args.first().is_some_and(|a| a == "verify-settings") {
        let pid = args
            .get(1)
            .and_then(|p| p.to_str())
            .and_then(|p| p.parse::<u32>().ok());
        let Some(pid) = pid.filter(|p| *p != 0) else {
            eprintln!("extractor-shim: verify-settings needs a process ID and provider");
            return 2;
        };
        args.drain(..2);
        Some(pid)
    } else {
        None
    };
    let config = match config::parse(args) {
        Ok(Some(c)) => c,
        Ok(None) => return 0,
        Err(e) => {
            eprintln!("extractor-shim: {e}");
            return 2;
        }
    };
    if let Some(pid) = verify_pid {
        return u8::from(config::verify_settings(&config, pid).is_err());
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match runtime.block_on(serve(config)) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("extractor-shim: {e}");
            1
        }
    }
}

async fn serve(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    let _settings_receipt = if config.managed {
        Some(config::SettingsReceipt::create(&config)?)
    } else {
        None
    };
    let shim = Arc::new(Shim {
        config,
        calls: tokio::sync::Mutex::new(cli::Calls::default()),
        health: Mutex::new(None),
        override_misses: Mutex::new(std::collections::HashSet::new()),
        unlisted_models: Mutex::new(std::collections::HashSet::new()),
        retired_requests: Mutex::new(std::collections::BTreeSet::new()),
    });
    cli::keep_log_private(&shim.config);
    let (ok, body) = shim.refresh().await;
    cli::log(
        &shim.config,
        &format!(
            "{}_shim: health warm -> {}",
            shim.config.kind.name(),
            if ok {
                "ok"
            } else {
                body["detail"].as_str().unwrap_or("CLI error")
            }
        ),
    );
    if let Some(gone) = shim.config.retired {
        cli::log(
            &shim.config,
            &format!("{}_shim: {}", shim.config.kind.name(), gone.note()),
        );
    }
    // Tokio does not enable SO_REUSEADDR on Windows; an existing listener
    // must fail this bind, as ShimHTTPServer does in the Python oracle.
    let listener =
        tokio::net::TcpListener::bind((shim.config.host.as_str(), shim.config.port)).await?;
    cli::log(
        &shim.config,
        &format!(
            "{}_shim: serving {} on http://{}:{}/v1",
            shim.config.kind.name(),
            shim.config.model,
            shim.config.host,
            listener.local_addr()?.port()
        ),
    );
    loop {
        let (stream, _) = retry_accept(
            || listener.accept(),
            |e| {
                cli::log(
                    &shim.config,
                    &format!("extractor-shim: accept failed: {e}; retrying"),
                )
            },
        )
        .await;
        let shim = shim.clone();
        tokio::spawn(async move {
            let _ = serve_connection(shim, stream).await;
        });
    }
}

async fn serve_connection(
    shim: Arc<Shim>,
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
) -> Result<(), hyper::Error> {
    let closed = CancellationToken::new();
    // Stop pending drains on every connection exit, including task cancellation.
    let _guard = closed.clone().drop_guard();
    let request_closed = closed.clone();
    let service = service_fn(move |req| {
        let shim = shim.clone();
        let closed = request_closed.clone();
        async move {
            // A disconnected HTTP caller does not cancel the queued CLI call;
            // Python's request thread has the same lifetime.
            tokio::spawn(shim.request(req, closed))
                .await
                .expect("request task")
        }
    });
    tokio::select! {
        _ = closed.cancelled() => Ok(()),
        result = http1::Builder::new().serve_connection(TokioIo::new(stream), service) => result,
    }
}

async fn retry_accept<T, F, Fut>(mut accept: F, mut report: impl FnMut(&std::io::Error)) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::io::Result<T>>,
{
    let mut delay = std::time::Duration::from_millis(100);
    let mut report_at = tokio::time::Instant::now();
    loop {
        match accept().await {
            Ok(value) => return value,
            Err(error) => {
                let now = tokio::time::Instant::now();
                if now >= report_at {
                    report(&error);
                    report_at = now + std::time::Duration::from_secs(30);
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(std::time::Duration::from_secs(5));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    async fn response(
        reader: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        status: u16,
    ) -> Vec<u8> {
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(
                reader.read_line(&mut line).await.unwrap(),
                0,
                "response closed early"
            );
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        assert!(headers.starts_with(&format!("HTTP/1.1 {status} ")));
        let length: usize = headers
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().unwrap())
            })
            .unwrap();
        let mut body = vec![0; length];
        reader.read_exact(&mut body).await.unwrap();
        body
    }

    #[test]
    fn the_sign_in_fix_says_when_health_checks_again() {
        let secs = std::time::Duration::from_secs;
        let claude = sign_in_fix(Kind::Claude, "as fixture", secs(300));
        assert_eq!(
            claude,
            "sign in to the Claude CLI on the shim host as fixture: run `claude auth login` (or `claude`, then `/login`); no restart needed: the first /health read 30 seconds after this check starts a new one, and the reads after it finishes answer from it"
        );
        let codex = sign_in_fix(Kind::Codex, "as fixture", secs(300));
        assert_eq!(
            codex,
            "sign in to the Codex CLI on the shim host as fixture: run `codex login` (or `codex login --with-api-key` for an API key); no restart needed: the first /health read 30 seconds after this check starts a new one, and the reads after it finishes answer from it"
        );
        // A shorter --health-ttl shortens the Codex wait, and the text says so.
        assert!(
            sign_in_fix(Kind::Codex, "as fixture", secs(10))
                .contains("the first /health read 10 seconds after this check")
        );
        assert!(
            sign_in_fix(Kind::Claude, "as fixture", secs(10))
                .contains("the first /health read 30 seconds after this check")
        );
        let fraction = std::time::Duration::from_millis(2500);
        assert!(
            sign_in_fix(Kind::Codex, "as fixture", fraction)
                .contains("the first /health read 2.5 seconds after this check")
        );
    }

    fn fixture_shim() -> Arc<Shim> {
        shim_with(&["claude", "--model", "fixture"])
    }

    fn shim_with(args: &[&str]) -> Arc<Shim> {
        let mut args: Vec<OsString> = args.iter().map(Into::into).collect();
        args.extend([
            "--cli".into(),
            std::env::current_exe().unwrap().into_os_string(),
        ]);
        let config = config::parse(args).unwrap().unwrap();
        Arc::new(Shim {
            config,
            calls: tokio::sync::Mutex::new(cli::Calls::default()),
            health: Mutex::new(Some(Health {
                body: json!({"status": "ok"}),
                ok: true,
                at: Instant::now(),
                refreshing: false,
            })),
            override_misses: Mutex::new(Default::default()),
            unlisted_models: Mutex::new(Default::default()),
            retired_requests: Mutex::new(Default::default()),
        })
    }

    #[test]
    fn the_default_model_runs_at_high_effort_unless_something_chose_another() {
        let shim = shim_with(&["claude", "--model", "claude-opus-5-6"]);
        assert_eq!(shim.effort("claude-opus-5-6", None), Some("high"));
        assert_eq!(shim.effort("claude-opus-5-6", Some("low")), Some("low"));
        // Any other model keeps the CLI's own default, as before.
        for other in ["claude-opus-5-5", "claude-sonnet-5-6", "claude-haiku-5-5"] {
            assert_eq!(shim.effort(other, None), None, "{other}");
        }
        // A flag or ops/.env value wins over the default, for every model.
        let set = shim_with(&["claude", "--reasoning-effort", "medium"]);
        assert_eq!(set.effort("claude-opus-5-6", None), Some("medium"));
        assert_eq!(set.effort("claude-opus-5-5", None), Some("medium"));
        assert_eq!(set.effort("claude-opus-5-6", Some("max")), Some("max"));
        // The GPT default leaves the effort to the Codex CLI.
        let codex = shim_with(&["codex"]);
        assert_eq!(codex.effort("gpt-6.1-terra", None), None);
    }

    #[test]
    fn a_retired_launch_model_is_named_in_health_and_for_the_aliases() {
        let shim = shim_with(&["codex", "--model", "gpt-5.6-terra"]);
        assert_eq!(shim.config.model, "gpt-6.1-terra");
        let note = "OpenAI's retirement date for gpt-5.6-terra in Codex is 23 December 2026, so this shim serves gpt-6.1-terra in its place.";
        let health = noted(json!({"status": "ok"}), &shim.retired_in_use());
        assert_eq!(health, json!({"status": "ok", "note": note}));
        let notes = model_notes(shim.config.retired);
        assert_eq!(notes["extractor"], note);
        assert_eq!(notes["gpt-5.6-terra"], note);
        assert!(
            notes["gpt-5.6-sol"]
                .as_str()
                .unwrap()
                .contains("gpt-6.2-sol")
        );
        // A live launch model has no note of its own.
        let live = shim_with(&["codex"]);
        assert_eq!(
            noted(json!({"status": "ok"}), &live.retired_in_use()),
            json!({"status": "ok"})
        );
        let live = live.config.retired;
        assert!(model_notes(live).get("extractor").is_none());
        assert!(model_notes(live).get("gpt-5.6-terra").is_some());
    }

    /// A judge's model or the Console's override can be the only place a
    /// retired model is named: `/health` says so from that request on.
    #[test]
    fn a_retired_model_named_only_by_a_request_is_said_too() {
        let shim = shim_with(&["codex"]);
        for live in [None, Some("extractor"), Some("gpt-6.2-sol")] {
            shim.note_retired_request(live);
        }
        assert!(shim.retired_in_use().is_empty());
        shim.note_retired_request(Some("gpt-5.6-sol"));
        shim.note_retired_request(Some("gpt-5.6-sol"));
        let health = noted(json!({"status": "ok"}), &shim.retired_in_use());
        assert_eq!(
            health["note"],
            "OpenAI's retirement date for gpt-5.6-sol in Codex is 23 December 2026, so this shim serves gpt-6.2-sol in its place."
        );
        // The settings' own retired model comes first, each said once.
        let both = shim_with(&["codex", "--model", "gpt-5.6-terra"]);
        both.note_retired_request(Some("gpt-5.6-terra"));
        both.note_retired_request(Some("gpt-5.6-sol"));
        let ids: Vec<_> = both.retired_in_use().iter().map(|gone| gone.id).collect();
        assert_eq!(ids, ["gpt-5.6-terra", "gpt-5.6-sol"]);
        // The Claude shim answers a GPT name with its own model: no note.
        let claude = shim_with(&["claude"]);
        claude.note_retired_request(Some("gpt-5.6-sol"));
        assert!(claude.retired_in_use().is_empty());
    }

    #[tokio::test]
    async fn ignored_request_body_keeps_early_response_and_connection() {
        let shim = fixture_shim();
        for (method, path, status) in [
            ("POST", "/missing", 404),
            ("GET", "/models", 200),
            ("PUT", "/models", 501),
        ] {
            let (client, server) = tokio::io::duplex(4096);
            let shim = shim.clone();
            let connection = tokio::spawn(async move { serve_connection(shim, server).await });
            let (reader, mut writer) = tokio::io::split(client);
            let mut reader = BufReader::new(reader);
            writer
                .write_all(
                    format!(
                        "{method} {path} HTTP/1.1\r\nHost: fixture\r\nContent-Length: 2\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            // The completed response is the barrier: Python answers ignored
            // bodies immediately, including when their bytes are withheld.
            let body = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                response(&mut reader, status),
            )
            .await
            .unwrap();
            match status {
                404 => assert_eq!(body.as_slice(), br#"{"error": "not found"}"#),
                501 => assert!(
                    String::from_utf8(body)
                        .unwrap()
                        .contains("Unsupported method ('PUT')")
                ),
                _ => assert_eq!(
                    serde_json::from_slice::<Value>(&body).unwrap()["data"][0]["id"],
                    "fixture"
                ),
            }
            if status != 501 {
                // Python's unsupported-method reply explicitly closes.
                // Only now release the ignored body (invalid JSON on purpose),
                // followed by another request. Dropping Incoming closes this
                // connection before the second response; retaining it does not.
                writer
                    .write_all(b"!?GET /models HTTP/1.1\r\nHost: fixture\r\n\r\n")
                    .await
                    .unwrap();
                let body = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    response(&mut reader, 200),
                )
                .await
                .unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&body).unwrap()["data"][0]["id"],
                    "fixture"
                );
            }
            drop(reader);
            drop(writer);
            connection.await.unwrap().unwrap();
        }
    }

    /// A program's completion runs the CLI once; a browser's request to any
    /// route is answered without running it.
    #[cfg(unix)]
    #[tokio::test]
    async fn only_a_programs_request_runs_the_cli() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("shim-caller-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let (cli, runs) = (dir.join("claude"), dir.join("runs"));
        std::fs::write(
            &cli,
            format!(
                "#!/bin/sh\necho run >> '{}'\nprintf '{{\"result\":\"OK\"}}'\n",
                runs.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = config::parse(vec!["claude".into(), "--cli".into(), cli.into_os_string()])
            .unwrap()
            .unwrap();
        let shim = Arc::new(Shim {
            config,
            calls: Default::default(),
            // No answer kept yet: a served /health read would run the CLI.
            health: Default::default(),
            override_misses: Default::default(),
            unlisted_models: Default::default(),
            retired_requests: Default::default(),
        });
        let body = r#"{"messages":[{"role":"user","content":"hi"}]}"#;
        let ran = || {
            std::fs::read_to_string(&runs)
                .unwrap_or_default()
                .lines()
                .count()
        };
        for (method, path, headers, status, runs_after) in [
            (
                "POST",
                "/v1/chat/completions",
                "Host: 127.0.0.1\r\nOrigin: https://example.com\r\nContent-Type: text/plain\r\n",
                403,
                0,
            ),
            (
                "GET",
                "/health",
                "Host: pages.example.net\r\nAccept-Encoding: gzip, deflate\r\n",
                421,
                0,
            ),
            (
                "GET",
                "/v1/models",
                "Host: 127.0.0.1\r\nSec-Fetch-Site: cross-site\r\n",
                403,
                0,
            ),
            (
                "OPTIONS",
                "/health",
                "Host: 127.0.0.1\r\nOrigin: null\r\n",
                403,
                0,
            ),
            (
                "POST",
                "/v1/chat/completions",
                "Host: host.docker.internal:8082\r\nContent-Type: application/json\r\n",
                200,
                1,
            ),
            (
                "GET",
                "/health",
                "Host: 172.17.0.1:8082\r\nUser-Agent: curl/8.14.1\r\n",
                200,
                2,
            ),
        ] {
            let (client, server) = tokio::io::duplex(4096);
            let connection = tokio::spawn(serve_connection(shim.clone(), server));
            let (reader, mut writer) = tokio::io::split(client);
            let mut reader = BufReader::new(reader);
            let sent = if method == "POST" { body } else { "" };
            let head = format!(
                "{method} {path} HTTP/1.1\r\n{headers}Content-Length: {}\r\n\r\n{sent}",
                sent.len()
            );
            writer.write_all(head.as_bytes()).await.unwrap();
            let answer = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                response(&mut reader, status),
            )
            .await
            .unwrap();
            if status > 400 {
                let answer: Value = serde_json::from_slice(&answer).unwrap();
                assert!(answer["error"].is_string(), "{answer}");
            }
            assert_eq!(ran(), runs_after, "{method} {path}");
            drop((reader, writer));
            connection.await.unwrap().unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn ignored_request_body_deadline_closes_idle_and_trickling_connections() {
        for (path, status, trickle) in [
            ("/health", 200, false),
            ("/models", 200, true),
            ("/missing", 404, true),
        ] {
            let (mut client, server) = tokio::io::duplex(4096);
            let connection = tokio::spawn(serve_connection(fixture_shim(), server));
            client
                .write_all(
                    format!(
                        "GET {path} HTTP/1.1\r\nHost: fixture\r\nTransfer-Encoding: chunked\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            let (reader, mut writer) = tokio::io::split(client);
            let mut reader = BufReader::new(reader);
            // Reading the entire early response proves the request and drain
            // have started, without releasing the body or invoking a provider.
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                response(&mut reader, status),
            )
            .await
            .unwrap();
            for _ in 0..4 {
                tokio::time::advance(std::time::Duration::from_secs(1)).await;
                if trickle {
                    writer.write_all(b"1\r\nx\r\n").await.unwrap();
                    tokio::task::yield_now().await;
                }
                assert!(
                    !connection.is_finished(),
                    "closed before the drain deadline"
                );
            }
            tokio::time::advance(std::time::Duration::from_secs(1)).await;
            let mut remaining = Vec::new();
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                reader.read_to_end(&mut remaining),
            )
            .await
            .expect("ignored body must close at the deadline")
            .unwrap();
            assert!(remaining.is_empty());
            connection.await.unwrap().unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn transient_accept_errors_do_not_stop_the_server() {
        let mut attempts = 0;
        let mut reports = 0;
        let answer = super::retry_accept(
            || {
                attempts += 1;
                std::future::ready(if attempts < 3 {
                    Err(std::io::Error::other("temporary resource exhaustion"))
                } else {
                    Ok(42)
                })
            },
            |_| reports += 1,
        )
        .await;
        assert_eq!((answer, attempts, reports), (42, 3, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn persistent_accept_errors_back_off_and_limit_logs() {
        let mut attempts = vec![];
        let mut reports = vec![];
        let answer = super::retry_accept(
            || {
                attempts.push(tokio::time::Instant::now());
                std::future::ready(if attempts.len() <= 20 {
                    Err(std::io::Error::other("persistent resource exhaustion"))
                } else {
                    Ok(42)
                })
            },
            |_| reports.push(tokio::time::Instant::now()),
        )
        .await;
        assert_eq!(answer, 42);
        let delays: Vec<_> = attempts
            .windows(2)
            .map(|a| (a[1] - a[0]).as_millis())
            .collect();
        assert_eq!(&delays[..7], &[100, 200, 400, 800, 1600, 3200, 5000]);
        assert!(delays[7..].iter().all(|&delay| delay == 5000));
        assert_eq!(reports.len(), 3);
        assert!(
            reports
                .windows(2)
                .all(|a| a[1] - a[0] >= std::time::Duration::from_secs(30))
        );
    }

    #[tokio::test]
    async fn completion_body_is_read_up_to_its_limit_and_no_further() {
        let at_limit = Full::new(Bytes::from(vec![b' '; MAX_COMPLETION_BODY]));
        assert!(matches!(
            read_completion_body(at_limit).await,
            BodyRead::Read(raw) if raw.len() == MAX_COMPLETION_BODY
        ));
        let over = Full::new(Bytes::from(vec![b' '; MAX_COMPLETION_BODY + 1]));
        assert!(matches!(
            read_completion_body(over).await,
            BodyRead::TooLarge
        ));
    }

    #[tokio::test]
    async fn an_oversized_completion_request_gets_413() {
        let shim = fixture_shim();
        let (client, server) = tokio::io::duplex(64 * 1024);
        let connection = tokio::spawn(async move { serve_connection(shim, server).await });
        let (reader, mut writer) = tokio::io::split(client);
        let mut reader = BufReader::new(reader);
        let length = MAX_COMPLETION_BODY + 1;
        // The server stops reading at the limit, so the writer runs apart
        // from the reader and is dropped once the answer is in.
        let sender = tokio::spawn(async move {
            writer
                .write_all(
                    format!(
                        "POST /v1/chat/completions HTTP/1.1\r\nHost: fixture\r\n\
                         Content-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await?;
            writer.write_all(&vec![b' '; length]).await
        });
        let body = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            response(&mut reader, 413),
        )
        .await
        .unwrap();
        let error = serde_json::from_slice::<Value>(&body).unwrap()["error"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(error.contains("request body exceeds"), "{error}");
        sender.abort();
        connection.abort();
    }
}
