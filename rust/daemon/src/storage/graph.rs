//! Graph storage APIs; oracle: storage/postgres.py:2732–3139,4292–4317.
use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use tokio_postgres::{Client, Row};

#[path = "graph_lower.rs"]
mod unicode14;

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock before Unix epoch")
        .as_secs_f64()
}

/// Graph names differ from cortex slot keys.
pub fn norm_name(raw: &str) -> String {
    if crate::mutants::active("graph-normalize") {
        return unicode14::lower(super::py_strip(raw));
    }
    let mut out = String::new();
    for c in unicode14::lower(super::py_strip(raw)).chars() {
        let c = if c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c) || "_/\\.:".contains(c) {
            '-'
        } else {
            c
        };
        if c != '-' || !out.ends_with('-') {
            out.push(c);
        }
    }
    out.trim_matches('-').to_owned()
}

/// Python's `str.lower()` under the pinned Unicode 14 tables (final sigma
/// in context), as the graph's names use it.
pub(crate) fn py_lower(raw: &str) -> String {
    unicode14::lower(raw)
}

/// An entity as its row holds it.
pub struct EntityRow {
    pub id: i64,
    pub canonical: String,
    pub display: String,
    pub etype: Option<String>,
    pub created_at: f64,
}

impl EntityRow {
    fn read(row: &Row) -> Self {
        Self {
            id: row.get(0),
            canonical: row.get(1),
            display: row.get(2),
            etype: row.get(3),
            created_at: row.get(4),
        }
    }

    fn json(&self) -> Value {
        json!({"id": self.id, "canonical": self.canonical, "display": self.display,
            "etype": self.etype, "created_at": self.created_at})
    }
}

/// A live link as its row holds it.
pub struct LinkRow {
    pub id: i64,
    pub src_id: i64,
    pub relation: String,
    pub dst_id: i64,
    pub confidence: f64,
    pub origin: Option<String>,
    pub asserted_at: f64,
}

impl LinkRow {
    fn json(&self) -> Value {
        json!({"id": self.id, "src_id": self.src_id, "relation": self.relation,
            "dst_id": self.dst_id, "confidence": self.confidence, "origin": self.origin,
            "asserted_at": self.asserted_at})
    }
}

/// Each entity's aliases in alias order. The entities stand in the order of
/// their first alias, not of their ids: `memory_recall` offers names, and
/// cuts its seeds, in this order.
pub type Aliases = Vec<(i64, Vec<String>)>;

/// `rows` as `(alias, entity id)` in alias order.
pub(crate) fn group_aliases(rows: impl Iterator<Item = (String, i64)>) -> Aliases {
    let mut place: HashMap<i64, usize> = HashMap::new();
    let mut grouped = Aliases::new();
    for (alias, id) in rows {
        let at = *place.entry(id).or_insert_with(|| {
            grouped.push((id, Vec::new()));
            grouped.len() - 1
        });
        grouped[at].1.push(alias);
    }
    grouped
}

fn aliases_json(aliases: &Aliases) -> Value {
    let by_id = aliases
        .iter()
        .map(|(id, names)| (id.to_string(), json!(names)));
    Value::Object(by_id.collect())
}

/// The whole graph: entities and live links by id, and the aliases.
pub struct GraphRows {
    pub entities: Vec<EntityRow>,
    pub aliases: Aliases,
    pub links: Vec<LinkRow>,
}

impl GraphRows {
    pub(crate) fn json(&self) -> Value {
        // Not one `json!` around the three parts, which would copy them.
        Value::Object(serde_json::Map::from_iter([
            (
                "entities".to_owned(),
                self.entities.iter().map(EntityRow::json).collect(),
            ),
            ("aliases".to_owned(), aliases_json(&self.aliases)),
            (
                "edges".to_owned(),
                self.links.iter().map(LinkRow::json).collect(),
            ),
        ]))
    }

    pub(crate) fn subgraph(
        self,
        relations: &crate::graph_read::Relations,
        root: i64,
        depth: i64,
        to: Option<i64>,
    ) -> Subgraph {
        let links: Vec<crate::graph_read::Edge> = self
            .links
            .into_iter()
            .map(|l| crate::graph_read::Edge {
                src: l.src_id,
                relation: l.relation,
                dst: l.dst_id,
                extra: serde_json::Map::from_iter([
                    ("confidence".to_owned(), json!(l.confidence)),
                    ("origin".to_owned(), json!(l.origin)),
                ]),
            })
            .collect();
        Subgraph {
            found: crate::graph_read::build_subgraph(&links, relations, root, depth, to),
            entities: self.entities,
            aliases: self.aliases,
        }
    }
}

