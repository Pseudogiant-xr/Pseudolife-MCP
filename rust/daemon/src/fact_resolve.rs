//! `memory_fact_resolve` over MCP (spec "memory_fact_resolve over MCP",
//! FR1-FR8). Python: `mcp_server.py:1785-1801`; `service.py`
//! `cortex_resolve` (4465-4528). The engine is `stores/cortex_resolve.rs`;
//! the persistence is [`save_copy`].

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::episodes;
use crate::fact_set::{BeforeWrite, internal, not_saved};
use crate::labels::py_repr;
use crate::mcp::dispatch::{ToolCall, ToolError, ToolFn, ToolFuture};
use crate::read::cortex_search::record_to_dict;
use crate::service::{Ready, Service};
use crate::stores::cortex::SlotKey;
use crate::stores::cortex_rollback::SlotCopy;
use crate::stores::cortex_write::{OLDER_NOTE, confirmed_at};

/// The tier `cortex_resolve` stamps on an accepted contender: its
/// `support="user"` default, which the MCP tool never overrides.
pub(crate) const RESOLVE_SUPPORT: &str = "user";

pub fn mcp_tools() -> Vec<(&'static str, ToolFn)> {
    vec![("memory_fact_resolve", mcp_memory_fact_resolve)]
}

/// The arguments of `service.cortex_resolve` (`service.py:4465-4467`).
/// `memory_fact_resolve` passes the slot and `accept` (`Self::bind`); the
/// consolidation quarantine's promotion passes `support` (the promoting
/// claim's tier), `dream=True` and `expect_value` (`service_dream.py:2134`).
pub(crate) struct ResolveArgs {
    pub entity: String,
    pub attribute: String,
    pub accept: bool,
    pub support: String,
    pub dream: bool,
    pub expect_value: Option<String>,
    /// `asserted_at` of the parked record the caller looked at. Another one
    /// in its place, also of the same value in other capitals, is not
    /// accepted.
    pub expect_parked_at: Option<f64>,
    /// When the note a dream's promotion comes from was saved: one older than
    /// somebody's word on the current value promotes nothing.
    pub said_at: Option<f64>,
    pub before_write: Option<BeforeWrite>,
    /// Whose accept this is (#2377): `Hand` only from the MCP, REST and
    /// Console bindings, the claim's entry for the quarantine's promotion,
    /// none for a rollback.
    pub source: crate::stores::sources::Source,
}

impl ResolveArgs {
    /// The Python defaults: `support="user"`, `dream=False`, no
    /// `expect_value`.
    pub(crate) fn new(entity: &str, attribute: &str, accept: bool) -> ResolveArgs {
        ResolveArgs {
            entity: entity.into(),
            attribute: attribute.into(),
            accept,
            support: RESOLVE_SUPPORT.into(),
            dream: false,
            expect_value: None,
            expect_parked_at: None,
            said_at: None,
            before_write: None,
            source: Default::default(),
        }
    }

    fn bind(a: &Map<String, Value>) -> ResolveArgs {
        let text = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let mut r = ResolveArgs::new(
            &text("entity"),
            &text("attribute"),
            a.get("accept").and_then(Value::as_bool).unwrap_or(false),
        );
        r.source = crate::stores::sources::Source::Hand;
        r
    }

    /// `{"resolved": False, "reason", "entity", "attribute"}` with the raw
    /// arguments.
    fn unresolved(&self, reason: &str) -> Value {
        json!({"resolved": false, "reason": reason, "entity": self.entity,
               "attribute": self.attribute})
    }

    /// A refusal an agent reaches by following a resolve hint: the
    /// `unresolved` answer plus a `hint` stating the cause and the next
    /// call (#2270).
    fn unresolved_hinted(&self, reason: &str, hint: String) -> Value {
        let mut out = self.unresolved(reason);
        out["hint"] = Value::String(hint);
        out
    }

    /// The slot in a hint's calls: the raw arguments, which name the slot
    /// this call reached.
    fn slot(&self) -> String {
        format!(
            "entity={}, attribute={}",
            py_repr(&self.entity),
            py_repr(&self.attribute)
        )
    }

    /// `no_contender`: a stale hint (another session settled the slot) or
    /// another spelling of the slot.
    fn no_contender_hint(&self) -> String {
        format!(
            "No contender is parked at this slot: it is already settled, or it is spelled \
             differently. memory_fact_get({}) shows its current value and any contenders.",
            self.slot()
        )
    }

