//! GET /api/search ranking over the resident bank (spec S1-S19):
//! `ContinuumMemorySystem.retrieve` (`memory/cms.py:740-1760`).

#[cfg(test)]
use crate::bank::DIM;
use crate::bank::{Bank, Entry};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::Ordering;

pub const ROUTE_TOP_K: i64 = 12; // web/routes.py:358
const ASSISTANT_MULT: f64 = 0.85; // cms.py:813
const SUPERSEDED_MULT: f64 = 0.55; // cms.py:825
const RRF_K: f64 = 60.0; // cms.py:866
const TIMELINE_TOP_N: usize = 6; // cms.py:1325
const TIMELINE_WEIGHT: f64 = 0.3; // cms.py:1326

/// `memory.bm25` (`BM25Config`, utils/config.py:188-204).
#[derive(Clone, Copy)]
pub struct Bm25Knobs {
    pub k1: f64,
    pub b: f64,
    pub weight: f64,
    pub top_n: usize,
    pub min_norm: f64,
}

/// `memory.reranker` (`RerankerConfig`, utils/config.py:208-252).
#[derive(Clone)]
pub struct RerankKnobs {
    pub top_n: i64,
    pub fusion_weight: f64,
    pub skip_margin: f64,
    pub model_name: String,
}

/// The cross-encoder as `retrieve` sees it: `None` scores mean the call
/// failed or the model is unavailable (`reranker.py:rerank` returns `[]`).
pub trait CrossEncoder {
    /// `is_available()`: false once a load has failed.
    fn available(&self) -> bool;
    fn scores(&self, query: &str, texts: &[&str]) -> Vec<f64>;
}

pub struct Params {
    pub query: String,
    pub k: usize,
    pub sources: Option<HashSet<String>>,
    pub tags: Option<HashSet<String>>,
    pub episodes: Option<HashSet<String>>,
    pub min_score: Option<f64>,
    /// `memory.search.min_score`: the floor when no explicit one is given.
    pub default_floor: f64,
    /// BM25 knobs (scorer parameters); `bm25_enabled` says whether the
    /// channel runs. The timeline channel reuses k1 and b either way.
    pub bm25: Bm25Knobs,
    pub bm25_enabled: bool,
    /// `memory.hide_superseded`.
    pub hide_superseded: bool,
    /// Band-name filter (validated by the caller); None searches all.
    pub bands: Option<HashSet<String>>,
    /// The preset's band names in depth order.
    pub band_order: Vec<String>,
    pub disable_recency_boost: bool,
    pub recency_boost_enabled: bool,
    pub recency_base_half_life_s: f64,
    pub pool_multiplier: i64,
    pub fusion_rrf: bool,
    pub fusion_name: String,
    pub timeline_enabled: bool,
    /// The rerank tribool resolved against config.
    pub rerank_enabled: bool,
    pub rerank: RerankKnobs,
    /// False for the warmup probe (S17): no access accrual.
    pub count_access: bool,
    /// Wall clock for recency (`time.time()`).
    pub now: f64,
    /// `params.filters` as the caller passed them (S8b): band and source
    /// lists in caller order, episodes sorted, tags normalised.
    pub filters_json: Value,
}

/// A reference chunk the pool may serve (`reference.retrieve`): the row and
/// its similarity (`max(0, 1 - distance)`).
pub struct RefHit {
    pub nearest: crate::documents::Nearest,
    pub score: f64,
}

/// What a served hit is: a resident entry (its index in the bank) or a
/// reference chunk (its index in the `refs` passed to [`rank`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Item {
    Entry(usize),
    Reference(usize),
}

/// One served hit: what it is, score, channel marker and the fusion inputs
/// logged with the retrieval event (S8a).
pub struct Hit {
    pub item: Item,
    pub score: f64,
    pub via: Option<&'static str>,
}

impl Hit {
    /// The bank index of an entry hit; `None` for a reference chunk.
    pub fn entry(&self) -> Option<usize> {
        match self.item {
            Item::Entry(i) => Some(i),
            Item::Reference(_) => None,
        }
    }
}

pub struct Ranked {
    pub hits: Vec<Hit>,
    /// Per served text, the components dict (cms.py `comps`).
    pub comps: HashMap<String, Map<String, Value>>,
    /// `RetrievalResult.params` (S8b), without `contiguity_neighbors`.
    pub params: Value,
}

/// Superseded digests never surface (cms.py:899-904, 1913).
fn not_superseded_digest(e: &Entry) -> bool {
    !(e.source == "digest" && e.superseded_at.is_some())
}

/// Each retired note of `pool` whose exact text a live note of `pool` also
/// has, with that live note. Every reader here serves a text once, and the
/// retired copy is usually the older row, so the live one takes its place.
fn live_copies(bank: &Bank, pool: &[usize]) -> HashMap<usize, usize> {
    // By length first, so few texts are compared whole.
    let key = |i: usize| (bank.entries[i].text.len(), bank.entries[i].text.as_str());
    let (retired, live): (Vec<usize>, Vec<usize>) =
        (pool.iter()).partition(|&&i| bank.entries[i].superseded_at.is_some());
    let mut waiting: BTreeMap<(usize, &str), Vec<usize>> = BTreeMap::new();
    for i in retired {
        waiting.entry(key(i)).or_default().push(i);
    }
    let mut out = HashMap::new();
    for i in live {
        let copies = waiting.remove(&key(i)).unwrap_or_default();
        out.extend(copies.into_iter().map(|copy| (copy, i)));
    }
    out
}

/// `_recency_weight` (cms.py:2878).
fn recency_weight(now: f64, ts: f64, half_life: f64) -> f64 {
    let age = (now - ts).max(0.0);
    2f64.powf(-age / half_life)
}

fn cosine(bank: &Bank, idx: usize, q: &[f32]) -> f32 {
    bank.matrix[idx * bank.dim..(idx + 1) * bank.dim]
        .iter()
        .zip(q)
        .map(|(a, b)| a * b)
        .sum::<f32>()
}

/// `torch.topk` over a candidate list: descending by score, ties keep the
/// list order (torch makes no promise there; ties are free).
fn top_k(mut cand: Vec<(usize, f32)>, k: usize) -> Vec<(usize, f32)> {
    cand.sort_by(|a, b| b.1.total_cmp(&a.1));
    cand.truncate(k);
    cand
}

/// `retrieve` over the resident bank plus `refs`, the reference pool's rows
/// already read (`ref_k` is `memory.ref_top_k`; `None`, a YAML null, caps
/// nothing).
pub fn rank(
    bank: &Bank,
    q: &[f32],
    p: &Params,
    ce: Option<&dyn CrossEncoder>,
    refs: &[RefHit],
    ref_k: Option<i64>,
) -> Ranked {
    rank_traced(bank, q, p, ce, refs, ref_k, None)
}

/// `text[:n] + ("…" if len(text) > n else "")`, the trace's previews.
fn preview(text: &str, n: usize) -> String {
    let mut out: String = text.chars().take(n).collect();
    if text.chars().nth(n).is_some() {
        out.push('…');
    }
    out
}

/// A float as `json.dumps` writes it, `Infinity` included (an overflowing
/// literal, which `pyjson::dumps` renders as Python does).
fn py_float(x: f64) -> Value {
    if x.is_finite() {
        json!(x)
    } else {
        serde_json::from_str(if x > 0.0 { "1e400" } else { "-1e400" }).expect("number literal")
    }
}

/// `repr(sorted(xs))` of a filter set, as the trace's drop reasons print it.
fn sorted_repr(xs: &HashSet<String>) -> String {
    let mut v: Vec<&String> = xs.iter().collect();
    v.sort();
    crate::pyjson::py_str(&json!(v))
}