/// The part of the graph around one entity, with every entity and alias of
/// the same read, which the names and facts of that part resolve through.
pub struct Subgraph {
    pub found: crate::graph_read::Subgraph,
    pub entities: Vec<EntityRow>,
    pub aliases: Aliases,
}

/// Every alias with the canonical name of its entity
/// (`graph_read::alias_canonical_map`).
pub fn canonical_by_alias(entities: &[EntityRow], aliases: &Aliases) -> BTreeMap<String, String> {
    let entities: Vec<crate::graph_read::Entity> = entities
        .iter()
        .map(|e| crate::graph_read::Entity {
            id: e.id,
            canonical: e.canonical.clone(),
        })
        .collect();
    crate::graph_read::alias_canonical_map(&entities, &aliases.iter().cloned().collect())
}

pub(crate) async fn ensure_entity_body(
    client: &Client,
    canonical: &str,
    display: Option<&str>,
    etype: Option<&str>,
) -> anyhow::Result<i64> {
    let tx = client;
    let display = display.filter(|s| !s.is_empty()).unwrap_or(canonical);
    let row = tx
        .query_one(
            "INSERT INTO entities (canonical,display,etype,created_at) \
        VALUES ($1,$2,$3,$4) ON CONFLICT (canonical) DO UPDATE \
        SET etype=COALESCE(entities.etype,EXCLUDED.etype) RETURNING id,(xmax=0)",
            &[&canonical, &display, &etype, &now()],
        )
        .await?;
    let id: i64 = row.get(0);
    if row.get::<_, bool>(1) && !canonical.is_empty() && !crate::mutants::active("graph-relink") {
        // Python's necessary substring prefilter; exact graph norm remains
        // authoritative. Mint-only repair is part of this transaction.
        let segment = canonical
            .split('-')
            .reduce(|best, next| {
                if next.chars().count() > best.chars().count() {
                    next
                } else {
                    best
                }
            })
            .unwrap();
        let like = format!(
            "%{}%",
            segment
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        for (table, id_col, text_col) in [
            ("facts", "entity_id", "entity"),
            ("facts", "object_entity_id", "value"),
            ("lessons", "entity_id", "entity"),
            ("lessons", "object_entity_id", "about"),
        ] {
            let rows = tx
                .query(
                    &format!(
                        "SELECT DISTINCT {text_col} FROM {table} \
                WHERE {id_col} IS NULL AND {text_col} IS NOT NULL AND {text_col} ILIKE $1"
                    ),
                    &[&like],
                )
                .await?;
            for row in rows {
                let text: String = row.get(0);
                if norm_name(&text) == canonical {
                    tx.execute(
                        &format!(
                            "UPDATE {table} SET {id_col}=$1 \
                        WHERE {id_col} IS NULL AND {text_col}=$2"
                        ),
                        &[&id, &text],
                    )
                    .await?;
                }
            }
        }
    }
    Ok(id)
}

pub(crate) async fn find_entity_body(client: &Client, name: &str) -> anyhow::Result<Value> {
    let canonical = client
        .query_opt(
            "SELECT id,canonical,display,etype,created_at FROM entities \
        WHERE canonical=$1",
            &[&name],
        )
        .await?;
    let row = match canonical {
        Some(row) if !crate::mutants::active("graph-alias") => Some(row),
        canonical => client
            .query_opt(
                "SELECT e.id,e.canonical,e.display,e.etype,e.created_at \
            FROM entity_aliases a JOIN entities e ON e.id=a.entity_id WHERE a.alias=$1",
                &[&name],
            )
            .await?
            .or(canonical),
    };
    let Some(row) = row else {
        return Ok(Value::Null);
    };
    let mut result = EntityRow::read(&row).json();
    let aliases: Vec<String> = client
        .query(
            "SELECT alias FROM entity_aliases WHERE entity_id=$1 \
        ORDER BY alias",
            &[&row.get::<_, i64>(0)],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    result["aliases"] = json!(aliases);
    Ok(result)
}

/// The canonical name `find_entity` resolves each of `names` to, in one
/// statement: a name that is an entity's canonical is that entity's even
/// where it is also another's alias, and an unknown name is absent.
pub(crate) async fn canonicals_for_names_body(
    client: &Client,
    names: &[String],
) -> anyhow::Result<HashMap<String, String>> {
    Ok(client
        .query(
            "SELECT n.name, COALESCE(c.canonical, e.canonical) \
             FROM (SELECT DISTINCT unnest($1::text[]) AS name) n \
             LEFT JOIN entities c ON c.canonical = n.name \
             LEFT JOIN entity_aliases a ON a.alias = n.name \
             LEFT JOIN entities e ON e.id = a.entity_id \
             WHERE c.id IS NOT NULL OR e.id IS NOT NULL",
            &[&names],
        )
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

async fn add_alias_body(client: &Client, alias: &str, id: i64) -> anyhow::Result<()> {
    client
        .execute(
            "INSERT INTO entity_aliases(alias,entity_id) VALUES($1,$2) \
        ON CONFLICT(alias) DO UPDATE SET entity_id=EXCLUDED.entity_id",
            &[&alias, &id],
        )
        .await?;
    Ok(())
}

async fn entity_id_map_body(client: &Client) -> anyhow::Result<Value> {
    let mut map = serde_json::Map::new();
    for row in client
        .query("SELECT alias,entity_id FROM entity_aliases", &[])
        .await?
    {
        map.insert(row.get(0), json!(row.get::<_, i64>(1)));
    }
    for row in client
        .query("SELECT canonical,id FROM entities", &[])
        .await?
    {
        map.insert(row.get(0), json!(row.get::<_, i64>(1)));
    }
    Ok(Value::Object(map))
}

pub(crate) async fn load_relations_body(client: &Client) -> anyhow::Result<Value> {
    let rows = client
        .query(
            "SELECT name,description,src_type,dst_type,transitive,inverse_of,builtin \
        FROM relations ORDER BY name",
            &[],
        )
        .await?;
    Ok(json!(
        rows.iter()
            .map(|r| json!({"name": r.get::<_, String>(0),
        "description": r.get::<_, String>(1), "src_type": r.get::<_, Option<String>>(2),
        "dst_type": r.get::<_, Option<String>>(3), "transitive": r.get::<_, bool>(4),
        "inverse_of": r.get::<_, Option<String>>(5), "builtin": r.get::<_, bool>(6)}))
            .collect::<Vec<_>>()
    ))
}

pub struct Relation<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub src_type: Option<&'a str>,
    pub dst_type: Option<&'a str>,
    pub transitive: bool,
    pub inverse_of: Option<&'a str>,
}

async fn upsert_relation_body(client: &Client, r: Relation<'_>) -> anyhow::Result<()> {
    client.execute("INSERT INTO relations(name,description,src_type,dst_type,transitive,inverse_of,builtin,created_at) \
        VALUES($1,$2,$3,$4,$5,$6,FALSE,$7) ON CONFLICT(name) DO UPDATE SET \
        description=EXCLUDED.description,src_type=EXCLUDED.src_type,dst_type=EXCLUDED.dst_type,\
        transitive=EXCLUDED.transitive,inverse_of=EXCLUDED.inverse_of",
        &[&r.name, &r.description, &r.src_type, &r.dst_type, &r.transitive, &r.inverse_of, &now()]).await?;
    Ok(())
}

pub struct Edge<'a> {
    pub src_id: i64,
    pub relation: &'a str,
    pub dst_id: i64,
    pub confidence: f64,
    pub origin: Option<&'a str>,
    pub revive: bool,
    pub source_entry_ids: &'a [i64],
}

pub(crate) async fn upsert_edge_body(client: &Client, edge: Edge<'_>) -> anyhow::Result<Value> {
    let tx = client;
    let mut ids = edge.source_entry_ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    if !ids.is_empty() {
        ids = tx
            .query(
                "SELECT id FROM entries WHERE id=ANY($1) AND superseded_at IS NULL \
            ORDER BY id FOR UPDATE",
                &[&ids],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect();
        if ids.is_empty() {
            return Ok(Value::Null);
        }
    }
    let revive = edge.revive || crate::mutants::active("graph-revive");
    let bump = if crate::mutants::active("graph-confidence") {
        "0.0"
    } else {
        "0.05"
    };
    let origin = if crate::mutants::active("graph-origin") {
        "EXCLUDED.origin"
    } else {
        "CASE WHEN CASE edges.origin WHEN 'user' THEN 3 WHEN 'action' THEN 2 WHEN 'agent' THEN 1 ELSE 0 END \
         > CASE EXCLUDED.origin WHEN 'user' THEN 3 WHEN 'action' THEN 2 WHEN 'agent' THEN 1 ELSE 0 END \
         THEN edges.origin ELSE EXCLUDED.origin END"
    };
    // A deliberate revival starts a new assertion. Remove the withdrawn
    // assertion's sources in this same writer transaction, before reviving it.
    if revive {
        tx.execute(
            "DELETE FROM edge_evidence v USING edges g WHERE v.edge_id=g.id \
             AND g.src_id=$1 AND g.relation=$2 AND g.dst_id=$3 AND g.superseded_at IS NOT NULL",
            &[&edge.src_id, &edge.relation, &edge.dst_id],
        )
        .await?;
    }
    let prior = unrecorded_support("edges");
    let row = tx.query_one(&format!("INSERT INTO edges(src_id,relation,dst_id,confidence,origin,asserted_at,has_unrecorded_support) \
        VALUES($1,$2,$3,$4::double precision,$5,$6,$8) ON CONFLICT(src_id,relation,dst_id) DO UPDATE SET \
        confidence=LEAST(0.99,GREATEST(EXCLUDED.confidence,edges.confidence+{bump})), \
        has_unrecorded_support=CASE WHEN edges.superseded_at IS NULL THEN {prior} OR EXCLUDED.has_unrecorded_support \
            WHEN $7 THEN EXCLUDED.has_unrecorded_support ELSE edges.has_unrecorded_support END, \
        origin={origin},superseded_at=CASE WHEN $7 THEN NULL ELSE edges.superseded_at END,\
        asserted_at=EXCLUDED.asserted_at RETURNING id,confidence::text::double precision"),
        &[&edge.src_id, &edge.relation, &edge.dst_id, &edge.confidence, &edge.origin, &now(), &revive, &ids.is_empty()]).await?;
    let id: i64 = row.get(0);
    if !ids.is_empty() {
        tx.execute(
            "INSERT INTO edge_evidence(edge_id,entry_id) SELECT $1,e.id FROM entries e \
            WHERE e.id=ANY($2) AND e.superseded_at IS NULL ON CONFLICT DO NOTHING",
            &[&id, &ids],
        )
        .await?;
    }
    // Psycopg's text-format REAL decoder parses PostgreSQL's shortest
    // spelling, rather than widening its binary float32 value.
    Ok(json!({"id": id, "confidence": row.get::<_, f64>(1)}))
}

/// Check before adding evidence. An older link with notes keeps the old
/// forgetting rule. A link with no rows (including after eviction) was
/// independent of any note we are about to add.
fn unrecorded_support(edge: &str) -> String {
    format!(
        "({edge}.has_unrecorded_support IS TRUE OR NOT EXISTS \
         (SELECT 1 FROM edge_evidence WHERE edge_id={edge}.id))"
    )
}

async fn bless_edge_body(
    client: &Client,
    src: i64,
    relation: &str,
    dst: i64,
    confidence: f64,
) -> anyhow::Result<bool> {
    let live = if crate::mutants::active("graph-bless") {
        ""
    } else {
        " AND superseded_at IS NULL"
    };
    let count = client
        .execute(
            &format!(
                "UPDATE edges SET confidence=GREATEST(confidence,$1::double precision),\
        origin='user',asserted_at=$2 WHERE src_id=$3 AND relation=$4 AND dst_id=$5{live}"
            ),
            &[&confidence, &now(), &src, &relation, &dst],
        )
        .await?;
    Ok(count > 0)
}

async fn supersede_edge_body(
    client: &Client,
    src: i64,
    relation: &str,
    dst: i64,
) -> anyhow::Result<bool> {
    Ok(client
        .execute(
            "UPDATE edges SET superseded_at=$1 WHERE src_id=$2 AND relation=$3 AND dst_id=$4 \
        AND superseded_at IS NULL",
            &[&now(), &src, &relation, &dst],
        )
        .await?
        > 0)
}

async fn unlink(tx: &Client, id: i64) -> anyhow::Result<()> {
    for table in ["facts", "lessons"] {
        for col in ["entity_id", "object_entity_id"] {
            tx.execute(
                &format!("UPDATE {table} SET {col}=NULL WHERE {col}=$1"),
                &[&id],
            )
            .await?;
        }
    }
    Ok(())
}

/// Whether an entity has an alias.
pub(crate) async fn has_alias(client: &Client, id: i64) -> anyhow::Result<bool> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM entity_aliases WHERE entity_id = $1 LIMIT 1",
            &[&id],
        )
        .await?
        .is_some())
}

