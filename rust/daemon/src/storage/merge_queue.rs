//! The review queue across an entity fold (#1516).
//!
//! `edge_proposals` and `entity_proposals` reference `entities(id) ON DELETE
//! CASCADE`, so a fold that deletes the folded entity would drop every
//! proposal naming it with no verdict and no audit row. Before that delete,
//! [`Fold::rehome`] moves each proposal row naming the folded entity onto the
//! survivor, or closes it, and writes a `merge_decisions` row either way
//! (status `moved` or `closed`) that says which fold did it and why:
//!
//! - a pending merge proposal moves, unless it would become a self-pair,
//!   duplicate another merge proposal on the same pair (any status), be
//!   refused by the names check filing applies (the name veto, a variant
//!   conflict) or name a dismissed pair, when it is closed;
//! - a pending junk proposal is closed: it judged the folded entity's name,
//!   and moved onto the survivor it would propose deleting an entity that
//!   now carries both entities' facts;
//! - a link proposal of any status moves, unless it would become a
//!   self-pair or duplicate a link proposal already on the survivor's pair,
//!   or (pending only) its new endpoints break its relation's type
//!   constraints or the survivor already holds it as an active edge. A
//!   pending one is then closed. A decided one is dropped
//!   without a record only when it becomes a self-pair or the survivor's
//!   row holds the same status, since its verdict then names no pair or
//!   already stands; otherwise it is closed, so a differing verdict is
//!   never lost.
//!
//! A decided merge or junk proposal on the folded entity still goes with
//! the cascade: its verdict is already in `merge_decisions` and, for a
//! reject, `dismissed_pairs`. The accepted proposal of the fold itself is
//! deleted here, its `accepted` decision row being its record (the caller
//! writes it first).
//!
//! A moved row is a new pair, so nothing that described the old pair stays
//! live on it ([`reissue`]): it takes a new id (a caller still holding the
//! old one, a batch accept or a stale listing, reviewed the old pair and is
//! refused with `not_pending`; an automatic decision record owning the old
//! row retires with it instead of reopening the moved one), and a pending
//! row's judge columns are cleared, the votes kept in its `moved` row. A
//! decided link keeps its votes, the evidence for the verdict that moves
//! with it, and a decided analyzer link dismisses its new pair at once
//! instead of leaving that to the analyzer's reconcile cursor.
//!
//! Links go first: a moved decided analyzer link's dismissal must be in
//! place before a merge proposal onto the same pair is checked.
//!
//! A link's `merge_decisions` row has no proposal id (link and entity
//! proposal ids are separate sequences); its reason starts `link #<id> `.
//! Every function runs in the caller's transaction.

use serde_json::{Map, Value, json};
use tokio_postgres::{Client, Row};

use super::py_repr;

/// The refusals filing applies to a pair, which a moved pending proposal
/// must still pass on its new pair. They live outside `storage` (the graph
/// contract harness compiles without them), so each fold passes them.
#[derive(Clone, Copy, Debug)]
pub struct Guards {
    /// A relation's type check on a link's endpoint names: true when the
    /// link breaks the relation's type constraints
    /// (`relation_quality.is_hard_type_violation`).
    pub link: fn(&str, &str, &str) -> bool,
    /// Why filing refuses to propose merging two names (the name veto, a
    /// variant conflict), or None.
    pub merge: fn(&str, &str) -> Option<&'static str>,
}

impl Guards {
    /// No refusal: for the graph contract harness only.
    pub const NONE: Guards = Guards {
        link: no_link_refusal,
        merge: no_merge_refusal,
    };
}

fn no_link_refusal(_: &str, _: &str, _: &str) -> bool {
    false
}

fn no_merge_refusal(_: &str, _: &str) -> Option<&'static str> {
    None
}

/// Why one entity is folded into another, for the decision rows of the
/// proposals the fold moves or closes.
#[derive(Clone, Copy, Debug)]
pub struct MergeCause<'a> {
    /// The merge proposal the fold accepts, if any.
    pub proposal_id: Option<i64>,
    /// What folded the entities when no proposal is named
    /// (`exact-duplicate merge`, `manual merge`).
    pub what: &'a str,
    /// Who decided the fold: the written rows' `decided_by`.
    pub decided_by: &'a str,
    /// The refusals a moved pending proposal must still pass, as filing
    /// does.
    pub guards: Guards,
}

impl<'a> MergeCause<'a> {
    /// The fold of an accepted merge proposal.
    pub fn accepted(proposal_id: i64, decided_by: &'a str, guards: Guards) -> Self {
        MergeCause {
            proposal_id: Some(proposal_id),
            what: "accepted merge proposal",
            decided_by,
            guards,
        }
    }

