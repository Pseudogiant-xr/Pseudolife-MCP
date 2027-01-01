//! Contender resolution (`memory/cortex.py` `CortexStore.resolve`,
//! 1417-1513).
//!
//! `memory_fact_resolve` passes `support="user"`, never `dream`, no
//! `expect_value`. The `expect_value` check (`refused_changed`,
//! `cortex.py:1477-1479`) and the dream direct-write guard
//! (`refused_direct`, `:1480-1485`) with the dream tier mark are ported for
//! the consolidation quarantine's promotion, which reaches them through
//! `fact_resolve::cortex_resolve`.

use super::cortex::{CortexStore, slot_key};
use super::cortex_write::{
    LogAnchor, LogRow, WriteOutcome, add_unique, direct_backed, mark_tier, norm_support, norm_value,
};

impl CortexStore {
    /// `resolve(entity, attribute, accept, now, support, hlc, dream,
    /// expect_value)`: settle the slot's active contender. None when the
    /// slot has no `contested` record. An accept is refused with nothing
    /// mutated on a slot holding current members (`"refused"`, also for an
    /// entry of a list that is empty now), when
    /// `expect_value` is given and the contender holds another value
    /// (`"refused_changed"`), or for a dream accept against a direct-backed
    /// current (`"refused_direct"`); each names the contender. Accept
    /// promotes the contender to current (the old current, if any, is
    /// superseded) and answers `"superseded"` with the contender; reject
    /// retires it and answers `"contested"` with the current record, or the
    /// contender when the slot has no current scalar.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve(
        &mut self,
        entity: &str,
        attribute: &str,
        accept: bool,
        now: f64,
        support: &str,
        hlc: Option<(i64, i64)>,
        dream: bool,
        expect_value: Option<&str>,
        source: &super::sources::Source,
    ) -> Option<WriteOutcome> {
        let key = slot_key(entity, attribute);
        let c = self.active_contender(&key)?;
        if accept
            && self.members.get(&key).is_some_and(|m| !m.is_empty())
            && !crate::mutants::active("mcp-fact-resolve-no-set-guard")
        {
            return Some(WriteOutcome {
                action: "refused",
                record: c,
            });
        }
        // `self._current.get(key)`, without a status check, as Python reads it.
        let cur = self.current.get(&key).copied();
        if accept
            && !dream
            && cur.is_none()
            && (self.records[c].provenance.iter()).any(|t| t == super::sources::LIST_ENTRY)
        {
            // An entry of a list that is empty now: it comes back as an
            // entry, not as the slot's single value. A dream accepts only
            // what a later note said as a single value.
            return Some(WriteOutcome {
                action: "refused",
                record: c,
            });
        }
        if accept
            && let Some(want) = expect_value
            && norm_value(&self.records[c].value) != norm_value(want)
            && !crate::mutants::active("cortex-resolve-no-expect-value")
        {
            return Some(WriteOutcome {
                action: "refused_changed",
                record: c,
            });
        }
        if accept && dream && crate::session_handoff::is_handoff_key(&key) {
            // Only the session writes its handoff: the quarantine's
            // promotion never makes a parked dream claim current there,
            // whatever the current value's origin, or with none.
            return Some(WriteOutcome {
                action: "refused_direct",
                record: c,
            });
        }
        if accept
            && dream
            && self.protect_provenance
            && direct_backed(cur.map(|i| &self.records[i]))
        {
            // A dream promotion never replaces a direct user or action value.
            return Some(WriteOutcome {
                action: "refused_direct",
                record: c,
            });
        }
        let anchor = LogAnchor::of(&self.records[cur.unwrap_or(c)]);
        let (value, confidence) = (self.records[c].value.clone(), self.records[c].confidence);
        if !accept && crate::mutants::active("mcp-fact-resolve-reject-noop") {
            return Some(WriteOutcome {
                action: "contested",
                record: cur.unwrap_or(c),
            });
        }
        self.dirty_slots.insert(key.clone());
        let raw_value = self.records[c].field("value", &value);
        let raw_old = cur.and_then(|i| self.records[i].raw.get("value").cloned());
        let row = |reason| LogRow {
            new_value: raw_value.clone(),
            new_conf: confidence,
            t: now,
            decision: "resolved",
            reason,
            writer_id: None,
            session_id: None,
        };
        if accept {
            let cur_value = cur.map(|i| {
                let old = &mut self.records[i];
                old.status = "superseded".into();
                old.superseded_at = Some(now);
                old.superseded_by_value = Some(value.clone());
                old.raw
                    .insert("superseded_by_value".into(), raw_value.clone());
                old.value.clone()
            });
            // An unrecognised tier fails closed to "agent" (`cortex.py:1497`).
            let sup = norm_support(Some(support)).unwrap_or("agent");
            let rec = &mut self.records[c];
            rec.status = "current".into();
            if !crate::mutants::active("mcp-fact-resolve-no-user-tier") {
                mark_tier(rec, sup, dream);
                add_unique(&mut rec.support, sup);
            }
            // The accepting write's own source: `hand` for a user's
            // resolve, the claim's entry for the quarantine's promotion,
            // none for a rollback (#2377).
            super::sources::merge(&mut rec.provenance, source);
            rec.last_confirmed = now;
            rec.tx_time = Some(now);
            if let Some((phys, logical)) = hlc {
                rec.hlc_phys = Some(phys);
                rec.hlc_logical = Some(logical as i32);
            }
            if cur_value.is_some() {
                rec.supersedes_value = cur_value;
                rec.raw.remove("supersedes_value");
                if let Some(value) = raw_old {
                    rec.raw.insert("supersedes_value".into(), value);
                }
            }
            self.current.insert(key, c);
            self.log_row(&anchor, &row("accepted"));
            return Some(WriteOutcome {
                action: "superseded",
                record: c,
            });
        }
        let rec = &mut self.records[c];
        rec.status = "retired".into();
        rec.superseded_at = Some(now);
        self.log_row(&anchor, &row("rejected"));
        Some(WriteOutcome {
            action: "contested",
            record: cur.unwrap_or(c),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::stores::cortex::tests::{rec, store};

    #[test]
    fn a_direct_accept_clears_the_contenders_dream_mark() {
        let cur = rec("db", "host", "a");
        let mut c = rec("db", "host", "b");
        c.status = "contested".into();
        c.support = vec!["agent".into(), "user".into()];
        c.provenance = vec!["dream:user".into(), "note".into()];
        let mut s = store(vec![cur, c]);
        let got = s
            .resolve(
                "db",
                "host",
                true,
                50.0,
                "user",
                None,
                false,
                None,
                &Default::default(),
            )
            .unwrap();
        assert_eq!((got.action, got.record), ("superseded", 1));
        let r = &s.records[1];
        assert_eq!(r.provenance, ["note"]);
        assert_eq!(r.support, ["agent", "user"]);
        // No tick: the parked stamp stands.
        assert_eq!(r.hlc_phys, None);
        assert_eq!(r.supersedes_value.as_deref(), Some("a"));
        assert_eq!(s.records[0].status, "superseded");
    }

    /// A dream promotion never makes a parked claim current at a session's
    /// handoff slot, over an agent-origin value or an empty slot; a human's
    /// accept still does, and so does a dream promotion at an ordinary slot
    /// whose entity only says "session".
    #[test]
    fn a_dream_promotion_never_replaces_a_handoff() {
        const H: &str = "session:0123456789abcdef0123456789abcdef";
        let parked = |entity: &str| {
            let mut c = rec(entity, "handoff", "dreamed");
            c.status = "contested".into();
            c
        };
        // An agent-origin current value, which the direct-write guard below
        // does not protect.
        let current = |entity: &str, value: &str| {
            let mut r = rec(entity, "handoff", value);
            r.support = vec!["agent".into()];
            r
        };
        let mut s = store(vec![current(H, "the session's own"), parked(H)]);
        let got = s
            .resolve(
                H,
                "handoff",
                true,
                50.0,
                "agent",
                None,
                true,
                Some("dreamed"),
                &Default::default(),
            )
            .unwrap();
        assert_eq!((got.action, got.record), ("refused_direct", 1));
        assert_eq!(s.lookup(H, "handoff").unwrap().value, "the session's own");
        assert_eq!(s.records[1].status, "contested");
        let mut empty = store(vec![parked(H)]);
        let got = empty
            .resolve(
                H,
                "handoff",
                true,
                50.0,
                "agent",
                None,
                true,
                Some("dreamed"),
                &Default::default(),
            )
            .unwrap();
        assert_eq!(got.action, "refused_direct");
        assert!(empty.lookup(H, "handoff").is_none());
        // The human's accept (`memory_fact_resolve`) is not a dream's.
        let got = s
            .resolve(
                H,
                "handoff",
                true,
                51.0,
                "user",
                None,
                false,
                None,
                &Default::default(),
            )
            .unwrap();
        assert_eq!(got.action, "superseded");
        let mut near = store(vec![
            current("session hook", "ordinary"),
            parked("session hook"),
        ]);
        let got = near
            .resolve(
                "session hook",
                "handoff",
                true,
                50.0,
                "agent",
                None,
                true,
                Some("dreamed"),
                &Default::default(),
            )
            .unwrap();
        assert_eq!(got.action, "superseded");
    }

    #[test]
    fn an_unknown_tier_fails_closed_to_agent() {
        let mut c = rec("db", "host", "b");
        c.status = "contested".into();
        c.support = vec![];
        let mut s = store(vec![c]);
        s.resolve(
            "db",
            "host",
            true,
            50.0,
            "admin",
            Some((7, 2)),
            false,
            None,
            &Default::default(),
        )
        .unwrap();
        assert_eq!(s.records[0].support, ["agent"]);
        assert_eq!(
            (s.records[0].hlc_phys, s.records[0].hlc_logical),
            (Some(7), Some(2))
        );
        assert!(
            s.resolve(
                "db",
                "host",
                false,
                51.0,
                "user",
                None,
                false,
                None,
                &Default::default()
            )
            .is_none()
        );
    }
}