pub(crate) async fn delete_entity_body(client: &Client, id: i64) -> anyhow::Result<bool> {
    let tx = client;
    unlink(tx, id).await?;
    let deleted = tx
        .query_opt("DELETE FROM entities WHERE id=$1 RETURNING id", &[&id])
        .await?
        .is_some();
    Ok(deleted)
}

pub use super::merge_queue::{Guards, MergeCause};

/// Where both entities hold the same live edge (`own` end theirs, same
/// relation and `other` end), join the two on the survivor's row (#2280).
/// The rule: after the merge, a forget does
/// what it would have done to the two edges before it, so it retires the
/// survivor's edge only when it would have retired both. The joined edge
/// behaves like any `agent` edge with the sources it has: one that was
/// superseded, before the merge or after it, or is evicted after it, no
/// longer holds it. An edge whose every source was evicted before the merge
/// has no row left and is one with no evidence, as below.
///
/// - Origin: the stronger, `user` over `action` over anything else over
///   `agent`, since a forget retires only an `agent` edge. (An upsert ranks
///   an unknown origin below `agent`; here that would make an edge a forget
///   never touches forgettable.) Confidence: the higher.
/// - Evidence: the union, including independent support on either side.
///   For two `agent` edges with evidence on just one side, a `moved` record
///   names the sources that no longer decide retirement on their own.
///
/// With one retired twin, keep just one row and its own evidence (#2607).
/// A live `agent` link yields to the removal. Keep other live links, including
/// those with no recorded origin, as for a forget. Two retired twins stay retired.
async fn join_duplicate_edges(
    tx: &Client,
    from: i64,
    into: i64,
    own: &str,
    other: &str,
    fold: &super::merge_queue::Fold<'_>,
) -> anyhow::Result<()> {
    let twins =
        format!("f.{own}=$1 AND t.{own}=$2 AND t.relation=f.relation AND t.{other}=f.{other}");
    let live = "f.superseded_at IS NULL AND t.superseded_at IS NULL";
    let rows = |edge: &str| format!("SELECT entry_id FROM edge_evidence WHERE edge_id={edge}.id");
    let unknown = format!(
        "f.origin='agent' AND t.origin='agent' AND (EXISTS({f}) <> EXISTS({t}))",
        f = rows("f"),
        t = rows("t")
    );
    let unsourced = tx
        .query(
            &format!(
                "SELECT t.id,f.id,ARRAY({t} UNION {f} ORDER BY 1),EXISTS({t}) \
                 FROM edges f JOIN edges t ON {twins} WHERE {live} AND {unknown} ORDER BY t.id",
                f = rows("f"),
                t = rows("t")
            ),
            &[&from, &into],
        )
        .await?;
    for r in &unsourced {
        let (kept, folded): (i64, i64) = (r.get(0), r.get(1));
        let without = if r.get(3) { folded } else { kept };
        fold.unsourced_edge(kept, folded, without, &r.get::<_, Vec<i64>>(2))
            .await?;
    }
    let rank = |edge: &str| {
        format!(
            "CASE {edge}.origin WHEN 'user' THEN 3 WHEN 'action' THEN 2 WHEN 'agent' THEN 0 ELSE 1 END"
        )
    };
    tx.execute(
        &format!(
            "UPDATE edges t SET confidence=GREATEST(t.confidence,f.confidence),\
             has_unrecorded_support={from_support} OR {into_support},\
             origin=CASE WHEN {f}>{t} THEN f.origin ELSE t.origin END \
             FROM edges f WHERE {twins} AND {live}",
            from_support = unrecorded_support("f"),
            into_support = unrecorded_support("t"),
            f = rank("f"),
            t = rank("t")
        ),
        &[&from, &into],
    )
    .await?;
    tx.execute(
        &format!(
            "INSERT INTO edge_evidence(edge_id,entry_id) SELECT t.id,v.entry_id \
             FROM edges f JOIN edges t ON {twins} JOIN edge_evidence v ON v.edge_id=f.id \
             WHERE {live} ON CONFLICT DO NOTHING"
        ),
        &[&from, &into],
    )
    .await?;
    // Delete the losing row. If the folded side wins, merge_entity_body
    // moves it to the survivor along with the non-duplicate edges.
    tx.execute(
        &format!(
            "DELETE FROM edges WHERE id IN (SELECT CASE \
             WHEN f.superseded_at IS NULL AND t.superseded_at IS NOT NULL \
                  AND f.origin IS DISTINCT FROM 'agent' THEN t.id \
             WHEN f.superseded_at IS NOT NULL AND t.superseded_at IS NULL \
                  AND t.origin = 'agent' THEN t.id \
             ELSE f.id END FROM edges f JOIN edges t ON {twins})"
        ),
        &[&from, &into],
    )
    .await?;
    Ok(())
}

