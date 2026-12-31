//! Configuration: config.yaml plus environment (spec section C).
//!
//! The oracle is `pseudolife_memory/utils/config.py::load_config` as the
//! daemon runs it: `MemoryService.__init__` loads the file, writes through
//! `memory.reference`, then applies the MCP overlay (`service.py:844-864`,
//! `_apply_mcp_defaults`). Every refusal the Python daemon raises while doing
//! that is a refusal here. Keys this module reads that Python accepts with
//! any type are type-checked here instead (a declared divergence: Python
//! starts and fails later).

// Wired by main in W1-A.
#![allow(dead_code)]

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Map as JsonMap, Value};
use yaml_rust2::Yaml;
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, TScalarStyle};

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Serve a read-only shadow of an already initialized bank.
    pub read_only: bool,
    pub memory: MemoryConfig,
    pub time: TimeConfig,
    pub embedding: EmbeddingConfig,
    pub coordination: CoordinationConfig,
    pub updates: UpdatesConfig,
    /// `memory.dream`.
    pub dream: DreamConfig,
    /// `memory.deep_dream` (`utils/config.py` `DeepDreamConfig`): the keys
    /// the daemon reads. Beside `memory`, not in it, so that [`BootConfig`]
    /// can hold `memory` without it.
    pub deep_dream: DeepDreamConfig,
    /// The dotted leaves config.yaml set when it was loaded, as YAML typed
    /// them (`_user_yaml_leaves`, with values). Python's dataclasses keep a
    /// set value uncoerced, and `/api/config` serves the running value.
    pub user_leaves: JsonMap<String, Value>,
    pub memory_policy: MemoryPolicyConfig,
}

/// The configuration as the daemon started with it: [`Config`] without the
/// groups a Console save changes while the daemon runs. `dream` and
/// `deep_dream` are read from `Service::runtime_config`, one snapshot per
/// run, so a reader that would miss a save does not compile. (A few settings
/// in `memory` are live too: `config_io::apply_live` names them.)
#[derive(Debug, Clone, PartialEq)]
pub struct BootConfig {
    pub read_only: bool,
    pub memory: MemoryConfig,
    pub time: TimeConfig,
    pub embedding: EmbeddingConfig,
    pub coordination: CoordinationConfig,
    pub updates: UpdatesConfig,
    pub memory_policy: MemoryPolicyConfig,
}

impl From<Config> for BootConfig {
    fn from(config: Config) -> Self {
        // Every group is named: a new one compiles only once it is placed.
        let Config {
            read_only,
            memory,
            time,
            embedding,
            coordination,
            updates,
            dream: _,
            deep_dream: _,
            user_leaves: _,
            memory_policy,
        } = config;
        BootConfig {
            read_only,
            memory,
            time,
            embedding,
            coordination,
            updates,
            memory_policy,
        }
    }
}

/// `MemoryPolicyConfig` (utils/config.py:1371-1408): the standing memory
/// policy the session-start hooks serve, and an optional A/B arm list.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryPolicyConfig {
    pub variant: String,
    pub ab_arms: Vec<String>,
}

