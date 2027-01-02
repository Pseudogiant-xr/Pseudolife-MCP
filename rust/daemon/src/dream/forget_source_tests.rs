//! Forgetting a note retires only the facts it alone supplied (#2377), the
//! same records in both halves (the resident cortex and PostgreSQL), and a
//! record written before the fix is never retired by one: the answer names
//! it instead (the maintainer's L2 ruling).

use super::*;
use crate::stores::sources::{
    Attribution, Source, attribution, is_reserved, names_any, sources_forgotten,
};

/// One live record as both halves hold it: value, status and what its
/// source tokens say (read only through `stores::sources`).
type Live = (String, String, Attribution);

fn caller() -> Caller {
    Caller {
        header_session: None,
        transport_session: None,
    }
}

fn live_of(r: &crate::stores::cortex::CortexRecord) -> Live {
    (
        r.value.clone(),
        r.status.clone(),
        attribution(&r.provenance),
    )
}

/// The current and contested records of a slot in a cortex, sorted.
fn store_live(s: &crate::stores::cortex::CortexStore, entity: &str, attribute: &str) -> Vec<Live> {
    let key = crate::stores::cortex::slot_key(entity, attribute);
    let mut out: Vec<Live> = s
        .records
        .iter()
        .filter(|r| r.key == key && matches!(r.status.as_str(), "current" | "contested"))
        .map(live_of)
        .collect();
    out.sort();
    out
}

fn resident(ready: &Ready, entity: &str, attribute: &str) -> Vec<Live> {
    store_live(&ready.cortex.snapshot(), entity, attribute)
}

/// The same from the `facts` rows.
async fn stored(ready: &Ready, entity: &str, attribute: &str) -> Vec<Live> {
    let key = crate::stores::cortex::slot_key(entity, attribute);
    let rows = crate::txn::with_client(ready.storage.client(), |c| {
        let key = &key;
        async move {
            c.query(
                "SELECT value, status, provenance FROM facts WHERE entity_norm = $1 \
                 AND attribute_norm = $2 AND status IN ('current', 'contested')",
                &[&key.0, &key.1],
            )
            .await
        }
    })
    .await
    .unwrap();
    let mut out: Vec<Live> = rows
        .iter()
        .map(|r| {
            let prov: Vec<String> = serde_json::from_value(r.get::<_, Value>(2)).unwrap();
            (r.get(0), r.get(1), attribution(&prov))
        })
        .collect();
    out.sort();
    out
}

/// A fresh cortex hydrated from PostgreSQL, as the next start reads it.
async fn rehydrated(ready: &Ready) -> crate::stores::cortex::CortexStore {
    crate::stores::cortex::hydrate(ready.storage.client(), ready.embedder.embedding_dim())
        .await
        .unwrap()
}

fn live(value: &str, status: &str, sources: Attribution) -> Live {
    (value.into(), status.into(), sources)
}

/// A known source set: these entries, and a hand mark or not.
fn known(entries: &[i64], hand: bool) -> Attribution {
    Attribution::Known {
        entries: entries.iter().copied().collect(),
        hand,
    }
}

fn hand() -> Attribution {
    known(&[], true)
}

/// One committed dream run over `note` (entry `src`): each claim at its
/// confidence. Returns the run id.
async fn dream(
    svc: &Arc<Service>,
    ready: &Arc<Ready>,
    note: &str,
    src: i64,
    claims: &[(Claim, f64)],
) -> i64 {
    let caller = caller();
    let run_id = start_run(ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(svc, ready, &caller, run_id);
    pass.batch_text = note.into();
    let known = HashSet::new();
    let mut new_entities = Vec::new();
    for (c, confidence) in claims {
        let mut c = c.clone();
        c.confidence = *confidence;
        pass.claim(&c, Some(src), None, &known, &mut new_entities)
            .await
            .unwrap();
    }
    finish_run_row(
        ready,
        run_id,
        "committed",
        Some(0.0),
        claims.len() as i32,
        json!({}),
    )
    .await
    .unwrap();
    run_id
}

fn add(attribute: &str, member: &str) -> (Claim, f64) {
    (claim("user", attribute, member, Some("add")), 0.9)
}

fn scalar(attribute: &str, value: &str, confidence: f64) -> (Claim, f64) {
    (claim("user", attribute, value, None), confidence)
}

/// `memory_set_add` (`Source::Hand`, as its binding passes it), or, with
/// `Source::None`, a member written before the fix (no marker).
async fn set_add(
    svc: &Arc<Service>,
    ready: &Arc<Ready>,
    attribute: &str,
    member: &str,
    source: Source,
) {
    let mut a = crate::set_members::SetAddArgs::new("user", attribute, member);
    a.source = source;
    let out = crate::set_members::set_add(svc, ready, &caller(), "fixture".into(), a)
        .await
        .unwrap();
    assert!(
        matches!(
            out["action"].as_str(),
            Some("member_added" | "member_confirmed")
        ),
        "{out}"
    );
}

/// `memory_fact_set(origin, confidence)` as a hand write.
async fn fact_set(
    svc: &Arc<Service>,
    ready: &Arc<Ready>,
    attribute: &str,
    value: &str,
    origin: &str,
    confidence: f64,
) -> Value {
    let mut a = CortexWriteArgs::new("user", attribute, value);
    a.support = Some(origin.into());
    a.confidence = confidence;
    a.source = Source::Hand;
    crate::fact_set::cortex_write(svc, ready, &caller(), "fixture".into(), a)
        .await
        .unwrap()
}

/// The ids of the digests still live in the resident bank.
fn live_digests(ready: &Ready) -> std::collections::BTreeSet<i64> {
    ready
        .bank
        .read()
        .expect("bank lock")
        .entries
        .iter()
        .filter(|e| e.source == "digest" && e.superseded_at.is_none())
        .map(|e| e.id)
        .collect()
}

/// `memory_forget` of `note` by its text; afterwards no record names it, or
/// any digest the same forget retired.
async fn forget(svc: &Arc<Service>, ready: &Arc<Ready>, note: &str) -> Value {
    let mut ids: std::collections::BTreeSet<i64> = ready
        .bank
        .read()
        .expect("bank lock")
        .entries
        .iter()
        .filter(|e| e.text == note)
        .map(|e| e.id)
        .collect();
    assert!(!ids.is_empty(), "no entry holds {note:?}");
    let digests = live_digests(ready);
    let mut f = Map::new();
    f.insert("text".into(), json!(note));
    let out = crate::forget_tools::delete(svc, ready, &f).await.unwrap();
    ids.extend(digests.difference(&live_digests(ready)));
    names_no_forgotten_entry(ready, &ids).await;
    marks_agree(ready).await;
    out
}

/// Every record marked `sources_forgotten`, as `(entity_norm,
/// attribute_norm, value, status)`, sorted.
type Marked = Vec<(String, String, String, String)>;

fn store_marked(s: &crate::stores::cortex::CortexStore) -> Marked {
    let mut v: Marked = s
        .records
        .iter()
        .filter(|r| sources_forgotten(&r.provenance))
        .map(|r| {
            (
                r.key.0.clone(),
                r.key.1.clone(),
                r.value.clone(),
                r.status.clone(),
            )
        })
        .collect();
    v.sort();
    v
}

async fn stored_marked(ready: &Ready) -> Marked {
    let rows = crate::txn::with_client(ready.storage.client(), |c| async move {
        c.query(
            "SELECT entity_norm, attribute_norm, value, status, provenance FROM facts",
            &[],
        )
        .await
    })
    .await
    .unwrap();
    let mut v: Marked = rows
        .iter()
        .filter(|r| {
            let prov: Vec<String> = serde_json::from_value(r.get::<_, Value>(4)).unwrap();
            sources_forgotten(&prov)
        })
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    v.sort();
    v
}

/// Both halves, and a fresh hydration, mark the same records as left with
/// no live source by a forget.
async fn marks_agree(ready: &Ready) {
    let resident = store_marked(&ready.cortex.snapshot());
    assert_eq!(store_marked(&rehydrated(ready).await), resident, "hydrated");
    assert_eq!(stored_marked(ready).await, resident, "PostgreSQL");
}

/// The `(value, status)` of each record of a `user` slot marked
/// `sources_forgotten` (both halves agree, [`marks_agree`]).
fn marked(ready: &Ready, attribute: &str) -> Vec<(String, String)> {
    let key = crate::stores::cortex::slot_key("user", attribute);
    store_marked(&ready.cortex.snapshot())
        .into_iter()
        .filter(|(e, a, _, _)| (e, a) == (&key.0, &key.1))
        .map(|(_, _, v, s)| (v, s))
        .collect()
}

/// The class the conductor's review named: after a forget, no record of
/// any status (history a rollback could restore included) names a
/// forgotten entry, in the resident cortex, in PostgreSQL or in a fresh
/// hydration.
async fn names_no_forgotten_entry(ready: &Ready, forgotten: &std::collections::BTreeSet<i64>) {
    fn check(
        s: &crate::stores::cortex::CortexStore,
        half: &str,
        forgotten: &std::collections::BTreeSet<i64>,
    ) {
        for r in &s.records {
            assert!(!names_any(&r.provenance, forgotten), "{half}: {r:?}");
        }
    }
    check(&ready.cortex.snapshot(), "resident", forgotten);
    check(&rehydrated(ready).await, "hydrated", forgotten);
    let tokens = crate::stores::sources::forgotten_tokens(forgotten);
    let rows: i64 = crate::txn::with_client(ready.storage.client(), |c| {
        let tokens = &tokens;
        async move {
            c.query_one(
                "SELECT COUNT(*) FROM facts WHERE provenance ?| $1::text[]",
                &[tokens],
            )
            .await
        }
    })
    .await
    .unwrap()
    .get(0);
    assert_eq!(rows, 0, "PostgreSQL rows name {tokens:?}");
}

/// The `(value, status)` of every record of a slot in either half, any
/// status, sorted: what a forget kept as history.
async fn every_record(
    ready: &Ready,
    attribute: &str,
) -> (Vec<(String, String)>, Vec<(String, String)>) {
    let key = crate::stores::cortex::slot_key("user", attribute);
    let mut resident: Vec<(String, String)> = ready
        .cortex
        .snapshot()
        .records
        .iter()
        .filter(|r| r.key == key)
        .map(|r| (r.value.clone(), r.status.clone()))
        .collect();
    resident.sort();
    let rows = crate::txn::with_client(ready.storage.client(), |c| {
        let key = &key;
        async move {
            c.query(
                "SELECT value, status FROM facts WHERE entity_norm = $1 AND attribute_norm = $2",
                &[&key.0, &key.1],
            )
            .await
        }
    })
    .await
    .unwrap();
    let mut stored: Vec<(String, String)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    stored.sort();
    (resident, stored)
}

fn pair(value: &str, status: &str) -> (String, String) {
    (value.into(), status.into())
}

/// Reshapes the bank as a build before #2377 left it: every record loses
/// its reserved source tokens in both halves, so all are of unknown
/// source, while the notes' traces stay.
async fn as_written_before_the_fix(svc: &Arc<Service>, ready: &Arc<Ready>) {
    ready.cortex.write(|c| {
        let tokens: Vec<String> = c
            .records
            .iter()
            .flat_map(|r| r.provenance.iter().filter(|t| is_reserved(t)).cloned())
            .collect();
        let all: Vec<usize> = (0..c.records.len()).collect();
        c.strip_tokens(&all, &tokens);
    });
    crate::fact_set::save_cortex(svc, ready).await.unwrap();
    for r in ready.cortex.snapshot().records.iter() {
        assert_eq!(attribution(&r.provenance), Attribution::Unknown, "{r:?}");
    }
}

/// The `{entity, attribute, value}` rows the answer names as kept.
fn named_kept(out: &Value) -> Vec<String> {
    let mut v: Vec<String> = out["facts_kept_unattributed"]
        .as_array()
        .unwrap_or_else(|| panic!("no facts_kept_unattributed: {out}"))
        .iter()
        .map(|r| {
            format!(
                "{}/{}/{}",
                r["entity"].as_str().unwrap(),
                r["attribute"].as_str().unwrap(),
                r["value"].as_str().unwrap()
            )
        })
        .collect();
    v.sort();
    v
}

fn names_nothing_kept(out: &Value) {
    for key in [
        "facts_kept_unattributed",
        "facts_kept_unattributed_count",
        "facts_kept_unattributed_hint",
    ] {
        assert!(out.get(key).is_none(), "{key} in {out}");
    }
}

/// M4: a member two notes supplied outlives forgetting one of them, which
/// leaves it naming only the other; forgetting that one retires it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_member_two_notes_supplied_outlives_forgetting_one() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Bought Wingspan and Root at the weekend.";
    let b_note = "Played Root again with friends on Sunday.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    // A member written before the fix, in a slot the forget never touches.
    set_add(&svc, &ready, "wishlist", "Everdell", Source::None).await;
    dream(
        &svc,
        &ready,
        a_note,
        a,
        &[add("board games", "Wingspan"), add("board games", "Root")],
    )
    .await;
    dream(&svc, &ready, b_note, b, &[add("board games", "Root")]).await;
    assert_eq!(
        resident(&ready, "user", "board games"),
        [
            live("Root", "current", known(&[a, b], false)),
            live("Wingspan", "current", known(&[a], false)),
        ]
    );

    let out = forget(&svc, &ready, a_note).await;
    let want = [live("Root", "current", known(&[b], false))];
    assert_eq!(resident(&ready, "user", "board games"), want, "{out}");
    assert_eq!(stored(&ready, "user", "board games").await, want, "{out}");
    assert_eq!(out["facts_retired_count"], 1, "{out}");
    assert_eq!(
        out["facts_retired"],
        json!([{"entity": "user", "attribute": "board games", "value": "Wingspan"}])
    );
    // The L2 ruling: a forget that touched no record of unknown source
    // answers as before.
    names_nothing_kept(&out);
    // Nothing is deleted: the retired member stays, as a row and as a
    // resident record.
    let (resident_all, stored_all) = every_record(&ready, "board games").await;
    let both = [pair("Root", "current"), pair("Wingspan", "retired")];
    assert_eq!(resident_all, both);
    assert_eq!(stored_all, both);
    // The record left with no live source says so; the one B still
    // supplies does not.
    assert_eq!(marked(&ready, "board games"), [pair("Wingspan", "retired")]);

    let out = forget(&svc, &ready, b_note).await;
    assert_eq!(resident(&ready, "user", "board games"), [], "{out}");
    assert_eq!(stored(&ready, "user", "board games").await, [], "{out}");
    assert_eq!(
        marked(&ready, "board games"),
        [pair("Root", "retired"), pair("Wingspan", "retired")]
    );
}

