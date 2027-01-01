//! The source-token rules (#2377): the reserved namespace, the birth stamp,
//! the merge table and the forget verdict.

use std::collections::BTreeSet;

use super::*;

fn prov(tokens: &[&str]) -> Vec<String> {
    tokens.iter().map(|t| t.to_string()).collect()
}

fn set(ids: &[i64]) -> BTreeSet<i64> {
    ids.iter().copied().collect()
}

#[test]
fn entry_id_reads_only_the_form_entry_token_writes() {
    assert_eq!(entry_id(&entry_token(42)), Some(42));
    assert_eq!(entry_id("entry:7"), Some(7));
    for near in [
        "entry:",
        "entry:0",
        "entry:-3",
        "entry:+3",
        "entry:007",
        "entry: 7",
        "entry:7 ",
        "entry:7x",
        "entry:1.0",
        "Entry:7",
        "entryway",
        "entry",
        "src:7",
        "ep:7",
        "entry:99999999999999999999",
    ] {
        assert_eq!(entry_id(near), None, "{near:?} is not an entry token");
    }
}

#[test]
fn the_reserved_namespace_and_its_near_misses() {
    for t in [
        "hand",
        "unattributed",
        "sources_forgotten",
        "entry:removed_by_hand",
        "entry:7",
        "entry:",
        "entry:x",
        "entry:007",
    ] {
        assert!(is_reserved(t), "{t:?} is reserved");
    }
    let marked = prov(&["entry:7", REMOVED_BY_HAND, LIST_ENTRY]);
    for mark in [REMOVED_BY_HAND, LIST_ENTRY] {
        assert_eq!(entry_id(mark), None);
        assert!(!names_a_note(mark));
    }
    assert_eq!(source_tokens(&marked), ["entry:7"]);
    // Caller text that only looks like a reserved token stays the caller's.
    for t in [
        "handbook",
        "Hand",
        "hand ",
        " hand",
        "hands",
        "secondhand",
        "unattributed-ish",
        "Unattributed",
        "sources",
        "forgotten",
        "sources_forgotten ",
        "Sources_forgotten",
        "sources-forgotten",
        "sources_forgotten_x",
        "entryway",
        "entry",
        "Entry:7",
        "src:7",
        "ep:abc",
        "unbacked",
        "dream:fast",
        "user",
    ] {
        assert!(!is_reserved(t), "{t:?} is not reserved");
    }
}

#[test]
fn attribution_is_known_only_with_a_marker_and_no_unattributed() {
    assert_eq!(attribution(&[]), Attribution::Unknown);
    assert_eq!(attribution(&prov(&["user", "src:4"])), Attribution::Unknown);
    assert_eq!(
        attribution(&prov(&["entry:3", "unattributed"])),
        Attribution::Unknown
    );
    assert_eq!(
        attribution(&prov(&["entry:3", "entry:5", "user"])),
        Attribution::Known {
            entries: set(&[3, 5]),
            hand: false
        }
    );
    assert_eq!(
        attribution(&prov(&["hand"])),
        Attribution::Known {
            entries: set(&[]),
            hand: true
        }
    );
    // A malformed entry form is not a marker.
    assert_eq!(attribution(&prov(&["entry:007"])), Attribution::Unknown);
}

#[test]
fn a_new_record_carries_its_writers_tokens() {
    let mut p = prov(&["user"]);
    stamp_new(&mut p, &Source::Entry(9));
    assert_eq!(p, prov(&["user", "entry:9"]));

    let mut p = Vec::new();
    stamp_new(&mut p, &Source::Hand);
    assert_eq!(p, prov(&["hand"]));

    // No source: the record is markerless, so its source set is unknown.
    let mut p = Vec::new();
    stamp_new(&mut p, &Source::None);
    assert!(p.is_empty());
    assert_eq!(attribution(&p), Attribution::Unknown);

    // A write of unknown source leaves a new record markerless.
    let mut p = prov(&["user"]);
    stamp_new(&mut p, &Source::Unknown);
    assert_eq!(attribution(&p), Attribution::Unknown);

    // A rollback restore carries the displaced record's reserved tokens
    // only, as they were.
    let mut p = Vec::new();
    stamp_new(
        &mut p,
        &Source::Carry(prov(&["entry:2", "unattributed", "user", "hand"])),
    );
    assert_eq!(p, prov(&["entry:2", "unattributed", "hand"]));

    // A restored record written before the tokens existed stays markerless.
    let mut p = Vec::new();
    stamp_new(&mut p, &Source::Carry(prov(&["user"])));
    assert!(p.is_empty());
}

