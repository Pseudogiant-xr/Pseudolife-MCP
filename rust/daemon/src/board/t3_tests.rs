//! Pure tests of the T3 agreement and turn order (spec 2026-12-09 board
//! wake, §4.1, §4.5; §7 tests 7 and 8). The transactions that apply them
//! run through the boundary harness against PostgreSQL.

use super::*;
use crate::board::db::AgentRow;
use serde_json::json;

const NOW: f64 = 1000.0;
const THREAD: &str = "mcp:00000000-0000-4000-8000-000000000001";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";
const ME: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";

fn base() -> AgentRow {
    let mut row = crate::board::host_tests::row(
        true,
        json!({"pull": true, "channel": false, "resumable": true, "ring": true}),
    );
    row.attachment_id = Some(ME.into());
    row.lease_until = Some(NOW + ATTACHMENT_LEASE);
    row
}

/// A row whose every offer condition holds.
fn ready() -> AgentRow {
    let mut row = base();
    row.host_kind = Some("t3".into());
    row.host_thread_id = Some(THREAD.into());
    row.host_env = Some(ENV.into());
    row.host_generation = 3;
    row.t3.executor_env = Some(ENV.into());
    row.t3.stand_down = true;
    start_attachment(&mut row.t3, ME, 1, NOW);
    assert!(apply_end(&mut row.t3, &end(4, Some(ME), Some(1)), NOW));
    row
}

fn end(turn: i64, attachment: Option<&str>, generation: Option<i64>) -> TurnEnd {
    TurnEnd {
        turn,
        attachment: attachment.map(str::to_string),
        generation,
        failure: false,
    }
}

fn confirm(generation: i64) -> Reports {
    Reports {
        stand_down: Some(true),
        binding: Some(generation),
        ..Reports::default()
    }
}

// ---- parsing -------------------------------------------------------------------------

#[test]
fn the_shim_s_fields_parse_in_the_shapes_it_sends() {
    let params = json!({
        "stand_down": true,
        "executor": {"env": ENV},
        "binding": 3,
        "turn": 7,
        "turn_end": {"turn": 6, "attachment": ME, "generation": 2, "failure": true},
    });
    let reports = parse(params.as_object().unwrap(), "attach").unwrap();
    assert_eq!(
        reports,
        Reports {
            stand_down: Some(true),
            executor: Some(ENV.into()),
            binding: Some(3),
            turn: Some(7),
            turn_end: Some(TurnEnd {
                turn: 6,
                attachment: Some(ME.into()),
                generation: Some(2),
                failure: true
            }),
        }
    );
    // An untagged record (an older shim's marker, or none) parses too.
    let untagged = json!({"turn_end": {"turn": 0}});
    assert_eq!(
        parse(untagged.as_object().unwrap(), "heartbeat")
            .unwrap()
            .turn_end,
        Some(end(0, None, None))
    );
    // Nulls are not sent.
    let nulls = json!({"stand_down": null, "binding": null, "turn": null});
    assert_eq!(
        parse(nulls.as_object().unwrap(), "attach").unwrap(),
        Reports::default()
    );
}

#[test]
fn every_other_shape_is_refused_with_its_parameter() {
    for (params, code, param) in [
        (
            json!({"stand_down": "yes"}),
            "invalid_stand_down",
            "stand_down",
        ),
        (json!({"executor": ENV}), "invalid_executor", "executor"),
        (
            json!({"executor": {"env": "-x"}}),
            "invalid_executor",
            "executor",
        ),
        (
            json!({"executor": {"env": ENV, "cli": "t3"}}),
            "invalid_executor",
            "executor",
        ),
        (json!({"binding": 0}), "invalid_binding", "binding"),
        (json!({"binding": "3"}), "invalid_binding", "binding"),
        (json!({"turn": -1}), "invalid_turn", "turn"),
        (
            json!({"turn": 1_000_000_000_000_i64}),
            "invalid_turn",
            "turn",
        ),
        (json!({"turn_end": 4}), "invalid_turn_end", "turn_end"),
        (json!({"turn_end": {}}), "invalid_turn_end", "turn_end"),
        (
            json!({"turn_end": {"turn": 4, "attachment": "ABC"}}),
            "invalid_turn_end",
            "turn_end",
        ),
        (
            json!({"turn_end": {"turn": 4, "generation": 2}}),
            "invalid_turn_end",
            "turn_end",
        ),
        (
            json!({"turn_end": {"turn": 4, "failure": false}}),
            "invalid_turn_end",
            "turn_end",
        ),
        (
            json!({"turn_end": {"turn": 4, "seq": 4}}),
            "invalid_turn_end",
            "turn_end",
        ),
    ] {
        let error = parse(params.as_object().unwrap(), "attach")
            .unwrap_err()
            .public();
        assert_eq!(error.code, code, "{params}");
        assert_eq!(error.param.as_deref(), Some(param), "{params}");
    }
}