/// Fold `from` into `into`: its edges, facts, lessons, aliases, sources and
/// review proposals move to `into` (proposals that cannot move are closed
/// with a decision row naming `cause`), then `from` is deleted.
pub(crate) async fn merge_entity_body(
    client: &Client,
    from: i64,
    into: i64,
    cause: MergeCause<'_>,
) -> anyhow::Result<bool> {
    if from == into {
        return Ok(false);
    }
    let tx = client;
    if tx
        .query(
            "SELECT id FROM entities WHERE id IN ($1,$2)",
            &[&from, &into],
        )
        .await?
        .len()
        != 2
    {
        return Ok(false);
    }
    let fold = super::merge_queue::begin_fold(tx, from, into, cause).await?;
    // Edges between the two and the folded entity's own loop would become
    // loops on the survivor. They go first, so each pair of duplicates below
    // has one other end outside the fold and is in exactly one pair.
    tx.execute(
        "DELETE FROM edges WHERE (src_id=$1 AND dst_id IN ($1,$2)) OR (src_id=$2 AND dst_id=$1)",
        &[&from, &into],
    )
    .await?;
    for (own, other) in [("src_id", "dst_id"), ("dst_id", "src_id")] {
        join_duplicate_edges(tx, from, into, own, other, &fold).await?;
    }
    // Only a surviving edge of the kept entity can close a pending proposal.
    // Check after removing losing twins and before moving the folded edges.
    fold.rehome().await?;
    tx.execute(
        "UPDATE edges SET src_id=$1 WHERE src_id=$2",
        &[&into, &from],
    )
    .await?;
    tx.execute(
        "UPDATE edges SET dst_id=$1 WHERE dst_id=$2",
        &[&into, &from],
    )
    .await?;
    if !crate::mutants::active("graph-merge") {
        for table in ["facts", "lessons"] {
            for col in ["entity_id", "object_entity_id"] {
                tx.execute(
                    &format!("UPDATE {table} SET {col}=$1 WHERE {col}=$2"),
                    &[&into, &from],
                )
                .await?;
            }
        }
    }
    tx.execute(
        "INSERT INTO entity_aliases(alias,entity_id) SELECT canonical,$2 FROM entities WHERE id=$1 \
        ON CONFLICT(alias) DO NOTHING",
        &[&from, &into],
    )
    .await?;
    tx.execute(
        "UPDATE entity_aliases SET entity_id=$1 WHERE entity_id=$2 AND alias NOT IN \
        (SELECT alias FROM entity_aliases WHERE entity_id=$1)",
        &[&into, &from],
    )
    .await?;
    tx.execute(
        "INSERT INTO entity_sources(entity_id,source,count,origin,updated_at) \
        SELECT $1,source,count,origin,updated_at FROM entity_sources WHERE entity_id=$2 \
        ON CONFLICT(entity_id,source) DO NOTHING",
        &[&into, &from],
    )
    .await?;
    tx.execute("DELETE FROM entities WHERE id=$1", &[&from])
        .await?;
    Ok(true)
}

