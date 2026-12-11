//! #2320: a connection that opened with `server/discover` and then fell back
//! to a legacy `initialize` is served like a connection that opened with
//! `initialize`. In process, over in-memory duplex streams: no child
//! process, pipe, socket or clock.
use super::WireCompatibility;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt, model::*, service::RequestContext};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

/// Answers that show what the handler saw: the version it was served
/// under and the request metadata it was given.
#[derive(Clone)]
struct Echo {
    /// The version this handler's own `initialize` answers with.
    initialize_answer: Option<ProtocolVersion>,
}

fn echo(context: &RequestContext<RoleServer>) -> Value {
    json!({
        "version": context.protocol_version().map(|version| version.as_str().to_owned()),
        "meta": context.meta,
    })
}

impl ServerHandler for Echo {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
        .with_protocol_version(ProtocolVersion::V_2025_11_25)
        .with_server_info(Implementation::new("echo", "1"))
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        context.peer.set_peer_info(request.clone());
        let mut answer = self.negotiate_initialize(&request)?;
        if let Some(version) = &self.initialize_answer {
            answer.protocol_version = version.clone();
        }
        Ok(answer)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tool = serde_json::from_value::<Tool>(json!({
            "name": "echo",
            "description": echo(&context).to_string(),
            "inputSchema": {"type": "object"},
        }))
        .unwrap();
        Ok(ListToolsResult::with_all_items(vec![tool]))
    }

    async fn call_tool(
        &self,
        _: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        Ok(CallToolResult::success(vec![ContentBlock::text(echo(&context).to_string())]).into())
    }

    async fn on_custom_request(
        &self,
        _: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        Ok(CustomResult(echo(&context)))
    }
}

struct Session {
    send: DuplexStream,
    read: BufReader<DuplexStream>,
}

impl Session {
    fn start(handler: Echo) -> Self {
        let (send, input) = tokio::io::duplex(64 * 1024);
        let (output, read) = tokio::io::duplex(64 * 1024);
        let transport = rmcp::transport::async_rw::AsyncRwTransport::new_server(input, output);
        tokio::spawn(async move {
            if let Ok(service) = WireCompatibility(handler).serve(transport).await {
                let _ = service.waiting().await;
            }
        });
        Self {
            send,
            read: BufReader::new(read),
        }
    }
    async fn send(&mut self, frame: &Value) {
        self.send
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn receive(&mut self) -> Value {
        let mut line = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.read.read_line(&mut line),
        )
        .await
        .expect("an answer within the safety bound")
        .unwrap();
        serde_json::from_str(&line).unwrap()
    }
    /// Send a request and return its answer, skipping notifications.
    async fn answer(&mut self, frame: &Value) -> Value {
        self.send(frame).await;
        loop {
            let reply = self.receive().await;
            if reply.get("id") == frame.get("id") {
                return reply;
            }
        }
    }
}

fn envelope() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "parity", "version": "1"},
    })
}
fn discover() -> Value {
    json!({"jsonrpc":"2.0","id":"probe","method":"server/discover","params":{"_meta":envelope()}})
}
fn initialize(id: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"parity","version":"1"}}})
}
fn initialized() -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/initialized"})
}
fn request(id: &str, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}
fn call(id: &str, meta: Option<Value>) -> Value {
    let mut params = json!({"name":"echo","arguments":{}});
    if let Some(meta) = meta {
        params["_meta"] = meta;
    }
    request(id, "tools/call", params)
}
/// What the handler saw for a `tools/call` answer from [`Echo`].
fn seen(answer: &Value) -> Value {
    serde_json::from_str(
        answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("not a served call: {answer}")),
    )
    .unwrap()
}

/// Today's refusal on a connection that negotiated 2026-07-28 and then sent
/// a request without the envelope: the shim's text, the daemon's wording.
const REWRITTEN_BOTH: &str = "params._meta is missing the required envelope key(s): io.modelcontextprotocol/protocolVersion, io.modelcontextprotocol/clientCapabilities";

/// Opened with `initialize`: the session the late one must match.
async fn initialize_first(handler: Echo) -> (Session, Value) {
    let mut session = Session::start(handler);
    let answer = session.answer(&initialize("open")).await;
    session.send(&initialized()).await;
    (session, answer)
}
/// Opened with a `server/discover` probe that the client then gave up on,
/// falling back to a legacy `initialize` on the same connection.
async fn discover_first(handler: Echo) -> (Session, Value) {
    let mut session = Session::start(handler);
    session.send(&discover()).await;
    let answer = session.answer(&initialize("open")).await;
    session.send(&initialized()).await;
    (session, answer)
}