// ---- turn order ------------------------------------------------------------------------

#[test]
fn an_end_counts_only_for_the_attachment_its_tag_names() {
    let mut t3 = T3Agent::default();
    start_attachment(&mut t3, ME, 2, NOW);
    // Untagged, or another process's tag: never this attachment's.
    assert!(!apply_end(&mut t3, &end(9, None, None), NOW));
    assert!(!apply_end(&mut t3, &end(9, Some(OTHER), Some(2)), NOW));
    assert!(!t3.reported);
    // A tag with no generation yet belongs under the latest attach's.
    assert!(apply_end(&mut t3, &end(5, Some(ME), None), NOW + 1.0));
    assert_eq!(
        (t3.end_turn, t3.end_gen, t3.end_at),
        (Some(5), Some(2), Some(NOW + 1.0))
    );
    assert!(t3.reported);
    // The same record again, or an older one, changes nothing.
    assert!(!apply_end(&mut t3, &end(5, Some(ME), Some(2)), NOW + 9.0));
    assert!(!apply_end(&mut t3, &end(4, Some(ME), Some(2)), NOW + 9.0));
    assert_eq!(t3.end_at, Some(NOW + 1.0));
    // A generation the daemon never returned to this attachment is refused.
    assert!(!apply_end(&mut t3, &end(6, Some(ME), Some(3)), NOW));
}

#[test]
fn a_new_process_starts_with_no_reports_and_a_recovery_re_attach_keeps_them() {
    let mut t3 = T3Agent::default();
    start_attachment(&mut t3, ME, 1, NOW);
    apply_turn(&mut t3, 4);
    assert!(apply_end(&mut t3, &end(4, Some(ME), Some(1)), NOW));
    // A recovery re-attach keeps the id: its reports stay, and a turn opens.
    start_attachment(&mut t3, ME, 2, NOW + 30.0);
    assert_eq!((t3.turn, t3.end_turn), (Some(4), Some(4)));
    assert!(turn_open(&t3), "a re-attach between turns starts open");
    assert!(!turn_running(&t3), "but is not observed running");
    // A new process: the predecessor's reports never count for it.
    start_attachment(&mut t3, OTHER, 3, NOW + 60.0);
    assert_eq!((t3.turn, t3.end_turn, t3.end_gen), (None, None, None));
    assert!(turn_open(&t3));
    assert!(!turn_running(&t3));
}

#[test]
fn a_turn_is_open_until_an_owned_end_under_the_attach_s_generation() {
    let mut t3 = T3Agent::default();
    start_attachment(&mut t3, ME, 2, NOW);
    assert!(turn_open(&t3));
    apply_turn(&mut t3, 7);
    assert!(turn_running(&t3));
    assert!(apply_end(&mut t3, &end(7, Some(ME), Some(2)), NOW));
    assert!(!turn_open(&t3));
    assert!(!turn_running(&t3));
    // The next prompt opens the next turn.
    apply_turn(&mut t3, 8);
    assert!(turn_open(&t3) && turn_running(&t3));
    // A lower turn report never lowers the counter.
    apply_turn(&mut t3, 3);
    assert_eq!(t3.turn, Some(8));
}

#[test]
fn attached_means_a_heartbeat_within_45_seconds() {
    let mut row = base();
    // A heartbeat 44 s ago: lease_until = then + 60.
    row.lease_until = Some(NOW - 44.0 + ATTACHMENT_LEASE);
    assert!(attached(&row, NOW));
    // 45 s ago: no longer attached, although the 60 s lease still runs.
    row.lease_until = Some(NOW - 45.0 + ATTACHMENT_LEASE);
    assert!(!attached(&row, NOW));
    row.lease_until = Some(NOW + ATTACHMENT_LEASE);
    row.attachment_id = None;
    assert!(!attached(&row, NOW));
}

// ---- agreement (test 7) ------------------------------------------------------------

#[test]
fn an_offer_needs_every_condition_and_names_the_route_generation() {
    assert_eq!(offer(&ready()), Some(3));
    let mut out = json!({});
    reply_fields(&ready(), &mut out);
    assert_eq!(out, json!({"ring_offer": {"generation": 3}}));

    type Break = fn(&mut AgentRow);
    let cases: [(&str, Break); 9] = [
        ("no_route", |r| {
            r.host_refused = Some("duplicate_route".into())
        }),
        ("no_route", |r| r.host_kind = None),
        ("not_resumable", |r| {
            r.capabilities["resumable"] = json!(false);
        }),
        ("not_resumable", |r| r.parent_thread = Some("p".into())),
        // Near-miss: the route is admitted, but the executor was refused
        // (a non-owner principal) or names another environment.
        ("no_executor", |r| r.t3.executor_env = None),
        ("no_executor", |r| {
            r.t3.executor_env = Some("00000000-0000-4000-8000-0000000000e2".into())
        }),
        ("stand_down_declined", |r| r.t3.stand_down = false),
        ("failed", |r| r.t3.failed_attachment = Some(ME.into())),
        // Near-miss: everything else admitted, but no turn end yet.
        ("no_turn_report", |r| r.t3.reported = false),
    ];
    for (reason, break_it) in cases {
        let mut row = ready();
        break_it(&mut row);
        assert_eq!(offer(&row), None, "{reason}");
        assert_eq!(blocked(&row), Some(reason));
        let mut out = json!({});
        reply_fields(&row, &mut out);
        assert_eq!(out, json!({}), "{reason}");
    }
    // A failure on an earlier attachment does not block this one.
    let mut row = ready();
    row.t3.failed_attachment = Some(OTHER.into());
    assert_eq!(offer(&row), Some(3));
}

