//! Rows of `facts`, `world_facts` and `lessons` stored under a name this
//! build does not compute from their text get today's name, once, before
//! anything is loaded (#2485).
//!
//! A save deletes a slot's rows by today's name and inserts them again. The
//! Python daemon (up to 0.27.0) folded 349 characters differently, the micro
//! sign among them, so its row was missed and came back at every start, or
//! went as the row of another fact.
//!
//! The user sees what the version before showed, since a load joins a slot's
//! rows by their text. Where only one row can be current, the one confirmed
//! last stays and the others become history.
//!
//! 0.28.0 to 0.34.0 never correct the names, so a bank that went through them
//! can still hold old ones. This step may go once the oldest version that can
//! still be updated from contains it, not on 1 February 2027.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};

use anyhow::{Result, anyhow};
use serde_json::json;
use tokio_postgres::Client;

use crate::storable::ALWAYS_FIT;
use crate::stores::cortex::{SUPPORT_PRECEDENCE, SlotKey, json_strings, slot_key};
use crate::stores::cortex_members::is_aggregate_value;
use crate::stores::cortex_write::{clean_prov, norm_value};
use crate::stores::lessons::SOURCE_FORGOTTEN;
use crate::stores::sources::{Source, merge, named_entries};

/// What the user is told while the correction fails.
const WARNING: &str = "Pseudolife-MCP: some facts, world facts, lists or lessons are still \
     stored under names an older version gave them, and correcting that failed at this start. \
     Nothing was changed. Until it succeeds, what you forget or replace can come back after a \
     restart, and saving can fail or remove another fact. Restart the daemon to try again. If \
     this notice stays, report it at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues with \
     the line of the daemon's log that begins with `old names:`.";

/// A stored row, with what decides whether it stays current.
#[derive(Clone)]
struct Row {
    id: i64,
    /// Today's name, and the one it stands under.
    key: SlotKey,
    stored: SlotKey,
    value: String,
    status: String,
    /// Current before the correction.
    was_current: bool,
    asserted_at: f64,
    last_confirmed: f64,
    member: bool,
    support: Vec<String>,
    provenance: Vec<String>,
    /// Gave its place to this value, confirmed then.
    ended: Option<(f64, String)>,
    /// Took over the support and sources of an equal entry.
    joined: bool,
    /// A single value that became an entry of a list.
    entry: bool,
}

/// Correct the names in the caller's transaction. If that fails, only it is
/// undone, and the user's warning returned.
pub(crate) async fn correct_or_warn(
    c: &Client,
) -> Result<Option<&'static str>, tokio_postgres::Error> {
    c.batch_execute("SAVEPOINT old_names").await?;
    let Err(e) = correct(c).await else {
        return Ok(None);
    };
    c.batch_execute("ROLLBACK TO SAVEPOINT old_names").await?;
    // Without the server's DETAIL, which quotes the row's name and value.
    let db = e.downcast_ref::<tokio_postgres::Error>();
    let why = match db.and_then(|e| e.as_db_error()) {
        Some(d) => format!("{} {}", d.code().code(), d.message()),
        None => e.to_string(),
    };
    eprintln!("old names: not corrected, nothing changed: {why}");
    Ok(Some(WARNING))
}