/// The merge table: target Known or Unknown, incoming Known (entry or
/// hand), Unknown (a carried unknown record) or nothing.
#[test]
fn the_merge_table_never_makes_an_unknown_record_known() {
    let known = || prov(&["entry:1"]);
    let markerless = || prov(&["user"]);
    let unattributed = || prov(&["entry:1", "unattributed"]);

    // Known + entry: still Known, with both entries.
    let mut p = known();
    merge(&mut p, &Source::Entry(2));
    assert_eq!(p, prov(&["entry:1", "entry:2"]));
    assert_eq!(
        attribution(&p),
        Attribution::Known {
            entries: set(&[1, 2]),
            hand: false
        }
    );

    // Known + hand.
    let mut p = known();
    merge(&mut p, &Source::Hand);
    assert_eq!(
        attribution(&p),
        Attribution::Known {
            entries: set(&[1]),
            hand: true
        }
    );

    // Known + a Known carry: union, still Known.
    let mut p = known();
    merge(&mut p, &Source::Carry(prov(&["entry:3"])));
    assert_eq!(
        attribution(&p),
        Attribution::Known {
            entries: set(&[1, 3]),
            hand: false
        }
    );

    // Known + an Unknown carry: Unknown.
    let mut p = known();
    merge(&mut p, &Source::Carry(prov(&["user"])));
    assert_eq!(p, prov(&["entry:1", "unattributed"]));
    assert_eq!(attribution(&p), Attribution::Unknown);

    // Markerless (written before the fix) + entry: Unknown, the hole the
    // ruling names (a post-fix confirm must not make it look complete).
    let mut p = markerless();
    merge(&mut p, &Source::Entry(2));
    assert_eq!(p, prov(&["user", "unattributed", "entry:2"]));
    assert_eq!(attribution(&p), Attribution::Unknown);

    // Markerless + hand: Unknown, but the hand mark protects it.
    let mut p = markerless();
    merge(&mut p, &Source::Hand);
    assert_eq!(p, prov(&["user", "unattributed", "hand"]));
    assert_eq!(verdict(&p, &set(&[2]), |_| false), Verdict::Keep);

    // Unattributed + anything stays Unknown, and the mark is never removed.
    for s in [
        Source::Entry(2),
        Source::Hand,
        Source::Carry(prov(&["entry:4"])),
    ] {
        let mut p = unattributed();
        merge(&mut p, &s);
        assert!(p.iter().any(|t| t == UNATTRIBUTED), "{s:?}");
        assert_eq!(attribution(&p), Attribution::Unknown, "{s:?}");
    }

    // A markerless carry onto a markerless record: both unknown, so the
    // record is left as it was (a later marker stamps it first).
    let mut p = markerless();
    merge(&mut p, &Source::Carry(prov(&["user"])));
    assert_eq!(p, markerless());
    merge(&mut p, &Source::Entry(2));
    assert_eq!(attribution(&p), Attribution::Unknown);

    // No source changes nothing, Known or not.
    for start in [known(), markerless(), unattributed()] {
        let mut p = start.clone();
        merge(&mut p, &Source::None);
        assert_eq!(p, start);
    }

    // A write of unknown source (a dream claim tied to no entry) makes a
    // known record unknown, and leaves an unknown one as it was.
    let mut p = known();
    merge(&mut p, &Source::Unknown);
    assert_eq!(p, prov(&["entry:1", "unattributed"]));
    assert_eq!(verdict(&p, &set(&[1]), |_| true), Verdict::Old);
    for start in [markerless(), unattributed()] {
        let mut p = start.clone();
        merge(&mut p, &Source::Unknown);
        assert_eq!(p, start);
    }

    // Merging is idempotent.
    let mut p = known();
    merge(&mut p, &Source::Entry(1));
    assert_eq!(p, known());
}

