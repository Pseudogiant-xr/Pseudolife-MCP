//! `memory_consolidation_candidates` (spec CC1-CC9): read-only clusters of
//! near-duplicate memories. `mcp_server.memory_consolidation_candidates` →
//! `service.consolidation_candidates` (`service.py:7294-7460`) →
//! `memory/consolidation.py` `cluster_candidates` (130-189).
//!
//! The query anchor runs `CMS.retrieve` (`search::rank`, with its access
//! accrual) and the episode anchor walks the resident bank; candidates are
//! the entries a correction could address, clustered greedily by cosine.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::bank::{Bank, Entry};
use crate::config::MemoryConfig;
use crate::mcp::dispatch::{ToolCall, ToolError, ToolFuture};
use crate::search::{self, Bm25Knobs, Params, RerankKnobs};
use crate::service::Ready;
use crate::store::round4;

fn internal(e: impl std::fmt::Display) -> ToolError {
    ToolError::Internal(anyhow::anyhow!(e.to_string()))
}

/// The tools this module serves on `/mcp` (`mcp::dispatch::registry`).
pub fn mcp_tools() -> Vec<(&'static str, crate::mcp::dispatch::ToolFn)> {
    vec![(
        "memory_consolidation_candidates",
        mcp_memory_consolidation_candidates,
    )]
}

/// A bound positive integer; past `usize`, the largest.
fn count_arg(a: &Map<String, Value>, k: &str, default: usize) -> usize {
    a.get(k).map_or(default, |v| {
        v.as_u64()
            .map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX))
    })
}

fn strings(v: Option<&Value>) -> Option<Vec<String>> {
    v.and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    })
}

/// `consolidation._cosine` (`consolidation.py:72-83`): torch's float32 dot
/// over the float32 norms, 0.0 when either norm is zero. Vectors of
/// different lengths fail, as `torch.dot` raises.
fn cosine(a: &[f32], b: &[f32]) -> Result<f64, String> {
    if a.len() != b.len() {
        return Err(format!(
            "inconsistent tensor size, expected tensor [{}] and src [{}] to have the same number \
             of elements, but got {} and {} elements respectively",
            a.len(),
            b.len(),
            a.len(),
            b.len()
        ));
    }
    let norm = |v: &[f32]| {
        v.iter()
            .map(|&x| f64::from(x) * f64::from(x))
            .sum::<f64>()
            .sqrt() as f32
    };
    let (an, bn) = (f64::from(norm(a)), f64::from(norm(b)));
    if an == 0.0 || bn == 0.0 {
        return Ok(0.0);
    }
    let dot = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| f64::from(x) * f64::from(y))
        .sum::<f64>() as f32;
    Ok(f64::from(dot / (an * bn) as f32))
}

/// One kept cluster: member indexes into the bank, in pool order.
struct Cluster {
    members: Vec<usize>,
    cohesion: f64,
    seed_score: f64,
}

