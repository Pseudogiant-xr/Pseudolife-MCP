//! A note's words are worked out once, and a search answers as if they were
//! worked out each time.

use super::*;
use crate::bank::Entry;
use crate::note_text::tests::SPLITS;
use crate::store::gate_tests::{Fixture, Who, call, open, try_call_as};
use sha2::{Digest, Sha256};
use std::cell::Cell;

/// Fixed sequences, so a failure repeats (splitmix64).
pub(super) struct Seeded(pub u64);

impl Seeded {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    }

    pub fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }

    /// Up to `most` words: repeats, mixed case, identifiers, numbers, stop
    /// words, time words and pieces that hold no word at all.
    pub fn text(&mut self, most: usize) -> String {
        const WORDS: &str = "deploy Deploy DEPLOY staging the The a IS are port \
             process_chunk_v2 Process_Chunk_V2 process_chunk processes v1.2.3 V1.2.3 v1.2 \
             3.14 8080 80 don't x_y xy x Zz zz_a zza a.b.c last when before \
             \u{663}\u{664} caf\u{e9} \u{2014} ... _";
        let words: Vec<&str> = WORDS.split(' ').collect();
        let n = self.below(most + 1);
        let mut out = String::new();
        for _ in 0..n {
            out.push_str(self.pick(&words));
            out.push_str(self.pick(&[" ", " ", " ", ", ", ". ", "\n", "/"]));
        }
        out
    }
}

/// The scorer as it was when each search split every note, with the
/// splitter it used: what [`bm25_score`] must equal bit for bit.
fn splitting_every_time(
    bank: &Bank,
    cand: &[usize],
    query: &str,
    k1: f64,
    b: f64,
    top_n: usize,
) -> Vec<(usize, f64)> {
    fn tokens(text: &str) -> Vec<String> {
        static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let re = RE.get_or_init(|| {
            regex::Regex::new(r"[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z0-9_]+)*|\d+(?:\.\d+)*").unwrap()
        });
        re.find_iter(text)
            .map(|m| m.as_str().to_ascii_lowercase())
            .filter(|t| !matches!(t.as_str(), "a" | "an" | "the" | "is" | "are"))
            .collect()
    }
    let docs: Vec<(usize, Vec<String>)> = cand
        .iter()
        .map(|&i| (i, tokens(&bank.entries[i].text)))
        .collect();
    let n = docs.len() as f64;
    if docs.is_empty() {
        return Vec::new();
    }
    let q = tokens(query);
    if q.is_empty() {
        return Vec::new();
    }
    let total: usize = docs.iter().map(|(_, t)| t.len()).sum();
    let avg = total as f64 / n;
    let mut df: HashMap<&str, usize> = HashMap::new();
    for (_, toks) in &docs {
        let uniq: HashSet<&str> = toks.iter().map(String::as_str).collect();
        for t in uniq {
            *df.entry(t).or_default() += 1;
        }
    }
    let mut scored: Vec<(usize, f64)> = Vec::new();
    for (idx, toks) in &docs {
        if toks.is_empty() {
            continue;
        }
        let mut tf: HashMap<&str, usize> = HashMap::new();
        for t in toks {
            *tf.entry(t.as_str()).or_default() += 1;
        }
        let norm = 1.0 - b
            + b * (if avg != 0.0 {
                toks.len() as f64 / avg
            } else {
                0.0
            });
        let mut s = 0.0;
        for qt in &q {
            let f = *tf.get(qt.as_str()).unwrap_or(&0) as f64;
            if f == 0.0 {
                continue;
            }
            let d = *df.get(qt.as_str()).unwrap_or(&0) as f64;
            if d == 0.0 {
                continue;
            }
            let idf = (1.0 + (n - d + 0.5) / (d + 0.5)).ln();
            if idf <= 0.0 {
                continue;
            }
            s += idf * (f * (k1 + 1.0)) / (f + k1 * norm);
        }
        if s > 0.0 {
            scored.push((*idx, s));
        }
    }
    scored.sort_by(|a, b| b.1.total_cmp(&a.1)); // stable
    scored.truncate(top_n);
    scored
}

