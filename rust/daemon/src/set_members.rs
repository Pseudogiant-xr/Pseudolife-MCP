//! `memory_set_add` and `memory_set_remove` over MCP (spec
//! "memory_set_add and memory_set_remove over MCP", SA1-SA11).
//! Python: `mcp_server.py:1750-1782` with `_noted` / `_SET_NOTES`
//! (`:679`, `:721-733`); `service.py` `set_add` (4042-4098) and
//! `set_remove` (4100-4133). The engine is `stores/cortex_members.rs`; the
//! embedding, entity mint and persistence are `fact_set.rs`'s.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::dream::run::journal::{self, Journal, Pending};
use crate::episodes::{self, Caller};
use crate::fact_set::{embed, ensure_subject_entity, internal};
use crate::mcp::dispatch::{ToolCall, ToolError, ToolFn, ToolFuture};
use crate::service::{Ready, Service};
use crate::store::py_strip;
use crate::stores::cortex_members::{MAX_CURRENT_MEMBERS, MemberWrite};
use crate::stores::cortex_write::norm_value;

/// `set_add`'s default confidence (`service.py:4047`).
const SET_ADD_CONFIDENCE: f64 = 0.7;

pub fn mcp_tools() -> Vec<(&'static str, ToolFn)> {
    vec![
        ("memory_set_add", mcp_memory_set_add),
        ("memory_set_remove", mcp_memory_set_remove),
    ]
}

/// `_SET_NOTES` (`mcp_server.py:721-733`): the note a refusal or no-op
/// carries beside its action.
fn set_note(action: &str) -> Option<String> {
    Some(match action {
        "member_invalid" => "Not added: the member is blank; pass a non-empty value.".into(),
        "member_capped" => format!(
            "Not added: the slot already holds {MAX_CURRENT_MEMBERS} current members, the \
             cap; retract one with memory_set_remove first."
        ),
        "member_not_found" => "Nothing removed: no current member matches (case-insensitive); \
                               read the slot with memory_fact_get."
            .into(),
        "member_remove_refused" => "Not removed: an assistant-origin retraction cannot remove \
                                    a member another source added; ask the human."
            .into(),
        _ => return None,
    })
}

/// The refusal `memory_set_add` gives at a session's handoff slot
/// (`crate::session_handoff`), which holds one value: the reason and the
/// call that writes it. None for every other slot.
fn handoff_slot_refusal(entity: &str, attribute: &str) -> Option<String> {
    let key = crate::stores::cortex::slot_key(entity, attribute);
    crate::session_handoff::is_handoff_key(&key).then(|| {
        format!(
            "a session's handoff slot holds one value, not a set: write it with \
             memory_fact_set(entity=\"{entity}\", attribute=\"{attribute}\", value=...); \
             each write replaces the last"
        )
    })
}

/// The three arguments both MCP tools bind, as plain strings.
struct Args {
    entity: String,
    attribute: String,
    member: String,
}

impl Args {
    fn bind(a: &Map<String, Value>) -> Args {
        let text = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        Args {
            entity: text("entity"),
            attribute: text("attribute"),
            member: text("member"),
        }
    }

    /// `memory_set_add`'s service call: `service.set_add(entity,
    /// attribute, member)` with every other input at its default.
    fn add(self) -> SetAddArgs {
        let mut a = SetAddArgs::new(&self.entity, &self.attribute, &self.member);
        a.source = crate::stores::sources::Source::Hand;
        a.deliberate = true;
        a
    }

    /// `memory_set_remove`'s service call, likewise.
    fn remove(self) -> SetRemoveArgs {
        SetRemoveArgs::new(&self.entity, &self.attribute, &self.member)
    }
}

/// `{action, entity, attribute, member, members_count}` echoing the raw
/// arguments: the service answer of `set_add` and `set_remove`.
fn answer(
    entity: &str,
    attribute: &str,
    member: &str,
    action: &str,
    count: usize,
    contained: &[String],
) -> Value {
    let mut out = Map::new();
    out.insert("action".into(), json!(action));
    out.insert("entity".into(), json!(entity));
    out.insert("attribute".into(), json!(attribute));
    out.insert("member".into(), json!(member));
    out.insert("members_count".into(), json!(count));
    // The current members whose words contain or are contained in an
    // added one's (`MemberOutcome::contained`), for the caller to judge;
    // left out when there are none.
    if !contained.is_empty() {
        out.insert("contained_members".into(), json!(contained));
    }
    Value::Object(out)
}