async fn correct(c: &Client) -> Result<()> {
    let mut wrote = false;
    for table in ["facts", "world_facts", "lessons"] {
        let sql = "SELECT DISTINCT entity, attribute, entity_norm, attribute_norm FROM ";
        let names = c.query(&format!("{sql}{table}"), &[]).await?;
        let today: Vec<SlotKey> = (names.iter())
            .map(|r| slot_key(r.get(0), r.get(1)))
            .collect();
        let slots: HashSet<&SlotKey> = (names.iter().zip(&today))
            .filter(|(r, key)| **key != (r.get(2), r.get(3)))
            .map(|(_, key)| key)
            .collect();
        if slots.is_empty() {
            continue;
        }
        wrote = true;
        let texts: (Vec<&str>, Vec<&str>) = (names.iter().zip(&today))
            .filter(|(_, key)| slots.contains(key))
            .map(|(r, _)| (r.get::<_, &str>(0), r.get::<_, &str>(1)))
            .unzip();
        let mut rows = load(c, table, texts).await?;
        // Nor may a panic keep the bank closed.
        catch_unwind(AssertUnwindSafe(|| settle(&mut rows)))
            .map_err(|_| anyhow!("the decision panicked"))?;
        write(c, table, &rows).await?;
        match table {
            "facts" => copy_traces(c, &rows).await?,
            "lessons" => copy_lineage(c, &rows).await?,
            _ => {}
        }
    }
    // A daemon that lost its connection may still hold the bank as it was. It
    // reads it again when this number has moved, and the start raises it only
    // after the COMMIT, which it may not live to do.
    if wrote {
        crate::storage::bump_lease_epoch_raw(c).await?;
    }
    Ok(())
}

/// Every row with one of these texts, whatever name it stands under.
async fn load(c: &Client, table: &str, texts: (Vec<&str>, Vec<&str>)) -> Result<Vec<Row>> {
    let kind = if table == "facts" { "kind" } else { "''" };
    let sql = format!(
        "SELECT id, entity, attribute, entity_norm, attribute_norm, value, status, asserted_at, \
         last_confirmed, {kind} = 'member', support, provenance FROM {table} \
         WHERE (entity, attribute) IN (SELECT * FROM unnest($1::text[], $2::text[])) ORDER BY id"
    );
    let rows = c.query(&sql, &[&texts.0, &texts.1]).await?;
    let row = |r: &tokio_postgres::Row| Row {
        id: r.get(0),
        key: slot_key(r.get(1), r.get(2)),
        stored: (r.get(3), r.get(4)),
        value: r.get(5),
        status: r.get(6),
        was_current: r.get::<_, &str>(6) == "current",
        asserted_at: r.get(7),
        last_confirmed: r.get(8),
        member: r.get(9),
        support: json_strings(r.get(10)),
        provenance: json_strings(r.get(11)),
        ended: None,
        joined: false,
        entry: false,
    };
    Ok(rows.iter().map(row).collect())
}

/// Decide which rows of each slot stay current. `rows` come in id order.
fn settle(rows: &mut [Row]) {
    let mut slots: BTreeMap<SlotKey, Vec<usize>> = BTreeMap::new();
    for (i, r) in rows.iter().enumerate() {
        slots.entry(r.key.clone()).or_default().push(i);
    }
    for slot in slots.values() {
        let live = |rows: &[Row], status: &str, member: Option<bool>| -> Vec<usize> {
            let of = |&i: &usize| {
                rows[i].status == status && member.is_none_or(|member| rows[i].member == member)
            };
            slot.iter().copied().filter(of).collect()
        };
        // A slot has one question, whatever its kind.
        keep_last(rows, &live(rows, "contested", None));
        if let Some(s) = keep_last(rows, &live(rows, "current", Some(false))) {
            // A value that became a list left its old row, and its entry kept
            // its `asserted_at`. So beside a later entry, or beside itself, it
            // is an entry. One set after the list was forgotten stays single,
            // and so do those the daemon never turns into an entry: a total,
            // and a value too long for the entries' index, which an equal
            // entry shows to fit. An equal entry beside one that stays single
            // stays too: `add_member` joins the two.
            let (single, entries) = (rows[s].clone(), live(rows, "current", Some(true)));
            let list = entries.iter().any(|&i| {
                rows[i].asserted_at > single.asserted_at
                    || (rows[i].asserted_at == single.asserted_at && rows[i].value == single.value)
            });
            let value = norm_value(&single.value);
            let size = single.key.0.len() + single.key.1.len() + value.len();
            let equal = |&i: &usize| norm_value(&rows[i].value) == value;
            let fits = size <= ALWAYS_FIT || entries.iter().any(equal);
            rows[s].entry = list && fits && !is_aggregate_value(&single.value);
            rows[s].member = rows[s].entry;
        }
        let mut equal: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for i in live(rows, "current", Some(true)) {
            let entry = equal.entry(norm_value(&rows[i].value));
            entry.or_default().push(i);
        }
        for same in equal.values() {
            keep_last(rows, same);
        }
    }
}

