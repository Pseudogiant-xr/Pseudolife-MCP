//! `MemoryService._promote_slots`: deterministic slot writes under the caller's
//! existing service write lock. These deliberately bypass `cortex_write`'s
//! inferred freshness, slot embedding and correction-signal side effects.
//! The slots and their claim embeddings depend on the stored text alone, so
//! `prepare` computes them before the write lock and `promote` writes them
//! under it.

use std::sync::Arc;

use crate::config::MemoryConfig;
use crate::labels::Resolved;
use crate::service::{Ready, Service};
use crate::stores::cortex_write::{FactWrite, norm_support};

pub(super) struct Input<'a> {
    /// The stored note the slots were derived from; None when the store
    /// kept no note (below the surprise gate).
    pub entry: Option<i64>,
    pub source: &'a str,
    pub origin: Option<&'a str>,
    pub writer: &'a str,
    pub session: Option<String>,
    pub authority: Option<String>,
    pub distortion: Option<String>,
}

fn source_origin(source: &str) -> Option<&'static str> {
    match super::py_strip(source).to_lowercase().as_str() {
        "conversation" | "user" => Some("user"),
        "claude" | "assistant" | "agent" => Some("agent"),
        "tool" | "action" => Some("action"),
        _ => None,
    }
}

/// One slot of the stored text, its value as promoted and its claim's
/// embedding.
pub(super) struct Slot {
    entity: String,
    attribute: String,
    value: String,
    embedding: Arc<[f32]>,
}

/// The slots `promote` writes, before the write lock: every slot extracted
/// from `text` but a session's handoff, whose value is `NOT <value>` for a
/// negated slot, with the embedding of `"{entity} {attribute} {value}"`. A
/// slot whose claim the embedder refuses is skipped, as before.
pub(super) async fn prepare(ready: &Ready, text: &str) -> Vec<Slot> {
    let mut slots = Vec::new();
    for slot in crate::slots::extract_slots(text, None) {
        // A session's handoff slot is written only by name, never derived
        // from stored text.
        if crate::session_handoff::is_handoff_entity(&slot.entity) {
            continue;
        }
        let value = if slot.polarity == "-" {
            format!("NOT {}", slot.value)
        } else {
            slot.value
        };
        let claim = format!("{} {} {value}", slot.entity, slot.attribute);
        let Ok(embedding) =
            crate::fact_set::embed(ready, super::py_strip(&claim).to_string()).await
        else {
            continue;
        };
        slots.push(Slot {
            entity: slot.entity,
            attribute: slot.attribute,
            value,
            embedding,
        });
    }
    slots
}

/// Write the prepared slots, under the caller's write lock: one HLC tick,
/// store write and subject-entity mint each. Returns how many were written.
pub(super) async fn promote(
    svc: &Service,
    ready: &Ready,
    cfg: &MemoryConfig,
    a: Input<'_>,
    slots: Vec<Slot>,
) -> usize {
    let support = norm_support(a.origin.or_else(|| source_origin(a.source)));
    // By its name the undo of a dream knows that a note said the value too.
    let mut provenance = vec![a.source.to_string()];
    if !crate::stores::sources::names_a_note(a.source) {
        provenance.push(crate::stores::sources::NOTE.to_string());
    }
    let settings = svc.runtime_config();
    let mut written = 0;
    for slot in slots {
        let db = ready.storage.client();
        let others = [("value", slot.value.as_str()), ("source", a.source)];
        let names = (&slot.entity, &slot.attribute);
        if let Err(e) = crate::storable::slot(db, names.0, names.1, &others).await {
            eprintln!("auto-promote skipped: {e:?}");
            continue;
        }
        let w = FactWrite {
            entity: &slot.entity,
            attribute: &slot.attribute,
            value: &slot.value,
            raw: Default::default(),
            embedding: slot.embedding.clone(),
            slot_embedding: None,
            confidence: cfg.cortex_promote_confidence,
            support,
            now: crate::episodes::now(),
            hlc: ready.tick_hlc(),
            writer_id: Some(a.writer.to_string()),
            session_id: a.session.clone(),
            freshness_class: "evergreen".into(),
            authority: a
                .authority
                .clone()
                .map_or(Resolved::Inherit, |s| Resolved::Set(Some(s))),
            distortion_tolerance: a
                .distortion
                .clone()
                .map_or(Resolved::Inherit, |s| Resolved::Set(Some(s))),
            // The caller's `source` string passes `clean_prov`, which drops
            // a reserved token. The record names the note it was derived
            // from, so forgetting that note retires it unless something
            // else backs it (#2377), as a dream claim from the note would;
            // with traces off it is of unknown source, as a dream claim
            // then is. Text the store kept no note of is the caller's own
            // write, which no forget can concern.
            provenance: provenance.clone(),
            source: match a.entry {
                Some(id) if cfg.traces_enabled => crate::stores::sources::Source::Entry(id),
                Some(_) => crate::stores::sources::Source::Unknown,
                None => crate::stores::sources::Source::Hand,
            },
            stance: None,
            force_contend: false,
            dream: false,
            said_at: None,
            deliberate: false,
        };
        if ready.cortex.write(|store| store.write_fact(&w)).is_err() {
            eprintln!(
                "scalar auto-promote skipped: slot holds a set: {}.{}",
                slot.entity, slot.attribute
            );
            continue;
        }
        match crate::fact_set::ensure_subject_entity(ready.storage.client(), &slot.entity).await {
            Ok(Some(id)) => {
                crate::dream::relations::propose_write_dedup(
                    &settings.dream,
                    ready.storage.client(),
                    id,
                    &slot.entity,
                )
                .await
            }
            Ok(None) => {}
            Err(_) => continue,
        }
        written += 1;
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_defaults_and_explicit_origin_follow_python() {
        for (source, expected) in [
            (" Conversation ", Some("user")),
            ("user", Some("user")),
            ("claude", Some("agent")),
            ("assistant", Some("agent")),
            ("agent", Some("agent")),
            (" TOOL ", Some("action")),
            ("action", Some("action")),
            ("notes", None),
            ("", None),
        ] {
            assert_eq!(source_origin(source), expected);
        }
        // An explicitly empty/unknown origin stays unknown, rather than falling back.
        assert_eq!(
            norm_support(Some("").or_else(|| source_origin("conversation"))),
            None
        );
    }
}
