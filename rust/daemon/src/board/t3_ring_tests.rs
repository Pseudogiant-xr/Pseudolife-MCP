//! Pure tests of the T3 ring state machine (spec 2026-12-09 board wake,
//! §4.5, §4.8; §7 tests 13, 14, 16, 17, 18, 19 and 23). The transactions
//! that apply them run through the boundary harness against PostgreSQL.

use super::*;
use crate::board::store::ATTACHMENT_LEASE;
use crate::board::t3::{TurnEnd, apply_end, apply_turn, start_attachment};
use serde_json::json;

const NOW: f64 = 10_000.0;
const THREAD: &str = "mcp:00000000-0000-4000-8000-000000000001";
const ENV: &str = "00000000-0000-4000-8000-0000000000e1";
const ME: &str = "0123456789abcdef0123456789abcdef";
const NEXT: &str = "00112233445566778899aabbccddeeff";
const ORIGIN: &str = "fedcba9876543210fedcba9876543210";

/// A recipient on the T3 path, attached at `NOW` under attachment `ME`,
/// generation 1, its turn 40 ended.
fn recipient() -> AgentRow {
    let mut row = crate::board::host_tests::row(
        true,
        json!({"pull": true, "channel": false, "resumable": true, "ring": true}),
    );
    row.agent_id = ME.into();
    row.principal = "alice".into();
    row.attachment_id = Some(ME.into());
    row.lease_until = Some(NOW + ATTACHMENT_LEASE);
    row.host_kind = Some("t3".into());
    row.host_thread_id = Some(THREAD.into());
    row.host_env = Some(ENV.into());
    row.host_generation = 3;
    row.t3.ring_mode_t3 = true;
    row.t3.executor_env = Some(ENV.into());
    row.t3.stand_down = true;
    start_attachment(&mut row.t3, ME, 1, NOW - 600.0);
    apply_turn(&mut row.t3, 40);
    assert!(apply_end(&mut row.t3, &end(40, ME, Some(1)), NOW - 300.0));
    row
}

fn detached(mut row: AgentRow) -> AgentRow {
    row.attachment_id = None;
    row.lease_until = None;
    row
}

fn end(turn: i64, attachment: &str, generation: Option<i64>) -> TurnEnd {
    TurnEnd {
        turn,
        attachment: Some(attachment.into()),
        generation,
        failure: false,
    }
}

fn ring(state: &str) -> Ring {
    Ring {
        wake_id: 1,
        recipient: ME.into(),
        sender: ORIGIN.into(),
        message_id: "m1".into(),
        reason: "urgent".into(),
        ring_at: NOW - 100.0,
        created_at: NOW - 100.0,
        state: state.into(),
        origin: Some(ORIGIN.into()),
        expires_at: NOW + 3600.0,
        grant_held: true,
        park_authorized: true,
        ..Ring::default()
    }
}

/// A `sent` cover claimed at `claimed`, fenced 5 s later with the snapshot
/// the recipient gives then.
fn sent_cover(recipient: &AgentRow, claimed: f64) -> Ring {
    let mut r = ring("sent");
    r.wake_id = 9;
    r.claimed_at = Some(claimed);
    r.spawned_at = Some(claimed + 5.0);
    r.fence = Some(snapshot(recipient, claimed + 5.0));
    r
}

fn exec(agent_id: &str) -> Executor {
    Executor {
        agent_id: agent_id.into(),
        env: Some(ENV.into()),
        suspended: false,
        owner: true,
    }
}

// ---- satisfied and the park filters (test 17) ------------------------------------

