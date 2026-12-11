//! A merge proposal's judge opinions in `merge_decisions.votes`' shape
//! (`judge_agreement.proposal_votes`), shared by the review actions and the
//! fold's queue rehome (`merge_queue`). Storage-level so the graph contract
//! harness, which compiles only `storage`, builds it too.

use serde_json::{Map, Value, json};
use tokio_postgres::Client;

/// The maximal `[a-z0-9-]` prefix of `s`.
fn relation_run(s: &str) -> &str {
    let end = s
        .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
        .unwrap_or(s.len());
    &s[..end]
}

/// `re.search(r"\): relate:([a-z0-9-]+) ", seg)`.
fn relate_tail(seg: &str) -> Option<String> {
    const MARK: &str = "): relate:";
    seg.match_indices(MARK).find_map(|(i, _)| {
        let rest = &seg[i + MARK.len()..];
        let run = relation_run(rest);
        (!run.is_empty() && rest[run.len()..].starts_with(' ')).then(|| run.to_string())
    })
}

/// `relate_relations(note)`: the first and second opinions' relations.
pub(crate) fn relate_relations(note: Option<&str>) -> (Option<String>, Option<String>) {
    let note = note.unwrap_or("");
    let head = note
        .strip_prefix("relate:")
        .map(relation_run)
        .filter(|r| !r.is_empty())
        .map(str::to_string);
    let tail = note.rfind("| 2nd (").and_then(|cut| {
        let rest = &note[cut..];
        let seg = rest.find("| 3rd (").map_or(rest, |end| &rest[..end]);
        relate_tail(seg)
    });
    (head, tail)
}

/// `third_relate_relation(note)`.
pub(crate) fn third_relate_relation(note: Option<&str>) -> Option<String> {
    let note = note.unwrap_or("");
    note.rfind("| 3rd (")
        .and_then(|cut| relate_tail(&note[cut..]))
}

/// One judge opinion's columns on an `entity_proposals` row.
#[derive(Debug, Default)]
pub(crate) struct Opinion {
    pub(crate) verdict: Option<String>,
    pub(crate) confidence: Option<f64>,
    pub(crate) model: Option<String>,
    pub(crate) served: Option<String>,
}

/// `judge_agreement.proposal_votes`: `{judge: {verdict, confidence, model,
/// [served_model,] relation}}` for each opinion with a verdict, or None.
pub(crate) fn proposal_votes(note: Option<&str>, opinions: [Opinion; 3]) -> Option<Value> {
    let (rel1, rel2) = relate_relations(note);
    let rel3 = third_relate_relation(note);
    let mut out = Map::new();
    for ((name, rel), o) in [("judge", rel1), ("judge2", rel2), ("judge3", rel3)]
        .into_iter()
        .zip(opinions)
    {
        let Some(verdict) = o.verdict.filter(|v| !v.is_empty()) else {
            continue;
        };
        let (confidence, model, served) = (o.confidence, o.model, o.served);
        let mut vote = Map::new();
        vote.insert("verdict".into(), json!(verdict));
        vote.insert("confidence".into(), json!(confidence.unwrap_or(0.0)));
        vote.insert("model".into(), json!(model));
        if let Some(s) = served.filter(|s| !s.is_empty()) {
            vote.insert("served_model".into(), json!(s));
        }
        let relation = if verdict == "relate" { rel } else { None };
        vote.insert("relation".into(), json!(relation));
        out.insert(name.into(), Value::Object(vote));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// `judge_agreement.proposal_votes` over `entity_proposal_votes`' columns
/// (3962-3974): each opinion with a verdict, or None (also for a missing
/// row).
pub(crate) async fn entity_proposal_votes(
    c: &Client,
    id: i64,
) -> Result<Option<Value>, tokio_postgres::Error> {
    let Some(r) = c
        .query_opt(
            "SELECT judge_verdict, judge_confidence::text::double precision, judge_model, \
             judge_served_model, judge_note, \
             judge2_verdict, judge2_confidence::text::double precision, judge2_model, \
             judge2_served_model, \
             judge3_verdict, judge3_confidence::text::double precision, judge3_model, \
             judge3_served_model \
             FROM entity_proposals WHERE id = $1",
            &[&id],
        )
        .await?
    else {
        return Ok(None);
    };
    let opinion = |base: usize| Opinion {
        verdict: r.get(base),
        confidence: r.get(base + 1),
        model: r.get(base + 2),
        served: r.get(base + 3),
    };
    Ok(proposal_votes(
        r.get::<_, Option<String>>(4).as_deref(),
        [opinion(0), opinion(5), opinion(9)],
    ))
}