/// Of these rows the one confirmed last stays, of equally recent ones the
/// later, as `CortexStore::reindex` keeps it. Returns it.
fn keep_last(rows: &mut [Row], of: &[usize]) -> Option<usize> {
    let later = |a: usize, b: usize| rows[b].last_confirmed >= rows[a].last_confirmed;
    let kept = (of.iter().copied()).reduce(|a, b| if later(a, b) { b } else { a })?;
    for &i in of.iter().filter(|&&i| i != kept) {
        give_way(rows, i, kept);
    }
    Some(kept)
}

/// The row `from` becomes history. Either note of an entry and its equal keeps
/// the value, so `to` takes over the entry's support and sources.
fn give_way(rows: &mut [Row], from: usize, to: usize) {
    let other = rows[from].clone();
    rows[from].status = "superseded".into();
    rows[from].ended = Some((rows[to].last_confirmed, rows[to].value.clone()));
    if !other.member || other.status != "current" {
        return;
    }
    let r = &mut rows[to];
    r.joined = true;
    // A tier given directly outranks the same tier through a dream.
    for tier in other.support {
        let mark = format!("dream:{tier}");
        let dreamed = other.provenance.contains(&mark);
        if !r.support.contains(&tier) {
            r.support.push(tier);
            r.provenance.extend(dreamed.then_some(mark));
        } else if !dreamed {
            r.provenance.retain(|p| *p != mark);
        }
    }
    r.provenance.extend(clean_prov(&other.provenance));
    merge(&mut r.provenance, &Source::Carry(other.provenance));
    r.provenance.sort();
    r.provenance.dedup();
}

/// Write the decision by row id. The unique indexes check each row as it
/// changes. So rows that stop being current go first, and then every row whose
/// name or `value_norm` may change leaves for a name of its own, since today's
/// can be the old one of a row that is still to come. No name, old or new,
/// holds a `/`: every fold made it a hyphen.
async fn write(c: &Client, table: &str, rows: &[Row]) -> Result<()> {
    let end = format!(
        "UPDATE {table} SET status = 'superseded', superseded_by_value = $3, \
         superseded_at = COALESCE(superseded_at, $2) WHERE id = $1"
    );
    for r in rows {
        if let Some((at, by)) = &r.ended {
            c.execute(&end, &[&r.id, at, by]).await?;
        }
    }
    let moves = |r: &Row| r.member || r.stored != r.key;
    let ids: Vec<i64> = (rows.iter().filter(|r| moves(r))).map(|r| r.id).collect();
    let leave = format!("UPDATE {table} SET entity_norm = '/' || id WHERE id = ANY($1)");
    c.execute(&leave, &[&ids]).await?;
    let name = format!("UPDATE {table} SET entity_norm = $2, attribute_norm = $3 WHERE id = $1");
    let entry = "UPDATE facts SET entity_norm = $2, attribute_norm = $3, kind = 'member', \
                 value_norm = $4 WHERE id = $1";
    // The class and labels `convert_to_set` gives one. Its hedge stays shown.
    let converted = "UPDATE facts SET freshness_class = 'evergreen', authority = NULL, \
                     distortion_tolerance = NULL WHERE id = $1";
    let joined = "UPDATE facts SET support = $2, provenance = $3, origin = $4 WHERE id = $1";
    for r in rows.iter().filter(|r| moves(r)) {
        let (e, a) = &r.key;
        if r.member {
            let value = norm_value(&r.value);
            c.execute(entry, &[&r.id, e, a, &value]).await?;
        } else {
            c.execute(&name, &[&r.id, e, a]).await?;
        }
        if r.entry {
            c.execute(converted, &[&r.id]).await?;
        }
        if r.joined {
            let origin = (SUPPORT_PRECEDENCE.iter()).find(|t| r.support.iter().any(|s| s == *t));
            let (support, provenance) = (json!(r.support), json!(r.provenance));
            c.execute(joined, &[&r.id, &support, &provenance, &origin])
                .await?;
        }
    }
    Ok(())
}