/// M3: the SQL half and the resident half retire the same records, kept
/// records lose the forgotten token in both, and a save and a fresh
/// hydration change nothing; with M1, M5 and a known contender on the way.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn both_halves_retire_the_same_records_and_survive_a_save_and_a_hydration() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Bought Wingspan this week; my favourite game is Wingspan now.";
    let c_note = "Gloomhaven arrived in the post.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let c = store_note(&svc, &ready, &caller, c_note).await;
    set_add(&svc, &ready, "board games", "Catan", Source::Hand).await;
    let wrote = fact_set(&svc, &ready, "favourite game", "Azul", "user", 0.9).await;
    assert_eq!(wrote["action"], "inserted", "{wrote}");
    dream(
        &svc,
        &ready,
        a_note,
        a,
        &[
            add("board games", "Wingspan"),
            scalar("favourite game", "Wingspan", 0.9),
        ],
    )
    .await;
    dream(&svc, &ready, c_note, c, &[add("board games", "Gloomhaven")]).await;
    assert_eq!(
        resident(&ready, "user", "favourite game"),
        [
            live("Azul", "current", hand()),
            live("Wingspan", "contested", known(&[a], false)),
        ],
        "the dream's value parks against the hand-written one"
    );

    let out = forget(&svc, &ready, a_note).await;
    let games = [
        live("Catan", "current", hand()),
        live("Gloomhaven", "current", known(&[c], false)),
    ];
    let favourite = [live("Azul", "current", hand())];
    for (attribute, want) in [
        ("board games", &games[..]),
        ("favourite game", &favourite[..]),
    ] {
        assert_eq!(
            resident(&ready, "user", attribute),
            want,
            "resident {attribute}: {out}"
        );
        assert_eq!(
            stored(&ready, "user", attribute).await,
            want,
            "PostgreSQL {attribute}: {out}"
        );
    }
    assert_eq!(out["facts_retired_count"], 2, "{out}");
    // The retired contender left the contender index and stays as a
    // retired record in both halves.
    let slot = crate::stores::cortex::slot_key("user", "favourite game");
    assert!(
        ready
            .cortex
            .snapshot()
            .contested
            .get(&slot)
            .is_none_or(Vec::is_empty),
        "the contender index still holds the retired contender"
    );
    let (resident_all, stored_all) = every_record(&ready, "favourite game").await;
    let both = [pair("Azul", "current"), pair("Wingspan", "retired")];
    assert_eq!(resident_all, both, "{out}");
    assert_eq!(stored_all, both, "{out}");

    crate::fact_set::save_cortex(&svc, &ready).await.unwrap();
    let fresh = rehydrated(&ready).await;
    assert!(fresh.contested.get(&slot).is_none_or(Vec::is_empty));
    for (attribute, want) in [
        ("board games", &games[..]),
        ("favourite game", &favourite[..]),
    ] {
        assert_eq!(
            stored(&ready, "user", attribute).await,
            want,
            "saved {attribute}"
        );
        assert_eq!(
            store_live(&fresh, "user", attribute),
            want,
            "hydrated {attribute}"
        );
    }
}

/// A1, A7 and the ruling's third condition: a member written before the
/// fix that the dream then confirms is of unknown source for good, through
/// a save, a hydration and a later confirm; forgetting the note that alone
/// confirmed it keeps it (its `entry:` token is no reason to treat it as
/// known, where the token rule would retire it), names it in the answer
/// and removes that token.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_record_written_before_the_fix_is_kept_and_named_whatever_its_tokens_say() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let b_note = "We played Catan at the club on Friday.";
    let c_note = "Gloomhaven arrived in the post.";
    let d_note = "Catan again on Saturday.";
    let b = store_note(&svc, &ready, &caller, b_note).await;
    let c = store_note(&svc, &ready, &caller, c_note).await;
    let d = store_note(&svc, &ready, &caller, d_note).await;
    set_add(&svc, &ready, "board games", "Catan", Source::None).await;
    // A note that stays: the slot keeps a live trace, so only the token
    // names Catan as touched.
    dream(&svc, &ready, c_note, c, &[add("board games", "Gloomhaven")]).await;
    dream(&svc, &ready, b_note, b, &[add("board games", "Catan")]).await;
    let catan = |ready: &Ready| {
        let snap = ready.cortex.snapshot();
        snap.members("user", "board games")
            .into_iter()
            .find(|r| r.value == "Catan")
            .map(|r| r.provenance.clone())
            .expect("Catan is current")
    };
    let p = catan(&ready);
    assert_eq!(attribution(&p), Attribution::Unknown, "{p:?}");
    assert!(names_any(&p, &[b].into()), "{p:?}");

    // A7: through a save and a hydration.
    crate::fact_set::save_cortex(&svc, &ready).await.unwrap();
    let fresh = rehydrated(&ready).await;
    let unknown_catan = live("Catan", "current", Attribution::Unknown);
    assert!(
        store_live(&fresh, "user", "board games").contains(&unknown_catan),
        "{:?}",
        store_live(&fresh, "user", "board games")
    );

    let out = forget(&svc, &ready, b_note).await;
    let want = [
        unknown_catan.clone(),
        live("Gloomhaven", "current", known(&[c], false)),
    ];
    assert_eq!(resident(&ready, "user", "board games"), want, "{out}");
    assert_eq!(stored(&ready, "user", "board games").await, want, "{out}");
    assert!(out.get("facts_retired").is_none(), "{out}");
    assert_eq!(named_kept(&out), ["user/board games/Catan"], "{out}");
    assert_eq!(out["facts_kept_unattributed_count"], 1, "{out}");
    let p = catan(&ready);
    assert!(!names_any(&p, &[b].into()), "{p:?}");
    // Its sources were never known, so a forget never says it left the
    // record with none.
    assert!(!sources_forgotten(&p), "{p:?}");

    // A7: a later confirm changes nothing.
    dream(&svc, &ready, d_note, d, &[add("board games", "Catan")]).await;
    assert_eq!(attribution(&catan(&ready)), Attribution::Unknown);
}

