//! The source tokens as the cortex writers set them (#2377): births,
//! confirms, settles, resolves, member adds and conversions, and the guard
//! on caller provenance.

use std::collections::BTreeSet;

use super::*;
use crate::labels::Resolved;
use crate::stores::cortex::CortexStore;
use crate::stores::cortex_members::MemberWrite;
use crate::stores::cortex_write::FactWrite;

fn fw<'a>(v: &'a str, sup: &'static str, conf: f64, t: f64, source: Source) -> FactWrite<'a> {
    FactWrite {
        entity: "user",
        attribute: "favourite game",
        value: v,
        raw: Default::default(),
        embedding: vec![1.0, 0.0].into(),
        slot_embedding: Some(vec![0.0, 1.0].into()),
        confidence: conf,
        support: Some(sup),
        now: t,
        hlc: ((t * 1000.0) as i64, 0),
        writer_id: Some("w".into()),
        session_id: None,
        freshness_class: "evergreen".into(),
        authority: Resolved::Inherit,
        distortion_tolerance: Resolved::Inherit,
        provenance: Vec::new(),
        source: source.clone(),
        stance: None,
        force_contend: false,
        dream: matches!(source, Source::Entry(_)),
        said_at: None,
        deliberate: false,
    }
}

fn mw<'a>(m: &'a str, t: f64, source: Source) -> MemberWrite<'a> {
    MemberWrite {
        entity: "user",
        attribute: "board games",
        member: m,
        embedding: vec![1.0, 0.0].into(),
        confidence: 0.8,
        now: t,
        hlc: ((t * 1000.0) as i64, 0),
        writer_id: Some("w".into()),
        session_id: None,
        support: Some("user".into()),
        provenance: Vec::new(),
        dream: matches!(source, Source::Entry(_)),
        said_at: None,
        deliberate: false,
        source,
        confirm_only: false,
    }
}

/// The provenance of the record holding `value` that is current or
/// contested.
fn live_prov(s: &CortexStore, value: &str) -> Vec<String> {
    let found: Vec<&Vec<String>> = s
        .records
        .iter()
        .filter(|r| r.value == value && matches!(r.status.as_str(), "current" | "contested"))
        .map(|r| &r.provenance)
        .collect();
    assert_eq!(
        found.len(),
        1,
        "one live record holds {value:?}: {:?}",
        s.records
    );
    found[0].clone()
}

fn known(entries: &[i64], hand: bool) -> Attribution {
    Attribution::Known {
        entries: entries.iter().copied().collect::<BTreeSet<_>>(),
        hand,
    }
}

#[test]
fn births_carry_the_writers_source() {
    let mut s = CortexStore::default();
    s.write_fact(&fw("Azul", "agent", 0.9, 10.0, Source::Entry(7)))
        .unwrap();
    assert_eq!(attribution(&live_prov(&s, "Azul")), known(&[7], false));

    let mut s = CortexStore::default();
    s.write_fact(&fw("Azul", "user", 0.9, 10.0, Source::Hand))
        .unwrap();
    assert_eq!(live_prov(&s, "Azul"), ["hand"]);

    // A write that knows nothing of its source leaves the record unknown.
    let mut s = CortexStore::default();
    s.write_fact(&fw("Azul", "user", 0.9, 10.0, Source::None))
        .unwrap();
    assert_eq!(attribution(&live_prov(&s, "Azul")), Attribution::Unknown);

    let mut s = CortexStore::default();
    s.add_member(&mw("Wingspan", 10.0, Source::Entry(3)));
    s.add_member(&mw("Catan", 11.0, Source::Hand));
    assert_eq!(source_tokens(&live_prov(&s, "Wingspan")), ["entry:3"]);
    assert_eq!(source_tokens(&live_prov(&s, "Catan")), ["hand"]);
}