#[test]
fn only_acknowledgement_expiry_a_lost_grant_or_the_park_satisfies_a_ring() {
    let row = recipient();
    assert!(
        !satisfied(&ring("pending"), &row, NOW),
        "unread mail is due"
    );
    let mut acked = ring("pending");
    acked.acknowledged = true;
    assert!(satisfied(&acked, &row, NOW));
    let mut expired = ring("pending");
    expired.expires_at = NOW;
    assert!(satisfied(&expired, &row, NOW));
    let mut grant = ring("pending");
    grant.reason = "lease_grant".into();
    assert!(!satisfied(&grant, &row, NOW));
    grant.grant_held = false;
    assert!(satisfied(&grant, &row, NOW));
    // A ring whose mail was sent before the park is refused by it.
    let mut parked = recipient();
    parked.park_reason = Some("waiting".into());
    let mut before = ring("pending");
    before.park_authorized = false;
    assert!(satisfied(&before, &parked, NOW));
    assert!(!satisfied(&ring("pending"), &parked, NOW));
    // A done park reopens only for a reopen reason sent after it; a
    // privileged ring passes any park.
    parked.park_reason = Some("done".into());
    assert!(
        satisfied(&ring("pending"), &parked, NOW),
        "urgent is no reopen"
    );
    let mut conductor = ring("pending");
    conductor.reason = "clearer".into();
    assert!(!satisfied(&conductor, &parked, NOW));
    let mut maintainer = ring("pending");
    maintainer.reason = "maintainer_message".into();
    maintainer.park_authorized = false;
    assert!(!satisfied(&maintainer, &parked, NOW));
    // Near-miss: the filters never apply without a park.
    let mut unparked = ring("pending");
    unparked.park_authorized = false;
    assert!(!satisfied(&unparked, &row, NOW));
}

// ---- lapses (tests 13, 16) ---------------------------------------------------------

#[test]
fn lapses_apply_when_read() {
    let row = recipient();
    let mut claimed = ring("claimed");
    claimed.claimed_at = Some(NOW - 20.0);
    claimed.claim_until = Some(NOW - 0.001);
    assert_eq!(lapse(&claimed, &row, NOW), Some(Lapse::Pending));
    claimed.claim_until = Some(NOW + 1.0);
    assert_eq!(lapse(&claimed, &row, NOW), None, "an unlapsed claim stays");
    let mut spawning = ring("spawning");
    spawning.claim_until = Some(NOW);
    assert_eq!(lapse(&spawning, &row, NOW), Some(Lapse::Unknown));
    // A spawning ring is never satisfied by a read: T3 may have accepted.
    spawning.claim_until = Some(NOW + 1.0);
    spawning.acknowledged = true;
    assert_eq!(lapse(&spawning, &row, NOW), None);
    let mut acked = ring("pending");
    acked.acknowledged = true;
    assert_eq!(lapse(&acked, &row, NOW), Some(Lapse::Satisfied));
    let mut listening = recipient();
    listening.t3.ring_mode_t3 = false;
    assert_eq!(
        lapse(&ring("not_started"), &listening, NOW),
        Some(Lapse::Listener)
    );
    assert_eq!(
        lapse(&ring("sent"), &listening, NOW),
        None,
        "terminal stays"
    );
    let mut moved = ring("claimed");
    moved.claim_token = Some("t".into());
    apply_lapse(&mut moved, Lapse::Listener);
    assert!(moved.listener && moved.claim_token.is_none());
}

// ---- covers and holds (test 18) ------------------------------------------------------

#[test]
fn a_detached_no_turn_cover_ends_at_the_claim_plus_80_seconds() {
    let row = detached(recipient());
    let claimed = NOW - 80.0;
    let cover = sent_cover(&row, claimed);
    assert!(!cover.fence.as_ref().unwrap().attached);
    assert!(cover_ended(&cover, &row, NOW));
    assert!(
        !cover_ended(&cover, &row, NOW - 0.5),
        "near-miss: 79.5 s holds"
    );
    // A later attachment generation opened: the no-turn rule does not fire,
    // the new attachment owns no end yet, and it is heartbeating.
    let mut resumed = recipient();
    start_attachment(&mut resumed.t3, NEXT, 2, NOW - 10.0);
    assert!(!cover_ended(&cover, &resumed, NOW));
}