/// L2, the issue's repro on a bank written before the fix: the note the
/// dream traced to the list is forgotten, and every member, the one it
/// supplied included, stays current and is named, since which note
/// supplied which cannot be known for these records.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn on_a_bank_written_before_the_fix_forget_keeps_and_names_the_list() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let note = "Bought Wingspan at the weekend and played it twice.";
    let src = store_note(&svc, &ready, &caller, note).await;
    for m in ["Catan", "Azul"] {
        set_add(&svc, &ready, "board games", m, Source::None).await;
    }
    dream(&svc, &ready, note, src, &[add("board games", "Wingspan")]).await;
    as_written_before_the_fix(&svc, &ready).await;

    let out = forget(&svc, &ready, note).await;
    let want: Vec<Live> = ["Azul", "Catan", "Wingspan"]
        .iter()
        .map(|v| live(v, "current", Attribution::Unknown))
        .collect();
    assert_eq!(resident(&ready, "user", "board games"), want, "{out}");
    assert_eq!(stored(&ready, "user", "board games").await, want, "{out}");
    assert!(out.get("facts_retired").is_none(), "{out}");
    assert_eq!(
        named_kept(&out),
        [
            "user/board games/Azul",
            "user/board games/Catan",
            "user/board games/Wingspan"
        ],
        "{out}"
    );
    assert_eq!(out["facts_kept_unattributed_count"], 3, "{out}");
    assert_eq!(
        out["facts_kept_unattributed_hint"],
        crate::forget_tools::KEPT_UNATTRIBUTED_HINT
    );
}

/// L2, the scalar case: a value the dream traced to a note, rewritten by
/// hand before the fix, is kept and named when the note is forgotten.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn on_a_bank_written_before_the_fix_forget_keeps_and_names_a_hand_value() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let note = "My favourite game these days is Wingspan.";
    let src = store_note(&svc, &ready, &caller, note).await;
    dream(
        &svc,
        &ready,
        note,
        src,
        &[scalar("favourite game", "Wingspan", 0.9)],
    )
    .await;
    let wrote = fact_set(&svc, &ready, "favourite game", "Azul", "user", 0.95).await;
    assert_eq!(
        resident(&ready, "user", "favourite game").len(),
        1,
        "{wrote}"
    );
    as_written_before_the_fix(&svc, &ready).await;

    let out = forget(&svc, &ready, note).await;
    let want = [live("Azul", "current", Attribution::Unknown)];
    assert_eq!(resident(&ready, "user", "favourite game"), want, "{out}");
    assert_eq!(
        stored(&ready, "user", "favourite game").await,
        want,
        "{out}"
    );
    assert_eq!(named_kept(&out), ["user/favourite game/Azul"], "{out}");
    assert_eq!(out["facts_kept_unattributed_count"], 1, "{out}");
}

/// L2: the answer names at most 20 kept records and counts them all.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn the_kept_list_names_twenty_and_counts_them_all() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let note = "Bought Wingspan at the weekend.";
    let src = store_note(&svc, &ready, &caller, note).await;
    for i in 1..=20 {
        set_add(
            &svc,
            &ready,
            "board games",
            &format!("Game {i:02}"),
            Source::None,
        )
        .await;
    }
    dream(&svc, &ready, note, src, &[add("board games", "Wingspan")]).await;
    as_written_before_the_fix(&svc, &ready).await;

    let out = forget(&svc, &ready, note).await;
    assert_eq!(resident(&ready, "user", "board games").len(), 21, "{out}");
    assert_eq!(out["facts_kept_unattributed_count"], 21, "{out}");
    assert_eq!(named_kept(&out).len(), 20, "{out}");
}

/// The reviewers' dirty-slot class: a slot the resident cortex holds
/// ahead of PostgreSQL (a write whose save is pending or failed) is saved
/// before the forget plans, so both halves agree afterwards without
/// another save, and a restart cannot serve a value only the forgotten
/// note supplied.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_forget_saves_the_slots_held_ahead_of_postgresql_first() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let note = "Bought Wingspan and Root at the weekend.";
    let a = store_note(&svc, &ready, &caller, note).await;
    dream(
        &svc,
        &ready,
        note,
        a,
        &[add("board games", "Wingspan"), add("board games", "Root")],
    )
    .await;
    // Root removed in the resident cortex only, as a write whose save
    // failed leaves it.
    let now = crate::episodes::now();
    let _ = ready
        .cortex
        .write(|c| c.remove_member("user", "board games", "Root", now, Some("user"), false));
    assert_eq!(
        stored(&ready, "user", "board games").await.len(),
        2,
        "PostgreSQL still holds the removed member"
    );

    let out = forget(&svc, &ready, note).await;
    assert_eq!(resident(&ready, "user", "board games"), [], "{out}");
    assert_eq!(stored(&ready, "user", "board games").await, [], "{out}");
    assert_eq!(
        store_live(&rehydrated(&ready).await, "user", "board games"),
        [],
        "{out}"
    );
}

/// Leaves a member's slot unsaveable in the resident cortex: its value
/// gains a NUL byte, which PostgreSQL refuses, and the slot is dirty, as a
/// write whose save keeps failing leaves it.
fn unsaveable(ready: &Ready, attribute: &str, member: &str) {
    let key = crate::stores::cortex::slot_key("user", attribute);
    ready.cortex.write(|c| {
        let r = c
            .records
            .iter_mut()
            .find(|r| r.key == key && r.value == member)
            .expect("the member is resident");
        r.value.push('\0');
        c.dirty_slots.insert(key.clone());
    });
}

/// Codex's re-check: a slot this forget does not touch, whose save fails,
/// does not stop the note being forgotten (the slots saved first are only
/// those the forget can change).
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_slot_the_forget_does_not_touch_never_blocks_it() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let note = "Bought Wingspan at the weekend.";
    let a = store_note(&svc, &ready, &caller, note).await;
    set_add(&svc, &ready, "wishlist", "Everdell", Source::Hand).await;
    dream(&svc, &ready, note, a, &[add("board games", "Wingspan")]).await;
    unsaveable(&ready, "wishlist", "Everdell");
    assert!(crate::fact_set::save_cortex(&svc, &ready).await.is_err());

    let out = forget(&svc, &ready, note).await;
    assert_eq!(out["deleted_count"], 1, "{out}");
    assert_eq!(resident(&ready, "user", "board games"), [], "{out}");
    assert_eq!(stored(&ready, "user", "board games").await, [], "{out}");
}

/// Codex's re-check: when a slot the forget would change cannot be saved
/// first, the forget deletes nothing, says so, and counts the failed save
/// in `persist_errors` as every other save does.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_forget_that_cannot_save_its_slots_deletes_nothing_and_counts_it() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let note = "Bought Wingspan and Root at the weekend.";
    let a = store_note(&svc, &ready, &caller, note).await;
    dream(
        &svc,
        &ready,
        note,
        a,
        &[add("board games", "Wingspan"), add("board games", "Root")],
    )
    .await;
    unsaveable(&ready, "board games", "Root");
    let errors = || {
        svc.persist_errors
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let before = errors();

    let mut f = Map::new();
    f.insert("text".into(), json!(note));
    let err = crate::forget_tools::delete(&svc, &ready, &f)
        .await
        .expect_err("the forget cannot save the slot it would change");
    assert!(format!("{err:?}").contains("deleted nothing"), "{err:?}");
    assert_eq!(errors(), before + 1);
    assert!(
        ready
            .bank
            .read()
            .expect("bank lock")
            .entries
            .iter()
            .any(|e| e.id == a),
        "the note is still there"
    );
    assert_eq!(stored(&ready, "user", "board games").await.len(), 2);
}

/// Codex's last check: a slot forgotten by hand in the resident cortex
/// whose save failed holds no resident record, so only PostgreSQL still
/// names the note there; the forget finds the slot from the stored rows,
/// saves it first, and a fresh hydration does not bring the fact back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_slot_only_postgresql_still_ties_to_the_note_is_saved_first() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let note = "Bought Wingspan at the weekend.";
    let a = store_note(&svc, &ready, &caller, note).await;
    dream(&svc, &ready, note, a, &[add("board games", "Wingspan")]).await;
    let removed = ready
        .cortex
        .write(|c| c.forget("user", Some("board games")));
    assert_eq!(removed, 1);
    assert_eq!(stored(&ready, "user", "board games").await.len(), 1);

    let out = forget(&svc, &ready, note).await;
    assert_eq!(stored(&ready, "user", "board games").await, [], "{out}");
    assert_eq!(
        store_live(&rehydrated(&ready).await, "user", "board games"),
        [],
        "{out}"
    );
}

/// Opus finding 1: a dream claim tied to no entry that confirms a member
/// leaves it of unknown source, so forgetting the note that first supplied
/// it keeps it (and names it) instead of retiring what a remaining note
/// restated.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_unsourced_claim_leaves_the_member_it_confirms_unknown() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Bought Wingspan at the weekend.";
    let b_note = "Wingspan came out again on Sunday with friends.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    store_note(&svc, &ready, &caller, b_note).await;
    dream(&svc, &ready, a_note, a, &[add("board games", "Wingspan")]).await;
    // A pass whose extractor tied the claim to no entry.
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.batch_text = b_note.into();
    let (c, _) = add("board games", "Wingspan");
    pass.claim(&c, None, None, &HashSet::new(), &mut Vec::new())
        .await
        .unwrap();
    finish_run_row(&ready, run_id, "committed", Some(0.0), 1, json!({}))
        .await
        .unwrap();
    assert_eq!(
        resident(&ready, "user", "board games"),
        [live("Wingspan", "current", Attribution::Unknown)]
    );

    let out = forget(&svc, &ready, a_note).await;
    let want = [live("Wingspan", "current", Attribution::Unknown)];
    assert_eq!(resident(&ready, "user", "board games"), want, "{out}");
    assert_eq!(stored(&ready, "user", "board games").await, want, "{out}");
    assert_eq!(named_kept(&out), ["user/board games/Wingspan"], "{out}");
}

