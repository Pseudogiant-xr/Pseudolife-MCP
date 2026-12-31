//! Refuses text and numbers PostgreSQL cannot store, before a write changes
//! memory. The answer depends on the arguments alone, so it needs no lock.

use serde_json::json;
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::mcp::dispatch::ToolError;
use crate::stores::cortex::norm_key;
use crate::stores::cortex_write::norm_value;

/// The code of every refusal here.
pub(crate) const CODE: &str = "unstorable_text";

/// Always fits: an index entry holds 2,704 bytes, and the shortest refused of
/// 3,380 texts had 2,674 (PostgreSQL 18, Linux dev box, 24 December 2026).
pub(crate) const ALWAYS_FIT: usize = 2_500;

/// The field that cannot be stored and what to do about it.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub field: &'static str,
    pub advice: String,
}

impl From<Refusal> for ToolError {
    fn from(r: Refusal) -> ToolError {
        ToolError::Refused {
            code: CODE.into(),
            detail: Some(r.advice),
            param: Some(json!(r.field)),
            accepted: None,
            action: None,
        }
    }
}

/// No field holds a NUL character, which no PostgreSQL text can.
pub(crate) fn text(fields: &[(&'static str, &str)]) -> Result<(), Refusal> {
    let Some(&(field, _)) = fields.iter().find(|(_, text)| text.contains('\0')) else {
        return Ok(());
    };
    let advice = format!(
        "{field} holds a NUL character, which cannot be stored. Remove it and send the call again."
    );
    Err(Refusal { field, advice })
}

/// `c` as REAL holds it: one infinite there is refused, one too small is 0.
pub(crate) fn confidence(c: f64) -> Result<f64, Refusal> {
    let stored = c as f32;
    if stored.is_infinite() && c.is_finite() {
        let advice = format!("confidence {c:e} is out of range: use 0 to 1.");
        let field = "confidence";
        return Err(Refusal { field, advice });
    }
    Ok(if stored == 0.0 { 0.0 } else { c })
}

/// A slot's names and the write's other texts.
pub(crate) async fn slot(
    db: &Client,
    entity: &str,
    attribute: &str,
    others: &[(&'static str, &str)],
) -> Result<(), ToolError> {
    text(&[("entity", entity), ("attribute", attribute)])?;
    text(others)?;
    fits(db, entity, attribute, None).await
}

/// The names and the item fit PostgreSQL's indexes. The limit is on compressed
/// text, so long ones are tried in rows always rolled back: the fact's (its
/// status leaves room for a trace or audit row), the graph node's, the item's.
pub(crate) async fn fits(
    db: &Client,
    entity: &str,
    attribute: &str,
    item: Option<&str>,
) -> Result<(), ToolError> {
    const FACT: &str = "INSERT INTO facts (entity, attribute, value, confidence, asserted_at, \
         last_confirmed, entity_norm, attribute_norm, status, kind, value_norm) \
         VALUES ('', '', '', 0, 0, 0, $1, $2, $3, $4, $5) ON CONFLICT DO NOTHING";
    const NODE: &str = "INSERT INTO entities (canonical, display, created_at) \
         VALUES ($1, '', 0) ON CONFLICT DO NOTHING";
    let (e, a) = (&norm_key(entity), &norm_key(attribute));
    let m = &item.map(norm_value);
    let names = e.len() + a.len();
    let all = names + m.as_ref().map_or(0, String::len);
    if all <= ALWAYS_FIT {
        return Ok(());
    }
    let node = &crate::storage::graph::norm_name(entity);
    let mut item_tried = false;
    let at_item = &mut item_tried;
    let tried = crate::txn::run(db, |c| async move {
        let none = None::<String>;
        c.execute(FACT, &[e, a, &"superseded-trial", &"scalar", &none])
            .await?;
        c.execute(NODE, &[node]).await?;
        if m.is_some() {
            *at_item = true;
            c.execute(FACT, &[e, a, &"current", &"member", m]).await?;
        }
        // An error, so that no COMMIT is ever sent.
        Err::<(), Option<tokio_postgres::Error>>(None)
    })
    .await;
    match tried {
        Err(Some(e)) if e.code() == Some(&SqlState::PROGRAM_LIMIT_EXCEEDED) => {}
        Err(Some(e)) => return Err(crate::fact_set::internal_cause(e)),
        _ => return Ok(()),
    }
    let (field, how, advice) = if item_tried {
        let how = format!("is too long for a list: with entity and attribute it takes {all}");
        let advice = "Shorten it, or keep the text as a note with memory_store.";
        ("member", how, advice)
    } else {
        let how = format!("are too long: together {names}");
        let advice = "Shorten them; a fact's value has no such limit.";
        ("entity and attribute", how, advice)
    };
    let advice = format!("{field} {how} bytes, and up to {ALWAYS_FIT} always fit. {advice}");
    Err(Refusal { field, advice }.into())
}

/// A note's texts, its own one named `field`. PostgreSQL indexes the source,
/// so a long one is tried in a row always rolled back.
pub(crate) async fn note(
    db: &Client,
    field: &'static str,
    note: &str,
    source: &str,
    tags: &[String],
) -> Result<(), ToolError> {
    const NOTE: &str = "INSERT INTO entries (band, text, embedding, ts, source) \
         VALUES ('', '', array_fill(0::real, ARRAY[1024])::vector, 0, $1)";
    text(&[(field, note), ("source", source)])?;
    for tag in tags {
        text(&[("tags", tag)])?;
    }
    if source.len() <= ALWAYS_FIT {
        return Ok(());
    }
    let tried = crate::txn::run(db, |c| async move {
        c.execute(NOTE, &[&source]).await?;
        Err::<(), Option<tokio_postgres::Error>>(None)
    })
    .await;
    match tried {
        Err(Some(e)) if e.code() == Some(&SqlState::PROGRAM_LIMIT_EXCEEDED) => {
            let field = "source";
            let takes = source.len();
            let advice = format!(
                "source is too long: it takes {takes} bytes, and up to {ALWAYS_FIT} always fit. \
                 Shorten it, or put its text in the note."
            );
            Err(Refusal { field, advice }.into())
        }
        Err(Some(e)) => Err(crate::fact_set::internal_cause(e)),
        _ => Ok(()),
    }
}
