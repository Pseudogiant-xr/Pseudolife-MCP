use super::*;
use serde_json::json;

fn hold() -> BootstrapHold {
    BootstrapHold::new(Cow::Borrowed(ProtocolVersion::KNOWN_VERSIONS))
}
fn line(value: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(value).unwrap();
    bytes.push(b'\n');
    bytes
}
/// What the layer passes on for `value`.
fn pass(hold: &mut BootstrapHold, value: Value) -> Vec<u8> {
    hold.frame(&value, line(&value))
}
fn envelope() -> Value {
    json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}})
}
fn discover() -> Value {
    json!({"jsonrpc":"2.0","id":"probe","method":"server/discover","params":{"_meta":envelope()}})
}
fn initialize() -> Value {
    json!({"jsonrpc":"2.0","id":"open","method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"hold","version":"1"}}})
}
fn modern(id: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/list","params":{"_meta":envelope()}})
}
fn roots(n: usize) -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed","params":{"_meta":{"n":n}}})
}
fn cancel() -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"probe"}})
}
fn joined(values: &[Value]) -> Vec<u8> {
    values.iter().flat_map(line).collect()
}

#[test]
fn a_connection_that_never_probed_passes_notifications_as_today() {
    let mut hold = hold();
    for value in [roots(0), cancel(), roots(1)] {
        assert_eq!(pass(&mut hold, value.clone()), line(&value));
    }
    assert_eq!(pass(&mut hold, initialize()), line(&initialize()));
    assert_eq!(pass(&mut hold, roots(2)), line(&roots(2)));
}

#[test]
fn notifications_after_a_probe_follow_the_legacy_initialize_in_order() {
    let mut hold = hold();
    assert_eq!(pass(&mut hold, discover()), line(&discover()));
    assert!(pass(&mut hold, roots(0)).is_empty());
    assert!(pass(&mut hold, roots(1)).is_empty());
    assert_eq!(
        pass(&mut hold, initialize()),
        joined(&[initialize(), roots(0), roots(1)])
    );
}

#[test]
fn notifications_after_a_probe_follow_the_first_new_protocol_request() {
    let mut hold = hold();
    pass(&mut hold, discover());
    assert!(pass(&mut hold, roots(0)).is_empty());
    assert_eq!(
        pass(&mut hold, modern("list")),
        joined(&[modern("list"), roots(0)])
    );
}

#[test]
fn requests_that_leave_rmcps_loop_open_do_not_release_the_hold() {
    let mut hold = hold();
    pass(&mut hold, discover());
    pass(&mut hold, roots(0));
    let unsupported = json!({"jsonrpc":"2.0","id":"odd","method":"tools/list","params":{"_meta":{
        "io.modelcontextprotocol/protocolVersion":"2099-01-01","io.modelcontextprotocol/clientCapabilities":{}}}});
    for value in [
        json!({"jsonrpc":"2.0","id":"ping","method":"ping"}),
        json!({"jsonrpc":"2.0","id":"ping","method":"ping","params":{"_meta":envelope()}}),
        json!({"jsonrpc":"2.0","id":"bare","method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":"half","method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}),
        unsupported,
        discover(),
        // `initialize` by name only, which rmcp cannot read as one.
        json!({"jsonrpc":"2.0","id":"bad","method":"initialize","params":{"protocolVersion":7}}),
        json!({"jsonrpc":"2.0","id":"answer","result":{}}),
    ] {
        assert_eq!(pass(&mut hold, value.clone()), line(&value), "{value}");
    }
    assert_eq!(
        pass(&mut hold, initialize()),
        joined(&[initialize(), roots(0)])
    );
}

fn unsupported(id: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/list","params":{"_meta":{
        "io.modelcontextprotocol/protocolVersion":"2099-01-01","io.modelcontextprotocol/clientCapabilities":{}}}})
}

#[test]
fn an_unsupported_version_opens_the_window_without_a_probe() {
    let mut hold = hold();
    assert_eq!(
        pass(&mut hold, unsupported("odd")),
        line(&unsupported("odd"))
    );
    assert!(pass(&mut hold, roots(0)).is_empty());
    assert!(pass(&mut hold, cancel()).is_empty());
    assert_eq!(
        pass(&mut hold, modern("list")),
        joined(&[modern("list"), roots(0)])
    );
}

#[test]
fn ping_and_an_incomplete_envelope_without_a_probe_open_no_window() {
    for first in [
        json!({"jsonrpc":"2.0","id":"ping","method":"ping"}),
        json!({"jsonrpc":"2.0","id":"ping","method":"ping","params":{"_meta":envelope()}}),
        json!({"jsonrpc":"2.0","id":"bare","method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":"half","method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2099-01-01"}}}),
    ] {
        let mut hold = hold();
        assert_eq!(pass(&mut hold, first.clone()), line(&first));
        assert_eq!(pass(&mut hold, roots(0)), line(&roots(0)), "{first}");
    }
}

#[test]
fn a_supported_version_without_a_probe_opens_the_session_and_holds_nothing() {
    let mut hold = hold();
    assert_eq!(pass(&mut hold, modern("list")), line(&modern("list")));
    assert_eq!(pass(&mut hold, roots(0)), line(&roots(0)));
    assert_eq!(
        pass(&mut hold, unsupported("odd")),
        line(&unsupported("odd"))
    );
    assert_eq!(pass(&mut hold, roots(1)), line(&roots(1)));
}

