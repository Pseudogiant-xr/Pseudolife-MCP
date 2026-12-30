//! The graph read as plain rows (`storage::graph::GraphRows`) against the
//! JSON it replaced for `memory_recall` and `memory_graph`: `was` holds the
//! former conversions as they stood, and both sides get the same raw rows.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{Map, Value, json};

use crate::graph_read::{Edge, Relation, Relations, build_subgraph};
use crate::graph_read_tools::facts_by_canonical;
use crate::recall::names_and_degrees;
use crate::storage::graph::{EntityRow, GraphRows, LinkRow, canonical_by_alias, group_aliases};
use crate::stores::cortex::{CortexStore, tests::rec};

/// What PostgreSQL returns: entities and links by id, aliases by alias.
#[derive(Default)]
struct Raw {
    /// (id, canonical, display, etype)
    entities: Vec<(i64, String, String, Option<String>)>,
    /// (alias, entity id)
    aliases: Vec<(String, i64)>,
    /// (src id, relation, dst id, confidence, origin)
    links: Vec<(i64, String, i64, f64, Option<String>)>,
}

impl Raw {
    fn rows(&self) -> GraphRows {
        GraphRows {
            entities: self
                .entities
                .iter()
                .map(|(id, canonical, display, etype)| EntityRow {
                    id: *id,
                    canonical: canonical.clone(),
                    display: display.clone(),
                    etype: etype.clone(),
                    created_at: *id as f64 + 0.25,
                })
                .collect(),
            aliases: group_aliases(self.aliases.iter().cloned()),
            links: (1..)
                .zip(&self.links)
                .map(
                    |(id, (src_id, relation, dst_id, confidence, origin))| LinkRow {
                        id,
                        src_id: *src_id,
                        relation: relation.clone(),
                        dst_id: *dst_id,
                        confidence: *confidence,
                        origin: origin.clone(),
                        asserted_at: id as f64 + 0.5,
                    },
                )
                .collect(),
        }
    }
}

fn relations() -> Relations {
    [
        ("depends-on", true, None),
        ("hosts", false, None),
        ("runs-on", false, Some("hosts")),
        ("uses", false, None),
    ]
    .into_iter()
    .map(|(name, transitive, inverse_of)| {
        let inverse_of = inverse_of.map(str::to_string);
        (
            name.to_string(),
            Relation {
                transitive,
                inverse_of,
            },
        )
    })
    .collect()
}

/// The conversions this reader replaced.
mod was {
    use super::*;

    pub fn graph(raw: &Raw) -> Value {
        let entities: Vec<Value> = raw
            .entities
            .iter()
            .map(|(id, canonical, display, etype)| {
                json!({"id": id, "canonical": canonical, "display": display, "etype": etype,
                    "created_at": *id as f64 + 0.25})
            })
            .collect();
        let mut aliases = Map::new();
        for (alias, id) in &raw.aliases {
            aliases
                .entry(id.to_string())
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap()
                .push(json!(alias));
        }
        let edges: Vec<Value> = (1i64..)
            .zip(&raw.links)
            .map(|(id, (src, relation, dst, confidence, origin))| {
                json!({"id": id, "src_id": src, "relation": relation, "dst_id": dst,
                    "confidence": confidence, "origin": origin, "asserted_at": id as f64 + 0.5})
            })
            .collect();
        json!({"entities": entities, "aliases": aliases, "edges": edges})
    }

    pub fn names_and_degrees(g: &Value) -> (Vec<String>, HashMap<String, usize>) {
        let mut names: Vec<String> = g["entities"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["display"].as_str().map(str::to_string))
            .collect();
        for al in g["aliases"].as_object().unwrap().values() {
            names.extend(
                al.as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|s| s.as_str().map(str::to_string)),
            );
        }
        let mut seen = HashSet::new();
        let vocab = names
            .into_iter()
            .filter(|n| !n.is_empty() && seen.insert(n.clone()))
            .collect();
        let edges: Vec<crate::graph_read::StoredEdge> =
            serde_json::from_value(g["edges"].clone()).unwrap();
        let named: Vec<crate::graph_read::NamedEntity> =
            serde_json::from_value(g["entities"].clone()).unwrap();
        let degrees = crate::graph_read::degrees_by_name(&edges, &named);
        (vocab, degrees.into_iter().collect())
    }

    pub fn edges(g: &Value) -> Vec<Edge> {
        serde_json::from_value(json!(
            g["edges"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| json!({
                    "src": e["src_id"], "relation": e["relation"], "dst": e["dst_id"],
                    "confidence": e["confidence"], "origin": e["origin"],
                }))
                .collect::<Vec<_>>()
        ))
        .unwrap()
    }

    pub fn canonical_by_alias(g: &Value) -> BTreeMap<String, String> {
        let entities: Vec<crate::graph_read::Entity> =
            serde_json::from_value(g["entities"].clone()).unwrap();
        let aliases: BTreeMap<i64, Vec<String>> = g["aliases"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| {
                (
                    k.parse().unwrap(),
                    serde_json::from_value(v.clone()).unwrap(),
                )
            })
            .collect();
        crate::graph_read::alias_canonical_map(&entities, &aliases)
    }
}