#[test]
fn the_end_of_a_turn_after_the_send_ends_the_cover_and_the_open_one_does_not() {
    // Fenced attached at turn 41 running.
    let mut row = recipient();
    apply_turn(&mut row.t3, 41);
    let cover = sent_cover(&row, NOW - 30.0);
    let f = cover.fence.clone().unwrap();
    assert!(f.attached && f.running && f.turn == Some(41));
    // The turn open at the fence ends (41): nothing released.
    let mut open_end = row.clone();
    assert!(apply_end(
        &mut open_end.t3,
        &end(41, ME, Some(1)),
        NOW - 10.0
    ));
    assert!(!end_after(&f, &open_end.t3));
    assert!(!cover_ended(&cover, &open_end, NOW - 5.0));
    // Near-miss: even after a recovery re-attach raised the generation.
    let mut reattached = row.clone();
    start_attachment(&mut reattached.t3, ME, 2, NOW - 20.0);
    assert!(apply_end(
        &mut reattached.t3,
        &end(41, ME, Some(2)),
        NOW - 10.0
    ));
    assert!(!end_after(&f, &reattached.t3));
    // Turn 42, the notice's turn, ends: released.
    let mut after = open_end.clone();
    apply_turn(&mut after.t3, 42);
    assert!(apply_end(&mut after.t3, &end(42, ME, Some(1)), NOW - 1.0));
    assert!(end_after(&f, &after.t3));
    assert!(cover_ended(&cover, &after, NOW));
    // Detached at the fence: a turn above fence_turn ends the cover only
    // under a later attachment generation (near-miss: the fence's own).
    let away = detached(recipient());
    let f = snapshot(&away, NOW);
    let mut same = away.clone();
    apply_turn(&mut same.t3, 41);
    assert!(apply_end(&mut same.t3, &end(41, ME, Some(1)), NOW));
    assert!(!end_after(&f, &same.t3));
    let mut later = away.clone();
    start_attachment(&mut later.t3, ME, 2, NOW);
    apply_turn(&mut later.t3, 41);
    assert!(apply_end(&mut later.t3, &end(41, ME, Some(2)), NOW));
    assert!(end_after(&f, &later.t3));
    let f = cover.fence.clone().unwrap();
    // A new process's first turn ends: released whatever its sequence.
    let mut fresh = row.clone();
    start_attachment(&mut fresh.t3, NEXT, 2, NOW - 20.0);
    assert!(apply_end(&mut fresh.t3, &end(1, NEXT, None), NOW - 1.0));
    assert!(end_after(&f, &fresh.t3));
}

#[test]
fn an_attached_cover_with_no_turn_ends_60_seconds_after_the_fence_or_the_open_turn_s_end() {
    // Between turns (no turn observed running): 60 s after the fence.
    let row = recipient();
    let cover = sent_cover(&row, NOW - 70.0);
    assert!(!cover.fence.as_ref().unwrap().running);
    assert!(cover_ended(&cover, &row, NOW - 5.0));
    assert!(
        !cover_ended(&cover, &row, NOW - 5.5),
        "near-miss: 59.5 s holds"
    );
    // A queued notice started its turn: held until that turn ends.
    let mut started = row.clone();
    apply_turn(&mut started.t3, 41);
    assert!(!cover_ended(&cover, &started, NOW));
    // During an observed long turn: 60 s after that turn's end, not the fence.
    let mut long = recipient();
    apply_turn(&mut long.t3, 41);
    let cover = sent_cover(&long, NOW - 300.0);
    assert!(
        !cover_ended(&cover, &long, NOW),
        "the open turn has not ended"
    );
    assert!(apply_end(&mut long.t3, &end(41, ME, Some(1)), NOW - 59.0));
    assert!(!cover_ended(&cover, &long, NOW));
    assert!(cover_ended(&cover, &long, NOW + 1.0));
}

#[test]
fn a_session_that_stops_heartbeating_ends_the_cover_and_the_backstop_ends_any() {
    let row = recipient();
    let cover = sent_cover(&row, NOW - 10.0);
    let mut stalled = row.clone();
    stalled.lease_until = Some(NOW + ATTACHMENT_LEASE - 45.0);
    assert!(cover_ended(&cover, &stalled, NOW));
    stalled.lease_until = Some(NOW + ATTACHMENT_LEASE - 44.0);
    assert!(
        !cover_ended(&cover, &stalled, NOW),
        "near-miss: 44 s is attached"
    );
    let mut old = cover.clone();
    old.spawned_at = Some(NOW - BACKSTOP);
    let mut busy = row.clone();
    apply_turn(&mut busy.t3, 41);
    assert!(cover_ended(&old, &busy, NOW));
}