/// `_noted(out, _SET_NOTES, key="action")`: the MCP tools' note.
fn noted(mut out: Value) -> Value {
    let note = out["action"].as_str().and_then(set_note);
    if let (Some(note), Value::Object(map)) = (note, &mut out) {
        map.entry("note").or_insert(json!(note));
    }
    out
}

/// The arguments of `service.set_add` (`service.py:4042-4050`):
/// `memory_set_add` passes the slot and member; the dream's member add
/// passes `confidence`, `origin` (the claim's tier) and `dream=True`
/// (`service_dream.py:2056`), the rollback replay `confidence` and `origin`.
pub(crate) struct SetAddArgs {
    pub entity: String,
    pub attribute: String,
    pub member: String,
    pub provenance: Vec<String>,
    /// Who the add speaks for (#2377), as for `CortexWriteArgs::source`.
    pub source: crate::stores::sources::Source,
    /// As passed; the store normalises it for its guards.
    pub origin: Option<String>,
    pub confidence: f64,
    pub dream: bool,
    /// `MemberWrite::said_at`.
    pub said_at: Option<crate::stores::cortex_write::SaidAt>,
    /// `MemberWrite::deliberate`: true only from `memory_set_add`.
    pub deliberate: bool,
    /// Confirm an existing current member or write nothing, decided under
    /// the write lock (`MemberWrite::confirm_only`). Internal: only the
    /// dream's literal-gate exemption sets it; `memory_set_add`, the REST
    /// route, the CLI and the rollback leave it false.
    pub(crate) confirm_only: bool,
    /// The call's `episode` handle, resolved under the write lock: a call
    /// refused before it reopens no closed episode.
    pub handle: Option<String>,
    pub journal: Option<Journal>,
}

impl SetAddArgs {
    /// The Python defaults: no provenance or origin, confidence 0.7, not a
    /// dream op.
    pub(crate) fn new(entity: &str, attribute: &str, member: &str) -> SetAddArgs {
        SetAddArgs {
            entity: entity.into(),
            attribute: attribute.into(),
            member: member.into(),
            provenance: Vec::new(),
            source: Default::default(),
            origin: None,
            confidence: SET_ADD_CONFIDENCE,
            dream: false,
            said_at: None,
            deliberate: false,
            confirm_only: false,
            handle: None,
            journal: None,
        }
    }
}

/// The arguments of `service.set_remove` (`service.py:4100-4102`):
/// `memory_set_remove` passes the slot and member; the dream's retraction
/// passes `origin` and `dream=True` (`service_dream.py:2075`).
pub(crate) struct SetRemoveArgs {
    pub entity: String,
    pub attribute: String,
    pub member: String,
    pub origin: Option<String>,
    pub dream: bool,
    /// When the dream retraction's note was saved.
    pub said_at: Option<crate::stores::cortex_write::SaidAt>,
    pub journal: Option<Journal>,
    /// The dream retraction's note (#2377): settled under the write lock,
    /// so a retraction whose note was forgotten mid-pass removes nothing.
    /// `Source::None` (every other caller) is never checked.
    pub source: crate::stores::sources::Source,
}

impl SetRemoveArgs {
    pub(crate) fn new(entity: &str, attribute: &str, member: &str) -> SetRemoveArgs {
        SetRemoveArgs {
            entity: entity.into(),
            attribute: attribute.into(),
            member: member.into(),
            origin: None,
            dream: false,
            said_at: None,
            journal: None,
            source: crate::stores::sources::Source::None,
        }
    }
}

fn mcp_memory_set_add<'a>(app: &'a crate::http::App, call: ToolCall<'a>) -> ToolFuture<'a> {
    Box::pin(async move {
        let svc = app.service.clone();
        let ready = svc.ensure_init().await.map_err(internal)?;
        let caller = Caller {
            header_session: call.ident.header_session.clone(),
            transport_session: call.ident.transport_session.clone(),
        };
        let writer = call.ident.writer.clone();
        let mut args = Args::bind(call.args).add();
        args.handle = crate::episode_tools::handle_arg(call.args);
        // An admitted write runs to completion in its own task, as
        // `memory_fact_set` does.
        let r2 = ready.clone();
        ready
            .writes
            .spawn(async move { set_add(&svc, &r2, &caller, writer, args).await.map(noted) })
            .await
            .map_err(internal)?
    })
}