/// A claim the literal gate let through only because it names a current
/// member (#2352's exemption) confirms that member without naming its note,
/// which does not state it: forgetting the note that did supply the member
/// still retires it. Its note is still checked under the write lock, so one
/// forgotten mid-pass confirms nothing.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_exempt_confirm_does_not_keep_a_member_through_a_forget_of_its_note() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Bought a Switch 2 at the weekend.";
    // No digit: the gate finds "Switch 2" uncited here.
    let b_note = "I still play my Switch every evening.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(&svc, &ready, a_note, a, &[add("consoles", "Switch 2")]).await;

    let mut on = svc.runtime_config().dream.clone();
    on.known_members_window = 30;
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.cfg = &on;
    pass.batch_text = b_note.into();
    let (c, _) = add("consoles", "switch 2");
    pass.claim(&c, Some(b), None, &HashSet::new(), &mut Vec::new())
        .await
        .unwrap();
    finish_run_row(&ready, run_id, "committed", Some(0.0), 1, json!({}))
        .await
        .unwrap();
    assert_eq!(pass.c.literal_exempt_confirmed, 1, "{:?}", pass.c.tally);
    let want = [live("Switch 2", "current", known(&[a], false))];
    assert_eq!(resident(&ready, "user", "consoles"), want);
    assert_eq!(stored(&ready, "user", "consoles").await, want);

    // The same claim from a note forgotten after the pass pulled it.
    let c_note = "My Switch is still going strong.";
    let c_id = store_note(&svc, &ready, &caller, c_note).await;
    let confirmed = |ready: &Ready| {
        ready
            .cortex
            .snapshot()
            .members("user", "consoles")
            .iter()
            .map(|r| r.last_confirmed)
            .collect::<Vec<_>>()
    };
    let before = confirmed(&ready);
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = super::pass(&svc, &ready, &caller, run_id);
    pass.cfg = &on;
    pass.batch_text = c_note.into();
    forget(&svc, &ready, c_note).await;
    pass.claim(&c, Some(c_id), None, &HashSet::new(), &mut Vec::new())
        .await
        .unwrap();
    assert_eq!(
        pass.c.tally.get("source_forgotten"),
        Some(&json!(1)),
        "{:?}",
        pass.c.tally
    );
    assert_eq!(pass.c.literal_exempt_confirmed, 0);
    assert_eq!(confirmed(&ready), before, "a forgotten note confirmed");
    assert_eq!(journal_rows(&ready, run_id).await.len(), 0);
    assert_eq!(resident(&ready, "user", "consoles"), want);

    let out = forget(&svc, &ready, a_note).await;
    assert_eq!(
        journal::values(&ready, "consoles").await,
        json!([[null, null], [null, null]])
    );
    assert_eq!(resident(&ready, "user", "consoles"), [], "{out}");
    assert_eq!(stored(&ready, "user", "consoles").await, [], "{out}");
    assert_eq!(marked(&ready, "consoles"), [pair("Switch 2", "retired")]);
}

/// The ruling's B2, B3 and B5: a rollback restores what a run displaced
/// (a replaced scalar, a converted scalar, a removed member) with the
/// sources it had, never a hand mark of its own, and leaves a confirm's
/// token in place.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_restores_the_sources_a_value_had() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Root was the game of the month.";
    let b_note = "Wingspan, Splendor, Catan and Everdell all came up on Sunday; Root went.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    // B2: a hand-written value the dream will replace.
    fact_set(&svc, &ready, "favourite game", "Azul", "agent", 0.5).await;
    // B3: a dreamed value the next run will replace.
    dream(
        &svc,
        &ready,
        a_note,
        a,
        &[scalar("game of the month", "Root", 0.5)],
    )
    .await;
    // B5: a hand-written value the dream will confirm.
    fact_set(&svc, &ready, "club game", "Catan", "agent", 0.9).await;
    // The conversion unwind: a hand-written scalar the dream turns into a
    // set.
    fact_set(&svc, &ready, "games owned", "Azul", "agent", 0.5).await;
    // The removal reversal: a hand-added member the dream removes.
    set_add(&svc, &ready, "wishlist", "Root", Source::Hand).await;
    dream(
        &svc,
        &ready,
        b_note,
        b,
        &[
            scalar("favourite game", "Wingspan", 0.9),
            scalar("game of the month", "Splendor", 0.9),
            scalar("club game", "Catan", 0.9),
            add("games owned", "Everdell"),
            (claim("user", "wishlist", "Root", Some("remove")), 0.9),
        ],
    )
    .await;
    for (attribute, want) in [
        (
            "favourite game",
            vec![live("Wingspan", "current", known(&[b], false))],
        ),
        (
            "game of the month",
            vec![live("Splendor", "current", known(&[b], false))],
        ),
        (
            "club game",
            vec![live("Catan", "current", known(&[b], true))],
        ),
        (
            "games owned",
            vec![
                live("Azul", "current", hand()),
                live("Everdell", "current", known(&[b], false)),
            ],
        ),
        ("wishlist", vec![]),
    ] {
        assert_eq!(
            resident(&ready, "user", attribute),
            want,
            "before the rollback: {attribute}"
        );
    }

    let rolled = crate::dream::rollback::rollback(&svc, &ready, &caller, "fixture", None)
        .await
        .unwrap();
    for (attribute, want) in [
        ("favourite game", live("Azul", "current", hand())),
        (
            "game of the month",
            live("Root", "current", known(&[a], false)),
        ),
        ("club game", live("Catan", "current", known(&[b], true))),
        ("games owned", live("Azul", "current", hand())),
        ("wishlist", live("Root", "current", hand())),
    ] {
        assert_eq!(
            resident(&ready, "user", attribute),
            std::slice::from_ref(&want),
            "{attribute}: {rolled}"
        );
        assert_eq!(
            stored(&ready, "user", attribute).await,
            [want],
            "{attribute}: {rolled}"
        );
    }
}

/// Rolls back the newest committed dream run.
async fn roll_back(svc: &Arc<Service>, ready: &Arc<Ready>) -> Value {
    crate::dream::rollback::rollback(svc, ready, &caller(), "fixture", None)
        .await
        .unwrap()
}

/// The outcomes of a rollback's answer, one per journal row.
fn outcomes(rolled: &Value) -> Vec<String> {
    rolled["details"]
        .as_array()
        .expect("details")
        .iter()
        .map(|d| d["outcome"].as_str().unwrap_or("").to_string())
        .collect()
}

/// #2387, replaced-scalar route: note A supplies a value, a run from note
/// B replaces it, A is forgotten (the value it supplied is history by
/// then) and the run is rolled back. The value A alone supplied does not
/// come back: the run's own value goes as an insert's reversal takes it,
/// the slot ends empty, as the forget would have left it, and the answer
/// says why.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_after_a_forget_does_not_bring_back_a_replaced_value_only_that_note_supplied() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Root was the game of the month.";
    let b_note = "Splendor is the game of the month now.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(
        &svc,
        &ready,
        a_note,
        a,
        &[scalar("game of the month", "Root", 0.5)],
    )
    .await;
    dream(
        &svc,
        &ready,
        b_note,
        b,
        &[scalar("game of the month", "Splendor", 0.9)],
    )
    .await;
    assert_eq!(
        resident(&ready, "user", "game of the month"),
        [live("Splendor", "current", known(&[b], false))]
    );

    let out = forget(&svc, &ready, a_note).await;
    names_nothing_kept(&out);
    // The history record A alone supplied says its every source was
    // forgotten; the current one B supplies does not.
    assert_eq!(
        marked(&ready, "game of the month"),
        [pair("Root", "superseded")]
    );
    let rolled = roll_back(&svc, &ready).await;
    assert_eq!(outcomes(&rolled), ["partial:source_forgotten"], "{rolled}");
    assert_eq!(rolled["partial"], json!(1), "{rolled}");
    assert_eq!(
        resident(&ready, "user", "game of the month"),
        [],
        "{rolled}"
    );
    assert_eq!(
        stored(&ready, "user", "game of the month").await,
        [],
        "{rolled}"
    );
    assert_eq!(
        marked(&ready, "game of the month"),
        [pair("Root", "superseded")],
        "{rolled}"
    );
    marks_agree(&ready).await;
    names_no_forgotten_entry(&ready, &[a].into()).await;
}

/// A near miss of #2387: a rollback after a forget still restores a value
/// another note still supplies; it comes back naming only that note.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_after_a_forget_restores_a_value_another_note_still_supplies() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Root was the game of the month.";
    let c_note = "Root, the game of the month, is great.";
    let b_note = "Splendor is the game of the month now.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let c = store_note(&svc, &ready, &caller, c_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(
        &svc,
        &ready,
        a_note,
        a,
        &[scalar("game of the month", "Root", 0.5)],
    )
    .await;
    dream(
        &svc,
        &ready,
        c_note,
        c,
        &[scalar("game of the month", "Root", 0.5)],
    )
    .await;
    dream(
        &svc,
        &ready,
        b_note,
        b,
        &[scalar("game of the month", "Splendor", 0.9)],
    )
    .await;
    forget(&svc, &ready, a_note).await;
    assert_eq!(marked(&ready, "game of the month"), []);
    let rolled = roll_back(&svc, &ready).await;
    assert_eq!(outcomes(&rolled), ["reverted"], "{rolled}");
    let want = [live("Root", "current", known(&[c], false))];
    assert_eq!(
        resident(&ready, "user", "game of the month"),
        want,
        "{rolled}"
    );
    assert_eq!(
        stored(&ready, "user", "game of the month").await,
        want,
        "{rolled}"
    );
}