fn plain() -> Echo {
    Echo {
        initialize_answer: None,
    }
}

/// Every request kind rmcp 3.5.1 decodes for a server, one row each, plus
/// the client notifications (which carry no answer; a ping after them must
/// still be answered alike). A kind missing here is a kind not covered.
fn kinds() -> Vec<(&'static str, Value)> {
    vec![
        ("ping", json!({})),
        ("tools/list", json!({})),
        ("tools/call", json!({"name":"echo","arguments":{}})),
        ("prompts/list", json!({})),
        ("prompts/get", json!({"name":"absent"})),
        ("resources/list", json!({})),
        ("resources/templates/list", json!({})),
        ("resources/read", json!({"uri":"memory://absent"})),
        ("resources/subscribe", json!({"uri":"memory://absent"})),
        ("resources/unsubscribe", json!({"uri":"memory://absent"})),
        (
            "completion/complete",
            json!({"ref":{"type":"ref/prompt","name":"absent"},"argument":{"name":"a","value":"b"}}),
        ),
        ("logging/setLevel", json!({"level":"info"})),
        (
            "subscriptions/listen",
            json!({"notifications":{"toolsListChanged":true}}),
        ),
        ("tasks/get", json!({"taskId":"absent"})),
        (
            "tasks/update",
            json!({"taskId":"absent","inputResponses":{}}),
        ),
        ("tasks/cancel", json!({"taskId":"absent"})),
        ("x-pseudolife/custom", json!({})),
        // A probe sent again once the session is open.
        ("server/discover", json!({"_meta":envelope()})),
    ]
}

#[tokio::test]
async fn a_late_legacy_initialize_serves_every_kind_as_an_initialize_first_session() {
    let (mut late, late_open) = discover_first(plain()).await;
    let (mut first, first_open) = initialize_first(plain()).await;
    assert_eq!(late_open, first_open, "both initialize answers agree");
    assert_eq!(late_open["result"]["protocolVersion"], "2025-11-25");
    for (method, params) in kinds() {
        let frame = request(method, method, params);
        let expected = first.answer(&frame).await;
        let got = late.answer(&frame).await;
        assert_eq!(
            got, expected,
            "{method} differs from an initialize-first session"
        );
    }
    for notification in [
        initialized(),
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"gone","reason":"bound"}}),
        json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":1,"progress":1}}),
        json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}),
    ] {
        late.send(&notification).await;
        first.send(&notification).await;
        let barrier = request("barrier", "ping", json!({}));
        assert_eq!(late.answer(&barrier).await, first.answer(&barrier).await);
    }
}

#[tokio::test]
async fn the_late_session_is_served_under_the_version_initialize_negotiated() {
    let (mut late, _) = discover_first(plain()).await;
    let seen = seen(&late.answer(&call("call", None)).await);
    assert_eq!(seen["version"], "2025-11-25");
    // Nothing the client did not send is added to what the handler sees.
    assert_eq!(seen["meta"], json!({}));
}

#[tokio::test]
async fn envelope_keys_in_a_late_session_are_handled_as_in_an_initialize_first_one() {
    let (mut late, _) = discover_first(plain()).await;
    let (mut first, _) = initialize_first(plain()).await;
    for frame in [
        // A progress token is not an envelope key.
        call("progress", Some(json!({"progressToken":7}))),
        // One envelope key without the other.
        request(
            "partial",
            "tools/list",
            json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"2025-11-25"}}),
        ),
        request(
            "partial-call",
            "tools/call",
            json!({"name":"echo","arguments":{},"_meta":{"io.modelcontextprotocol/clientCapabilities":{}}}),
        ),
    ] {
        let got = late.answer(&frame).await;
        assert_eq!(got, first.answer(&frame).await, "{frame}");
    }
}

#[tokio::test]
async fn a_late_initialize_is_negotiated_as_an_initialize_first_one() {
    // A handler whose own answer names the new protocol: rmcp negotiates
    // the answer down to the legacy version the client asked for, the late
    // session gets the same answer as an initialize-first one, and every
    // request is served under the version that answer names (T2).
    let over = || Echo {
        initialize_answer: Some(ProtocolVersion::V_2026_07_28),
    };
    let (mut late, late_open) = discover_first(over()).await;
    let (mut first, first_open) = initialize_first(over()).await;
    assert_eq!(late_open, first_open);
    let negotiated = &late_open["result"]["protocolVersion"];
    assert_eq!(negotiated, "2025-11-25");
    let got = late.answer(&call("call", None)).await;
    assert_eq!(got, first.answer(&call("call", None)).await);
    assert_eq!(&seen(&got)["version"], negotiated, "{got}");
}