fn mcp_memory_set_remove<'a>(app: &'a crate::http::App, call: ToolCall<'a>) -> ToolFuture<'a> {
    Box::pin(async move {
        let svc = app.service.clone();
        let ready = svc.ensure_init().await.map_err(internal)?;
        let args = Args::bind(call.args).remove();
        let r2 = ready.clone();
        ready
            .writes
            .spawn(async move { set_remove(&svc, &r2, args).await.map(noted) })
            .await
            .map_err(internal)?
    })
}

/// `service.set_add` (`service.py:4042-4098`): the embedding (from the
/// arguments alone) before the write lock, then under it to the answer: the
/// writer stamps, an HLC tick, the store add, the entity mint and the
/// per-slot save. Answers the
/// service dict (no note; the MCP tool adds it).
pub(crate) async fn set_add(
    svc: &Service,
    ready: &Arc<Ready>,
    caller: &Caller,
    writer: String,
    a: SetAddArgs,
) -> Result<Value, ToolError> {
    // A dream's add at the slot is dropped by the store instead
    // (`add_member`), so a consolidation run never fails on it.
    if !a.dream
        && let Some(refusal) = handoff_slot_refusal(&a.entity, &a.attribute)
    {
        return Err(ToolError::Invalid(refusal));
    }
    let db = ready.storage.client();
    crate::storable::slot(db, &a.entity, &a.attribute, &[("member", &a.member)]).await?;
    // Embedded even for a blank member, as Python does; from the arguments
    // alone, so before the write lock.
    let claim = py_strip(&format!("{} {} {}", a.entity, a.attribute, a.member)).to_string();
    let embedding = embed(ready, claim).await?;
    let mut ws = journal::write_lock(svc, ready, a.journal.as_ref()).await?;
    let source = match crate::fact_set::settle_source(ready, &ws, a.source.clone()).await? {
        crate::stores::sources::Settled::Write(s) => s,
        crate::stores::sources::Settled::Forgotten(id) => {
            return Ok(crate::fact_set::source_forgotten(
                &a.entity,
                &a.attribute,
                &a.member,
                id,
            ));
        }
    };
    // Ticked before the write, so an invalid or capped add still advances
    // the clock.
    let hlc = ready.tick_hlc();
    let mut w = MemberWrite {
        entity: &a.entity,
        attribute: &a.attribute,
        member: &a.member,
        embedding,
        confidence: crate::storable::confidence(a.confidence)?,
        now: episodes::now(),
        hlc,
        writer_id: Some(writer),
        session_id: None,
        support: a.origin.clone(),
        provenance: a.provenance.clone(),
        source,
        dream: a.dream,
        said_at: a.said_at,
        deliberate: a.deliberate,
        confirm_only: a.confirm_only,
    };
    // Refused before the handle reopens a closed session.
    items_fit(ready, &w).await?;
    let stamp = ws.attribute(db, caller, a.handle.as_deref()).await;
    w.session_id = ws
        .resolve_session(&stamp.caller)
        .map_err(ToolError::Invalid)?;
    let (outcome, pending) = Pending::apply(ready, a.journal.as_ref(), |s| {
        let outcome = s.add_member(&w);
        // Parked now, in the place of another parked value.
        let parked = outcome.record.filter(|_| outcome.action == "contested");
        let parked = parked.map(|i| &s.records[i]);
        let parked = parked.filter(|r| a.deliberate && r.asserted_at == w.now);
        let pushed_out = parked.and_then(|r| r.supersedes_value.clone());
        (outcome, pushed_out)
    })?;
    let (outcome, pushed_out) = outcome;
    // Every outcome, invalid and capped included, may mint the subject,
    // except a confirm-only add's: it confirms a member the slot holds or
    // writes nothing, and graph names fold differently from slot keys.
    if !a.confirm_only {
        ensure_subject_entity(db, &a.entity)
            .await
            .map_err(crate::fact_set::internal_cause)?;
    }
    Pending::save(pending, svc, ready, outcome.action, w.now).await?;
    let count = ready
        .cortex
        .snapshot()
        .members(&a.entity, &a.attribute)
        .len();
    drop(ws);
    let mut out = answer(
        &a.entity,
        &a.attribute,
        &a.member,
        outcome.action,
        count,
        &outcome.contained,
    );
    if let Some(old) = &outcome.replaced {
        out["replaced"] = json!(old);
    }
    if let Some(old) = &pushed_out {
        out["supersedes_value"] = json!(old);
        out["note"] = json!(crate::fact_set::PUSHED_OUT);
    }
    Ok(crate::episode_tools::warned(out, stamp.warning))
}