    /// A fold no proposal asked for.
    pub fn unproposed(what: &'a str, decided_by: &'a str, guards: Guards) -> Self {
        MergeCause {
            proposal_id: None,
            what,
            decided_by,
            guards,
        }
    }

    fn describe(&self) -> String {
        match self.proposal_id {
            Some(id) => format!("{} #{id}", self.what),
            None => self.what.to_string(),
        }
    }
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock before Unix epoch")
        .as_secs_f64()
}

/// The display of an entity, or its id when it has none.
async fn display(c: &Client, id: Option<i64>) -> anyhow::Result<Option<String>> {
    let Some(id) = id else {
        return Ok(None);
    };
    Ok(Some(
        c.query_opt(
            "SELECT display, canonical FROM entities WHERE id = $1",
            &[&id],
        )
        .await?
        .map(|r| {
            r.get::<_, Option<String>>(0)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| r.get(1))
        })
        .unwrap_or_else(|| id.to_string()),
    ))
}

async fn canonical(c: &Client, id: i64) -> anyhow::Result<Option<String>> {
    Ok(
        c.query_opt("SELECT canonical FROM entities WHERE id = $1", &[&id])
            .await?
            .map(|r| r.get(0)),
    )
}

pub(super) struct Fold<'c> {
    c: &'c Client,
    from: i64,
    into: i64,
    /// `the merge of 'A' into 'B' (<cause>)`.
    label: String,
    decided_by: String,
    decided_at: f64,
    guards: Guards,
}

/// Retire the accepted proposal and prepare the audit details shared by
/// duplicate edges and the remaining proposals.
pub(super) async fn begin_fold<'c>(
    c: &'c Client,
    from: i64,
    into: i64,
    cause: MergeCause<'_>,
) -> anyhow::Result<Fold<'c>> {
    let label = format!(
        "the merge of {} into {} ({})",
        py_repr(&display(c, Some(from)).await?.unwrap_or_default()),
        py_repr(&display(c, Some(into)).await?.unwrap_or_default()),
        cause.describe()
    );
    let fold = Fold {
        c,
        from,
        into,
        label,
        decided_by: cause.decided_by.to_string(),
        decided_at: now(),
        guards: cause.guards,
    };
    if let Some(id) = cause.proposal_id {
        c.execute(
            "DELETE FROM entity_proposals WHERE id = $1 AND kind = 'merge' \
             AND ((entity_id = $2 AND into_id = $3) OR (entity_id = $3 AND into_id = $2))",
            &[&id, &from, &into],
        )
        .await?;
    }
    Ok(fold)
}

impl Fold<'_> {
    /// Move or close the folded entity's proposals after resolving duplicate
    /// edges, while the survivor's own edges are still distinguishable.
    pub(super) async fn rehome(self) -> anyhow::Result<()> {
        rehome_link_proposals(&self).await?;
        rehome_entity_proposals(&self).await
    }

    /// The record of an edge the fold joined to its duplicate and left with
    /// no evidence row (`graph::join_duplicate_edges`): a `moved` row, which
    /// counts nowhere, naming the `entries` its evidence named and `without`,
    /// the one of the two edges that had none. Written while both edges are
    /// still there.
    pub(super) async fn unsourced_edge(
        &self,
        kept: i64,
        folded: i64,
        without: i64,
        entries: &[i64],
    ) -> anyhow::Result<()> {
        let r = self
            .c
            .query_one(
                "SELECT src_id, relation, dst_id, confidence FROM edges WHERE id = $1",
                &[&kept],
            )
            .await?;
        let (src, dst) = (
            display(self.c, Some(r.get(0))).await?,
            display(self.c, Some(r.get(2))).await?,
        );
        let relation: String = r.get(1);
        let entries: Vec<String> = entries.iter().map(i64::to_string).collect();
        let reason = format!(
            "edge #{kept} {} -[{relation}]-> {} joined with edge #{folded} by {}: its recorded \
             sources (entries {}) no longer decide whether a forget retires it, because edge \
             #{without} had none recorded",
            py_repr(src.as_deref().unwrap_or_default()),
            py_repr(dst.as_deref().unwrap_or_default()),
            self.label,
            entries.join(", ")
        );
        let score = Some(r.get::<_, f32>(3));
        audit(self, None, &src, &dst, "moved", score, &reason, &None).await
    }
}