#[tokio::test]
async fn a_request_without_the_envelope_before_any_lifecycle_is_refused_naming_the_missing_keys() {
    let mut probe = Session::start(plain());
    assert!(probe.answer(&discover()).await.get("result").is_some());
    for (frame, keys) in [
        (
            request("bare", "tools/list", json!({})),
            &[
                "io.modelcontextprotocol/protocolVersion",
                "io.modelcontextprotocol/clientCapabilities",
            ][..],
        ),
        (
            request(
                "partial",
                "tools/list",
                json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}),
            ),
            &["io.modelcontextprotocol/clientCapabilities"][..],
        ),
    ] {
        let refused = probe.answer(&frame).await;
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
        let message = refused["error"]["message"].as_str().unwrap();
        for key in keys {
            assert!(message.contains(key), "{message} does not name {key}");
        }
    }
    // A ping before any lifecycle is answered as on a connection that never
    // sent a probe.
    let ping = request("ping", "ping", json!({}));
    let mut unprobed = Session::start(plain());
    assert_eq!(probe.answer(&ping).await, unprobed.answer(&ping).await);
}

#[tokio::test]
async fn after_a_refusal_before_any_lifecycle_either_lifecycle_can_still_open() {
    let refused_after_probe = || async {
        let mut session = Session::start(plain());
        session.answer(&discover()).await;
        let refused = session
            .answer(&request("bare", "tools/list", json!({})))
            .await;
        assert_eq!(refused["error"]["code"], -32602, "{refused}");
        session
    };
    // A legacy initialize then opens a legacy session, served as one that
    // opened with initialize.
    let mut legacy = refused_after_probe().await;
    let (mut first, first_open) = initialize_first(plain()).await;
    assert_eq!(legacy.answer(&initialize("open")).await, first_open);
    legacy.send(&initialized()).await;
    for frame in [request("list", "tools/list", json!({})), call("call", None)] {
        assert_eq!(legacy.answer(&frame).await, first.answer(&frame).await);
    }
    assert_eq!(
        seen(&legacy.answer(&call("again", None)).await)["version"],
        "2025-11-25"
    );
    // A request with the envelope opens a new-protocol session instead,
    // served under that version and refusing a request without the
    // envelope with today's text.
    let mut modern = refused_after_probe().await;
    let served = modern.answer(&call("call", Some(envelope()))).await;
    assert_eq!(seen(&served)["version"], "2026-07-28");
    let bare = modern.answer(&call("bare", None)).await;
    assert_eq!(
        bare["error"],
        json!({"code":-32602,"message":REWRITTEN_BOTH})
    );
}

#[tokio::test]
async fn a_connection_that_negotiated_the_new_protocol_keeps_todays_refusal() {
    // Opened by a request with the envelope, directly or after a probe: a
    // later request without it gets today's rewritten text.
    let mut direct = Session::start(plain());
    let mut probed = Session::start(plain());
    assert!(probed.answer(&discover()).await.get("result").is_some());
    for session in [&mut direct, &mut probed] {
        let served = session.answer(&call("first", Some(envelope()))).await;
        assert_eq!(seen(&served)["version"], "2026-07-28");
        let bare = session
            .answer(&request("bare", "tools/list", json!({})))
            .await;
        assert_eq!(
            bare["error"],
            json!({"code":-32602,"message":REWRITTEN_BOTH})
        );
        let partial = session
            .answer(&request(
                "partial",
                "tools/list",
                json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}),
            ))
            .await;
        assert_eq!(
            partial["error"],
            json!({"code":-32602,"message":"params._meta is missing the required envelope key(s): io.modelcontextprotocol/clientCapabilities"})
        );
        let ping = session.answer(&request("ping", "ping", json!({}))).await;
        assert_eq!(ping["error"]["code"], -32602, "{ping}");
    }
}

#[tokio::test]
async fn a_second_initialize_and_a_new_connection_behave_as_today() {
    let (mut late, open) = discover_first(plain()).await;
    let (mut first, first_open) = initialize_first(plain()).await;
    // A second initialize is answered alike on both kinds of connection,
    // and the late session stays served afterwards.
    assert_eq!(
        late.answer(&initialize("again")).await,
        first.answer(&initialize("again")).await
    );
    assert_eq!(open, first_open);
    let frame = request("list", "tools/list", json!({}));
    assert_eq!(late.answer(&frame).await, first.answer(&frame).await);
    // Nothing carries over to a new connection.
    let mut fresh = Session::start(plain());
    assert!(fresh.answer(&discover()).await.get("result").is_some());
    let refused = fresh
        .answer(&request("bare", "tools/list", json!({})))
        .await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
}