/// [`rank`] with `cms.retrieve_with_trace`'s instrumentation: when `trace`
/// is given (the skeleton `service.trace` builds), it records each tier's
/// candidates with why each was kept or dropped, the slot, BM25, timeline,
/// reference and reranker channels, the candidate pool and the final
/// top-k. The ranking itself is unchanged: the trace is additive.
pub fn rank_traced(
    bank: &Bank,
    q: &[f32],
    p: &Params,
    ce: Option<&dyn CrossEncoder>,
    refs: &[RefHit],
    ref_k: Option<i64>,
    mut trace: Option<&mut Map<String, Value>>,
) -> Ranked {
    let explicit_floor = p.min_score.is_some();
    let floor = p.min_score.unwrap_or(p.default_floor);
    let k = p.k;
    let pool_mult = p.pool_multiplier.max(1) as usize;
    let pool_k = k.saturating_mul(pool_mult);
    let rerank_before_cut = pool_mult > 1 && p.rerank_enabled;
    let n = p.band_order.len();

    let keep =
        |e: &Entry| not_superseded_digest(e) && !(p.hide_superseded && e.superseded_at.is_some());
    let meta_ok = |e: &Entry| {
        p.sources.as_ref().is_none_or(|s| s.contains(&e.source))
            && p.episodes
                .as_ref()
                .is_none_or(|s| e.episode_id.as_ref().is_some_and(|x| s.contains(x)))
            && p.tags.as_ref().is_none_or(|t| {
                e.tags
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|x| t.contains(x))
            })
    };
    let dense_eligible = |e: &Entry| keep(e) && meta_ok(e);
    let dense_filter_active =
        p.hide_superseded || p.sources.is_some() || p.episodes.is_some() || p.tags.is_some();
    let band_ok = |name: &str| p.bands.as_ref().is_none_or(|b| b.contains(name));

    // Resident entries per band in hydration (id) order: the band walk.
    let mut by_band: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, e) in bank.entries.iter().enumerate() {
        if let Some(d) = p.band_order.iter().position(|b| *b == e.band) {
            by_band[d].push(i);
        }
    }

    // Where a channel finds a retired copy it serves the live note, if the
    // caller's filters admit that one. The candidate pools keep both, as they
    // always have, so no other note's score or place changes.
    let admitted: Vec<usize> = (by_band.iter().zip(&p.band_order))
        .filter(|(_, name)| band_ok(name))
        .flat_map(|(members, _)| members)
        .copied()
        .filter(|&i| meta_ok(&bank.entries[i]))
        .collect();
    let live = live_copies(bank, &admitted);
    let served_as = |i: usize| live.get(&i).copied().unwrap_or(i);

    // (idx, score, surprise) in insertion order, as `neural`.
    let mut neural: Vec<(usize, f64)> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut comps: HashMap<String, Map<String, Value>> = HashMap::new();
    let mut dense_rank_src: Vec<(&str, f64)> = Vec::new();
    let mut slot_rank: Vec<&str> = Vec::new();
    let mut bm25_rank: Vec<&str> = Vec::new();
    let mut timeline_rank: Vec<&str> = Vec::new();
    let mut via_map: HashMap<&str, &'static str> = HashMap::new();
    let mut pool_size = 0usize;
    // `hit_band_names` (cms.py:1096-1366): bands with a pool candidate.
    let mut hit_bands: HashSet<&str> = HashSet::new();

    // ── Pool 1: dense, per band, recency-weighted by depth ──
    for (depth, members) in by_band.iter().enumerate() {
        let name = p.band_order[depth].as_str();
        if !band_ok(name) {
            if let Some(t) = trace.as_deref_mut() {
                push_tier(
                    t,
                    json!({
                        "name": name, "depth": depth, "filtered_out": true,
                        "entry_count": members.len(), "eligible_count": 0,
                        "excluded_count": members.len(), "candidates": [],
                    }),
                );
            }
            continue;
        }
        let (boost, half_life) = if n == 1 || p.disable_recency_boost || !p.recency_boost_enabled {
            (0.0, f64::INFINITY)
        } else {
            let frac = depth as f64 / (n - 1) as f64;
            (
                0.4 * (1.0 - frac),
                p.recency_base_half_life_s * 2f64.powi(depth as i32),
            )
        };
        let cand: Vec<(usize, f32)> = members
            .iter()
            .copied()
            .filter(|&i| !dense_filter_active || dense_eligible(&bank.entries[i]))
            .map(|i| (i, cosine(bank, i, q)))
            .collect();
        let got = top_k(cand, pool_k);
        pool_size = pool_size.max(got.len());
        let mut tier: Option<Vec<Value>> = None;
        if trace.is_some() {
            let eligible = if dense_filter_active {
                members
                    .iter()
                    .filter(|&&i| dense_eligible(&bank.entries[i]))
                    .count()
            } else {
                members.len()
            };
            if let Some(t) = trace.as_deref_mut() {
                push_tier(
                    t,
                    json!({
                        "name": name, "depth": depth, "filtered_out": false,
                        "boost": round4(boost), "half_life_s": py_float(half_life),
                        "entry_count": members.len(), "eligible_count": eligible,
                        "excluded_count": members.len() - eligible, "candidates": [],
                    }),
                );
            }
            tier = Some(Vec::new());
        }
        for (idx, cos) in got {
            let idx = served_as(idx);
            let e = &bank.entries[idx];
            let mut cand = tier.as_ref().map(|_| {
                obj(json!({
                    "text_preview": preview(&e.text, 80), "source": e.source,
                    "raw_score": round4(cos as f64), "superseded": e.superseded_at.is_some(),
                    "kept": false, "drop_reason": null,
                }))
            });
            // Why an entry is dropped, in Python's order of checks.
            let dropped = if seen.contains(e.text.as_str()) {
                Some("duplicate".to_string())
            } else if !keep(e) {
                Some("superseded".to_string())
            } else if p.sources.as_ref().is_some_and(|s| !s.contains(&e.source)) {
                Some(format!(
                    "source≠{}",
                    sorted_repr(p.sources.as_ref().unwrap())
                ))
            } else if p
                .episodes
                .as_ref()
                .is_some_and(|s| !e.episode_id.as_ref().is_some_and(|x| s.contains(x)))
            {
                Some(format!(
                    "episode∉{}",
                    sorted_repr(p.episodes.as_ref().unwrap())
                ))
            } else if !meta_ok(e) {
                Some(format!("tags∩{}=∅", sorted_repr(p.tags.as_ref().unwrap())))
            } else {
                None
            };
            if let Some(reason) = dropped {
                if let (Some(c), Some(list)) = (cand.as_mut(), tier.as_mut()) {
                    c.insert("drop_reason".into(), json!(reason));
                    list.push(Value::Object(std::mem::take(c)));
                }
                continue;
            }
            let score = cos as f64;
            let src = if e.source == "assistant" {
                ASSISTANT_MULT
            } else {
                1.0
            };
            let sup = if e.superseded_at.is_some() {
                SUPERSEDED_MULT
            } else {
                1.0
            };
            let (recency, relevance) = if boost > 0.0 {
                let r = recency_weight(p.now, e.ts, half_life);
                if let Some(c) = cand.as_mut() {
                    c.insert("recency".into(), json!(round4(r)));
                }
                (r, score * (1.0 + boost * r))
            } else {
                (0.0, score)
            };
            if let Some(c) = cand.as_mut() {
                c.insert("source_mult".into(), json!(src));
                c.insert("supersession_mult".into(), json!(sup));
                c.insert("relevance".into(), json!(round4(relevance)));
                c.insert(
                    "adjusted_score".into(),
                    json!(round4(relevance * src * sup)),
                );
                if relevance >= floor {
                    c.insert("kept".into(), json!(true));
                } else if !crate::mutants::active("trace-no-relevance-drop") {
                    c.insert(
                        "drop_reason".into(),
                        json!(format!("relevance<{}", crate::pyjson::float_repr(floor))),
                    );
                }
            }
            if let (Some(c), Some(list)) = (cand, tier.as_mut()) {
                list.push(Value::Object(c));
            }
            if relevance >= floor {
                neural.push((idx, relevance * src * sup));
                dense_rank_src.push((&e.text, relevance));
                seen.insert(&e.text);
                hit_bands.insert(name);
                comps.insert(
                    e.text.clone(),
                    obj(json!({
                        "channel": "dense", "dense": score, "recency": recency,
                        "recency_boost": boost, "source_mult": src,
                        "supersession_mult": sup,
                        // `float(surprise)`: the entry's double (what a store
                        // computed, or the REAL text a hydration parsed), not its
                        // f32 rounding. The harness tolerates per-side surprise
                        // noise, so the unit test
                        // `a_served_components_surprise_is_the_entry_value_not_its_f32`
                        // is this line's guard.
                        "surprise": e.surprise_value,
                        "band": e.band, "band_depth": depth,
                    })),
                );
            }
        }
        if let (Some(list), Some(t)) = (tier, trace.as_deref_mut()) {
            set_last_tier_candidates(t, list);
        }
    }

    // Retired copies found by their own slots. The same words can be about
    // something else in the live note, so its slots do not speak for that one:
    // the copy is served, marked, only if no channel finds the live note.
    let mut held: Vec<(usize, f64)> = Vec::new();

    // ── Pool 1.5: slot channel (cms.py:1133-1160, 1851-1951) ──
    let qtok = content_tokens(&p.query);
    if !p.query.is_empty() && !qtok.is_empty() {
        let mut slot_trace: Option<Vec<Value>> = trace.as_ref().map(|_| Vec::new());
        let mut slot_hits: Vec<(usize, f64)> = Vec::new();
        for members in &by_band {
            for &idx in members {
                let e = &bank.entries[idx];
                if e.slots.is_empty() || seen.contains(e.text.as_str()) {
                    continue;
                }
                if !not_superseded_digest(e) || !band_ok(&e.band) || !meta_ok(e) {
                    continue;
                }
                let stok = slot_tokens(e);
                if stok.is_empty() {
                    continue;
                }
                let overlap = qtok.intersection(&stok).count();
                if overlap == 0 {
                    continue;
                }
                let conf = overlap as f64 / stok.len().max(1) as f64;
                let mut score = (0.55 + 0.35 * conf).min(0.95);
                if e.superseded_at.is_some() {
                    score *= SUPERSEDED_MULT;
                }
                match live.contains_key(&idx) {
                    true => held.push((idx, score)),
                    false => slot_hits.push((idx, score)),
                }
                if let Some(list) = slot_trace.as_mut() {
                    let mut tokens: Vec<&String> = qtok.intersection(&stok).collect();
                    tokens.sort();
                    list.push(json!({
                        "text_preview": e.text.chars().take(80).collect::<String>(),
                        "source": e.source, "overlap_tokens": tokens,
                        "score": round4(score), "superseded": e.superseded_at.is_some(),
                    }));
                }
            }
        }
        if let (Some(list), Some(t)) = (slot_trace, trace.as_deref_mut()) {
            t.insert("slot_pool".into(), Value::Array(list));
        }
        slot_hits.sort_by(|a, b| b.1.total_cmp(&a.1));
        slot_hits.truncate(k);
        for (idx, score) in slot_hits {
            if explicit_floor && score < floor {
                continue;
            }
            let e = &bank.entries[idx];
            neural.push((idx, score));
            slot_rank.push(&e.text);
            seen.insert(&e.text);
            if !e.band.is_empty() {
                hit_bands.insert(&e.band);
            }
            comps.insert(
                e.text.clone(),
                obj(json!({"channel": "slot", "slot": score, "surprise": 0.0, "band": e.band})),
            );
        }
    }

    // ── Pools 1.75 / 1.9: BM25 and timeline over one lexical candidate pool ──
    let timeline_fired = p.timeline_enabled && !p.query.is_empty() && has_temporal_cue(&p.query);
    let mut candidates: Vec<usize> = Vec::new();
    if !p.query.is_empty() && (p.bm25_enabled || timeline_fired) {
        for (depth, members) in by_band.iter().enumerate() {
            if !band_ok(&p.band_order[depth]) {
                continue;
            }
            candidates.extend(
                members
                    .iter()
                    .copied()
                    .filter(|&i| dense_eligible(&bank.entries[i])),
            );
        }
    }
    if p.bm25_enabled
        && !p.query.is_empty()
        && candidates.is_empty()
        && let Some(t) = trace.as_deref_mut()
    {
        t.insert(
            "bm25".into(),
            json!({"fired": false, "reason": "no_candidates_after_filters"}),
        );
    }
    if p.bm25_enabled && !p.query.is_empty() && !candidates.is_empty() {
        let knobs = p.bm25;
        let raw = bm25_score(bank, &candidates, &p.query, knobs.k1, knobs.b, knobs.top_n);
        let raw_trace: Option<Vec<(usize, f64)>> = trace.as_ref().map(|_| raw.clone());
        let norm = normalize_scores(raw);
        let mut injected_trace: Vec<Value> = Vec::new();
        let mut lookup: HashMap<&str, f64> = HashMap::new();
        for &(i, s) in &norm {
            if s >= knobs.min_norm {
                lookup.insert(bank.entries[i].text.as_str(), s);
                bm25_rank.push(bank.entries[i].text.as_str());
            }
        }
        for (idx, score) in neural.iter_mut() {
            let text = bank.entries[*idx].text.as_str();
            let boost = *lookup.get(text).unwrap_or(&0.0);
            if boost > 0.0 && !p.fusion_rrf {
                *score += knobs.weight * boost;
            }
            if let Some(c) = comps.get_mut(text) {
                c.insert("bm25".into(), json!(boost));
            }
        }
        for (i, s) in norm {
            let i = served_as(i);
            let e = &bank.entries[i];
            if seen.contains(e.text.as_str()) || s < knobs.min_norm {
                continue;
            }
            let injected = knobs.weight * s;
            if explicit_floor && injected < floor {
                continue;
            }
            neural.push((i, injected));
            seen.insert(&e.text);
            if !e.band.is_empty() {
                hit_bands.insert(&e.band);
            }
            comps.insert(
                e.text.clone(),
                obj(json!({"channel": "bm25", "bm25": s, "surprise": 0.0, "band": e.band})),
            );
            if trace.is_some() {
                injected_trace.push(json!({
                    "text_preview": preview(&e.text, 80),
                    "normalized_score": round4(s), "injected_score": round4(injected),
                }));
            }
        }
        if let (Some(raw), Some(t)) = (raw_trace, trace.as_deref_mut()) {
            let norm_again = normalize_scores(raw.clone());
            let hits: Vec<Value> = raw
                .iter()
                .zip(&norm_again)
                .map(|(&(i, r), &(_, nrm))| {
                    json!({"text_preview": preview(&bank.entries[i].text, 80),
                           "raw_bm25": round4(r), "normalized": round4(nrm)})
                })
                .collect();
            t.insert(
                "bm25".into(),
                json!({
                    "fired": true, "k1": knobs.k1, "b": knobs.b, "weight": knobs.weight,
                    "min_score": knobs.min_norm, "candidates_scored": candidates.len(),
                    "raw_hits": raw.len(), "hits": hits, "injected": injected_trace,
                }),
            );
        }
    }
    if trace.is_some() && p.timeline_enabled && !p.query.is_empty() {
        let fired_and_fed = timeline_fired && !candidates.is_empty();
        if !fired_and_fed && let Some(t) = trace.as_deref_mut() {
            let reason = if !timeline_fired {
                "no_temporal_cue"
            } else {
                "no_candidates_after_filters"
            };
            t.insert("timeline".into(), json!({"fired": false, "reason": reason}));
        }
    }
    if timeline_fired && !candidates.is_empty() {
        let mut injected_n = 0usize;
        let norm = normalize_scores(bm25_score(
            bank,
            &candidates,
            &p.query,
            p.bm25.k1,
            p.bm25.b,
            TIMELINE_TOP_N,
        ));
        for (i, s) in norm {
            let i = served_as(i);
            let e = &bank.entries[i];
            if seen.contains(e.text.as_str()) || s <= 0.0 {
                continue;
            }
            let injected = TIMELINE_WEIGHT * s;
            if explicit_floor && injected < floor {
                continue;
            }
            neural.push((i, injected));
            seen.insert(&e.text);
            comps.insert(
                e.text.clone(),
                obj(json!({"channel": "timeline", "bm25": s, "surprise": 0.0, "band": e.band})),
            );
            via_map.insert(&e.text, "timeline");
            timeline_rank.push(&e.text);
            if !e.band.is_empty() {
                hit_bands.insert(&e.band);
            }
            injected_n += 1;
        }
        if let Some(t) = trace.as_deref_mut() {
            t.insert(
                "timeline".into(),
                json!({"fired": true, "injected": injected_n}),
            );
        }
    }

    held.sort_by(|a, b| b.1.total_cmp(&a.1));
    held.truncate(k);
    for (idx, score) in held {
        let e = &bank.entries[idx];
        if (explicit_floor && score < floor) || !seen.insert(&e.text) {
            continue;
        }
        neural.push((idx, score));
        slot_rank.push(&e.text);
        if !e.band.is_empty() {
            hit_bands.insert(&e.band);
        }
        comps.insert(
            e.text.clone(),
            obj(json!({"channel": "slot", "slot": score, "surprise": 0.0, "band": e.band})),
        );
    }

    if p.fusion_rrf && !crate::mutants::active("search-rrf-off") {
        // Stable sort of the dense list by relevance, then 1/(60 + rank).
        let mut dense_sorted = dense_rank_src.clone();
        dense_sorted.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut fused: HashMap<&str, f64> = HashMap::new();
        let dense_texts: Vec<&str> = dense_sorted.iter().map(|(t, _)| *t).collect();
        for order in [&dense_texts, &slot_rank, &bm25_rank, &timeline_rank] {
            for (rank0, text) in order.iter().enumerate() {
                *fused.entry(text).or_insert(0.0) += 1.0 / (RRF_K + rank0 as f64 + 1.0);
            }
        }
        for (idx, score) in neural.iter_mut() {
            let e = &bank.entries[*idx];
            let src = if e.source == "assistant" {
                ASSISTANT_MULT
            } else {
                1.0
            };
            let sup = if e.superseded_at.is_some() {
                SUPERSEDED_MULT
            } else {
                1.0
            };
            *score = fused.get(e.text.as_str()).copied().unwrap_or(0.0) * src * sup;
        }
    }

    // The per-band instrumentation `memory_stats` serves (cms.py:1430-1437).
    if p.count_access {
        crate::read::stats::record_query(hit_bands.iter().copied());
    }

    // Stable sort: ties keep the insertion order (band walk, slot, BM25, timeline).
    neural.sort_by(|a, b| b.1.total_cmp(&a.1));
    if !rerank_before_cut {
        neural.truncate(k);
    }

    // ── Pool 2: reference documents (cms.py:1440-1464), kept apart so they
    // never displace a memory: a text already seen is skipped, and so is a
    // chunk under the floor; then `ref_pool[:ref_k]`. ──
    let mut ref_pool: Vec<(usize, f64)> = Vec::new();
    for (i, r) in refs.iter().enumerate() {
        let text = r.nearest.text.as_str();
        let dup = seen.contains(text) && !crate::mutants::active("search-reference-no-dedup");
        // `score >= MIN_SCORE` keeps a chunk, so a NaN floor keeps none.
        let kept = r.score.partial_cmp(&floor).is_some_and(|o| o.is_ge());
        let low = !kept && !crate::mutants::active("search-reference-no-floor");
        if dup || low {
            continue;
        }
        ref_pool.push((i, r.score));
        seen.insert(text);
        comps.insert(
            r.nearest.text.clone(),
            obj(
                json!({"channel": "reference", "dense": r.score, "surprise": 0.0,
                       "band": "reference"}),
            ),
        );
    }
    ref_pool.truncate(py_slice_stop(ref_pool.len(), ref_k));
    if let Some(t) = trace.as_deref_mut() {
        let pool: Vec<Value> = ref_pool
            .iter()
            .map(|&(i, s)| {
                json!({"text_preview": preview(&refs[i].nearest.text, 80), "score": round4(s)})
            })
            .collect();
        t.insert("reference_pool".into(), Value::Array(pool));
    }
    let text_of = |item: Item| -> &str {
        match item {
            Item::Entry(i) => bank.entries[i].text.as_str(),
            Item::Reference(i) => refs[i].nearest.text.as_str(),
        }
    };
    let mut combined: Vec<(Item, f64)> = neural
        .into_iter()
        .map(|(i, s)| (Item::Entry(i), s))
        .chain(ref_pool.iter().map(|&(i, s)| (Item::Reference(i), s)))
        .collect();

    // ── Pool 3: cross-encoder rerank (cms.py:1466-1600) ──
    let top_n = p.rerank.top_n;
    let mut rerank_log = obj(json!({
        "enabled": p.rerank_enabled, "fired": false, "skip_reason": null,
        "top_n": top_n, "candidate_count": combined.len(), "scored_candidates": 0,
        "scoring_policy": "complete_pool_or_skip",
    }));
    let ce_ready = ce.filter(|c| c.available());
    if p.rerank_enabled
        && let Some(ce) = ce_ready
        && !p.query.is_empty()
        && !combined.is_empty()
        && combined.len() as i64 <= top_n
    {
        let texts: Vec<&str> = combined.iter().map(|(i, _)| text_of(*i)).collect();
        let orig: Vec<f64> = combined.iter().map(|(_, s)| *s).collect();
        rerank_log.insert("top_n".into(), json!(top_n));
        rerank_log.insert("skip_margin".into(), json!(p.rerank.skip_margin));
        rerank_log.insert("fusion_weight".into(), json!(p.rerank.fusion_weight));
        rerank_log.insert("model".into(), json!(p.rerank.model_name));
        let mut skip_for_margin = false;
        if p.rerank.skip_margin > 0.0 {
            let mut sorted = orig.clone();
            sorted.sort_by(|a, b| b.total_cmp(a));
            let margin = if sorted.len() >= 2 {
                sorted[0] - sorted[1]
            } else {
                f64::INFINITY
            };
            skip_for_margin = margin >= p.rerank.skip_margin;
            rerank_log.insert(
                "margin".into(),
                if margin.is_finite() {
                    json!(margin)
                } else {
                    Value::Null
                },
            );
        }
        let scores = if skip_for_margin {
            rerank_log.insert("skip_reason".into(), json!("unambiguous_margin"));
            if let Some(t) = trace.as_deref_mut() {
                let mut sorted = orig.clone();
                sorted.sort_by(|a, b| b.total_cmp(a));
                let margin = if sorted.len() >= 2 {
                    sorted[0] - sorted[1]
                } else {
                    f64::INFINITY
                };
                t.insert(
                    "reranker".into(),
                    json!({
                        "fired": false, "reason": "unambiguous_margin",
                        "margin": if margin.is_infinite() { Value::Null } else { json!(round4(margin)) },
                        "skip_margin": p.rerank.skip_margin,
                    }),
                );
            }
            Vec::new()
        } else {
            ce.scores(&p.query, &texts)
        };
        for (i, t) in texts.iter().enumerate() {
            if let Some(c) = comps.get_mut(*t) {
                c.insert("ce".into(), scores.get(i).map_or(Value::Null, |s| json!(s)));
            }
        }
        if !scores.is_empty() {
            rerank_log.insert("fired".into(), json!(true));
            rerank_log.insert("scored_candidates".into(), json!(scores.len()));
            let w = if crate::mutants::active("search-rerank-unfused") {
                1.0
            } else {
                p.rerank.fusion_weight
            };
            let fused = crate::read::rerank::fuse(w, &orig, &scores);
            if let Some(t) = trace.as_deref_mut() {
                let candidates: Vec<Value> = texts
                    .iter()
                    .zip(&orig)
                    .zip(&scores)
                    .zip(&fused)
                    .map(|(((text, o), c), f)| {
                        json!({"text_preview": preview(text, 80), "original_score": round4(*o),
                               "ce_score": round4(*c), "fused_score": round4(*f)})
                    })
                    .collect();
                t.insert(
                    "reranker".into(),
                    json!({
                        "fired": true, "model": p.rerank.model_name, "top_n": top_n,
                        "fusion_weight": p.rerank.fusion_weight, "candidates": candidates,
                    }),
                );
            }
            let mut reranked: Vec<(Item, f64)> = combined
                .iter()
                .zip(fused)
                .map(|(&(i, _), f)| (i, f))
                .collect();
            reranked.sort_by(|a, b| b.1.total_cmp(&a.1));
            combined = reranked;
        } else if !skip_for_margin {
            rerank_log.insert("skip_reason".into(), json!("rerank_failed_or_unavailable"));
            if let Some(t) = trace.as_deref_mut() {
                t.insert(
                    "reranker".into(),
                    json!({"fired": false, "reason": "rerank_failed_or_unavailable"}),
                );
            }
        }
    } else if p.rerank_enabled {
        let over_budget = ce.is_some() && !p.query.is_empty() && combined.len() as i64 > top_n;
        let reason = if over_budget {
            "candidate_budget_exceeded"
        } else {
            "unavailable"
        };
        rerank_log.insert("skip_reason".into(), json!(reason));
        if let Some(t) = trace.as_deref_mut() {
            t.insert(
                "reranker".into(),
                json!({"fired": false, "reason": reason, "top_n": top_n,
                       "candidate_count": combined.len()}),
            );
        }
    }
    if rerank_before_cut {
        // The deferred cut keeps every reference chunk (their slots are
        // reserved, not raced for) and the first k memories, in order.
        let mut n_mem = 0;
        combined.retain(|(item, _)| match item {
            Item::Reference(_) => true,
            Item::Entry(_) => {
                n_mem += 1;
                n_mem <= k
            }
        });
    }

    let mut bm25_params = obj(json!({"enabled": p.bm25_enabled}));
    if p.bm25_enabled {
        let b = p.bm25;
        bm25_params.insert("weight".into(), json!(b.weight));
        bm25_params.insert("min_score".into(), json!(b.min_norm));
        bm25_params.insert("k1".into(), json!(b.k1));
        bm25_params.insert("b".into(), json!(b.b));
        bm25_params.insert("top_n".into(), json!(b.top_n));
    }
    let params = json!({
        "top_k": k,
        "min_score": floor,
        "min_score_explicit": explicit_floor,
        "band_count": n,
        "recency_boost": n > 1 && !p.disable_recency_boost && p.recency_boost_enabled,
        "recency_base_half_life_s": p.recency_base_half_life_s,
        "hide_superseded": p.hide_superseded,
        "bm25": bm25_params,
        "candidate_pool": {
            "multiplier": pool_mult,
            "pool_size": pool_size,
            "fusion": p.fusion_name,
            "rerank_position": if rerank_before_cut { "before_cut" } else { "after_cut" },
        },
        "reranker": rerank_log,
        "timeline": {"enabled": p.timeline_enabled, "fired": timeline_fired},
        "filters": p.filters_json,
    });

    if let Some(t) = trace {
        t.insert("candidate_pool".into(), params["candidate_pool"].clone());
        let finals: Vec<Value> = combined
            .iter()
            .map(|&(item, s)| {
                let (text, source, band) = match item {
                    Item::Entry(i) => {
                        let e = &bank.entries[i];
                        (e.text.as_str(), e.source.as_str(), e.band.as_str())
                    }
                    Item::Reference(i) => {
                        let r = &refs[i].nearest;
                        (r.text.as_str(), r.source.as_str(), "reference")
                    }
                };
                json!({"text_preview": preview(text, 120), "score": round4(s),
                       "source": source, "bank": band})
            })
            .collect();
        t.insert("final_topk".into(), Value::Array(finals));
    }

    // Timeline presentation: the memory part in stream order (timestamp, seq);
    // reference documents keep their trailing place.
    if timeline_fired && !crate::mutants::active("search-timeline-unsorted") {
        let (mut mem, refs_part): (Vec<_>, Vec<_>) = combined
            .into_iter()
            .partition(|(item, _)| matches!(item, Item::Entry(_)));
        let key = |item: &Item| match item {
            Item::Entry(i) => (bank.entries[*i].ts, bank.entries[*i].id),
            Item::Reference(_) => unreachable!("partitioned out"),
        };
        mem.sort_by(|a, b| {
            let (x, y) = (key(&a.0), key(&b.0));
            x.0.total_cmp(&y.0).then(x.1.cmp(&y.1))
        });
        combined = mem.into_iter().chain(refs_part).collect();
    }
    if p.count_access && !crate::mutants::active("search-no-access-bump") {
        for (item, _) in &combined {
            if let Item::Entry(i) = item {
                bank.entries[*i]
                    .access_count
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    let hits = combined
        .into_iter()
        .map(|(item, score)| Hit {
            item,
            score,
            via: match item {
                Item::Entry(i) => via_map.get(bank.entries[i].text.as_str()).copied(),
                Item::Reference(_) => None,
            },
        })
        .collect();
    Ranked {
        hits,
        comps,
        params,
    }
}

/// Append one tier record to `trace["tiers"]`.
fn push_tier(trace: &mut Map<String, Value>, tier: Value) {
    if let Some(Value::Array(tiers)) = trace.get_mut("tiers") {
        tiers.push(tier);
    }
}

/// Fill the last tier record's `candidates`.
fn set_last_tier_candidates(trace: &mut Map<String, Value>, list: Vec<Value>) {
    if let Some(Value::Array(tiers)) = trace.get_mut("tiers")
        && let Some(Value::Object(last)) = tiers.last_mut()
    {
        last.insert("candidates".into(), Value::Array(list));
    }
}

/// The end of Python's `xs[:stop]` for a list of `len` items.
fn py_slice_stop(len: usize, stop: Option<i64>) -> usize {
    let Some(stop) = stop else {
        return len;
    };
    if stop < 0 {
        len.saturating_sub(stop.unsigned_abs() as usize)
    } else {
        (stop as usize).min(len)
    }
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// `BM25Index(candidates).score(query, top_k)` (`memory/bm25.py:110-204`).
fn bm25_score(
    bank: &Bank,
    cand: &[usize],
    query: &str,
    k1: f64,
    b: f64,
    top_n: usize,
) -> Vec<(usize, f64)> {
    let q = bm25_tokens(query);
    if cand.is_empty() || q.is_empty() {
        return Vec::new();
    }
    // Each word of the question once, and which of them stands at each place.
    let mut asked: Vec<&str> = q.iter().map(String::as_str).collect();
    asked.sort_unstable();
    asked.dedup();
    let place = |w: &String| asked.partition_point(|a| *a < w.as_str());
    let places: Vec<usize> = q.iter().map(place).collect();

    let n = cand.len() as f64;
    let notes = || cand.iter().map(|&i| &bank.entries[i].text);
    let avg = notes().map(|t| t.word_total()).sum::<usize>() as f64 / n;
    let found: Vec<_> = notes().map(|t| t.count_words(&asked)).collect();
    let mut df = vec![0.0; asked.len()];
    for &(word, _) in found.iter().flatten() {
        df[word] += 1.0;
    }
    let mut scored: Vec<(usize, f64)> = Vec::new();
    let mut tf = vec![0.0; asked.len()];
    for ((&idx, note), found) in cand.iter().zip(notes()).zip(&found) {
        if found.is_empty() {
            continue;
        }
        for &(word, count) in found {
            tf[word] = f64::from(count);
        }
        let norm = 1.0 - b + b * (note.word_total() as f64 / avg);
        // In the question's order, repeats included: the sum's rounding
        // depends on it.
        let mut s = 0.0;
        for &word in &places {
            let (f, d): (f64, f64) = (tf[word], df[word]);
            if f == 0.0 {
                continue;
            }
            let idf = (1.0 + (n - d + 0.5) / (d + 0.5)).ln();
            s += idf * (f * (k1 + 1.0)) / (f + k1 * norm);
        }
        if s > 0.0 {
            scored.push((idx, s));
        }
        for &(word, _) in found {
            tf[word] = 0.0;
        }
    }
    scored.sort_by(|a, b| b.1.total_cmp(&a.1)); // stable
    scored.truncate(top_n);
    scored
}

/// `normalize_scores` (`memory/bm25.py:207-227`): min-max; one hit or a flat set is 1.0.
fn normalize_scores(scored: Vec<(usize, f64)>) -> Vec<(usize, f64)> {
    if scored.len() <= 1 {
        return scored.into_iter().map(|(i, _)| (i, 1.0)).collect();
    }
    let mx = scored.iter().map(|x| x.1).fold(f64::MIN, f64::max);
    let mn = scored.iter().map(|x| x.1).fold(f64::MAX, f64::min);
    let span = mx - mn;
    scored
        .into_iter()
        .map(|(i, s)| (i, if span <= 0.0 { 1.0 } else { (s - mn) / span }))
        .collect()
}

/// The words of a text as BM25 counts them, in order: identifier-aware, a
/// tiny stop list. Two that differ only in ASCII case are one word.
pub fn bm25_words(text: &str) -> impl Iterator<Item = regex::Match<'_>> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"[A-Za-z][A-Za-z0-9_]*(?:\.[A-Za-z0-9_]+)*|\d+(?:\.\d+)*").unwrap()
    });
    re.find_iter(text).filter(|m| {
        !["a", "an", "the", "is", "are"]
            .iter()
            .any(|stop| m.as_str().eq_ignore_ascii_case(stop))
    })
}