#[test]
fn the_verdict_retires_only_what_the_forgotten_entries_alone_supplied() {
    let live_all = |_: i64| true;
    // M1: a record the forgotten entry never supplied is kept.
    assert_eq!(
        verdict(&prov(&["entry:2"]), &set(&[1]), live_all),
        Verdict::Keep
    );
    // M2: the only source forgotten: retired, naming it.
    assert_eq!(
        verdict(&prov(&["entry:1"]), &set(&[1]), live_all),
        Verdict::Retire(1)
    );
    // M4: another live source keeps it.
    assert_eq!(
        verdict(&prov(&["entry:1", "entry:2"]), &set(&[1]), live_all),
        Verdict::Keep
    );
    // The other source no longer live (deleted or superseded earlier).
    assert_eq!(
        verdict(&prov(&["entry:1", "entry:2"]), &set(&[1]), |e| e != 2),
        Verdict::Retire(1)
    );
    // Both forgotten together (a digest with its entry): the smallest is named.
    assert_eq!(
        verdict(&prov(&["entry:5", "entry:3"]), &set(&[3, 5]), live_all),
        Verdict::Retire(3)
    );
    // M5: a hand mark keeps it, Known or not.
    assert_eq!(
        verdict(&prov(&["entry:1", "hand"]), &set(&[1]), live_all),
        Verdict::Keep
    );
    assert_eq!(
        verdict(
            &prov(&["entry:1", "unattributed", "hand"]),
            &set(&[1]),
            live_all
        ),
        Verdict::Keep
    );
    // Unknown source: the old-record rule decides.
    assert_eq!(verdict(&prov(&[]), &set(&[1]), live_all), Verdict::Old);
    assert_eq!(
        verdict(&prov(&["entry:1", "unattributed"]), &set(&[1]), live_all),
        Verdict::Old
    );
    // A caller-planted near-form is not a source.
    assert_eq!(
        verdict(&prov(&["entry:01", "entry:2"]), &set(&[1]), live_all),
        Verdict::Keep
    );
}

#[test]
fn a_record_left_with_no_live_source_is_marked_and_stays_unknown() {
    let p = |t: &[&str]| t.iter().map(|t| t.to_string()).collect::<Vec<_>>();
    let forgotten: BTreeSet<i64> = [1].into();
    // Every entry forgotten or no longer live, no hand mark: left unsourced.
    assert!(left_unsourced(&p(&["entry:1"]), &forgotten, |_| true));
    assert!(left_unsourced(
        &p(&["entry:1", "entry:2"]),
        &forgotten,
        |_| false
    ));
    // Near misses: another live entry, a hand mark, an unknown set, a record
    // naming no forgotten entry.
    assert!(!left_unsourced(
        &p(&["entry:1", "entry:2"]),
        &forgotten,
        |_| true
    ));
    assert!(!left_unsourced(
        &p(&["entry:1", "hand"]),
        &forgotten,
        |_| false
    ));
    assert!(!left_unsourced(
        &p(&["entry:1", "unattributed"]),
        &forgotten,
        |_| false
    ));
    assert!(!left_unsourced(&p(&[]), &forgotten, |_| false));
    assert!(!left_unsourced(&p(&["entry:2"]), &forgotten, |_| false));

    // The mark is added once, is not a marker, and a rollback carries it.
    let mut m = p(&["user"]);
    assert!(mark_sources_forgotten(&mut m));
    assert!(!mark_sources_forgotten(&mut m));
    assert_eq!(m, ["user", "sources_forgotten"]);
    assert!(sources_forgotten(&m));
    assert_eq!(attribution(&m), Attribution::Unknown);
    assert_eq!(source_tokens(&m), ["sources_forgotten"]);
    let mut restored = Vec::new();
    stamp_new(&mut restored, &Source::Carry(m.clone()));
    assert!(sources_forgotten(&restored));
    assert_eq!(attribution(&restored), Attribution::Unknown);
    // A source joining this markerless record stamps it unattributed, and
    // the mark (its own history) stays.
    merge(&mut m, &Source::Entry(5));
    assert!(sources_forgotten(&m) && m.contains(&"unattributed".to_string()));
    assert_eq!(attribution(&m), Attribution::Unknown);
}