    /// `slot_holds_set`: an accept cannot replace a set's members; the
    /// parked value joins as a member instead, or is discarded.
    fn set_slot_hint(&self, value: &str) -> String {
        let slot = self.slot();
        format!(
            "The slot holds a set, so a contender cannot replace its value. To keep the \
             parked value, add it as a member, which settles it: memory_set_add({slot}, \
             member={}). To drop it: memory_fact_resolve({slot}, accept=False). An add that \
             answers member_confirmed (a member with the same text already holds the value) \
             leaves the contender parked, so discard it; one that answers member_capped (the \
             set is full) leaves it parked until a member is removed or it is discarded.",
            py_repr(value)
        )
    }
}

fn mcp_memory_fact_resolve<'a>(app: &'a crate::http::App, call: ToolCall<'a>) -> ToolFuture<'a> {
    Box::pin(async move {
        let svc = app.service.clone();
        let ready = svc.ensure_init().await.map_err(internal)?;
        let args = ResolveArgs::bind(call.args);
        // An admitted write runs to completion in its own task, as
        // `memory_fact_set` does.
        let r2 = ready.clone();
        ready
            .writes
            .spawn(async move { cortex_resolve(&svc, &r2, args).await })
            .await
            .map_err(internal)?
    })
}

/// `service.cortex_resolve` (`service.py:4465-4528`), under the write
/// lock: no embedding, no writer or session, no entity mint, no correction
/// signal. A refusal answers `resolved: false` with its reason
/// (`no_contender`, `slot_holds_set`, `direct_write`, `contender_changed`)
/// and saves nothing; the two an agent can reach over MCP by following a
/// resolve hint add a `hint` naming the cause and the next call.
/// `memory_fact_resolve` calls it with the neutral inputs; the quarantine's
/// promotion calls it with its own.
pub(crate) async fn cortex_resolve(
    svc: &Service,
    ready: &Arc<Ready>,
    a: ResolveArgs,
) -> Result<Value, ToolError> {
    let ws = ready.write.lock().await;
    let source = match crate::fact_set::settle_source(ready, &ws, a.source.clone()).await? {
        crate::stores::sources::Settled::Write(s) => s,
        crate::stores::sources::Settled::Forgotten(_) => {
            return Ok(a.unresolved("source_forgotten"));
        }
    };
    // The clock ticks only on accept, before the store is consulted, so an
    // accept that finds no contender or is refused still advances it.
    let hlc = a.accept.then(|| ready.tick_hlc());
    let now = episodes::now();
    // The slot is settled on a copy, saved with the audit log in one
    // transaction, and published only then: a call whose save was refused
    // changed nothing and can be repeated (#2486).
    let key = crate::stores::cortex::slot_key(&a.entity, &a.attribute);
    let mut copy = {
        let resident = ready.cortex.snapshot();
        if let Some(look) = &a.before_write {
            look(&resident);
        }
        resident.slot_copy(&key)
    };
    let parked = copy.store.contenders_for(&a.entity, &a.attribute);
    let another = |at: f64| parked.first().is_some_and(|c| c.asserted_at != at);
    if a.accept && a.expect_parked_at.is_some_and(another) {
        return Ok(a.unresolved("contender_changed"));
    }
    if a.accept
        && a.dream
        && let Some(parked) = parked.first()
        && copy
            .store
            .outdated_by(&key, &parked.value, a.said_at, false)
            .is_some()
    {
        return Ok(a.unresolved(OLDER_NOTE));
    }
    // A dream's promotion says a value somebody had parked again as of its
    // note, like a dream's confirm.
    let as_of = (parked.first().filter(|_| a.accept && a.dream))
        .map(|parked| confirmed_at(parked, now, true, a.said_at));
    let res = copy.store.resolve(
        &a.entity,
        &a.attribute,
        a.accept,
        now,
        &a.support,
        hlc,
        a.dream,
        a.expect_value.as_deref(),
        &source,
    );
    let Some(res) = res else {
        return Ok(a.unresolved_hinted("no_contender", a.no_contender_hint()));
    };
    match res.action {
        "refused" => {
            let value = &copy.store.records[res.record].value;
            return Ok(a.unresolved_hinted("slot_holds_set", a.set_slot_hint(value)));
        }
        "refused_direct" => return Ok(a.unresolved("direct_write")),
        "refused_changed" => return Ok(a.unresolved("contender_changed")),
        _ => {}
    }
    if let Some(as_of) = as_of
        && res.action == "superseded"
    {
        copy.store.records[res.record].last_confirmed = as_of;
    }
    // The audit log is saved whole, so what other calls left waiting goes
    // first: alone, the log would name a change whose value a stop loses.
    crate::fact_set::save_cortex(svc, ready).await?;
    save_copy(ready, &key, &mut copy)
        .await
        .map_err(|e| not_saved(svc, e))?;
    let policy = &svc.config.memory.search.stale_policy;
    let now = episodes::now();
    let current = copy
        .store
        .lookup(&a.entity, &a.attribute)
        .map_or(Value::Null, |c| {
            Value::Object(record_to_dict(c, policy, now))
        });
    let record = Value::Object(record_to_dict(&copy.store.records[res.record], policy, now));
    ready.cortex.write(|s| s.publish_slot(&key, copy));
    drop(ws);
    Ok(
        json!({"resolved": true, "accepted": a.accept, "action": res.action,
              "current": current, "record": record}),
    )
}