async fn entity_rows(client: &Client) -> anyhow::Result<Vec<EntityRow>> {
    let rows = client
        .query(
            "SELECT id,canonical,display,etype,created_at FROM entities \
        ORDER BY id",
            &[],
        )
        .await?;
    Ok(rows.iter().map(EntityRow::read).collect())
}

async fn alias_rows(client: &Client) -> anyhow::Result<Aliases> {
    let rows = client
        .query(
            "SELECT alias,entity_id FROM entity_aliases ORDER BY alias",
            &[],
        )
        .await?;
    Ok(group_aliases(rows.iter().map(|r| (r.get(0), r.get(1)))))
}

async fn link_rows(client: &Client) -> anyhow::Result<Vec<LinkRow>> {
    let rows = client.query("SELECT id,src_id,relation,dst_id,confidence::text::double precision,origin,asserted_at \
        FROM edges WHERE superseded_at IS NULL ORDER BY id", &[]).await?;
    let link = |r: &Row| LinkRow {
        id: r.get(0),
        src_id: r.get(1),
        relation: r.get(2),
        dst_id: r.get(3),
        confidence: r.get(4),
        origin: r.get(5),
        asserted_at: r.get(6),
    };
    Ok(rows.iter().map(link).collect())
}

async fn load_rows_body(client: &Client) -> anyhow::Result<GraphRows> {
    Ok(GraphRows {
        entities: entity_rows(client).await?,
        aliases: alias_rows(client).await?,
        links: link_rows(client).await?,
    })
}

