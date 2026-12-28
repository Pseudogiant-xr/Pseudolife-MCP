//! Whose value it is by the marks and stamps on its records
//! ([`SlotUndo::written_elsewhere`], #2721), for the stories a bank test
//! (`rollback_later_tests.rs`) cannot stage exactly.

use std::collections::HashMap;

use super::*;
use crate::stores::cortex_write::WriteOutcome;

const RUN: Window = Window {
    started_at: 9.0,
    finished_at: Some(12.0),
};

/// Who writes: a dream (its claim tied to no note), an agent's tool call,
/// or a promoted note with `memory.traces.enabled` off.
#[derive(Clone, Copy, PartialEq)]
enum By {
    Dream,
    Hand,
    Note,
}

fn write(store: &mut CortexStore, value: &str, now: f64, by: By) -> WriteOutcome {
    write_at(store, value, now, by, 0.8)
}

fn write_at(store: &mut CortexStore, value: &str, now: f64, by: By, sure: f64) -> WriteOutcome {
    let written = store.write_fact(&FactWrite {
        entity: "Dana",
        attribute: "team",
        value,
        raw: Default::default(),
        embedding: vec![1.0, 0.0].into(),
        slot_embedding: None,
        confidence: sure,
        support: Some("agent"),
        now,
        hlc: ((now * 1000.0) as i64, 0),
        writer_id: Some("w".into()),
        session_id: None,
        freshness_class: "slow".into(),
        authority: Resolved::Inherit,
        distortion_tolerance: Resolved::Inherit,
        provenance: match by {
            By::Note => vec!["agent".into()],
            _ => Vec::new(),
        },
        source: match by {
            By::Hand => Source::Hand,
            _ => Source::Unknown,
        },
        stance: None,
        force_contend: false,
        dream: by == By::Dream,
    });
    written.unwrap()
}

/// The journal row of a write that ended just before `at`.
fn row(action: &str, prev: Option<&str>, new: &str, at: f64) -> Slot {
    Slot {
        seq: 0,
        entity: "Dana".into(),
        attribute: "team".into(),
        kind: "scalar".into(),
        prev_kind: prev.map(|_| "scalar".into()),
        prev_value: prev.map(str::to_string),
        prev_status: prev.map(|_| "current".into()),
        prev_confidence: prev.map(|_| 0.8),
        prev_support: prev.map(|_| "agent".into()),
        new_value: Some(new.into()),
        action: action.into(),
        at,
        chronicle_event_id: None,
    }
}

/// Undoes `rows` (newest first) of the run [`RUN`] at `now`, after the
/// `newer` run's, which was undone at the time beside them.
fn undo(
    store: CortexStore,
    rows: &[Slot],
    newer: Option<(&[Slot], f64)>,
    now: f64,
) -> (Vec<String>, CortexStore) {
    let mut journaled = Journaled::default();
    rows.iter().for_each(|r| journaled.add(r, None, None));
    if let Some((rows, at)) = newer {
        rows.iter().for_each(|r| journaled.add(r, None, Some(at)));
    }
    let stamp = Stamp {
        now,
        hlc: ((now * 1000.0) as i64, 0),
        writer_id: "w".into(),
        session_id: None,
        freshness_class: "slow".into(),
    };
    let (state, vectors) = (|_| EntryState::Live, HashMap::new());
    let mut undo = SlotUndo::new(store, &RUN, journaled, &state, &vectors, stamp);
    let outcomes = rows.iter().map(|r| undo.reverse(r).0).collect();
    (outcomes, undo.store)
}

fn current(store: &CortexStore) -> Option<&str> {
    let i = store.current.get(&slot_key("Dana", "team"))?;
    Some(store.records[*i].value.as_str())
}

/// A write between the dream's own and its journal row (`at` is taken a
/// moment later) is seen, although the row is the newer of the two.
#[test]
fn a_write_right_after_the_dreams_own_is_seen() {
    for (again, outcome, left) in [
        (Some(By::Note), WRITTEN_ELSEWHERE, Some("payments")),
        (Some(By::Hand), WRITTEN_ELSEWHERE, Some("payments")),
        (None, REVERTED, None),
    ] {
        let mut store = CortexStore::default();
        write(&mut store, "payments", 10.0, By::Dream);
        if let Some(by) = again {
            write(&mut store, "payments", 10.2, by);
        }
        let rows = [row("inserted", None, "payments", 10.5)];
        let (got, store) = undo(store, &rows, None, 20.0);
        assert_eq!((got[0].as_str(), current(&store)), (outcome, left));
    }
}