/// What this add makes an item of the list must fit as one: its member and,
/// with the first item, the slot's single value. A member that only parks has
/// no such limit. The caller holds the write lock.
async fn items_fit(ready: &Ready, w: &MemberWrite<'_>) -> Result<(), ToolError> {
    let (snap, db) = (ready.cortex.snapshot(), ready.storage.client());
    let old = snap.lookup(w.entity, w.attribute).map(|r| &*r.value);
    for text in [Some(w.member), old].into_iter().flatten() {
        let Err(e) = crate::storable::fits(db, w.entity, w.attribute, Some(text)).await else {
            continue;
        };
        // Asked of a copy: whether this add makes the text an item at all.
        let mut after = (*snap).clone();
        after.add_member(w);
        let items = after.members(w.entity, w.attribute);
        let joins = items
            .iter()
            .any(|m| norm_value(&m.value) == norm_value(text));
        let refused = matches!(e, ToolError::Refused { .. });
        if refused && !joins {
            continue;
        }
        if !refused || text == w.member {
            return Err(e);
        }
        // Beside items a set is refused (`old_names.rs` can leave the two).
        let way = if snap.members(w.entity, w.attribute).is_empty() {
            "Shorten it first with memory_fact_set, or add member under another attribute."
        } else {
            "Add member under another attribute, or remove value and list together with \
             memory_forget (scope \"fact\") and enter the list again."
        };
        let advice = format!(
            "this slot holds one value of {} bytes, too long to become a list item. {way}",
            text.len()
        );
        let field = "member";
        return Err(crate::storable::Refusal { field, advice }.into());
    }
    Ok(())
}