/// `cluster_candidates` (`consolidation.py:96-189`): seeds in descending
/// relevance (ties in pool order), members at or above `min_cohesion` to
/// the seed, clusters below `min_cluster_size` released, at most
/// `max_clusters` kept, then sorted stably by `cohesion × size`, largest
/// first.
fn cluster_candidates(
    bank: &Bank,
    candidates: &[(usize, f64)],
    min_cohesion: f64,
    min_cluster_size: usize,
    max_clusters: usize,
) -> Result<Vec<Cluster>, String> {
    let mut ordered: Vec<(usize, (usize, f64))> = candidates.iter().copied().enumerate().collect();
    // `(-score, index)`: -0.0 ties 0.0, as Python's comparison does.
    ordered.sort_by(|a, b| {
        b.1.1
            .partial_cmp(&a.1.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    let emb = |i: usize| -> &Entry { &bank.entries[i] };
    let mut clustered: HashSet<usize> = HashSet::new();
    let mut clusters: Vec<Cluster> = Vec::new();
    for i in 0..ordered.len() {
        if clusters.len() >= max_clusters {
            break;
        }
        if clustered.contains(&i) {
            continue;
        }
        let (seed, seed_score) = ordered[i].1;
        let mut members = vec![seed];
        let mut member_pos = vec![i];
        for (j, &(_, (cand, _))) in ordered.iter().enumerate().skip(i + 1) {
            if clustered.contains(&j) {
                continue;
            }
            if cosine(&emb(seed).embedding, &emb(cand).embedding)? >= min_cohesion {
                members.push(cand);
                member_pos.push(j);
            }
        }
        if members.len() < min_cluster_size {
            continue;
        }
        clustered.extend(member_pos);
        // `_cluster_cohesion`: the mean of every distinct pairwise cosine.
        let mut total = 0.0;
        let mut pairs = 0usize;
        for x in 0..members.len() {
            for y in x + 1..members.len() {
                total += cosine(&emb(members[x]).embedding, &emb(members[y]).embedding)?;
                pairs += 1;
            }
        }
        let cohesion = if pairs > 0 { total / pairs as f64 } else { 0.0 };
        clusters.push(Cluster {
            members,
            cohesion,
            seed_score,
        });
    }
    if !crate::mutants::active("mcp-consolidation-unsorted") {
        clusters.sort_by(|a, b| {
            let (ka, kb) = (
                a.cohesion * a.members.len() as f64,
                b.cohesion * b.members.len() as f64,
            );
            kb.total_cmp(&ka)
        });
    }
    Ok(clusters)
}

fn mcp_memory_consolidation_candidates<'a>(
    app: &'a crate::http::App,
    call: ToolCall<'a>,
) -> ToolFuture<'a> {
    Box::pin(async move {
        let a = call.args;
        let query = a.get("query").and_then(Value::as_str).map(str::to_string);
        let episode = a.get("episode").and_then(Value::as_str).map(str::to_string);
        // `set(x) if x else None`: an empty list is no filter.
        let sources = strings(a.get("sources")).filter(|v| !v.is_empty());
        let tags = strings(a.get("tags")).filter(|v| !v.is_empty());
        let top_k = count_arg(a, "top_k", 20);
        let min_cohesion = a
            .get("min_cohesion")
            .and_then(crate::mcp::binding::float_arg)
            .unwrap_or(0.6);
        let min_cluster_size = count_arg(a, "min_cluster_size", 2);
        let max_clusters = count_arg(a, "max_clusters", 10);
        let ready = app.service.ensure_init().await.map_err(internal)?;
        let mut out = candidates(
            &app.service,
            &ready,
            CandidateArgs {
                query,
                episode,
                sources,
                tags,
                top_k: i64::try_from(top_k).unwrap_or(i64::MAX),
                min_cohesion,
                min_cluster_size,
                max_clusters,
            },
        )
        .await?;
        if out["count"] == 0 && out["episode"].as_str().is_some_and(|id| !id.is_empty()) {
            out["note"] = json!(
                "No clusters found. The episode filter limits candidates to one full episode ID."
            );
        }
        Ok(out)
    })
}

/// `service.consolidation_candidates`' arguments, as its callers bind them.
pub(crate) struct CandidateArgs {
    pub(crate) query: Option<String>,
    pub(crate) episode: Option<String>,
    /// `set(x) if x else None`: callers pass `None` for an empty list.
    pub(crate) sources: Option<Vec<String>>,
    pub(crate) tags: Option<Vec<String>>,
    /// Python's integer as given (the MCP binder admits only positive ones;
    /// `GET /api/consolidation` passes any): the query anchor's `retrieve`
    /// reads 0 as `memory.top_k`, and the pool keeps `candidates[:top_k]`.
    pub(crate) top_k: i64,
    pub(crate) min_cohesion: f64,
    pub(crate) min_cluster_size: usize,
    pub(crate) max_clusters: usize,
}

/// `service.consolidation_candidates`: the anchor's actionable candidates,
/// verified against the bank, clustered.
pub(crate) async fn candidates(
    svc: &crate::service::Service,
    ready: &std::sync::Arc<Ready>,
    args: CandidateArgs,
) -> Result<Value, ToolError> {
    let CandidateArgs {
        query,
        episode,
        sources,
        tags,
        top_k,
        min_cohesion,
        min_cluster_size,
        max_clusters,
    } = args;
    let ws = ready.write.clone().lock_owned().await;

    let query_anchor = query.as_deref().is_some_and(|q| !q.is_empty());
    let episode_anchor = episode.as_deref().is_some_and(|e| !e.is_empty());
    if !query_anchor && !episode_anchor {
        return Ok(json!({"query": null, "episode": null, "count": 0, "clusters": []}));
    }
    // `retrieve`'s `k = top_k or self.config.top_k`; a negative width
    // fails in the band's `torch.topk`, whose message Python answers.
    let retrieve_k = match top_k {
        0 => svc.config.memory.top_k.max(0) as usize,
        n if n < 0 => {
            if query_anchor {
                return Err(internal("selected index k out of range"));
            }
            0
        }
        n => usize::try_from(n).unwrap_or(usize::MAX),
    };
    let qv = if query_anchor {
        let embedder = ready.embedder.clone();
        let q = query.clone().unwrap_or_default();
        let cache = svc.config.embedding.cache_size;
        Some(
            tokio::task::spawn_blocking(move || {
                crate::read::embed_cache::encode_query(&embedder, &q, cache)
            })
            .await
            .map_err(internal)?
            .map_err(internal)?,
        )
    } else {
        None
    };

    // The pool and the clustering run on the blocking pool, as the search
    // route's ranking does; `Ready.write` keeps the bank's indexes stable.
    let pool_args = PoolArgs {
        query: query.clone(),
        episode: episode.clone(),
        sources,
        tags,
        top_k: retrieve_k,
    };
    // The anchor's `retrieve` reads the reference pool too: its chunks
    // are dropped as unaddressable, but they count against the
    // reranker's candidate budget.
    let refs = match &qv {
        Some(q) => {
            let (q, mem) = (q.clone(), &svc.config.memory);
            crate::txn::with_client(ready.storage.client(), |db| async move {
                Ok::<_, tokio_postgres::Error>(crate::documents::reference_pool(db, &q, mem).await)
            })
            .await
            .unwrap_or_else(|e| {
                eprintln!("reference pool skipped: {e}");
                Vec::new()
            })
        }
        None => Vec::new(),
    };
    let (r2, cfg) = (ready.clone(), svc.config.memory.clone());
    let (mut candidates, _ws) = ready
        .writes
        .spawn_blocking(move || (pool(&r2, &cfg, qv.as_deref(), &pool_args, &refs), ws))
        .await
        .map_err(internal)?;

    // Filter unavailable rows individually; a read failure keeps them.
    if !candidates.is_empty() && !crate::mutants::active("mcp-consolidation-unverified") {
        let ids: Vec<i64> = {
            let bank = ready.bank.read().expect("bank lock");
            candidates
                .iter()
                .map(|&(i, _)| bank.entries[i].id)
                .collect()
        };
        let lookup = {
            let ids = &ids;
            crate::txn::with_client(ready.storage.client(), |c| async move {
                c.query("SELECT id FROM entries WHERE id = ANY($1)", &[ids])
                    .await
            })
            .await
        };
        match lookup {
            Ok(rows) => {
                let present: HashSet<i64> = rows.iter().map(|r| r.get(0)).collect();
                candidates = candidates
                    .into_iter()
                    .zip(ids)
                    .filter(|(_, id)| present.contains(id))
                    .map(|(c, _)| c)
                    .collect();
            }
            Err(e) => {
                eprintln!("consolidation candidates unverified, storage read failed: {e}");
            }
        }
    }
    // `candidates[:top_k]`: a negative bound drops that many from the end.
    let keep = if top_k >= 0 {
        usize::try_from(top_k).unwrap_or(usize::MAX)
    } else {
        candidates
            .len()
            .saturating_sub(usize::try_from(top_k.unsigned_abs()).unwrap_or(usize::MAX))
    };
    candidates.truncate(keep);

    let r2 = ready.clone();
    let rendered = tokio::task::spawn_blocking(move || {
        render(
            &r2,
            &candidates,
            min_cohesion,
            min_cluster_size,
            max_clusters,
        )
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(json!({
        "query": query,
        "episode": episode,
        "count": rendered.len(),
        "clusters": rendered,
    }))
}

/// The pool's anchor and filters, as bound.
struct PoolArgs {
    query: Option<String>,
    episode: Option<String>,
    sources: Option<Vec<String>>,
    tags: Option<Vec<String>>,
    top_k: usize,
}

/// The candidate pool (`service.py:7352-7410`): the query anchor's
/// addressable hits, else the episode's addressable entries.
fn pool(
    ready: &Ready,
    cfg: &MemoryConfig,
    qv: Option<&[f32]>,
    a: &PoolArgs,
    refs: &[search::RefHit],
) -> Vec<(usize, f64)> {
    let bank = ready.bank.read().expect("bank lock");
    // Every resident id once, the correction path's uniqueness rule.
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for e in &bank.entries {
        *counts.entry(e.id).or_default() += 1;
    }
    let actionable = |e: &Entry| e.superseded_at.is_none() && counts.get(&e.id).copied() == Some(1);
    if let Some(qv) = qv {
        let b = &cfg.bm25;
        let s = &cfg.search;
        let params = Params {
            query: a.query.clone().unwrap_or_default(),
            k: a.top_k,
            sources: a.sources.as_ref().map(|v| v.iter().cloned().collect()),
            tags: a.tags.as_ref().map(|t| {
                crate::read::search_route::normalize_tags(t)
                    .into_iter()
                    .collect()
            }),
            episodes: a
                .episode
                .as_ref()
                .filter(|e| !e.is_empty())
                .map(|e| [e.clone()].into_iter().collect()),
            min_score: Some(0.0),
            default_floor: s.min_score,
            bm25: Bm25Knobs {
                k1: b.k1,
                b: b.b,
                weight: b.weight,
                top_n: b.top_n.max(0) as usize,
                min_norm: b.min_score,
            },
            bm25_enabled: b.enabled,
            hide_superseded: true,
            bands: None,
            band_order: cfg.bands.clone(),
            disable_recency_boost: false,
            recency_boost_enabled: cfg.recency_boost_enabled,
            recency_base_half_life_s: cfg.recency_base_half_life_s,
            pool_multiplier: s.candidate_pool_multiplier,
            fusion_rrf: s.fusion == "rrf",
            fusion_name: s.fusion.clone(),
            timeline_enabled: s.timeline_channel,
            rerank_enabled: cfg.reranker_enabled,
            rerank: RerankKnobs {
                top_n: cfg.reranker.top_n,
                fusion_weight: cfg.reranker.fusion_weight,
                skip_margin: cfg.reranker.skip_margin,
                model_name: cfg.reranker.model_name.clone(),
            },
            count_access: !ready.storage.read_only(),
            now: crate::episodes::now(),
            filters_json: Value::Null,
        };
        let ranked = search::rank(
            &bank,
            qv,
            &params,
            Some(crate::read::search_route::LazyReranker::get()),
            refs,
            cfg.ref_top_k,
        );
        // A reference chunk has no row id, so it is never actionable.
        return ranked
            .hits
            .iter()
            .filter_map(|h| h.entry().map(|i| (i, h.score)))
            .filter(|&(i, _)| actionable(&bank.entries[i]))
            .collect();
    }
    // The episode's entries in band order, one per text.
    let ep = a.episode.as_deref().unwrap_or_default();
    let band_pos = |name: &str| cfg.bands.iter().position(|b| b == name);
    let mut order: Vec<usize> = (0..bank.entries.len())
        .filter(|&i| band_pos(&bank.entries[i].band).is_some())
        .collect();
    order.sort_by_key(|&i| (band_pos(&bank.entries[i].band), i));
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for i in order {
        let e = &bank.entries[i];
        if !actionable(e)
            || e.episode_id.as_deref() != Some(ep)
            || seen.contains(e.text.as_str())
            || a.sources.as_ref().is_some_and(|s| !s.contains(&e.source))
            || a.tags.as_ref().is_some_and(|t| {
                !e.tags
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|x| t.iter().any(|y| y == x))
            })
        {
            continue;
        }
        out.push((i, 1.0));
        seen.insert(e.text.as_str());
    }
    out
}

/// `cluster_candidates` over the pool, rendered (`service.py:7441-7459`):
/// members as `_entry_to_dict` without a score.
fn render(
    ready: &Ready,
    candidates: &[(usize, f64)],
    min_cohesion: f64,
    min_cluster_size: usize,
    max_clusters: usize,
) -> Result<Vec<Value>, String> {
    let bank = ready.bank.read().expect("bank lock");
    let clusters = cluster_candidates(
        &bank,
        candidates,
        min_cohesion,
        min_cluster_size,
        max_clusters,
    )?;
    Ok(clusters
        .iter()
        .map(|c| {
            let members: Vec<Value> = c
                .members
                .iter()
                .map(|&i| {
                    let mut d = search::entry_json(&bank.entries[i], 0.0);
                    if let Value::Object(m) = &mut d {
                        m.shift_remove("score");
                    }
                    d
                })
                .collect();
            json!({
                "cohesion": round4(c.cohesion),
                "seed_score": round4(c.seed_score),
                "size": c.members.len(),
                "members": members,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_is_total_and_bounded() {
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 0.0]).unwrap(), 0.0);
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]).unwrap() - 1.0).abs() < 1e-7);
        assert!(cosine(&[1.0], &[1.0, 0.0]).is_err());
    }
}