#[test]
fn a_version_the_handler_does_not_negotiate_does_not_open_the_session() {
    let mut hold = BootstrapHold::new(Cow::Owned(vec![ProtocolVersion::V_2025_11_25]));
    pass(&mut hold, discover());
    pass(&mut hold, roots(0));
    assert_eq!(pass(&mut hold, modern("list")), line(&modern("list")));
    assert_eq!(
        pass(&mut hold, initialize()),
        joined(&[initialize(), roots(0)])
    );
}

#[test]
fn after_the_opener_notifications_pass_and_a_later_probe_holds_nothing() {
    for opener in [initialize(), modern("list")] {
        let mut hold = hold();
        pass(&mut hold, discover());
        pass(&mut hold, opener);
        assert_eq!(pass(&mut hold, roots(0)), line(&roots(0)));
        assert_eq!(pass(&mut hold, cancel()), line(&cancel()));
        assert_eq!(pass(&mut hold, discover()), line(&discover()));
        assert_eq!(pass(&mut hold, roots(1)), line(&roots(1)));
    }
}

#[test]
fn a_cancel_after_the_probe_is_dropped_not_passed_after_the_opener() {
    // The opener reuses the probe's id: a cancel passed on after it would
    // cancel the opener, and the probe it named is already answered.
    let mut hold = hold();
    pass(&mut hold, discover());
    assert!(pass(&mut hold, cancel()).is_empty());
    pass(&mut hold, roots(0));
    assert_eq!(
        pass(&mut hold, modern("probe")),
        joined(&[modern("probe"), roots(0)])
    );
}

#[test]
fn past_the_frame_cap_the_oldest_held_notification_is_dropped() {
    let mut hold = hold();
    pass(&mut hold, discover());
    for n in 0..MAX_HELD_FRAMES + 3 {
        assert!(pass(&mut hold, roots(n)).is_empty());
    }
    assert_eq!(hold.dropped, 3);
    let kept: Vec<Value> = (3..MAX_HELD_FRAMES + 3).map(roots).collect();
    let mut expected = line(&initialize());
    expected.extend(joined(&kept));
    assert_eq!(pass(&mut hold, initialize()), expected);
}

#[test]
fn past_the_byte_cap_the_oldest_held_notification_is_dropped() {
    let big = |n: usize| json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"n":n,"pad":"x".repeat(MAX_HELD_BYTES / 3)}});
    let mut hold = hold();
    pass(&mut hold, discover());
    for n in 0..4 {
        pass(&mut hold, big(n));
    }
    assert_eq!(hold.dropped, 2);
    assert!(hold.held_bytes <= MAX_HELD_BYTES);
    // One frame over the cap by itself is dropped alone, keeping the rest.
    pass(
        &mut hold,
        json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"pad":"x".repeat(MAX_HELD_BYTES)}}),
    );
    assert_eq!(hold.dropped, 3);
    let mut expected = line(&initialize());
    expected.extend(joined(&[big(2), big(3)]));
    assert_eq!(pass(&mut hold, initialize()), expected);
}

#[test]
fn a_probe_without_an_envelope_opens_no_window() {
    // rmcp checks the envelope before it recognises a probe, and refuses it.
    let mut hold = hold();
    let bare = json!({"jsonrpc":"2.0","id":"probe","method":"server/discover"});
    assert_eq!(pass(&mut hold, bare.clone()), line(&bare));
    assert_eq!(pass(&mut hold, roots(0)), line(&roots(0)));
}

#[test]
fn a_line_after_a_byte_order_mark_is_read_as_rmcp_reads_it() {
    let marked = |value: &Value| {
        let mut bytes = UTF8_BOM.to_vec();
        bytes.extend(line(value));
        bytes
    };
    let mut hold = hold();
    assert_eq!(hold.unparsed(marked(&discover())), marked(&discover()));
    assert!(hold.unparsed(marked(&roots(0))).is_empty());
    let mut expected = marked(&initialize());
    expected.extend(marked(&roots(0)));
    assert_eq!(hold.unparsed(marked(&initialize())), expected);
    // A line that is not JSON with or without the mark passes as before.
    assert_eq!(
        hold.unparsed(b"not json\n".to_vec()),
        b"not json\n".to_vec()
    );
}

#[test]
fn the_hold_is_deleted_once_the_pin_carries_the_upstream_fix() {
    // Every rmcp version Cargo resolved, whatever the requirement in
    // Cargo.toml: the hold goes once any of them carries the fix.
    let lock = include_str!("../../Cargo.lock");
    let versions: Vec<&str> = lock
        .split("[[package]]")
        .filter(|package| package.lines().any(|line| line == "name = \"rmcp\""))
        .filter_map(|package| {
            package
                .lines()
                .find_map(|line| line.strip_prefix("version = \""))
        })
        .map(|version| version.trim_end_matches('"'))
        .collect();
    assert!(!versions.is_empty(), "Cargo.lock resolves rmcp");
    for version in versions {
        let parts: Vec<u64> = version
            .split(['.', '-', '+'])
            .take(3)
            .map(|part| part.parse().expect("a numeric rmcp version"))
            .collect();
        assert!(
            parts.as_slice() < [3, 12, 1].as_slice(),
            "rmcp resolves to {version}, which carries upstream rust-sdk PR 1506 (fixed in rmcp \
             3.12.1): delete the bootstrap notification hold (rust/shim/src/wire_bootstrap.rs, \
             its tests and its calls in wire_ids.rs and lib.rs) now that the pin has reached \
             3.12.1 (#2328)"
        );
    }
}