/// A dream that says its value twice has not written it later: with no note
/// tied to it, only the marks could tell, and there are none.
#[test]
fn a_dream_that_confirms_its_own_value_takes_it_back() {
    let mut store = CortexStore::default();
    write(&mut store, "payments", 10.0, By::Dream);
    write(&mut store, "payments", 11.0, By::Dream);
    let rows = [
        row("confirmed", Some("payments"), "payments", 11.5),
        row("inserted", None, "payments", 10.5),
    ];
    let (got, store) = undo(store, &rows, None, 20.0);
    assert_eq!(got[1], REVERTED);
    assert_eq!(current(&store), None);
}

/// A newer dream confirmed the value after the note did, over its stamp.
/// The note's mark is still there.
#[test]
fn a_newer_dreams_confirm_does_not_hide_a_note() {
    for (again, outcome, left) in [
        (true, WRITTEN_ELSEWHERE, Some("payments")),
        (false, REVERTED, None),
    ] {
        let mut store = CortexStore::default();
        write(&mut store, "payments", 10.0, By::Dream);
        if again {
            write(&mut store, "payments", 20.0, By::Note);
        }
        write(&mut store, "payments", 30.0, By::Dream);
        let rows = [row("inserted", None, "payments", 10.5)];
        let newer = [row("confirmed", Some("payments"), "payments", 30.5)];
        let (got, store) = undo(store, &rows, Some((&newer, 41.0)), 50.0);
        assert_eq!((got[0].as_str(), current(&store)), (outcome, left));
    }
}

/// A newer dream replaced the value and its undo wrote it back, without
/// the note's mark: the record that dream replaced still has it.
#[test]
fn a_value_a_newer_undo_wrote_back_keeps_its_history() {
    for (again, outcome, left) in [
        (true, WRITTEN_ELSEWHERE, Some("payments")),
        (false, REVERTED, None),
    ] {
        let mut store = CortexStore::default();
        write(&mut store, "payments", 10.0, By::Dream);
        if again {
            write(&mut store, "payments", 20.0, By::Note);
        }
        write(&mut store, "ledger", 30.0, By::Dream);
        write(&mut store, "payments", 40.0, By::Dream);
        let rows = [row("inserted", None, "payments", 10.5)];
        let newer = [row("superseded", Some("payments"), "ledger", 30.5)];
        let (got, store) = undo(store, &rows, Some((&newer, 41.0)), 50.0);
        assert_eq!((got[0].as_str(), current(&store)), (outcome, left));
    }
}

/// The dream made an agent's parked value current, so `hand` is on it from
/// before. A value the agent then set anew is the agent's; one that the
/// undo of a newer dream wrote back is not.
#[test]
fn a_hand_mark_from_before_is_told_from_a_value_set_anew() {
    let parked = || {
        let mut store = CortexStore::default();
        write(&mut store, "billing", 1.0, By::Hand);
        let out = write_at(&mut store, "payments", 2.0, By::Hand, 0.3);
        assert_eq!(out.action, "contested");
        write_at(&mut store, "payments", 10.0, By::Dream, 0.9);
        store
    };
    let rows = [row("superseded", Some("billing"), "payments", 10.5)];

    let mut store = parked();
    write_at(&mut store, "ledger", 20.0, By::Hand, 0.9);
    write_at(&mut store, "payments", 21.0, By::Hand, 0.9);
    let newer = [row("contested", Some("payments"), "audit", 30.5)];
    let (got, store) = undo(store, &rows, Some((&newer, 41.0)), 50.0);
    assert_eq!(got, [WRITTEN_ELSEWHERE]);
    assert_eq!(current(&store), Some("payments"));

    let mut store = parked();
    write_at(&mut store, "ledger", 30.0, By::Dream, 0.95);
    write_at(&mut store, "payments", 40.0, By::Hand, 0.95);
    let newer = [row("superseded", Some("payments"), "ledger", 30.5)];
    let (got, store) = undo(store, &rows, Some((&newer, 41.0)), 50.0);
    assert_eq!(got, [REVERTED]);
    assert_eq!(current(&store), Some("billing"));
}

/// Two writes of one run to one slot are undone in one go: the value the
/// first step puts back is the undo's own, not a later write.
#[test]
fn a_slot_the_run_wrote_twice_is_undone_whole() {
    let mut store = CortexStore::default();
    write(&mut store, "billing", 1.0, By::Hand);
    write(&mut store, "payments", 10.0, By::Dream);
    write(&mut store, "ledger", 11.0, By::Dream);
    let rows = [
        row("superseded", Some("payments"), "ledger", 11.5),
        row("superseded", Some("billing"), "payments", 10.5),
    ];
    let (got, store) = undo(store, &rows, None, 50.0);
    assert_eq!(got, [REVERTED, REVERTED]);
    assert_eq!(current(&store), Some("billing"));
}