/// A record from before source marks stays current. A forget makes
/// this slot's unverified journal values unavailable to undo.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_after_a_forget_skips_an_unverified_prior_value() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Root was the game of the month.";
    let b_note = "Splendor is the game of the month now.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(
        &svc,
        &ready,
        a_note,
        a,
        &[scalar("game of the month", "Root", 0.5)],
    )
    .await;
    dream(
        &svc,
        &ready,
        b_note,
        b,
        &[scalar("game of the month", "Splendor", 0.9)],
    )
    .await;
    as_written_before_the_fix(&svc, &ready).await;
    forget(&svc, &ready, a_note).await;
    assert_eq!(marked(&ready, "game of the month"), []);
    let rolled = roll_back(&svc, &ready).await;
    assert_eq!(outcomes(&rolled), ["skipped:source_forgotten"], "{rolled}");
    assert!(!rolled.to_string().contains("Root"));
    let want = [live("Splendor", "current", Attribution::Unknown)];
    assert_eq!(
        resident(&ready, "user", "game of the month"),
        want,
        "{rolled}"
    );
    assert_eq!(
        stored(&ready, "user", "game of the month").await,
        want,
        "{rolled}"
    );
}

/// A near miss of #2387: a note the capacity limit dropped is no forget,
/// so the value it supplied comes back, naming no deleted note (its source
/// no longer known).
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_restores_a_value_whose_note_the_capacity_limit_dropped() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Root was the game of the month.";
    let b_note = "Splendor is the game of the month now.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(
        &svc,
        &ready,
        a_note,
        a,
        &[scalar("game of the month", "Root", 0.5)],
    )
    .await;
    dream(
        &svc,
        &ready,
        b_note,
        b,
        &[scalar("game of the month", "Splendor", 0.9)],
    )
    .await;
    evict(&ready, a).await;
    let rolled = roll_back(&svc, &ready).await;
    assert_eq!(outcomes(&rolled), ["reverted"], "{rolled}");
    let want = [live("Root", "current", Attribution::Unknown)];
    assert_eq!(
        resident(&ready, "user", "game of the month"),
        want,
        "{rolled}"
    );
    assert_eq!(
        stored(&ready, "user", "game of the month").await,
        want,
        "{rolled}"
    );
    // The restored record names no dropped note (its attribution above is
    // unknown); history keeps its tokens, as no forget touched it.
    assert_eq!(marked(&ready, "game of the month"), [], "{rolled}");
}

/// Drops entry `id` as the capacity limit does: its row and its resident
/// copy go, nothing else changes.
async fn evict(ready: &Ready, id: i64) {
    let _ws = ready.write.lock().await;
    crate::txn::run(ready.storage.client(), |c| async move {
        crate::store::delete_evicted_rows(c, id, "conversation", false).await
    })
    .await
    .unwrap();
    let mut bank = ready.bank.write().expect("bank lock");
    let i = bank.entries.iter().position(|e| e.id == id).expect("entry");
    bank.remove(i);
}

/// The same through the member-remove replay: a member note A alone
/// supplied, removed by a run from note B, stays removed after A is
/// forgotten and the run is rolled back.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_after_a_forget_does_not_bring_back_a_removed_member_only_that_note_supplied() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Bought Root at the weekend.";
    let b_note = "Sold Root on Sunday.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(&svc, &ready, a_note, a, &[add("board games", "Root")]).await;
    dream(
        &svc,
        &ready,
        b_note,
        b,
        &[(claim("user", "board games", "Root", Some("remove")), 0.9)],
    )
    .await;
    assert_eq!(resident(&ready, "user", "board games"), []);

    forget(&svc, &ready, a_note).await;
    assert_eq!(marked(&ready, "board games"), [pair("Root", "removed")]);
    let rolled = roll_back(&svc, &ready).await;
    assert_eq!(outcomes(&rolled), ["partial:source_forgotten"], "{rolled}");
    assert_eq!(resident(&ready, "user", "board games"), [], "{rolled}");
    assert_eq!(stored(&ready, "user", "board games").await, [], "{rolled}");
    assert_eq!(
        marked(&ready, "board games"),
        [pair("Root", "removed")],
        "{rolled}"
    );
    marks_agree(&ready).await;
    names_no_forgotten_entry(&ready, &[a].into()).await;
}

/// The sweep's compaction long after everything here was written (keep
/// none, 30 days old, run 31 days on), as `compact_superseded` runs it:
/// under the write lock, sparing what a replayable run displaced, then
/// saved. Returns the purge count.
async fn compact_long_after(svc: &Arc<Service>, ready: &Arc<Ready>) -> usize {
    let _ws = ready.write.lock().await;
    let replayable = crate::dream::rollback::replayable_windows(ready)
        .await
        .unwrap();
    let later = crate::episodes::now() + 31.0 * 86400.0;
    let purged = ready
        .cortex
        .write(|s| s.compact(0, 30.0, later, &replayable, None));
    crate::fact_set::save_cortex(svc, ready).await.unwrap();
    purged
}

/// The removed-member route over compacted history: compaction keeps the
/// record a replayable run displaced, so after a forget the rollback still
/// sees that note A alone supplied the member and does not bring it back,
/// whichever of the compaction and the forget ran first. History no run
/// displaced (a member removed by hand between the runs) still goes.
async fn compaction_keeps_what_a_rollback_restores_from(forget_first: bool) {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Bought Root at the weekend.";
    let b_note = "Sold Root on Sunday.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    set_add(&svc, &ready, "board games", "Catan", Source::Hand).await;
    dream(&svc, &ready, a_note, a, &[add("board games", "Root")]).await;
    let removed = crate::set_members::set_remove(
        &svc,
        &ready,
        crate::set_members::SetRemoveArgs::new("user", "board games", "Catan"),
    )
    .await
    .unwrap();
    assert_eq!(removed["action"], json!("member_removed"), "{removed}");
    dream(
        &svc,
        &ready,
        b_note,
        b,
        &[(claim("user", "board games", "Root", Some("remove")), 0.9)],
    )
    .await;
    if forget_first {
        forget(&svc, &ready, a_note).await;
    }
    let purged = compact_long_after(&svc, &ready).await;
    if !forget_first {
        forget(&svc, &ready, a_note).await;
    }
    let rolled = roll_back(&svc, &ready).await;
    assert_eq!(outcomes(&rolled), ["partial:source_forgotten"], "{rolled}");
    assert_eq!(purged, 1, "Catan's removal, outside every run");
    assert_eq!(resident(&ready, "user", "board games"), [], "{rolled}");
    assert_eq!(stored(&ready, "user", "board games").await, [], "{rolled}");
    assert_eq!(marked(&ready, "board games"), [pair("Root", "removed")]);
    marks_agree(&ready).await;
    names_no_forgotten_entry(&ready, &[a].into()).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_compaction_before_a_forget_keeps_what_a_rollback_restores_from() {
    compaction_keeps_what_a_rollback_restores_from(false).await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_compaction_after_a_forget_keeps_what_a_rollback_restores_from() {
    compaction_keeps_what_a_rollback_restores_from(true).await;
}

/// A rollback already past its checks keeps its run's history through a
/// compaction, even when a newer dream run fails meanwhile and so puts the
/// run out of reach of later rollbacks: it still declines the member note
/// A alone supplied.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_under_way_keeps_its_history_through_a_compaction() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Bought Root at the weekend.";
    let b_note = "Sold Root on Sunday.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(&svc, &ready, a_note, a, &[add("board games", "Root")]).await;
    dream(
        &svc,
        &ready,
        b_note,
        b,
        &[(claim("user", "board games", "Root", Some("remove")), 0.9)],
    )
    .await;
    forget(&svc, &ready, a_note).await;
    let (reached, go) = crate::dream::rollback::gap::install("rollback-admitted");
    let (rolled, purged) = tokio::join!(roll_back(&svc, &ready), async {
        reached.notified().await;
        let failed = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
        finish_run_row(&ready, failed, "failed", Some(0.0), 0, json!({}))
            .await
            .unwrap();
        let purged = compact_long_after(&svc, &ready).await;
        go.notify_one();
        purged
    });
    assert_eq!(outcomes(&rolled), ["partial:source_forgotten"], "{rolled}");
    assert_eq!(purged, 0, "the run's history is pinned");
    assert_eq!(resident(&ready, "user", "board games"), [], "{rolled}");
    assert_eq!(stored(&ready, "user", "board games").await, [], "{rolled}");
    marks_agree(&ready).await;
}

/// Every dream still on the undo stack needs its displaced records.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn compaction_preserves_history_across_failures() {
    let (_svc, ready) = fixture_service().await;
    let mut ids = Vec::new();
    for status in ["committed", "failed", "committed", "running"] {
        let id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
        if status != "running" {
            finish_run_row(&ready, id, status, Some(0.0), 0, json!({}))
                .await
                .unwrap();
        }
        ids.push(id);
    }
    let started = |id: i64| {
        let ready = ready.clone();
        async move {
            crate::txn::with_client(ready.storage.client(), |c| async move {
                c.query_one("SELECT started_at FROM dream_runs WHERE id = $1", &[&id])
                    .await
            })
            .await
            .unwrap()
            .get::<_, f64>(0)
        }
    };
    let mut want = Vec::new();
    for id in ids {
        want.push(started(id).await);
    }
    let mut got: Vec<f64> = crate::dream::rollback::replayable_windows(&ready)
        .await
        .unwrap()
        .iter()
        .map(|w| w.0)
        .collect();
    want.sort_by(f64::total_cmp);
    got.sort_by(f64::total_cmp);
    assert_eq!(got, want);
    let windows = crate::dream::rollback::replayable_windows(&ready)
        .await
        .unwrap();
    assert!(
        windows.iter().any(|w| w.1 == f64::INFINITY),
        "the running one"
    );
}

