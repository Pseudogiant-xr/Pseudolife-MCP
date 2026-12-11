//! The review queue across an entity fold (#1516).
//!
//! `edge_proposals` and `entity_proposals` reference `entities(id) ON DELETE
//! CASCADE`, so a fold that deletes the folded entity would drop every
//! proposal naming it with no verdict and no audit row. Before that delete,
//! [`rehome`] moves each proposal row naming the folded entity onto the
//! survivor, or closes it with a `merge_decisions` row (status `closed`)
//! that says which fold closed it and why:
//!
//! - a pending merge proposal is re-pointed, unless it would become a
//!   self-pair, duplicate another merge proposal on the same pair (any
//!   status), or name a dismissed pair, when it is closed;
//! - a pending junk proposal is closed: it judged the folded entity's name,
//!   and moved onto the survivor it would propose deleting an entity that
//!   now carries both entities' facts;
//! - a link proposal of any status is re-pointed, unless it would become a
//!   self-pair or duplicate a link proposal already on the survivor's pair.
//!   A pending one is then closed. A decided one is dropped without a record
//!   only when it becomes a self-pair or the survivor's row holds the same
//!   status, since its verdict then names no pair or already stands;
//!   otherwise it is closed, so a differing verdict is never lost.
//!
//! A decided merge or junk proposal on the folded entity still goes with
//! the cascade: its verdict is already in `merge_decisions` and, for a
//! reject, `dismissed_pairs`. The accepted proposal of the fold itself is
//! deleted here, its `accepted` decision row being its record (the caller
//! writes it first).
//!
//! A re-pointed row takes a new id ([`reissue`]): a caller still holding
//! the old one (a batch accept, a stale listing) reviewed the old pair and
//! is refused with `not_pending`, and an automatic decision record owning
//! the old row retires with it instead of reopening the moved one.
//!
//! A closed link has no proposal id in `merge_decisions` (link and entity
//! proposal ids are separate sequences); its reason starts `link #<id> `.
//! Every function runs in the caller's transaction.

use serde_json::{Map, Value, json};
use tokio_postgres::{Client, Row};

use super::py_repr;

/// Why one entity is folded into another, for the decision rows of the
/// proposals the fold closes.
#[derive(Clone, Copy, Debug)]
pub struct MergeCause<'a> {
    /// The merge proposal the fold accepts, if any.
    pub proposal_id: Option<i64>,
    /// What folded the entities when no proposal is named
    /// (`exact-duplicate merge`, `manual merge`).
    pub what: &'a str,
    /// Who decided the fold: the closing rows' `decided_by`.
    pub decided_by: &'a str,
}

impl<'a> MergeCause<'a> {
    /// The fold of an accepted merge proposal.
    pub fn accepted(proposal_id: i64, decided_by: &'a str) -> Self {
        MergeCause {
            proposal_id: Some(proposal_id),
            what: "accepted merge proposal",
            decided_by,
        }
    }