pub(crate) async fn load_graph_body(client: &Client) -> anyhow::Result<Value> {
    Ok(load_rows_body(client).await?.json())
}

/// Fixture transport only; ordinary callers use the APIs above.
#[cfg(feature = "graph-harness")]
pub async fn dispatch(client: &Client, r: &Value) -> anyhow::Result<Value> {
    let text = |k: &str| r.get(k).and_then(Value::as_str);
    let required = |k: &str| text(k).ok_or_else(|| anyhow::anyhow!("missing string {k}"));
    let id = |k: &str| {
        r.get(k)
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow::anyhow!("missing id {k}"))
    };
    let confidence = r.get("confidence").and_then(Value::as_f64).unwrap_or(0.8);
    match required("op")? {
        "subgraph" => {
            let sub = subgraph(
                client,
                id("root")?,
                r["depth"].as_i64().unwrap_or(1),
                r["to"].as_i64(),
            )
            .await?;
            let mut result = serde_json::to_value(&sub.found)?;
            result["entities"] = Value::Object(
                sub.entities
                    .iter()
                    .map(|e| (e.id.to_string(), e.json()))
                    .collect(),
            );
            result["aliases"] = aliases_json(&sub.aliases);
            Ok(result)
        }
        "norm_name" => Ok(json!(norm_name(required("raw")?))),
        "ensure_entity" => Ok(json!(
            ensure_entity(
                client,
                required("canonical")?,
                text("display"),
                text("etype")
            )
            .await?
        )),
        "find_entity" => find_entity(client, required("name_norm")?).await,
        "add_alias" => {
            add_alias(client, required("alias_norm")?, id("entity_id")?).await?;
            Ok(Value::Null)
        }
        "entity_id_map" => entity_id_map(client).await,
        "load_relations" => load_relations(client).await,
        "upsert_relation" => {
            upsert_relation(
                client,
                Relation {
                    name: required("name")?,
                    description: required("description")?,
                    src_type: text("src_type"),
                    dst_type: text("dst_type"),
                    transitive: r["transitive"].as_bool().unwrap_or(false),
                    inverse_of: text("inverse_of"),
                },
            )
            .await?;
            Ok(Value::Null)
        }
        "upsert_edge" => {
            let ids = r
                .get("source_entry_ids")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|v| {
                            v.as_i64()
                                .ok_or_else(|| anyhow::anyhow!("invalid source id"))
                        })
                        .collect::<anyhow::Result<Vec<_>>>()
                })
                .transpose()?
                .unwrap_or_default();
            upsert_edge(
                client,
                Edge {
                    src_id: id("src_id")?,
                    relation: required("relation")?,
                    dst_id: id("dst_id")?,
                    confidence,
                    origin: text("origin"),
                    revive: r["revive"].as_bool().unwrap_or(true),
                    source_entry_ids: &ids,
                },
            )
            .await
        }
        "bless_edge" => Ok(json!(
            bless_edge(
                client,
                id("src_id")?,
                required("relation")?,
                id("dst_id")?,
                confidence
            )
            .await?
        )),
        "supersede_edge" => Ok(json!(
            supersede_edge(client, id("src_id")?, required("relation")?, id("dst_id")?).await?
        )),
        "delete_entity" => Ok(json!(delete_entity(client, id("entity_id")?).await?)),
        "merge_entity" => Ok(json!(
            merge_entity(
                client,
                id("from_id")?,
                id("into_id")?,
                // Reached only from the graph contract harness, whose crate has no
                // relation type table or name veto; every daemon fold passes
                // `FILING_GUARDS`.
                MergeCause::unproposed("merge_entity operation", "agent", Guards::NONE),
            )
            .await?
        )),
        "load_graph" => load_graph(client).await,
        _ => anyhow::bail!("unknown graph operation"),
    }
}

