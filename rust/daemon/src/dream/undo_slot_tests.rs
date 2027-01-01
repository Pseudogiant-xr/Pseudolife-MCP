//! Whose value it is by the marks and stamps on its records
//! ([`SlotUndo::somebody_elses`], #2721), for the stories a bank test
//! (`rollback_later_tests.rs`) cannot stage exactly.

use std::collections::HashMap;

use super::*;
use crate::read::history::{history, written_at};
use crate::stores::cortex_members::MemberOutcome;
use crate::stores::cortex_write::WriteOutcome;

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
        said_at: None,
        deliberate: by == By::Hand,
    });
    written.unwrap()
}

/// The journal row of a write at `at`.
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

/// A run's window: it began at `from` and finished two seconds later.
fn window(from: f64) -> Window {
    Window {
        started_at: from,
        finished_at: Some(from + 2.0),
        legacy: false,
    }
}

/// Undoes `rows`, newest first, of the run of `window` at `now`.
fn undo(store: CortexStore, rows: &[Slot], window: Window, now: f64) -> (Vec<String>, CortexStore) {
    let stamp = Stamp {
        now,
        hlc: ((now * 1000.0) as i64, 0),
        writer_id: "w".into(),
        session_id: None,
        freshness_class: "slow".into(),
    };
    let (state, vectors) = (|_| EntryState::Live, HashMap::new());
    let mut undo = SlotUndo::new(store, &window, &state, &vectors, stamp);
    let outcomes = rows.iter().map(|r| undo.reverse(r).0).collect();
    (outcomes, undo.store)
}

fn current(store: &CortexStore) -> Option<&str> {
    let i = store.current.get(&slot_key("Dana", "team"))?;
    Some(store.records[*i].value.as_str())
}

fn parked(store: &CortexStore) -> Vec<&str> {
    let records = store.records.iter().filter(|r| r.status == "contested");
    records.map(|r| r.value.as_str()).collect()
}

/// `billing` by hand, and `payments` by hand but too unsure to replace it.
fn parked_by_hand() -> CortexStore {
    let mut store = CortexStore::default();
    write(&mut store, "billing", 1.0, By::Hand);
    let out = write_at(&mut store, "payments", 2.0, By::Hand, 0.3);
    assert_eq!(out.action, "contested");
    store
}

/// [`parked_by_hand`], whose `payments` the run at 9 made current at 10,
/// and that run's row.
fn taken_over() -> (CortexStore, [Slot; 1]) {
    let mut store = parked_by_hand();
    write_at(&mut store, "payments", 10.0, By::Dream, 0.9);
    let row = row("superseded", Some("billing"), "payments", 10.0);
    (store, [row])
}

/// The row has its write's own stamp, so the very next write is a later one.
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
            write(&mut store, "payments", 10.001, by);
        }
        let rows = [row("inserted", None, "payments", 10.0)];
        let (got, store) = undo(store, &rows, window(9.0), 20.0);
        assert_eq!((got[0].as_str(), current(&store)), (outcome, left));
    }
}

/// A dream that says its value twice has not written it later.
#[test]
fn a_dream_that_confirms_its_own_value_takes_it_back() {
    let mut store = CortexStore::default();
    write(&mut store, "payments", 10.0, By::Dream);
    write(&mut store, "payments", 11.0, By::Dream);
    let rows = [
        row("confirmed", Some("payments"), "payments", 11.0),
        row("inserted", None, "payments", 10.0),
    ];
    let (got, store) = undo(store, &rows, window(9.0), 20.0);
    assert_eq!(got[1], REVERTED);
    assert_eq!(current(&store), None);
}

/// A newer dream confirmed the value, with or without a note having said it
/// first. Nothing of that dream's journal is asked for.
#[test]
fn a_newer_dreams_confirm_hides_no_note_and_is_none_itself() {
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
        let rows = [row("inserted", None, "payments", 10.0)];
        let (got, store) = undo(store, &rows, window(9.0), 50.0);
        assert_eq!((got[0].as_str(), current(&store)), (outcome, left));
    }
}