/// [`bm25_words`] in lower case (`memory/bm25.py:tokenize`).
pub fn bm25_tokens(text: &str) -> Vec<String> {
    bm25_words(text)
        .map(|m| m.as_str().to_ascii_lowercase())
        .collect()
}

/// `_TEMPORAL_CUE_RE` (cms.py:69-77): word-bounded, case-insensitive; no "may".
pub fn has_temporal_cue(text: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(first|last|when|earliest|latest|before|after|since|until|ago|how many times|how long|what order|in order|order in which|sequence|chronolog\w*|timeline|january|february|march|april|june|july|august|september|october|november|december)\b",
        )
        .unwrap()
    })
    .is_match(text)
}

const STOP_WORDS: &[&str] = &[
    "the", "and", "you", "your", "for", "have", "had", "has", "with", "from", "this", "that",
    "what", "where", "when", "who", "why", "how", "are", "was", "were", "been", "being", "into",
    "onto", "out", "did", "does", "doing", "say", "said", "can", "will", "would", "should",
    "could", "may", "might", "any", "some", "all", "not", "yes", "tell", "tells", "told",
];

/// `_content_tokens` (cms.py:179): runs of `[a-z']{3,}` in the lowercased text, minus stop words.
pub fn content_tokens(text: &str) -> HashSet<String> {
    let lower = text.to_lowercase();
    lower
        .split(|c: char| !(c.is_ascii_lowercase() || c == '\''))
        .filter(|t| t.len() >= 3 && !STOP_WORDS.contains(t))
        .map(String::from)
        .collect()
}

