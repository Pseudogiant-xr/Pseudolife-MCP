//! Spec 2026-12-09 board wake, §7 phase 1, at the function level: tests 2
//! to 4 (admission), 5 (redaction), 6 (receipts) and 6a (the park result).
//! `host_db_tests` runs the same through `dispatch` on a disposable bank.
//! Thread and environment ids are synthetic placeholders.

use super::db::AgentRow;
use super::host::{self, Admission, Offered};
use super::store::{self, Store, WakePolicy};
use super::wake;
use serde_json::{Value, json};

const THREAD: &str = "mcp:00000000-0000-4000-8000-000000000001";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";
const NOW: f64 = 1000.0;

pub(super) fn row(attached: bool, capabilities: Value) -> AgentRow {
    AgentRow {
        agent_id: "a".repeat(32),
        principal: "alice".into(),
        credential_hash: Some("h".into()),
        label: String::new(),
        project: String::new(),
        task: String::new(),
        status: String::new(),
        episode: String::new(),
        capabilities,
        wake_enabled: false,
        created_at: 900.0,
        last_activity: 950.0,
        lifecycle: "attached".into(),
        next_sequence: 0,
        attachment_id: attached.then(|| "listener".to_string()),
        generation: 1,
        lease_until: attached.then_some(NOW + 60.0),
        status_expires_at: None,
        children: json!([]),
        park_reason: None,
        park_needs: String::new(),
        park_clear_by: String::new(),
        park_resume: String::new(),
        park_expires: None,
        park_set_at: None,
        parent_agent_id: None,
        parent_thread: None,
        name: String::new(),
        name_source: String::new(),
        name_set_at: None,
        harness_name: String::new(),
        host_kind: None,
        host_thread_id: None,
        host_env: None,
        host_generation: 0,
        host_refused: None,
        t3: Default::default(),
    }
}

/// A T3 Claude provider row's capabilities (the shim registers `ring` when
/// it sees `CLAUDE_CODE_SESSION_ID`, and `resumable` with a state file).
fn claude() -> Value {
    json!({"pull": true, "channel": false, "resumable": true, "ring": true, "ring_armed_until": 0})
}

fn codex() -> Value {
    json!({"pull": true, "channel": false, "codex": false, "resumable": true, "ring": true})
}

fn route() -> Offered {
    Offered::Route {
        thread_id: THREAD.into(),
        env: ENV.into(),
    }
}

fn with(mut row: AgentRow, admission: &Admission) -> AgentRow {
    row.host_kind = admission.kind.map(str::to_string);
    row.host_thread_id.clone_from(&admission.thread_id);
    row.host_env.clone_from(&admission.env);
    row.host_generation = admission.generation;
    row.host_refused = admission.refused.map(str::to_string);
    row
}

fn admitted(attached: bool) -> AgentRow {
    let base = row(attached, claude());
    let admission = host::decide(&base, &route(), false);
    with(base, &admission)
}

fn refused(attached: bool, capabilities: Value, reason: &'static str) -> AgentRow {
    let mut r = row(attached, capabilities);
    r.host_kind = Some("t3".into());
    r.host_refused = Some(reason.into());
    r
}

const EVERY_REFUSAL: [&str; 6] = [
    "nested_session",
    "no_marker",
    "thread_id_shape",
    "no_env_id",
    "not_resumable",
    "duplicate_route",
];

// ---- test 2: admission and the daemon's own refusals -----------------------

#[test]
fn a_t3_claude_row_with_a_route_is_admitted() {
    let r = admitted(true);
    assert!(r.t3_admitted());
    assert_eq!(r.host_thread_id.as_deref(), Some(THREAD));
    assert_eq!(r.host_env.as_deref(), Some(ENV));
    assert_eq!(r.host_generation, 1);
}

#[test]
fn a_shim_refusal_is_stored_with_host_kind_t3_and_no_ids() {
    for reason in host::SHIM_REASONS {
        let a = host::decide(&row(true, claude()), &Offered::Refused(reason), false);
        assert_eq!(
            (a.kind, a.refused, &a.thread_id, &a.env),
            (Some("t3"), Some(reason), &None, &None),
            "{reason}"
        );
        assert_eq!(a.reply(), Some(json!({"kind": "t3", "refused": reason})));
    }
}

#[test]
fn a_codex_row_never_holds_a_route_whatever_its_shim_sent() {
    let a = host::decide(&row(true, codex()), &route(), false);
    assert_eq!((a.kind, a.refused), (Some("t3"), Some("no_marker")));
    assert_eq!(a.thread_id, None);
}