// Every graph statement uses the shared writer guard; bodies never nest it.
pub async fn ensure_entity(
    client: &Client,
    canonical: &str,
    display: Option<&str>,
    etype: Option<&str>,
) -> anyhow::Result<i64> {
    crate::txn::run(client, |client| async move {
        ensure_entity_body(client, canonical, display, etype).await
    })
    .await
}

pub async fn find_entity(client: &Client, name: &str) -> anyhow::Result<Value> {
    crate::txn::with_client(client, |client| async move {
        find_entity_body(client, name).await
    })
    .await
}

pub async fn add_alias(client: &Client, alias: &str, id: i64) -> anyhow::Result<()> {
    crate::txn::with_client(client, |client| async move {
        add_alias_body(client, alias, id).await
    })
    .await
}

pub async fn entity_id_map(client: &Client) -> anyhow::Result<Value> {
    crate::txn::with_client(
        client,
        |client| async move { entity_id_map_body(client).await },
    )
    .await
}

pub async fn load_relations(client: &Client) -> anyhow::Result<Value> {
    crate::txn::with_client(
        client,
        |client| async move { load_relations_body(client).await },
    )
    .await
}

pub async fn upsert_relation(client: &Client, r: Relation<'_>) -> anyhow::Result<()> {
    crate::txn::with_client(client, |client| async move {
        upsert_relation_body(client, r).await
    })
    .await
}