#[test]
fn one_send_in_flight_holds_the_recipient_s_other_mail_rings_but_never_a_grant() {
    let row = recipient();
    let mut inflight = ring("claimed");
    inflight.wake_id = 2;
    inflight.claim_until = Some(NOW + 10.0);
    let waiting = ring("pending");
    let rings = vec![waiting.clone(), inflight.clone()];
    assert_eq!(
        held_by(&waiting, &rings, &row, NOW).map(|r| r.wake_id),
        Some(2)
    );
    let mut grant = ring("pending");
    grant.reason = "lease_grant".into();
    grant.wake_id = 3;
    assert!(
        held_by(&grant, &rings, &row, NOW).is_none(),
        "a grant is never held"
    );
    // A grant in flight covers nothing.
    let mut grant_cover = inflight.clone();
    grant_cover.reason = "lease_grant".into();
    assert!(held_by(&waiting, &[waiting.clone(), grant_cover], &row, NOW).is_none());
    // A cover whose own mail was read covers nothing.
    let mut read = inflight.clone();
    read.acknowledged = true;
    assert!(held_by(&waiting, &[waiting.clone(), read], &row, NOW).is_none());
    // Every covering state that ends releases at once.
    for state in [
        "not_started",
        "failed",
        "rejected",
        "satisfied",
        "capped",
        "pending",
    ] {
        let mut gone = inflight.clone();
        gone.state = state.into();
        assert!(
            held_by(&waiting, &[waiting.clone(), gone], &row, NOW).is_none(),
            "{state}"
        );
    }
}

// ---- the running turn at the Stop gate (tests 19, 19a) -------------------------------

#[test]
fn the_gate_judges_a_running_turn_by_its_tag() {
    let mut row = recipient();
    apply_turn(&mut row.t3, 41);
    let f = snapshot(&row, NOW);
    let tag = |turn, attachment: Option<&str>, generation| GateTag {
        turn: Some(turn),
        attachment: attachment.map(str::to_string),
        generation,
    };
    // The turn open at the fence is not after it; the next one is.
    assert!(!running_after(&f, &row.t3, &tag(41, Some(ME), Some(1))));
    assert!(running_after(&f, &row.t3, &tag(42, Some(ME), Some(1))));
    // Another attachment without a generation: after it, whatever its turn.
    assert!(running_after(&f, &row.t3, &tag(1, Some(NEXT), None)));
    // Detached at the fence: the fence's own generation is not after it.
    let away = detached(row.clone());
    let f = snapshot(&away, NOW);
    assert!(!running_after(&f, &away.t3, &tag(42, Some(ME), Some(1))));
    assert!(running_after(&f, &away.t3, &tag(42, Some(ME), Some(2))));
}

// ---- can_carry and selection timing (test 14) ----------------------------------------

#[test]
fn the_originator_carries_only_while_the_recipient_is_detached() {
    let row = recipient();
    let r = ring("pending");
    assert!(!can_carry(&exec(ORIGIN), &r, &row, NOW, true));
    assert!(can_carry(
        &exec(ORIGIN),
        &r,
        &detached(row.clone()),
        NOW,
        true
    ));
    let mut suspended = exec(ORIGIN);
    suspended.suspended = true;
    assert!(!can_carry(
        &suspended,
        &r,
        &detached(row.clone()),
        NOW,
        true
    ));
    let mut stranger = exec(ORIGIN);
    stranger.owner = false;
    assert!(!can_carry(&stranger, &r, &detached(row.clone()), NOW, true));
    let mut elsewhere = exec(ORIGIN);
    elsewhere.env = Some("00000000-0000-4000-8000-0000000000e2".into());
    assert!(!can_carry(
        &elsewhere,
        &r,
        &detached(row.clone()),
        NOW,
        true
    ));
    assert!(
        !can_carry(&exec(NEXT), &r, &detached(row), NOW, true),
        "not its ring"
    );
}