#[test]
fn a_row_that_cannot_be_resumed_is_refused_not_resumable() {
    for capabilities in [
        json!({"pull": true, "resumable": false, "ring": true}),
        json!({"pull": true, "ring": true}),
        json!({"pull": true, "resumable": "true", "ring": true}),
    ] {
        let a = host::decide(&row(true, capabilities.clone()), &route(), false);
        assert_eq!(a.refused, Some("not_resumable"), "{capabilities}");
        assert_eq!(a.thread_id, None);
    }
}

#[test]
fn a_subagent_row_records_no_host_at_all() {
    // Near-miss: it carries a route, but it is not T3's provider session.
    let mut r = row(true, claude());
    r.parent_thread = Some("00000000-0000-4000-8000-0000000000aa".into());
    for offered in [route(), Offered::Refused("no_marker")] {
        let a = host::decide(&r, &offered, false);
        assert_eq!((a.kind, a.refused, a.reply()), (None, None, None));
    }
}

// ---- test 3: one live route per thread ----------------------------------------

#[test]
fn a_second_row_naming_a_live_route_is_refused_duplicate_route() {
    let a = host::decide(&row(true, claude()), &route(), true);
    assert_eq!((a.kind, a.refused), (Some("t3"), Some("duplicate_route")));
    assert_eq!(a.thread_id, None);
}

#[test]
fn the_same_row_re_attaching_after_a_release_keeps_its_route() {
    // Near-miss: its own stored route is not another row's (the duplicate
    // query excludes the row itself), so `taken` is false.
    let released = admitted(false);
    let a = host::decide(&released, &route(), false);
    assert_eq!(a.refused, None);
    assert_eq!(a.thread_id.as_deref(), Some(THREAD));
    assert_eq!(a.generation, released.host_generation);
    assert!(!a.changes(&released));
}

// ---- test 4: the generation ----------------------------------------------------

#[test]
fn a_new_route_increments_the_generation_and_the_same_route_keeps_it() {
    let first = admitted(true);
    assert_eq!(first.host_generation, 1);
    let again = host::decide(&first, &route(), false);
    assert_eq!(again.generation, 1, "a re-attach naming the same route");
    let moved = host::decide(
        &first,
        &Offered::Route {
            thread_id: "mcp:launch:0123abcd".into(),
            env: ENV.into(),
        },
        false,
    );
    assert_eq!(moved.generation, 2);
    let other_env = host::decide(
        &first,
        &Offered::Route {
            thread_id: THREAD.into(),
            env: "another-env".into(),
        },
        false,
    );
    assert_eq!(other_env.generation, 2);
}

#[test]
fn clearing_or_refusing_a_route_never_decreases_the_generation() {
    let first = admitted(true);
    let cleared = with(first.clone(), &host::decide(&first, &Offered::None, false));
    assert_eq!(
        (cleared.host_kind.as_deref(), cleared.host_generation),
        (None, 1)
    );
    assert!(!cleared.t3_admitted());
    let refused = with(
        first.clone(),
        &host::decide(&first, &Offered::Refused("nested_session"), false),
    );
    assert_eq!(refused.host_generation, 1);
    // Admitted again after a clear: a new admission, so a new generation.
    let back = host::decide(&cleared, &route(), false);
    assert_eq!(back.generation, 2);
    assert_eq!(
        back.reply(),
        Some(json!({"kind": "t3", "generation": 2})),
        "the reply carries the generation and never the ids"
    );
    assert_eq!(back.audit(), back.reply());
}

// ---- test 5: public redaction ------------------------------------------------------

fn store() -> Store {
    Store {
        wake: WakePolicy {
            per_recipient_per_hour: 1,
            urgent_per_sender_per_hour: 1,
            nightly_total: 1,
            fan_out_stagger_seconds: 1,
            active_seconds: 1,
            authority_per_sender_per_hour: 1,
            maintainer_per_recipient_per_hour: 1,
        },
        maintainer_principals: vec![],
        owners: Default::default(),
    }
}

#[test]
fn another_principal_sees_host_kind_and_never_the_ids() {
    let s = store();
    let r = admitted(true);
    for view in [
        s.public(&r),
        s.public_for(&r, Some("bob")),
        s.public_for(&r, None),
    ] {
        assert_eq!(view["host_kind"], json!("t3"));
        let text = view.to_string();
        assert!(!text.contains(THREAD) && !text.contains(ENV), "{text}");
        assert!(view.get("host_refused").is_none());
    }
    // The row's own principal sees no ids on the list either.
    let own = s.public_for(&r, Some("alice")).to_string();
    assert!(!own.contains(THREAD) && !own.contains(ENV));
}