fn bits(scored: Vec<(usize, f64)>) -> Vec<(usize, u64)> {
    scored.into_iter().map(|(i, s)| (i, s.to_bits())).collect()
}

fn bank_of(texts: impl IntoIterator<Item = String>) -> Bank {
    let entry = |(i, text): (usize, String)| Entry {
        id: i as i64 + 1,
        band: "flat".into(),
        text: text.into(),
        ts: i as f64,
        ..Default::default()
    };
    let entries: Vec<Entry> = texts.into_iter().enumerate().map(entry).collect();
    Bank {
        dim: 2,
        matrix: [1.0, 0.0].repeat(entries.len()),
        entries,
    }
}

/// Both word channels on, so a question with a time word scores twice.
fn asking(question: &str) -> Params {
    Params {
        bm25_enabled: true,
        timeline_enabled: true,
        count_access: false,
        ..fixture_params(question, 8)
    }
}

/// `bm25_score` is the only place that reads the kept words, so its equal
/// return makes the whole answer equal.
#[test]
fn scores_equal_those_of_splitting_every_note_bit_for_bit() {
    let mut r = Seeded(26);
    let (mut hits, mut ties, mut cut, mut wordless, mut longer) = (0, 0, 0, 0, 0);
    for round in 0..4000 {
        let size = r.pick(&[1, 2, 5, 40]);
        let mut texts: Vec<String> = Vec::new();
        for _ in 0..size {
            // Now and then the same text again, which scores the same.
            let again = !texts.is_empty() && r.below(5) == 0;
            texts.push(match again {
                true => texts[r.below(texts.len())].clone(),
                false => r.text(14),
            });
        }
        let bank = bank_of(texts);
        // Filters leave some notes out, which changes every word's weight.
        let kept = r.pick(&[1, 2, 10]);
        let cand: Vec<usize> = (0..size).filter(|_| r.below(kept + 1) > 0).collect();
        for _ in 0..3 {
            let most = r.pick(&[0, 3, 8, 60]);
            let question = r.text(most);
            let (k1, b) = (r.pick(&[1.5, 1.2, 0.0]), r.pick(&[0.75, 0.0, 1.0]));
            let top_n = r.pick(&[20, TIMELINE_TOP_N, 1]);
            let want = splitting_every_time(&bank, &cand, &question, k1, b, top_n);
            let got = bm25_score(&bank, &cand, &question, k1, b, top_n);
            hits += usize::from(!want.is_empty());
            ties += usize::from(want.windows(2).any(|w| w[0].1 == w[1].1));
            cut += usize::from(want.len() == top_n);
            longer += usize::from(bm25_tokens(&question).len() > 14);
            assert_eq!(bits(got), bits(want), "round {round}: {question:?}");
        }
        wordless += usize::from(cand.iter().any(|&i| bank.entries[i].text.word_total() == 0));
    }
    // The draw reached what it is for.
    for (what, times) in [
        ("a hit", hits),
        ("equal scores", ties),
        ("a full list", cut),
        ("a note without words", wordless),
        ("a question longer than the notes", longer),
    ] {
        assert!(times > 500, "{what}: {times}");
    }
}