/// A newer dream replaced the value, was undone, and compaction then took
/// the record it had replaced: what stands in its place says who wrote it.
#[test]
fn a_value_put_back_keeps_who_said_it_without_its_history() {
    for (by, outcome, left) in [
        (Some(By::Note), WRITTEN_ELSEWHERE, Some("payments")),
        (Some(By::Hand), WRITTEN_ELSEWHERE, Some("payments")),
        (None, REVERTED, None),
    ] {
        let mut store = CortexStore::default();
        write(&mut store, "payments", 10.0, By::Dream);
        if let Some(by) = by {
            write(&mut store, "payments", 20.0, by);
        }
        write(&mut store, "ledger", 30.0, By::Dream);
        let newer = [row("superseded", Some("payments"), "ledger", 30.0)];
        let (got, mut store) = undo(store, &newer, window(29.0), 40.0);
        assert_eq!(got, [REVERTED]);
        let live = &store.records[store.current[&slot_key("Dana", "team")]];
        assert_eq!((live.asserted_at, live.last_confirmed), (40.0, 40.0));
        assert_eq!(since(live), if by.is_some() { 20.0 } else { 10.0 });

        store.compact(0, 0.0, 45.0, &[(9.0, 12.0)], None);
        assert_eq!(store.records.len(), 1);
        let rows = [row("inserted", None, "payments", 10.0)];
        let (got, store) = undo(store, &rows, window(9.0), 50.0);
        assert_eq!((got[0].as_str(), current(&store)), (outcome, left));
    }
}

/// The dream made an agent's parked value current, so `hand` is on it from
/// before. Set anew by hand, whoever replaced it in between, it is the
/// agent's; put back by a newer dream's undo, it is still the dream's.
#[test]
fn a_hand_mark_from_before_is_told_from_a_value_set_anew() {
    for between in [By::Hand, By::Dream] {
        let (mut store, rows) = taken_over();
        write_at(&mut store, "ledger", 30.0, between, 0.95);
        write_at(&mut store, "payments", 35.0, By::Hand, 0.95);
        if between == By::Dream {
            let newer = [row("superseded", Some("payments"), "ledger", 30.0)];
            store = undo(store, &newer, window(29.0), 40.0).1;
        }
        let (got, store) = undo(store, &rows, window(9.0), 50.0);
        assert_eq!(got, [WRITTEN_ELSEWHERE]);
        assert_eq!(current(&store), Some("payments"));
    }

    let (mut store, rows) = taken_over();
    write_at(&mut store, "ledger", 30.0, By::Dream, 0.95);
    let newer = [row("superseded", Some("payments"), "ledger", 30.0)];
    let (_, store) = undo(store, &newer, window(29.0), 40.0);
    let (got, store) = undo(store, &rows, window(9.0), 50.0);
    assert_eq!(got, [REVERTED]);
    assert_eq!(current(&store), Some("billing"));
    assert_eq!(parked(&store), ["payments"]);
}

/// The same for a parked value the quarantine promoted, where any mark may
/// be from before. A contender parked and rejected since says nothing.
#[test]
fn a_promoted_value_stays_only_if_somebody_said_it_after() {
    for (again, outcome, left) in [
        (Some(By::Hand), WRITTEN_ELSEWHERE, "payments"),
        (Some(By::Note), WRITTEN_ELSEWHERE, "payments"),
        (None, REVERTED, "billing"),
    ] {
        let mut store = parked_by_hand();
        let (source, hlc) = (Source::Unknown, Some((10_000, 0)));
        store
            .resolve(
                "Dana", "team", true, 10.0, "agent", hlc, true, None, &source,
            )
            .unwrap();
        assert_eq!(current(&store), Some("payments"));
        if let Some(by) = again {
            write(&mut store, "payments", 10.001, by);
        }
        write_at(&mut store, "ledger", 30.0, By::Dream, 0.1);
        assert_eq!(parked(&store), ["ledger"]);
        let newer = [row("contested", Some("payments"), "ledger", 30.0)];
        let (got, store) = undo(store, &newer, window(29.0), 40.0);
        assert_eq!(got, [REVERTED]);
        let rows = [row(
            "quarantine_promoted",
            Some("billing"),
            "payments",
            10.0,
        )];
        let (got, store) = undo(store, &rows, window(9.0), 50.0);
        assert_eq!((got[0].as_str(), current(&store)), (outcome, Some(left)));
    }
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
        row("superseded", Some("payments"), "ledger", 11.0),
        row("superseded", Some("billing"), "payments", 10.0),
    ];
    let (got, store) = undo(store, &rows, window(9.0), 50.0);
    assert_eq!(got, [REVERTED, REVERTED]);
    assert_eq!(current(&store), Some("billing"));
}