fn slot_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => "None".into(),
        Some(other) => crate::pyjson::py_str(other),
    }
}

/// `_entry_slot_tokens` (cms.py:187): content tokens of each slot's entity and value.
fn slot_tokens(e: &Entry) -> HashSet<String> {
    let mut out = HashSet::new();
    for s in &e.slots {
        out.extend(content_tokens(&format!(
            "{} {}",
            slot_text(s.get(0)),
            slot_text(s.get(2))
        )));
    }
    out
}

/// Python `round(x, 4)`: correctly rounded from the exact binary value, ties to even.
pub fn round4(x: f64) -> f64 {
    format!("{x:.4}").parse().unwrap_or(x)
}

/// `_entry_to_dict` (service.py:147-190).
pub fn entry_json(e: &Entry, score: f64) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(e.id));
    m.insert("text".into(), json!(e.text));
    m.insert("source".into(), json!(e.source));
    m.insert("bank".into(), json!(e.band));
    m.insert("timestamp".into(), json!(e.ts));
    m.insert(
        "access_count".into(),
        json!(e.access_count.load(Ordering::Relaxed)),
    );
    let surprise = if crate::mutants::active("search-surprise-float32") {
        f64::from(e.surprise)
    } else {
        e.surprise_value
    };
    m.insert("surprise_score".into(), json!(round4(surprise)));
    m.insert("superseded".into(), json!(e.superseded_at.is_some()));
    m.insert("superseded_at".into(), json!(e.superseded_at));
    m.insert("superseded_by_text".into(), json!(e.superseded_by_text));
    m.insert("episode_id".into(), json!(e.episode_id));
    m.insert("episode_title".into(), json!(e.episode_title));
    m.insert("tags".into(), json!(e.tags));
    if let Some(a) = e.authority.as_deref().filter(|s| !s.is_empty()) {
        m.insert("authority".into(), json!(a));
    }
    if let Some(d) = e.distortion_tolerance.as_deref().filter(|s| !s.is_empty()) {
        m.insert("distortion_tolerance".into(), json!(d));
    }
    if !e.slots.is_empty() {
        let slots: Vec<Value> = e
            .slots
            .iter()
            .map(|s| {
                let f = |i: usize| s.get(i).cloned().unwrap_or(Value::Null);
                json!({"entity": f(0), "attribute": f(1), "value": f(2), "polarity": f(3)})
            })
            .collect();
        m.insert("slots".into(), Value::Array(slots));
    }
    m.insert("score".into(), json!(round4(score)));
    Value::Object(m)
}

