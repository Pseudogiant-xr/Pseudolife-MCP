//! A note corrected there and back stands in the bank twice: a retired copy
//! and a live one with the same text. A search serves the live one.

use super::word_count_tests::Seeded;
use super::*;
use crate::bank::Entry;
use crate::store::gate_tests::{Fixture, call, open};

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

/// A search answers as if the retired copy of a live note were not there:
/// the same notes, order, scores and channels. Everything else retired keeps
/// its place.
#[test]
fn a_search_answers_as_if_the_retired_copy_were_not_there() {
    let mut r = Seeded(334);
    let (mut with_copy, mut without, mut kept_retired, mut filtered) = (0, 0, 0, 0);
    for round in 0..1000 {
        let size = r.pick(&[2, 5, 12, 30]);
        // Few texts, so copies are common; a text has one vector.
        let mut texts: Vec<(String, f32)> = Vec::new();
        for i in 0..1 + r.below(size) {
            texts.push((format!("{} n{i}", r.text(6)), r.below(100) as f32 / 100.0));
        }
        let rows: Vec<(i64, usize, bool, &str, &str)> = (0..size)
            .map(|i| {
                (
                    i as i64 + 1,
                    r.below(texts.len()),
                    r.below(2) == 0,
                    r.pick(&["agent", "correction", "digest", "assistant"]),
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

        let admitted = |row: &(i64, usize, bool, &str, &str)| {
            only.as_ref().is_none_or(|s| s.contains(row.3))
                && bands.as_ref().is_none_or(|b| b.contains(row.4))
        };
        let steps_back = |row: &(i64, usize, bool, &str, &str)| {
            let twin = |o: &&(i64, usize, bool, &str, &str)| !o.2 && o.1 == row.1;
            let any = row.2 && rows.iter().any(|o| twin(&o));
            let one = row.2 && rows.iter().any(|o| twin(&o) && admitted(o));
            (one && admitted(row), any && !one && admitted(row))
        };
        let bank = |leave_out: bool| {
            let entries = (rows.iter())
                .filter(|row| !(leave_out && steps_back(row).0))
                .map(|&(id, text, retired, source, band)| {
                    let mut e = note(id, &texts[text].0, retired);
                    e.source = source.into();
                    e.band = band.into();
                    if id % 3 == 0 {
                        e.slots = vec![json!(["deploy", "port", "staging", "+"])];
                    }
                    (e, texts[text].1)
                })
                .collect();
            bank_of(entries)
        };
        let got = served(&bank(false), &p);
        assert_eq!(got, served(&bank(true), &p), "round {round}");
        let row = |id: i64| &rows[id as usize - 1];
        kept_retired += got.iter().filter(|s| row(s.0).2).count();
        filtered += got.iter().filter(|s| steps_back(row(s.0)).1).count();
        match rows.iter().any(|row| steps_back(row).0) {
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