#[test]
fn the_owner_sees_host_refused_and_no_one_else_does() {
    let s = store();
    for reason in EVERY_REFUSAL {
        let r = refused(true, claude(), reason);
        assert_eq!(
            s.public_for(&r, Some("alice"))["host_refused"],
            json!(reason)
        );
        assert!(s.public_for(&r, Some("bob")).get("host_refused").is_none());
        assert_eq!(s.public(&r)["host_kind"], json!("t3"));
        // Only `duplicate_route` carries the detail, and only to the owner
        // (§9 question 11); every other reason's view is unchanged.
        let detail = s
            .public_for(&r, Some("alice"))
            .get("host_refused_detail")
            .cloned();
        if reason == host::DUPLICATE_ROUTE {
            assert_eq!(detail, Some(json!(host::DUPLICATE_ROUTE_DETAIL)));
        } else {
            assert_eq!(detail, None, "{reason}");
        }
        assert!(
            s.public_for(&r, Some("bob"))
                .get("host_refused_detail")
                .is_none()
        );
        assert!(s.public(&r).get("host_refused_detail").is_none());
    }
}

#[test]
fn a_row_without_a_host_shows_exactly_what_it_showed_before() {
    // Near-miss: no `host_kind` key at all, so roster goldens and update
    // results of every other row are unchanged byte for byte.
    let s = store();
    let r = row(true, claude());
    let view = s.public_for(&r, Some("alice"));
    assert!(view.get("host_kind").is_none());
    assert!(view.get("host_refused").is_none());
}

// ---- test 6: receipts --------------------------------------------------------------

fn receipt(r: &AgentRow, owner: bool) -> Option<serde_json::Map<String, Value>> {
    store::listener_path(r, NOW).map(|missing| wake::no_path_for_test(r, missing, NOW, owner))
}

#[test]
fn a_detached_admitted_t3_row_answers_host_unattended() {
    let r = admitted(false);
    let owner = receipt(&r, true).expect("a detached row has no listener now");
    assert_eq!(owner["decision"], json!("no_path"));
    assert_eq!(owner["reason"], json!("host_unattended"));
    assert_eq!(owner["queued"], json!(true));
    assert_eq!(owner["host_thread_id"], json!(THREAD));
    assert_eq!(owner["host_env"], json!(ENV));
    assert_eq!(
        owner["fallback"],
        json!(format!(
            "{} {}",
            wake::HOST_UNATTENDED,
            wake::HOST_FALLBACK_OWNER
        ))
    );
    assert!(
        owner["fallback"].as_str().unwrap().contains(
            "`Pseudolife board: mail is waiting for you; read it with memory_message receive.`"
        ),
        "the fixed line, verbatim"
    );
    assert_eq!(
        owner["fallback_paths"],
        json!(["t3_thread_send", "maintainer_types"])
    );
    let other = receipt(&r, false).unwrap();
    assert_eq!(other["reason"], json!("host_unattended"));
    assert_eq!(
        other["fallback"],
        json!(format!(
            "{} {}",
            wake::HOST_UNATTENDED,
            wake::HOST_FALLBACK_OTHER
        ))
    );
    assert!(
        other["fallback"]
            .as_str()
            .unwrap()
            .contains("Tell the maintainer if it is urgent."),
        "the one step a non-owner has"
    );
    assert_eq!(other["fallback_paths"], json!([]));
    let text = Value::Object(other).to_string();
    assert!(!text.contains(THREAD) && !text.contains(ENV), "{text}");
}