#[test]
fn a_notes_words_are_worked_out_once_while_its_text_lives() {
    let texts = ["the deploy failed", "last deploy", "unrelated"];
    let mut bank = bank_of(texts.map(String::from));
    let before = SPLITS.with(Cell::get);
    let search = |bank: &Bank| {
        let p = asking("when did the last deploy fail");
        let r = rank(bank, &[0.0, 1.0], &p, None, &[], None);
        assert_eq!(r.params["timeline"]["fired"], json!(true));
        let hits: Vec<_> = (r.hits.iter())
            .map(|h| (h.entry(), h.score.to_bits()))
            .collect();
        (hits, SPLITS.with(Cell::get) - before)
    };
    let (first, splits) = search(&bank);
    assert_eq!(splits, 3, "both word channels of the first search");
    assert_eq!(search(&bank), (first, 3), "the next search");

    // Everything about a note but its text.
    let e = &mut bank.entries[0];
    e.access_count = 7.into();
    e.reinforcements += 1;
    e.last_logical_turn = Some(1);
    e.dream_state = Some("acknowledged".into());
    e.tags = vec![json!("t")];
    e.slots = vec![json!(["deploy", "state", "failed", "+"])];
    e.superseded_at = Some(1.0);
    e.superseded_by_text = Some("newer".into());
    e.episode_id = Some("ep".into());
    e.episode_title = Some("title".into());
    assert_eq!(search(&bank).1, 3, "after its other fields changed");
    // A note that left moves the others, words and all.
    bank.remove(0);
    let (hits, splits) = search(&bank);
    assert_eq!(splits, 3, "after another note left");
    assert_eq!(
        hits,
        search(&bank_of(texts[1..].iter().map(|t| t.to_string()))).0
    );

    // A new text is split again, that one alone.
    let before = SPLITS.with(Cell::get);
    bank.entries[1].text = "deploy, deploy".into();
    let (hits, _) = search(&bank);
    assert_eq!(SPLITS.with(Cell::get) - before, 1, "after a new text");
    assert_eq!(
        hits,
        search(&bank_of(
            ["last deploy", "deploy, deploy"].map(String::from)
        ))
        .0
    );
}

/// What a search over `bank` answers, but for each hit's `surprise`: a
/// stored row rounds that to a REAL.
fn answer(bank: &Bank, question: &str) -> Value {
    let mut trace = obj(json!({"tiers": [], "candidate_pool": {}, "final_topk": []}));
    let q: Vec<f32> = (0..bank.dim).map(|i| f32::from(i == 0)).collect();
    let mut r = rank_traced(
        bank,
        &q,
        &asking(question),
        None,
        &[],
        None,
        Some(&mut trace),
    );
    for c in r.comps.values_mut() {
        c.remove("surprise");
    }
    let hits: Vec<Value> = (r.hits.iter())
        .map(|h| {
            json!([
                bank.entries[h.entry().unwrap()].id,
                h.score.to_bits(),
                h.via
            ])
        })
        .collect();
    json!({"hits": hits, "comps": r.comps, "params": r.params, "trace": trace})
}

/// Compare what the daemon would answer now with what a freshly loaded bank
/// answers, and its word scores with those of splitting every note now: words
/// kept outside a bank could be stale in both. Returns how many answers used
/// a note's words.
async fn assert_answers_like_a_fresh_bank(f: &Fixture, after: &str) -> usize {
    let client = f.ready.storage.client();
    let dim = f.ready.bank.read().unwrap().dim;
    let (mut fresh, stale) = crate::bank::hydrate_config(client, &f.svc.config.memory, dim)
        .await
        .unwrap();
    assert!(stale.is_empty());
    let resident = f.ready.bank.read().unwrap();
    let ids = |b: &Bank| -> Vec<i64> { b.entries.iter().map(|e| e.id).collect() };
    assert_eq!(ids(&resident), ids(&fresh), "after {after}");
    // The vectors are not in question here, and their rounding may differ.
    fresh.matrix.copy_from_slice(&resident.matrix);
    let all: Vec<usize> = (0..resident.entries.len()).collect();
    let mut used = 0;
    for question in [
        "deploy staging port",
        "when was the last Process_Chunk_V2 before v1.2.3",
        "zz_a 8080 x",
    ] {
        let now = answer(&resident, question);
        used += usize::from(now["trace"]["bm25"]["raw_hits"].as_u64() > Some(0));
        assert_eq!(now, answer(&fresh, question), "{question:?} after {after}");
        let (n, k1, b) = (all.len(), 1.5, 0.75);
        assert_eq!(
            bits(bm25_score(&resident, &all, question, k1, b, n)),
            bits(splitting_every_time(&resident, &all, question, k1, b, n)),
            "{question:?} split again after {after}"
        );
    }
    used
}