/// A fact's notes, and which were corrected since, are read by the names of
/// its current rows. Both are copied from such an old name to each fact that
/// had it, since the bank does not say whose a line was; the old lines stay.
/// Under the name of history or an open question they named no fact.
async fn copy_traces(c: &Client, rows: &[Row]) -> Result<()> {
    let old = (rows.iter()).filter(|r| r.was_current && r.stored != r.key);
    let moved: BTreeSet<_> = old.map(|r| (&r.key, &r.stored)).collect();
    let of = |name: fn(&(&SlotKey, &SlotKey)) -> String| moved.iter().map(name).collect();
    let names: [Vec<String>; 4] = [
        of(|(key, _)| key.0.clone()),
        of(|(key, _)| key.1.clone()),
        of(|(_, old)| old.0.clone()),
        of(|(_, old)| old.1.clone()),
    ];
    for (table, line) in [
        ("memory_traces", "entry_id, created_at"),
        (
            "memory_trace_invalidations",
            "source_entry_id, invalidated_at, cause",
        ),
    ] {
        let sql = format!(
            "INSERT INTO {table} (entity_norm, attribute_norm, {line}) \
             SELECT m.entity, m.attribute, {line} FROM {table} t \
             JOIN unnest($1::text[], $2::text[], $3::text[], $4::text[]) \
             AS m(entity, attribute, old_entity, old_attribute) \
             ON t.entity_norm = m.old_entity AND t.attribute_norm = m.old_attribute \
             ON CONFLICT DO NOTHING"
        );
        c.execute(&sql, &[&names[0], &names[1], &names[2], &names[3]])
            .await?;
    }
    Ok(())
}

/// A lesson's notes are in `store_decisions`, by the name its row had, its
/// text and its `asserted_at`. Each record with such a line under an old name
/// gets one under today's, with the notes its row names too: for a further
/// note earlier versions wrote no line, so the lesson would go with its
/// first. The line is as old as the lesson: a restore goes by the newest.
///
/// Then the one deletion: beside a lesson the user restored stands the row
/// that says its note was forgotten. The next forget would take it for the
/// lesson and retire that again.
async fn copy_lineage(c: &Client, rows: &[Row]) -> Result<()> {
    for old in rows.iter().filter(|r| r.stored != r.key) {
        let (key, stored, at) = (&old.key, &old.stored, old.asserted_at);
        let stored = (stored.0.as_str(), stored.1.as_str());
        let mut notes: BTreeSet<i64> =
            crate::dream::lessons::lineage_sources(c, stored, &old.value, at)
                .await?
                .into_iter()
                .collect();
        if notes.is_empty() {
            continue;
        }
        let same = |r: &&Row| r.key == *key && r.value == old.value && r.asserted_at == at;
        for r in rows.iter().filter(same) {
            notes.extend(named_entries(&r.provenance));
        }
        let record = json!({"lesson": old.value, "asserted_at": at, "source_entry_ids": notes});
        let (by, why) = (Some("lesson_synthesis"), Some("verified_dependencies"));
        let key = (key.0.as_str(), key.1.as_str());
        crate::forget_tools::record_store_decision(
            c, "lesson", key, "lineage", by, why, &record, at,
        )
        .await?;
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    c.execute(
        "DELETE FROM lessons o USING lessons r WHERE o.id = ANY($1) AND o.status = 'retired' \
         AND o.superseded_by_value = $2 AND r.status = 'current' AND r.entity_norm = o.entity_norm \
         AND r.attribute_norm = o.attribute_norm AND r.value = o.value \
         AND r.asserted_at = o.asserted_at",
        &[&ids, &SOURCE_FORGOTTEN],
    )
    .await?;
    Ok(())
}