#[test]
fn caller_provenance_never_carries_a_reserved_token() {
    let mut s = CortexStore::default();
    let mut w = fw("Azul", "user", 0.9, 10.0, Source::None);
    w.provenance = [
        "hand",
        "entry:5",
        "unattributed",
        "sources_forgotten",
        "entry:x",
        "handbook",
        "entryway",
    ]
    .map(String::from)
    .to_vec();
    s.write_fact(&w).unwrap();
    let p = live_prov(&s, "Azul");
    assert_eq!(p, ["handbook", "entryway"]);
    assert_eq!(attribution(&p), Attribution::Unknown);

    // The same on a confirm and on a member add.
    let mut w = fw("Azul", "user", 0.9, 11.0, Source::Entry(2));
    w.provenance = vec!["hand".into(), "entry:1".into(), "secondhand".into()];
    s.write_fact(&w).unwrap();
    let p = live_prov(&s, "Azul");
    assert!(!p.iter().any(|t| t == "hand" || t == "entry:1"), "{p:?}");
    assert!(p.iter().any(|t| t == "secondhand"), "{p:?}");

    let mut m = mw("Root", 12.0, Source::Entry(4));
    m.provenance = vec!["hand".into(), "unattributed".into()];
    s.add_member(&m);
    assert_eq!(source_tokens(&live_prov(&s, "Root")), ["entry:4"]);
}

#[test]
fn a_confirm_joins_its_source_and_never_completes_an_old_record() {
    // Known + a second note: both.
    let mut s = CortexStore::default();
    s.write_fact(&fw("Azul", "agent", 0.9, 10.0, Source::Entry(1)))
        .unwrap();
    s.write_fact(&fw("Azul", "agent", 0.9, 11.0, Source::Entry(2)))
        .unwrap();
    assert_eq!(attribution(&live_prov(&s, "Azul")), known(&[1, 2], false));

    // A2: a record written before the fix (markerless), confirmed by the
    // dream from note 2: unknown for good.
    let mut s = CortexStore::default();
    s.write_fact(&fw("Azul", "agent", 0.9, 10.0, Source::None))
        .unwrap();
    s.write_fact(&fw("Azul", "agent", 0.9, 11.0, Source::Entry(2)))
        .unwrap();
    let p = live_prov(&s, "Azul");
    assert_eq!(p, ["unattributed", "entry:2"]);
    assert_eq!(verdict(&p, &[2].into(), |_| true), Verdict::Old);
    // A later Known-looking confirm changes nothing.
    s.write_fact(&fw("Azul", "agent", 0.9, 12.0, Source::Entry(3)))
        .unwrap();
    assert_eq!(attribution(&live_prov(&s, "Azul")), Attribution::Unknown);

    // A1: the same for a member.
    let mut s = CortexStore::default();
    s.add_member(&mw("Catan", 10.0, Source::None));
    s.add_member(&mw("Catan", 11.0, Source::Entry(2)));
    assert_eq!(attribution(&live_prov(&s, "Catan")), Attribution::Unknown);

    // A3: a hand confirm of an old member, then the dream from note 2:
    // unknown, and the hand mark keeps it.
    let mut s = CortexStore::default();
    s.add_member(&mw("Catan", 10.0, Source::None));
    s.add_member(&mw("Catan", 11.0, Source::Hand));
    s.add_member(&mw("Catan", 12.0, Source::Entry(2)));
    let p = live_prov(&s, "Catan");
    assert_eq!(attribution(&p), Attribution::Unknown);
    assert_eq!(verdict(&p, &[2].into(), |_| true), Verdict::Keep);
}

#[test]
fn a_hand_supersede_starts_a_fresh_source_set() {
    let mut s = CortexStore::default();
    s.write_fact(&fw("Catan", "agent", 0.9, 10.0, Source::Entry(1)))
        .unwrap();
    let r = s
        .write_fact(&fw("Azul", "user", 0.95, 11.0, Source::Hand))
        .unwrap();
    assert_eq!(r.action, "superseded");
    assert_eq!(live_prov(&s, "Azul"), ["hand"]);
    let old = s.records.iter().find(|r| r.value == "Catan").unwrap();
    assert_eq!(old.status, "superseded");
    assert_eq!(
        verdict(&live_prov(&s, "Azul"), &[1].into(), |_| true),
        Verdict::Keep
    );
}