pub async fn upsert_edge(client: &Client, edge: Edge<'_>) -> anyhow::Result<Value> {
    crate::txn::run(client, |client| async move {
        upsert_edge_body(client, edge).await
    })
    .await
}

pub async fn bless_edge(
    client: &Client,
    src: i64,
    relation: &str,
    dst: i64,
    confidence: f64,
) -> anyhow::Result<bool> {
    crate::txn::with_client(client, |client| async move {
        bless_edge_body(client, src, relation, dst, confidence).await
    })
    .await
}

pub async fn supersede_edge(
    client: &Client,
    src: i64,
    relation: &str,
    dst: i64,
) -> anyhow::Result<bool> {
    crate::txn::with_client(client, |client| async move {
        supersede_edge_body(client, src, relation, dst).await
    })
    .await
}

pub async fn delete_entity(client: &Client, id: i64) -> anyhow::Result<bool> {
    crate::txn::run(client, |client| async move {
        delete_entity_body(client, id).await
    })
    .await
}

pub async fn merge_entity(
    client: &Client,
    from: i64,
    into: i64,
    cause: MergeCause<'_>,
) -> anyhow::Result<bool> {
    crate::txn::run(client, |client| async move {
        merge_entity_body(client, from, into, cause).await
    })
    .await
}

pub async fn load_graph(client: &Client) -> anyhow::Result<Value> {
    crate::txn::with_client(
        client,
        |client| async move { load_graph_body(client).await },
    )
    .await
}

/// The whole graph as plain rows. `load_graph` gives the same as JSON.
pub async fn load_rows(client: &Client) -> anyhow::Result<GraphRows> {
    crate::txn::with_client(client, |client| async move { load_rows_body(client).await }).await
}

/// The entities and their aliases, without the links.
pub async fn load_names(client: &Client) -> anyhow::Result<(Vec<EntityRow>, Aliases)> {
    crate::txn::with_client(client, |client| async move {
        Ok((entity_rows(client).await?, alias_rows(client).await?))
    })
    .await
}

/// The GraphStore read boundary, with all queries under one writer guard.
pub async fn subgraph(
    client: &Client,
    root: i64,
    depth: i64,
    to: Option<i64>,
) -> anyhow::Result<Subgraph> {
    crate::txn::with_client(client, |client| async move {
        let rows = load_rows_body(client).await?;
        let registry = load_relations_body(client).await?;
        let relations: crate::graph_read::Relations = registry
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["name"].as_str().unwrap().to_owned(),
                    crate::graph_read::Relation {
                        transitive: r["transitive"].as_bool().unwrap(),
                        inverse_of: r["inverse_of"].as_str().map(str::to_owned),
                    },
                )
            })
            .collect();
        Ok(rows.subgraph(&relations, root, depth, to))
    })
    .await
}