/// After a database restore (#2576): `recover` leaves a row `revoked` with no
/// credential and `rebind` leaves it `registered` with a new one. Nobody else
/// carries its ring in either state, and its receipt names no route.
#[test]
fn nobody_carries_for_a_restored_recipient_until_it_attaches() {
    let r = ring("pending");
    let origin = Carriers {
        recipient: false,
        origin: true,
    };
    for (lifecycle, credential, returned) in [
        ("revoked", None, false),
        ("registered", Some("h"), false),
        ("attached", None, false),
        ("detached", Some("h"), true),
        // An attachment that lapsed without a detach.
        ("attached", Some("h"), true),
    ] {
        let mut row = detached(recipient());
        row.lifecycle = lifecycle.into();
        row.credential_hash = credential.map(str::to_string);
        for timing in [true, false] {
            assert_eq!(
                can_carry(&exec(ORIGIN), &r, &row, NOW, timing),
                returned,
                "{lifecycle} {credential:?}"
            );
        }
        // Every stored state is from before the restore: only mail that was
        // read, or has expired, keeps its receipt, and that names no thread.
        for state in [
            "pending",
            "claimed",
            "spawning",
            "sent",
            "unknown",
            "rejected",
            "failed",
            "capped",
            "not_started",
            "satisfied",
        ] {
            let unread = ring(state);
            let mut read = ring(state);
            read.acknowledged = true;
            let mut expired = ring(state);
            expired.expires_at = NOW;
            for (r, waits) in [
                (&unread, state != "satisfied"),
                (&read, false),
                (&expired, false),
            ] {
                let m = receipt(r, false, Carriers::default(), &row, true, NOW);
                let restored = m
                    .get("fallback")
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.starts_with(wake::HOST_RESTORED));
                assert_eq!(restored, waits && !returned, "{lifecycle} {state}: {m:?}");
                assert!(
                    returned || m.get("host_thread_id").is_none(),
                    "{lifecycle} {state}: {m:?}"
                );
            }
        }
        let failed = receipt(&ring("failed"), false, Carriers::default(), &row, true, NOW);
        assert_eq!(
            failed.get("host_thread_id").is_some(),
            returned,
            "{failed:?}"
        );
        let who = if returned {
            origin
        } else {
            Carriers::default()
        };
        let m = receipt(&r, false, who, &row, true, NOW);
        if returned {
            assert_eq!(m["decision"], json!("pending"), "{m:?}");
            continue;
        }
        assert_eq!(m["reason"], json!("host_unattended"), "{m:?}");
        assert!(m.get("host_thread_id").is_none() && m.get("host_env").is_none());
        assert_eq!(m["fallback_paths"], json!([]));
        assert!(
            m["fallback"]
                .as_str()
                .unwrap()
                .starts_with(wake::HOST_RESTORED)
        );
    }
}

#[test]
fn the_recipient_s_own_shim_waits_out_an_open_turn() {
    let mut row = recipient();
    let mut r = ring("pending");
    assert!(can_carry(&exec(ME), &r, &row, NOW, true), "between turns");
    apply_turn(&mut row.t3, 41);
    r.ring_at = NOW - 59.0;
    assert!(
        !can_carry(&exec(ME), &r, &row, NOW, true),
        "near-miss: 59 s"
    );
    assert!(
        can_carry(&exec(ME), &r, &row, NOW, false),
        "receipts drop timing"
    );
    r.ring_at = NOW - 60.0;
    assert!(can_carry(&exec(ME), &r, &row, NOW, true));
    // A gate block's retry_at counts once, not on top of the 60 s.
    r.retry_at = Some(NOW + 1.0);
    assert!(!can_carry(&exec(ME), &r, &row, NOW, true));
    r.retry_at = Some(NOW);
    assert!(can_carry(&exec(ME), &r, &row, NOW, true));
    // A resumed attachment's first minute is the resumed turn's.
    let mut resumed = row.clone();
    start_attachment(&mut resumed.t3, NEXT, 2, NOW - 30.0);
    r.retry_at = None;
    assert!(!can_carry(&exec(ME), &r, &resumed, NOW, true));
    assert!(can_carry(&exec(ME), &r, &resumed, NOW + 30.0, true));
    // Not attached: its own shim cannot carry.
    assert!(!can_carry(&exec(ME), &r, &detached(row), NOW, true));
}

#[test]
fn a_claim_is_offered_only_on_a_due_unheld_ring_past_its_backoff() {
    let mut r = ring("pending");
    assert!(claimable(&r, NOW));
    r.ring_at = NOW + 1.0;
    assert!(!claimable(&r, NOW), "staggered");
    r.ring_at = NOW;
    r.retry_at = Some(NOW + 1.0);
    assert!(!claimable(&r, NOW));
    r.state = "not_started".into();
    r.retry_at = Some(NOW);
    assert!(claimable(&r, NOW));
    for state in ["claimed", "spawning", "sent", "unknown", "failed", "capped"] {
        r.state = state.into();
        assert!(!claimable(&r, NOW), "{state}");
    }
}