/// Every conversion of `raw`, old against new, in content and in order.
fn compare(raw: &Raw, facts: &CortexStore) {
    let old = was::graph(raw);
    assert_eq!(raw.rows().json().to_string(), old.to_string());
    assert_eq!(
        names_and_degrees(raw.rows(), true),
        was::names_and_degrees(&old)
    );
    let (names, degrees) = names_and_degrees(raw.rows(), false);
    assert_eq!((names, degrees.len()), (was::names_and_degrees(&old).0, 0));
    let rows = raw.rows();
    let amap = canonical_by_alias(&rows.entities, &rows.aliases);
    assert_eq!(amap, was::canonical_by_alias(&old));

    let every_fact = facts_by_canonical(facts, &amap, true, None);
    let roots = raw.entities.iter().map(|e| e.0).chain([99]);
    for root in roots {
        for (depth, to) in [(1, None), (2, raw.entities.first().map(|e| e.0))] {
            let sub = raw.rows().subgraph(&relations(), root, depth, to);
            let was = build_subgraph(&was::edges(&old), &relations(), root, depth, to);
            assert_eq!(
                serde_json::to_string(&sub.found).unwrap(),
                serde_json::to_string(&was).unwrap()
            );
            let wanted: BTreeSet<&str> = sub
                .entities
                .iter()
                .filter(|e| sub.found.nodes.contains(&e.id))
                .map(|e| e.canonical.as_str())
                .collect();
            let mut kept = every_fact.clone();
            kept.retain(|canonical, _| wanted.contains(canonical.as_str()));
            assert_eq!(facts_by_canonical(facts, &amap, true, Some(&wanted)), kept);
        }
    }
}

fn store(facts: &[(String, String)]) -> CortexStore {
    let mut store = CortexStore {
        records: facts
            .iter()
            .map(|(entity, value)| rec(entity, "state", value))
            .collect(),
        ..Default::default()
    };
    store.reindex();
    store
}

/// Aliases follow the first alias of their entity, not its id, so entity 5
/// comes before entity 3. A recall cuts its seeds in this order.
#[test]
fn an_entity_with_the_earlier_alias_comes_first() {
    let entity = |id: i64, name: &str| (id, name.to_lowercase(), name.to_string(), None);
    let raw = Raw {
        entities: vec![entity(3, "Ledger"), entity(5, "Gateway")],
        aliases: [("aa", 5), ("bb", 3), ("cc", 5)]
            .map(|(alias, id)| (alias.to_string(), id))
            .to_vec(),
        links: Vec::new(),
    };
    let (names, _) = names_and_degrees(raw.rows(), true);
    assert_eq!(names, ["Ledger", "Gateway", "aa", "cc", "bb"]);
    compare(&raw, &store(&[]));
}

#[test]
fn an_empty_graph_reads_the_same() {
    compare(&Raw::default(), &store(&[]));
}

#[test]
fn plain_rows_read_as_the_json_did() {
    let mut state: u64 = 1533;
    let mut below = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as usize % n
    };
    let words = ["ledger", "gateway", "Ledger", "payments db", "queue", ""];
    let relation = ["depends-on", "runs-on", "uses", "unlisted"];
    let (mut gone, mut alone, mut homeless, mut out_of_order) = (0, 0, 0, 0);
    for _ in 0..400 {
        // Ids up to 12, about half of them taken: links, aliases and facts
        // also point at entities that are gone.
        let ids: Vec<i64> = (1..=12).filter(|_| below(2) == 0).collect();
        let entities: Vec<_> = ids
            .iter()
            .map(|&id| {
                let display = words[below(words.len())].to_string();
                (
                    id,
                    format!("name-{id}"),
                    display,
                    (below(2) == 0).then(|| "tool".to_string()),
                )
            })
            .collect();
        let mut aliases = BTreeMap::new();
        for _ in 0..below(8) {
            let alias = match below(4) {
                0 => format!("name-{}", 1 + below(12)),
                _ => format!("alias-{}", below(20)),
            };
            aliases.insert(alias, 1 + below(12) as i64);
        }
        let links: Vec<_> = (0..below(16))
            .map(|_| {
                let confidence = [0.1, 0.5, 0.8, 1.0, f64::NAN][below(5)];
                let origin = [None, Some(""), Some("agent"), Some("user")][below(4)];
                (
                    1 + below(12) as i64,
                    relation[below(4)].to_string(),
                    1 + below(12) as i64,
                    confidence,
                    origin.map(str::to_string),
                )
            })
            .collect();
        let facts: Vec<_> = (0..below(12))
            .map(|n| {
                let entity = match below(2) {
                    0 => format!("Name {}", 1 + below(12)),
                    _ => format!("alias-{}", below(20)),
                };
                (entity, format!("value {n}"))
            })
            .collect();
        let raw = Raw {
            entities,
            aliases: aliases.into_iter().collect(),
            links,
        };
        let known = |id: &i64| ids.contains(id);
        gone += usize::from(raw.links.iter().any(|l| !known(&l.0) || !known(&l.2)));
        alone += usize::from(
            ids.iter()
                .any(|id| raw.links.iter().all(|l| l.0 != *id && l.2 != *id)),
        );
        let grouped = group_aliases(raw.aliases.iter().cloned());
        out_of_order += usize::from(!grouped.is_sorted_by_key(|(id, _)| *id));
        let facts = store(&facts);
        let rows = raw.rows();
        let amap = canonical_by_alias(&rows.entities, &rows.aliases);
        homeless += usize::from(
            facts_by_canonical(&facts, &amap, true, None)
                .keys()
                .any(|k| raw.entities.iter().all(|e| e.1 != *k)),
        );
        compare(&raw, &facts);
    }
    // The draw holds each odd case many times.
    assert!(
        gone > 50 && alone > 50 && homeless > 50 && out_of_order > 50,
        "links to gone entities {gone}, entities without links {alone}, \
         facts without an entity {homeless}, aliases not in id order {out_of_order}"
    );
}