    /// A fold no proposal asked for.
    pub fn unproposed(what: &'a str, decided_by: &'a str) -> Self {
        MergeCause {
            proposal_id: None,
            what,
            decided_by,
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

struct Fold<'c> {
    c: &'c Client,
    from: i64,
    into: i64,
    /// `the merge of 'A' into 'B' (<cause>)`.
    label: String,
    decided_by: String,
    decided_at: f64,
}

/// Move or close every proposal row naming `from` before `from` is folded
/// into `into` (see the module comment).
pub(crate) async fn rehome(
    c: &Client,
    from: i64,
    into: i64,
    cause: MergeCause<'_>,
) -> anyhow::Result<()> {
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
    };
    if let Some(id) = cause.proposal_id {
        c.execute(
            "DELETE FROM entity_proposals WHERE id = $1 AND kind = 'merge' \
             AND ((entity_id = $2 AND into_id = $3) OR (entity_id = $3 AND into_id = $2))",
            &[&id, &from, &into],
        )
        .await?;
    }
    rehome_entity_proposals(&fold).await?;
    rehome_link_proposals(&fold).await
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
        match why {
            Some(why) => close_entity_proposal(f, r, &why).await?,
            None => {
                let moved = |e: Option<i64>| if e == Some(f.from) { Some(f.into) } else { e };
                let set = json!({"entity_id": moved(Some(entity_id)), "into_id": moved(into_id)});
                reissue(f.c, "entity_proposals", id, set).await?;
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

async fn close_entity_proposal(f: &Fold<'_>, r: &Row, why: &str) -> anyhow::Result<()> {
    let id: i64 = r.get(0);
    let votes = super::proposal_votes::entity_proposal_votes(f.c, id).await?;
    let entity = display(f.c, Some(r.get(2))).await?;
    let into = display(f.c, r.get(3)).await?;
    let reason = format!("closed by {}: {why}", f.label);
    f.c.execute(
        "INSERT INTO merge_decisions \
         (proposal_id, entity_display, into_display, status, score, reason, \
          decided_by, decided_at, votes) \
         VALUES ($1, $2, $3, 'closed', $4, $5, $6, $7, $8)",
        &[
            &id,
            &entity,
            &into,
            &r.get::<_, Option<f32>>(4),
            &reason,
            &f.decided_by,
            &f.decided_at,
            &votes,
        ],
    )
    .await?;
    f.c.execute("DELETE FROM entity_proposals WHERE id = $1", &[&id])
        .await?;
    Ok(())
}

const LINK_COLUMNS: &str = "id, src_id, relation, dst_id, status, confidence, \
     judge_verdict, judge_confidence::text::double precision, judge_model, \
     judge_served_model, judge_relation, \
     judge2_verdict, judge2_confidence::text::double precision, judge2_model, \
     judge2_served_model, judge2_relation";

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
        match dup {
            Some(d) => {
                let (dup_id, dup_status): (i64, String) = (d.get(0), d.get(1));
                if !pending && status == dup_status {
                    delete_link(f, id).await?;
                } else {
                    let why = format!("it duplicates link #{dup_id} ({dup_status})");
                    close_link_proposal(f, r, &why).await?;
                }
            }
            None => {
                let set = json!({"src_id": new_src, "dst_id": new_dst});
                reissue(f.c, "edge_proposals", id, set).await?;
            }
        }
    }
    Ok(())
}

/// Re-point proposal `id` of `table` under a new id: the row is copied
/// whole as a record (no column goes through text) with `set`'s endpoint
/// columns and a fresh id, then the old row is deleted. The copy goes in
/// first; it cannot collide with the old row, whose endpoints the fold
/// changed, and the callers checked the new endpoints are free.
async fn reissue(c: &Client, table: &str, id: i64, set: Value) -> anyhow::Result<()> {
    let inserted = c
        .execute(
            &format!(
                "INSERT INTO {table} SELECT r.* FROM {table} p, \
                 LATERAL jsonb_populate_record(p, $2::jsonb || jsonb_build_object(\
                 'id', nextval(pg_get_serial_sequence('{table}', 'id')))) r \
                 WHERE p.id = $1"
            ),
            &[&id, &set],
        )
        .await?;
    anyhow::ensure!(inserted == 1, "{table} #{id} vanished during its re-point");
    c.execute(&format!("DELETE FROM {table} WHERE id = $1"), &[&id])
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

async fn close_link_proposal(f: &Fold<'_>, r: &Row, why: &str) -> anyhow::Result<()> {
    let (id, src, relation, dst, status): (i64, i64, String, i64, String) =
        (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
    let (src_disp, dst_disp) = (
        display(f.c, Some(src)).await?,
        display(f.c, Some(dst)).await?,
    );
    let reason = format!(
        "link #{id} {} -[{relation}]-> {} ({status}) closed by {}: {why}",
        py_repr(src_disp.as_deref().unwrap_or_default()),
        py_repr(dst_disp.as_deref().unwrap_or_default()),
        f.label
    );
    f.c.execute(
        "INSERT INTO merge_decisions \
         (proposal_id, entity_display, into_display, status, score, reason, \
          decided_by, decided_at, votes) \
         VALUES (NULL, $1, $2, 'closed', $3, $4, $5, $6, $7)",
        &[
            &src_disp,
            &dst_disp,
            &r.get::<_, f32>(5),
            &reason,
            &f.decided_by,
            &f.decided_at,
            &link_votes(r),
        ],
    )
    .await?;
    delete_link(f, id).await
}