/// `_annotate_supersession` (service.py:213-269): resolve each served
/// superseded entry's successor by exact text over the resident bank.
pub fn annotate_supersession_in(bank: &Bank, served: &mut [(usize, Value)]) {
    for (idx, d) in served.iter_mut() {
        let e = &bank.entries[*idx];
        if e.superseded_at.is_none() {
            continue;
        }
        let mut found: Vec<(usize, &Entry)> = match &e.superseded_by_text {
            Some(t) if !t.is_empty() => bank
                .entries
                .iter()
                .enumerate()
                .filter(|(i, r)| r.text == t && *i != *idx)
                .collect(),
            _ => Vec::new(),
        };
        if found.len() > 1 {
            found.retain(|(_, r)| r.superseded_at.is_none());
        }
        let one = if found.len() == 1 {
            Some(found[0].1)
        } else {
            None
        };
        if let Value::Object(m) = d {
            m.insert("superseded_by_id".into(), json!(one.map(|r| r.id)));
            m.insert(
                "supersession_verified".into(),
                json!(one.is_some_and(|r| r.source == "correction" || r.source == "consolidation")),
            );
            m.insert(
                "superseded_by_current".into(),
                json!(one.is_some_and(|r| r.superseded_at.is_none())),
            );
        }
    }
}

/// `temporal_neighbors` (cms.py:620-664): stream-adjacent entries of the
/// hit, same episode (or same source among episode-less entries), ordered
/// by `(timestamp, seq)`; hydration assigns sequence in insertion-id order,
/// before band seating changes resident indices.
pub fn temporal_neighbors(
    bank: &Bank,
    idx: usize,
    n_each: usize,
    hide_superseded: bool,
) -> (Vec<usize>, Vec<usize>) {
    let e = &bank.entries[idx];
    let anchor = Anchor {
        text: &e.text,
        episode_id: e.episode_id.as_deref(),
        source: &e.source,
        key: (e.ts, e.id),
    };
    temporal_neighbors_at(bank, &anchor, n_each, hide_superseded)
}

/// The neighbours of every hit of one answer, without a retired note whose
/// exact text is live around another hit: the answer names a text once.
pub fn live_neighbours(
    bank: &Bank,
    mut around: Vec<(Vec<usize>, Vec<usize>)>,
) -> Vec<(Vec<usize>, Vec<usize>)> {
    let all: Vec<usize> = (around.iter())
        .flat_map(|(before, after)| before.iter().chain(after))
        .copied()
        .collect();
    let live = live_copies(bank, &all);
    for (before, after) in &mut around {
        before.retain(|i| !live.contains_key(i));
        after.retain(|i| !live.contains_key(i));
    }
    around
}

/// The hit `temporal_neighbors` places its neighbours around. A reference
/// chunk is an episode-less hit of its source, stamped with its latest
/// ingest and a sequence newer than every resident entry's (its
/// `MemoryEntry` is built per search, after them).
pub struct Anchor<'a> {
    pub text: &'a str,
    pub episode_id: Option<&'a str>,
    pub source: &'a str,
    pub key: (f64, i64),
}

pub fn temporal_neighbors_at(
    bank: &Bank,
    anchor: &Anchor,
    n_each: usize,
    hide_superseded: bool,
) -> (Vec<usize>, Vec<usize>) {
    if n_each == 0 {
        return (Vec::new(), Vec::new());
    }
    let near = |e: &Entry| match anchor.episode_id {
        Some(ep) if !ep.is_empty() => e.episode_id.as_deref() == Some(ep),
        _ => e.episode_id.as_deref().is_none_or(str::is_empty) && e.source == anchor.source,
    };
    let shown =
        |e: &Entry| not_superseded_digest(e) && !(hide_superseded && e.superseded_at.is_some());
    let mut pool: Vec<usize> = (0..bank.entries.len())
        .filter(|&i| shown(&bank.entries[i]) && near(&bank.entries[i]))
        .collect();
    // Only a live copy that is itself a neighbour takes the retired one's place.
    let live = live_copies(bank, &pool);
    let mut seen: HashSet<&str> = HashSet::from([anchor.text]);
    pool.retain(|i| !live.contains_key(i) && seen.insert(&bank.entries[*i].text));
    let key = |i: usize| (bank.entries[i].ts, bank.entries[i].id);
    let a = anchor.key;
    let le = |x: (f64, i64)| x.0 < a.0 || (x.0 == a.0 && x.1 <= a.1);
    let mut before: Vec<usize> = pool.iter().copied().filter(|&i| le(key(i))).collect();
    let mut after: Vec<usize> = pool.iter().copied().filter(|&i| !le(key(i))).collect();
    let cmp = |x: &usize, y: &usize| {
        key(*x)
            .0
            .total_cmp(&key(*y).0)
            .then(key(*x).1.cmp(&key(*y).1))
    };
    before.sort_by(cmp);
    after.sort_by(cmp);
    let mut before = before[before.len().saturating_sub(n_each)..].to_vec();
    if crate::mutants::active("search-neighbours-reversed") {
        before.reverse();
    }
    after.truncate(n_each);
    (before, after)
}

#[cfg(test)]
pub(crate) fn fixture_params(query: &str, k: usize) -> Params {
    Params {
        query: query.into(),
        k,
        sources: None,
        tags: None,
        episodes: None,
        min_score: None,
        default_floor: 0.25,
        bm25: Bm25Knobs {
            k1: 1.5,
            b: 0.75,
            weight: 0.3,
            top_n: 20,
            min_norm: 0.1,
        },
        bm25_enabled: false,
        hide_superseded: false,
        bands: None,
        band_order: vec!["flat".into()],
        disable_recency_boost: false,
        recency_boost_enabled: false,
        recency_base_half_life_s: 86400.0,
        pool_multiplier: 1,
        fusion_rrf: false,
        fusion_name: "weighted_sum".into(),
        timeline_enabled: false,
        rerank_enabled: false,
        rerank: RerankKnobs {
            top_n: 20,
            fusion_weight: 0.7,
            skip_margin: 0.0,
            model_name: "cross-encoder/ms-marco-MiniLM-L-6-v2".into(),
        },
        count_access: true,
        now: 1e9,
        filters_json: serde_json::json!({}),
    }
}