/// One `merge_decisions` row the fold writes for a proposal it moves or
/// closes.
#[allow(clippy::too_many_arguments)]
async fn audit(
    f: &Fold<'_>,
    proposal_id: Option<i64>,
    entity: &Option<String>,
    into: &Option<String>,
    status: &str,
    score: Option<f32>,
    reason: &str,
    votes: &Option<Value>,
) -> anyhow::Result<()> {
    f.c.execute(
        "INSERT INTO merge_decisions \
         (proposal_id, entity_display, into_display, status, score, reason, \
          decided_by, decided_at, votes) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        &[
            &proposal_id,
            entity,
            into,
            &status,
            &score,
            &reason,
            &f.decided_by,
            &f.decided_at,
            votes,
        ],
    )
    .await?;
    Ok(())
}

async fn rehome_entity_proposals(f: &Fold<'_>) -> anyhow::Result<()> {
    let rows =
        f.c.query(
            "SELECT id, kind, entity_id, into_id, score FROM entity_proposals \
             WHERE status = 'pending' AND (entity_id = $1 OR into_id = $1) \
             ORDER BY id FOR UPDATE",
            &[&f.from],
        )
        .await?;
    for r in &rows {
        let (id, kind): (i64, String) = (r.get(0), r.get(1));
        let (entity_id, into_id): (i64, Option<i64>) = (r.get(2), r.get(3));
        let why = match (kind.as_str(), into_id) {
            ("merge", Some(target)) => {
                let other = if entity_id == f.from {
                    target
                } else {
                    entity_id
                };
                let other = if other == f.from { f.into } else { other };
                merge_conflict(f, id, other).await?
            }
            ("junk", _) => Some("a junk proposal judges only the folded entity".to_string()),
            _ => Some(format!("a {kind} proposal names only the folded entity")),
        };
        let votes = super::proposal_votes::entity_proposal_votes(f.c, id).await?;
        let entity = display(f.c, Some(entity_id)).await?;
        let into = display(f.c, into_id).await?;
        let score = r.get::<_, Option<f32>>(4);
        match why {
            Some(why) => {
                let reason = format!("closed by {}: {why}", f.label);
                audit(
                    f,
                    Some(id),
                    &entity,
                    &into,
                    "closed",
                    score,
                    &reason,
                    &votes,
                )
                .await?;
                f.c.execute("DELETE FROM entity_proposals WHERE id = $1", &[&id])
                    .await?;
            }
            None => {
                let moved = |e: Option<i64>| if e == Some(f.from) { Some(f.into) } else { e };
                let set = json!({"entity_id": moved(Some(entity_id)), "into_id": moved(into_id)});
                let new = reissue(f.c, "entity_proposals", id, set, true).await?;
                let reason = format!("moved to #{new} by {}", f.label);
                audit(f, Some(id), &entity, &into, "moved", score, &reason, &votes).await?;
            }
        }
    }
    Ok(())
}

/// Why merge proposal `id`, re-pointed to `(into, other)`, must close
/// instead, or None.
async fn merge_conflict(f: &Fold<'_>, id: i64, other: i64) -> anyhow::Result<Option<String>> {
    if other == f.into {
        return Ok(Some("it became a self-pair".into()));
    }
    if let Some(dup) =
        f.c.query_opt(
            "SELECT id, status FROM entity_proposals WHERE kind = 'merge' AND id <> $1 \
             AND LEAST(entity_id, into_id) = LEAST($2::bigint, $3::bigint) \
             AND GREATEST(entity_id, into_id) = GREATEST($2::bigint, $3::bigint) \
             ORDER BY id LIMIT 1",
            &[&id, &f.into, &other],
        )
        .await?
    {
        let (dup_id, status): (i64, String) = (dup.get(0), dup.get(1));
        return Ok(Some(format!(
            "it duplicates merge proposal #{dup_id} ({status})"
        )));
    }
    let (a, b) = (
        display(f.c, Some(f.into)).await?.unwrap_or_default(),
        display(f.c, Some(other)).await?.unwrap_or_default(),
    );
    if let Some(why) = (f.guards.merge)(&a, &b) {
        return Ok(Some(format!(
            "filing refuses the pair {} / {} ({why})",
            py_repr(&a),
            py_repr(&b)
        )));
    }
    let (Some(a), Some(b)) = (canonical(f.c, f.into).await?, canonical(f.c, other).await?) else {
        return Ok(None);
    };
    let mut pair = [a, b];
    pair.sort();
    let dismissed =
        f.c.query_opt(
            "SELECT 1 FROM dismissed_pairs WHERE a_norm = $1 AND b_norm = $2",
            &[&pair[0], &pair[1]],
        )
        .await?
        .is_some();
    Ok(dismissed.then(|| {
        format!(
            "the pair {} / {} was dismissed",
            py_repr(&pair[0]),
            py_repr(&pair[1])
        )
    }))
}

