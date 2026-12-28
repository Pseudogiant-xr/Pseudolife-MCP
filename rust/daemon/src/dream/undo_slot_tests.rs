//! Whose value it is by the stamps alone ([`SlotUndo::again`], #2721): notes
//! that leave no source (`memory.traces.enabled` off), and records which a
//! newer run's undo wrote back. What the sources show is tested on a bank
//! (`rollback_later_tests.rs`).

use std::collections::HashMap;

use super::*;
use crate::stores::cortex_write::WriteOutcome;

const RUN: Window = Window {
    started_at: 9.0,
    finished_at: Some(12.0),
};

/// One write of `slot`, by a dream or by a promoted note, naming no source.
fn write(store: &mut CortexStore, value: &str, now: f64, dream: bool) -> WriteOutcome {
    let written = store.write_fact(&FactWrite {
        entity: "Dana",
        attribute: "team",
        value,
        raw: Default::default(),
        embedding: vec![1.0, 0.0].into(),
        slot_embedding: None,
        confidence: 0.8,
        support: Some("agent"),
        now,
        hlc: ((now * 1000.0) as i64, 0),
        writer_id: Some("w".into()),
        session_id: None,
        freshness_class: "slow".into(),
        authority: Resolved::Inherit,
        distortion_tolerance: Resolved::Inherit,
        provenance: Vec::new(),
        source: Source::Unknown,
        stance: None,
        force_contend: false,
        dream,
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

/// Undoes `rows` (newest first) at `now`; `newer`: the rows of the newer
/// runs, all undone, and when the last of them was.
fn undo(
    store: CortexStore,
    rows: &[Slot],
    newer: (&[Slot], Option<f64>),
    traced: bool,
    now: f64,
) -> (Vec<String>, CortexStore) {
    let mut journaled = Journaled {
        newer_undone_at: newer.1,
        ..Journaled::default()
    };
    for r in rows.iter().chain(newer.0) {
        journaled.add(&r.action, None, r.at);
    }
    let stamp = Stamp {
        now,
        hlc: ((now * 1000.0) as i64, 0),
        writer_id: "w".into(),
        session_id: None,
        freshness_class: "slow".into(),
    };
    let (state, vectors) = (|_| EntryState::Live, HashMap::new());
    let mut undo = SlotUndo::new(store, &RUN, journaled, traced, &state, &vectors, stamp);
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
        (Some(10.2), WRITTEN_ELSEWHERE, Some("payments")),
        (None, REVERTED, None),
    ] {
        let mut store = CortexStore::default();
        write(&mut store, "payments", 10.0, true);
        if let Some(at) = again {
            write(&mut store, "payments", at, false);
        }
        let rows = [row("inserted", None, "payments", 10.5)];
        let (got, store) = undo(store, &rows, (&[], None), false, 20.0);
        assert_eq!((got[0].as_str(), current(&store)), (outcome, left));
    }
}

/// A newer run confirmed the value: its stamp stands where another write's
/// would. The value stays where a write might leave no source, and only
/// there.
#[test]
fn a_newer_runs_confirm_hides_a_write_only_where_notes_leave_no_source() {
    for (traced, outcome, left) in [
        (false, WRITTEN_ELSEWHERE, Some("payments")),
        (true, REVERTED, None),
    ] {
        let mut store = CortexStore::default();
        write(&mut store, "payments", 10.0, true);
        write(&mut store, "payments", 30.0, true);
        let rows = [row("inserted", None, "payments", 10.5)];
        let newer = [row("confirmed", Some("payments"), "payments", 30.5)];
        let (got, store) = undo(store, &rows, (&newer, Some(41.0)), traced, 50.0);
        assert_eq!((got[0].as_str(), current(&store)), (outcome, left));
    }
}

/// A newer run replaced the value and its undo wrote it back: the new
/// record is no later write. One before the newer run still shows, in the
/// record that run displaced, and one after its undo in the new record.
#[test]
fn a_value_written_back_by_a_newer_undo_is_read_through_the_displaced_one() {
    for (before, after, outcome, left) in [
        (None, None, REVERTED, None),
        (Some(20.0), None, WRITTEN_ELSEWHERE, Some("payments")),
        (None, Some(45.0), WRITTEN_ELSEWHERE, Some("payments")),
    ] {
        let mut store = CortexStore::default();
        write(&mut store, "payments", 10.0, true);
        if let Some(at) = before {
            write(&mut store, "payments", at, false);
        }
        write(&mut store, "ledger", 30.0, true);
        write(&mut store, "payments", 40.0, false);
        if let Some(at) = after {
            write(&mut store, "payments", at, false);
        }
        let rows = [row("inserted", None, "payments", 10.5)];
        let newer = [row("superseded", Some("payments"), "ledger", 30.5)];
        let (got, store) = undo(store, &rows, (&newer, Some(41.0)), false, 50.0);
        assert_eq!((got[0].as_str(), current(&store)), (outcome, left));
    }
}

/// A value put in anew after the dream's went, by a note that leaves no
/// source, is not the dream's.
#[test]
fn a_value_created_again_after_the_dream_stays() {
    let mut store = CortexStore::default();
    write(&mut store, "payments", 10.0, true);
    write(&mut store, "ledger", 20.0, false);
    write(&mut store, "payments", 25.0, false);
    let rows = [row("inserted", None, "payments", 10.5)];
    let (got, store) = undo(store, &rows, (&[], None), false, 50.0);
    assert_eq!(got, [WRITTEN_ELSEWHERE]);
    assert_eq!(current(&store), Some("payments"));
}

/// Two writes of one run to one slot are undone in one go: the value the
/// first step puts back is the undo's own, not a later write.
#[test]
fn a_slot_the_run_wrote_twice_is_undone_whole() {
    let mut store = CortexStore::default();
    write(&mut store, "billing", 1.0, false);
    write(&mut store, "payments", 10.0, true);
    write(&mut store, "ledger", 11.0, true);
    let rows = [
        row("superseded", Some("payments"), "ledger", 11.5),
        row("superseded", Some("billing"), "payments", 10.5),
    ];
    let (got, store) = undo(store, &rows, (&[], None), false, 50.0);
    assert_eq!(got, [REVERTED, REVERTED]);
    assert_eq!(current(&store), Some("billing"));
}