// ---- reports (tests 13, 16) -----------------------------------------------------------

#[test]
fn reports_follow_the_state_table() {
    for (from, to) in [
        ("claimed", "spawning"),
        ("claimed", "not_started"),
        ("spawning", "sent"),
        ("spawning", "unknown"),
        ("spawning", "not_started"),
        ("spawning", "rejected"),
    ] {
        assert!(transition_allowed(from, to), "{from} -> {to}");
    }
    for (from, to) in [
        ("claimed", "sent"),
        ("pending", "spawning"),
        ("sent", "unknown"),
        ("unknown", "sent"),
        ("claimed", "rejected"),
    ] {
        assert!(!transition_allowed(from, to), "{from} -> {to}");
    }
}

#[test]
fn not_started_charges_faults_where_they_happen() {
    // No server: backoff 20 s doubling to 10 minutes, never a fault.
    let mut r = ring("spawning");
    r.cap_charged = true;
    assert_eq!(
        not_started(&mut r, ME, Some(NO_SERVER), NOW),
        NotStarted::Retry
    );
    assert_eq!(
        (r.retry_at, r.attempts, r.cap_charged),
        (Some(NOW + 20.0), 0, false)
    );
    for _ in 0..10 {
        not_started(&mut r, ME, Some(NO_SERVER), NOW);
    }
    assert_eq!(r.server_backoff, Some(SERVER_BACKOFF_MAX));
    // The recipient's own shim: 20 s, 40 s, then failed.
    let mut own = ring("claimed");
    assert_eq!(
        not_started(&mut own, ME, Some("no_cli"), NOW),
        NotStarted::Retry
    );
    assert_eq!(own.retry_at, Some(NOW + 20.0));
    own.state = "claimed".into();
    not_started(&mut own, ME, Some("spawn_failed"), NOW);
    assert_eq!(own.retry_at, Some(NOW + 40.0));
    own.state = "claimed".into();
    assert_eq!(not_started(&mut own, ME, None, NOW), NotStarted::Failed);
    assert_eq!(own.state, "failed");
    // An originator's fault suspends it; the ring waits for another.
    let mut theirs = ring("claimed");
    assert_eq!(
        not_started(&mut theirs, ORIGIN, Some("no_binding"), NOW),
        NotStarted::SuspendOrigin
    );
    assert_eq!((theirs.attempts, theirs.retry_at), (0, None));
    // A launch dropped past the shim's own deadline is no fault.
    let mut late = ring("spawning");
    assert_eq!(
        not_started(&mut late, ME, Some(LATE), NOW),
        NotStarted::Retry
    );
    assert_eq!(late.attempts, 0);
    // A grant's reservation comes back with its refund.
    let mut grant = ring("spawning");
    grant.reason = "lease_grant".into();
    grant.cap_charged = true;
    not_started(&mut grant, ME, Some(NO_SERVER), NOW);
    assert!(grant.cap_reserved && !grant.cap_charged);
    // ...but a third own fault ends it `failed` without a spawn, which
    // frees the slot (§4.5).
    grant.attempts = MAX_FAULTS - 1;
    grant.state = "spawning".into();
    grant.cap_charged = true;
    grant.cap_reserved = false;
    assert_eq!(
        not_started(&mut grant, ME, Some("spawn_failed"), NOW),
        NotStarted::Failed
    );
    assert!(!grant.cap_reserved && !grant.cap_charged, "{grant:?}");
}

#[test]
fn a_host_report_parses_only_the_shapes_the_shim_sends() {
    let ok = json!({"wake_id": 4, "token": ME, "state": "sent", "run_id": "run_1:a%3A-b.c"});
    let r = parse_report(ok.as_object().unwrap()).unwrap();
    assert_eq!((r.wake_id, r.state.as_str()), (4, "sent"));
    for bad in [
        json!({"wake_id": 0, "token": ME, "state": "sent"}),
        json!({"wake_id": 4, "token": "short", "state": "sent"}),
        json!({"wake_id": 4, "token": ME, "state": "claimed"}),
        json!({"wake_id": 4, "token": ME, "state": "sent", "run_id": "a b"}),
        json!({"wake_id": 4, "token": ME, "state": "unknown", "error": "Not Lower"}),
    ] {
        let err = parse_report(bad.as_object().unwrap()).unwrap_err();
        assert_eq!(err.public().code, "invalid_host_report", "{bad}");
    }
}