/// The same through a settled contender's re-park: a contender note A
/// alone supplied, settled when a run from note B made its value current,
/// is not parked again by the rollback, and the answer gives only the reason.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_after_a_forget_does_not_re_park_a_contender_only_that_note_supplied() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Catan might be my favourite game.";
    let b_note = "Catan is definitely my favourite game.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    fact_set(&svc, &ready, "favourite game", "Azul", "agent", 0.9).await;
    let user_claim = |confidence: f64| {
        let mut c = claim("user", "favourite game", "Catan", None);
        c.origin = "user".into();
        (c, confidence)
    };
    dream(&svc, &ready, a_note, a, &[user_claim(0.7)]).await;
    assert_eq!(
        resident(&ready, "user", "favourite game"),
        [
            live("Azul", "current", hand()),
            live("Catan", "contested", known(&[a], false)),
        ]
    );
    dream(&svc, &ready, b_note, b, &[user_claim(0.99)]).await;
    assert_eq!(
        resident(&ready, "user", "favourite game"),
        [live("Catan", "current", known(&[a, b], false))]
    );

    forget(&svc, &ready, a_note).await;
    let rolled = roll_back(&svc, &ready).await;
    let want = [live("Azul", "current", hand())];
    assert_eq!(resident(&ready, "user", "favourite game"), want, "{rolled}");
    let detail = &rolled["details"][0];
    assert!(!rolled.to_string().contains("Catan"), "{rolled}");
    assert_eq!(
        detail["contender_not_restored_reason"],
        json!("source_forgotten"),
        "{rolled}"
    );
    assert!(detail.get("contender_restored").is_none(), "{rolled}");
    marks_agree(&ready).await;
    assert_eq!(
        stored(&ready, "user", "favourite game").await,
        want,
        "{rolled}"
    );
    names_no_forgotten_entry(&ready, &[a].into()).await;
}

/// The conversion unwind after a forget: a scalar note A alone supplied,
/// turned into a set by a run from note B, does not come back. The member
/// the conversion made of it carries A's token, so the forget retires it
/// with the history; the unwind then finds no survivor to turn back and
/// restores nothing.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_after_a_forget_does_not_unwind_a_conversion_into_that_notes_value() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Azul is the game I own.";
    let b_note = "Bought Everdell too.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(
        &svc,
        &ready,
        a_note,
        a,
        &[scalar("games owned", "Azul", 0.5)],
    )
    .await;
    dream(&svc, &ready, b_note, b, &[add("games owned", "Everdell")]).await;
    assert_eq!(
        resident(&ready, "user", "games owned"),
        [
            live("Azul", "current", known(&[a], false)),
            live("Everdell", "current", known(&[b], false)),
        ]
    );
    forget(&svc, &ready, a_note).await;
    let rolled = roll_back(&svc, &ready).await;
    assert_eq!(resident(&ready, "user", "games owned"), [], "{rolled}");
    assert_eq!(stored(&ready, "user", "games owned").await, [], "{rolled}");
    names_no_forgotten_entry(&ready, &[a].into()).await;
    marks_agree(&ready).await;
}

/// The near miss of the conversion unwind (Codex): the converted member was
/// confirmed by hand after the run, so the forget keeps it, and the unwind
/// brings the scalar back with that hand mark, not an empty slot.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_rollback_after_a_forget_unwinds_a_conversion_a_hand_confirm_backs() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Azul is the game I own.";
    let b_note = "Bought Everdell too.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(
        &svc,
        &ready,
        a_note,
        a,
        &[scalar("games owned", "Azul", 0.5)],
    )
    .await;
    dream(&svc, &ready, b_note, b, &[add("games owned", "Everdell")]).await;
    set_add(&svc, &ready, "games owned", "Azul", Source::Hand).await;
    forget(&svc, &ready, a_note).await;
    let rolled = roll_back(&svc, &ready).await;
    let want = [live("Azul", "current", hand())];
    assert_eq!(resident(&ready, "user", "games owned"), want, "{rolled}");
    assert_eq!(
        stored(&ready, "user", "games owned").await,
        want,
        "{rolled}"
    );
    names_no_forgotten_entry(&ready, &[a].into()).await;
    marks_agree(&ready).await;
}

/// One call of an MCP tool, as the daemon serves it.
async fn mcp(svc: &Arc<Service>, tool: &str, args: Value) -> Value {
    let app = test_app(svc);
    let ident = crate::mcp::dispatch::CallIdentity {
        principal: "default".into(),
        writer: "fixture".into(),
        header_session: None,
        transport_session: None,
        headers: Default::default(),
    };
    crate::mcp::dispatch::registry()[tool](
        &app,
        crate::mcp::dispatch::ToolCall {
            args: args.as_object().unwrap(),
            ident: &ident,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{tool}: {e:?}"))
}

/// The daemon's app over the fixture service, with a board of its own
/// (the fixture keeps none alive, and the service holds it weakly).
fn test_app(svc: &Arc<Service>) -> Arc<crate::http::App> {
    let principals = Arc::new(crate::auth::PrincipalStore::new());
    let board = Arc::new(crate::board::Board::new(
        svc.config.coordination.clone(),
        fixture_dsn(),
        svc.clone(),
        principals.clone(),
    ));
    svc.install(&board);
    Arc::new(crate::http::App::new(
        svc.clone(),
        crate::auth::EnvTokens::from_lookup(&|_| None),
        principals,
        None,
        board,
    ))
}

/// One Console write, through the daemon's HTTP handler.
async fn post(svc: &Arc<Service>, path: &str, body: Value) -> Value {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "127.0.0.1:8765")
        .header("origin", "http://127.0.0.1:8765")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let response = crate::http::handle(axum::extract::State(test_app(svc)), request).await;
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(status, 200, "{path}: {}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

/// The review's item 2, the Console's fact route: a hand confirm of a
/// value only a note supplied marks it `hand`, so forgetting the note
/// keeps it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_console_confirm_keeps_a_dreamed_value_through_a_forget() {
    let (svc, ready) = fixture_service().await;
    let note = "My favourite game these days is Wingspan.";
    let a = store_note(&svc, &ready, &caller(), note).await;
    dream(
        &svc,
        &ready,
        note,
        a,
        &[scalar("favourite game", "Wingspan", 0.9)],
    )
    .await;
    let out = post(
        &svc,
        "/api/facts/set",
        json!({"entity": "user", "attribute": "favourite game", "value": "Wingspan"}),
    )
    .await;
    assert_eq!(out["action"], "confirmed", "{out}");

    let out = forget(&svc, &ready, note).await;
    let want = [live("Wingspan", "current", hand())];
    assert_eq!(resident(&ready, "user", "favourite game"), want, "{out}");
    assert_eq!(
        stored(&ready, "user", "favourite game").await,
        want,
        "{out}"
    );
}

/// Item 2, the Console's resolve route: accepting a contender only a note
/// supplied marks it `hand`, so forgetting the note keeps it.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_console_accept_keeps_a_dreamed_contender_through_a_forget() {
    let (svc, ready) = fixture_service().await;
    let note = "My favourite game these days is Wingspan.";
    let a = store_note(&svc, &ready, &caller(), note).await;
    fact_set(&svc, &ready, "favourite game", "Azul", "user", 0.95).await;
    dream(
        &svc,
        &ready,
        note,
        a,
        &[scalar("favourite game", "Wingspan", 0.9)],
    )
    .await;
    assert_eq!(
        resident(&ready, "user", "favourite game"),
        [
            live("Azul", "current", hand()),
            live("Wingspan", "contested", known(&[a], false)),
        ]
    );
    let out = post(
        &svc,
        "/api/facts/resolve",
        json!({"entity": "user", "attribute": "favourite game", "accept": true}),
    )
    .await;
    assert_eq!(out["resolved"], true, "{out}");

    let out = forget(&svc, &ready, note).await;
    let want = [live("Wingspan", "current", hand())];
    assert_eq!(resident(&ready, "user", "favourite game"), want, "{out}");
    assert_eq!(
        stored(&ready, "user", "favourite game").await,
        want,
        "{out}"
    );
}

/// Item 2, `memory_set_add` as the MCP binding passes it: a hand confirm
/// of a member only a note supplied, and (through
/// `confirm_scalar_by_member`, which a number-led single value takes, since
/// an add never converts it to a list) of a single value only a note
/// supplied, each keep it through forgetting the note. No REST route adds
/// a member.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_hand_set_add_keeps_a_dreamed_member_or_value_through_a_forget() {
    let (svc, ready) = fixture_service().await;
    let note = "Bought Wingspan; we own 12 games now.";
    let a = store_note(&svc, &ready, &caller(), note).await;
    dream(
        &svc,
        &ready,
        note,
        a,
        &[
            add("board games", "Wingspan"),
            scalar("games owned", "12 games", 0.9),
        ],
    )
    .await;
    for (attribute, value) in [("board games", "Wingspan"), ("games owned", "12 games")] {
        let out = mcp(
            &svc,
            "memory_set_add",
            json!({"entity": "user", "attribute": attribute, "member": value}),
        )
        .await;
        assert_eq!(
            attribution(
                &ready
                    .cortex
                    .snapshot()
                    .records
                    .iter()
                    .find(|r| r.value == value && r.status == "current")
                    .expect("still current")
                    .provenance
            ),
            known(&[a], true),
            "{attribute}: {out}"
        );
    }
    // The number-led value stayed a single value: the add confirmed it in
    // place rather than turning the slot into a list.
    assert!(
        ready
            .cortex
            .snapshot()
            .records
            .iter()
            .any(|r| r.value == "12 games" && r.status == "current" && r.kind != "member"),
        "the single value became a list member"
    );

    let out = forget(&svc, &ready, note).await;
    for (attribute, value) in [("board games", "Wingspan"), ("games owned", "12 games")] {
        let want = [live(value, "current", hand())];
        assert_eq!(resident(&ready, "user", attribute), want, "{out}");
        assert_eq!(stored(&ready, "user", attribute).await, want, "{out}");
    }
}