/// Columns 0-15 are read by [`link_votes`] and [`link_label`] by position.
const LINK_COLUMNS: &str = "id, src_id, relation, dst_id, status, confidence, \
     judge_verdict, judge_confidence::text::double precision, judge_model, \
     judge_served_model, judge_relation, \
     judge2_verdict, judge2_confidence::text::double precision, judge2_model, \
     judge2_served_model, judge2_relation, \
     source, COALESCE(decided_at, created_at)";

/// The statuses the analyzer's reconcile turns into a dismissed pair
/// (`dream/deep.rs` `reconcile_analyzer_proposals`).
const RECONCILED: [&str; 3] = ["accepted", "rejected", "retyped"];

async fn rehome_link_proposals(f: &Fold<'_>) -> anyhow::Result<()> {
    let rows =
        f.c.query(
            &format!(
                "SELECT {LINK_COLUMNS} FROM edge_proposals \
                 WHERE src_id = $1 OR dst_id = $1 ORDER BY id FOR UPDATE"
            ),
            &[&f.from],
        )
        .await?;
    for r in &rows {
        let (id, src, relation, dst, status): (i64, i64, String, i64, String) =
            (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
        let moved = |e: i64| if e == f.from { f.into } else { e };
        let (new_src, new_dst) = (moved(src), moved(dst));
        let pending = status == "pending";
        if new_src == new_dst {
            if pending {
                close_link_proposal(f, r, "it became a self-pair").await?;
            } else {
                delete_link(f, id).await?;
            }
            continue;
        }
        let dup =
            f.c.query_opt(
                "SELECT id, status FROM edge_proposals \
                 WHERE src_id = $1 AND relation = $2 AND dst_id = $3",
                &[&new_src, &relation, &new_dst],
            )
            .await?;
        if let Some(d) = dup {
            let (dup_id, dup_status): (i64, String) = (d.get(0), d.get(1));
            if !pending && status == dup_status {
                delete_link(f, id).await?;
            } else {
                let why = format!("it duplicates link #{dup_id} ({dup_status})");
                close_link_proposal(f, r, &why).await?;
            }
            continue;
        }
        if pending {
            let (s, d) = (
                display(f.c, Some(new_src)).await?.unwrap_or_default(),
                display(f.c, Some(new_dst)).await?.unwrap_or_default(),
            );
            if (f.guards.link)(&s, &relation, &d) {
                let why = format!(
                    "{} -[{relation}]-> {} breaks the relation's type constraints",
                    py_repr(&s),
                    py_repr(&d)
                );
                close_link_proposal(f, r, &why).await?;
                continue;
            }
            // The fold has not moved the edges yet, so an active edge on the
            // new triple is the survivor's own.
            let held =
                f.c.query_opt(
                    "SELECT id FROM edges WHERE src_id = $1 AND relation = $2 AND dst_id = $3 \
                     AND superseded_at IS NULL",
                    &[&new_src, &relation, &new_dst],
                )
                .await?;
            if let Some(e) = held {
                let why = format!(
                    "the survivor already holds it as edge #{}",
                    e.get::<_, i64>(0)
                );
                close_link_proposal(f, r, &why).await?;
                continue;
            }
        }
        let set = json!({"src_id": new_src, "dst_id": new_dst});
        let new = reissue(f.c, "edge_proposals", id, set, pending).await?;
        let (src_disp, dst_disp, label) = link_label(f, r).await?;
        let reason = format!("{label} moved to #{new} by {}", f.label);
        let votes = link_votes(r);
        let score = Some(r.get::<_, f32>(5));
        audit(
            f, None, &src_disp, &dst_disp, "moved", score, &reason, &votes,
        )
        .await?;
        let source: String = r.get(16);
        if source == "analyzer" && RECONCILED.contains(&status.as_str()) {
            dismiss_pair(f, new_src, new_dst, r.get(17)).await?;
        }
    }
    Ok(())
}

/// Re-point proposal `id` of `table` under a new id, returned: the row is
/// copied whole as a record (no column goes through text) with `set`'s
/// endpoint columns, a fresh id and, when `clear_votes`, every judge column
/// (`judge*`) null, then the old row is deleted. The copy goes in first; it
/// cannot collide with the old row, whose endpoints the fold changed, and
/// the callers checked the new endpoints are free.
async fn reissue(
    c: &Client,
    table: &str,
    id: i64,
    set: Value,
    clear_votes: bool,
) -> anyhow::Result<i64> {
    let mut set = set;
    if clear_votes {
        let nulls: Value = c
            .query_one(
                "SELECT COALESCE(jsonb_object_agg(column_name::text, NULL::text), '{}'::jsonb) \
                 FROM information_schema.columns \
                 WHERE table_schema::text = current_schema() AND table_name::text = $1 \
                 AND column_name::text LIKE 'judge%'",
                &[&table],
            )
            .await?
            .get(0);
        if let (Value::Object(set), Value::Object(nulls)) = (&mut set, nulls) {
            set.extend(nulls);
        }
    }
    let row = c
        .query_opt(
            &format!(
                "INSERT INTO {table} SELECT r.* FROM {table} p, \
                 LATERAL jsonb_populate_record(p, $2::jsonb || jsonb_build_object(\
                 'id', nextval(pg_get_serial_sequence('{table}', 'id')))) r \
                 WHERE p.id = $1 RETURNING id"
            ),
            &[&id, &set],
        )
        .await?;
    let Some(row) = row else {
        anyhow::bail!("{table} #{id} vanished during its re-point");
    };
    c.execute(&format!("DELETE FROM {table} WHERE id = $1"), &[&id])
        .await?;
    Ok(row.get(0))
}

/// A decided analyzer link's dismissal, for its new pair: what the
/// analyzer's reconcile writes for a decided analyzer link, at its decision
/// time, written here so whether the moved row is reconciled again does not
/// hang on where the reconcile cursor stands.
async fn dismiss_pair(f: &Fold<'_>, a: i64, b: i64, at: f64) -> anyhow::Result<()> {
    let (Some(a), Some(b)) = (canonical(f.c, a).await?, canonical(f.c, b).await?) else {
        return Ok(());
    };
    if a.is_empty() || b.is_empty() || a == b {
        return Ok(());
    }
    let (a, b) = if a <= b { (a, b) } else { (b, a) };
    f.c.execute(
        "INSERT INTO dismissed_pairs (a_norm, b_norm, dismissed_at) \
         VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        &[&a, &b, &at],
    )
    .await?;
    Ok(())
}

async fn delete_link(f: &Fold<'_>, id: i64) -> anyhow::Result<()> {
    f.c.execute("DELETE FROM edge_proposals WHERE id = $1", &[&id])
        .await?;
    Ok(())
}

/// A link row's opinions in `merge_decisions.votes`' shape: `{judge:
/// {verdict, confidence, model, [served_model,] relation}, judge2: ...}`
/// for each opinion with a verdict, or None.
fn link_votes(r: &Row) -> Option<Value> {
    let mut out = Map::new();
    for (name, base) in [("judge", 6), ("judge2", 11)] {
        let Some(verdict) = r.get::<_, Option<String>>(base).filter(|v| !v.is_empty()) else {
            continue;
        };
        let mut vote = Map::new();
        vote.insert("verdict".into(), json!(verdict));
        vote.insert(
            "confidence".into(),
            json!(r.get::<_, Option<f64>>(base + 1).unwrap_or(0.0)),
        );
        vote.insert("model".into(), json!(r.get::<_, Option<String>>(base + 2)));
        if let Some(s) = r
            .get::<_, Option<String>>(base + 3)
            .filter(|s| !s.is_empty())
        {
            vote.insert("served_model".into(), json!(s));
        }
        vote.insert(
            "relation".into(),
            json!(r.get::<_, Option<String>>(base + 4)),
        );
        out.insert(name.into(), Value::Object(vote));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// A link row's displays and its `link #<id> '<src>' -[<relation>]->
/// '<dst>' (<status>)` label, as it stood before the fold.
async fn link_label(
    f: &Fold<'_>,
    r: &Row,
) -> anyhow::Result<(Option<String>, Option<String>, String)> {
    let (id, src, relation, dst, status): (i64, i64, String, i64, String) =
        (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
    let (src_disp, dst_disp) = (
        display(f.c, Some(src)).await?,
        display(f.c, Some(dst)).await?,
    );
    let label = format!(
        "link #{id} {} -[{relation}]-> {} ({status})",
        py_repr(src_disp.as_deref().unwrap_or_default()),
        py_repr(dst_disp.as_deref().unwrap_or_default()),
    );
    Ok((src_disp, dst_disp, label))
}

async fn close_link_proposal(f: &Fold<'_>, r: &Row, why: &str) -> anyhow::Result<()> {
    let (src_disp, dst_disp, label) = link_label(f, r).await?;
    let reason = format!("{label} closed by {}: {why}", f.label);
    let score = Some(r.get::<_, f32>(5));
    audit(
        f,
        None,
        &src_disp,
        &dst_disp,
        "closed",
        score,
        &reason,
        &link_votes(r),
    )
    .await?;
    delete_link(f, r.get(0)).await
}