/// Stores, corrections, consolidations, reinstatements, forgets, capacity
/// evictions, reinforcements and re-reads of the bank in a fixed random
/// order, through the tools a client calls.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn every_search_between_changes_answers_like_a_fresh_bank() {
    const ROOM: usize = 12;
    let f = open(
        "word-counts",
        "memory:\n  miras:\n    preset: custom\n    bands:\n      - name: flat\n        max_entries: 12\n",
    )
    .await;
    let sha = |s: &str| hex::encode(Sha256::digest(s.as_bytes()));
    // (id, text, source, when and by what it was replaced)
    type Held = (i64, String, String, Option<(f64, String)>);
    let held = || -> Vec<Held> {
        let bank = f.ready.bank.read().unwrap();
        let replaced = |e: &Entry| Some((e.superseded_at?, e.superseded_by_text.clone()?));
        (bank.entries.iter())
            .map(|e| (e.id, e.text.clone(), e.source.clone(), replaced(e)))
            .collect()
    };
    let mut r = Seeded(26);
    let mut done: HashMap<&str, usize> = HashMap::new();
    let mut used = 0;
    for step in 0..160 {
        let was = held();
        let live: Vec<i64> = (was.iter())
            .filter(|e| e.3.is_none())
            .map(|e| e.0)
            .collect();
        let retired: Vec<_> = was.iter().filter(|e| e.3.is_some()).collect();
        // No two texts are the same, so no store is refused as a repeat.
        let text = format!("{} step{step}", r.text(10));
        let kind = match r.below(10) {
            4 if !live.is_empty() => "correction",
            5 if live.len() > 2 => "consolidation",
            6 if !retired.is_empty() => "reinstatement",
            7 if was.len() > 4 => "forget",
            8 if !live.is_empty() => "reinforcement",
            9 => "re-read",
            _ if was.len() == ROOM => "eviction",
            _ => "store",
        };
        match kind {
            "store" | "eviction" => {
                let out = call(&f.app, "memory_store", json!({"text": text})).await;
                assert_eq!(out["stored"], true, "{out}");
            }
            "correction" => {
                let args = json!({"entry_id": r.pick(&live), "new_text": text});
                let out = call(&f.app, "memory_supersede", args).await;
                assert_eq!(out["superseded_count"], 1, "{out}");
            }
            "consolidation" => {
                let args = json!({"entry_ids": live[..2], "new_text": text});
                let out = call(&f.app, "memory_consolidate", args).await;
                assert_eq!(out["superseded_count"], 2, "{out}");
            }
            "reinstatement" => {
                let (id, text, source, replaced) = r.pick(&retired);
                let (at, by) = replaced.as_ref().unwrap();
                let args = json!({
                    "entry_id": id, "operation_id": uuid::Uuid::new_v4().to_string(),
                    "expected_text_sha256": sha(text), "expected_source_sha256": sha(source),
                    "expected_superseded_at": at, "expected_superseded_by_text_sha256": sha(by),
                    "evidence_packet_sha256": sha("evidence"), "reviewer_ids": ["reviewer"],
                    "reason": "word counts",
                });
                // Refused to a caller without a name of its own.
                let out = try_call_as("reviewer", &f.app, "memory_reinstate", args, Who::default())
                    .await
                    .unwrap();
                assert_eq!(out["action"], "reinstated", "{out}");
            }
            "forget" => {
                let args = json!({"scope": "memory", "text": was[r.below(was.len())].1});
                let out = call(&f.app, "memory_forget", args).await;
                assert_eq!(out["deleted_count"], 1, "{out}");
            }
            "reinforcement" => {
                let args = json!({"entry_id": r.pick(&live)});
                let out = call(&f.app, "memory_reinforce", args).await;
                assert_eq!(out["reinforced"], true, "{out}");
            }
            _ => {
                crate::txn::set_commit_outcome_unknown_for_test(true);
                f.svc.ensure_init().await.unwrap();
                assert!(
                    !crate::txn::commit_outcome_unknown(),
                    "the bank was not re-read"
                );
            }
        }
        let same = matches!(kind, "reinforcement" | "re-read");
        assert_eq!(held() == was, same, "{kind} at step {step}");
        *done.entry(kind).or_default() += 1;
        used += assert_answers_like_a_fresh_bank(&f, &format!("{kind} at step {step}")).await;
    }
    assert!(done.len() == 8 && done.values().all(|&n| n > 2), "{done:?}");
    assert!(used > 300, "only {used} answers used a note's words");
}