// ---- receipts (test 23) ------------------------------------------------------------

#[test]
fn every_ring_state_has_its_receipt() {
    let row = recipient();
    let none = Carriers::default();
    let case = |r: &Ring, held: bool, who: Carriers| {
        let m = receipt(r, held, who, &row, false, NOW);
        assert_eq!(m["route"], json!("t3"));
        (
            m["decision"].as_str().unwrap().to_string(),
            m["reason"].as_str().unwrap().to_string(),
        )
    };
    let pair = |d: &str, r: &str| (d.to_string(), r.to_string());
    assert_eq!(case(&ring("sent"), false, none), pair("rung", "host_sent"));
    assert_eq!(
        case(&ring("spawning"), false, none),
        pair("rung", "host_starting")
    );
    assert_eq!(
        case(&ring("claimed"), false, none),
        pair("pending", "host_starting")
    );
    assert_eq!(
        case(&ring("unknown"), false, none),
        pair("rung", "host_unconfirmed")
    );
    assert_eq!(
        case(&ring("rejected"), false, none),
        pair("no_path", "host_route_stale")
    );
    assert_eq!(
        case(&ring("failed"), false, none),
        pair("no_path", "host_send_failed")
    );
    assert_eq!(
        case(&ring("capped"), false, none),
        pair("capped", "host_cap")
    );
    assert_eq!(
        case(&ring("satisfied"), false, none),
        pair("not_needed", "host_satisfied")
    );
    assert_eq!(case(&ring("pending"), true, none), pair("pending", "held"));
    let own = Carriers {
        recipient: true,
        origin: false,
    };
    let origin = Carriers {
        recipient: false,
        origin: true,
    };
    assert_eq!(
        case(&ring("pending"), false, own),
        pair("pending", "recipient_executor")
    );
    let mut staggered = ring("pending");
    staggered.ring_at = NOW + 5.0;
    assert_eq!(
        case(&staggered, false, origin),
        pair("pending", "staggered")
    );
    let mut no_server = ring("not_started");
    no_server.server_backoff = Some(20.0);
    assert_eq!(
        case(&no_server, false, origin),
        pair("pending", "host_retrying")
    );
    let mut retry = ring("not_started");
    retry.attempts = 1;
    retry.retry_at = Some(NOW + 20.0);
    assert_eq!(case(&retry, false, own), pair("pending", "host_retrying"));
    assert_eq!(
        case(&ring("pending"), false, none),
        pair("no_path", "host_unattended")
    );
    // The unconfirmed receipt says the board will not send again.
    let m = receipt(&ring("unknown"), false, none, &row, false, NOW);
    assert!(
        m["note"]
            .as_str()
            .unwrap()
            .contains("will not send it again")
    );
}

#[test]
fn only_the_recipient_s_owner_gets_the_route_s_ids() {
    let row = recipient();
    let owner = receipt(
        &ring("pending"),
        false,
        Carriers::default(),
        &row,
        true,
        NOW,
    );
    assert_eq!(owner["host_thread_id"], json!(THREAD));
    assert!(
        owner["fallback"]
            .as_str()
            .unwrap()
            .starts_with(HOST_UNATTENDED_2A)
    );
    let other = receipt(
        &ring("pending"),
        false,
        Carriers::default(),
        &row,
        false,
        NOW,
    );
    assert!(other.get("host_thread_id").is_none() && other.get("host_env").is_none());
    assert_eq!(other["fallback_paths"], json!([]));
    let text = serde_json::to_string(&other).unwrap();
    assert!(!text.contains(THREAD) && !text.contains(ENV));
    // A stale route never hands out its ids, even to the owner.
    let stale = receipt(
        &ring("rejected"),
        false,
        Carriers::default(),
        &row,
        true,
        NOW,
    );
    assert!(stale.get("host_thread_id").is_none());
}