#[test]
fn a_marked_record_that_still_names_a_superseded_entry_stays_known() {
    // [entry:1, entry:5]: 5 superseded, 1 forgotten. Left with no live
    // source, so marked; but entry:5 is still a marker, so the record is
    // known, and a later source joins without stamping `unattributed`.
    let forgotten: BTreeSet<i64> = [1].into();
    let mut p: Vec<String> = ["entry:1", "entry:5"].map(String::from).to_vec();
    assert!(left_unsourced(&p, &forgotten, |_| false));
    p.retain(|t| t != "entry:1");
    assert!(mark_sources_forgotten(&mut p));
    assert_eq!(p, ["entry:5", "sources_forgotten"]);
    assert_eq!(
        attribution(&p),
        Attribution::Known {
            entries: [5].into(),
            hand: false
        }
    );
    merge(&mut p, &Source::Entry(7));
    assert_eq!(p, ["entry:5", "sources_forgotten", "entry:7"]);
}

#[test]
fn a_carried_mark_lands_only_on_the_record_a_rollback_creates() {
    let carried = Source::Carry(["sources_forgotten"].map(String::from).to_vec());
    // A record the rollback creates takes the mark.
    let mut created = Vec::new();
    stamp_new(&mut created, &carried);
    assert_eq!(created, ["sources_forgotten"]);
    // An existing record a live note backs never does: the carried record
    // is of unknown source, so it stamps `unattributed`, nothing more.
    let mut existing: Vec<String> = ["entry:7"].map(String::from).to_vec();
    merge(&mut existing, &carried);
    assert_eq!(existing, ["entry:7", "unattributed"]);
    assert!(!sources_forgotten(&existing));
    let mut joined: Vec<String> = ["entry:7"].map(String::from).to_vec();
    merge(
        &mut joined,
        &Source::Carry(["entry:8", "sources_forgotten"].map(String::from).to_vec()),
    );
    assert_eq!(joined, ["entry:7", "entry:8"]);
}