/// Saves a changed copy of one slot and the audit log with its rows, one
/// transaction, and gives the copy its new row ids.
async fn save_copy(ready: &Ready, key: &SlotKey, copy: &mut SlotCopy) -> anyhow::Result<()> {
    use crate::stores::cortex_sync::{linked_rows, replace_slot_rows, save_log};
    let db = ready.storage.client();
    let slots = std::collections::BTreeSet::from([key.clone()]);
    let linked = linked_rows(db, &copy.store, &slots).await?;
    let log = ready.cortex.snapshot().log_with(&copy.store);
    let ids = crate::txn::run(db, |c| {
        let (slots, linked, log) = (&slots, &linked, &log);
        async move {
            let ids = replace_slot_rows(c, slots, linked).await?;
            save_log(c, log).await?;
            Ok::<_, anyhow::Error>(ids)
        }
    })
    .await?;
    drop(linked);
    for (i, id) in ids {
        copy.store.records[i].id = id;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unresolved_answers_echo_the_raw_arguments_in_python_order() {
        let a = ResolveArgs::bind(
            json!({"entity": " Dev Box ", "attribute": "OS", "accept": true})
                .as_object()
                .unwrap(),
        );
        assert!(a.accept);
        assert_eq!(a.support, "user");
        assert!(!a.dream && a.expect_value.is_none());
        // A deliberate resolve (#2377): the hand mark; the dream's and a
        // rollback's `ResolveArgs::new` get none.
        assert_eq!(a.source, crate::stores::sources::Source::Hand);
        assert_eq!(
            ResolveArgs::new("Dev Box", "OS", true).source,
            crate::stores::sources::Source::None
        );
        let v = a.unresolved("no_contender");
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["resolved", "reason", "entity", "attribute"]);
        assert_eq!(
            v,
            json!({"resolved": false, "reason": "no_contender", "entity": " Dev Box ",
                   "attribute": "OS"})
        );
    }

    /// The refusals a resolve hint can lead to name their cause and the
    /// next call, at the slot as the caller spelled it (#2270).
    #[test]
    fn hinted_refusals_name_the_cause_and_the_next_call() {
        let a = ResolveArgs::new("Atlas Cluster", "it's", true);
        let slot = "entity='Atlas Cluster', attribute=\"it's\"";
        let v = a.unresolved_hinted("slot_holds_set", a.set_slot_hint("bob"));
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["resolved", "reason", "entity", "attribute", "hint"]);
        let hint = v["hint"].as_str().unwrap();
        assert!(hint.starts_with("The slot holds a set"), "{hint}");
        for call in [
            format!("memory_set_add({slot}, member='bob')"),
            format!("memory_fact_resolve({slot}, accept=False)"),
        ] {
            assert!(hint.contains(&call), "{hint} lacks {call}");
        }
        assert!(!hint.contains("accept=True"), "{hint}");
        let v = a.unresolved_hinted("no_contender", a.no_contender_hint());
        assert_eq!(v["reason"], "no_contender");
        let hint = v["hint"].as_str().unwrap();
        assert!(hint.contains(&format!("memory_fact_get({slot})")), "{hint}");
    }
}

#[cfg(test)]
#[path = "fact_resolve_hint_tests.rs"]
mod hint_tests;