impl Default for MemoryPolicyConfig {
    fn default() -> Self {
        MemoryPolicyConfig {
            variant: "compact".into(),
            ab_arms: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MemoryConfig {
    pub top_k: i64,
    pub hide_superseded: bool,
    pub search_confidence_floor: f64,
    pub recency_boost_enabled: bool,
    pub recency_base_half_life_s: f64,
    pub preset: String,
    pub bands: Vec<String>,
    pub band_specs: Vec<StartupBandSpec>,
    pub surprise_threshold: f64,
    pub meta_filter_enabled: bool,
    pub cortex_auto_promote: bool,
    pub cortex_promote_confidence: f64,
    pub retention_boost: f64,
    pub search: SearchConfig,
    pub bm25: Bm25Config,
    pub reranker_enabled: bool,
    pub reranker: RerankerConfig,
    pub cortex: CortexConfig,
    pub mcp: McpConfig,
    pub traces_enabled: bool,
    /// `memory.retrieval_log.enabled` (default on): with dreaming, it decides
    /// whether the sweep thread starts and parses its interval.
    pub retrieval_log_enabled: bool,
    /// `memory.retrieval_log.use_window_seconds`: how far back a dereference
    /// credits the search that served it.
    pub retrieval_log_use_window_seconds: f64,
    pub retrieval_retention_days: f64,
    /// `memory.lessons.enabled` (default on): gates the correction signal a
    /// user-origin supersession records (`service.py:4961`).
    pub lessons_enabled: bool,
    /// `memory.lessons.top_k` (5): width when a lesson search omits it.
    pub lessons_top_k: i64,
    /// `memory.lessons.min_confidence` (0.0): `lesson_search`'s score floor.
    pub lessons_min_confidence: f64,
    /// `memory.lessons.infer_outcomes` (on) and `infer_outcomes_max_signals`
    /// (3): whether `dream_status` counts sessions awaiting outcome inference.
    pub lessons_infer_outcomes: bool,
    pub lessons_infer_outcomes_max_signals: i64,
    /// `memory.lessons.synthesize_in_dream` (on): whether the dream pass
    /// runs lesson synthesis (`dream/lessons.rs`).
    pub lessons_synthesize_in_dream: bool,
    /// `memory.lessons.signal_retention_days` (3650) and `signal_retry_days`
    /// (30): the synthesis prune cutoff and the pending-signal retry window.
    pub lessons_signal_retention_days: i64,
    pub lessons_signal_retry_days: i64,
    /// `memory.lessons.synthesis_dedup_min_similarity` (0.88; 0 disables).
    pub lessons_synthesis_dedup_min_similarity: f64,
    /// `memory.lessons.briefing_min_score` (0.45): the cosine between the
    /// session's project name and a lesson that the session-start briefing
    /// needs before it shows the lesson (issue #1515), unless the lesson is
    /// the project's own by its `episode:` provenance (issue #2269), which
    /// admits it whatever its cosine; so since v62 the floor decides only
    /// lessons with no recorded project of this session's. Set midway between
    /// two measurements of 11 December 2026 with the default embedder,
    /// through `memory_lesson_search`: the highest score any other
    /// project's lesson reached against a name was about 0.41 (the
    /// maintainer's bank, several thousand lessons: 0.408 against "t3code",
    /// 0.402 against "Downloads"; 0.29 in a synthetic 3,980-lesson bank),
    /// and the lowest best score of a project's own related lessons was
    /// 0.488 (a multi-word synthetic name; real projects' own lessons
    /// scored 0.53-0.64). Tied to that embedder: another model's scores
    /// need their own floor. A default to revisit with more real-bank data.
    pub lessons_briefing_min_score: f64,
    /// `memory.lessons.synthesis_max_signals` (200; 0 drains everything).
    pub lessons_synthesis_max_signals: i64,
    /// `memory.lessons.rule_mode` (off): every signal under the rule contract.
    pub lessons_rule_mode: bool,
    /// `memory.graph_insight` (`GraphInsightConfig`): the dream's
    /// graph-insight refresh (`graph_insight.rs`).
    pub graph_insight: GraphInsightConfig,
    /// `memory.scopes` (`ScopesConfig`): source tags that never become
    /// projects, and fine-grained sources rolled up to an umbrella.
    pub scopes_exclude: Vec<String>,
    pub scopes_rollup: Vec<(String, String)>,
    /// `memory.delete_confirm_threshold` (20): a memory-scope forget matching
    /// more entries is refused unless confirmed; zero or less disables it.
    pub delete_confirm_threshold: i64,
    pub compaction_enabled: bool,
    pub compaction_keep_per_slot: i64,
    pub compaction_min_age_days: f64,
    /// `memory.recall` (`utils/config.py` `RecallConfig`).
    pub recall: RecallConfig,
    /// `memory.reference` (`utils/config.py` `ReferenceConfig`): the
    /// document store's chunking and the reference pool's fallback size.
    pub reference: ReferenceConfig,
    /// `memory.ref_top_k` (3): reference chunks a memory search appends;
    /// `None` is a YAML null (`ref_pool[:None]`: no cap).
    pub ref_top_k: Option<i64>,
}

/// `ReferenceConfig` (`utils/config.py:131-139`): the keys the daemon reads
/// (`persist_dir` and `collection_name` name the pre-v57 chromadb store,
/// which only the Python daemon's one-time import reads).
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceConfig {
    pub chunk_size: i64,
    pub chunk_overlap: i64,
    /// The pool read's LIMIT when `ref_top_k` is 0 or null (`top_k or
    /// max_results`); `None` is a value Python cannot convert to an integer.
    pub max_results: Option<i64>,
    /// Original value for the lenient-read diagnostic.
    pub max_results_raw: Value,
    /// `memory.reference.ingest_roots`: the directories `document_ingest`
    /// reads from, beside `PSEUDOLIFE_DAEMON_DOCUMENT_ROOTS`
    /// (`document_roots.rs`). The Rust daemon's own key: none by default.
    pub ingest_roots: Vec<String>,
}

impl Default for ReferenceConfig {
    fn default() -> Self {
        ReferenceConfig {
            chunk_size: 512,
            chunk_overlap: 64,
            max_results: Some(5),
            max_results_raw: Value::from(5),
            ingest_roots: Vec::new(),
        }
    }
}

/// `GraphInsightConfig` (`utils/config.py:914-925`): the communities and
/// digest every dream run refreshes. `algorithm` is read and kept; Python
/// takes `leiden` only when graspologic is importable, which no install
/// provides, and this daemon always runs its Louvain (`graph_insight.rs`).
/// `betweenness_sample` is read and kept; this daemon's betweenness is exact
/// at every size (Option B).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphInsightConfig {
    pub enabled: bool,
    pub algorithm: String,
    pub resolution: f64,
    pub max_community_fraction: f64,
    pub god_nodes_top_n: i64,
    pub surprises_top_n: i64,
    pub questions_top_n: i64,
    pub betweenness_sample: i64,
}

impl Default for GraphInsightConfig {
    fn default() -> Self {
        GraphInsightConfig {
            enabled: true,
            algorithm: "louvain".into(),
            resolution: 1.0,
            max_community_fraction: 0.25,
            god_nodes_top_n: 10,
            surprises_top_n: 10,
            questions_top_n: 7,
            betweenness_sample: 200,
        }
    }
}

/// `DeepDreamConfig` (`utils/config.py:513-720`): the switches
/// `graph_review`'s automation accounting reads (`service.py:7880-7884`),
/// the need signal, judge modes and gates `dream_status` reports
/// (`service_dream.py:3677-3819`), and the knobs `memory_dream(action=
/// "deep")` reads (`service_dream.py:3355-3675`).
#[derive(Debug, Clone, PartialEq)]
pub struct DeepDreamConfig {
    pub judges_enabled: bool,
    pub analyzer_file_duplicates: bool,
    pub auto_min_new_entities: i64,
    pub auto_interval_days: f64,
    pub review_queue_alert_pending: i64,
    pub review_queue_alert_age_days: f64,
    pub review_queue_alert_min_pending: i64,
    pub judge_mode: String,
    pub link_judge_mode: String,
    pub junk_judge_mode: String,
    pub curation_judge_mode: String,
    pub candidate_judge_mode: String,
    pub judge_accept_min_confidence: f64,
    pub judge_reject_min_confidence_2: f64,
    pub link_two_vote_min_confidence: f64,
    pub min_similarity: f64,
    pub top_k_candidates: i64,
    pub max_context_snippets: i64,
    pub auto_apply_safe: bool,
    pub min_entity_mentions: i64,
    pub max_fallback_mentions: i64,
    pub merge_min_similarity: f64,
    pub junk_max_degree: i64,
    pub max_support_overlap: f64,
    pub snippet_max_chars: i64,
    pub snapshot_keep: i64,
    pub curation_min_similarity: f64,
    pub curation_top_k: i64,
    pub orphan_sweep: bool,
    pub orphan_min_age_days: f64,
    pub orphan_max_per_apply: i64,
    // The merge judge's knobs (`service_dream.py:3849-5002`).
    pub auto_tick: bool,
    pub judge_batch: i64,
    pub judge_snippet_max_chars: i64,
    pub judge_reject_min_confidence: f64,
    /// `str | None` knobs: `None` is YAML null (the Console's clear).
    pub judge_url: Option<String>,
    pub judge_model: Option<String>,
    pub judge_second_opinion: bool,
    pub judge_second_model: Option<String>,
    pub judge_second_url: Option<String>,
    pub judge_tiebreak_mode: String,
    pub judge_third_model: Option<String>,
    pub judge_third_url: Option<String>,
    // The review-queue judges' gates (`utils/config.py:663-700`).
    pub link_accept_min_confidence: f64,
    pub link_reject_min_confidence: f64,
    pub link_judge_two_vote: String,
    pub junk_keep_min_confidence: f64,
    pub junk_delete_min_confidence: f64,
    pub junk_max_auto_degree: i64,
    pub curation_distinct_min_confidence: f64,
    pub curation_forget_min_confidence: f64,
    pub curation_rejudge_days: f64,
    pub candidate_min_confidence: f64,
    pub candidate_rejudge_days: f64,
    /// `dataclasses.asdict(DeepDreamConfig)` as Python holds it: every field
    /// at its default, overlaid with the YAML value as YAML typed it (Python
    /// does not coerce), which the review fingerprints sign
    /// (`review_judgments.signed_deep_dream`).
    pub as_dict: JsonMap<String, Value>,
}

/// `DeepDreamConfig`'s fields and defaults in declaration order
/// (`utils/config.py:513-720`), as `dataclasses.asdict` holds them.
pub fn deep_dream_defaults() -> JsonMap<String, Value> {
    let s = |v: &str| Value::from(v);
    let fields: Vec<(&str, Value)> = vec![
        ("min_similarity", Value::from(0.55)),
        ("top_k_candidates", Value::from(50)),
        ("max_context_snippets", Value::from(3)),
        ("auto_apply_safe", Value::from(true)),
        ("min_entity_mentions", Value::from(2)),
        ("max_fallback_mentions", Value::from(30)),
        ("merge_min_similarity", Value::from(0.9)),
        ("junk_max_degree", Value::from(1)),
        ("max_support_overlap", Value::from(0.8)),
        ("snippet_max_chars", Value::from(240)),
        ("snapshot_keep", Value::from(10)),
        ("curation_min_similarity", Value::from(0.8)),
        ("curation_top_k", Value::from(20)),
        ("auto_tick", Value::from(true)),
        ("auto_min_new_entities", Value::from(150)),
        ("auto_interval_days", Value::from(7.0)),
        ("review_queue_alert_pending", Value::from(500)),
        ("review_queue_alert_age_days", Value::from(14.0)),
        ("review_queue_alert_min_pending", Value::from(100)),
        ("judge_mode", s("shadow")),
        ("judge_batch", Value::from(8)),
        ("judge_snippet_max_chars", Value::from(240)),
        ("judge_reject_min_confidence", Value::from(0.8)),
        ("judge_url", s("")),
        ("judge_model", s("")),
        ("judges_enabled", Value::from(true)),
        ("judge_second_opinion", Value::from(true)),
        ("judge_second_model", s("")),
        ("judge_second_url", s("")),
        ("judge_reject_min_confidence_2", Value::from(0.7)),
        ("judge_accept_min_confidence", Value::from(0.6)),
        ("judge_tiebreak_mode", s("shadow")),
        ("judge_third_model", s("")),
        ("judge_third_url", s("")),
        ("link_judge_mode", s("shadow")),
        ("link_accept_min_confidence", Value::from(0.8)),
        ("link_reject_min_confidence", Value::from(0.8)),
        ("link_judge_two_vote", s("shadow")),
        ("link_two_vote_min_confidence", Value::from(0.7)),
        ("junk_judge_mode", s("shadow")),
        ("junk_keep_min_confidence", Value::from(0.8)),
        ("junk_delete_min_confidence", Value::from(0.85)),
        ("junk_max_auto_degree", Value::from(2)),
        ("curation_judge_mode", s("shadow")),
        ("curation_distinct_min_confidence", Value::from(0.8)),
        ("curation_forget_min_confidence", Value::from(0.9)),
        ("curation_rejudge_days", Value::from(30.0)),
        ("candidate_judge_mode", s("off")),
        ("candidate_min_confidence", Value::from(0.6)),
        ("candidate_rejudge_days", Value::from(30.0)),
        ("analyzer_file_duplicates", Value::from(true)),
        ("orphan_sweep", Value::from(false)),
        ("orphan_min_age_days", Value::from(7.0)),
        ("orphan_max_per_apply", Value::from(50)),
    ];
    fields
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
}

impl Default for DeepDreamConfig {
    fn default() -> Self {
        Self {
            judges_enabled: true,
            analyzer_file_duplicates: true,
            auto_min_new_entities: 150,
            auto_interval_days: 7.0,
            review_queue_alert_pending: 500,
            review_queue_alert_age_days: 14.0,
            review_queue_alert_min_pending: 100,
            judge_mode: "shadow".into(),
            link_judge_mode: "shadow".into(),
            junk_judge_mode: "shadow".into(),
            curation_judge_mode: "shadow".into(),
            candidate_judge_mode: "off".into(),
            judge_accept_min_confidence: 0.6,
            judge_reject_min_confidence_2: 0.7,
            link_two_vote_min_confidence: 0.7,
            min_similarity: 0.55,
            top_k_candidates: 50,
            max_context_snippets: 3,
            auto_apply_safe: true,
            min_entity_mentions: 2,
            max_fallback_mentions: 30,
            merge_min_similarity: 0.90,
            junk_max_degree: 1,
            max_support_overlap: 0.8,
            snippet_max_chars: 240,
            snapshot_keep: 10,
            curation_min_similarity: 0.80,
            curation_top_k: 20,
            orphan_sweep: false,
            orphan_min_age_days: 7.0,
            orphan_max_per_apply: 50,
            auto_tick: true,
            judge_batch: 8,
            judge_snippet_max_chars: 240,
            judge_reject_min_confidence: 0.8,
            judge_url: Some(String::new()),
            judge_model: Some(String::new()),
            judge_second_opinion: true,
            judge_second_model: Some(String::new()),
            judge_second_url: Some(String::new()),
            judge_tiebreak_mode: "shadow".into(),
            judge_third_model: Some(String::new()),
            judge_third_url: Some(String::new()),
            link_accept_min_confidence: 0.8,
            link_reject_min_confidence: 0.8,
            link_judge_two_vote: "shadow".into(),
            junk_keep_min_confidence: 0.8,
            junk_delete_min_confidence: 0.85,
            junk_max_auto_degree: 2,
            curation_distinct_min_confidence: 0.8,
            curation_forget_min_confidence: 0.9,
            curation_rejudge_days: 30.0,
            candidate_min_confidence: 0.6,
            candidate_rejudge_days: 30.0,
            as_dict: deep_dream_defaults(),
        }
    }
}

/// `RecallConfig` (`utils/config.py:969-1029`): the `memory_recall` walk.
#[derive(Debug, Clone, PartialEq)]
pub struct RecallConfig {
    pub driver: String,
    pub default_hops: i64,
    pub default_top_k: i64,
    pub max_entities: i64,
    pub hub_gate: bool,
    pub hub_percentile: f64,
    pub hub_floor: i64,
    pub expand_budget: i64,
    pub max_searches_per_hop: i64,
    pub max_total_searches: i64,
    pub time_budget_seconds: f64,
    pub skip_part_of_expansion: bool,
}

impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            driver: "mechanical".into(),
            default_hops: 3,
            default_top_k: 5,
            max_entities: 50,
            hub_gate: true,
            hub_percentile: 95.0,
            // Bench-tuned with the hub gate (graphify-derived), as in Python.
            hub_floor: 8,
            expand_budget: 0,
            // The three search caps were measured 2026-09-04 with
            // `evals/recall_fanout_bench.py` on a restored copy of the live
            // bank (1,296 entries, 5,504 entities; 20 relational questions,
            // CPU, top_k=6, hops=3; `evals/results/recall-fanout-cap-20260904.json`).
            // Uncapped, a recall issued a mean of 89.15 searches and took
            // 25.25 s; at 6 per hop, 12.40 searches and 4.166 s with no
            // expected target lost. 31 = 1 + 6 x 5 hops, so the ceiling never
            // cuts a request the tool accepts. 20 s sits above the 7.51 s
            // worst capped call.
            max_searches_per_hop: 6,
            max_total_searches: 31,
            time_budget_seconds: 20.0,
            skip_part_of_expansion: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StartupBandSpec {
    pub name: String,
    pub max_entries: usize,
    pub retention_policy: String,
    /// The consolidation cadence (`MIRASBandSpec.update_interval`), served
    /// by `memory_stats` as configured (Python keeps a custom value raw).
    pub update_interval: Value,
}

/// `RerankerConfig` (utils/config.py:208-252), the keys the search reads.
#[derive(Debug, Clone, PartialEq)]
pub struct RerankerConfig {
    pub model_name: String,
    pub top_n: i64,
    pub fusion_weight: f64,
    pub skip_margin: f64,
}

impl Default for RerankerConfig {
    fn default() -> Self {
        RerankerConfig {
            model_name: crate::onnx_artifacts::provision::RERANKER_MODEL.to_string(),
            top_n: 20,
            fusion_weight: 0.7,
            skip_margin: 0.0,
        }
    }
}

/// `CortexConfig` (utils/config.py:692-743), the keys the reads and the
/// fact writer use. The writer's three are read once when the store is built
/// (`service.py:1568-1573`).
#[derive(Debug, Clone, PartialEq)]
pub struct CortexConfig {
    pub enabled: bool,
    pub search_first: bool,
    pub guard_min_score: f64,
    pub read_tracking: bool,
    pub pin_constraints: bool,
    /// A weaker-tier or below-margin conflicting write parks as a contender
    /// instead of superseding; off is pure newer-wins.
    pub protect_provenance: bool,
    pub supersede_confidence_margin: f64,
    pub reinforce_rate: f64,
    /// `dream_slot_match_threshold` (0.0, off): the dream's slot resolver.
    pub dream_slot_match_threshold: f64,
}

impl Default for CortexConfig {
    fn default() -> Self {
        CortexConfig {
            enabled: true,
            search_first: true,
            guard_min_score: 0.2,
            read_tracking: true,
            pin_constraints: true,
            protect_provenance: true,
            supersede_confidence_margin: 0.15,
            reinforce_rate: 0.34,
            dream_slot_match_threshold: 0.0,
        }
    }
}

/// `TimeConfig` (utils/config.py:1308): `relative_age` adds the human `age`
/// to served canonical facts.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeConfig {
    pub relative_age: bool,
}

impl Default for TimeConfig {
    fn default() -> Self {
        TimeConfig { relative_age: true }
    }
}

/// `McpConfig` (utils/config.py:1158-1202): what an agent pays per call.
#[derive(Debug, Clone, PartialEq)]
pub struct McpConfig {
    pub compact_payloads: bool,
    pub entry_text_chars: i64,
}

impl Default for McpConfig {
    fn default() -> Self {
        McpConfig {
            compact_payloads: true,
            // 1,200 code points (about 300 tokens), raised from 600 on
            // 7 December 2026 by the maintainer's decision: in long entries
            // such as assistant replies the answer often sits past the first
            // 600, and an agent that never calls memory_get misses it.
            entry_text_chars: 1200,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchConfig {
    pub min_score: f64,
    pub fusion: String,
    pub candidate_pool_multiplier: i64,
    pub contiguity_neighbors: i64,
    pub timeline_channel: bool,
    pub stale_policy: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bm25Config {
    pub enabled: bool,
    pub k1: f64,
    pub b: f64,
    pub weight: f64,
    pub top_n: i64,
    pub min_score: f64,
    pub cortex_enabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EmbeddingConfig {
    pub model_name: String,
    pub device: String,
    pub backend: String,
    pub query_prefix: String,
    pub max_seq_length: i64,
    pub onnx_file_name: String,
    pub batch_size: i64,
    pub cache_size: i64,
    pub cpu_dtype: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CoordinationConfig {
    pub enabled: bool,
    pub wake: WakeConfig,
    // W2-F: the board's admission lists, audit window and maintainer cap.
    pub awareness_limit: i64,
    pub allowed_principals: Vec<String>,
    pub daemon_notice_principals: Vec<String>,
    pub maintainer_principals: Vec<String>,
    /// v59: environment principals that are someone else's, not the bank
    /// owner's (`coordination.not_owner_principals`, config.yaml only).
    pub not_owner_principals: Vec<String>,
    pub audit_retention_days: i64,
    pub maintainer_per_recipient_per_hour: i64,
    /// `coordination.maintainer.rp_id` and `.origin` ("" unset): the
    /// Console host a maintainer passkey is bound to, and its exact origin.
    pub maintainer_rp_id: String,
    pub maintainer_origin: String,
}

/// Field order is Python `WakeConfig`'s (`utils/config.py:1418-1423`).
#[derive(Debug, Clone, PartialEq)]
pub struct WakeConfig {
    pub per_recipient_per_hour: i64,
    pub urgent_per_sender_per_hour: i64,
    pub nightly_total: i64,
    pub fan_out_stagger_seconds: i64,
    pub active_seconds: i64,
    pub authority_per_sender_per_hour: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpdatesConfig {
    pub check_releases: bool,
    pub unattended_clients: bool,
    pub unattended_daemon: bool,
    pub check_interval_seconds: i64,
}

/// The `memory.dream` keys `resolve_endpoints` reads to decide whether an
/// extractor is configured (`memory/dream.py:1984-2038`).
#[derive(Debug, Clone, PartialEq)]
pub struct DreamConfig {
    /// A new identity on each live settings change, even if the next save
    /// restores the old values. The unit value keeps settings equality
    /// independent of the identity used by the extractor retry timer.
    pub(crate) revision: std::sync::Arc<()>,
    pub enabled: bool,
    pub extractor_source: String,
    pub extractor_base_url: Option<String>,
    pub extractor_model: Option<String>,
    pub fallback_base_url: Option<String>,
    pub fallback_model: Option<String>,
    pub extractor_model_override: Option<String>,
    /// `float(sweep_interval_seconds)` succeeds (`mcp_server.py:3268`).
    pub sweep_interval_ok: bool,
    pub sweep_interval_seconds: f64,
    pub runs_keep: i64,
    pub extractor_api_key: Option<String>,
    /// `extractor_reasoning_effort`: sent as `reasoning_effort` to the
    /// primary only (`memory/dream.py:2192-2204`).
    pub extractor_reasoning_effort: Option<String>,
    pub extractor_max_tokens: i64,
    /// `extractor_cache_prompt` (`bool | None`, default false): `None`
    /// leaves the field out of the request body (`memory/dream.py:2181-2189`).
    pub extractor_cache_prompt: Option<bool>,
    pub extractor_timeout_seconds: f64,
    pub fallback_api_key: Option<String>,
    pub extractor_mode: String,
    /// `None` (default) consolidates every source not in `exclude_sources`.
    pub eligible_sources: Option<Vec<String>>,
    pub exclude_sources: Vec<String>,
    pub min_batch: i64,
    pub idle_seconds: f64,
    pub max_batch: i64,
    pub digest_enabled: bool,
    pub digest_max_per_cycle: i64,
    /// `digest_context_chars` (24000): the map-reduce split per call;
    /// `digest_target_chars` (1200): the prompt's length target.
    pub digest_context_chars: i64,
    pub digest_target_chars: i64,
    /// The consolidation pass (`service_dream.py:_dream_run_locked`).
    pub stall_notice: bool,
    /// `stall_repeat_hours` (6): how often an ongoing stall is announced
    /// again (validated greater than 0 at load).
    pub stall_repeat_hours: f64,
    pub quarantine_low_trust: bool,
    pub trusted_sources: Vec<String>,
    pub assistant_claims: String,
    pub extract_relations: bool,
    pub min_relation_confidence: f64,
    pub relation_quarantine_below: f64,
    pub retype_quarantined_max: i64,
    pub write_dedup_min_jaccard: f64,
    pub alias_candidate_min_cosine: f64,
    pub known_facts_window: i64,
    /// The members hint's line budget (`dream::members_hint`, #2352 step
    /// 3): 0 (the default) leaves the extractor prompt unchanged. Off until
    /// the extractor ladder's set probe passes with it on. Prerequisites for
    /// turning it on: #2376 (the hint can push a small extractor past its
    /// context) and #2377 (forgetting a note can retire a whole list: the
    /// hint asks for an exact add on a passing mention, and that confirm
    /// traces the slot to the note).
    pub known_members_window: i64,
    pub literal_gate: String,
    pub literal_gate_scope: String,
    pub span_gate: String,
    pub chronicle: bool,
}

impl Config {
    /// Every value this port reads, under its Python dotted path, for the
    /// harness's config differential (`PSEUDOLIFE_DAEMON_DUMP_CONFIG`).
    pub fn dump(&self) -> serde_json::Value {
        let m = &self.memory;
        let (s, b, e, c, u, d) = (
            &m.search,
            &m.bm25,
            &self.embedding,
            &self.coordination,
            &self.updates,
            &self.dream,
        );
        let mut dump = serde_json::json!({
            "memory.top_k": m.top_k,
            "memory.hide_superseded": m.hide_superseded,
            "memory.search_confidence_floor": m.search_confidence_floor,
            "memory.recency_boost_enabled": m.recency_boost_enabled,
            "memory.recency_base_half_life_s": m.recency_base_half_life_s,
            "memory.miras.preset": m.preset,
            "memory.miras.bands": m.bands,
            "memory.search.min_score": s.min_score,
            "memory.search.fusion": s.fusion,
            "memory.search.candidate_pool_multiplier": s.candidate_pool_multiplier,
            "memory.search.contiguity_neighbors": s.contiguity_neighbors,
            "memory.search.timeline_channel": s.timeline_channel,
            "memory.bm25.enabled": b.enabled,
            "memory.bm25.k1": b.k1,
            "memory.bm25.b": b.b,
            "memory.bm25.weight": b.weight,
            "memory.bm25.top_n": b.top_n,
            "memory.bm25.min_score": b.min_score,
            "memory.reranker.enabled": m.reranker_enabled,
            "memory.retrieval_log.enabled": m.retrieval_log_enabled,
            "embedding.model_name": e.model_name,
            "embedding.device": e.device,
            "embedding.query_prefix": e.query_prefix,
            "embedding.max_seq_length": e.max_seq_length,
            "coordination.enabled": c.enabled,
            "coordination.wake": c.wake.to_json(),
            "coordination.allowed_principals": c.allowed_principals,
            "updates.check_releases": u.check_releases,
            "updates.unattended_clients": u.unattended_clients,
            "updates.unattended_daemon": u.unattended_daemon,
            "updates.check_interval_seconds": u.check_interval_seconds,
            "memory.dream.enabled": d.enabled,
            "memory.dream.extractor_source": d.extractor_source,
            "memory.dream.extractor_base_url": d.extractor_base_url,
            "memory.dream.extractor_model": d.extractor_model,
            "memory.dream.fallback_base_url": d.fallback_base_url,
            "memory.dream.fallback_model": d.fallback_model,
            "memory.dream.extractor_model_override": d.extractor_model_override,
            "memory_policy.variant": self.memory_policy.variant,
            "memory_policy.ab_arms": self.memory_policy.ab_arms,
        });
        let map = dump.as_object_mut().expect("config dump object");
        for (key, value) in [
            (
                "memory.dream.literal_gate_effective",
                serde_json::json!(d.literal_gate),
            ),
            (
                "memory.dream.span_gate_effective",
                serde_json::json!(d.span_gate),
            ),
            (
                "memory.deep_dream.judge_mode",
                self.deep_dream.as_dict["judge_mode"].clone(),
            ),
            (
                "time.relative_age_effective",
                serde_json::json!(self.time.relative_age),
            ),
            (
                "memory.reference.max_results_effective",
                serde_json::json!(m.reference.max_results),
            ),
        ] {
            map.insert(key.into(), value);
        }
        map.insert(
            "memory.retrieval_log.retention_days".into(),
            serde_json::json!(m.retrieval_retention_days),
        );
        map.insert(
            "memory.compaction.enabled".into(),
            serde_json::json!(m.compaction_enabled),
        );
        map.insert(
            "memory.compaction.keep_per_slot".into(),
            serde_json::json!(m.compaction_keep_per_slot),
        );
        map.insert(
            "memory.compaction.min_age_days".into(),
            serde_json::json!(m.compaction_min_age_days),
        );
        dump.as_object_mut().expect("configuration object").extend(
            serde_json::json!({
                "embedding.backend": e.backend,
                "embedding.onnx_file_name": e.onnx_file_name,
                "embedding.batch_size": e.batch_size,
                "embedding.cache_size": e.cache_size,
                "embedding.cpu_dtype": e.cpu_dtype,
            })
            .as_object()
            .expect("embedding object")
            .clone(),
        );
        dump
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// The daemon refuses to start (exit 1).
    Refused(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Refused(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ConfigError {}

fn refuse(message: impl Into<String>) -> ConfigError {
    ConfigError::Refused(message.into())
}

#[derive(Debug, Clone, PartialEq)]
pub struct DaemonEnv {
    pub read_only: bool,
    pub host: String,
    /// Python `int()` of the variable; the range is checked at bind.
    pub port: i64,
    pub token: Option<String>,
    pub tokens_raw: Option<String>,
    pub trust_bind: bool,
    pub database_url: Option<String>,
    pub release_check_disabled: bool,
    pub plugin_dir: Option<PathBuf>,
    pub build: Option<BuildStamp>,
    /// `PSEUDOLIFE_DAEMON_DOCUMENT_ROOTS`: more documents directories for
    /// `document_ingest` (`document_roots.rs`), read once at startup.
    pub document_roots: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuildStamp {
    pub git_sha: String,
    pub dirty: Option<bool>,
    pub built_at: String,
    pub source: String,
}

// ---------------------------------------------------------------------------
// Defaults (the Python dataclass defaults)
// ---------------------------------------------------------------------------

const DEFAULT_QUERY_PREFIX: &str =
    "Instruct: Given a web search query, retrieve relevant passages that answer the query\nQuery:";

/// `MemoryConfig.recency_base_half_life_s` (`utils/config.py`).
const LIBRARY_HALF_LIFE_S: f64 = 3600.0;
/// The MCP overlay's value (`service.py:_apply_mcp_defaults`).
const MCP_HALF_LIFE_S: f64 = 86400.0;

const CONTINUUM_BANDS: [&str; 8] = [
    "working", "micro", "instant", "fast", "medium", "slow", "archival", "forever",
];
const FUSION_MODES: [&str; 2] = ["weighted_sum", "rrf"];
const MEMORY_POLICY_VARIANTS: [&str; 3] = ["none", "compact", "full_separate_hook"];
const RETIRED_WAKE_KEYS: [&str; 1] = ["nudge_interval_seconds"];
const DEFAULT_PRINCIPAL: &str = "default";
const DAEMON_PRINCIPAL: &str = "daemon";
/// The sections `load_config` tests with `in raw`, in its order.
const SECTIONS: [&str; 9] = [
    "read_only",
    "embedding",
    "memory",
    "context",
    "storage",
    "time",
    "coordination",
    "memory_policy",
    "updates",
];

impl Default for SearchConfig {
    fn default() -> Self {
        SearchConfig {
            min_score: 0.25,
            fusion: "weighted_sum".to_string(),
            candidate_pool_multiplier: 1,
            contiguity_neighbors: 0,
            timeline_channel: false,
            stale_policy: "annotate".into(),
        }
    }
}

impl Default for Bm25Config {
    fn default() -> Self {
        Bm25Config {
            enabled: true,
            k1: 1.5,
            b: 0.75,
            weight: 0.3,
            top_n: 20,
            min_score: 0.1,
            cortex_enabled: false,
        }
    }
}

/// How many notes the default `flat` preset holds. Releases up to 0.34 held
/// 5,250; `migrate_flat_config` keeps that number for its record.
pub(crate) const FLAT_MAX_ENTRIES: usize = 10_000;

impl Default for MemoryConfig {
    fn default() -> Self {
        MemoryConfig {
            top_k: 8,
            hide_superseded: false,
            search_confidence_floor: 0.0,
            recency_boost_enabled: false,
            recency_base_half_life_s: LIBRARY_HALF_LIFE_S,
            preset: "flat".to_string(),
            bands: vec!["flat".to_string()],
            band_specs: vec![StartupBandSpec {
                name: "flat".into(),
                max_entries: FLAT_MAX_ENTRIES,
                retention_policy: "balanced".into(),
                update_interval: Value::from(1_000_000_000),
            }],
            retention_boost: 1.0,
            surprise_threshold: 0.0,
            meta_filter_enabled: false,
            cortex_auto_promote: false,
            cortex_promote_confidence: 0.5,
            search: SearchConfig::default(),
            bm25: Bm25Config::default(),
            reranker_enabled: false,
            reranker: RerankerConfig::default(),
            cortex: CortexConfig::default(),
            mcp: McpConfig::default(),
            traces_enabled: true,
            retrieval_log_enabled: true,
            retrieval_log_use_window_seconds: 3600.0,
            retrieval_retention_days: 365.0,
            lessons_enabled: true,
            lessons_top_k: 5,
            lessons_min_confidence: 0.0,
            lessons_infer_outcomes: true,
            lessons_infer_outcomes_max_signals: 3,
            lessons_synthesize_in_dream: true,
            lessons_signal_retention_days: 3650,
            lessons_signal_retry_days: 30,
            lessons_synthesis_dedup_min_similarity: 0.88,
            lessons_briefing_min_score: 0.45,
            lessons_synthesis_max_signals: 200,
            lessons_rule_mode: false,
            graph_insight: GraphInsightConfig::default(),
            scopes_exclude: ["status", "claude", "agent", "correction"]
                .map(String::from)
                .to_vec(),
            scopes_rollup: Vec::new(),
            delete_confirm_threshold: 20,
            compaction_enabled: true,
            compaction_keep_per_slot: 3,
            compaction_min_age_days: 30.0,
            recall: RecallConfig::default(),
            reference: ReferenceConfig::default(),
            ref_top_k: Some(3),
        }
    }
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        EmbeddingConfig {
            model_name: "Qwen/Qwen3-Embedding-0.6B".to_string(),
            device: "cuda".to_string(),
            backend: "torch".to_string(),
            query_prefix: DEFAULT_QUERY_PREFIX.to_string(),
            max_seq_length: 512,
            onnx_file_name: "onnx/model.onnx".to_string(),
            batch_size: 16, // MemoryService MCP overlay, service.py:1106-1107
            cache_size: 1024,
            cpu_dtype: "auto".to_string(),
        }
    }
}

impl Default for WakeConfig {
    fn default() -> Self {
        WakeConfig {
            per_recipient_per_hour: 20,
            urgent_per_sender_per_hour: 6,
            nightly_total: 200,
            fan_out_stagger_seconds: 30,
            active_seconds: 60,
            authority_per_sender_per_hour: 60,
        }
    }
}

impl Default for CoordinationConfig {
    fn default() -> Self {
        CoordinationConfig {
            enabled: true,
            wake: WakeConfig::default(),
            awareness_limit: 5,
            allowed_principals: vec![DEFAULT_PRINCIPAL.to_string()],
            daemon_notice_principals: Vec::new(),
            maintainer_principals: Vec::new(),
            not_owner_principals: Vec::new(),
            audit_retention_days: 90,
            maintainer_per_recipient_per_hour: 30,
            maintainer_rp_id: String::new(),
            maintainer_origin: String::new(),
        }
    }
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        UpdatesConfig {
            check_releases: true,
            unattended_clients: false,
            unattended_daemon: false,
            check_interval_seconds: 6 * 3600,
        }
    }
}

impl Default for DreamConfig {
    fn default() -> Self {
        DreamConfig {
            revision: Default::default(),
            enabled: true,
            extractor_source: "env".to_string(),
            extractor_base_url: None,
            extractor_model: None,
            fallback_base_url: None,
            fallback_model: None,
            extractor_model_override: None,
            sweep_interval_ok: true,
            sweep_interval_seconds: 600.0,
            runs_keep: 50,
            extractor_api_key: None,
            extractor_reasoning_effort: None,
            extractor_max_tokens: 2048,
            extractor_cache_prompt: Some(false),
            extractor_timeout_seconds: 240.0,
            fallback_api_key: None,
            extractor_mode: "auto".to_string(),
            eligible_sources: None,
            exclude_sources: ["consolidation", "reflection", "status", "log", "digest"]
                .map(String::from)
                .to_vec(),
            min_batch: 8,
            idle_seconds: 600.0,
            max_batch: 40,
            digest_enabled: false,
            digest_max_per_cycle: 4,
            digest_context_chars: 24000,
            digest_target_chars: 1200,
            stall_notice: true,
            stall_repeat_hours: 6.0,
            quarantine_low_trust: false,
            trusted_sources: Vec::new(),
            assistant_claims: "contender".into(),
            extract_relations: true,
            min_relation_confidence: 0.2,
            relation_quarantine_below: 0.5,
            retype_quarantined_max: 3,
            write_dedup_min_jaccard: 0.6,
            alias_candidate_min_cosine: 0.7,
            known_facts_window: 0,
            known_members_window: 0,
            literal_gate: "enforce".into(),
            literal_gate_scope: "batch".into(),
            span_gate: "off".into(),
            chronicle: true,
        }
    }
}

impl Default for Config {
    /// No config file: `AppConfig()` plus the MCP overlay.
    fn default() -> Self {
        Config {
            read_only: false,
            memory: MemoryConfig {
                recency_base_half_life_s: MCP_HALF_LIFE_S,
                ..MemoryConfig::default()
            },
            embedding: EmbeddingConfig::default(),
            coordination: CoordinationConfig::default(),
            updates: UpdatesConfig::default(),
            dream: DreamConfig::default(),
            deep_dream: DeepDreamConfig::default(),
            time: TimeConfig::default(),
            user_leaves: JsonMap::new(),
            memory_policy: MemoryPolicyConfig::default(),
        }
    }
}

impl WakeConfig {
    const NAMES: [&'static str; 6] = [
        "per_recipient_per_hour",
        "urgent_per_sender_per_hour",
        "nightly_total",
        "fan_out_stagger_seconds",
        "active_seconds",
        "authority_per_sender_per_hour",
    ];

    fn values(&self) -> [i64; 6] {
        [
            self.per_recipient_per_hour,
            self.urgent_per_sender_per_hour,
            self.nightly_total,
            self.fan_out_stagger_seconds,
            self.active_seconds,
            self.authority_per_sender_per_hour,
        ]
    }

    /// `dataclasses.asdict(WakeConfig)`: keys in field order.
    pub fn to_json(&self) -> Value {
        let mut out = JsonMap::new();
        for (name, value) in Self::NAMES.iter().zip(self.values()) {
            out.insert((*name).to_string(), Value::from(value));
        }
        Value::Object(out)
    }
}

impl DreamConfig {
    /// `bool((primary_url and primary_model) or (fallback_url and
    /// fallback_model))` over `resolve_endpoints(cfg)`: with
    /// `extractor_source == "config"` the config values alone; otherwise each
    /// `PSEUDOLIFE_DREAM_*` variable wins when non-empty. A non-empty
    /// `extractor_model_override` replaces the primary model in both modes.
    pub fn extractor_configured(&self, env: &dyn Fn(&str) -> Option<String>) -> bool {
        let from_config = self.extractor_source == "config";
        let pick = |var: &str, configured: &Option<String>| -> Option<String> {
            if !from_config && let Some(value) = env(var).filter(|v| !v.is_empty()) {
                return Some(value);
            }
            configured.clone()
        };
        let primary_url = pick("PSEUDOLIFE_DREAM_BASE_URL", &self.extractor_base_url);
        let mut primary_model = pick("PSEUDOLIFE_DREAM_MODEL", &self.extractor_model);
        let fallback_url = pick(
            "PSEUDOLIFE_DREAM_FALLBACK_BASE_URL",
            &self.fallback_base_url,
        );
        let fallback_model = pick("PSEUDOLIFE_DREAM_FALLBACK_MODEL", &self.fallback_model);
        if let Some(override_model) = self
            .extractor_model_override
            .as_ref()
            .filter(|v| !v.is_empty())
        {
            primary_model = Some(override_model.clone());
        }
        let truthy = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.is_empty());
        (truthy(&primary_url) && truthy(&primary_model))
            || (truthy(&fallback_url) && truthy(&fallback_model))
    }
}

// ---------------------------------------------------------------------------
// Paths and environment
// ---------------------------------------------------------------------------

/// `(data_dir, config file)`: `PSEUDOLIFE_MCP_DATA_DIR` when non-empty, else
/// `<cwd>/data` (`service.py:844`); `PSEUDOLIFE_MCP_CONFIG` when set, even
/// empty, else `<data_dir>/config.yaml` (`service.py:847-852`,
/// `mcp_server.py:109-111`). An empty `PSEUDOLIFE_MCP_CONFIG` is Python's
/// `Path("")`, which is `.`: a directory, so [`load`] refuses it. The caller
/// creates `data_dir`.
pub fn config_path(env: &dyn Fn(&str) -> Option<String>, cwd: &Path) -> (PathBuf, PathBuf) {
    let data_dir = match env("PSEUDOLIFE_MCP_DATA_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => cwd.join("data"),
    };
    let config = match env("PSEUDOLIFE_MCP_CONFIG") {
        Some(path) if path.is_empty() => PathBuf::from("."),
        Some(path) => PathBuf::from(path),
        None => data_dir.join("config.yaml"),
    };
    (data_dir, config)
}

/// Python's `str.isspace` set: Rust's `White_Space` plus U+001C..U+001F.
fn py_is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn py_strip(s: &str) -> &str {
    s.trim_matches(py_is_space)
}

/// Python `int(text)` for base 10 (ASCII digits only): surrounding
/// whitespace, one sign, single underscores between digits.
fn py_int(text: &str) -> Option<i128> {
    let s = py_strip(text);
    let (negative, digits) = match s.as_bytes().first() {
        Some(b'+') => (false, &s[1..]),
        Some(b'-') => (true, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    let mut value: i128 = 0;
    for c in digits.chars() {
        if c == '_' {
            continue;
        }
        let d = c.to_digit(10)?;
        value = value.checked_mul(10)?.checked_add(i128::from(d))?;
    }
    Some(if negative { -value } else { value })
}

impl DaemonEnv {
    /// The environment `run_daemon` reads (`daemon.py:525-559`), the build
    /// stamp (`daemon.py:_build_stamp`), the release-check off switch
    /// (`release_check.py:119`) and the plugin dir (`plugin_hooks.py:53`).
    /// A port Python's `int()` rejects refuses (exit 1); so does one outside
    /// 0..=65535, which Python only fails on at bind.
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let host = env("PSEUDOLIFE_MCP_HOST").unwrap_or_else(|| "127.0.0.1".to_string());
        let port = match env("PSEUDOLIFE_MCP_PORT") {
            None => 8765,
            Some(raw) => match py_int(&raw) {
                Some(value) => i64::try_from(value)
                    .map_err(|_| refuse(format!("PSEUDOLIFE_MCP_PORT {raw:?} is out of range")))?,
                None => {
                    return Err(refuse(format!(
                        "PSEUDOLIFE_MCP_PORT {raw:?} is not an integer"
                    )));
                }
            },
        };
        let non_empty = |name: &str| env(name).filter(|v| !v.is_empty());
        let trust_bind = matches!(
            env("PSEUDOLIFE_MCP_TRUST_BIND")
                .unwrap_or_default()
                .to_lowercase()
                .as_str(),
            "1" | "true" | "yes" | "on"
        );
        let release_check_disabled =
            env("PSEUDOLIFE_RELEASE_CHECK").is_some_and(|v| py_strip(&v) == "0");
        let build = non_empty("PSEUDOLIFE_BUILD_GIT_SHA").map(|git_sha| BuildStamp {
            git_sha,
            dirty: match py_strip(&env("PSEUDOLIFE_BUILD_DIRTY").unwrap_or_default())
                .to_lowercase()
                .as_str()
            {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
            built_at: env("PSEUDOLIFE_BUILD_TIME").unwrap_or_else(|| "unknown".to_string()),
            source: non_empty("PSEUDOLIFE_BUILD_SOURCE").unwrap_or_else(|| "unknown".to_string()),
        });
        Ok(DaemonEnv {
            read_only: match env("PSEUDOLIFE_READ_ONLY").as_deref() {
                None | Some("") | Some("0") => false,
                Some("1") => true,
                _ => return Err(refuse("PSEUDOLIFE_READ_ONLY must be 0 or 1")),
            },
            host,
            port,
            token: non_empty("PSEUDOLIFE_MCP_TOKEN"),
            tokens_raw: env("PSEUDOLIFE_MCP_TOKENS"),
            trust_bind,
            database_url: non_empty("PSEUDOLIFE_MCP_DATABASE_URL"),
            release_check_disabled,
            plugin_dir: non_empty("PSEUDOLIFE_PLUGIN_DIR").map(PathBuf::from),
            build,
            document_roots: env(crate::document_roots::ROOTS_ENV),
        })
    }
}

// ---------------------------------------------------------------------------
// YAML: a PyYAML-shaped document tree over yaml-rust2's event parser
// ---------------------------------------------------------------------------

/// A loaded YAML node. Mappings keep their entries in first-insertion order
/// with the last duplicate's value (a Python dict built by PyYAML); merge
/// keys (`<<`) are applied when the mapping closes, as PyYAML's
/// `flatten_mapping` does.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Node {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Seq(Vec<Node>),
    Map(Vec<(Node, Node)>),
    /// A plain, untagged `<<` key; only meaningful in key position.
    MergeKey,
    /// A Python scalar outside the startup tree's supported types. Ignored
    /// settings keep it; reading the value reports its source and repair.
    Unsupported {
        value: String,
        reason: String,
        truthy: bool,
        kind: UnsupportedKind,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum UnsupportedKind {
    Timestamp,
    Binary,
    Integer,
}

impl Node {
    /// Python truthiness.
    fn truthy(&self) -> bool {
        match self {
            Node::Null => false,
            Node::Bool(b) => *b,
            Node::Int(i) => *i != 0,
            Node::Float(f) => *f != 0.0,
            Node::Str(s) => !s.is_empty(),
            Node::Seq(items) => !items.is_empty(),
            Node::Map(entries) => !entries.is_empty(),
            Node::MergeKey => true,
            Node::Unsupported { truthy, .. } => *truthy,
        }
    }

    fn type_name(&self) -> &'static str {
        match self {
            Node::Null => "null",
            Node::Bool(_) => "a boolean",
            Node::Int(_) => "an integer",
            Node::Float(_) => "a float",
            Node::Str(_) | Node::MergeKey => "a string",
            Node::Seq(_) => "a list",
            Node::Map(_) => "a mapping",
            Node::Unsupported { .. } => "an unsupported YAML scalar",
        }
    }
}

/// A YAML value as JSON, for a setting served as configured.
pub(crate) fn node_json(node: &Node) -> Value {
    match node {
        Node::Null => Value::Null,
        Node::Bool(b) => Value::from(*b),
        Node::Int(i) => Value::from(*i),
        Node::Float(f) => Value::from(*f),
        Node::Str(s) => Value::from(s.as_str()),
        Node::MergeKey => Value::from("<<"),
        // Only unused leaves reach this projection; consumed values are
        // refused by lookup before being turned into runtime settings.
        Node::Unsupported { value, .. } => Value::from(value.as_str()),
        Node::Seq(items) => Value::Array(items.iter().map(node_json).collect()),
        Node::Map(entries) => Value::Object(
            entries
                .iter()
                .map(|(k, v)| {
                    let key = match k {
                        Node::Str(s) => s.clone(),
                        other => node_json(other).to_string(),
                    };
                    (key, node_json(v))
                })
                .collect(),
        ),
    }
}

type Entries = Vec<(Node, Node)>;

fn map_insert(entries: &mut Entries, key: Node, value: Node) {
    if let Some(slot) = entries.iter_mut().find(|(k, _)| *k == key) {
        slot.1 = value;
    } else {
        entries.push((key, value));
    }
}

fn raw_lookup<'a>(entries: &'a [(Node, Node)], key: &str) -> Option<&'a Node> {
    entries.iter().find_map(|(k, v)| match k {
        Node::Str(s) if s == key => Some(v),
        _ => None,
    })
}

fn supported(node: &Node) -> Result<&Node, ConfigError> {
    if let Node::Unsupported { reason, .. } = node {
        return Err(refuse(reason));
    }
    Ok(node)
}

fn lenient_scalar(node: &Node) -> Result<&Node, ConfigError> {
    if let Node::Unsupported {
        kind: UnsupportedKind::Binary,
        reason,
        ..
    } = node
    {
        return Err(refuse(reason));
    }
    Ok(node)
}

fn lookup<'a>(entries: &'a [(Node, Node)], key: &str) -> Result<Option<&'a Node>, ConfigError> {
    raw_lookup(entries, key).map(supported).transpose()
}

/// yaml-rust2's float reading (`yaml.rs::parse_f64`).
fn parse_f64(v: &str) -> Option<f64> {
    match v {
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => Some(f64::INFINITY),
        "-.inf" | "-.Inf" | "-.INF" => Some(f64::NEG_INFINITY),
        ".nan" | ".NaN" | ".NAN" => Some(f64::NAN),
        _ if v.as_bytes().iter().any(u8::is_ascii_digit) => v.parse::<f64>().ok(),
        _ => None,
    }
}

const CORE_TAG: &str = "tag:yaml.org,2002:";

enum Frame {
    Seq(Vec<Node>, usize),
    /// Raw pairs (duplicates kept until the mapping closes) and the pending
    /// key.
    Map(Vec<(Node, Node)>, Option<Node>, usize),
}

/// How a scalar event becomes a node: [`resolve_scalar`] for the daemon's
/// own load, or a caller's (`config_io`'s PyYAML 1.1 rules).
pub(crate) type ScalarResolver = fn(String, TScalarStyle, Option<Tag>) -> Result<Node, String>;

#[derive(Default)]
struct Loader {
    docs: Vec<Node>,
    root: Option<Node>,
    stack: Vec<Frame>,
    anchors: HashMap<usize, Node>,
    error: Option<String>,
    resolve: Option<ScalarResolver>,
    startup: bool,
    value_keys: bool,
    /// Refuse an alias to a mapping or list with this text (a rewrite
    /// cannot keep the shared node).
    collection_alias: Option<&'static str>,
}

fn unknown_tag(tag: &Tag) -> String {
    format!(
        "could not determine a constructor for the tag '{}{}'",
        tag.handle, tag.suffix
    )
}

pub(crate) fn resolve_scalar(
    value: String,
    style: TScalarStyle,
    tag: Option<Tag>,
) -> Result<Node, String> {
    if let Some(tag) = tag {
        if tag.handle == "!" && tag.suffix.is_empty() {
            return Ok(Node::Str(value));
        }
        if tag.handle != CORE_TAG {
            return Err(unknown_tag(&tag));
        }
        let bad = || format!("cannot read {value:?} as !!{}", tag.suffix);
        return match tag.suffix.as_str() {
            "bool" => match value.as_str() {
                "true" | "True" | "TRUE" => Ok(Node::Bool(true)),
                "false" | "False" | "FALSE" => Ok(Node::Bool(false)),
                _ => Err(bad()),
            },
            "int" => value.parse::<i64>().map(Node::Int).map_err(|_| bad()),
            "float" => parse_f64(&value).map(Node::Float).ok_or_else(bad),
            "null" => match value.as_str() {
                "~" | "null" | "" => Ok(Node::Null),
                _ => Err(bad()),
            },
            "str" | "binary" | "timestamp" => Ok(Node::Str(value)),
            _ => Err(unknown_tag(&tag)),
        };
    }
    if style != TScalarStyle::Plain {
        return Ok(Node::Str(value));
    }
    Ok(match Yaml::from_str(&value) {
        Yaml::Null => Node::Null,
        Yaml::Boolean(b) => Node::Bool(b),
        Yaml::Integer(i) => Node::Int(i),
        Yaml::Real(raw) => match parse_f64(&raw) {
            Some(f) => Node::Float(f),
            None => Node::Str(raw),
        },
        _ if value == "<<" => Node::MergeKey,
        _ => Node::Str(value),
    })
}

/// SafeLoader constructs a tagged collection only as itself: `!!seq` on a
/// sequence, `!!map` on a mapping. Any other tag is a `ConstructorError`
/// (`!!str {}`, `!!foo []`, `!!map [1]`); `!!set`, `!!omap` and `!!pairs`
/// construct Python types no config key accepts, and are refused too.
fn check_collection_tag(tag: Option<Tag>, kind: &str) -> Result<(), String> {
    match tag {
        Some(tag) if tag.handle != CORE_TAG || tag.suffix != kind => Err(unknown_tag(&tag)),
        _ => Ok(()),
    }
}

/// PyYAML `flatten_mapping` + `construct_mapping`: merged entries first
/// (a later `<<` over an earlier one; within a `<<` list, the earlier
/// mapping wins), then the explicit entries, last duplicate winning.
fn finish_mapping(raw: Vec<(Node, Node)>) -> Result<Node, String> {
    let mut merged: Entries = Vec::new();
    let mut explicit: Vec<(Node, Node)> = Vec::new();
    for (key, value) in raw {
        if key != Node::MergeKey {
            explicit.push((key, value));
            continue;
        }
        match value {
            Node::Map(entries) => {
                for (k, v) in entries {
                    map_insert(&mut merged, k, v);
                }
            }
            Node::Seq(items) => {
                for item in items.into_iter().rev() {
                    match item {
                        Node::Map(entries) => {
                            for (k, v) in entries {
                                map_insert(&mut merged, k, v);
                            }
                        }
                        other => {
                            return Err(format!(
                                "expected a mapping for merging, but found {}",
                                other.type_name()
                            ));
                        }
                    }
                }
            }
            other => {
                return Err(format!(
                    "expected a mapping or list of mappings for merging, but found {}",
                    other.type_name()
                ));
            }
        }
    }
    for (key, value) in explicit {
        let key = if key == Node::MergeKey {
            Node::Str("<<".into())
        } else {
            key
        };
        map_insert(&mut merged, key, value);
    }
    Ok(Node::Map(merged))
}

impl Loader {
    fn scalar_detail(&self, value: &str, reason: &str, mark: Marker) -> String {
        let path = self
            .stack
            .iter()
            .filter_map(|frame| match frame {
                Frame::Map(_, Some(Node::Str(key)), _) => Some(key.clone()),
                Frame::Seq(items, _) => Some(format!("[{}]", items.len())),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(".");
        let path = if path.is_empty() {
            "config.yaml"
        } else {
            &path
        };
        format!(
            "{path} at line {}, column {}: {value:?}: {reason}",
            mark.line(),
            mark.col() + 1
        )
    }

    fn complete(&mut self, node: Node, anchor: usize) {
        if anchor > 0 {
            self.anchors.insert(anchor, node.clone());
        }
        match self.stack.last_mut() {
            None => self.root = Some(node),
            Some(Frame::Seq(items, _)) => items.push(if node == Node::MergeKey {
                Node::Str("<<".into())
            } else {
                node
            }),
            Some(Frame::Map(pairs, pending, _)) => match pending.take() {
                None => *pending = Some(node),
                Some(key) => {
                    let value = if node == Node::MergeKey {
                        Node::Str("<<".into())
                    } else {
                        node
                    };
                    pairs.push((key, value));
                }
            },
        }
    }

    fn handle(&mut self, ev: Event, mark: Marker) -> Result<(), String> {
        match ev {
            Event::Nothing | Event::StreamStart | Event::StreamEnd | Event::DocumentStart => {}
            Event::DocumentEnd => {
                let root = self.root.take().unwrap_or(Node::Null);
                self.docs.push(root);
            }
            Event::Alias(id) => {
                let node = self
                    .anchors
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| "found undefined alias".to_string())?;
                // A merge of a mapping of scalars copies them, so nothing is
                // shared; any other alias to a collection shares it.
                let merged_scalars = matches!(
                    self.stack.last(),
                    Some(Frame::Map(_, Some(Node::MergeKey), _))
                ) && matches!(&node, Node::Map(pairs)
                    if pairs.iter().all(|(_, v)| !matches!(v, Node::Seq(_) | Node::Map(_))));
                if let Some(refusal) = self.collection_alias
                    && matches!(node, Node::Seq(_) | Node::Map(_))
                    && !merged_scalars
                {
                    return Err(refusal.to_string());
                }
                self.complete(node, 0);
            }
            Event::Scalar(value, style, anchor, tag) => {
                // SafeConstructor.flatten_mapping turns a YAML value-tag
                // key into a string before constructing it. A value-tag in
                // value position still has no constructor.
                let mapping_key = matches!(self.stack.last(), Some(Frame::Map(_, None, _)));
                let value_key = self.value_keys
                    && mapping_key
                    && (tag
                        .as_ref()
                        .is_some_and(|t| t.handle == CORE_TAG && t.suffix == "value")
                        || (tag.is_none() && style == TScalarStyle::Plain && value == "="));
                let mut node = if value_key {
                    Node::Str(value)
                } else {
                    self.resolve.unwrap_or(resolve_scalar)(value.clone(), style, tag).map_err(
                        |reason| {
                            if self.startup {
                                self.scalar_detail(&value, &reason, mark)
                            } else {
                                reason
                            }
                        },
                    )?
                };
                if let Node::Unsupported { value, reason, .. } = &mut node {
                    *reason = self.scalar_detail(value, reason, mark);
                }
                self.complete(node, anchor);
            }
            Event::SequenceStart(anchor, tag) => {
                check_collection_tag(tag, "seq")?;
                self.stack.push(Frame::Seq(Vec::new(), anchor));
            }
            Event::SequenceEnd => {
                if let Some(Frame::Seq(items, anchor)) = self.stack.pop() {
                    self.complete(Node::Seq(items), anchor);
                }
            }
            Event::MappingStart(anchor, tag) => {
                check_collection_tag(tag, "map")?;
                self.stack.push(Frame::Map(Vec::new(), None, anchor));
            }
            Event::MappingEnd => {
                if let Some(Frame::Map(pairs, _, anchor)) = self.stack.pop() {
                    // A collection key is unhashable for construct_mapping.
                    if pairs
                        .iter()
                        .any(|(k, _)| matches!(k, Node::Map(_) | Node::Seq(_)))
                    {
                        return Err("found unhashable key while constructing a mapping".into());
                    }
                    let node = finish_mapping(pairs)?;
                    self.complete(node, anchor);
                }
            }
        }
        Ok(())
    }
}

impl MarkedEventReceiver for Loader {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        if self.error.is_none()
            && let Err(e) = self.handle(ev, mark)
        {
            self.error = Some(e);
        }
    }
}

/// PyYAML's reader refuses these anywhere in the stream (`reader.py`
/// `NON_PRINTABLE`).
fn non_printable(c: char) -> bool {
    !matches!(c,
        '\u{09}' | '\u{0A}' | '\u{0D}' | '\u{20}'..='\u{7E}' | '\u{85}'
        | '\u{A0}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

/// `yaml.safe_load(text)`: `None` for an empty stream, refused on a syntax
/// error, more than one document, an unknown tag or a non-printable
/// character.
pub(crate) fn safe_load(text: &str) -> Result<Option<Node>, String> {
    load_with(text, None, None, false, false)
}

/// [`safe_load`] with another scalar resolver, refusing an alias to a
/// mapping or list with `collection_alias` when given.
pub(crate) fn safe_load_with(
    text: &str,
    resolve: ScalarResolver,
    collection_alias: Option<&'static str>,
) -> Result<Option<Node>, String> {
    load_with(text, Some(resolve), collection_alias, false, false)
}

/// Migration keeps PyYAML's value-tag mapping keys without changing the
/// editor's existing constructor or startup's diagnostic formatting.
pub(crate) fn safe_load_migrating_with(
    text: &str,
    resolve: ScalarResolver,
    collection_alias: Option<&'static str>,
) -> Result<Option<Node>, String> {
    load_with(text, Some(resolve), collection_alias, false, true)
}

pub(crate) fn safe_load_startup_with(
    text: &str,
    resolve: ScalarResolver,
) -> Result<Option<Node>, String> {
    load_with(text, Some(resolve), None, true, true)
}

fn load_with(
    text: &str,
    resolve: Option<ScalarResolver>,
    collection_alias: Option<&'static str>,
    startup: bool,
    value_keys: bool,
) -> Result<Option<Node>, String> {
    if let Some((offset, c)) = text.char_indices().find(|(_, c)| non_printable(*c)) {
        return Err(format!(
            "unacceptable character #x{:04x} at offset {offset}",
            c as u32
        ));
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut loader = Loader {
        resolve,
        collection_alias,
        startup,
        value_keys,
        ..Loader::default()
    };
    let mut parser = Parser::new_from_str(text);
    parser.load(&mut loader, true).map_err(|e| e.to_string())?;
    if let Some(e) = loader.error {
        return Err(e);
    }
    let mut docs = loader.docs;
    match docs.len() {
        0 => Ok(None),
        1 => Ok(docs.pop()),
        _ => Err("expected a single document in the stream".to_string()),
    }
}

/// `_user_yaml_leaves`: dotted leaf keys of the document (string keys only;
/// no other key type can spell a key the overlay tests), with their values.
fn yaml_leaves(node: &Node) -> JsonMap<String, Value> {
    fn walk(node: &Node, prefix: &str, out: &mut JsonMap<String, Value>) {
        match node {
            Node::Map(entries) if !entries.is_empty() => {
                for (k, v) in entries {
                    if let Node::Str(k) = k {
                        walk(v, &format!("{prefix}{k}."), out);
                    }
                }
            }
            _ if !prefix.is_empty() => {
                out.insert(prefix[..prefix.len() - 1].to_string(), node_json(node));
            }
            _ => {}
        }
    }
    let mut out = JsonMap::new();
    walk(node, "", &mut out);
    out
}

// ---------------------------------------------------------------------------
// Typed reads
// ---------------------------------------------------------------------------

fn wrong_type(path: &str, want: &str, got: &Node) -> ConfigError {
    if let Node::Unsupported { reason, .. } = got {
        return refuse(reason);
    }
    refuse(format!("{path} must be {want}, got {}", got.type_name()))
}

fn want_bool(
    entries: &[(Node, Node)],
    key: &str,
    path: &str,
    default: bool,
) -> Result<bool, ConfigError> {
    match lookup(entries, key)? {
        None => Ok(default),
        Some(Node::Bool(b)) => Ok(*b),
        Some(other) => Err(wrong_type(&format!("{path}.{key}"), "a boolean", other)),
    }
}

fn want_int(
    entries: &[(Node, Node)],
    key: &str,
    path: &str,
    default: i64,
) -> Result<i64, ConfigError> {
    match lookup(entries, key)? {
        None => Ok(default),
        Some(Node::Int(i)) => Ok(*i),
        Some(other) => Err(wrong_type(&format!("{path}.{key}"), "an integer", other)),
    }
}

/// An untyped knob Python uses as a slice end (`xs[:k]`): an integer, a
/// boolean (an int subclass) or a null (`None`); anything else fails
/// Python's first use and refuses here.
fn want_py_limit(
    entries: &[(Node, Node)],
    key: &str,
    path: &str,
    default: Option<i64>,
) -> Result<Option<i64>, ConfigError> {
    match lookup(entries, key)? {
        None => Ok(default),
        Some(Node::Null) => Ok(None),
        Some(Node::Int(i)) => Ok(Some(*i)),
        Some(Node::Bool(b)) => Ok(Some(i64::from(*b))),
        Some(other) => Err(wrong_type(&format!("{path}.{key}"), "an integer", other)),
    }
}

/// An untyped knob Python only passes through `int()` inside a lenient read
/// (`memory.reference.max_results`, the pool's fallback LIMIT): what `int()`
/// takes is the LIMIT (a float truncates, a numeric string parses), and
/// anything else is `None`, a read that fails and serves nothing. It never
/// refuses the start, except unsupported binary values.
fn py_lenient_limit(
    entries: &[(Node, Node)],
    key: &str,
    default: Option<i64>,
) -> Result<Option<i64>, ConfigError> {
    Ok(
        match raw_lookup(entries, key).map(lenient_scalar).transpose()? {
            None => default,
            Some(Node::Int(i)) => Some(*i),
            Some(Node::Bool(b)) => Some(i64::from(*b)),
            Some(Node::Float(f)) if f.is_finite() && f.abs() < 9.2e18 => Some(f.trunc() as i64),
            Some(Node::Str(s)) => crate::read::search_route::py_int(s),
            Some(_) => None,
        },
    )
}

fn node_f64(node: &Node) -> Option<f64> {
    match node {
        Node::Int(i) => Some(*i as f64),
        Node::Float(f) => Some(*f),
        _ => None,
    }
}

fn want_float(
    entries: &[(Node, Node)],
    key: &str,
    path: &str,
    default: f64,
) -> Result<f64, ConfigError> {
    match lookup(entries, key)? {
        None => Ok(default),
        Some(node) => {
            node_f64(node).ok_or_else(|| wrong_type(&format!("{path}.{key}"), "a number", node))
        }
    }
}

/// A cap, trigger or threshold Python reads as off for both a YAML null
/// (stored as `None`) and 0 (`value or None`, `int(value or 0)` with
/// `<= 0` as off, or a plain truthiness check): null reads as 0, which every
/// Rust reader of such a key takes as off. Anything else is `want_int`'s read. The raw
/// null still reaches `user_leaves`, so the Console serves it as Python does.
fn want_int_cap(
    entries: &[(Node, Node)],
    key: &str,
    path: &str,
    default: i64,
) -> Result<i64, ConfigError> {
    match lookup(entries, key)? {
        Some(Node::Null) => Ok(0),
        _ => want_int(entries, key, path, default),
    }
}

/// `want_int_cap` for a float cap: null reads as 0.0, which is off.
fn want_float_cap(
    entries: &[(Node, Node)],
    key: &str,
    path: &str,
    default: f64,
) -> Result<f64, ConfigError> {
    match lookup(entries, key)? {
        Some(Node::Null) => Ok(0.0),
        _ => want_float(entries, key, path, default),
    }
}

fn want_str(
    entries: &[(Node, Node)],
    key: &str,
    path: &str,
    default: &str,
) -> Result<String, ConfigError> {
    match lookup(entries, key)? {
        None => Ok(default.to_string()),
        Some(Node::Str(s)) => Ok(s.clone()),
        // Both YAML booleans run gates (neither equals "off"), but neither
        // enforces nor contends: their effective behavior is log.
        Some(Node::Bool(_))
            if path == "memory.dream" && matches!(key, "literal_gate" | "span_gate") =>
        {
            Ok("log".into())
        }
        // False disables the five Python judge modes.
        Some(Node::Bool(false)) if off_mode(path, key) => {
            Ok(if path == "memory.dream" { "log" } else { "off" }.into())
        }
        Some(Node::Bool(_)) => Err(refuse(format!(
            "{path}.{key} must be a string; quote YAML boolean words, for example 'off'"
        ))),
        Some(other) => Err(wrong_type(&format!("{path}.{key}"), "a string", other)),
    }
}

fn off_mode(path: &str, key: &str) -> bool {
    matches!(
        (path, key),
        ("memory.dream", "literal_gate" | "span_gate")
            | (
                "memory.deep_dream",
                "judge_mode"
                    | "link_judge_mode"
                    | "junk_judge_mode"
                    | "curation_judge_mode"
                    | "candidate_judge_mode"
            )
    )
}

/// A `str | None` knob whose default is `""`: absent is `Some("")`, YAML
/// null is `None`.
fn want_knob_str(
    entries: &[(Node, Node)],
    key: &str,
    path: &str,
) -> Result<Option<String>, ConfigError> {
    match lookup(entries, key)? {
        None => Ok(Some(String::new())),
        Some(_) => want_opt_str(entries, key, path),
    }
}

fn want_opt_str(
    entries: &[(Node, Node)],
    key: &str,
    path: &str,
) -> Result<Option<String>, ConfigError> {
    match lookup(entries, key)? {
        None | Some(Node::Null) => Ok(None),
        Some(Node::Str(s)) => Ok(Some(s.clone())),
        Some(other) => Err(wrong_type(
            &format!("{path}.{key}"),
            "a string or null",
            other,
        )),
    }
}

/// A section this module reads: absent is `None`; present but not a mapping
/// refuses (exact where Python refuses, otherwise a declared divergence).
fn section<'a>(
    entries: &'a [(Node, Node)],
    key: &str,
    path: &str,
) -> Result<Option<&'a [(Node, Node)]>, ConfigError> {
    match lookup(entries, key)? {
        None => Ok(None),
        Some(Node::Map(inner)) => Ok(Some(inner)),
        Some(other) => Err(wrong_type(&format!("{path}{key}"), "a mapping", other)),
    }
}

/// Python `type(value) is int and value >= floor`.
fn exact_int_at_least(node: &Node, floor: i64) -> Option<i64> {
    match node {
        Node::Int(i) if *i >= floor => Some(*i),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// load
// ---------------------------------------------------------------------------

/// `load_config(path)` plus what `MemoryService.__init__` does with it before
/// serving: the `memory.reference` write and the MCP overlay.
pub fn load(path: &Path) -> Result<Config, ConfigError> {
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    match std::fs::metadata(path) {
        Ok(_) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Config::default());
        }
        Err(e) => return Err(refuse(format!("cannot read {}: {e}", path.display()))),
    }
    let bytes =
        std::fs::read(path).map_err(|e| refuse(format!("cannot read {}: {e}", path.display())))?;
    let text = String::from_utf8(bytes)
        .map_err(|e| refuse(format!("{} is not UTF-8: {e}", path.display())))?;
    load_str(&text)
}

pub(crate) fn load_str(text: &str) -> Result<Config, ConfigError> {
    let doc = crate::config_io::yaml_load::load_startup(text)
        .map_err(|e| refuse(format!("config.yaml: {e}")))?;
    // `yaml.safe_load(f) or {}`.
    if let Some(node) = &doc {
        supported(node)?;
    }
    let raw = match doc {
        Some(node) if node.truthy() => node,
        _ => Node::Map(Vec::new()),
    };
    let entries: &[(Node, Node)] = match &raw {
        Node::Map(entries) => entries,
        // `"embedding" in raw` on a list compares elements; a hit indexes the
        // list with a string (TypeError).
        Node::Seq(items) => {
            if items
                .iter()
                .any(|item| matches!(item, Node::Str(s) if SECTIONS.contains(&s.as_str())))
            {
                return Err(refuse(
                    "config.yaml: a top-level list cannot name a section",
                ));
            }
            return Ok(Config::default());
        }
        // On a string it is a substring test, and a hit indexes the string.
        Node::Str(s) => {
            if SECTIONS.iter().any(|name| s.contains(name)) {
                return Err(refuse(
                    "config.yaml: the top level is a string, not a mapping",
                ));
            }
            return Ok(Config::default());
        }
        other => {
            return Err(refuse(format!(
                "config.yaml: the top level is {}, not a mapping",
                other.type_name()
            )));
        }
    };
    let leaves = yaml_leaves(&raw);
    let user_set = |key: &str| leaves.contains_key(key);

    let mut config = Config::default();

    if let Some(value) = lookup(entries, "read_only")? {
        config.read_only = match value {
            Node::Bool(value) => *value,
            _ => return Err(refuse("read_only must be true or false")),
        };
    }

    // embedding: the overlay's `config.embedding.batch_size = 16` fails on
    // anything but a mapping (exact).
    if let Some(e) = section(entries, "embedding", "")? {
        let p = "embedding";
        let d = EmbeddingConfig::default();
        config.embedding = EmbeddingConfig {
            model_name: want_str(e, "model_name", p, &d.model_name)?,
            device: want_str(e, "device", p, &d.device)?,
            backend: want_str(e, "backend", p, &d.backend)?,
            query_prefix: want_str(e, "query_prefix", p, &d.query_prefix)?,
            max_seq_length: want_int(e, "max_seq_length", p, d.max_seq_length)?,
            onnx_file_name: want_str(e, "onnx_file_name", p, &d.onnx_file_name)?,
            batch_size: want_int(e, "batch_size", p, d.batch_size)?,
            cache_size: want_int(e, "cache_size", p, d.cache_size)?,
            cpu_dtype: want_str(e, "cpu_dtype", p, &d.cpu_dtype)?,
        };
    }

    let mut memory = MemoryConfig::default();
    let mut half_life = Node::Float(LIBRARY_HALF_LIFE_S);
    if let Some(m) = section(entries, "memory", "")? {
        let p = "memory";
        memory.top_k = want_int(m, "top_k", p, memory.top_k)?;
        // `int(... or 0)`, `<= 0` is off (service.py:3487-3489): a null is
        // no confirmation threshold, as 0 is.
        memory.delete_confirm_threshold = want_int_cap(
            m,
            "delete_confirm_threshold",
            p,
            memory.delete_confirm_threshold,
        )?;
        memory.hide_superseded = want_bool(m, "hide_superseded", p, memory.hide_superseded)?;
        memory.search_confidence_floor = want_float(
            m,
            "search_confidence_floor",
            p,
            memory.search_confidence_floor,
        )?;
        memory.recency_boost_enabled =
            want_bool(m, "recency_boost_enabled", p, memory.recency_boost_enabled)?;
        if let Some(node) = lookup(m, "recency_base_half_life_s")? {
            half_life = node.clone();
        }

        if let Some(miras) = section(m, "miras", "memory.")? {
            let (preset, bands) = read_miras(miras)?;
            memory.preset = preset;
            memory.bands = bands;
            memory.band_specs = read_startup_bands(miras, &memory.preset, &memory.bands)?;
        }
        if let Some(traces) = section(m, "traces", "memory.")? {
            memory.traces_enabled = want_bool(traces, "enabled", "memory.traces", true)?;
            memory.retention_boost = want_float(traces, "retention_boost", "memory.traces", 1.0)?;
        }
        // Write-path overlay: these leaves change only when explicitly set.
        if user_set("memory.surprise_threshold") {
            memory.surprise_threshold = want_float(m, "surprise_threshold", p, 0.0)?;
        }
        if user_set("memory.meta_filter.enabled")
            && let Some(Node::Map(mf)) = lookup(m, "meta_filter")?
        {
            memory.meta_filter_enabled = want_bool(mf, "enabled", "memory.meta_filter", true)?;
        }
        if let Some(c) = section(m, "cortex", "memory.")? {
            memory.cortex_auto_promote = want_bool(c, "auto_promote", "memory.cortex", false)?;
            memory.cortex_promote_confidence =
                want_float(c, "promote_confidence", "memory.cortex", 0.5)?;
        }
        // `self.config.memory.reference.persist_dir = ...` (service.py:857).
        // `_dict_to_dataclass` checks no types; a non-integer size makes
        // Python's first ingest fail (`range` refuses a float step), so it
        // refuses the start.
        if let Some(r) = section(m, "reference", "memory.")? {
            let p = "memory.reference";
            let d = ReferenceConfig::default();
            memory.reference = ReferenceConfig {
                chunk_size: want_int(r, "chunk_size", p, d.chunk_size)?,
                chunk_overlap: want_int(r, "chunk_overlap", p, d.chunk_overlap)?,
                max_results: py_lenient_limit(r, "max_results", d.max_results)?,
                max_results_raw: raw_lookup(r, "max_results")
                    .map(node_json)
                    .unwrap_or(d.max_results_raw),
                ingest_roots: match lookup(r, "ingest_roots")? {
                    None | Some(Node::Null) => d.ingest_roots,
                    Some(node) => {
                        let roots = want_str_list(node, "memory.reference.ingest_roots")?;
                        for root in &roots {
                            if let Some(problem) = crate::document_roots::root_problem(root) {
                                return Err(refuse(format!(
                                    "{}: {problem}",
                                    crate::document_roots::ROOTS_KEY
                                )));
                            }
                        }
                        roots
                    }
                },
            };
        }
        // `mem_raw.get("ref_top_k", 3)`, untyped too: it slices the pool
        // (`ref_pool[:ref_k]`), so a float or string fails Python's first
        // search and refuses here; a null or a boolean slices as Python does.
        memory.ref_top_k = want_py_limit(m, "ref_top_k", p, memory.ref_top_k)?;
        if let Some(s) = section(m, "search", "memory.")? {
            memory.search = read_search(s)?;
        }
        if let Some(b) = section(m, "bm25", "memory.")? {
            let p = "memory.bm25";
            let d = Bm25Config::default();
            memory.bm25 = Bm25Config {
                enabled: want_bool(b, "enabled", p, d.enabled)?,
                k1: want_float(b, "k1", p, d.k1)?,
                b: want_float(b, "b", p, d.b)?,
                weight: want_float(b, "weight", p, d.weight)?,
                top_n: want_int(b, "top_n", p, d.top_n)?,
                min_score: want_float(b, "min_score", p, d.min_score)?,
                cortex_enabled: want_bool(b, "cortex_enabled", p, d.cortex_enabled)?,
            };
        }
        if let Some(r) = section(m, "retrieval_log", "memory.")? {
            memory.retrieval_log_enabled = want_bool(r, "enabled", "memory.retrieval_log", true)?;
            memory.retrieval_log_use_window_seconds =
                want_float(r, "use_window_seconds", "memory.retrieval_log", 3600.0)?;
            memory.retrieval_retention_days =
                want_float(r, "retention_days", "memory.retrieval_log", 365.0)?;
        }
        if let Some(l) = section(m, "lessons", "memory.")? {
            memory.lessons_enabled = want_bool(l, "enabled", "memory.lessons", true)?;
            memory.lessons_top_k = want_int(l, "top_k", "memory.lessons", 5)?;
            memory.lessons_min_confidence = want_float(l, "min_confidence", "memory.lessons", 0.0)?;
            memory.lessons_infer_outcomes = want_bool(l, "infer_outcomes", "memory.lessons", true)?;
            memory.lessons_infer_outcomes_max_signals =
                want_int(l, "infer_outcomes_max_signals", "memory.lessons", 3)?;
            memory.lessons_synthesize_in_dream =
                want_bool(l, "synthesize_in_dream", "memory.lessons", true)?;
            memory.lessons_signal_retention_days =
                want_int(l, "signal_retention_days", "memory.lessons", 3650)?;
            memory.lessons_signal_retry_days =
                want_int(l, "signal_retry_days", "memory.lessons", 30)?;
            memory.lessons_synthesis_dedup_min_similarity =
                want_float(l, "synthesis_dedup_min_similarity", "memory.lessons", 0.88)?;
            memory.lessons_briefing_min_score =
                want_float(l, "briefing_min_score", "memory.lessons", 0.45)?;
            // `cfg.synthesis_max_signals or None` (service_dream.py:806): a
            // null drains everything, as 0 does.
            memory.lessons_synthesis_max_signals =
                want_int_cap(l, "synthesis_max_signals", "memory.lessons", 200)?;
            memory.lessons_rule_mode = want_bool(l, "rule_mode", "memory.lessons", false)?;
        }
        if let Some(g) = section(m, "graph_insight", "memory.")? {
            let path = "memory.graph_insight";
            let d = GraphInsightConfig::default();
            memory.graph_insight = GraphInsightConfig {
                enabled: want_bool(g, "enabled", path, d.enabled)?,
                algorithm: want_str(g, "algorithm", path, &d.algorithm)?,
                resolution: want_float(g, "resolution", path, d.resolution)?,
                max_community_fraction: want_float(
                    g,
                    "max_community_fraction",
                    path,
                    d.max_community_fraction,
                )?,
                god_nodes_top_n: want_int(g, "god_nodes_top_n", path, d.god_nodes_top_n)?,
                surprises_top_n: want_int(g, "surprises_top_n", path, d.surprises_top_n)?,
                questions_top_n: want_int(g, "questions_top_n", path, d.questions_top_n)?,
                // `sample and ...` (graph_insight.py:28): a null is exact,
                // as 0 is.
                betweenness_sample: want_int_cap(
                    g,
                    "betweenness_sample",
                    path,
                    d.betweenness_sample,
                )?,
            };
        }
        if let Some(sc) = section(m, "scopes", "memory.")? {
            if let Some(node) = lookup(sc, "exclude")? {
                memory.scopes_exclude = want_str_list(node, "memory.scopes.exclude")?;
            }
            match lookup(sc, "rollup")? {
                None | Some(Node::Null) => {}
                Some(Node::Map(pairs)) => {
                    let mut out = Vec::new();
                    for (k, v) in pairs {
                        supported(k)?;
                        supported(v)?;
                        match (k, v) {
                            (Node::Str(k), Node::Str(v)) => out.push((k.clone(), v.clone())),
                            (_, other) => {
                                return Err(wrong_type(
                                    "memory.scopes.rollup",
                                    "a mapping of strings",
                                    other,
                                ));
                            }
                        }
                    }
                    memory.scopes_rollup = out;
                }
                Some(other) => {
                    return Err(wrong_type("memory.scopes.rollup", "a mapping", other));
                }
            }
        }
        if let Some(r) = section(m, "compaction", "memory.")? {
            memory.compaction_enabled = want_bool(r, "enabled", "memory.compaction", true)?;
            memory.compaction_keep_per_slot = want_int(r, "keep_per_slot", "memory.compaction", 3)?;
            memory.compaction_min_age_days =
                want_float(r, "min_age_days", "memory.compaction", 30.0)?;
        }
        if let Some(r) = section(m, "recall", "memory.")? {
            let p = "memory.recall";
            let d = RecallConfig::default();
            memory.recall = RecallConfig {
                driver: want_str(r, "driver", p, &d.driver)?,
                default_hops: want_int(r, "default_hops", p, d.default_hops)?,
                default_top_k: want_int(r, "default_top_k", p, d.default_top_k)?,
                max_entities: want_int(r, "max_entities", p, d.max_entities)?,
                hub_gate: want_bool(r, "hub_gate", p, d.hub_gate)?,
                hub_percentile: want_float(r, "hub_percentile", p, d.hub_percentile)?,
                hub_floor: want_int(r, "hub_floor", p, d.hub_floor)?,
                // The four caps: `cfg.<cap> or None` (service.py:9401-9407),
                // so a null is off, as 0 is.
                expand_budget: want_int_cap(r, "expand_budget", p, d.expand_budget)?,
                max_searches_per_hop: want_int_cap(
                    r,
                    "max_searches_per_hop",
                    p,
                    d.max_searches_per_hop,
                )?,
                max_total_searches: want_int_cap(r, "max_total_searches", p, d.max_total_searches)?,
                time_budget_seconds: want_float_cap(
                    r,
                    "time_budget_seconds",
                    p,
                    d.time_budget_seconds,
                )?,
                skip_part_of_expansion: want_bool(
                    r,
                    "skip_part_of_expansion",
                    p,
                    d.skip_part_of_expansion,
                )?,
            };
        }
        if let Some(r) = section(m, "deep_dream", "memory.")? {
            let p = "memory.deep_dream";
            let d = DeepDreamConfig::default();
            config.deep_dream = DeepDreamConfig {
                judges_enabled: want_bool(r, "judges_enabled", p, d.judges_enabled)?,
                analyzer_file_duplicates: want_bool(
                    r,
                    "analyzer_file_duplicates",
                    p,
                    d.analyzer_file_duplicates,
                )?,
                // Truthiness tests (service_dream.py:3750, 3753, 3800,
                // 3815): a null is off, as 0 is.
                auto_min_new_entities: want_int_cap(
                    r,
                    "auto_min_new_entities",
                    p,
                    d.auto_min_new_entities,
                )?,
                auto_interval_days: want_float_cap(
                    r,
                    "auto_interval_days",
                    p,
                    d.auto_interval_days,
                )?,
                review_queue_alert_pending: want_int_cap(
                    r,
                    "review_queue_alert_pending",
                    p,
                    d.review_queue_alert_pending,
                )?,
                review_queue_alert_age_days: want_float_cap(
                    r,
                    "review_queue_alert_age_days",
                    p,
                    d.review_queue_alert_age_days,
                )?,
                review_queue_alert_min_pending: want_int(
                    r,
                    "review_queue_alert_min_pending",
                    p,
                    d.review_queue_alert_min_pending,
                )?,
                judge_mode: want_str(r, "judge_mode", p, &d.judge_mode)?,
                link_judge_mode: want_str(r, "link_judge_mode", p, &d.link_judge_mode)?,
                junk_judge_mode: want_str(r, "junk_judge_mode", p, &d.junk_judge_mode)?,
                curation_judge_mode: want_str(r, "curation_judge_mode", p, &d.curation_judge_mode)?,
                candidate_judge_mode: want_str(
                    r,
                    "candidate_judge_mode",
                    p,
                    &d.candidate_judge_mode,
                )?,
                judge_accept_min_confidence: want_float(
                    r,
                    "judge_accept_min_confidence",
                    p,
                    d.judge_accept_min_confidence,
                )?,
                judge_reject_min_confidence_2: want_float(
                    r,
                    "judge_reject_min_confidence_2",
                    p,
                    d.judge_reject_min_confidence_2,
                )?,
                link_two_vote_min_confidence: want_float(
                    r,
                    "link_two_vote_min_confidence",
                    p,
                    d.link_two_vote_min_confidence,
                )?,
                min_similarity: want_float(r, "min_similarity", p, d.min_similarity)?,
                top_k_candidates: want_int(r, "top_k_candidates", p, d.top_k_candidates)?,
                max_context_snippets: want_int(
                    r,
                    "max_context_snippets",
                    p,
                    d.max_context_snippets,
                )?,
                auto_apply_safe: want_bool(r, "auto_apply_safe", p, d.auto_apply_safe)?,
                min_entity_mentions: want_int(r, "min_entity_mentions", p, d.min_entity_mentions)?,
                // `cfg.max_fallback_mentions or None` (service_dream.py:3459,
                // 4400): a null is no cap, as 0 is.
                max_fallback_mentions: want_int_cap(
                    r,
                    "max_fallback_mentions",
                    p,
                    d.max_fallback_mentions,
                )?,
                merge_min_similarity: want_float(
                    r,
                    "merge_min_similarity",
                    p,
                    d.merge_min_similarity,
                )?,
                junk_max_degree: want_int(r, "junk_max_degree", p, d.junk_max_degree)?,
                max_support_overlap: want_float(
                    r,
                    "max_support_overlap",
                    p,
                    d.max_support_overlap,
                )?,
                snippet_max_chars: want_int(r, "snippet_max_chars", p, d.snippet_max_chars)?,
                snapshot_keep: want_int(r, "snapshot_keep", p, d.snapshot_keep)?,
                curation_min_similarity: want_float(
                    r,
                    "curation_min_similarity",
                    p,
                    d.curation_min_similarity,
                )?,
                curation_top_k: want_int(r, "curation_top_k", p, d.curation_top_k)?,
                orphan_sweep: want_bool(r, "orphan_sweep", p, d.orphan_sweep)?,
                orphan_min_age_days: want_float(
                    r,
                    "orphan_min_age_days",
                    p,
                    d.orphan_min_age_days,
                )?,
                orphan_max_per_apply: want_int(
                    r,
                    "orphan_max_per_apply",
                    p,
                    d.orphan_max_per_apply,
                )?,
                link_accept_min_confidence: want_float(
                    r,
                    "link_accept_min_confidence",
                    p,
                    d.link_accept_min_confidence,
                )?,
                link_reject_min_confidence: want_float(
                    r,
                    "link_reject_min_confidence",
                    p,
                    d.link_reject_min_confidence,
                )?,
                link_judge_two_vote: want_str(r, "link_judge_two_vote", p, &d.link_judge_two_vote)?,
                junk_keep_min_confidence: want_float(
                    r,
                    "junk_keep_min_confidence",
                    p,
                    d.junk_keep_min_confidence,
                )?,
                junk_delete_min_confidence: want_float(
                    r,
                    "junk_delete_min_confidence",
                    p,
                    d.junk_delete_min_confidence,
                )?,
                junk_max_auto_degree: want_int(
                    r,
                    "junk_max_auto_degree",
                    p,
                    d.junk_max_auto_degree,
                )?,
                curation_distinct_min_confidence: want_float(
                    r,
                    "curation_distinct_min_confidence",
                    p,
                    d.curation_distinct_min_confidence,
                )?,
                curation_forget_min_confidence: want_float(
                    r,
                    "curation_forget_min_confidence",
                    p,
                    d.curation_forget_min_confidence,
                )?,
                curation_rejudge_days: want_float(
                    r,
                    "curation_rejudge_days",
                    p,
                    d.curation_rejudge_days,
                )?,
                candidate_min_confidence: want_float(
                    r,
                    "candidate_min_confidence",
                    p,
                    d.candidate_min_confidence,
                )?,
                candidate_rejudge_days: want_float(
                    r,
                    "candidate_rejudge_days",
                    p,
                    d.candidate_rejudge_days,
                )?,
                auto_tick: want_bool(r, "auto_tick", p, d.auto_tick)?,
                judge_batch: want_int(r, "judge_batch", p, d.judge_batch)?,
                judge_snippet_max_chars: want_int(
                    r,
                    "judge_snippet_max_chars",
                    p,
                    d.judge_snippet_max_chars,
                )?,
                judge_reject_min_confidence: want_float(
                    r,
                    "judge_reject_min_confidence",
                    p,
                    d.judge_reject_min_confidence,
                )?,
                judge_url: want_knob_str(r, "judge_url", p)?,
                judge_model: want_knob_str(r, "judge_model", p)?,
                judge_second_opinion: want_bool(
                    r,
                    "judge_second_opinion",
                    p,
                    d.judge_second_opinion,
                )?,
                judge_second_model: want_knob_str(r, "judge_second_model", p)?,
                judge_second_url: want_knob_str(r, "judge_second_url", p)?,
                judge_tiebreak_mode: want_str(r, "judge_tiebreak_mode", p, &d.judge_tiebreak_mode)?,
                judge_third_model: want_knob_str(r, "judge_third_model", p)?,
                judge_third_url: want_knob_str(r, "judge_third_url", p)?,
                as_dict: {
                    let mut view = d.as_dict.clone();
                    for (k, v) in r {
                        if let Node::Str(name) = k
                            && view.contains_key(name)
                        {
                            view.insert(name.clone(), node_json(supported(v)?));
                        }
                    }
                    view
                },
            };
        }
        if let Some(r) = section(m, "reranker", "memory.")? {
            memory.reranker_enabled = want_bool(r, "enabled", "memory.reranker", false)?;
            let p = "memory.reranker";
            let d = RerankerConfig::default();
            memory.reranker = RerankerConfig {
                model_name: want_str(r, "model_name", p, &d.model_name)?,
                top_n: want_int(r, "top_n", p, d.top_n)?,
                fusion_weight: want_float(r, "fusion_weight", p, d.fusion_weight)?,
                skip_margin: want_float(r, "skip_margin", p, d.skip_margin)?,
            };
        }
        if let Some(c) = section(m, "cortex", "memory.")? {
            let p = "memory.cortex";
            let d = CortexConfig::default();
            memory.cortex = CortexConfig {
                enabled: want_bool(c, "enabled", p, d.enabled)?,
                search_first: want_bool(c, "search_first", p, d.search_first)?,
                guard_min_score: want_float(c, "guard_min_score", p, d.guard_min_score)?,
                read_tracking: want_bool(c, "read_tracking", p, d.read_tracking)?,
                pin_constraints: want_bool(c, "pin_constraints", p, d.pin_constraints)?,
                protect_provenance: want_bool(c, "protect_provenance", p, d.protect_provenance)?,
                supersede_confidence_margin: want_float(
                    c,
                    "supersede_confidence_margin",
                    p,
                    d.supersede_confidence_margin,
                )?,
                reinforce_rate: want_float(c, "reinforce_rate", p, d.reinforce_rate)?,
                dream_slot_match_threshold: want_float(
                    c,
                    "dream_slot_match_threshold",
                    p,
                    d.dream_slot_match_threshold,
                )?,
            };
        }
        if let Some(c) = section(m, "mcp", "memory.")? {
            let p = "memory.mcp";
            let d = McpConfig::default();
            memory.mcp = McpConfig {
                compact_payloads: want_bool(c, "compact_payloads", p, d.compact_payloads)?,
                entry_text_chars: want_int(c, "entry_text_chars", p, d.entry_text_chars)?,
            };
        }
        if let Some(d) = section(m, "dream", "memory.")? {
            config.dream = read_dream(d)?;
        }
        // The overlay writes `meta_filter.enabled` and
        // `traces.retention_boost` unless the user set them.
        for (key, leaf) in [
            ("meta_filter", "memory.meta_filter.enabled"),
            ("traces", "memory.traces.retention_boost"),
        ] {
            if let Some(node) = lookup(m, key)?
                && !matches!(node, Node::Map(_))
                && !user_set(leaf)
            {
                return Err(wrong_type(&format!("memory.{key}"), "a mapping", node));
            }
        }
    }
    // The overlay: 86400 s unless the user set the leaf (service.py:1100).
    memory.recency_base_half_life_s = if user_set("memory.recency_base_half_life_s") {
        node_f64(&half_life)
            .ok_or_else(|| wrong_type("memory.recency_base_half_life_s", "a number", &half_life))?
    } else {
        MCP_HALF_LIFE_S
    };
    config.memory = memory;

    if let Some(c) = section(entries, "coordination", "")? {
        config.coordination = read_coordination(c)?;
    }
    // A non-mapping is kept unvalidated by Python (exact); its readers then
    // fall back to `compact`, as the default here does.
    if let Some(Node::Map(policy)) = lookup(entries, "memory_policy")? {
        validate_memory_policy(policy)?;
        config.memory_policy = read_memory_policy(policy);
    }
    if let Some(u) = section(entries, "updates", "")? {
        config.updates = read_updates(u)?;
    }
    // `_dict_to_dataclass(TimeConfig, raw["time"])`: no type check, so the
    // value counts by Python truthiness where it is read.
    if let Some(t) = section(entries, "time", "")?
        && let Some(v) = raw_lookup(t, "relative_age")
    {
        config.time.relative_age = lenient_scalar(v)?.truthy();
    }
    config.user_leaves = leaves;
    Ok(config)
}

fn read_miras(miras: &[(Node, Node)]) -> Result<(String, Vec<String>), ConfigError> {
    let preset = match lookup(miras, "preset")? {
        None => "flat".to_string(),
        Some(Node::Str(s)) => s.clone(),
        Some(other) => {
            return Err(refuse(format!(
                "Unknown MIRAS preset ({}); expected flat, continuum, titans, moneta, yaad, memora or custom",
                other.type_name()
            )));
        }
    };
    // `miras_raw.get("bands", []) or []`, then iterated.
    let bands_raw = lookup(miras, "bands")?.filter(|n| n.truthy());
    let items: Vec<Node> = match bands_raw {
        None => Vec::new(),
        Some(Node::Seq(items)) => items.clone(),
        Some(Node::Str(s)) => s.chars().map(|c| Node::Str(c.to_string())).collect(),
        Some(Node::Map(entries)) => entries.iter().map(|(k, _)| k.clone()).collect(),
        Some(other) => {
            return Err(refuse(format!(
                "memory.miras.bands must be a list, got {}",
                other.type_name()
            )));
        }
    };
    let bands = match preset.as_str() {
        "flat" => vec!["flat".to_string()],
        "continuum" | "titans" | "moneta" | "yaad" | "memora" => {
            CONTINUUM_BANDS.iter().map(|s| (*s).to_string()).collect()
        }
        "custom" => {
            if items.is_empty() {
                return Err(refuse(
                    "MIRASConfig: preset='custom' requires a non-empty bands list in config.yaml",
                ));
            }
            let mut names = Vec::with_capacity(items.len());
            for item in &items {
                let Node::Map(spec) = item else {
                    return Err(wrong_type("memory.miras.bands[]", "a mapping", item));
                };
                names.push(want_str(spec, "name", "memory.miras.bands[]", "band")?);
            }
            names
        }
        other => {
            return Err(refuse(format!(
                "Unknown MIRAS preset {other:?}; expected flat, continuum, titans, moneta, yaad, memora or custom"
            )));
        }
    };
    Ok((preset, bands))
}

/// The startup refusal for retired band layouts (R11, maintainer decision
/// 2026-11-02): multi-band presets (`continuum` and its aliases, a `custom`
/// list of more than one band) and every `retention_policy` but `balanced`
/// are retired, so this daemon serves one balanced band and refuses the
/// rest: a multi-band layout naming the flat migration, a single band's
/// policy naming the one setting to change. The
/// config itself still parses, so the config differential and
/// `migrate-flat-config` read it unchanged.
pub fn retired_band_refusal(memory: &MemoryConfig) -> Option<String> {
    if memory.band_specs.len() > 1 {
        return Some(format!(
            "memory.miras.preset {:?} configures {} bands; multi-band presets are retired and \
             this daemon serves a single band. Flatten the bank and its config with \
             `pseudolife-mcp migrate-flat` (it backs up and keeps every entry) once you have \
             rehearsed restoring this bank and its config. On a Docker install, from the \
             Docker host: run `pseudolife-mcp update --clients-only` (an older client lacks \
             the Docker route), stop this daemon's container (`docker stop \
             pseudolife-mcp-daemon`), then run `pseudolife-mcp migrate-flat --docker --apply \
             --external-recovery-verified`. On a native install, with this daemon stopped, \
             run `pseudolife-mcp migrate-flat --apply --data-dir PATH \
             --external-recovery-verified` on the bank host, which needs `pseudolife-daemon` \
             and `pg_dump` there. `pseudolife-mcp migrate-flat --help` lists its arguments.",
            memory.preset,
            memory.band_specs.len()
        ));
    }
    let policy = memory.band_specs.first()?.retention_policy.as_str();
    (policy != "balanced").then(|| {
        format!(
            "memory.miras.bands[0].retention_policy {policy:?} is retired; this daemon evicts \
             with balanced only. Set it to balanced."
        )
    })
}

fn read_startup_bands(
    miras: &[(Node, Node)],
    preset: &str,
    names: &[String],
) -> Result<Vec<StartupBandSpec>, ConfigError> {
    // continuum keeps the tier capacities presets.py published.
    if preset == "flat" {
        return Ok(vec![StartupBandSpec {
            name: "flat".into(),
            max_entries: FLAT_MAX_ENTRIES,
            retention_policy: "balanced".into(),
            update_interval: Value::from(1_000_000_000),
        }]);
    }
    if preset != "custom" {
        return Ok(names
            .iter()
            .enumerate()
            .map(|(i, name)| StartupBandSpec {
                name: name.clone(),
                max_entries: [200, 250, 300, 400, 600, 1500, 1000, 1000][i],
                retention_policy: if i < 5 { "balanced" } else { "surprise_heavy" }.into(),
                update_interval: Value::from([1, 1, 2, 5, 15, 50, 200, 1000][i]),
            })
            .collect());
    }
    let Some(Node::Seq(items)) = lookup(miras, "bands")? else {
        return Err(refuse("memory.miras.bands must be a list"));
    };
    items
        .iter()
        .zip(names)
        .map(|(item, name)| {
            let Node::Map(fields) = item else {
                return Err(refuse("memory.miras.bands[] must be a mapping"));
            };
            let cap = want_int(fields, "max_entries", "memory.miras.bands[]", 5000)?;
            let max_entries = usize::try_from(cap)
                .map_err(|_| refuse("band max_entries must be non-negative"))?;
            let retention_policy = want_str(
                fields,
                "retention_policy",
                "memory.miras.bands[]",
                "balanced",
            )?;
            if !["balanced", "recency_heavy", "surprise_heavy"].contains(&retention_policy.as_str())
            {
                return Err(refuse("unknown band retention_policy"));
            }
            let update_interval =
                lookup(fields, "update_interval")?.map_or(Value::from(1), node_json);
            Ok(StartupBandSpec {
                name: name.clone(),
                max_entries,
                retention_policy,
                update_interval,
            })
        })
        .collect()
}

fn read_search(s: &[(Node, Node)]) -> Result<SearchConfig, ConfigError> {
    let p = "memory.search";
    let d = SearchConfig::default();
    let fusion = match lookup(s, "fusion")? {
        None => d.fusion.clone(),
        Some(Node::Str(f)) if FUSION_MODES.contains(&f.as_str()) => f.clone(),
        Some(_) => {
            return Err(refuse(
                "memory.search.fusion: unknown mode (expected 'weighted_sum' or 'rrf')",
            ));
        }
    };
    let min_score = match lookup(s, "min_score")? {
        None => d.min_score,
        Some(node) => match node_f64(node) {
            Some(v) if (0.0..=1.0).contains(&v) => v,
            _ => {
                return Err(refuse(
                    "memory.search.min_score: expected a cosine floor in [0, 1]",
                ));
            }
        },
    };
    Ok(SearchConfig {
        min_score,
        fusion,
        candidate_pool_multiplier: want_int(
            s,
            "candidate_pool_multiplier",
            p,
            d.candidate_pool_multiplier,
        )?,
        contiguity_neighbors: want_int(s, "contiguity_neighbors", p, d.contiguity_neighbors)?,
        timeline_channel: want_bool(s, "timeline_channel", p, d.timeline_channel)?,
        stale_policy: want_str(s, "stale_policy", p, &d.stale_policy)?,
    })
}

fn read_dream(d: &[(Node, Node)]) -> Result<DreamConfig, ConfigError> {
    let p = "memory.dream";
    let def = DreamConfig::default();
    let dream = DreamConfig {
        revision: Default::default(),
        enabled: want_bool(d, "enabled", p, def.enabled)?,
        extractor_source: want_str(d, "extractor_source", p, &def.extractor_source)?,
        extractor_base_url: want_opt_str(d, "extractor_base_url", p)?,
        extractor_model: want_opt_str(d, "extractor_model", p)?,
        fallback_base_url: want_opt_str(d, "fallback_base_url", p)?,
        fallback_model: want_opt_str(d, "fallback_model", p)?,
        extractor_model_override: want_opt_str(d, "extractor_model_override", p)?,
        // Python `float()`: numbers, bools and numeric strings.
        sweep_interval_ok: match lookup(d, "sweep_interval_seconds")? {
            None | Some(Node::Int(_) | Node::Float(_) | Node::Bool(_)) => true,
            Some(Node::Str(s)) => crate::storage::py_strip(s)
                .replace('_', "")
                .parse::<f64>()
                .is_ok(),
            Some(_) => false,
        },
        sweep_interval_seconds: match lookup(d, "sweep_interval_seconds")? {
            None => 600.0,
            Some(Node::Bool(value)) => {
                if *value {
                    1.0
                } else {
                    0.0
                }
            }
            Some(Node::Str(value)) => crate::storage::py_strip(value)
                .replace('_', "")
                .parse()
                .unwrap_or(f64::NAN),
            Some(value) => node_f64(value).unwrap_or(f64::NAN),
        },
        runs_keep: want_int(d, "runs_keep", p, def.runs_keep)?,
        extractor_api_key: want_opt_str(d, "extractor_api_key", p)?,
        extractor_reasoning_effort: want_opt_str(d, "extractor_reasoning_effort", p)?,
        extractor_max_tokens: want_int(d, "extractor_max_tokens", p, def.extractor_max_tokens)?,
        extractor_cache_prompt: match lookup(d, "extractor_cache_prompt")? {
            None => def.extractor_cache_prompt,
            Some(Node::Null) => None,
            Some(Node::Bool(b)) => Some(*b),
            Some(other) => {
                return Err(wrong_type(
                    &format!("{p}.extractor_cache_prompt"),
                    "a boolean or null",
                    other,
                ));
            }
        },
        extractor_timeout_seconds: want_float(
            d,
            "extractor_timeout_seconds",
            p,
            def.extractor_timeout_seconds,
        )?,
        fallback_api_key: want_opt_str(d, "fallback_api_key", p)?,
        extractor_mode: want_str(d, "extractor_mode", p, &def.extractor_mode)?,
        eligible_sources: match lookup(d, "eligible_sources")? {
            None | Some(Node::Null) => None,
            Some(node) => Some(want_str_list(node, &format!("{p}.eligible_sources"))?),
        },
        exclude_sources: match lookup(d, "exclude_sources")? {
            None => def.exclude_sources.clone(),
            Some(node) => want_str_list(node, &format!("{p}.exclude_sources"))?,
        },
        min_batch: want_int(d, "min_batch", p, def.min_batch)?,
        idle_seconds: want_float(d, "idle_seconds", p, def.idle_seconds)?,
        max_batch: want_int(d, "max_batch", p, def.max_batch)?,
        digest_enabled: want_bool(d, "digest_enabled", p, def.digest_enabled)?,
        digest_max_per_cycle: want_int(d, "digest_max_per_cycle", p, def.digest_max_per_cycle)?,
        digest_context_chars: want_int(d, "digest_context_chars", p, def.digest_context_chars)?,
        digest_target_chars: want_int(d, "digest_target_chars", p, def.digest_target_chars)?,
        stall_notice: want_bool(d, "stall_notice", p, def.stall_notice)?,
        // Validated below with `__post_init__`'s own message.
        stall_repeat_hours: lookup(d, "stall_repeat_hours")?
            .and_then(node_f64)
            .unwrap_or(def.stall_repeat_hours),
        quarantine_low_trust: want_bool(d, "quarantine_low_trust", p, def.quarantine_low_trust)?,
        trusted_sources: match lookup(d, "trusted_sources")? {
            None | Some(Node::Null) => Vec::new(),
            Some(node) => want_str_list(node, &format!("{p}.trusted_sources"))?,
        },
        assistant_claims: match lookup(d, "assistant_claims")? {
            None | Some(Node::Null) => def.assistant_claims.clone(),
            Some(Node::Str(s)) if s.is_empty() => def.assistant_claims.clone(),
            Some(Node::Str(s)) => s.clone(),
            Some(other) => {
                return Err(wrong_type(
                    &format!("{p}.assistant_claims"),
                    "a string",
                    other,
                ));
            }
        },
        extract_relations: want_bool(d, "extract_relations", p, def.extract_relations)?,
        min_relation_confidence: want_float(
            d,
            "min_relation_confidence",
            p,
            def.min_relation_confidence,
        )?,
        relation_quarantine_below: want_float(
            d,
            "relation_quarantine_below",
            p,
            def.relation_quarantine_below,
        )?,
        retype_quarantined_max: want_int(
            d,
            "retype_quarantined_max",
            p,
            def.retype_quarantined_max,
        )?,
        write_dedup_min_jaccard: want_float(
            d,
            "write_dedup_min_jaccard",
            p,
            def.write_dedup_min_jaccard,
        )?,
        alias_candidate_min_cosine: want_float(
            d,
            "alias_candidate_min_cosine",
            p,
            def.alias_candidate_min_cosine,
        )?,
        known_facts_window: match lookup(d, "known_facts_window")? {
            None | Some(Node::Null) => 0,
            Some(_) => want_int(d, "known_facts_window", p, 0)?,
        },
        known_members_window: match lookup(d, "known_members_window")? {
            None | Some(Node::Null) => 0,
            Some(_) => want_int(d, "known_members_window", p, 0)?,
        },
        literal_gate: want_str(d, "literal_gate", p, &def.literal_gate)?,
        literal_gate_scope: want_str(d, "literal_gate_scope", p, &def.literal_gate_scope)?,
        span_gate: want_str(d, "span_gate", p, &def.span_gate)?,
        chronicle: want_bool(d, "chronicle", p, def.chronicle)?,
    };
    // DreamConfig.__post_init__ (utils/config.py:503-509).
    if let Some(hours) = lookup(d, "stall_repeat_hours")? {
        match node_f64(hours) {
            Some(h) if h.is_finite() && h > 0.0 => {}
            _ => {
                return Err(refuse(
                    "memory.dream.stall_repeat_hours must be a number of hours greater than 0",
                ));
            }
        }
    }
    Ok(dream)
}

/// A list of strings (`list[str]` dataclass fields); anything else refuses.
fn want_str_list(node: &Node, path: &str) -> Result<Vec<String>, ConfigError> {
    match node {
        Node::Seq(items) => items
            .iter()
            .map(|item| match item {
                Node::Str(s) => Ok(s.clone()),
                other => Err(wrong_type(path, "a list of strings", other)),
            })
            .collect(),
        other => Err(wrong_type(path, "a list of strings", other)),
    }
}

/// A principal list: a YAML list of strings, each non-blank after Python's
/// `strip()`; returns the stripped, lower-cased names.
fn principal_list(c: &[(Node, Node)], key: &str) -> Result<Vec<String>, ConfigError> {
    let bad = || refuse(format!("coordination.{key} must be a list of names"));
    match lookup(c, key)? {
        None => Ok(Vec::new()),
        Some(Node::Seq(items)) => items
            .iter()
            .map(|item| match supported(item)? {
                Node::Str(s) if !py_strip(s).is_empty() => Ok(py_strip(s).to_lowercase()),
                _ => Err(bad()),
            })
            .collect(),
        Some(_) => Err(bad()),
    }
}

/// `CoordinationConfig.__post_init__` (utils/config.py:1552-1592), with the
/// wake and maintainer constructors it calls.
fn read_coordination(c: &[(Node, Node)]) -> Result<CoordinationConfig, ConfigError> {
    let enabled = match lookup(c, "enabled")? {
        None => true,
        Some(Node::Bool(b)) => *b,
        Some(_) => return Err(refuse("coordination.enabled must be a boolean")),
    };
    match lookup(c, "maintainer")? {
        None => {}
        Some(Node::Map(m)) => validate_maintainer(m)?,
        Some(_) => return Err(refuse("coordination.maintainer must be a mapping")),
    }
    let wake = match lookup(c, "wake")? {
        None => WakeConfig::default(),
        Some(Node::Map(w)) => read_wake(w)?,
        Some(_) => return Err(refuse("coordination.wake must be a mapping of wake caps")),
    };
    if let Some(node) = lookup(c, "awareness_limit")?
        && !matches!(node, Node::Int(i) if (1..=20).contains(i))
    {
        return Err(refuse(
            "coordination.awareness_limit must be an integer in 1..20",
        ));
    }
    if let Some(node) = lookup(c, "audit_retention_days")?
        && exact_int_at_least(node, 0).is_none()
    {
        return Err(refuse(
            "coordination.audit_retention_days must be a whole number of days, 0 or more",
        ));
    }
    let allowed = principal_list(c, "allowed_principals")?;
    let notice = principal_list(c, "daemon_notice_principals")?;
    let maintainers = principal_list(c, "maintainer_principals")?;
    let not_owner = principal_list(c, "not_owner_principals")?;
    let mut shared: Vec<&str> = [DAEMON_PRINCIPAL, DEFAULT_PRINCIPAL]
        .into_iter()
        .filter(|p| maintainers.iter().any(|m| m == p))
        .collect();
    shared.sort_unstable();
    if !shared.is_empty() {
        return Err(refuse(format!(
            "coordination.maintainer_principals cannot name {}",
            shared.join(", ")
        )));
    }
    let defaults = CoordinationConfig::default();
    let present = |key: &str| raw_lookup(c, key).is_some();
    let dedupe = |names: Vec<String>| {
        let mut out: Vec<String> = Vec::new();
        for n in names {
            if !out.contains(&n) {
                out.push(n);
            }
        }
        out
    };
    Ok(CoordinationConfig {
        enabled,
        wake,
        awareness_limit: match lookup(c, "awareness_limit")? {
            Some(Node::Int(i)) => *i,
            _ => defaults.awareness_limit,
        },
        allowed_principals: if present("allowed_principals") {
            dedupe(allowed)
        } else {
            defaults.allowed_principals
        },
        daemon_notice_principals: dedupe(notice),
        maintainer_principals: dedupe(maintainers),
        not_owner_principals: dedupe(not_owner),
        audit_retention_days: lookup(c, "audit_retention_days")?
            .and_then(|n| exact_int_at_least(n, 0))
            .unwrap_or(defaults.audit_retention_days),
        maintainer_per_recipient_per_hour: match lookup(c, "maintainer")? {
            Some(Node::Map(m)) => lookup(m, "maintainer_per_recipient_per_hour")?
                .and_then(|n| exact_int_at_least(n, 0))
                .unwrap_or(defaults.maintainer_per_recipient_per_hour),
            _ => defaults.maintainer_per_recipient_per_hour,
        },
        maintainer_rp_id: maintainer_text(c, "rp_id"),
        maintainer_origin: maintainer_text(c, "origin"),
    })
}

/// A `coordination.maintainer` string (`validate_maintainer` has refused
/// any other type), "" when absent.
fn maintainer_text(c: &[(Node, Node)], key: &str) -> String {
    match raw_lookup(c, "maintainer") {
        Some(Node::Map(m)) => match raw_lookup(m, key) {
            Some(Node::Str(s)) => s.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// `MaintainerConfig(**mapping)`: unknown or non-string keys are a
/// TypeError; then its `__post_init__`.
fn validate_maintainer(m: &[(Node, Node)]) -> Result<(), ConfigError> {
    const FIELDS: [&str; 3] = ["rp_id", "origin", "maintainer_per_recipient_per_hour"];
    for (key, _) in m {
        supported(key)?;
        match key {
            Node::Str(k) if FIELDS.contains(&k.as_str()) => {}
            _ => return Err(refuse("coordination.maintainer: unexpected key")),
        }
    }
    for key in ["rp_id", "origin"] {
        if let Some(node) = lookup(m, key)?
            && !matches!(node, Node::Str(_))
        {
            return Err(refuse(
                "coordination.maintainer.rp_id and .origin must be strings",
            ));
        }
    }
    if let Some(node) = lookup(m, "maintainer_per_recipient_per_hour")?
        && exact_int_at_least(node, 0).is_none()
    {
        return Err(refuse(
            "coordination.maintainer.maintainer_per_recipient_per_hour must be a whole number, 0 or more",
        ));
    }
    Ok(())
}

/// `WakeConfig(**{k: v ... if k not in RETIRED_WAKE_KEYS})`: an unknown or
/// non-string key is a TypeError; then its `__post_init__`.
fn read_wake(w: &[(Node, Node)]) -> Result<WakeConfig, ConfigError> {
    for (key, _) in w {
        supported(key)?;
        match key {
            Node::Str(k)
                if WakeConfig::NAMES.contains(&k.as_str())
                    || RETIRED_WAKE_KEYS.contains(&k.as_str()) => {}
            _ => return Err(refuse("coordination.wake: unexpected key")),
        }
    }
    let mut values = WakeConfig::default().values();
    for (slot, name) in values.iter_mut().zip(WakeConfig::NAMES) {
        let floor = if name == "active_seconds" { 1 } else { 0 };
        if let Some(node) = lookup(w, name)? {
            *slot = exact_int_at_least(node, floor).ok_or_else(|| {
                refuse(format!(
                    "coordination.wake.{name} must be a whole number of at least {floor}"
                ))
            })?;
        }
    }
    let [a, b, c, d, e, f] = values;
    Ok(WakeConfig {
        per_recipient_per_hour: a,
        urgent_per_sender_per_hour: b,
        nightly_total: c,
        fan_out_stagger_seconds: d,
        active_seconds: e,
        authority_per_sender_per_hour: f,
    })
}

/// `MemoryPolicyConfig.__post_init__` (utils/config.py:1361-1374).
fn validate_memory_policy(p: &[(Node, Node)]) -> Result<(), ConfigError> {
    let is_variant =
        |n: &Node| matches!(n, Node::Str(s) if MEMORY_POLICY_VARIANTS.contains(&s.as_str()));
    if let Some(variant) = lookup(p, "variant")?
        && !is_variant(variant)
    {
        return Err(refuse(
            "memory_policy.variant must be one of none, compact, full_separate_hook",
        ));
    }
    if let Some(arms) = lookup(p, "ab_arms")? {
        let Node::Seq(items) = arms else {
            return Err(refuse("memory_policy.ab_arms must be a list of variants"));
        };
        for item in items {
            supported(item)?;
        }
        if !items.iter().all(is_variant) {
            return Err(refuse("memory_policy.ab_arms must be a list of variants"));
        }
        if items.len() == 1 {
            return Err(refuse("memory_policy.ab_arms needs at least two arms"));
        }
    }
    Ok(())
}

/// The fields of a validated `memory_policy` mapping.
fn read_memory_policy(p: &[(Node, Node)]) -> MemoryPolicyConfig {
    let mut out = MemoryPolicyConfig::default();
    if let Some(Node::Str(v)) = raw_lookup(p, "variant") {
        out.variant = v.clone();
    }
    if let Some(Node::Seq(items)) = raw_lookup(p, "ab_arms") {
        out.ab_arms = items
            .iter()
            .filter_map(|n| match n {
                Node::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect();
    }
    out
}

/// `UpdatesConfig.__post_init__` (utils/config.py:1628-1633).
fn read_updates(u: &[(Node, Node)]) -> Result<UpdatesConfig, ConfigError> {
    let d = UpdatesConfig::default();
    let flag = |key: &str, default: bool| match lookup(u, key)? {
        None => Ok(default),
        Some(Node::Bool(b)) => Ok(*b),
        Some(_) => Err(refuse(format!("updates.{key} must be a boolean"))),
    };
    let check_releases = flag("check_releases", d.check_releases)?;
    let unattended_clients = flag("unattended_clients", d.unattended_clients)?;
    let unattended_daemon = flag("unattended_daemon", d.unattended_daemon)?;
    let check_interval_seconds = match lookup(u, "check_interval_seconds")? {
        None => d.check_interval_seconds,
        Some(node) => exact_int_at_least(node, 60).ok_or_else(|| {
            refuse("updates.check_interval_seconds must be a whole number of seconds, 60 or more")
        })?,
    };
    Ok(UpdatesConfig {
        check_releases,
        unattended_clients,
        unattended_daemon,
        check_interval_seconds,
    })
}

#[cfg(test)]
mod tests {
    //! Expected values come from the Python oracle: each YAML here was run
    //! through `MemoryService(data_dir=..., config_path=...)` at master
    //! 35b8f5d2 (load_config + the reference write + the MCP overlay).
    use super::*;

    /// `memory_search` serves 1,200 code points of entry text by default;
    /// a config file that sets its own `entry_text_chars` keeps that value.
    #[test]
    fn search_entry_text_cap_defaults_to_1200_and_an_explicit_value_wins() {
        assert_eq!(cfg("").memory.mcp.entry_text_chars, 1200);
        assert_eq!(
            cfg("memory:\n  top_k: 8\n").memory.mcp.entry_text_chars,
            1200
        );
        let explicit = cfg("memory:\n  mcp:\n    entry_text_chars: 600\n");
        assert_eq!(explicit.memory.mcp.entry_text_chars, 600);
    }

    #[test]
    fn relative_age_is_read_by_python_truthiness() {
        assert!(cfg("").time.relative_age);
        assert!(!cfg("time:\n  relative_age: false\n").time.relative_age);
        assert!(!cfg("time:\n  relative_age: null\n").time.relative_age);
        assert!(cfg("time:\n  relative_age: yes please\n").time.relative_age);
    }

    /// Python stores a YAML null on these caps as `None` and reads each as
    /// off, as it reads 0 (recall: `x or None`, service.py:9401-9407 into
    /// recall.py:195 and 262-264; deep dream: service_dream.py:3459 and
    /// 4400 into graph_consolidation.py:132, and truthiness at
    /// service_dream.py:3750, 3753, 3800 and 3815; lessons:
    /// service_dream.py:806; `delete_confirm_threshold`: service.py:3487-3489;
    /// `betweenness_sample`: graph_insight.py:28), so a config that sets
    /// them null starts and runs with that cap off.
    #[test]
    fn null_caps_read_as_off_like_python() {
        const LEAVES: [&str; 12] = [
            "memory.delete_confirm_threshold",
            "memory.recall.expand_budget",
            "memory.recall.max_searches_per_hop",
            "memory.recall.max_total_searches",
            "memory.recall.time_budget_seconds",
            "memory.deep_dream.max_fallback_mentions",
            "memory.deep_dream.auto_min_new_entities",
            "memory.deep_dream.auto_interval_days",
            "memory.deep_dream.review_queue_alert_pending",
            "memory.deep_dream.review_queue_alert_age_days",
            "memory.lessons.synthesis_max_signals",
            "memory.graph_insight.betweenness_sample",
        ];
        for null in ["null", "~", ""] {
            let c = cfg(&format!(
                "memory:\n  delete_confirm_threshold: {null}\n  recall:\n    \
                 expand_budget: {null}\n    \
                 max_searches_per_hop: {null}\n    max_total_searches: {null}\n    \
                 time_budget_seconds: {null}\n  deep_dream:\n    \
                 max_fallback_mentions: {null}\n    auto_min_new_entities: {null}\n    \
                 auto_interval_days: {null}\n    review_queue_alert_pending: {null}\n    \
                 review_queue_alert_age_days: {null}\n  lessons:\n    \
                 synthesis_max_signals: {null}\n  graph_insight:\n    \
                 betweenness_sample: {null}\n"
            ));
            assert_eq!(c.memory.delete_confirm_threshold, 0, "{null:?}");
            let dd = &c.deep_dream;
            assert_eq!(
                (dd.auto_min_new_entities, dd.review_queue_alert_pending),
                (0, 0),
                "{null:?}"
            );
            assert_eq!(
                (dd.auto_interval_days, dd.review_queue_alert_age_days),
                (0.0, 0.0),
                "{null:?}"
            );
            // `betweenness_sample` is `sample and ...`: a null runs exact
            // betweenness, as 0 does and as this daemon always does.
            assert_eq!(c.memory.graph_insight.betweenness_sample, 0, "{null:?}");
            let r = &c.memory.recall;
            assert_eq!(
                (
                    r.expand_budget,
                    r.max_searches_per_hop,
                    r.max_total_searches
                ),
                (0, 0, 0),
                "{null:?}"
            );
            assert_eq!(r.time_budget_seconds, 0.0, "{null:?}");
            assert_eq!(c.deep_dream.max_fallback_mentions, 0, "{null:?}");
            assert_eq!(c.memory.lessons_synthesis_max_signals, 0, "{null:?}");
            // Python keeps the None itself where it serves the value: the
            // Console's running value and the signed `asdict` view.
            for leaf in LEAVES {
                assert_eq!(
                    c.user_leaves.get(leaf),
                    Some(&Value::Null),
                    "{leaf} {null:?}"
                );
            }
            for key in [
                "max_fallback_mentions",
                "auto_min_new_entities",
                "auto_interval_days",
                "review_queue_alert_pending",
                "review_queue_alert_age_days",
            ] {
                assert_eq!(dd.as_dict[key], Value::Null, "{key} {null:?}");
            }
        }
        // Near misses: an absent key keeps its default, a number is read as
        // written, and a non-number still refuses with the same message.
        // `review_queue_alert_min_pending` is no cap: Python compares
        // `merge >= None` (service_dream.py:3817), so its null still refuses.
        match load_str("memory:\n  deep_dream:\n    review_queue_alert_min_pending: null\n") {
            Err(ConfigError::Refused(msg)) => assert_eq!(
                msg,
                "memory.deep_dream.review_queue_alert_min_pending must be an integer, got null"
            ),
            Ok(_) => panic!("review_queue_alert_min_pending: null started"),
        }
        match load_str("memory:\n  delete_confirm_threshold: abc\n") {
            Err(ConfigError::Refused(msg)) => assert_eq!(
                msg,
                "memory.delete_confirm_threshold must be an integer, got a string"
            ),
            Ok(_) => panic!("delete_confirm_threshold: abc started"),
        }
        let d = cfg("memory:\n  recall:\n    driver: mechanical\n")
            .memory
            .recall;
        assert_eq!(d, RecallConfig::default());
        let r =
            cfg("memory:\n  recall:\n    time_budget_seconds: 2.5\n    max_total_searches: 4\n")
                .memory
                .recall;
        assert_eq!((r.time_budget_seconds, r.max_total_searches), (2.5, 4));
        for (section, key, want) in [
            ("recall", "time_budget_seconds", "a number"),
            ("recall", "expand_budget", "an integer"),
            ("recall", "max_searches_per_hop", "an integer"),
            ("recall", "max_total_searches", "an integer"),
            ("deep_dream", "max_fallback_mentions", "an integer"),
            ("lessons", "synthesis_max_signals", "an integer"),
            ("graph_insight", "betweenness_sample", "an integer"),
            ("deep_dream", "auto_min_new_entities", "an integer"),
            ("deep_dream", "auto_interval_days", "a number"),
            ("deep_dream", "review_queue_alert_pending", "an integer"),
            ("deep_dream", "review_queue_alert_age_days", "a number"),
        ] {
            match load_str(&format!("memory:\n  {section}:\n    {key}: abc\n")) {
                Err(ConfigError::Refused(msg)) => assert_eq!(
                    msg,
                    format!("memory.{section}.{key} must be {want}, got a string")
                ),
                Ok(_) => panic!("memory.{section}.{key}: abc started"),
            }
        }
    }

    #[test]
    fn deep_dream_switches_default_on_and_type_check() {
        let d = cfg("").deep_dream;
        assert!(d.judges_enabled && d.analyzer_file_duplicates);
        let d = cfg("memory:
  deep_dream:
    judges_enabled: false
    min_similarity: 0.5
")
        .deep_dream;
        assert!(!d.judges_enabled && d.analyzer_file_duplicates);
        let d = cfg("memory:
  deep_dream:
    analyzer_file_duplicates: false
")
        .deep_dream;
        assert!(d.judges_enabled && !d.analyzer_file_duplicates);
        assert!(refused(
            "memory:
  deep_dream:
    judges_enabled: 1
"
        ));
        assert!(refused(
            "memory:
  deep_dream: 5
"
        ));
    }

    fn cfg(text: &str) -> Config {
        match load_str(text) {
            Ok(c) => c,
            Err(e) => panic!("refused {text:?}: {e}"),
        }
    }

    /// Multi-band presets and non-balanced retention policies parse but
    /// refuse startup, naming the flat migration (never the retired Python
    /// engine); one balanced band of any name starts.
    #[test]
    fn retired_band_layouts_refuse_startup() {
        let refusal = |text: &str| retired_band_refusal(&cfg(text).memory);
        for preset in ["continuum", "titans", "moneta", "yaad", "memora"] {
            let msg = refusal(&format!("memory:\n  miras:\n    preset: {preset}\n"))
                .unwrap_or_else(|| panic!("{preset} started"));
            assert!(
                msg.contains(&format!(
                    "memory.miras.preset \"{preset}\" configures 8 bands"
                )),
                "{msg}"
            );
            assert!(
                msg.contains("with this daemon stopped")
                    && msg.contains("`pseudolife-mcp migrate-flat`")
                    && msg.contains("`pseudolife-mcp migrate-flat --help`"),
                "{msg}"
            );
            // A Docker (release) install has no native daemon binary on the
            // host: the refusal names the route that runs there, the client
            // that carries it, and the stop the route requires (#2099).
            assert!(
                msg.contains(
                    "`pseudolife-mcp migrate-flat --docker --apply --external-recovery-verified`"
                ) && msg.contains("`pseudolife-mcp update --clients-only`")
                    && msg.contains("`docker stop pseudolife-mcp-daemon`"),
                "{msg}"
            );
            // The native route still stands where both binaries exist.
            assert!(
                msg.contains(
                    "`pseudolife-mcp migrate-flat --apply --data-dir PATH --external-recovery-verified`"
                ),
                "{msg}"
            );
            assert!(!msg.contains('\n'), "update relays the last line: {msg}");
            assert!(!msg.contains("Python"), "{msg}");
        }
        let two = "memory:\n  miras:\n    preset: custom\n    bands:\n      - name: hot\n      - {max_entries: 3}\n";
        assert!(refusal(two).unwrap().contains("configures 2 bands"));
        for policy in ["recency_heavy", "surprise_heavy"] {
            let text = format!(
                "memory:\n  miras:\n    preset: custom\n    bands:\n      - {{name: flat, max_entries: 5, retention_policy: {policy}}}\n"
            );
            let msg = refusal(&text).unwrap_or_else(|| panic!("{policy} started"));
            assert!(
                msg.contains(&format!("retention_policy \"{policy}\" is retired")),
                "{msg}"
            );
            assert!(msg.ends_with("Set it to balanced."), "one fix: {msg}");
            assert!(!msg.contains("migrate-flat"), "one fix: {msg}");
        }
        // The near misses that start: the default, flat, and one balanced band.
        assert_eq!(refusal(""), None);
        assert_eq!(refusal("memory:\n  miras:\n    preset: flat\n"), None);
        assert_eq!(
            refusal(
                "memory:\n  miras:\n    preset: custom\n    bands:\n      - {name: hot, max_entries: 5}\n"
            ),
            None
        );
        assert_eq!(
            refusal(
                "memory:\n  miras:\n    preset: custom\n    bands:\n      - {name: flat, retention_policy: balanced}\n"
            ),
            None
        );
    }

    #[test]
    fn the_default_limit_is_ten_thousand_and_a_set_limit_stays() {
        let limit = |text: &str| cfg(text).memory.band_specs[0].max_entries;
        assert_eq!(Config::default().memory.band_specs[0].max_entries, 10_000);
        for text in ["", "memory: {}\n", "memory: {miras: {preset: flat}}\n"] {
            assert_eq!(limit(text), 10_000, "{text:?}");
        }
        // Lower, exactly the previous default, and higher.
        for set in [3000, 5250, 20_000] {
            let text = format!(
                "memory: {{miras: {{preset: custom, bands: [{{name: flat, max_entries: {set}}}]}}}}\n"
            );
            assert_eq!(limit(&text), set);
        }
    }

    #[test]
    fn shadow_config_and_environment_are_explicit() {
        assert!(!cfg("").read_only);
        assert!(cfg("read_only: true").read_only);
        assert!(!cfg("read_only: false").read_only);
        assert!(load_str("read_only: 1").is_err());
        assert!(load_str("read_only: 'yes'").is_err());
        assert!(load_str("read_only: {enabled: true}").is_err());
        assert!(load_str("read_only: {}").is_err());
        assert!(load_str("read_only: [true]").is_err());
        assert!(load_str("read_only: null").is_err());
        assert!(load_str("'read_only: true'").is_err());
        assert!(load_str("[read_only]").is_err());
        assert!(
            DaemonEnv::from_env(&env_of(&[("PSEUDOLIFE_READ_ONLY", "1")]))
                .unwrap()
                .read_only
        );
        assert!(
            !DaemonEnv::from_env(&env_of(&[("PSEUDOLIFE_READ_ONLY", "0")]))
                .unwrap()
                .read_only
        );
        assert!(DaemonEnv::from_env(&env_of(&[("PSEUDOLIFE_READ_ONLY", "true")])).is_err());
    }

    fn refused(text: &str) -> bool {
        matches!(load_str(text), Err(ConfigError::Refused(_)))
    }

    #[test]
    fn collection_tags_and_unhashable_keys_refuse_like_safe_load() {
        // yaml.safe_load, probed 2026-10-09: ConstructorError for each.
        for text in [
            "!!foo {}\n",
            "other: !!str {}\n",
            "? [x]\n: 1\n",
            "? {a: 1}\n: 1\n",
            "!!map [1]\n",
        ] {
            assert!(refused(text), "{text:?}");
        }
        for text in ["!!map {memory: {top_k: 3}}\n", "x: !!seq [1]\n"] {
            assert!(!refused(text), "{text:?}");
        }
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |name: &str| {
            owned
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pl-config-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_match_the_dataclasses_plus_overlay() {
        let c = Config::default();
        assert_eq!(c.memory.top_k, 8);
        assert!(!c.memory.hide_superseded);
        assert_eq!(c.memory.search_confidence_floor, 0.0);
        assert!(!c.memory.recency_boost_enabled);
        assert_eq!(c.memory.recency_base_half_life_s, 86400.0);
        assert_eq!(c.memory.preset, "flat");
        assert_eq!(c.memory.bands, vec!["flat"]);
        assert_eq!(
            c.memory.search,
            SearchConfig {
                min_score: 0.25,
                fusion: "weighted_sum".into(),
                candidate_pool_multiplier: 1,
                contiguity_neighbors: 0,
                timeline_channel: false,
                stale_policy: "annotate".into(),
            }
        );
        assert_eq!(
            c.memory.bm25,
            Bm25Config {
                enabled: true,
                k1: 1.5,
                b: 0.75,
                weight: 0.3,
                top_n: 20,
                min_score: 0.1,
                cortex_enabled: false,
            }
        );
        assert!(!c.memory.reranker_enabled);
        assert_eq!(c.embedding.model_name, "Qwen/Qwen3-Embedding-0.6B");
        assert_eq!(c.embedding.device, "cuda");
        assert_eq!(c.embedding.backend, "torch");
        assert_eq!(
            c.embedding.query_prefix,
            "Instruct: Given a web search query, retrieve relevant passages that answer the query\nQuery:"
        );
        assert_eq!(c.embedding.max_seq_length, 512);
        assert!(c.coordination.enabled);
        assert_eq!(
            c.updates,
            UpdatesConfig {
                check_releases: true,
                unattended_clients: false,
                unattended_daemon: false,
                check_interval_seconds: 21600,
            }
        );
        assert!(c.dream.enabled);
        assert!(!c.dream.extractor_configured(&env_of(&[])));
    }

    #[test]
    fn empty_and_falsy_documents_are_defaults() {
        for text in [
            "",
            "# hi\n",
            "---\n",
            "false\n",
            "0\n",
            "0.0\n",
            "[]\n",
            "{}\n",
            "''\n",
            "- a\n- b\n",
            "hello\n",
            "memory: {}\n",
            "memory:\n  nli:\n",
            "1: 2\n",
            "memory_policy:\n",
        ] {
            let loaded = Config {
                user_leaves: JsonMap::new(),
                ..cfg(text)
            };
            assert_eq!(loaded, Config::default(), "{text:?}");
        }
    }

    #[test]
    fn missing_file_is_defaults_and_unreadable_paths_refuse() {
        let dir = scratch("paths");
        assert_eq!(load(&dir.join("absent.yaml")).unwrap(), Config::default());
        // A directory (also what an empty PSEUDOLIFE_MCP_CONFIG becomes).
        assert!(load(&dir).is_err());
        assert!(load(Path::new("")).is_err());
        // Python reads the file as UTF-8 (the container locale) and refuses.
        let latin1 = dir.join("latin1.yaml");
        std::fs::write(&latin1, b"memory:\n  top_k: 4\n# caf\xe9\n").unwrap();
        assert!(load(&latin1).is_err());
        // A leading BOM is skipped, as PyYAML's scanner does.
        let bom = dir.join("bom.yaml");
        std::fs::write(&bom, b"\xef\xbb\xbfmemory:\n  top_k: 4\n").unwrap();
        assert_eq!(load(&bom).unwrap().memory.top_k, 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn top_level_shapes() {
        // `"memory" in raw` on a list compares elements, on a string tests
        // substrings; a hit indexes with a string (TypeError).
        assert!(refused("- memory\n"));
        assert!(refused("sometimes\n"));
        assert!(refused("mymemoryx\n"));
        assert!(refused("5\n"));
        assert!(refused("true\n"));
        assert!(refused(".nan\n"));
        assert!(refused("memory: [\n"));
        assert!(refused("a: 1\n---\nb: 2\n"));
        // PyYAML's reader rejects control characters anywhere.
        assert!(refused("# bell \u{7}\n"));
    }

    #[test]
    fn duplicate_keys_last_wins() {
        assert_eq!(cfg("memory:\n  top_k: 3\n  top_k: 5\n").memory.top_k, 5);
        let c = cfg("memory:\n  top_k: 3\nmemory:\n  hide_superseded: true\n");
        assert_eq!(c.memory.top_k, 8);
        assert!(c.memory.hide_superseded);
    }

    #[test]
    fn anchors_and_merge_keys() {
        assert_eq!(cfg("x: &a 7\nmemory:\n  top_k: *a\n").memory.top_k, 7);
        assert_eq!(
            cfg("base: &b\n  top_k: 9\nmemory:\n  <<: *b\n")
                .memory
                .top_k,
            9
        );
        // Explicit keys beat merged ones; within a list the first wins.
        let c = cfg(
            "a: &a {top_k: 1, hide_superseded: true}\nb: &b {top_k: 2}\n\
                     memory:\n  top_k: 3\n  <<: [*b, *a]\n",
        );
        assert_eq!(c.memory.top_k, 3);
        assert!(c.memory.hide_superseded);
        let c = cfg("a: &a {top_k: 1}\nb: &b {top_k: 2}\nmemory:\n  <<: [*b, *a]\n");
        assert_eq!(c.memory.top_k, 2);
        assert!(refused("memory:\n  <<: 5\n"));
    }

    #[test]
    fn unknown_tags_refuse_even_on_unread_keys() {
        assert!(refused("memory:\n  top_k: !foo 4\n"));
        assert!(refused("other: !foo 4\n"));
        assert!(refused("other: !!int abc\n"));
        assert!(refused("other: !!int 08\n"));
        assert!(refused("other: !!int '1:abc'\n"));
        assert!(refused("other: !!int ''\n"));
        assert_eq!(cfg("memory:\n  top_k: !!int 4\n").memory.top_k, 4);
    }

    #[test]
    fn memory_and_miras_must_be_mappings() {
        for text in [
            "memory:\n",
            "memory: [1]\n",
            "memory: x\n",
            "memory:\n  miras:\n",
            "memory:\n  miras: []\n",
        ] {
            assert!(refused(text), "{text:?}");
        }
    }

    #[test]
    fn presets() {
        let eight = [
            "working", "micro", "instant", "fast", "medium", "slow", "archival", "forever",
        ];
        for preset in ["continuum", "titans", "moneta", "yaad", "memora"] {
            let c = cfg(&format!("memory:\n  miras:\n    preset: {preset}\n"));
            assert_eq!(c.memory.preset, preset);
            assert_eq!(c.memory.bands, eight);
        }
        let c = cfg("memory:\n  miras:\n    preset: flat\n    bands: [{name: x}]\n");
        assert_eq!(c.memory.bands, vec!["flat"]);
        let c = cfg(
            "memory:\n  miras:\n    preset: custom\n    bands:\n      - name: a\n      - max_entries: 3\n",
        );
        assert_eq!(c.memory.preset, "custom");
        assert_eq!(c.memory.bands, vec!["a", "band"]);
        // `update_interval` is served as configured (default 1), never refused.
        let intervals: Vec<Value> = c
            .memory
            .band_specs
            .iter()
            .map(|b| b.update_interval.clone())
            .collect();
        assert_eq!(intervals, vec![Value::from(1), Value::from(1)]);
        let c = cfg(
            "memory:\n  miras:\n    preset: custom\n    bands:\n      - name: a\n        update_interval: '5'\n",
        );
        assert_eq!(c.memory.band_specs[0].update_interval, Value::from("5"));
        let c = cfg("memory:\n  miras:\n    preset: continuum\n");
        assert_eq!(c.memory.band_specs[7].update_interval, Value::from(1000));
        // A string `bands` is iterated by Python; harmless outside custom.
        assert_eq!(
            cfg("memory:\n  miras:\n    bands: abc\n").memory.bands,
            vec!["flat"]
        );
        assert!(refused("memory:\n  miras:\n    preset: Flat\n"));
        assert!(refused("memory:\n  miras:\n    preset:\n"));
        assert!(refused("memory:\n  miras:\n    preset: custom\n"));
        assert!(refused(
            "memory:\n  miras:\n    preset: custom\n    bands: []\n"
        ));
        // `5 or []` is iterated: TypeError.
        assert!(refused("memory:\n  miras:\n    bands: 5\n"));
    }

    #[test]
    fn search_validators() {
        let c = cfg("memory:\n  search:\n    fusion: rrf\n    min_score: 1\n");
        assert_eq!(c.memory.search.fusion, "rrf");
        assert_eq!(c.memory.search.min_score, 1.0);
        for text in [
            "memory:\n  search:\n    fusion: max\n",
            "memory:\n  search:\n    fusion:\n",
            "memory:\n  search:\n    min_score: true\n",
            "memory:\n  search:\n    min_score: 1.5\n",
            "memory:\n  search:\n    min_score: -0.1\n",
            "memory:\n  search:\n    min_score: .nan\n",
            "memory:\n  search:\n    min_score: '0.5'\n",
        ] {
            assert!(refused(text), "{text:?}");
        }
    }

    #[test]
    fn memory_values_are_read() {
        let c = cfg(
            "memory:\n  top_k: 12\n  hide_superseded: true\n  search_confidence_floor: 0.3\n  \
                     recency_boost_enabled: true\n  bm25:\n    enabled: false\n    k1: 2\n    b: 0.5\n    \
                     weight: 0.4\n    top_n: 30\n    min_score: 0.2\n  reranker:\n    enabled: true\n  \
                     search:\n    candidate_pool_multiplier: 3\n    contiguity_neighbors: 2\n    \
                     timeline_channel: true\n",
        );
        assert_eq!(c.memory.top_k, 12);
        assert!(c.memory.hide_superseded);
        assert_eq!(c.memory.search_confidence_floor, 0.3);
        assert!(c.memory.recency_boost_enabled);
        assert_eq!(
            c.memory.bm25,
            Bm25Config {
                enabled: false,
                k1: 2.0,
                b: 0.5,
                weight: 0.4,
                top_n: 30,
                min_score: 0.2,
                cortex_enabled: false,
            }
        );
        assert!(c.memory.reranker_enabled);
        assert_eq!(c.memory.search.candidate_pool_multiplier, 3);
        assert_eq!(c.memory.search.contiguity_neighbors, 2);
        assert!(c.memory.search.timeline_channel);
        let e = cfg(
            "embedding:\n  model_name: m\n  device: cpu\n  backend: onnx\n  query_prefix: ''\n  \
                     max_seq_length: 256\n",
        )
        .embedding;
        assert_eq!(
            e,
            EmbeddingConfig {
                model_name: "m".into(),
                device: "cpu".into(),
                backend: "onnx".into(),
                query_prefix: String::new(),
                max_seq_length: 256,
                ..EmbeddingConfig::default()
            }
        );
    }

    #[test]
    fn half_life_overlay() {
        let half_life = |text: &str| cfg(text).memory.recency_base_half_life_s;
        assert_eq!(half_life("memory:\n  recency_base_half_life_s: 10\n"), 10.0);
        assert_eq!(half_life("memory:\n  top_k: 3\n"), 86400.0);
        // A non-empty mapping is not a leaf: the overlay fills it.
        assert_eq!(
            half_life("memory:\n  recency_base_half_life_s:\n    a: 1\n"),
            86400.0
        );
        // A top-level dotted key is a leaf of that spelling, so the overlay
        // stays off and the library default stands.
        assert_eq!(half_life("memory.recency_base_half_life_s: 5\n"), 3600.0);
    }

    // `ref_top_k` slices the pool and `max_results` is its fallback LIMIT,
    // both untyped in Python: a null and a boolean slice; the LIMIT is
    // whatever `int()` takes, and anything else fails the lenient read.
    #[test]
    fn reference_pool_knobs_take_what_python_uses() {
        let cfg = |text: &str| load_str(text).expect("loads").memory;
        let m = cfg("memory:\n  ref_top_k: null\n  reference:\n    max_results: 5.9\n");
        assert_eq!((m.ref_top_k, m.reference.max_results), (None, Some(5)));
        let m = cfg("memory:\n  ref_top_k: true\n  reference:\n    max_results: null\n");
        assert_eq!((m.ref_top_k, m.reference.max_results), (Some(1), None));
        let m = cfg("memory:\n  ref_top_k: -2\n");
        assert_eq!((m.ref_top_k, m.reference.max_results), (Some(-2), Some(5)));
        assert!(refused("memory:\n  ref_top_k: 3.0\n"));
        assert!(refused("memory:\n  ref_top_k: '3'\n"));
        let m = cfg("memory:\n  reference:\n    max_results: ' 1_0 '\n");
        assert_eq!(m.reference.max_results, Some(10));
        let m = cfg("memory:\n  reference:\n    max_results: .nan\n");
        assert_eq!(m.reference.max_results, None);
        let m = cfg("memory:\n  reference:\n    max_results: five\n");
        assert_eq!(m.reference.max_results, None);
    }

    #[test]
    fn sections_python_refuses_when_not_mappings() {
        for text in [
            "embedding:\n",
            "embedding: x\n",
            "memory:\n  reference:\n",
            "memory:\n  meta_filter:\n",
            "memory:\n  traces:\n",
        ] {
            assert!(refused(text), "{text:?}");
        }
        // The overlay skips a key the user set, even through a dotted key.
        assert!(!refused(
            "memory.meta_filter.enabled: 1\nmemory:\n  meta_filter:\n"
        ));
    }

    #[test]
    fn wake_and_coordination_validators() {
        let c =
            cfg("coordination:\n  wake:\n    nudge_interval_seconds: 5\n    nightly_total: 7\n");
        assert_eq!(c.coordination.wake.nightly_total, 7);
        let c = cfg("coordination:\n  bogus: 1\n  enabled: false\n");
        assert!(!c.coordination.enabled);
        let c = cfg("coordination:\n  wake:\n    active_seconds: 1\n");
        assert_eq!(c.coordination.wake.active_seconds, 1);
        assert!(!refused(
            "coordination:\n  maintainer_principals: [alice, ' Bob ']\n  allowed_principals: [x]\n  \
             awareness_limit: 20\n  audit_retention_days: 0\n  \
             maintainer: {rp_id: h, origin: 'https://h', maintainer_per_recipient_per_hour: 0}\n"
        ));
        for text in [
            "coordination:\n  wake:\n    nightly_total: -1\n",
            "coordination:\n  wake:\n    nightly_total: 5.0\n",
            "coordination:\n  wake:\n    nightly_total: true\n",
            "coordination:\n  wake:\n    active_seconds: 0\n",
            "coordination:\n  wake:\n    bogus: 5\n",
            "coordination:\n  wake:\n    1: 5\n",
            "coordination:\n  wake:\n",
            "coordination:\n  enabled: 'yes'\n",
            "coordination:\n  enabled: 1\n",
            "coordination:\n  awareness_limit: 21\n",
            "coordination:\n  awareness_limit: 0\n",
            "coordination:\n  audit_retention_days: -1\n",
            "coordination:\n  allowed_principals: ['  ']\n",
            "coordination:\n  allowed_principals: alice\n",
            "coordination:\n  allowed_principals:\n",
            "coordination:\n  daemon_notice_principals: [1]\n",
            "coordination:\n  maintainer_principals: [' Default ']\n",
            "coordination:\n  maintainer_principals: [DAEMON]\n",
            "coordination:\n  maintainer:\n",
            "coordination:\n  maintainer:\n    bogus: 1\n",
            "coordination:\n  maintainer:\n    rp_id: 5\n",
            "coordination:\n  maintainer:\n    maintainer_per_recipient_per_hour: -1\n",
        ] {
            assert!(refused(text), "{text:?}");
        }
    }

    /// v59 `coordination.not_owner_principals`, validated and normalized as
    /// tests/test_principals.py pins Python's.
    #[test]
    fn not_owner_principals_is_a_list_of_names() {
        assert!(cfg("").coordination.not_owner_principals.is_empty());
        let c = cfg("coordination:\n  not_owner_principals: [' Friend ', default, friend]\n");
        assert_eq!(c.coordination.not_owner_principals, ["friend", "default"]);
        for text in [
            "coordination:\n  not_owner_principals: friend\n",
            "coordination:\n  not_owner_principals: ['']\n",
            "coordination:\n  not_owner_principals: [3]\n",
            "coordination:\n  not_owner_principals:\n",
        ] {
            assert!(refused(text), "{text:?}");
        }
    }

    #[test]
    fn wake_to_json_keeps_field_order() {
        let json = serde_json::to_string(&WakeConfig::default().to_json()).unwrap();
        assert_eq!(
            json,
            r#"{"per_recipient_per_hour":20,"urgent_per_sender_per_hour":6,"nightly_total":200,"fan_out_stagger_seconds":30,"active_seconds":60,"authority_per_sender_per_hour":60}"#
        );
    }

    #[test]
    fn updates_policy_and_dream_validators() {
        let c = cfg(
            "updates:\n  check_releases: false\n  check_interval_seconds: 60\n  unattended_daemon: true\n",
        );
        assert_eq!(
            c.updates,
            UpdatesConfig {
                check_releases: false,
                unattended_clients: false,
                unattended_daemon: true,
                check_interval_seconds: 60,
            }
        );
        assert!(!refused(
            "memory_policy:\n  variant: none\n  ab_arms: [none, none]\n"
        ));
        assert!(!refused("memory_policy: 5\n"));
        assert!(!refused("memory:\n  dream:\n    stall_repeat_hours: 0.5\n"));
        for text in [
            "updates:\n  check_releases: 1\n",
            "updates:\n  unattended_clients:\n",
            "updates:\n  check_interval_seconds: 59\n",
            "updates:\n  check_interval_seconds: 60.0\n",
            "memory_policy:\n  variant: bogus\n",
            "memory_policy:\n  ab_arms: [none]\n",
            "memory_policy:\n  ab_arms: [none, bogus]\n",
            "memory_policy:\n  ab_arms:\n",
            "memory:\n  dream:\n    stall_repeat_hours: 0\n",
            "memory:\n  dream:\n    stall_repeat_hours: true\n",
            "memory:\n  dream:\n    stall_repeat_hours: .inf\n",
        ] {
            assert!(refused(text), "{text:?}");
        }
    }

    /// Declared divergences: Python starts with these (a `None` section or
    /// an untyped value) and fails later; this port refuses at load.
    #[test]
    fn wrong_types_python_accepts_refuse_here() {
        for text in [
            "memory:\n  search:\n",
            "memory:\n  bm25: 1\n",
            "memory:\n  dream:\n",
            "coordination:\n",
            "updates:\n",
            "memory:\n  recency_base_half_life_s:\n",
            "memory:\n  recency_base_half_life_s: {}\n",
            "memory:\n  top_k: 8.0\n",
            "memory:\n  hide_superseded: 1\n",
            "memory:\n  bm25:\n    k1: x\n",
            "embedding:\n  query_prefix:\n",
            "memory:\n  miras:\n    preset: custom\n    bands: [x, y]\n",
            "memory:\n  miras:\n    preset: custom\n    bands: [{name: 5}]\n",
            "memory:\n  dream:\n    extractor_base_url: 5\n",
        ] {
            assert!(refused(text), "{text:?}");
        }
    }

    /// PyYAML SafeLoader's exact implicit boolean spellings, including the
    /// near misses it keeps as strings. Quotes never opt into bool coercion.
    #[test]
    fn yaml_1_1_boolean_spellings() {
        for (spellings, expected) in [
            (
                [
                    "yes", "Yes", "YES", "true", "True", "TRUE", "on", "On", "ON",
                ],
                true,
            ),
            (
                [
                    "no", "No", "NO", "false", "False", "FALSE", "off", "Off", "OFF",
                ],
                false,
            ),
        ] {
            for spelling in spellings {
                let text = format!(
                    "memory:\n  hide_superseded: {spelling}\ncoordination:\n  enabled: {spelling}\nupdates:\n  check_releases: {spelling}\n"
                );
                let loaded = cfg(&text);
                assert_eq!(loaded.memory.hide_superseded, expected, "{spelling}");
                assert_eq!(loaded.coordination.enabled, expected, "{spelling}");
                assert_eq!(loaded.updates.check_releases, expected, "{spelling}");
                assert_eq!(
                    cfg(&format!("updates:\n  check_releases: ! '{spelling}'\n"))
                        .updates
                        .check_releases,
                    expected,
                    "non-specific tag: {spelling}"
                );
                assert!(refused(&format!(
                    "updates:\n  check_releases: '{spelling}'\n"
                )));
            }
        }
        for spelling in [
            "y", "Y", "n", "N", "yEs", "nO", "oN", "oFF", "tRuE", "fAlSe",
        ] {
            assert!(
                refused(&format!("updates:\n  check_releases: {spelling}\n")),
                "{spelling}"
            );
        }
    }

    /// Numeric and null values match Python, rather than silently changing
    /// an existing config's values at the engine switch.
    #[test]
    fn yaml_1_1_forms_documented() {
        for (spelling, expected) in [
            ("010", 8),
            ("1_0", 10),
            ("0x10", 16),
            ("1:30", 90),
            ("0b11", 3),
        ] {
            assert_eq!(
                cfg(&format!("memory:\n  top_k: {spelling}\n")).memory.top_k,
                expected
            );
        }
        assert!(refused("memory:\n  top_k: 0o10\n"));
        for (text, expected) in [
            ("memory: {top_k: !!int ' 10 '}\n", 10),
            ("memory:\n  top_k: !!int |\n    10\n", 10),
            ("memory: {top_k: !!int ' 010 '}\n", 10),
            ("memory: {top_k: !!int '010 '}\n", 8),
        ] {
            assert_eq!(cfg(text).memory.top_k, expected, "{text}");
        }
        assert!(refused("memory:\n  search:\n    min_score: 1e-1\n"));
        assert_eq!(
            cfg("memory:\n  search:\n    min_score: 1.0e-1\n")
                .memory
                .search
                .min_score,
            0.1
        );
        assert_eq!(
            cfg("memory:\n  recency_base_half_life_s: 1:30.5\n")
                .memory
                .recency_base_half_life_s,
            90.5
        );
        for spelling in ["null", "Null", "NULL", "~", ""] {
            assert_eq!(
                crate::config_io::yaml_load::load_startup(spelling)
                    .unwrap()
                    .unwrap_or(Node::Null),
                Node::Null
            );
        }
        assert_eq!(
            cfg("embedding:\n  query_prefix: 1e5\n")
                .embedding
                .query_prefix,
            "1e5"
        );
        assert_eq!(
            cfg("embedding:\n  query_prefix: 0o10\n")
                .embedding
                .query_prefix,
            "0o10"
        );
    }

    #[test]
    fn yaml_1_1_unrepresentable_values_name_the_fix() {
        for (text, key, value, line, fix) in [
            ("2024-01-01\n", "config.yaml", "2024-01-01", 1, "quote"),
            (
                "embedding:\n  query_prefix: 2024-01-01\n",
                "embedding.query_prefix",
                "2024-01-01",
                2,
                "quote",
            ),
            (
                "embedding:\n  query_prefix: !!binary YQ==\n",
                "embedding.query_prefix",
                "YQ==",
                2,
                "plain value",
            ),
            (
                "coordination:\n  wake:\n    nightly_total: 99999999999999999999\n",
                "coordination.wake.nightly_total",
                "99999999999999999999",
                3,
                "64-bit",
            ),
        ] {
            let error = load_str(text).unwrap_err().to_string();
            assert!(error.contains(fix), "{error}");
            assert!(error.contains(key), "{error}");
            assert!(error.contains(value), "{error}");
            assert!(error.contains(&format!("line {line}, column ")), "{error}");
        }
    }

    #[test]
    fn yaml_1_1_unused_values_do_not_refuse_startup() {
        for text in [
            "updated: 2024-01-01\n",
            "notes: {big: 99999999999999999999, blob: !!binary YQ==}\n",
            "memory: {notes: {updated: 2024-01-01}}\n",
            "embedding: {notes: !!binary YQ==}\n",
            "defaults: &date 2024-01-01\nnotes: *date\n",
            "memory: {top_k: 99999999999999999999, top_k: 7}\n",
        ] {
            assert!(load_str(text).is_ok(), "{text}");
        }
        let error = load_str("updated: &date 2024-01-01\nembedding: {query_prefix: *date}\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("updated at line 1"), "{error}");
        assert!(error.contains("quote"), "{error}");
    }

    #[test]
    fn yaml_1_1_review7_binary_is_refused_on_untyped_readers() {
        for scalar in [
            "!!binary ''",
            "!!binary '===='",
            "!!binary 'A'",
            "!!binary NQ==",
        ] {
            for (text, key) in [
                (
                    format!("time:\n  relative_age: {scalar}\n"),
                    "time.relative_age",
                ),
                (
                    format!("memory:\n  reference: {{max_results: {scalar}}}\n"),
                    "memory.reference.max_results",
                ),
            ] {
                let error = load_str(&text)
                    .expect_err("consumed binary must refuse")
                    .to_string();
                assert!(
                    error.contains(key)
                        && error.contains("line 2")
                        && error.contains("plain value"),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn yaml_1_1_review7_true_gates_are_log_only() {
        for scalar in ["on", "true", "yes", "True", "ON"] {
            let config = cfg(&format!(
                "memory: {{dream: {{literal_gate: {scalar}, span_gate: {scalar}}}}}\n"
            ));
            assert_eq!(config.dream.literal_gate, "log");
            assert_eq!(config.dream.span_gate, "log");
        }
    }

    /// The members hint ships off: no key, a null and the default config
    /// all give 0, and a set window is read as given (#2352 step 3).
    #[test]
    fn known_members_window_defaults_to_off() {
        assert_eq!(Config::default().dream.known_members_window, 0);
        assert_eq!(cfg("memory: {dream: {}}\n").dream.known_members_window, 0);
        assert_eq!(
            cfg("memory: {dream: {known_members_window: null}}\n")
                .dream
                .known_members_window,
            0
        );
        let on = cfg("memory: {dream: {known_members_window: 120}}\n");
        assert_eq!(on.dream.known_members_window, 120);
        assert_eq!(on.dream.known_facts_window, 0);
        assert!(load_str("memory: {dream: {known_members_window: many}}\n").is_err());
    }

    #[test]
    fn yaml_1_1_off_modes_keep_python_effective_behavior() {
        for word in ["off", "Off", "OFF", "false", "no", "!!bool oFf", "! 'off'"] {
            let config = cfg(&format!(
                "memory:\n  dream:\n    literal_gate: {word}\n    span_gate: {word}\n  deep_dream:\n    judge_mode: {word}\n    link_judge_mode: {word}\n    junk_judge_mode: {word}\n    curation_judge_mode: {word}\n    candidate_judge_mode: {word}\n"
            ));
            for mode in [
                &config.deep_dream.judge_mode,
                &config.deep_dream.link_judge_mode,
                &config.deep_dream.junk_judge_mode,
                &config.deep_dream.curation_judge_mode,
                &config.deep_dream.candidate_judge_mode,
            ] {
                assert_eq!(mode, "off", "{word}");
            }
            assert_eq!(config.dream.literal_gate, "log", "{word}");
            assert_eq!(config.dream.span_gate, "log", "{word}");
            assert_eq!(config.deep_dream.as_dict["judge_mode"], Value::Bool(false));
        }
        assert!(refused("embedding: {model_name: off}\n"));
        assert_eq!(
            cfg("embedding: {model_name: 'off'}\n").embedding.model_name,
            "off"
        );
    }

    #[test]
    fn yaml_1_1_lenient_reads_and_malformed_integer_details() {
        let mut failures = Vec::new();
        match load_str(
            "memory: {reference: {max_results: 2024-01-01}}\ntime: {relative_age: 2024-01-01}\n",
        ) {
            Ok(config) => {
                assert_eq!(config.memory.reference.max_results, None);
                assert_eq!(
                    config.memory.reference.max_results_raw,
                    Value::from("2024-01-01")
                );
                assert!(config.time.relative_age);
            }
            Err(_) => failures.push("lenient timestamp readers"),
        }
        let error = load_str("unused:\n  integer: !!int '08'\n")
            .unwrap_err()
            .to_string();
        if !["unused.integer", "line 2", "08", "quote"]
            .iter()
            .all(|part| error.contains(part))
        {
            failures.push("malformed integer location");
        }
        assert!(failures.is_empty(), "{failures:?}");
        assert!(refused("time: {relative_age: !!binary ''}\n"));
    }

    #[test]
    fn yaml_1_1_value_tag_is_constructed_only_as_a_mapping_key() {
        for key in ["=", "!!value '='"] {
            let config = cfg(&format!(
                "memory: {{scopes: {{rollup: {{{key}: general}}}}}}\n"
            ));
            assert_eq!(
                config.memory.scopes_rollup,
                vec![("=".into(), "general".into())]
            );
        }
        assert!(refused("embedding: {query_prefix: =}\n"));
    }

    #[test]
    fn yaml_1_1_scalar_oracle() {
        let corpus: Value =
            serde_json::from_str(include_str!("../harness/goldens/startup-yaml11.json")).unwrap();
        for case in corpus["cases"].as_array().unwrap() {
            let text = case["yaml"].as_str().unwrap();
            let node = crate::config_io::yaml_load::load_startup(text)
                .unwrap_or_else(|e| panic!("{text:?}: {e}"))
                .unwrap_or(Node::Null);
            if let Some(nonfinite) = case["nonfinite"].as_str() {
                let Node::Float(value) = node else {
                    panic!("{text:?}: expected float")
                };
                match nonfinite {
                    "nan" => assert!(value.is_nan()),
                    "inf" => assert_eq!(value, f64::INFINITY),
                    "-inf" => assert_eq!(value, f64::NEG_INFINITY),
                    _ => panic!("unknown nonfinite oracle"),
                }
            } else {
                assert_eq!(node_json(&node), case["expected"], "{text:?}");
            }
        }
    }

    #[test]
    fn extractor_resolution() {
        let none = env_of(&[]);
        let dream = |text: &str| cfg(text).dream;
        assert!(
            !dream("memory:\n  dream:\n    extractor_base_url: http://x\n")
                .extractor_configured(&none)
        );
        assert!(
            dream("memory:\n  dream:\n    extractor_base_url: http://x\n    extractor_model: m\n")
                .extractor_configured(&none)
        );
        assert!(
            dream("memory:\n  dream:\n    fallback_base_url: http://x\n    fallback_model: m\n")
                .extractor_configured(&none)
        );
        assert!(
            dream("memory:\n  dream:\n    extractor_base_url: http://x\n    extractor_model_override: o\n")
                .extractor_configured(&none)
        );
        assert!(
            !dream(
                "memory:\n  dream:\n    extractor_base_url: http://x\n    extractor_model: ''\n"
            )
            .extractor_configured(&none)
        );
        assert!(!dream("memory:\n  dream:\n    enabled: false\n").enabled);

        // Env mode (default): a non-empty variable wins, an empty one falls
        // back to the config value.
        let env_both = env_of(&[
            ("PSEUDOLIFE_DREAM_BASE_URL", "http://e"),
            ("PSEUDOLIFE_DREAM_MODEL", "m"),
        ]);
        assert!(DreamConfig::default().extractor_configured(&env_both));
        let env_fb = env_of(&[
            ("PSEUDOLIFE_DREAM_FALLBACK_BASE_URL", "http://e"),
            ("PSEUDOLIFE_DREAM_FALLBACK_MODEL", "m"),
        ]);
        assert!(DreamConfig::default().extractor_configured(&env_fb));
        let env_url = env_of(&[
            ("PSEUDOLIFE_DREAM_BASE_URL", "http://e"),
            ("PSEUDOLIFE_DREAM_MODEL", ""),
        ]);
        assert!(!DreamConfig::default().extractor_configured(&env_url));
        assert!(
            dream("memory:\n  dream:\n    extractor_model: m\n").extractor_configured(&env_url)
        );

        // Config mode ignores the environment.
        let config_mode = dream("memory:\n  dream:\n    extractor_source: config\n");
        assert!(!config_mode.extractor_configured(&env_both));
        let config_set = dream(
            "memory:\n  dream:\n    extractor_source: config\n    extractor_base_url: http://x\n    \
             extractor_model: m\n",
        );
        assert!(config_set.extractor_configured(&none));
        // Any other source value is env mode.
        let other = dream("memory:\n  dream:\n    extractor_source: bogus\n");
        assert!(other.extractor_configured(&env_both));
    }

    #[test]
    fn config_paths() {
        let cwd = Path::new("/srv");
        let (data, file) = config_path(&env_of(&[]), cwd);
        assert_eq!(data, cwd.join("data"));
        assert_eq!(file, cwd.join("data").join("config.yaml"));
        let (data, file) = config_path(&env_of(&[("PSEUDOLIFE_MCP_DATA_DIR", "")]), cwd);
        assert_eq!(data, cwd.join("data"));
        assert_eq!(file, cwd.join("data").join("config.yaml"));
        let (data, file) = config_path(
            &env_of(&[
                ("PSEUDOLIFE_MCP_DATA_DIR", "/d"),
                ("PSEUDOLIFE_MCP_CONFIG", "/c.yaml"),
            ]),
            cwd,
        );
        assert_eq!(data, PathBuf::from("/d"));
        assert_eq!(file, PathBuf::from("/c.yaml"));
        let (_, file) = config_path(&env_of(&[("PSEUDOLIFE_MCP_CONFIG", "")]), cwd);
        assert_eq!(file, PathBuf::from("."));
    }

    #[test]
    fn daemon_env_defaults() {
        let e = DaemonEnv::from_env(&env_of(&[])).unwrap();
        assert_eq!(
            e,
            DaemonEnv {
                read_only: false,
                host: "127.0.0.1".into(),
                port: 8765,
                token: None,
                tokens_raw: None,
                trust_bind: false,
                database_url: None,
                release_check_disabled: false,
                plugin_dir: None,
                build: None,
                document_roots: None,
            }
        );
    }

    #[test]
    fn daemon_env_parsing() {
        let e = DaemonEnv::from_env(&env_of(&[
            ("PSEUDOLIFE_MCP_HOST", ""),
            ("PSEUDOLIFE_MCP_PORT", " 8_080 "),
            ("PSEUDOLIFE_MCP_TOKEN", ""),
            ("PSEUDOLIFE_MCP_TOKENS", " "),
            ("PSEUDOLIFE_MCP_TRUST_BIND", "TRUE"),
            ("PSEUDOLIFE_MCP_DATABASE_URL", ""),
            ("PSEUDOLIFE_RELEASE_CHECK", " 0\n"),
            ("PSEUDOLIFE_PLUGIN_DIR", "/p"),
            ("PSEUDOLIFE_BUILD_GIT_SHA", "abc"),
            ("PSEUDOLIFE_BUILD_DIRTY", " True "),
            ("PSEUDOLIFE_BUILD_TIME", ""),
            ("PSEUDOLIFE_BUILD_SOURCE", ""),
        ]))
        .unwrap();
        assert_eq!(e.host, "");
        assert_eq!(e.port, 8080);
        assert_eq!(e.token, None);
        assert_eq!(e.tokens_raw.as_deref(), Some(" "));
        assert!(e.trust_bind);
        assert_eq!(e.database_url, None);
        assert!(e.release_check_disabled);
        assert_eq!(e.plugin_dir, Some(PathBuf::from("/p")));
        assert_eq!(
            e.build,
            Some(BuildStamp {
                git_sha: "abc".into(),
                dirty: Some(true),
                built_at: String::new(),
                source: "unknown".into(),
            })
        );

        let e = DaemonEnv::from_env(&env_of(&[
            ("PSEUDOLIFE_MCP_PORT", "+0"),
            ("PSEUDOLIFE_MCP_TOKEN", "t"),
            ("PSEUDOLIFE_MCP_TRUST_BIND", " 1"),
            ("PSEUDOLIFE_RELEASE_CHECK", "00"),
            ("PSEUDOLIFE_BUILD_GIT_SHA", "abc"),
            ("PSEUDOLIFE_BUILD_DIRTY", "yes"),
        ]))
        .unwrap();
        assert_eq!(e.port, 0);
        assert_eq!(e.token.as_deref(), Some("t"));
        assert!(!e.trust_bind);
        assert!(!e.release_check_disabled);
        let build = e.build.unwrap();
        assert_eq!(build.dirty, None);
        assert_eq!(build.built_at, "unknown");
        assert_eq!(build.source, "unknown");

        for port in ["", "abc", "8_", "8__0", "0x10", "1.0"] {
            assert!(
                DaemonEnv::from_env(&env_of(&[("PSEUDOLIFE_MCP_PORT", port)])).is_err(),
                "{port:?}"
            );
        }
        // `int()` accepts these; Python fails only at bind, after the guards.
        for (port, want) in [("-1", -1), ("70000", 70000), ("65536", 65536)] {
            let e = DaemonEnv::from_env(&env_of(&[("PSEUDOLIFE_MCP_PORT", port)])).unwrap();
            assert_eq!(e.port, want, "{port:?}");
        }
        let empty_sha = env_of(&[("PSEUDOLIFE_BUILD_GIT_SHA", "")]);
        assert!(DaemonEnv::from_env(&empty_sha).unwrap().build.is_none());
    }
}