/// `service.set_remove` (`service.py:4100-4133`), under the write lock: no
/// embedding, no clock tick, no writer, no entity mint; the per-slot save
/// runs on every outcome, a refusal included. Answers the service dict.
pub(crate) async fn set_remove(
    svc: &Service,
    ready: &Arc<Ready>,
    a: SetRemoveArgs,
) -> Result<Value, ToolError> {
    let ws = journal::write_lock(svc, ready, a.journal.as_ref()).await?;
    if let crate::stores::sources::Settled::Forgotten(id) =
        crate::fact_set::settle_source(ready, &ws, a.source.clone()).await?
    {
        return Ok(crate::fact_set::source_forgotten(
            &a.entity,
            &a.attribute,
            &a.member,
            id,
        ));
    }
    let now = episodes::now();
    let (outcome, pending) = Pending::apply(ready, a.journal.as_ref(), |s| {
        if a.dream
            && let Some(ignored) =
                s.older_removal(&a.entity, &a.attribute, &a.member, now, a.said_at)
        {
            return ignored;
        }
        let removed = s.remove_member(
            &a.entity,
            &a.attribute,
            &a.member,
            now,
            a.origin.as_deref(),
            a.dream,
        );
        // An undo can take the last member later. Record every direct
        // removal, including one that leaves a dream's member in place.
        if !a.dream
            && removed.action == "member_removed"
            && let Some(i) = removed.record
        {
            s.records[i]
                .provenance
                .push(crate::stores::sources::REMOVED_BY_HAND.into());
        }
        removed
    })?;
    Pending::save(pending, svc, ready, outcome.action, now).await?;
    let count = ready
        .cortex
        .snapshot()
        .members(&a.entity, &a.attribute)
        .len();
    drop(ws);
    Ok(answer(
        &a.entity,
        &a.attribute,
        &a.member,
        outcome.action,
        count,
        &[],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_add_at_a_handoff_slot_is_refused_with_the_call_that_writes_it() {
        let h = "Session:0123456789ABCDEF0123456789abcdef";
        let refusal = handoff_slot_refusal(h, "Handoff").unwrap();
        assert!(refusal.starts_with("a session's handoff slot holds one value, not a set"));
        assert!(refusal.contains(&format!(
            "memory_fact_set(entity=\"{h}\", attribute=\"Handoff\", value=...)"
        )));
        // Near misses are ordinary slots.
        assert_eq!(handoff_slot_refusal(h, "tags"), None);
        assert_eq!(handoff_slot_refusal("session hook", "handoff"), None);
        assert_eq!(handoff_slot_refusal("session:abc", "handoff"), None);
    }

    /// `confirm_only` is internal to the dream (#2352 A3): the tool's
    /// schema takes exactly the slot and member and refuses any other key,
    /// and a smuggled key never reaches the service call.
    #[test]
    fn confirm_only_is_never_a_tool_input() {
        let line = include_str!("mcp/tools.jsonl")
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .find(|t| t["name"] == "memory_set_add")
            .expect("memory_set_add in the catalogue");
        let schema = &line["inputSchema"];
        let mut keys: Vec<&str> = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["attribute", "entity", "member"]);
        assert_eq!(schema["additionalProperties"], json!(false));
        let smuggled = json!({"entity": "Box", "attribute": "tags", "member": "x",
                              "confirm_only": true});
        assert!(!Args::bind(smuggled.as_object().unwrap()).add().confirm_only);
        assert!(!SetAddArgs::new("Box", "tags", "x").confirm_only);
    }

    #[test]
    fn the_mcp_binding_passes_the_neutral_dream_inputs() {
        let bound = || {
            Args::bind(
                json!({"entity": "Box", "attribute": "tags", "member": "x"})
                    .as_object()
                    .unwrap(),
            )
        };
        let add = bound().add();
        assert_eq!(add.confidence, SET_ADD_CONFIDENCE);
        assert!(add.origin.is_none() && add.provenance.is_empty() && !add.dream);
        // A deliberate add (#2377): the hand mark, which no other caller
        // of `SetAddArgs::new` (the dream, a rollback replay) gets.
        assert_eq!(add.source, crate::stores::sources::Source::Hand);
        assert_eq!(
            SetAddArgs::new("Box", "tags", "x").source,
            crate::stores::sources::Source::None
        );
        let remove = bound().remove();
        assert!(remove.origin.is_none() && !remove.dream);
        // The service answer carries no note; the MCP tool adds it, as
        // `_noted` does, without replacing one already there.
        let out = answer("Box", "tags", "x", "member_remove_refused", 1, &[]);
        assert!(out.get("note").is_none());
        assert_eq!(
            noted(out)["note"],
            json!(set_note("member_remove_refused").unwrap())
        );
        let mut kept = answer("Box", "tags", "x", "member_invalid", 0, &[]);
        kept["note"] = json!("kept");
        assert_eq!(noted(kept)["note"], json!("kept"));
        // An add's contained members ride on the answer, only when there
        // are some (#2285).
        assert!(out_contained(&[]).get("contained_members").is_none());
        assert_eq!(
            out_contained(&["Visits parents".to_string()])["contained_members"],
            json!(["Visits parents"])
        );
    }

    fn out_contained(contained: &[String]) -> Value {
        answer("Box", "tags", "x", "member_added", 2, contained)
    }

    #[test]
    fn notes_follow_python_set_notes() {
        struct A;
        impl A {
            fn answer(&self, action: &str, n: usize) -> Value {
                noted(answer("Box", "tags", " ", action, n, &[]))
            }
        }
        let a = A;
        assert_eq!(
            a.answer("member_invalid", 0),
            json!({"action": "member_invalid", "entity": "Box", "attribute": "tags",
                   "member": " ", "members_count": 0,
                   "note": "Not added: the member is blank; pass a non-empty value."})
        );
        assert_eq!(
            a.answer("member_capped", 100)["note"],
            json!(
                "Not added: the slot already holds 100 current members, the cap; retract one \
                 with memory_set_remove first."
            )
        );
        assert_eq!(
            a.answer("member_not_found", 2)["note"],
            json!(
                "Nothing removed: no current member matches (case-insensitive); read the slot \
                 with memory_fact_get."
            )
        );
        for quiet in [
            "member_added",
            "member_confirmed",
            "member_removed",
            "confirmed",
            "contested",
        ] {
            assert!(a.answer(quiet, 1).get("note").is_none(), "{quiet}");
        }
        // Key order is Python's dict order.
        let keys: Vec<String> = a
            .answer("member_not_found", 0)
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            keys,
            [
                "action",
                "entity",
                "attribute",
                "member",
                "members_count",
                "note"
            ]
        );
    }
}