#[test]
fn a_confirming_heartbeat_activates_and_the_reply_says_ring_via() {
    let mut row = ready();
    assert_eq!(at_heartbeat(&row, &confirm(3)), Agreement::Activate);
    // A binding for another generation, or none, confirms nothing.
    assert_eq!(at_heartbeat(&row, &confirm(2)), Agreement::Stay);
    assert_eq!(at_heartbeat(&row, &Reports::default()), Agreement::Stay);
    // Without the conditions, a matching binding confirms nothing.
    row.t3.reported = false;
    assert_eq!(at_heartbeat(&row, &confirm(3)), Agreement::Stay);
    // On the path, every reply repeats ring_via and offers nothing.
    let mut row = ready();
    row.t3.ring_mode_t3 = true;
    let mut out = json!({});
    reply_fields(&row, &mut out);
    assert_eq!(out, json!({"ring_via": "t3"}));
}

#[test]
fn a_heartbeat_withdraws_on_stand_down_false_or_another_generation() {
    let mut row = ready();
    row.t3.ring_mode_t3 = true;
    let declined = Reports {
        stand_down: Some(false),
        ..Reports::default()
    };
    assert_eq!(
        at_heartbeat(&row, &declined),
        Agreement::Withdraw("stand_down")
    );
    assert_eq!(
        at_heartbeat(&row, &confirm(2)),
        Agreement::Withdraw("binding")
    );
    // Near-miss: the same generation, or a heartbeat without either field.
    assert_eq!(at_heartbeat(&row, &confirm(3)), Agreement::Stay);
    assert_eq!(at_heartbeat(&row, &Reports::default()), Agreement::Stay);
    // A listener row has nothing to withdraw.
    assert_eq!(at_heartbeat(&ready(), &declined), Agreement::Stay);
}

#[test]
fn an_attach_keeps_the_path_only_by_confirming_it() {
    let mut row = ready();
    row.t3.ring_mode_t3 = true;
    // A resumed process with a matching binding, or a recovery re-attach.
    assert_eq!(at_attach(&row, &confirm(3)), Agreement::Stay);
    // Its turn report is not needed again once it confirmed.
    row.t3.reported = false;
    assert_eq!(at_attach(&row, &confirm(3)), Agreement::Stay);
    row.t3.reported = true;
    for (why, reports) in [
        ("another generation", confirm(2)),
        (
            "stand_down false",
            Reports {
                stand_down: Some(false),
                binding: Some(3),
                ..Reports::default()
            },
        ),
        // An older shim resuming the row sends no stand_down at all.
        ("no stand_down", Reports::default()),
        (
            "no binding",
            Reports {
                stand_down: Some(true),
                ..Reports::default()
            },
        ),
    ] {
        assert_eq!(
            at_attach(&row, &reports),
            Agreement::Withdraw("attach"),
            "{why}"
        );
    }
    // A route no longer admitted withdraws whatever the attach sent.
    let mut moved = row.clone();
    moved.host_kind = None;
    assert_eq!(
        at_attach(&moved, &confirm(3)),
        Agreement::Withdraw("attach")
    );
    // An attach never activates a listener row: it is offered, and confirms
    // on its next heartbeat.
    assert_eq!(at_attach(&ready(), &confirm(3)), Agreement::Stay);
}

#[test]
fn the_owner_sees_the_ring_path_and_why_it_is_still_listening() {
    let mut row = ready();
    row.t3.reported = false;
    let mut view = json!({});
    owner_view(&row, &mut view);
    assert_eq!(
        view,
        json!({"ring_path": "listener", "ring_path_reason": "no_turn_report"})
    );
    row.t3.ring_mode_t3 = true;
    let mut view = json!({});
    owner_view(&row, &mut view);
    assert_eq!(view, json!({"ring_path": "t3"}));
    // A row without an admitted T3 route shows nothing new.
    let mut view = json!({});
    owner_view(&base(), &mut view);
    assert_eq!(view, json!({}));
}
