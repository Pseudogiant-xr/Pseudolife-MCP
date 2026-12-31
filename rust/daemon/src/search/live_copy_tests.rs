//! A note corrected there and back stands in the bank twice: a retired copy
//! and a live one with the same text. A search serves the live one.

use super::word_count_tests::Seeded;
use super::*;
use crate::bank::Entry;
use crate::store::gate_tests::{Fixture, Who, call, call_from, open, query_row};

const NINE: &str = "The Alder standup starts at nine.";
const TEN: &str = "The Alder standup starts at ten.";

fn note(id: i64, text: &str, retired: bool) -> Entry {
    Entry {
        id,
        band: "flat".into(),
        text: text.into(),
        ts: id as f64,
        source: "agent".into(),
        superseded_at: retired.then_some(1.0),
        ..Default::default()
    }
}

/// `entries` with the cosine each has to the question `[1, 0]`.
fn bank_of(entries: Vec<(Entry, f32)>) -> Bank {
    let matrix = (entries.iter())
        .flat_map(|(_, cos)| [*cos, (1.0 - cos * cos).sqrt()])
        .collect();
    let entries = entries.into_iter().map(|(e, _)| e).collect();
    Bank {
        dim: 2,
        entries,
        matrix,
    }
}

type Served = Vec<(i64, u64, Option<&'static str>)>;

fn served(bank: &Bank, p: &Params) -> Served {
    let r = rank(bank, &[1.0, 0.0], p, None, &[], None);
    (r.hits.iter())
        .map(|h| {
            (
                bank.entries[h.entry().unwrap()].id,
                h.score.to_bits(),
                h.via,
            )
        })
        .collect()
}

fn ids(served: &Served) -> Vec<i64> {
    served.iter().map(|s| s.0).collect()
}

/// One channel at a time finds the note, and there is room for one hit.
#[test]
fn every_channel_serves_the_live_copy() {
    let slots = || vec![json!(["alder", "standup", "nine", "+"])];
    let ask = |question: &str| Params {
        count_access: false,
        ..fixture_params(question, 1)
    };
    // (channel, the note's cosine, the search)
    let cases = [
        ("dense", 0.9, ask("")),
        ("slot", 0.0, ask("alder")),
        (
            "bm25",
            0.0,
            Params {
                bm25_enabled: true,
                ..ask("standup")
            },
        ),
        (
            "timeline",
            0.0,
            Params {
                timeline_enabled: true,
                ..ask("when standup")
            },
        ),
    ];
    for (channel, cos, p) in cases {
        for retired_first in [true, false] {
            let mut two = [note(1, NINE, retired_first), note(2, NINE, !retired_first)];
            if channel == "slot" {
                two.iter_mut().for_each(|e| e.slots = slots());
            }
            let live = if retired_first { 2 } else { 1 };
            let bank = bank_of(two.into_iter().map(|e| (e, cos)).collect());
            let r = rank(&bank, &[1.0, 0.0], &p, None, &[], None);
            assert_eq!(r.comps[NINE]["channel"], channel);
            assert_eq!(ids(&served(&bank, &p)), [live], "{channel}");
        }
    }
}

/// The slots of a retired copy are its own: read out of the text and what
/// came before it, they can name another subject than the live note's.
#[test]
fn a_slot_of_the_retired_copy_does_not_speak_for_the_live_one() {
    let about = |subject: &str| vec![json!([subject, "status", "sold", "+"])];
    let text = "I sold it.";
    let mut retired = note(1, text, true);
    retired.slots = about("alder");
    let mut bank = bank_of(vec![(retired, 0.0), (note(2, text, false), 0.0)]);
    let ask = |bank: &Bank, question: &str| {
        let p = Params {
            count_access: false,
            bm25_enabled: true,
            ..fixture_params(question, 5)
        };
        served(bank, &p)
    };
    for slots in [vec![], about("birch")] {
        bank.entries[1].slots = slots;
        // Only the retired note is about the alder. It is served as one.
        let got = ask(&bank, "alder");
        assert_eq!(ids(&got), [1]);
        assert!(f64::from_bits(got[0].1) < 0.55);
        // Another channel finds the live note, so the copy steps back.
        assert_eq!(ids(&ask(&bank, "alder sold")), [2]);
    }
    assert_eq!(ids(&ask(&bank, "birch")), [2]);
    bank.entries[1].slots = about("alder");
    assert_eq!(ids(&ask(&bank, "alder")), [2]);
}

/// Taking the copy's place moves no other note: keyword scores count every
/// row, and a retired note without a live copy is still found by its words.
#[test]
fn a_retired_note_without_a_live_copy_is_still_found_by_its_words() {
    let bank = bank_of(vec![
        (note(1, "atlas outage", true), 0.0),
        (note(2, "mercury restart", true), 0.0),
        (note(3, "atlas outage", false), 0.0),
    ]);
    let p = Params {
        count_access: false,
        bm25_enabled: true,
        ..fixture_params("atlas mercury outage", 5)
    };
    assert_eq!(ids(&served(&bank, &p)), [2]);
}

/// A search answers as if the retired copy were a second live copy of the
/// same note: the same texts, order, scores and channels, and the live note
/// in the copy's place. Every other retired note keeps its place and mark.
#[test]
fn a_search_answers_as_if_the_retired_copy_were_live() {
    type Row = (i64, usize, bool, &'static str, &'static str);
    let mut r = Seeded(334);
    let (mut with_copy, mut without, mut kept_retired, mut filtered) = (0, 0, 0, 0);
    for round in 0..1000 {
        let size = r.pick(&[2, 5, 12, 30]);
        // Few texts, so copies are common; a text has one vector.
        let mut texts: Vec<(String, f32)> = Vec::new();
        for i in 0..1 + r.below(size) {
            texts.push((format!("{} n{i}", r.text(6)), r.below(100) as f32 / 100.0));
        }
        let rows: Vec<Row> = (0..size)
            .map(|i| {
                let retired = r.below(2) == 0;
                // A retired digest is no candidate at all.
                let sources = ["agent", "correction", "assistant", "digest"];
                let source = r.pick(&sources[..if retired { 3 } else { 4 }]);
                let text = r.below(texts.len());
                (
                    i as i64 + 1,
                    text,
                    retired,
                    source,
                    r.pick(&["flat", "slow"]),
                )
            })
            .collect();
        let question = r.text(4);
        let only: Option<HashSet<String>> =
            (r.below(3) == 0).then(|| HashSet::from(["agent".to_string()]));
        let bands: Option<HashSet<String>> =
            (r.below(4) == 0).then(|| HashSet::from(["flat".to_string()]));
        let mut p = Params {
            bm25_enabled: r.below(2) == 0,
            timeline_enabled: r.below(2) == 0,
            fusion_rrf: r.below(3) == 0,
            recency_boost_enabled: r.below(2) == 0,
            count_access: false,
            sources: only.clone(),
            bands: bands.clone(),
            now: 40.0,
            recency_base_half_life_s: 10.0,
            pool_multiplier: r.pick(&[1, 3]),
            ..fixture_params(&question, r.pick(&[1, 3, 8]))
        };
        p.band_order.push("slow".into());

        let admitted = |row: &Row| {
            only.as_ref().is_none_or(|s| s.contains(row.3))
                && bands.as_ref().is_none_or(|b| b.contains(row.4))
        };
        // The bands are walked in order, and each in the order of its notes.
        let first = |found: &dyn Fn(&Row) -> bool| {
            (rows.iter().filter(|o| found(o))).min_by_key(|o| (o.4 != "flat", o.0))
        };
        let twin = |row: &Row| {
            let same = |o: &Row| row.2 && !o.2 && o.1 == row.1 && admitted(o);
            first(&same).filter(|_| admitted(row))
        };
        let bank = |copies_live: bool| {
            let entries = (rows.iter())
                .map(|row| {
                    let live = twin(row).filter(|_| copies_live);
                    let mut e = note(row.0, &texts[row.1].0, row.2 && live.is_none());
                    e.source = live.unwrap_or(row).3.into();
                    e.ts = live.unwrap_or(row).0 as f64;
                    e.band = row.4.into();
                    // Slots only on a text of one note; a copy's have a test.
                    if rows.iter().filter(|o| o.1 == row.1).count() == 1 {
                        e.slots = vec![json!(["deploy", "port", "staging", "+"])];
                    }
                    (e, texts[row.1].1)
                })
                .collect();
            bank_of(entries)
        };
        let row = |id: i64| &rows[id as usize - 1];
        let mut expected = served(&bank(true), &p);
        for hit in &mut expected {
            hit.0 = twin(row(hit.0)).map_or(hit.0, |live| live.0);
        }
        let got = served(&bank(false), &p);
        assert_eq!(got, expected, "round {round}");
        kept_retired += got.iter().filter(|s| row(s.0).2).count();
        let left_out = |row: &Row| row.2 && rows.iter().any(|o| !o.2 && o.1 == row.1);
        filtered += got.iter().filter(|s| left_out(row(s.0))).count();
        match rows.iter().any(|row| twin(row).is_some()) {
            true => with_copy += 1,
            false => without += 1,
        }
    }
    // The draw reached what it is for.
    for (what, times) in [
        ("a bank with a copy", with_copy),
        ("a bank without one", without),
        ("a retired note served", kept_retired),
        (
            "a retired note whose live copy the filter leaves out",
            filtered,
        ),
    ] {
        assert!(times > 100, "{what}: {times}");
    }
}

/// The notes placed around a hit keep a list of texts of their own.
#[test]
fn a_hits_neighbour_is_the_live_copy() {
    let bank = bank_of(
        [
            note(1, NINE, true),
            note(2, "The hit.", false),
            note(3, NINE, false),
            note(4, TEN, true),
        ]
        .map(|e| (e, 0.5))
        .into(),
    );
    assert_eq!(temporal_neighbors(&bank, 1, 5, false), (vec![], vec![2, 3]));
}

/// A live copy that is no neighbour of the hit leaves the retired one there.
#[test]
fn a_neighbour_stays_when_its_live_copy_is_elsewhere() {
    let mut elsewhere = note(3, NINE, false);
    elsewhere.source = "correction".into();
    let notes = [note(1, NINE, true), note(2, "The hit.", false), elsewhere];
    let mut bank = bank_of(notes.map(|e| (e, 0.5)).into());
    assert_eq!(temporal_neighbors(&bank, 1, 5, false), (vec![0], vec![]));
    for (e, episode) in bank.entries.iter_mut().zip(["one", "one", "two"]) {
        e.source = "agent".into();
        e.episode_id = Some(episode.into());
    }
    assert_eq!(temporal_neighbors(&bank, 1, 5, false), (vec![0], vec![]));
}

/// One answer names a text once, so a live neighbour of one hit wins over
/// the retired copy around another.
#[test]
fn a_live_neighbour_wins_over_a_retired_one_of_another_hit() {
    let bank = bank_of(
        [
            note(1, NINE, true),
            note(2, NINE, false),
            note(3, TEN, true),
        ]
        .map(|e| (e, 0.5))
        .into(),
    );
    let (first, second) = ((vec![0], vec![2]), (vec![], vec![1]));
    let around = |hits| live_neighbours(&bank, hits);
    assert_eq!(
        around(vec![first.clone(), second.clone()]),
        [(vec![], vec![2]), second]
    );
    assert_eq!(around(vec![first.clone()]), [first]);
}

/// `(id, retired)` of each note a search serves.
async fn found(f: &Fixture, args: Value) -> Vec<(i64, bool)> {
    let out = call(&f.app, "memory_search", args).await;
    (out["entries"].as_array().unwrap().iter())
        .map(|e| (e["id"].as_i64().unwrap(), e["superseded"] == json!(true)))
        .collect()
}

fn newest(f: &Fixture, text: &str) -> i64 {
    let bank = f.ready.bank.read().unwrap();
    let ids = bank.entries.iter().filter(|e| e.text == text).map(|e| e.id);
    ids.max().unwrap()
}

async fn store(f: &Fixture, text: &str) -> i64 {
    let out = call(&f.app, "memory_store", json!({"text": text})).await;
    assert_eq!(out["stored"], true, "{out}");
    newest(f, text)
}

async fn correct(f: &Fixture, id: i64, text: &str) -> i64 {
    let args = json!({"entry_id": id, "new_text": text});
    let out = call(&f.app, "memory_supersede", args).await;
    assert_eq!(out["superseded_count"], 1, "{out}");
    newest(f, text)
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_note_corrected_there_and_back_is_found_again() {
    let f = open("live-copy", "").await;
    let ask = || json!({"query": NINE, "top_k": 20});
    let first = store(&f, NINE).await;
    let ten = correct(&f, first, TEN).await;
    // One correction: the replaced note is still served, marked.
    assert_eq!(found(&f, ask()).await, [(ten, false), (first, true)]);

    let back = correct(&f, ten, NINE).await;
    assert_eq!(found(&f, ask()).await, [(back, false), (ten, true)]);
    // A filter the live note does not pass serves what it admits, marked.
    let only_agent = json!({"query": NINE, "sources": ["agent"]});
    assert_eq!(found(&f, only_agent).await, [(first, true)]);

    // Recall reads through the same search; it counts what it served.
    let reads = |id: i64| {
        let bank = f.ready.bank.read().unwrap();
        let e = bank.entries.iter().find(|e| e.id == id).unwrap();
        e.access_count.load(Ordering::Relaxed)
    };
    let before = (reads(first), reads(back));
    let out = call(&f.app, "memory_recall", json!({"query": NINE})).await;
    assert!(out.to_string().contains(NINE), "{out}");
    assert_eq!(reads(first), before.0);
    assert!(reads(back) > before.1);

    let f = f.reopen().await;
    assert_eq!(found(&f, ask()).await, [(back, false), (ten, true)]);
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_replaced_note_saved_again_is_found_again() {
    let f = open("live-copy-saved", "").await;
    let first = store(&f, NINE).await;
    let ten = correct(&f, first, TEN).await;
    let again = store(&f, NINE).await;
    assert_ne!(again, first);
    let mut got = found(&f, json!({"query": NINE, "top_k": 20})).await;
    got.sort();
    assert_eq!(got, [(ten, false), (again, false)]);
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_answer_names_the_live_neighbour_of_its_hits() {
    let yaml = "memory:\n  search:\n    contiguity_neighbors: 1\n";
    let f = open("live-copy-near", yaml).await;
    let session = |session, text| {
        let from = Who {
            session: Some(session),
            ..Who::default()
        };
        call_from(&f.app, "memory_store", json!({"text": text}), from)
    };
    // Two sessions, each with the note and then a hit; the first is replaced.
    session("one", NINE).await;
    let first = newest(&f, NINE);
    session("one", "quartz alpha").await;
    // The correction joins the first session, behind its hit.
    let ten = correct(&f, first, TEN).await;
    session("two", NINE).await;
    let again = newest(&f, NINE);
    session("two", "quartz beta").await;
    assert_ne!(first, again);
    let hits = [newest(&f, "quartz alpha"), newest(&f, "quartz beta")];
    let question = "quartz";
    let row = query_row(&f.ready, question);
    {
        let mut bank = f.ready.bank.write().unwrap();
        let dim = bank.dim;
        for i in 0..bank.entries.len() {
            let on = hits.contains(&bank.entries[i].id);
            let to = &mut bank.matrix[i * dim..(i + 1) * dim];
            match on {
                true => to.copy_from_slice(&row),
                false => to.fill(0.0),
            }
        }
    }
    let ask = json!({"query": question, "top_k": 2});
    assert_eq!(
        found(&f, ask).await,
        [hits[0], ten, again, hits[1]].map(|id| (id, false))
    );
}