#[test]
fn a_settled_or_confirmed_contender_keeps_its_sources() {
    // Known: the contender from note 1, then a hand write makes its value
    // current; the value keeps note 1 and gains the hand mark.
    let mut s = CortexStore::default();
    s.write_fact(&fw("Azul", "agent", 0.9, 10.0, Source::Entry(5)))
        .unwrap();
    let r = s
        .write_fact(&fw("Catan", "user", 0.7, 11.0, Source::Entry(1)))
        .unwrap();
    assert_eq!(r.action, "contested");
    assert_eq!(attribution(&live_prov(&s, "Catan")), known(&[1], false));
    s.write_fact(&fw("Catan", "user", 0.99, 12.0, Source::Hand))
        .unwrap();
    assert_eq!(attribution(&live_prov(&s, "Catan")), known(&[1], true));

    // A5: an old (markerless) contender whose value the dream from note 2
    // then writes: the value's source set is unknown, so forgetting note 2
    // never retires it by token.
    let mut s = CortexStore::default();
    s.write_fact(&fw("Azul", "agent", 0.9, 10.0, Source::None))
        .unwrap();
    let r = s
        .write_fact(&fw("Catan", "user", 0.7, 11.0, Source::None))
        .unwrap();
    assert_eq!(r.action, "contested");
    s.write_fact(&fw("Catan", "user", 0.99, 12.0, Source::Entry(2)))
        .unwrap();
    let p = live_prov(&s, "Catan");
    assert_eq!(attribution(&p), Attribution::Unknown, "{p:?}");
    assert_eq!(verdict(&p, &[2].into(), |_| true), Verdict::Old);
}

#[test]
fn a_resolve_marks_hand_only_when_its_writer_says_so() {
    let setup = |contender: Source| {
        let mut s = CortexStore::default();
        s.write_fact(&fw("Azul", "agent", 0.9, 10.0, Source::Entry(5)))
            .unwrap();
        s.write_fact(&fw("Catan", "user", 0.7, 11.0, contender))
            .unwrap();
        s
    };
    // A hand accept: the hand mark joins the contender's sources.
    let mut s = setup(Source::Entry(1));
    let r = s
        .resolve(
            "user",
            "favourite game",
            true,
            12.0,
            "user",
            None,
            false,
            None,
            &Source::Hand,
        )
        .unwrap();
    assert_eq!(r.action, "superseded");
    assert_eq!(attribution(&live_prov(&s, "Catan")), known(&[1], true));
    // A replay with no source (a rollback): no hand mark.
    let mut s = setup(Source::Entry(1));
    s.resolve(
        "user",
        "favourite game",
        true,
        12.0,
        "user",
        None,
        false,
        None,
        &Source::None,
    )
    .unwrap();
    assert_eq!(attribution(&live_prov(&s, "Catan")), known(&[1], false));
    // A hand accept of an old contender: unknown, kept by the hand mark.
    let mut s = setup(Source::None);
    s.resolve(
        "user",
        "favourite game",
        true,
        12.0,
        "user",
        None,
        false,
        None,
        &Source::Hand,
    )
    .unwrap();
    let p = live_prov(&s, "Catan");
    assert_eq!(p, ["unattributed", "hand"]);
}

#[test]
fn a_converted_scalar_keeps_its_own_sources() {
    // A6: an old scalar turned into a set by a dream member add from note
    // 2: the old value stays unknown, the new member is note 2's alone.
    // Agent-backed, so a dream add may convert it (a user-backed scalar
    // parks the add as a contender instead).
    let dream_add = |m, t, source| {
        let mut m = mw(m, t, source);
        m.support = Some("agent".into());
        m
    };
    let mut s = CortexStore::default();
    let mut w = fw("Azul", "agent", 0.9, 10.0, Source::None);
    w.attribute = "board games";
    s.write_fact(&w).unwrap();
    let r = s.add_member(&dream_add("Wingspan", 11.0, Source::Entry(2)));
    assert_eq!(r.action, "member_added", "{:?}", s.records);
    assert_eq!(attribution(&live_prov(&s, "Azul")), Attribution::Unknown);
    assert_eq!(attribution(&live_prov(&s, "Wingspan")), known(&[2], false));

    // The same from a known scalar: its sources ride on.
    let mut s = CortexStore::default();
    let mut w = fw("Azul", "agent", 0.9, 10.0, Source::Entry(1));
    w.attribute = "board games";
    s.write_fact(&w).unwrap();
    s.add_member(&dream_add("Wingspan", 11.0, Source::Entry(2)));
    assert_eq!(attribution(&live_prov(&s, "Azul")), known(&[1], false));
}