/// Item 2, a hand write that lands on an existing contender (it parks
/// behind the current value and confirms the contender): the contender
/// gains `hand`, so forgetting the note that alone supplied it keeps it
/// parked.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_hand_confirm_of_a_contender_keeps_it_through_a_forget() {
    let (svc, ready) = fixture_service().await;
    let note = "My favourite game these days is Wingspan.";
    let a = store_note(&svc, &ready, &caller(), note).await;
    fact_set(&svc, &ready, "favourite game", "Azul", "user", 0.95).await;
    dream(
        &svc,
        &ready,
        note,
        a,
        &[scalar("favourite game", "Wingspan", 0.9)],
    )
    .await;
    let out = mcp(
        &svc,
        "memory_fact_set",
        json!({"entity": "user", "attribute": "favourite game", "value": "Wingspan",
               "origin": "agent", "confidence": 0.5}),
    )
    .await;
    let want = [
        live("Azul", "current", hand()),
        live("Wingspan", "contested", known(&[a], true)),
    ];
    assert_eq!(resident(&ready, "user", "favourite game"), want, "{out}");

    let out = forget(&svc, &ready, note).await;
    let want = [
        live("Azul", "current", hand()),
        live("Wingspan", "contested", hand()),
    ];
    assert_eq!(resident(&ready, "user", "favourite game"), want, "{out}");
    assert_eq!(
        stored(&ready, "user", "favourite game").await,
        want,
        "{out}"
    );
}

/// Store-time promotion: a stored note whose derived slot repeats a value
/// only another note supplied confirms it from that stored note, so
/// forgetting the other note keeps it, and forgetting the stored note too
/// retires it: a promoted value names the note it came from.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_promoted_value_lasts_as_long_as_a_note_it_came_from() {
    let (svc, ready) = super::fixture_service_with(|c| c.memory.cortex_auto_promote = true).await;
    let promoted = "I have a cat named Jacque";
    let slot = crate::slots::extract_slots(promoted, None)
        .into_iter()
        .next()
        .expect("the text derives a slot");
    let value = if slot.polarity == "-" {
        format!("NOT {}", slot.value)
    } else {
        slot.value.clone()
    };
    let note = "Our cat is called Jacque.";
    let a = store_note(&svc, &ready, &caller(), note).await;
    dream(
        &svc,
        &ready,
        note,
        a,
        &[(claim(&slot.entity, &slot.attribute, &value, None), 0.9)],
    )
    .await;
    let p = store_note(&svc, &ready, &caller(), promoted).await;
    let sources = |ready: &Ready| {
        let key = crate::stores::cortex::slot_key(&slot.entity, &slot.attribute);
        ready
            .cortex
            .snapshot()
            .records
            .iter()
            .filter(|r| r.key == key && r.status == "current")
            .map(|r| attribution(&r.provenance))
            .collect::<Vec<_>>()
    };
    assert_eq!(sources(&ready), [known(&[a, p], false)]);

    let out = forget(&svc, &ready, note).await;
    assert_eq!(sources(&ready), [known(&[p], false)], "{out}");
    let out = forget(&svc, &ready, promoted).await;
    assert_eq!(sources(&ready), [], "{out}");
    marks_agree(&ready).await;
}

/// The conductor's question: a fact whose only note was later compacted
/// (superseded by a correction) and then a digest of its session, and the
/// compacted text and the digest forgotten. Neither names the fact's note
/// (no claim is ever drawn from a digest, and compaction re-points no
/// trace), so the fact is neither retired nor named, as before #2377.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn forgetting_what_a_note_was_compacted_into_leaves_its_facts_alone() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let note = "Bought Wingspan at the weekend.";
    let a = store_note(&svc, &ready, &caller, note).await;
    dream(&svc, &ready, note, a, &[add("board games", "Wingspan")]).await;
    let compacted = "Weekend purchases: one new board game.";
    let mut args = Map::new();
    args.insert("new_text".into(), json!(compacted));
    args.insert("entry_id".into(), json!(a));
    let out = crate::correction_tools::supersede(&svc, &ready, &svc.config.memory, &caller, &args)
        .await
        .unwrap();
    let digest = "Session digest: a weekend of board games.";
    let mut args = Map::new();
    args.insert("text".into(), json!(digest));
    args.insert("source".into(), json!("digest"));
    crate::store::memory_store(&svc, &ready, &svc.config.memory, &caller, "fixture", &args)
        .await
        .unwrap();
    let want = [live("Wingspan", "current", known(&[a], false))];
    assert_eq!(resident(&ready, "user", "board games"), want, "{out}");

    // The digest first: forgetting the compacted text alone would retire
    // its session's digest with it.
    for text in [digest, compacted] {
        let out = forget(&svc, &ready, text).await;
        assert!(out.get("facts_retired").is_none(), "{text}: {out}");
        names_nothing_kept(&out);
        assert_eq!(
            resident(&ready, "user", "board games"),
            want,
            "{text}: {out}"
        );
        assert_eq!(
            stored(&ready, "user", "board games").await,
            want,
            "{text}: {out}"
        );
    }
}

/// Final review B2: a digest the forget retires stays as a superseded row,
/// yet counts as forgotten, so where digests are dream input (not the
/// default; `memory.dream.exclude_sources` without "digest") a claim a pass
/// pulled from it before the forget writes nothing. Once `memory_reinstate`
/// makes it live again, a claim from it is written as before.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_claim_from_a_digest_the_forget_retired_writes_nothing() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    // One open episode, so the note and its digest share the session a
    // forget of the note retires digests by.
    ready
        .write
        .lock()
        .await
        .log
        .start_session("fixture session".into(), None);
    let note = "Bought Wingspan at the weekend.";
    store_note(&svc, &ready, &caller, note).await;
    let digest = "Session digest: bought Wingspan.";
    let mut args = Map::new();
    args.insert("text".into(), json!(digest));
    args.insert("source".into(), json!("digest"));
    crate::store::memory_store(&svc, &ready, &svc.config.memory, &caller, "fixture", &args)
        .await
        .unwrap();
    let d = ready
        .bank
        .read()
        .expect("bank lock")
        .entries
        .iter()
        .find(|e| e.text == digest && e.source == "digest")
        .map(|e| e.id)
        .expect("the digest was stored");
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.batch_text = digest.into();
    dream(&svc, &ready, digest, d, &[scalar("game", "Wingspan", 0.8)]).await;
    // Forgetting the note retires its session's digest after the pass
    // pulled it.
    forget(&svc, &ready, note).await;
    assert!(
        !live_digests(&ready).contains(&d),
        "the digest was not retired"
    );
    assert_eq!(journal::values(&ready, "game").await, json!([[null, null]]));
    let (c, _) = add("board games", "Wingspan");
    pass.claim(&c, Some(d), None, &HashSet::new(), &mut Vec::new())
        .await
        .unwrap();
    assert_eq!(
        pass.c.tally.get("source_forgotten"),
        Some(&json!(1)),
        "{:?}",
        pass.c.tally
    );
    assert_eq!(resident(&ready, "user", "board games"), []);
    assert_eq!(stored(&ready, "user", "board games").await, []);
    names_no_forgotten_entry(&ready, &[d].into()).await;

    // Reinstated, the digest is a live source again.
    let sha = |v: &str| hex::encode(<sha2::Sha256 as sha2::Digest>::digest(v.as_bytes()));
    let (at, by) = {
        let bank = ready.bank.read().expect("bank lock");
        let e = bank.entries.iter().find(|e| e.id == d).expect("digest row");
        (
            e.superseded_at.expect("retired"),
            e.superseded_by_text.clone().expect("retired by text"),
        )
    };
    let mut args = Map::new();
    for (k, v) in [
        ("entry_id", json!(d)),
        (
            "operation_id",
            json!("0f1e2d3c-4b5a-4968-8776-655443322110"),
        ),
        ("expected_text_sha256", json!(sha(digest))),
        ("expected_source_sha256", json!(sha("digest"))),
        ("expected_superseded_at", json!(at)),
        ("expected_superseded_by_text_sha256", json!(sha(&by))),
        ("evidence_packet_sha256", json!(sha("evidence"))),
        ("reviewer_ids", json!(["fixture-reviewer"])),
        ("reason", json!("restored for the test")),
    ] {
        args.insert(k.into(), v);
    }
    let out = crate::correction_tools::reinstate(&ready, &svc.config.memory, &args, "fixture")
        .await
        .unwrap();
    assert_eq!(out["changed_by_this_call"], true, "{out}");
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = super::pass(&svc, &ready, &caller, run_id);
    pass.batch_text = digest.into();
    pass.claim(&c, Some(d), None, &HashSet::new(), &mut Vec::new())
        .await
        .unwrap();
    assert_eq!(
        pass.c.tally.get("source_forgotten"),
        None,
        "{:?}",
        pass.c.tally
    );
    let want = [live("Wingspan", "current", known(&[d], false))];
    assert_eq!(resident(&ready, "user", "board games"), want);
    assert_eq!(stored(&ready, "user", "board games").await, want);
}

/// Item 1 of the second review, rollback route: a forget that lands after
/// a rollback read the displaced value's sources and before it writes
/// them never lets the deleted note's token back in, and the value that
/// note alone supplied is not restored (#2387), in both halves.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_forget_between_a_rollbacks_read_and_its_write_never_restores_the_token() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Root was the game of the month.";
    let b_note = "Splendor is the game of the month now.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(
        &svc,
        &ready,
        a_note,
        a,
        &[scalar("game of the month", "Root", 0.5)],
    )
    .await;
    dream(
        &svc,
        &ready,
        b_note,
        b,
        &[scalar("game of the month", "Splendor", 0.9)],
    )
    .await;

    let (reached, go) = crate::dream::rollback::gap::install("rollback-read");
    let (rolled, out) = tokio::join!(roll_back(&svc, &ready), async {
        reached.notified().await;
        let out = forget(&svc, &ready, a_note).await;
        go.notify_one();
        out
    });
    names_nothing_kept(&out);
    assert_eq!(outcomes(&rolled), ["partial:source_forgotten"], "{rolled}");
    assert_eq!(
        resident(&ready, "user", "game of the month"),
        [],
        "{rolled}"
    );
    assert_eq!(
        stored(&ready, "user", "game of the month").await,
        [],
        "{rolled}"
    );
    names_no_forgotten_entry(&ready, &[a].into()).await;
    marks_agree(&ready).await;
}