#[cfg(test)]
mod live_copy_tests;
#[cfg(test)]
mod word_count_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI64;

    fn entry(id: i64, text: &str, source: &str, superseded: bool) -> Entry {
        Entry {
            id,
            embedding: vec![0.0; DIM],
            surprise_value: 0.0,
            reinforcements: 0,
            last_logical_turn: None,
            dream_state: None,
            band: "flat".into(),
            stored_band: "flat".into(),
            text: text.into(),
            surprise: 0.5,
            ts: id as f64,
            access_count: AtomicI64::new(0),
            source: source.into(),
            superseded_at: superseded.then_some(1.0),
            superseded_by_text: None,
            episode_id: None,
            episode_title: None,
            tags: vec![],
            slots: vec![],
            authority: None,
            distortion_tolerance: None,
            ..Default::default()
        }
    }

    fn unit(cos: f32) -> Vec<f32> {
        let mut v = vec![0.0; DIM];
        v[0] = cos;
        v[1] = (1.0 - cos * cos).sqrt();
        v
    }

    fn params(query: &str, k: usize) -> Params {
        fixture_params(query, k)
    }

    fn ids(bank: &Bank, r: &Ranked) -> Vec<i64> {
        r.hits
            .iter()
            .map(|h| bank.entries[h.entry().unwrap()].id)
            .collect()
    }

    #[test]
    fn gate_large_candidate_pool_keeps_all_available_entries() {
        let bank = Bank {
            dim: DIM,
            entries: vec![
                entry(1, "a", "x", false),
                entry(2, "b", "x", false),
                entry(3, "c", "x", false),
            ],
            matrix: [unit(0.9), unit(0.8), unit(0.7)].concat(),
        };
        let mut p = params("", usize::MAX / 3 + 1);
        p.pool_multiplier = 3;
        assert_eq!(
            ids(&bank, &rank(&bank, &unit(1.0), &p, None, &[], Some(3))),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn the_trace_records_each_candidate_and_leaves_the_ranking_alone() {
        let rows = [
            (1, "a", "x", false, 0.9),
            (2, "a", "x", false, 0.8),
            (5, "d", "x", false, 0.2),
            (6, "e", "digest", true, 0.99),
        ];
        let (mut matrix, mut entries) = (Vec::new(), Vec::new());
        for (id, t, s, sup, cos) in rows {
            entries.push(entry(id, t, s, sup));
            matrix.extend(unit(cos));
        }
        let bank = Bank {
            dim: DIM,
            entries,
            matrix,
        };
        let p = params("", 6);
        let plain = ids(&bank, &rank(&bank, &unit(1.0), &p, None, &[], Some(3)));
        let Value::Object(mut trace) = json!({"tiers": [], "candidate_pool": {}, "final_topk": []})
        else {
            unreachable!()
        };
        let traced = rank_traced(&bank, &unit(1.0), &p, None, &[], Some(3), Some(&mut trace));
        assert_eq!(ids(&bank, &traced), plain);
        let tier = &trace["tiers"][0];
        assert_eq!(tier["filtered_out"], json!(false));
        // Recency is off: an infinite half-life, written as json.dumps does.
        assert!(crate::pyjson::dumps(tier).contains("\"half_life_s\": Infinity"));
        let reasons: Vec<&Value> = tier["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| &c["drop_reason"])
            .collect();
        // Cosine order: 6 (a superseded digest), 1 (kept), 2 (duplicates 1),
        // 5 (under the floor).
        assert_eq!(reasons[0], &json!("superseded"));
        assert_eq!(reasons[1], &Value::Null);
        assert_eq!(reasons[2], &json!("duplicate"));
        assert!(reasons[3].as_str().unwrap().starts_with("relevance<"));
        assert_eq!(tier["candidates"][1]["kept"], json!(true));
        assert!(tier["candidates"][1].get("recency").is_none());
        assert_eq!(trace["final_topk"].as_array().unwrap().len(), plain.len());
        assert!(trace["candidate_pool"].get("pool_size").is_some());
    }

    #[test]
    fn floor_dedup_and_multipliers() {
        let rows = [
            (1, "a", "x", false, 0.9),
            (2, "a", "x", false, 0.8),
            (3, "b", "assistant", false, 0.9),
            (4, "c", "x", true, 0.95),
            (5, "d", "x", false, 0.2),
            (6, "e", "digest", true, 0.99),
        ];
        let mut matrix = Vec::new();
        let mut entries = Vec::new();
        for (id, t, s, sup, cos) in rows {
            entries.push(entry(id, t, s, sup));
            matrix.extend(unit(cos));
        }
        let bank = Bank {
            dim: DIM,
            entries,
            matrix,
        };
        let r = rank(&bank, &unit(1.0), &params("", 6), None, &[], Some(3));
        // 6 (superseded digest) never surfaces; 2 duplicates 1; 5 is under the floor;
        // 3 ranks 0.765, 4 ranks 0.5225.
        assert_eq!(ids(&bank, &r), vec![1, 3, 4]);
        // Served entries accrue one access each.
        assert_eq!(bank.entries[0].access_count.load(Ordering::Relaxed), 1);
        assert_eq!(bank.entries[1].access_count.load(Ordering::Relaxed), 0);
        let mut p = params("", 6);
        p.sources = Some(["assistant".to_string()].into());
        assert_eq!(
            rank(&bank, &unit(1.0), &p, None, &[], Some(3)).hits.len(),
            1
        );
        let mut p = params("", 6);
        p.count_access = false;
        rank(&bank, &unit(1.0), &p, None, &[], Some(3));
        // The warmup-style call serves entry 1 again without counting it.
        assert_eq!(bank.entries[0].access_count.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn slot_pool_injects_by_token_overlap() {
        let mut e = entry(7, "slotted", "x", false);
        e.slots = vec![serde_json::json!([
            "new removed",
            "status",
            "membership analogue",
            "+"
        ])];
        let bank = Bank {
            dim: DIM,
            entries: vec![e],
            matrix: unit(0.0),
        };
        assert_eq!(
            content_tokens("How do I deploy a NEW version? it's"),
            ["deploy", "new", "version", "it's"]
                .map(String::from)
                .into()
        );
        let r = rank(
            &bank,
            &unit(1.0),
            &params("deploy a new version", 8),
            None,
            &[],
            Some(3),
        );
        // slot tokens {new, removed, membership, analogue}: overlap 1/4 -> 0.55 + 0.35 * 0.25
        assert_eq!(r.hits.len(), 1);
        assert!((r.hits[0].score - 0.6375).abs() < 1e-9);
        assert_eq!(r.comps["slotted"]["channel"], "slot");
        let mut p = params("deploy a new version", 8);
        p.min_score = Some(0.7);
        assert!(
            rank(&bank, &unit(1.0), &p, None, &[], Some(3))
                .hits
                .is_empty()
        );
    }

    #[test]
    fn round4_matches_python() {
        // Values checked against CPython 3.11 round(x, 4): an exact tie goes to even,
        // everything else follows the exact binary value.
        assert_eq!(round4(0.03125), 0.0312);
        assert_eq!(round4(0.00005), 0.0001);
        assert_eq!(round4(1.00005), 1.0001);
        assert_eq!(round4(0.12345), 0.1235);
    }

    #[test]
    fn mixed_tags_keep_json_types_and_match_string_filters() {
        let mut e = entry(1, "mixed tags", "agent", false);
        e.tags = vec![json!("valid"), json!(7), json!(true)];
        let bank = Bank {
            dim: DIM,
            entries: vec![e],
            matrix: unit(1.0),
        };
        let params = Params {
            query: String::new(),
            k: 1,
            sources: None,
            tags: Some(["valid".to_string()].into()),
            min_score: Some(0.0),
            default_floor: 0.0,
            ..params("", 1)
        };
        assert_eq!(rank_compat(&bank, &unit(1.0), &params).len(), 1);
        assert_eq!(
            entry_json(&bank.entries[0], 1.0)["tags"],
            json!(["valid", 7, true])
        );
        let params = Params {
            tags: Some(["7".to_string(), "true".to_string()].into()),
            ..params
        };
        assert!(rank_compat(&bank, &unit(1.0), &params).is_empty());
    }

    #[test]
    fn bm25_tokens_match_python() {
        // python: tokenize("The process_chunk_v2 is v1.2.3 and Don't 3.14x")
        assert_eq!(
            bm25_tokens("The process_chunk_v2 is v1.2.3 and Don't 3.14x"),
            ["process_chunk_v2", "v1.2.3", "and", "don", "t", "3.14", "x"].map(String::from)
        );
    }

    #[test]
    fn bm25_injects_lexical_only_hit_and_boosts() {
        let entries = vec![
            entry(1, "alpha beta", "x", false),
            entry(2, "gamma zeta_token delta", "x", false),
            entry(3, "unrelated words here", "x", false),
        ];
        let mut matrix = unit(0.9);
        matrix.extend(unit(0.0));
        matrix.extend(unit(0.0));
        let bank = Bank {
            dim: DIM,
            entries,
            matrix,
        };
        let mut p = params("zeta_token", 8);
        p.bm25_enabled = true;
        let r = rank(&bank, &unit(1.0), &p, None, &[], Some(3));
        let got: Vec<(i64, f64)> = r
            .hits
            .iter()
            .map(|h| (bank.entries[h.entry().unwrap()].id, h.score))
            .collect();
        // entry 1 dense 0.9 (no lexical match); entry 2 injected at 0.3 * 1.0
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, 1);
        assert_eq!(got[1].0, 2);
        assert!((got[1].1 - 0.3).abs() < 1e-12);
        assert_eq!(r.comps["alpha beta"]["bm25"], 0.0);
        assert_eq!(r.params["bm25"]["top_n"], 20);
    }

    #[test]
    fn temporal_cue_matches_python_lexicon() {
        assert!(has_temporal_cue("When did we deploy?"));
        assert!(has_temporal_cue("the CHRONOLOGICAL list"));
        assert!(has_temporal_cue("what happened in August"));
        assert!(!has_temporal_cue("may I deploy"));
        assert!(!has_temporal_cue("whenever"));
    }

    #[test]
    fn gate_timeline_same_tick_uses_insertion_order_across_bands() {
        let bank = equal_time_bands();
        let mut p = params("when did deploy happen", 2);
        p.band_order.push("slow".into());
        p.timeline_enabled = true;
        let ranked = rank(&bank, &unit(1.0), &p, None, &[], Some(3));
        assert_eq!(ranked.params["timeline"]["fired"], true);
        assert_eq!(ids(&bank, &ranked), vec![1, 2]);
    }

    #[test]
    fn gate_neighbors_same_tick_use_insertion_order_across_bands() {
        assert_eq!(
            temporal_neighbors(&equal_time_bands(), 0, 1, false),
            (vec![1], vec![])
        );
    }

    fn equal_time_bands() -> Bank {
        let mut first = entry(1, "deploy first", "x", false);
        first.band = "slow".into();
        first.ts = 10.0;
        let mut second = entry(2, "deploy second", "x", false);
        second.ts = 10.0;
        Bank {
            dim: DIM,
            entries: vec![second, first],
            matrix: [unit(0.9), unit(0.8)].concat(),
        }
    }

    #[test]
    fn timeline_orders_by_stream_and_marks_via() {
        let entries = vec![
            entry(1, "deploy happened later", "x", false),
            entry(2, "deploy happened first", "x", false),
        ];
        let mut matrix = unit(0.5);
        matrix.extend(unit(0.9));
        let bank = Bank {
            dim: DIM,
            entries,
            matrix,
        };
        let mut p = params("when did the deploy happen", 8);
        p.timeline_enabled = true;
        let r = rank(&bank, &unit(1.0), &p, None, &[], Some(3));
        assert_eq!(ids(&bank, &r), vec![1, 2]);
        assert_eq!(r.params["timeline"]["fired"], true);
    }

    #[test]
    fn rrf_replaces_scores_with_rank_sums() {
        let entries = vec![entry(1, "a", "x", false), entry(2, "b", "assistant", false)];
        let mut matrix = unit(0.9);
        matrix.extend(unit(0.8));
        let bank = Bank {
            dim: DIM,
            entries,
            matrix,
        };
        let mut p = params("", 8);
        p.fusion_rrf = true;
        let r = rank(&bank, &unit(1.0), &p, None, &[], Some(3));
        assert!((r.hits[0].score - 1.0 / 61.0).abs() < 1e-12);
        assert!((r.hits[1].score - 0.85 / 62.0).abs() < 1e-12);
    }

    struct Fixed(Vec<f64>);
    impl CrossEncoder for Fixed {
        fn available(&self) -> bool {
            true
        }
        fn scores(&self, _q: &str, texts: &[&str]) -> Vec<f64> {
            self.0[..texts.len()].to_vec()
        }
    }

    #[test]
    fn rerank_fuses_and_logs() {
        let entries = vec![entry(1, "a", "x", false), entry(2, "b", "x", false)];
        let mut matrix = unit(0.9);
        matrix.extend(unit(0.8));
        let bank = Bank {
            dim: DIM,
            entries,
            matrix,
        };
        let mut p = params("q", 8);
        p.rerank_enabled = true;
        let ce = Fixed(vec![0.0, 1.0]);
        let r = rank(&bank, &unit(1.0), &p, Some(&ce), &[], Some(3));
        assert_eq!(ids(&bank, &r), vec![2, 1]);
        assert_eq!(r.params["reranker"]["fired"], true);
        assert_eq!(r.comps["a"]["ce"], 0.0);
        p.rerank.top_n = 1;
        let r = rank(&bank, &unit(1.0), &p, Some(&ce), &[], Some(3));
        assert_eq!(
            r.params["reranker"]["skip_reason"],
            "candidate_budget_exceeded"
        );
        assert_eq!(ids(&bank, &r), vec![1, 2]);
    }

    #[test]
    fn neighbors_follow_episode_then_source() {
        let mut entries = vec![
            entry(1, "a", "s", false),
            entry(2, "b", "s", false),
            entry(3, "c", "s", false),
            entry(4, "d", "other", false),
        ];
        entries[3].ts = 2.5;
        let bank = Bank {
            dim: DIM,
            entries,
            matrix: vec![0.0; 4 * DIM],
        };
        let (before, after) = temporal_neighbors(&bank, 1, 1, false);
        assert_eq!(before, vec![0]);
        assert_eq!(after, vec![2]);
    }

    const DEFAULT_BM25: Bm25Knobs = Bm25Knobs {
        k1: 1.5,
        b: 0.75,
        weight: 0.3,
        top_n: 20,
        min_norm: 0.1,
    };
    fn rank_compat(bank: &Bank, q: &[f32], p: &Params) -> Vec<Hit> {
        rank(bank, q, p, None, &[], Some(3)).hits
    }
    fn entry_json_compat(bank: &Bank, e: &Entry, score: f64) -> Value {
        let idx = bank
            .entries
            .iter()
            .position(|row| std::ptr::eq(row, e))
            .unwrap();
        let mut served = vec![(idx, entry_json(e, score))];
        annotate_supersession_in(bank, &mut served);
        served.pop().unwrap().1
    }
    fn mutation_params() -> Params {
        Params {
            query: String::new(),
            k: 8,
            sources: None,
            tags: None,
            min_score: None,
            default_floor: 0.25,
            count_access: false,
            ..params("", 8)
        }
    }

    fn mutation_bank(entries: Vec<Entry>, cosines: &[f32]) -> Bank {
        assert_eq!(entries.len(), cosines.len());
        Bank {
            dim: 2,
            entries,
            matrix: cosines.iter().flat_map(|&c| [c, 0.0]).collect(),
        }
    }

    #[test]
    fn filters_apply_before_dense_slot_and_lexical_caps() {
        // cms.py:920-947,998,1135-1143,1204-1221.
        for channel in 0..3 {
            for filter in 0..3 {
                let mut excluded = entry(1, "needle", "assistant", false);
                excluded.band = "deep".into();
                excluded.tags = vec![json!("bad")];
                let mut included = entry(2, "needle alpha beta", "agent", false);
                included.tags = vec![json!("good")];
                excluded.slots = vec![json!(["needle", "kind", "value", "+"])];
                included.slots = excluded.slots.clone();
                let bank = mutation_bank(
                    vec![excluded, included],
                    if channel == 0 {
                        &[1.0, 0.5]
                    } else {
                        &[0.0, 0.0]
                    },
                );
                let mut p = mutation_params();
                p.k = 1;
                if channel != 0 {
                    p.query = "needle".into();
                }
                if channel == 2 {
                    // Exercise the lexical channel without slot injection.
                    p.query = "needle".into();
                    p.bm25 = DEFAULT_BM25;
                    p.bm25_enabled = true;
                }
                match filter {
                    0 => p.bands = Some(["flat".into()].into()),
                    1 => p.sources = Some(["agent".into()].into()),
                    _ => p.tags = Some(["good".into()].into()),
                }
                let mut bank = bank;
                if channel == 2 {
                    for row in &mut bank.entries {
                        row.slots.clear();
                    }
                }
                let hits = rank_compat(&bank, &[1.0, 0.0], &p);
                assert_eq!(
                    hits.iter()
                        .map(|h| bank.entries[h.entry().unwrap()].id)
                        .collect::<Vec<_>>(),
                    [2],
                    "channel {channel}, filter {filter}"
                );
            }
        }
    }

    #[test]
    fn dense_floor_is_inclusive_before_source_and_supersession_weights() {
        // cms.py:1036-1067 gates relevance before adjusted source/supersession score.
        let bank = mutation_bank(
            vec![
                entry(1, "current", "assistant", false),
                entry(2, "history", "agent", true),
            ],
            &[0.5, 0.5],
        );
        let p = Params {
            min_score: Some(0.5),
            ..mutation_params()
        };
        let hits = rank_compat(&bank, &[1.0, 0.0], &p);
        assert_eq!(
            hits.iter().map(|h| h.entry().unwrap()).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(hits[0].score, 0.425);
        assert_eq!(hits[1].score, 0.275);
        let hidden = Params {
            hide_superseded: true,
            k: 1,
            ..p
        };
        let bank = mutation_bank(bank.entries, &[0.5, 1.0]);
        assert_eq!(rank_compat(&bank, &[1.0, 0.0], &hidden)[0].entry(), Some(0));
        let above = Params {
            min_score: Some(0.500001),
            ..hidden
        };
        assert!(rank_compat(&bank, &[1.0, 0.0], &above).is_empty());
    }

    #[test]
    fn slot_pool_keeps_history_and_skips_superseded_digests() {
        // cms.py:1851-1954 and 1145-1155: own scale, explicit floor only.
        let mut history = entry(1, "history", "agent", true);
        history.slots = vec![json!(["needle", "ignored", "", "+"])];
        let mut digest = entry(2, "digest", "digest", true);
        digest.slots = history.slots.clone();
        let bank = mutation_bank(vec![history, digest], &[0.0, 0.0]);
        let p = Params {
            query: "needle".into(),
            hide_superseded: true,
            default_floor: 0.99,
            ..mutation_params()
        };
        let hits = rank_compat(&bank, &[1.0, 0.0], &p);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry(), Some(0));
        assert!((hits[0].score - 0.495).abs() < 1e-12);
        let equal_floor = Params {
            query: "needle".into(),
            hide_superseded: true,
            min_score: Some(0.49500000000000005),
            ..mutation_params()
        };
        assert_eq!(rank_compat(&bank, &[1.0, 0.0], &equal_floor).len(), 1);
        assert!(
            rank_compat(
                &bank,
                &[1.0, 0.0],
                &Params {
                    min_score: Some(0.5),
                    ..p
                }
            )
            .is_empty()
        );
        assert_eq!(
            slot_text(Some(&json!([true, null, "needle"]))),
            "[True, None, 'needle']"
        );
        assert_eq!(slot_text(Some(&json!(false))), "False");
        assert_eq!(slot_text(Some(&json!(null))), "None");
        assert_eq!(slot_text(None), "None");
        let mut current = entry(3, "current", "agent", false);
        current.slots = vec![json!(["needle", "kind", "", "+"])];
        let dense_bank = mutation_bank(vec![current], &[0.5]);
        let dense_params = Params {
            query: "needle".into(),
            ..mutation_params()
        };
        let dense_hits = rank_compat(&dense_bank, &[1.0, 0.0], &dense_params);
        assert_eq!(dense_hits.len(), 1);
        assert_eq!(dense_hits[0].score, 0.5);

        assert_eq!(
            content_tokens("An AB abc abcde O'NEIL your YOU 123 xyz"),
            ["abc", "abcde", "o'neil", "xyz"].map(String::from).into()
        );
    }

    #[test]
    fn bm25_normalized_scores_match_python_for_nonuniform_documents() {
        // memory/bm25.py:152-181,219-248; cms.py:1226-1233,1277-1289.
        // Python BM25Index + normalize_scores, measured 2026-10-10 on five documents.
        // Large finite k1 exposes floating-point underflow in algebraic rescaling.
        for (k1, b, middle) in [
            (1.5, 0.75, 0.5699109960117469),
            (0.0, 0.0, 1.0),
            (2.2, 0.25, 0.8644745252830662),
            (1e200, 0.75, 0.3697540973920596),
        ] {
            let rows = [
                "alpha alpha beta",
                "alpha beta beta gamma delta",
                "beta gamma",
                "unrelated",
                "the is are",
            ];
            let bank = mutation_bank(
                rows.iter()
                    .enumerate()
                    .map(|(i, t)| entry(i as i64 + 1, t, "agent", false))
                    .collect(),
                &[0.0; 5],
            );
            let p = Params {
                query: "alpha beta beta".into(),
                bm25_enabled: true,
                bm25: Bm25Knobs {
                    k1,
                    b,
                    min_norm: 0.0,
                    ..DEFAULT_BM25
                },
                ..mutation_params()
            };
            let hits = rank_compat(&bank, &[1.0, 0.0], &p);
            assert_eq!(
                hits.iter()
                    .map(|h| bank.entries[h.entry().unwrap()].id)
                    .collect::<Vec<_>>(),
                [1, 2, 3]
            );
            for (hit, expected) in hits.iter().zip([0.3, 0.3 * middle, 0.0]) {
                assert!(
                    (hit.score - expected).abs() < 1e-12,
                    "{k1} {b}: {}",
                    hit.score
                );
            }
            let boosted_bank = mutation_bank(bank.entries, &[0.0, 0.5, 0.0, 0.0, 0.0]);
            let boosted = rank_compat(&boosted_bank, &[1.0, 0.0], &p);
            assert_eq!(boosted.len(), 3);
            assert_eq!(boosted[0].entry(), Some(1));
            assert!((boosted[0].score - (0.5 + 0.3 * middle)).abs() < 1e-12);
        }
    }

    #[test]
    fn bm25_boosts_dense_hits_and_applies_inclusive_injection_gates() {
        // cms.py:1257-1262,1277-1289: boost, then lexical-only explicit-floor gate.
        let bank = mutation_bank(
            vec![
                entry(1, "needle", "agent", false),
                entry(2, "needle", "agent", false),
            ],
            &[0.5, 0.0],
        );
        let p = Params {
            query: "needle".into(),
            bm25_enabled: true,
            bm25: Bm25Knobs {
                min_norm: 1.0,
                ..DEFAULT_BM25
            },
            ..mutation_params()
        };
        let hits = rank_compat(&bank, &[1.0, 0.0], &p);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry(), Some(0));
        assert_eq!(hits[0].score, 0.8);
        let bank = mutation_bank(vec![entry(1, "needle", "agent", false)], &[0.0]);
        let p = Params {
            min_score: Some(0.3),
            ..p
        };
        assert_eq!(rank_compat(&bank, &[1.0, 0.0], &p)[0].score, 0.3);
        assert!(
            rank_compat(
                &bank,
                &[1.0, 0.0],
                &Params {
                    min_score: Some(0.300001),
                    ..p
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn bm25_handles_empty_pools_stop_words_and_top_n() {
        // memory/bm25.py:164-167,184-214,219-248.
        let empty = mutation_bank(vec![], &[]);
        let mut p = Params {
            query: "needle".into(),
            bm25: DEFAULT_BM25,
            bm25_enabled: true,
            ..mutation_params()
        };
        assert!(rank_compat(&empty, &[1.0, 0.0], &p).is_empty());
        let bank = mutation_bank(
            vec![
                entry(1, "needle", "agent", false),
                entry(2, "needle needle extra", "agent", false),
            ],
            &[0.0, 0.0],
        );
        p.bm25.top_n = 0;
        assert!(rank_compat(&bank, &[1.0, 0.0], &p).is_empty());
        p.bm25.top_n = 1;
        assert_eq!(rank_compat(&bank, &[1.0, 0.0], &p).len(), 1);
        for query in ["", "the is are", "missing"] {
            p.query = query.into();
            assert!(rank_compat(&bank, &[1.0, 0.0], &p).is_empty(), "{query}");
        }
        let bank = mutation_bank(vec![entry(1, "the is are", "agent", false)], &[0.0]);
        p.query = "needle".into();
        assert!(rank_compat(&bank, &[1.0, 0.0], &p).is_empty());
    }

    #[test]
    fn search_json_preserves_metadata_and_python_rounding() {
        // service.py:147-195,213-259; sync.py:82-103.
        let mut row = entry(7, "note", "agent", false);
        row.ts = 12.5;
        row.access_count = AtomicI64::new(3);
        row.surprise_value = 0.12345;
        row.episode_id = Some("episode".into());
        row.episode_title = Some("title".into());
        row.tags = vec![json!("tag"), json!(7)];
        row.slots = vec![json!(["entity", "attribute", true, "+"])];
        row.authority = Some("observed".into());
        row.distortion_tolerance = Some("constraint".into());
        let bank = mutation_bank(vec![row], &[0.0]);
        assert_eq!(
            entry_json_compat(&bank, &bank.entries[0], 0.03125),
            json!({
                "id":7,"text":"note","source":"agent","bank":"flat","timestamp":12.5,
                "access_count":3,"surprise_score":0.1235,"superseded":false,
                "superseded_at":null,"superseded_by_text":null,"episode_id":"episode",
                "episode_title":"title","tags":["tag",7],"authority":"observed",
                "distortion_tolerance":"constraint","score":0.0312,
                "slots":[{"entity":"entity","attribute":"attribute","value":true,"polarity":"+"}]
            })
        );
        let mut bank = bank;
        bank.entries[0].authority = Some("".into());
        bank.entries[0].distortion_tolerance = Some("".into());
        bank.entries[0].slots.clear();
        let served = entry_json_compat(&bank, &bank.entries[0], 0.0);
        for key in [
            "authority",
            "distortion_tolerance",
            "slots",
            "superseded_by_id",
        ] {
            assert!(served.get(key).is_none(), "{key}");
        }
    }

    #[test]
    fn supersession_resolves_only_an_unambiguous_other_entry() {
        // service.py:213-259: exclude self, choose sole current twin, do not follow chains.
        for (sources, retired, want_id, verified, current) in [
            (vec![], vec![], None, false, false),
            (vec!["correction"], vec![true], Some(2), true, false),
            (vec!["consolidation"], vec![false], Some(2), true, true),
            (vec!["agent"], vec![false], Some(2), false, true),
            (
                vec!["correction", "agent"],
                vec![true, false],
                Some(3),
                false,
                true,
            ),
            (
                vec!["correction", "agent"],
                vec![false, false],
                None,
                false,
                false,
            ),
            (
                vec!["correction", "agent"],
                vec![true, true],
                None,
                false,
                false,
            ),
        ] {
            let mut subject = entry(1, "replacement", "agent", true);
            subject.superseded_by_text = Some("replacement".into());
            let mut rows = vec![subject];
            for (i, (source, retired)) in sources.iter().zip(retired).enumerate() {
                rows.push(entry(i as i64 + 2, "replacement", source, retired));
            }
            let bank = mutation_bank(rows, &vec![0.0; sources.len() + 1]);
            let value = entry_json_compat(&bank, &bank.entries[0], 0.5);
            assert_eq!(value["superseded_by_id"], json!(want_id));
            assert_eq!(value["supersession_verified"], json!(verified));
            assert_eq!(value["superseded_by_current"], json!(current));
        }
        let bank = mutation_bank(vec![entry(1, "no successor", "agent", true)], &[0.0]);
        assert_eq!(
            entry_json_compat(&bank, &bank.entries[0], 0.0)["superseded_by_id"],
            json!(null)
        );
    }

    fn reference(text: &str, score: f64) -> RefHit {
        RefHit {
            nearest: crate::documents::Nearest {
                text: text.into(),
                source: "doc.md".into(),
                ingested_at: 5.0,
                distance: 1.0 - score,
            },
            score,
        }
    }

    fn two_entries() -> Bank {
        Bank {
            dim: DIM,
            entries: vec![entry(1, "a", "x", false), entry(2, "b", "x", false)],
            matrix: [unit(0.9), unit(0.8)].concat(),
        }
    }

    fn served(r: &Ranked) -> Vec<Item> {
        r.hits.iter().map(|h| h.item).collect()
    }

    // cms.py:1440-1464: the pool trails the memories, skips a text already
    // seen and a chunk under the floor, then keeps `ref_pool[:ref_k]`.
    #[test]
    fn reference_pool_trails_memories_skips_seen_and_low_chunks_then_slices() {
        let bank = two_entries();
        let refs = [
            reference("a", 0.95),
            reference("doc1", 0.7),
            reference("doc2", 0.1),
            reference("doc3", 0.6),
            reference("doc4", 0.5),
        ];
        let p = params("", 8);
        let r = rank(&bank, &unit(1.0), &p, None, &refs, Some(2));
        assert_eq!(
            served(&r),
            [
                Item::Entry(0),
                Item::Entry(1),
                Item::Reference(1),
                Item::Reference(3)
            ]
        );
        assert_eq!(r.hits[2].score, 0.7);
        assert_eq!(r.hits[2].via, None);
        assert_eq!(
            Value::Object(r.comps["doc1"].clone()),
            json!({"channel": "reference", "dense": 0.7, "surprise": 0.0, "band": "reference"})
        );
        // `xs[:-1]` drops the last chunk; `xs[:0]` keeps none.
        let r = rank(&bank, &unit(1.0), &p, None, &refs, Some(-1));
        assert_eq!(&served(&r)[2..], [Item::Reference(1), Item::Reference(3)]);
        let r = rank(&bank, &unit(1.0), &p, None, &refs, Some(0));
        assert_eq!(served(&r), [Item::Entry(0), Item::Entry(1)]);
        // `xs[:None]` (a null ref_top_k) keeps them all.
        let r = rank(&bank, &unit(1.0), &p, None, &refs, None);
        assert_eq!(r.hits.len(), 5);
        // A NaN floor keeps no chunk (`score >= nan` is false) and no memory.
        let mut nan = params("", 8);
        nan.min_score = Some(f64::NAN);
        assert!(
            rank(&bank, &unit(1.0), &nan, None, &refs, Some(3))
                .hits
                .is_empty()
        );
        // A reference chunk accrues no access (it has no resident row).
        assert_eq!(bank.entries[0].access_count.load(Ordering::Relaxed), 4);
    }

    // The reranker's budget counts the reference chunks, and the deferred
    // cut keeps every one of them beside the first k memories.
    #[test]
    fn rerank_budget_counts_reference_chunks_and_the_deferred_cut_keeps_them() {
        let bank = two_entries();
        let refs = [reference("doc1", 0.7)];
        let mut p = params("q", 8);
        p.rerank_enabled = true;
        p.rerank.top_n = 2;
        let ce = Fixed(vec![0.0, 1.0, 0.5]);
        let r = rank(&bank, &unit(1.0), &p, Some(&ce), &refs, Some(3));
        assert_eq!(
            r.params["reranker"]["skip_reason"],
            "candidate_budget_exceeded"
        );
        assert_eq!(r.params["reranker"]["candidate_count"], 3);
        let mut p = params("q", 1);
        p.rerank_enabled = true;
        p.pool_multiplier = 2;
        let r = rank(&bank, &unit(1.0), &p, Some(&ce), &refs, Some(3));
        assert_eq!(r.params["reranker"]["fired"], true);
        assert_eq!(r.comps["doc1"]["ce"], 0.5);
        // Fused: b first (ce 1.0), then the chunk, then a, which the cut drops.
        assert_eq!(served(&r), [Item::Entry(1), Item::Reference(0)]);
    }

    // Timeline presentation orders the memories by stream position and
    // leaves the reference chunks trailing.
    #[test]
    fn timeline_order_leaves_reference_chunks_last() {
        let mut bank = two_entries();
        bank.entries[0].ts = 20.0;
        bank.entries[1].ts = 10.0;
        let mut p = params("what happened before", 8);
        p.timeline_enabled = true;
        p.min_score = Some(0.0);
        let refs = [reference("doc1", 0.99)];
        let r = rank(&bank, &unit(1.0), &p, None, &refs, Some(3));
        assert_eq!(
            served(&r),
            [Item::Entry(1), Item::Entry(0), Item::Reference(0)]
        );
    }

    #[test]
    fn a_served_components_surprise_is_the_entry_value_not_its_f32() {
        // `comps["surprise"] = float(surprise)`: the entry's double, the
        // value a store computed (`1 - max_sim`) or the REAL text a
        // hydration parsed, never its f32 rounding.
        let mut e = entry(1, "a", "x", false);
        e.surprise_value = 0.6854406297206879;
        e.surprise = e.surprise_value as f32;
        let bank = Bank {
            dim: DIM,
            entries: vec![e],
            matrix: unit(0.9),
        };
        let r = rank(&bank, &unit(1.0), &params("", 3), None, &[], Some(3));
        assert_eq!(r.comps["a"]["surprise"], json!(0.6854406297206879));
    }
}