fn add(store: &mut CortexStore, member: &str, now: f64, by: By) -> MemberOutcome {
    store.add_member(&MemberWrite {
        entity: "Dana",
        attribute: "team",
        member,
        embedding: vec![0.0, now as f32].into(),
        confidence: 0.8,
        now,
        hlc: ((now * 1000.0) as i64, 0),
        writer_id: Some("w".into()),
        session_id: None,
        support: Some("agent".into()),
        provenance: Vec::new(),
        source: match by {
            By::Hand => Source::Hand,
            _ => Source::Unknown,
        },
        dream: by == By::Dream,
        said_at: None,
        deliberate: by == By::Hand,
        confirm_only: false,
    })
}

/// The dream made a list of a single value, somebody respelled that value in
/// it, and the undo makes it a single value again: in their spelling. So it
/// does when a later dream took the entry and its undo wrote it again.
#[test]
fn a_list_undone_keeps_the_spelling_somebody_gave_its_entry() {
    for taken_later in [false, true] {
        let mut store = CortexStore::default();
        write(&mut store, "billing", 1.0, By::Hand);
        let added = add(&mut store, "ledger", 10.0, By::Dream);
        assert_eq!(added.action, "member_added");
        let respelled = add(&mut store, "Billing", 15.0, By::Hand);
        assert_eq!(respelled.action, "member_respelled");
        if taken_later {
            let taken = store.remove_member("Dana", "team", "Billing", 20.0, Some("agent"), true);
            assert_eq!(taken.action, "member_removed");
            let rows = [Slot {
                kind: "member".into(),
                prev_kind: Some("set".into()),
                ..row("member_removed", Some("Billing"), "Billing", 20.0)
            }];
            let (got, undone) = undo(store, &rows, window(19.0), 30.0);
            assert_eq!(got, [REVERTED]);
            store = undone;
        }
        let rows = [Slot {
            kind: "member".into(),
            ..row("member_added", Some("billing"), "ledger", 10.0)
        }];
        let (got, store) = undo(store, &rows, window(9.0), 40.0);
        assert_eq!(got, [REVERTED]);
        assert_eq!(current(&store), Some("Billing"), "{taken_later}");
        let live = &store.records[store.current[&slot_key("Dana", "team")]];
        assert_eq!(live.embedding.as_deref(), Some(&[0.0, 15.0][..]));
    }
}

/// A value replaced by its own new spelling was never parked, so an undo
/// parks nothing in its name.
#[test]
fn a_replaced_spelling_is_not_taken_for_a_settled_contender() {
    let mut store = CortexStore::default();
    write(&mut store, "payments", 9.5, By::Hand);
    write(&mut store, "Payments", 9.6, By::Hand);
    write(&mut store, "ledger", 9.7, By::Hand);
    write(&mut store, "payments", 10.0, By::Dream);
    let rows = [row("superseded", Some("ledger"), "payments", 10.0)];
    let (got, store) = undo(store, &rows, window(9.0), 20.0);
    assert_eq!(got, [REVERTED]);
    assert_eq!(current(&store), Some("ledger"));
    assert_eq!(parked(&store), Vec::<&str>::new());
}

/// Neither is one that a list entry replaced, however often it was spelled
/// anew: no row of the entry shows that something was parked.
#[test]
fn a_replaced_entry_is_not_taken_for_a_settled_contender() {
    let mut store = CortexStore::default();
    write(&mut store, "billing", 1.0, By::Hand);
    write(&mut store, "BILLING", 9.5, By::Hand);
    for (member, at) in [("billing", 9.6), ("Billing", 9.7)] {
        assert_eq!(
            add(&mut store, member, at, By::Hand).action,
            "member_respelled"
        );
    }
    let taken = store.remove_member("Dana", "team", "Billing", 9.8, Some("agent"), false);
    assert_eq!(taken.action, "member_removed");
    let added = add(&mut store, "billing", 10.0, By::Dream);
    assert_eq!(added.action, "member_added");
    let rows = [Slot {
        kind: "member".into(),
        prev_kind: Some("set".into()),
        ..row("member_added", None, "billing", 10.0)
    }];
    let (got, store) = undo(store, &rows, window(9.0), 20.0);
    assert_eq!(got, [REVERTED]);
    assert_eq!(parked(&store), Vec::<&str>::new());
}