/// The same through the member-remove replay.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_forget_between_a_member_replays_read_and_its_write_never_restores_the_token() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Bought Root at the weekend.";
    let b_note = "Sold Root on Sunday.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    dream(&svc, &ready, a_note, a, &[add("board games", "Root")]).await;
    dream(
        &svc,
        &ready,
        b_note,
        b,
        &[(claim("user", "board games", "Root", Some("remove")), 0.9)],
    )
    .await;

    let (reached, go) = crate::dream::rollback::gap::install("rollback-read");
    let (rolled, _) = tokio::join!(roll_back(&svc, &ready), async {
        reached.notified().await;
        let out = forget(&svc, &ready, a_note).await;
        go.notify_one();
        out
    });
    assert_eq!(outcomes(&rolled), ["partial:source_forgotten"], "{rolled}");
    assert_eq!(resident(&ready, "user", "board games"), [], "{rolled}");
    assert_eq!(stored(&ready, "user", "board games").await, [], "{rolled}");
    names_no_forgotten_entry(&ready, &[a].into()).await;
    marks_agree(&ready).await;
}

/// Item 1 of the second review, dream route: a claim whose note a forget
/// removed after the pass pulled it writes nothing, journals nothing,
/// traces nothing, and the pass counts it as `source_forgotten`. A claim
/// from a note that is still there, in the same pass, is written.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_claim_whose_note_was_forgotten_mid_pass_writes_nothing_and_is_counted() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Bought Wingspan; my favourite game is Wingspan now.";
    let b_note = "Bought Azul at the weekend.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    set_add(&svc, &ready, "board games", "Catan", Source::Hand).await;
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.batch_text = a_note.into();
    // The pass pulled both notes; A is forgotten before its claims write.
    forget(&svc, &ready, a_note).await;
    let seen = HashSet::new();
    let mut new_entities = Vec::new();
    for (c, src) in [
        (claim("user", "board games", "Wingspan", Some("add")), a),
        (claim("user", "favourite game", "Wingspan", None), a),
        (claim("user", "board games", "Catan", Some("remove")), a),
        (claim("user", "board games", "Azul", Some("add")), b),
    ] {
        pass.claim(&c, Some(src), None, &seen, &mut new_entities)
            .await
            .unwrap();
    }
    assert_eq!(
        pass.c.tally.get("source_forgotten"),
        Some(&json!(3)),
        "{:?}",
        pass.c.tally
    );
    // A's retraction removed nothing either.
    let want = [
        live("Azul", "current", known(&[b], false)),
        live("Catan", "current", hand()),
    ];
    assert_eq!(resident(&ready, "user", "board games"), want);
    assert_eq!(stored(&ready, "user", "board games").await, want);
    assert_eq!(resident(&ready, "user", "favourite game"), []);
    assert_eq!(stored(&ready, "user", "favourite game").await, []);
    names_no_forgotten_entry(&ready, &[a].into()).await;
    assert_eq!(pass.c.traces, 1, "only B's claim traced");
    let journal = journal_rows(&ready, run_id).await;
    assert_eq!(journal.len(), 1, "only B's claim journaled: {journal:?}");
}

/// The same with traces off, where a claim is written as of unknown
/// source: one whose note was forgotten mid-pass still writes nothing, and
/// one from a note still there is written.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn with_traces_off_a_claim_whose_note_was_forgotten_mid_pass_writes_nothing() {
    let (svc, ready) = super::fixture_service_with(|c| c.memory.traces_enabled = false).await;
    let caller = caller();
    let a_note = "Bought Wingspan at the weekend.";
    let b_note = "Bought Azul at the weekend.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let b = store_note(&svc, &ready, &caller, b_note).await;
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.batch_text = a_note.into();
    forget(&svc, &ready, a_note).await;
    let seen = HashSet::new();
    let mut new_entities = Vec::new();
    for (c, src) in [
        (claim("user", "board games", "Wingspan", Some("add")), a),
        (claim("user", "board games", "Azul", Some("add")), b),
    ] {
        pass.claim(&c, Some(src), None, &seen, &mut new_entities)
            .await
            .unwrap();
    }
    assert_eq!(
        pass.c.tally.get("source_forgotten"),
        Some(&json!(1)),
        "{:?}",
        pass.c.tally
    );
    let want = [live("Azul", "current", Attribution::Unknown)];
    assert_eq!(resident(&ready, "user", "board games"), want);
    assert_eq!(stored(&ready, "user", "board games").await, want);
    assert_eq!(pass.c.traces, 0);
}

/// The dream's quarantine promotion settles its claim's note: a claim
/// from a note forgotten mid-pass that would promote a quarantined
/// contender promotes nothing, and parks nothing either.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_quarantine_promotion_from_a_note_forgotten_mid_pass_promotes_nothing() {
    let (svc, ready) = super::fixture_service_with(|c| c.dream.quarantine_low_trust = true).await;
    let caller = caller();
    let a_note = "Catan is my favourite game.";
    let c_note = "Catan could be my favourite game.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let c = store_note(&svc, &ready, &caller, c_note).await;
    fact_set(&svc, &ready, "favourite game", "Azul", "agent", 0.9).await;
    // A contender an earlier low-trust claim parked, from another witness.
    let mut parked = CortexWriteArgs::new("user", "favourite game", "Catan");
    parked.support = Some("agent".into());
    parked.provenance = vec!["quarantine:low_trust".into(), "ep:elsewhere".into()];
    parked.force_contend = true;
    parked.source = Source::Entry(c);
    let out = crate::fact_set::cortex_write(&svc, &ready, &caller, "fixture".into(), parked)
        .await
        .unwrap();
    assert_eq!(out["action"], json!("contested"), "{out}");
    let want = [
        live("Azul", "current", hand()),
        live("Catan", "contested", known(&[c], false)),
    ];
    assert_eq!(resident(&ready, "user", "favourite game"), want);

    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.batch_text = a_note.into();
    forget(&svc, &ready, a_note).await;
    let seen = HashSet::new();
    let mut new_entities = Vec::new();
    pass.claim(
        &claim("user", "favourite game", "Catan", None),
        Some(a),
        None,
        &seen,
        &mut new_entities,
    )
    .await
    .unwrap();
    assert_eq!(pass.c.qt_promoted, 0, "{:?}", pass.c.tally);
    assert_eq!(
        pass.c.tally.get("source_forgotten"),
        Some(&json!(1)),
        "{:?}",
        pass.c.tally
    );
    assert_eq!(resident(&ready, "user", "favourite game"), want);
    assert_eq!(stored(&ready, "user", "favourite game").await, want);
}

/// #2378: a forget that lands after a claim's write and before its trace
/// leaves the pass running. The trace is not written (its entry is gone),
/// the forget has already dealt with the record the claim wrote, and the
/// claim returns no error.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_forget_between_a_claims_write_and_its_trace_leaves_the_pass_running() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Bought Wingspan at the weekend.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let run_id = start_run(&ready, 0.0, 0, "fixture").await.unwrap();
    let mut pass = pass(&svc, &ready, &caller, run_id);
    pass.batch_text = a_note.into();
    let seen = HashSet::new();
    let mut new_entities = Vec::new();
    let c = claim("user", "board games", "Wingspan", Some("add"));
    let (reached, go) = crate::dream::rollback::gap::install("trace-write");
    let (claimed, _) = tokio::join!(
        pass.claim(&c, Some(a), None, &seen, &mut new_entities),
        async {
            reached.notified().await;
            let out = forget(&svc, &ready, a_note).await;
            go.notify_one();
            out
        }
    );
    assert_eq!(
        journal::values(&ready, "board games").await,
        json!([[null, null]])
    );
    claimed.expect("the claim survives a forget of its note before its trace");
    assert_eq!(
        pass.c.tally.get("member_added"),
        Some(&json!(1)),
        "{:?}",
        pass.c.tally
    );
    assert_eq!(pass.c.traces, 0);
    assert_eq!(resident(&ready, "user", "board games"), []);
    assert_eq!(stored(&ready, "user", "board games").await, []);
    names_no_forgotten_entry(&ready, &[a].into()).await;
    marks_agree(&ready).await;
}

/// The quarantine's promotion settles its claim's note too: an accept
/// from a note no longer in the bank resolves nothing, and the contender
/// stays parked.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_promotion_from_a_forgotten_note_resolves_nothing() {
    let (svc, ready) = fixture_service().await;
    let caller = caller();
    let a_note = "Catan might be my favourite game.";
    let c_note = "Catan is my favourite game, surely.";
    let a = store_note(&svc, &ready, &caller, a_note).await;
    let c = store_note(&svc, &ready, &caller, c_note).await;
    fact_set(&svc, &ready, "favourite game", "Azul", "agent", 0.9).await;
    let mut user_claim = claim("user", "favourite game", "Catan", None);
    user_claim.origin = "user".into();
    dream(&svc, &ready, a_note, a, &[(user_claim, 0.7)]).await;
    let want = [
        live("Azul", "current", hand()),
        live("Catan", "contested", known(&[a], false)),
    ];
    assert_eq!(resident(&ready, "user", "favourite game"), want);
    forget(&svc, &ready, c_note).await;
    let mut r = crate::fact_resolve::ResolveArgs::new("user", "favourite game", true);
    r.dream = true;
    r.expect_value = Some("Catan".into());
    r.source = Source::Entry(c);
    let out = crate::fact_resolve::cortex_resolve(&svc, &ready, r)
        .await
        .unwrap();
    assert_eq!(out["resolved"], json!(false), "{out}");
    assert_eq!(out["reason"], json!("source_forgotten"), "{out}");
    assert_eq!(resident(&ready, "user", "favourite game"), want);
    assert_eq!(stored(&ready, "user", "favourite game").await, want);
}

#[path = "forget_copy_tests.rs"]
mod copies;

#[path = "forget_fact_tests.rs"]
mod fact_copies;

#[path = "forget_journal_tests.rs"]
mod journal;