#[test]
fn a_write_settles_its_source_against_the_entries_still_there() {
    // 1: deleted by a forget in this process; 3: dropped at the capacity
    // limit (gone, not forgotten); 5: superseded.
    let state = |id: i64| match id {
        1 => EntryState::Forgotten,
        3 => EntryState::Gone,
        5 => EntryState::Superseded,
        _ => EntryState::Live,
    };
    let carry = |t: &[&str]| Source::Carry(t.iter().map(|t| t.to_string()).collect());
    // A dream claim from a forgotten note writes nothing; from a live or a
    // superseded one, as before.
    assert_eq!(settle(Source::Entry(1), state), Settled::Forgotten(Some(1)));
    assert_eq!(settle(Source::Entry(3), state), Settled::Forgotten(Some(3)));
    for id in [2, 5] {
        assert_eq!(
            settle(Source::Entry(id), state),
            Settled::Write(Source::Entry(id))
        );
    }
    // A claim while traces are off is checked against its note the same
    // way, and written as of unknown source.
    for id in [1, 3] {
        assert_eq!(
            settle(Source::Untraced(id), state),
            Settled::Forgotten(Some(id))
        );
    }
    for id in [2, 5] {
        assert_eq!(entries_named(&Source::Untraced(id)), [id]);
        assert_eq!(
            settle(Source::Untraced(id), state),
            Settled::Write(Source::Unknown)
        );
    }
    // A confirm its note does not state (the literal gate's exemption) is
    // checked the same way, and written naming no source: it changes no
    // record's tokens.
    for id in [1, 3] {
        assert_eq!(
            settle(Source::Uncited(id), state),
            Settled::Forgotten(Some(id))
        );
    }
    for id in [2, 5] {
        assert_eq!(entries_named(&Source::Uncited(id)), [id]);
        assert_eq!(
            settle(Source::Uncited(id), state),
            Settled::Write(Source::None)
        );
    }
    let mut p = vec!["entry:9".to_string()];
    merge(&mut p, &Source::Uncited(2));
    assert_eq!(p, ["entry:9"]);
    // Sources naming no entry are never looked up or changed.
    for s in [Source::None, Source::Hand, Source::Unknown] {
        assert!(entries_named(&s).is_empty());
        assert_eq!(settle(s.clone(), state), Settled::Write(s));
    }
    // A carry that loses its last live source to a gone entry is one whose
    // sources were all forgotten: not restored (#2387), as one a forget
    // already stripped and marked is not.
    assert_eq!(
        settle(carry(&["entry:1"]), state),
        Settled::Forgotten(Some(1))
    );
    assert_eq!(
        settle(carry(&["entry:1", "entry:5"]), state),
        Settled::Forgotten(Some(1))
    );
    assert_eq!(
        settle(carry(&["sources_forgotten"]), state),
        Settled::Forgotten(None)
    );
    assert_eq!(
        settle(carry(&["entry:1", "entry:3"]), state),
        Settled::Forgotten(Some(1))
    );
    // A note the capacity limit dropped is no forget: its token goes, the
    // record is not marked, and it is restored as before.
    assert_eq!(
        settle(carry(&["entry:3"]), state),
        Settled::Write(carry(&[]))
    );
    assert_eq!(
        settle(carry(&["entry:3", "entry:5"]), state),
        Settled::Write(carry(&["entry:5"]))
    );
    assert_eq!(
        settle(carry(&["entry:5", "sources_forgotten"]), state),
        Settled::Forgotten(None)
    );
    // A marked carry something backs again is restored with the mark: a
    // live entry (a correction undone), a hand write, an unknown source.
    for backed in [["entry:2"], ["hand"], ["unattributed"]] {
        let mut t = vec!["sources_forgotten"];
        t.extend(backed);
        assert_eq!(settle(carry(&t), state), Settled::Write(carry(&t)));
    }
    // A record written before the tokens (no mark, no marker), or one whose
    // only entry is superseded but which no forget touched, is restored as
    // before: the mark alone says a forget emptied it.
    assert_eq!(settle(carry(&[]), state), Settled::Write(carry(&[])));
    assert_eq!(
        settle(carry(&["entry:5"]), state),
        Settled::Write(carry(&["entry:5"]))
    );
    // Near misses: another live entry, a hand mark, an unknown set, or no
    // gone entry at all: only the gone token leaves.
    assert_eq!(
        settle(carry(&["entry:1", "entry:2"]), state),
        Settled::Write(carry(&["entry:2"]))
    );
    assert_eq!(
        settle(carry(&["entry:1", "hand"]), state),
        Settled::Write(carry(&["hand"]))
    );
    assert_eq!(
        settle(carry(&["entry:1", "unattributed"]), state),
        Settled::Write(carry(&["unattributed"]))
    );
    assert_eq!(
        settle(carry(&["entry:5", "entry:2"]), state),
        Settled::Write(carry(&["entry:5", "entry:2"]))
    );
    assert_eq!(
        entries_named(&carry(&["entry:1", "hand", "entry:5"])),
        [1, 5]
    );
}