/// Somebody parks a value, spells it anew while a dream runs, and the dream
/// reads it too: undoing the dream leaves what they parked.
#[test]
fn a_parked_value_spelled_anew_stays_when_the_dream_is_undone() {
    let mut store = parked_by_hand();
    let respelled = write_at(&mut store, "Payments", 9.5, By::Hand, 0.3);
    assert_eq!(respelled.action, "contested");
    let read = write_at(&mut store, "payments", 10.0, By::Dream, 0.3);
    assert_eq!(read.action, "contested");
    let rows = [row("contested", Some("billing"), "payments", 10.0)];
    let (got, store) = undo(store, &rows, window(9.0), 20.0);
    assert_eq!(got, [WRITTEN_ELSEWHERE]);
    assert_eq!(parked(&store), ["Payments"]);
}

/// Whether a dream over a note saved at `said_at` is held off the slot.
fn older(store: &CortexStore, said_at: f64) -> bool {
    let key = slot_key("Dana", "team");
    store
        .outdated_by(&key, "sales", Some(said_at), false)
        .is_some()
}

/// The undo is nobody's word on the value. What it leaves or puts back counts
/// from when somebody said it last (#2842).
#[test]
fn an_undo_does_not_date_the_value_it_leaves() {
    // The agent put the old value back at 20, before the undo.
    let mut store = CortexStore::default();
    write(&mut store, "billing", 1.0, By::Hand);
    write(&mut store, "payments", 10.0, By::Dream);
    let rows = [row("superseded", Some("billing"), "payments", 10.0)];
    write(&mut store, "billing", 20.0, By::Hand);
    let (got, store) = undo(store, &rows, window(9.0), 40.0);
    assert_eq!(
        (got, current(&store)),
        (vec![REVERTED.to_string()], Some("billing"))
    );
    assert!(older(&store, 15.0) && !older(&store, 30.0));
    let live = store.lookup("Dana", "team").expect("the value");
    assert_eq!((live.last_confirmed, written_at(live)), (40.0, 20.0));

    // Another dream did, and the agent's word is from 5.
    let mut store = CortexStore::default();
    write(&mut store, "billing", 1.0, By::Hand);
    write(&mut store, "billing", 5.0, By::Hand);
    write_at(&mut store, "payments", 10.0, By::Dream, 0.95);
    write_at(&mut store, "billing", 20.0, By::Dream, 0.95);
    let (got, store) = undo(store, &rows, window(9.0), 40.0);
    assert_eq!(
        (got, current(&store)),
        (vec![REVERTED.to_string()], Some("billing"))
    );
    assert!(older(&store, 3.0) && !older(&store, 8.0));

    // A dream had made the agent's parked value current, and the next one
    // replaced it.
    let (mut store, _) = taken_over();
    write_at(&mut store, "ledger", 20.0, By::Dream, 0.95);
    let rows = [row("superseded", Some("payments"), "ledger", 20.0)];
    let (got, store) = undo(store, &rows, window(19.0), 40.0);
    assert_eq!(
        (got, current(&store)),
        (vec![REVERTED.to_string()], Some("payments"))
    );
    assert!(older(&store, 1.0) && !older(&store, 8.0));
}

/// The history of a list says when somebody added an entry again, not when the
/// dream that had taken it was undone.
#[test]
fn an_undo_leaves_when_an_entry_was_added_again() {
    let mut store = CortexStore::default();
    add(&mut store, "Robin", 1.0, By::Hand);
    let taken = store.remove_member("Dana", "team", "Robin", 10.0, Some("agent"), true);
    assert_eq!(taken.action, "member_removed");
    add(&mut store, "Robin", 20.0, By::Hand);
    let rows = [Slot {
        kind: "member".into(),
        prev_kind: Some("set".into()),
        ..row("member_removed", Some("Robin"), "Robin", 10.0)
    }];
    let (got, store) = undo(store, &rows, window(9.0), 40.0);
    assert_eq!(got, [REVERTED]);
    let told = history(&store, "Dana", "team", None, false, 50.0);
    let told = told["versions"].as_array().expect("versions").iter();
    let told: Vec<_> = told
        .map(|v| (v["event"].as_str(), v["at"].as_f64()))
        .collect();
    let at = |event, at| (Some(event), Some(at));
    assert_eq!(
        told,
        [at("added", 1.0), at("removed", 10.0), at("added", 20.0)]
    );
}