#[test]
fn a_replay_names_a_route_only_while_the_recipient_still_holds_it() {
    let held = admitted(false);
    let stored = Value::Object(receipt(&held, true).unwrap());
    // Near-miss: the route is unchanged, so the replay is the stored receipt.
    let mut same = stored.clone();
    wake::replay_route(&mut same, Some(&held));
    assert_eq!(same, stored);
    let mut attached = stored.clone();
    wake::replay_route(&mut attached, Some(&admitted(true)));
    assert_eq!(attached, stored);
    // Taken over (superseded, ids kept), cleared, moved to another thread, or
    // the row is gone: the decision stays and the text is the one without ids.
    let mut superseded = held.clone();
    superseded.host_refused = Some(host::SUPERSEDED.into());
    let mut cleared = held.clone();
    cleared.host_kind = None;
    cleared.host_thread_id = None;
    cleared.host_env = None;
    let mut moved = held.clone();
    moved.host_thread_id = Some("mcp:launch:0123abcd".into());
    let mut other_env = held.clone();
    other_env.host_env = Some("env-other".into());
    let other = Value::Object(receipt(&held, false).unwrap());
    for recipient in [
        Some(&superseded),
        Some(&cleared),
        Some(&moved),
        Some(&other_env),
        None,
    ] {
        let mut replayed = stored.clone();
        wake::replay_route(&mut replayed, recipient);
        assert_eq!(replayed["decision"], stored["decision"]);
        assert_eq!(replayed["reason"], json!("host_unattended"));
        assert_eq!(replayed["fallback"], other["fallback"]);
        assert_eq!(replayed["fallback_paths"], json!([]));
        let text = replayed.to_string();
        assert!(!text.contains(THREAD) && !text.contains(ENV), "{text}");
    }
    // A receipt without ids is never touched.
    let mut plain = Value::Object(receipt(&row(false, claude()), true).unwrap());
    let before = plain.clone();
    wake::replay_route(&mut plain, None);
    assert_eq!(plain, before);
}

#[test]
fn an_attached_t3_claude_row_keeps_todays_receipt_byte_for_byte() {
    // Near-miss: admitted, but attached, so its listener forecast stands.
    let plain = row(true, claude());
    let hosted = admitted(true);
    for owner in [true, false] {
        assert_eq!(receipt(&hosted, owner), receipt(&plain, owner));
        assert_eq!(
            receipt(&hosted, owner).unwrap()["reason"],
            json!("listener_rearming")
        );
    }
    // Armed: no receipt at all from no_path (the ring is rung).
    let mut armed = admitted(true);
    armed.capabilities["ring_armed_until"] = json!(NOW + 30.0);
    assert_eq!(receipt(&armed, true), None);
}

#[test]
fn a_row_whose_route_was_taken_over_keeps_todays_receipt() {
    // Ruling 3, as #2478 left it: a displaced holder is marked superseded
    // and keeps its ids and generation (`host::displace`). It is not
    // admitted and answers as before, with no ids. Near-miss: a row left
    // with `host_kind = t3`, no refusal and no ids is not admitted either.
    let mut displaced = admitted(false);
    displaced.host_refused = Some(host::SUPERSEDED.into());
    assert!(displaced.host_thread_id.is_some() && displaced.host_env.is_some());
    assert!(!displaced.t3_admitted());
    let mut half = admitted(false);
    half.host_thread_id = None;
    half.host_env = None;
    assert!(!half.t3_admitted());
    assert_eq!(receipt(&half, true), receipt(&row(false, claude()), true));
    assert!(!displaced.t3_admitted());
    let plain = row(false, claude());
    for owner in [true, false] {
        let got = receipt(&displaced, owner).unwrap();
        assert_eq!(Some(got.clone()), receipt(&plain, owner));
        assert_eq!(got["reason"], json!("listener_expired"));
        let text = Value::Object(got).to_string();
        assert!(!text.contains(THREAD) && !text.contains(ENV), "{text}");
    }
}

#[test]
fn an_older_clients_attach_leaves_a_row_with_todays_receipts() {
    // An attach without `host` clears the route and keeps the generation.
    let held = admitted(false);
    let cleared = with(held.clone(), &host::decide(&held, &Offered::None, false));
    assert_eq!(cleared.host_generation, held.host_generation);
    let plain = row(false, claude());
    for owner in [true, false] {
        assert_eq!(receipt(&cleared, owner), receipt(&plain, owner));
    }
    assert_eq!(store::park_host_line(&cleared), None);
}

#[test]
fn a_claude_cli_row_keeps_todays_receipt() {
    // Near-miss: no host at all (a CLI started from a T3 shell).
    let r = row(false, claude());
    let m = receipt(&r, true).unwrap();
    assert_eq!(m["reason"], json!("listener_expired"));
    assert_eq!(m["fallback"], json!(wake::FALLBACK_CLAUDE));
}

#[test]
fn a_detached_refused_row_keeps_todays_receipt_for_every_refusal() {
    for reason in EVERY_REFUSAL {
        let capabilities = if reason == "no_marker" {
            codex()
        } else {
            claude()
        };
        let plain = row(false, capabilities.clone());
        let hosted = refused(false, capabilities, reason);
        for owner in [true, false] {
            let got = receipt(&hosted, owner).unwrap();
            assert_eq!(Some(got.clone()), receipt(&plain, owner), "{reason}");
            assert!(got.get("host_thread_id").is_none(), "{reason}");
            let text = Value::Object(got).to_string();
            assert!(
                !text.contains("Pseudolife board: mail is waiting"),
                "{reason}"
            );
        }
    }
}

