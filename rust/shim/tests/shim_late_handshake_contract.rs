// #2320: a client whose server/discover probe passes its bound while the
// shim waits for the daemon falls back to a legacy initialize on the same
// connection. That session must be served as an initialize-first session
// is, in each daemon state: reachable, unreachable, and coming up later.
// Fixed upstream in rmcp 3.5.1 (rust-sdk PR 1248); red on the 3.5.0 pin.
mod common;
use common::*;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Duration;

fn discover() -> Value {
    json!({"jsonrpc":"2.0","id":"probe","method":"server/discover","params":{"_meta":meta()}})
}
fn initialize() -> Value {
    json!({"jsonrpc":"2.0","id":"open","method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"late-handshake","version":"1"}}})
}
fn initialized() -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/initialized"})
}
fn request(id: &str, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}
/// The answer to `id`; notifications seen on the way are returned too.
fn answer(shim: &Shim, id: &str) -> (Value, Vec<Value>) {
    let mut notifications = Vec::new();
    loop {
        let frame = shim.receive();
        if frame["id"] == id {
            return (frame, notifications);
        }
        if frame.get("id").is_none() {
            notifications.push(frame);
        }
    }
}
fn ask(shim: &mut Shim, frame: Value) -> Value {
    let id = frame["id"].as_str().unwrap().to_owned();
    shim.send(frame);
    answer(shim, &id).0
}

/// The field sequence: the probe is sent first and the legacy initialize
/// after the client's bound, both before the shim reads either.
fn start_late(url: &str) -> (Shim, Value) {
    let mut shim = Shim::start(url);
    shim.send(discover());
    shim.send(initialize());
    let (open, _) = answer(&shim, "open");
    shim.send(initialized());
    (shim, open)
}
fn start_initialize_first(url: &str) -> (Shim, Value) {
    let mut shim = Shim::start(url);
    shim.send(initialize());
    let (open, _) = answer(&shim, "open");
    shim.send(initialized());
    (shim, open)
}
fn read_call(id: &str) -> Value {
    request(id, "tools/call", json!({"name":"read","arguments":{}}))
}
fn down(fixture: &Fixture) {
    fixture.health_enabled.store(false, Ordering::SeqCst);
    fixture.mcp_enabled.store(false, Ordering::SeqCst);
}
fn up(fixture: &Fixture) {
    fixture.health_enabled.store(true, Ordering::SeqCst);
    fixture.mcp_enabled.store(true, Ordering::SeqCst);
}
/// A new-protocol session that probed first: every request carries the
/// envelope, and the shim's answer to the probe is all it needs to open.
fn start_modern_after_probe(url: &str) -> Shim {
    let mut shim = Shim::start(url);
    let probe = ask(&mut shim, discover());
    assert!(probe.get("result").is_some(), "{probe}");
    shim
}
fn modern_list(id: &str) -> Value {
    request(id, "tools/list", json!({"_meta":meta()}))
}
/// Both sessions start at once, so the startup waits overlap.
fn both(url: &str) -> ((Shim, Value), (Shim, Value)) {
    let late_url = url.to_owned();
    let late = std::thread::spawn(move || start_late(&late_url));
    let first = start_initialize_first(url);
    (late.join().unwrap(), first)
}

#[test]
fn reachable_daemon_late_session_matches_initialize_first() {
    let fixture = Fixture::start();
    let ((mut late, late_open), (mut first, first_open)) = both(&fixture.url);
    assert_eq!(late_open["result"], first_open["result"]);
    for frame in [
        request("list", "tools/list", json!({})),
        read_call("call"),
        request("ping", "ping", json!({})),
    ] {
        let got = ask(&mut late, frame.clone());
        assert_eq!(got, ask(&mut first, frame.clone()), "{frame}");
        assert!(got.get("result").is_some(), "{got}");
    }
    assert!(late.finish().is_empty());
    assert!(first.finish().is_empty());
}

#[test]
fn unreachable_daemon_late_session_lists_tools_and_refuses_calls_with_the_cause() {
    let fixture = Fixture::start();
    down(&fixture);
    let ((mut late, late_open), (mut first, first_open)) = both(&fixture.url);
    assert_eq!(late_open["result"], first_open["result"]);
    let list = ask(&mut late, request("list", "tools/list", json!({})));
    assert_eq!(
        list,
        ask(&mut first, request("list", "tools/list", json!({})))
    );
    assert!(list["result"]["tools"].is_array(), "{list}");
    let started = std::time::Instant::now();
    let refused = ask(&mut late, read_call("call"));
    assert!(started.elapsed() < Duration::from_secs(10), "the call hung");
    assert_eq!(
        refused["error"]["message"],
        pseudolife_stdio::lifecycle::DAEMON_UNREACHABLE_MESSAGE
    );
    assert_eq!(
        refused["error"]["data"]["operation_outcome"],
        "not_dispatched"
    );
    assert_eq!(refused, ask(&mut first, read_call("call")));
    let ping = request("ping", "ping", json!({}));
    assert_eq!(ask(&mut late, ping.clone()), ask(&mut first, ping));
    assert!(late.finish().is_empty());
    assert!(first.finish().is_empty());
}

#[test]
fn late_session_gets_its_tools_when_the_daemon_comes_up() {
    let fixture = Fixture::start();
    down(&fixture);
    let modern_url = fixture.url.clone();
    let modern = std::thread::spawn(move || start_modern_after_probe(&modern_url));
    let ((mut late, _), (mut first, _)) = both(&fixture.url);
    let mut modern = modern.join().unwrap();
    for shim in [&mut late, &mut first] {
        let list = ask(shim, request("list", "tools/list", json!({})));
        assert_eq!(list["result"]["tools"], json!([]), "{list}");
    }
    let list = ask(&mut modern, modern_list("list"));
    assert_eq!(list["result"]["tools"], json!([]), "{list}");
    up(&fixture);
    // The recovery watcher's first probe is 1 s after the outage was seen.
    for shim in [&late, &first] {
        let pushed = shim
            .output
            .recv_timeout(Duration::from_secs(20))
            .expect("a tool-list change once the daemon answers");
        assert_eq!(pushed["method"], "notifications/tools/list_changed");
    }
    let relist = request("relist", "tools/list", json!({}));
    let got = ask(&mut late, relist.clone());
    assert_eq!(got, ask(&mut first, relist));
    assert_eq!(got["result"]["tools"][0]["name"], "fixture", "{got}");
    let call = ask(&mut late, read_call("call"));
    assert_eq!(call, ask(&mut first, read_call("call")));
    assert!(call.get("result").is_some(), "{call}");
    // The probe's answer did not stand in for the session: the new-protocol
    // session that probed first lists the daemon's tools too, once its own
    // recovery watcher has seen the daemon (each shim process has one, on
    // the same 1, 2, 5, 10 s backoff, so it may trail the other two).
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut attempt = 0;
    let relisted = loop {
        attempt += 1;
        let relisted = ask(&mut modern, modern_list(&format!("relist-{attempt}")));
        if relisted["result"]["tools"][0]["name"] == "fixture" {
            break relisted;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the new-protocol session never listed the daemon's tools: {relisted}"
        );
        std::thread::sleep(Duration::from_millis(250));
    };
    assert!(relisted.get("result").is_some(), "{relisted}");
    assert!(late.finish().is_empty());
    assert!(first.finish().is_empty());
    modern.finish();
}

// rmcp 3.5.1 to 3.12.0 end the connection on a client notification between
// an answered probe and the first lifecycle request (rust-sdk PR 1506, fixed in
// rmcp 3.12.1); the shim's frame layer holds such notifications until that
// request. Sequences 2 to 4 are red on plain 3.5.1.
fn cancel_probe() -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"probe","reason":"discover timed out"}})
}
fn roots_changed() -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"})
}
/// #2320's four sequences, each sent whole before the shim reads any of it;
/// `true` marks a legacy session, opened by `initialize`.
fn sequences() -> [(&'static str, Vec<Value>, bool); 4] {
    [
        (
            "probe, initialize",
            vec![discover(), initialize(), initialized()],
            true,
        ),
        (
            "probe, cancel, initialize",
            vec![discover(), cancel_probe(), initialize(), initialized()],
            true,
        ),
        (
            "probe, cancel, new-protocol request",
            vec![discover(), cancel_probe()],
            false,
        ),
        (
            "probe, roots changed, new-protocol request",
            vec![discover(), roots_changed()],
            false,
        ),
    ]
}
fn list(id: &str, legacy: bool) -> Value {
    if legacy {
        request(id, "tools/list", json!({}))
    } else {
        modern_list(id)
    }
}
fn serve_every_sequence(fixture: &Fixture) {
    std::thread::scope(|scope| {
        for (label, frames, legacy) in sequences() {
            // Named, so a failure names its sequence.
            let named = std::thread::Builder::new().name(label.to_owned());
            named
                .spawn_scoped(scope, move || {
                    let mut shim = Shim::start(&fixture.url);
                    for frame in frames {
                        shim.send(frame);
                    }
                    let listed = ask(&mut shim, list("list", legacy));
                    assert!(listed["result"]["tools"].is_array(), "{label}: {listed}");
                    // Still running: the same connection answers again.
                    let again = ask(&mut shim, list("again", legacy));
                    assert!(again["result"]["tools"].is_array(), "{label}: {again}");
                    let left = shim.finish();
                    assert!(left.is_empty(), "{label}: {left:?}");
                })
                .unwrap();
        }
    });
}

#[test]
fn every_probe_sequence_is_served_with_the_daemon_reachable() {
    serve_every_sequence(&Fixture::start());
}

#[test]
fn every_probe_sequence_is_served_with_the_daemon_unreachable() {
    let fixture = Fixture::start();
    down(&fixture);
    serve_every_sequence(&fixture);
}

#[test]
fn a_new_protocol_request_reusing_the_probe_id_is_not_cancelled_by_the_probe_cancel() {
    // That the hold drops the cancel, rather than passing it on after the
    // opener, is proven by the unit test
    // `a_cancel_after_the_probe_is_dropped_not_passed_after_the_opener`: a
    // passed-on cancel would fail this test only when rmcp reads it before the
    // listing finishes, which is timing. This test adds the real binary: the
    // sequence is served and the request reusing the id is answered.
    let fixture = Fixture::start();
    let mut shim = Shim::start(&fixture.url);
    shim.send(discover());
    shim.send(cancel_probe());
    shim.send(modern_list("probe"));
    // The probe's own answer comes first under the same id.
    let (probe, _) = answer(&shim, "probe");
    assert!(probe["result"].get("tools").is_none(), "{probe}");
    let (listed, _) = answer(&shim, "probe");
    assert_eq!(listed["result"]["tools"][0]["name"], "fixture", "{listed}");
    assert!(shim.finish().is_empty());
}

// rmcp 3.5.0 opened the session at a request with a complete envelope at an
// unsupported version and served what followed; 3.5.1 refuses it inline and
// stays in its pre-lifecycle loop, so the hold covers that window too. These
// three tests go with the hold when the pin reaches rmcp 3.12.1 (#2328).
fn unsupported_list(id: &str) -> Value {
    let mut meta = meta();
    meta["io.modelcontextprotocol/protocolVersion"] = json!("2099-01-01");
    request(id, "tools/list", json!({"_meta":meta}))
}

#[test]
fn a_notification_after_an_unsupported_version_refusal_does_not_end_the_session() {
    let fixture = Fixture::start();
    let mut shim = Shim::start(&fixture.url);
    shim.send(unsupported_list("odd"));
    shim.send(roots_changed());
    let (refused, _) = answer(&shim, "odd");
    assert_eq!(refused["error"]["code"], -32022, "{refused}");
    let listed = ask(&mut shim, modern_list("list"));
    assert_eq!(listed["result"]["tools"][0]["name"], "fixture", "{listed}");
    let again = ask(&mut shim, modern_list("again"));
    assert!(again["result"]["tools"].is_array(), "{again}");
    assert!(shim.finish().is_empty());
}

#[test]
fn a_notification_after_an_incomplete_envelope_ends_the_connection_as_before() {
    // Near miss: rmcp 3.5.0 ended this connection too, so the hold opens no
    // window and the notification reaches rmcp as it always did.
    let fixture = Fixture::start();
    let mut shim = Shim::start(&fixture.url);
    // Nothing is written after the notification: the shim may already have
    // exited, and stdout closing is the outcome under test.
    shim.send(request("bare", "tools/list", json!({})));
    shim.send(roots_changed());
    let mut frames = Vec::new();
    while let Ok(frame) = shim.output.recv_timeout(Duration::from_secs(12)) {
        frames.push(frame);
    }
    // Every frame, as the master binary (rmcp 3.5.0) wrote them for this
    // sequence on the Linux dev box.
    assert_eq!(
        frames,
        [
            json!({"jsonrpc":"2.0","id":"bare","error":{"code":-32602,"message":"request _meta is missing or has malformed required fields: io.modelcontextprotocol/protocolVersion, io.modelcontextprotocol/clientCapabilities"}})
        ]
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !shim.stderr().contains("downstream MCP startup failed") {
        assert!(std::time::Instant::now() < deadline, "{}", shim.stderr());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_notification_after_a_supported_new_protocol_request_passes_as_before() {
    // Near miss: that request opens the session, so nothing is held.
    let fixture = Fixture::start();
    let mut shim = Shim::start(&fixture.url);
    // Every frame, as the master binary (rmcp 3.5.0) wrote them for this
    // sequence on the Linux dev box.
    let listing = |id: &str| json!({"jsonrpc":"2.0","id":id,"result":{"cacheScope":"private","resultType":"complete","tools":[{"inputSchema":{"type":"object"},"name":"fixture"}],"ttlMs":0,"_meta":{"io.modelcontextprotocol/serverInfo":{"name":"pseudolife-memory","version":""}}}});
    shim.send(modern_list("first"));
    assert_eq!(shim.receive(), listing("first"));
    shim.send(roots_changed());
    shim.send(modern_list("list"));
    assert_eq!(shim.receive(), listing("list"));
    assert!(shim.finish().is_empty());
}