// ---- test 6a: the park result ---------------------------------------------------

#[test]
fn a_t3_claude_row_parks_with_the_claude_line() {
    assert_eq!(
        store::park_host_line(&admitted(false)),
        Some(store::PARK_T3_CLAUDE)
    );
    // Refusals that still describe T3's own session keep the line.
    for reason in ["thread_id_shape", "no_env_id", "not_resumable"] {
        assert_eq!(
            store::park_host_line(&refused(true, claude(), reason)),
            Some(store::PARK_T3_CLAUDE),
            "{reason}"
        );
    }
}

#[test]
fn a_t3_codex_row_parks_with_the_codex_line() {
    assert_eq!(
        store::park_host_line(&refused(true, codex(), "no_marker")),
        Some(store::PARK_T3_CODEX)
    );
}

#[test]
fn rows_the_line_would_misdescribe_get_none() {
    // Near-misses: a non-T3 row, a nested shim's rows, an Antigravity row.
    assert_eq!(store::park_host_line(&row(true, claude())), None);
    assert_eq!(
        store::park_host_line(&refused(true, claude(), "nested_session")),
        None
    );
    assert_eq!(
        store::park_host_line(&refused(true, claude(), "duplicate_route")),
        None
    );
    let mut antigravity = admitted(true);
    antigravity.capabilities = json!({"pull": true, "channel": false, "resumable": true});
    assert_eq!(store::park_host_line(&antigravity), None);
}

#[test]
fn the_park_lines_are_the_specs_text() {
    assert_eq!(
        store::PARK_T3_CLAUDE,
        "T3 Code releases this session two minutes after its turn ends, which ends its \
         Stop-hook listener, and mail then waits for its next turn. A main-session background \
         `pseudolife-mcp wait-mail --timeout 7000` keeps the session open and rings it when \
         mail arrives; re-arm it after a ring or timeout."
    );
    assert_eq!(
        store::PARK_T3_CODEX,
        "T3 Code releases this session two minutes after its turn ends, and Codex then stops \
         its MCP servers, which ends the doorbell and any `wait-mail`. Mail then waits for this \
         session's next turn."
    );
}

// ---- test 24a: the park result after agreement ----------------------------------

#[test]
fn a_row_on_the_t3_path_parks_with_the_phase_2a_line() {
    let mut agreed = admitted(false);
    agreed.t3.ring_mode_t3 = true;
    assert_eq!(store::park_host_line(&agreed), Some(store::PARK_T3_RINGS));
    // Near-misses keep their phase 1 line: a withdrawn mode, a phase 1
    // shim's row and a new row before the offer all lack `ring_mode = t3`.
    agreed.t3.ring_mode_t3 = false;
    assert_eq!(store::park_host_line(&agreed), Some(store::PARK_T3_CLAUDE));
    // A refused route keeps its phase 1 line, and a Codex row the Codex one.
    let mut refused_route = refused(true, claude(), "thread_id_shape");
    refused_route.t3.ring_mode_t3 = false;
    assert_eq!(
        store::park_host_line(&refused_route),
        Some(store::PARK_T3_CLAUDE)
    );
    let mut codex_row = refused(true, codex(), "no_marker");
    codex_row.t3.ring_mode_t3 = true;
    assert_eq!(
        store::park_host_line(&codex_row),
        Some(store::PARK_T3_CODEX)
    );
    // A nested shim's row and a non-T3 row get no line whatever the mode.
    let mut nested = refused(true, claude(), "duplicate_route");
    nested.t3.ring_mode_t3 = true;
    assert_eq!(store::park_host_line(&nested), None);
    let mut plain = row(true, claude());
    plain.t3.ring_mode_t3 = true;
    assert_eq!(store::park_host_line(&plain), None);
}

#[test]
fn the_phase_2a_park_line_is_the_specs_text() {
    assert_eq!(
        store::PARK_T3_RINGS,
        "T3 Code releases this session two minutes after its turn ends. While it is attached, \
         and after that when one of your Pseudolife sessions on its machine sends it mail, the \
         board rings it through T3. Once it is released, anything else (mail from another \
         machine or the Console, a lease freed by an expiry) waits for its next turn, unless a \
         main-session background `pseudolife-mcp wait-mail --timeout 7000` keeps it open; on \
         this row that only keeps the session attached and returns at its timeout."
    );
}
