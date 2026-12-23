//! Which rows of `facts`, `world_facts` and `lessons` belong to which slot
//! (#2485), by row id.
//!
//! A row's stored `entity_norm` / `attribute_norm` cannot answer that: they
//! were computed by whichever build wrote the row, and another build may
//! compute another name for the same text. The Python daemon used the full
//! `str.casefold()`, this one `to_lowercase` with two extra folds, and a
//! toolchain with newer Unicode tables would differ again. A row stored
//! under a name this build never computes survived its own forget, and a
//! row of another fact stored under a name this build does compute was
//! deleted with it.
//!
//! So each store carries a [`StoredRows`]: the ids it loaded for a slot, and
//! the ids it has written for it since. It holds them beside the records, so
//! it still knows the rows of a fact a forget has already dropped from
//! memory, and of one whose save failed. Two paths change it, and no other
//! code inserts or deletes these rows:
//!
//! - a load (`hydrate` of each store) fills it from every row read;
//! - a save replaces the saved slots' ids with the inserted ones once it
//!   committed ([`StoredRows::saved`]), or adds them when its `COMMIT` may
//!   have landed with the reply lost ([`StoredRows::unanswered`]).
//!   PostgreSQL never gives an id out twice, so deleting one that was
//!   rolled back after all deletes nothing.
//!
//! A copy of a store (a staged batch, a reader's snapshot) carries its own.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Result, bail};
use serde_json::Value;
use tokio_postgres::Client;

use super::cortex::{SlotKey, slot_key};

/// Slot to the ids of its stored rows.
#[derive(Debug, Clone, Default)]
pub struct StoredRows(HashMap<SlotKey, Vec<i64>>);

/// What one committed save wrote.
#[derive(Debug, Clone, Default)]
pub struct Saved {
    /// Every slot whose rows were rewritten. One whose rows only moved out of
    /// their way ([`clear`]) keeps its ids and is not among them.
    pub slots: BTreeSet<SlotKey>,
    /// The rows inserted, by slot.
    pub rows: Vec<(SlotKey, i64)>,
}

impl StoredRows {
    /// A row read from the bank for `slot`.
    pub fn loaded(&mut self, slot: &SlotKey, id: i64) {
        self.0.entry(slot.clone()).or_default().push(id);
    }

    /// The save committed: its slots now hold exactly the rows it inserted.
    pub fn saved(&mut self, saved: &Saved) {
        for slot in &saved.slots {
            self.0.remove(slot);
        }
        self.add(&saved.rows);
    }

    /// A save failed after inserting these rows. They exist only if its
    /// `COMMIT` was sent and not answered; the bank is then read again
    /// before the next call, but a dream pass may save again before that.
    pub fn unanswered(&mut self, rows: &[(SlotKey, i64)]) {
        if crate::txn::commit_outcome_unknown() {
            self.add(rows);
        }
    }

    fn add(&mut self, rows: &[(SlotKey, i64)]) {
        for (slot, id) in rows {
            self.loaded(slot, *id);
        }
    }

    /// The ids of every row of `slots`.
    pub fn of<'k>(&self, slots: impl IntoIterator<Item = &'k SlotKey>) -> Vec<i64> {
        slots
            .into_iter()
            .filter_map(|slot| self.0.get(slot))
            .flatten()
            .copied()
            .collect()
    }

    /// The slot the row belongs to. A scan: only a row met under another
    /// slot's name asks.
    pub fn owner(&self, id: i64) -> Option<&SlotKey> {
        self.0
            .iter()
            .find(|(_, ids)| ids.contains(&id))
            .map(|(slot, _)| slot)
    }
}

/// The three slot tables.
#[derive(Debug, Clone, Copy)]
pub enum Table {
    Facts,
    WorldFacts,
    Lessons,
}

/// A live row, as the partial unique indexes see it: one current scalar and
/// one contested row per stored name, one current member per name and
/// `value_norm` in `facts`; one current row per name in the other two.
#[derive(Debug, Clone)]
pub struct Live {
    /// The `facts` row, for a list member's key ([`clear`]); 0 elsewhere.
    pub id: i64,
    pub slot: SlotKey,
    pub status: String,
    pub kind: String,
    pub value_norm: Option<String>,
}

impl Live {
    /// Whether the indexes refuse both rows under this one's name.
    fn excludes(&self, other: &Live) -> bool {
        self.slot == other.slot
            && self.status == other.status
            && match self.status.as_str() {
                "contested" => true,
                "current" => {
                    self.kind == other.kind
                        && (self.kind != "member" || self.value_norm == other.value_norm)
                }
                _ => false,
            }
    }
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Table::Facts => "facts",
            Table::WorldFacts => "world_facts",
            Table::Lessons => "lessons",
        }
    }

    /// The rows under `names`, but for the rows `known` to be out of the way.
    async fn left(self, c: &Client, names: &BTreeSet<SlotKey>, known: &[i64]) -> Result<Vec<Live>> {
        let entities: Vec<&str> = names.iter().map(|s| s.0.as_str()).collect();
        let attributes: Vec<&str> = names.iter().map(|s| s.1.as_str()).collect();
        let member = match self {
            Table::Facts => "COALESCE(NULLIF(kind, ''), 'scalar'), value_norm",
            Table::WorldFacts | Table::Lessons => "'', NULL::text",
        };
        let rows = c
            .query(
                &format!(
                    "SELECT id, entity_norm, attribute_norm, status, {member} FROM {} \
                     WHERE (entity_norm, attribute_norm) IN \
                     (SELECT * FROM unnest($1::text[], $2::text[])) AND id <> ALL($3)",
                    self.name()
                ),
                &[&entities, &attributes, &known],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| Live {
                id: r.get(0),
                slot: (r.get(1), r.get(2)),
                status: r.get(3),
                kind: r.get(4),
                value_norm: r.get(5),
            })
            .collect())
    }
}

/// The names other than its own that the lessons' rows of each of `slots`
/// stand under, as `(slot, stored name)`.
async fn former_names(
    c: &Client,
    rows: &StoredRows,
    slots: &BTreeSet<SlotKey>,
) -> Result<BTreeSet<(SlotKey, SlotKey)>> {
    let mut out = BTreeSet::new();
    for slot in slots {
        let ids = rows.of([slot]);
        if ids.is_empty() {
            continue;
        }
        let names = c
            .query(
                "SELECT DISTINCT entity_norm, attribute_norm FROM lessons WHERE id = ANY($1) \
                 AND (entity_norm, attribute_norm) <> ($2, $3)",
                &[&ids, &slot.0, &slot.1],
            )
            .await?;
        out.extend(names.iter().map(|r| (slot.clone(), (r.get(0), r.get(1)))));
    }
    Ok(out)
}

/// The row in a save's way belongs to a slot that is itself waiting to be
/// saved and was not part of this save: its stored rows are not the ones the
/// store holds, so they cannot be moved as they are. Saving every waiting
/// slot at once settles it.
#[derive(Debug)]
pub struct UnsavedNeighbour;

impl std::fmt::Display for UnsavedNeighbour {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a row in the way belongs to a value that is itself waiting to be saved")
    }
}

impl std::error::Error for UnsavedNeighbour {}

/// Inside the save's transaction, before its inserts: delete the rows of
/// `slots`, by id, and make way for their live rows.
///
/// Another slot's live row may be stored under the very name one of them is
/// about to take, and the unique indexes allow one. That slot's rows then
/// move to their own name, in place, so the fact keeps its ids, history and
/// links. A list member also takes the key it has today: an older fold may
/// have given two of them one, and the indexes would refuse the move. What
/// its own name holds may have to move first, and so on. `live` names the
/// store's live rows of a set of slots, `dirty` its unsaved ones.
///
/// Every row met under these names must be one the store loaded or wrote.
/// Another may be this very fact's, committed by a save whose caller was
/// cancelled before it could record the ids, so deleting "the fact" without
/// it would leave the fact behind. The save then fails, nothing is deleted,
/// and the next call reads the bank again first
/// ([`crate::txn::reread_the_bank`]).
///
/// Returns the names the deleted and moved rows of lessons stood under, with
/// their slots, where they are not the slot's own: the lineage of those
/// lessons stands there too (`stores::lessons::carry_lineage`). Nothing for
/// the other tables.
pub async fn clear(
    c: &Client,
    table: Table,
    rows: &StoredRows,
    slots: &BTreeSet<SlotKey>,
    dirty: &BTreeSet<SlotKey>,
    live: impl Fn(&BTreeSet<SlotKey>) -> Vec<Live>,
) -> Result<BTreeSet<(SlotKey, SlotKey)>> {
    let name = table.name();
    let own = rows.of(slots);
    let lessons = matches!(table, Table::Lessons);
    let mut former = match lessons {
        true => former_names(c, rows, slots).await?,
        false => BTreeSet::new(),
    };
    if !own.is_empty() {
        c.execute(&format!("DELETE FROM {name} WHERE id = ANY($1)"), &[&own])
            .await?;
    }
    let mut moving: BTreeSet<SlotKey> = BTreeSet::new();
    let mut names = slots.clone();
    while !names.is_empty() {
        let incoming = live(&names);
        let mut next = BTreeSet::new();
        for left in table.left(c, &names, &rows.of(&moving)).await? {
            let Some(owner) = rows.owner(left.id) else {
                crate::txn::reread_the_bank();
                bail!(
                    "{name} row {} is stored under the name of a value being saved and is none \
                     this daemon loaded or wrote; nothing was changed, and the next call reads \
                     the bank again first",
                    left.id
                );
            };
            if incoming.iter().any(|l| l.excludes(&left)) {
                if dirty.contains(owner) {
                    bail!(UnsavedNeighbour);
                }
                next.insert(owner.clone());
            }
        }
        moving.extend(next.iter().cloned());
        names = next;
    }
    if moving.is_empty() {
        return Ok(former);
    }
    if lessons {
        former.extend(former_names(c, rows, &moving).await?);
    }
    // Two steps, since the indexes check each row as it changes and two
    // slots may trade names: out of every name, then into their own.
    c.execute(
        &format!("UPDATE {name} SET entity_norm = 'moving ' || id WHERE id = ANY($1)"),
        &[&rows.of(&moving)],
    )
    .await?;
    let members: Vec<Live> = live(&moving)
        .into_iter()
        .filter(|l| l.kind == "member")
        .collect();
    if !members.is_empty() {
        let ids: Vec<i64> = members.iter().map(|m| m.id).collect();
        let keys: Vec<Option<&str>> = members.iter().map(|m| m.value_norm.as_deref()).collect();
        c.execute(
            "UPDATE facts SET value_norm = m.key \
             FROM unnest($1::bigint[], $2::text[]) AS m(id, key) WHERE facts.id = m.id",
            &[&ids, &keys],
        )
        .await?;
    }
    for slot in &moving {
        c.execute(
            &format!("UPDATE {name} SET entity_norm = $2, attribute_norm = $3 WHERE id = ANY($1)"),
            &[&rows.of([slot]), &slot.0, &slot.1],
        )
        .await?;
    }
    Ok(former)
}

/// One row as a load compares it with the others of its slot.
pub struct Loaded<'r> {
    pub slot: &'r SlotKey,
    /// Stored under the name this build computes for it.
    pub at_home: bool,
    pub entity: &'r str,
    pub attribute: &'r str,
    pub value: &'r str,
    pub kind: &'r str,
    pub asserted_at: f64,
    pub last_confirmed: f64,
    pub superseded_at: Option<f64>,
    /// For a current one: when it was last restored ([`restores`]), or when a
    /// forget by note retired the row beside it and rightly left this one
    /// (`lessons::still_supported`, `cortex::still_linked`).
    pub restored_at: Option<f64>,
}

/// One record of a slot, whichever row holds it: its slot, value and
/// assertion time (as bits).
pub type RecordKey = (SlotKey, String, u64);

/// When each world fact or lesson was last restored after a forget, from the
/// audit row a restore writes with it ([`decided`]). A restore makes the
/// record current again and clears `superseded_at`, which leaves no time of
/// its own on the row.
pub async fn restores(c: &Client, store: &str) -> Result<HashMap<RecordKey, f64>> {
    let mut out: HashMap<RecordKey, f64> = HashMap::new();
    for (record, at) in decided(c, store, "restore", None).await? {
        let last = out.entry(record).or_insert(at);
        *last = last.max(at);
    }
    Ok(out)
}

/// The records of a store that an audit row (`store_decisions`, only read
/// here) says were decided on so, each with the time. The slot is computed
/// from the audited text, since the audit row too may be under another
/// stored name.
pub async fn decided(
    c: &Client,
    store: &str,
    action: &str,
    by: Option<&str>,
) -> Result<Vec<(RecordKey, f64)>> {
    let rows = crate::txn::with_client(c, |c| async move {
        c.query(
            "SELECT record, decided_at FROM store_decisions \
             WHERE store = $1 AND action = $2 AND ($3::text IS NULL OR decided_by = $3)",
            &[&store, &action, &by],
        )
        .await
    })
    .await?;
    let (entity, attribute, value) = match store {
        "lesson" => ("task", "aspect", "lesson"),
        _ => ("entity", "attribute", "value"),
    };
    let mut out = Vec::new();
    for r in &rows {
        let (Some(Value::Object(record)), Some(at)) = (r.get(0), r.get::<_, Option<f64>>(1)) else {
            continue;
        };
        let text = |k: &str| record.get(k).and_then(Value::as_str);
        let (Some(e), Some(a), Some(v), Some(asserted)) = (
            text(entity),
            text(attribute),
            text(value),
            record.get("asserted_at").and_then(Value::as_f64),
        ) else {
            continue;
        };
        out.push(((slot_key(e, a), v.to_string(), asserted.to_bits()), at));
    }
    Ok(out)
}

/// The rows a load leaves out because a later state of the same record is
/// stored beside them, by index, and their slots.
///
/// A version that did not find a fact's rows by name wrote every record of
/// it again under its own name and left the old rows, and after the next
/// start wrote those as well (#2485). Rows with the same text, value, kind
/// and assertion time are copies of one record, and the one touched last
/// holds its state: a removed member, a retired lesson, a replaced value.
/// "Last" is by the records' own times, the latest of `superseded_at`,
/// `last_confirmed` and, for a current one, its restore ([`restores`]),
/// since a bank taken back to the other version and forward again holds the
/// later state under the other name. On a tie the row written last stays:
/// `rows` come in id order, and every save inserts anew. A slot with rows
/// under today's name only is untouched, and so is a row with no copy: that
/// may be another fact, which some other fold kept apart.
///
/// The order of writing alone would not do: forgetting a note retires a
/// lesson in place, and one save writes several copies in record order. In a
/// model of the earlier daemons (23 December 2026, 300,000 random histories
/// of one lesson) it misjudged some, the times without the restores more, and
/// this rule none. One state it cannot see: a contender that a dream rollback
/// put back up for review (`restore_settled_contender`) keeps no time and no
/// audit row, so a leftover that says it was settled wins, and it is history.
pub fn older_copies(rows: &[Loaded<'_>]) -> (BTreeSet<usize>, BTreeSet<SlotKey>) {
    type Record<'r> = (&'r SlotKey, &'r str, &'r str, &'r str, &'r str, u64);
    let mut out = (BTreeSet::new(), BTreeSet::new());
    if rows.iter().all(|r| r.at_home) {
        return out;
    }
    let apart: BTreeSet<&SlotKey> = rows.iter().filter(|r| !r.at_home).map(|r| r.slot).collect();
    let touched = |r: &Loaded<'_>| {
        [r.superseded_at, r.restored_at]
            .into_iter()
            .flatten()
            .fold(r.last_confirmed, f64::max)
    };
    let mut kept: HashMap<Record<'_>, usize> = HashMap::new();
    for (i, r) in rows
        .iter()
        .enumerate()
        .filter(|(_, r)| apart.contains(r.slot))
    {
        let record = (
            r.slot,
            r.entity,
            r.attribute,
            r.value,
            r.kind,
            r.asserted_at.to_bits(),
        );
        let Some(k) = kept.get_mut(&record) else {
            kept.insert(record, i);
            continue;
        };
        let best = &rows[*k];
        let older = if touched(r) >= touched(best) {
            std::mem::replace(k, i)
        } else {
            i
        };
        out.0.insert(older);
        out.1.insert(r.slot.clone());
    }
    out
}

/// `items` without those at `gone`.
pub fn without<T>(items: &mut Vec<T>, gone: &BTreeSet<usize>) {
    let mut i = 0;
    items.retain(|_| {
        i += 1;
        !gone.contains(&(i - 1))
    });
}

/// The current records a load found beside a more recently confirmed one of
/// the same slot, each with the one that stays: `(leftover, kept)` indexes.
/// What [`older_copies`] cannot tell from its times: the older becomes
/// history. Of equally recent ones the later stays, as
/// `CortexStore::reindex` keeps it.
pub fn leftovers<'k>(
    current: impl Iterator<Item = (usize, &'k SlotKey, f64)> + Clone,
) -> Vec<(usize, usize)> {
    let mut kept: HashMap<&SlotKey, (usize, f64)> = HashMap::new();
    for (i, slot, confirmed) in current.clone() {
        let best = kept.entry(slot).or_insert((i, confirmed));
        if confirmed >= best.1 {
            *best = (i, confirmed);
        }
    }
    current
        .filter_map(|(i, slot, _)| Some((i, kept[slot].0)).filter(|(i, k)| i != k))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(e: &str) -> SlotKey {
        (e.into(), "a".into())
    }

    #[test]
    fn a_save_replaces_the_rows_of_its_slots_only() {
        let mut rows = StoredRows::default();
        rows.loaded(&slot("x"), 1);
        rows.loaded(&slot("x"), 2);
        rows.loaded(&slot("y"), 3);
        // A save without an answer: its ids may exist, and the old ones too.
        rows.add(&[(slot("x"), 4)]);
        assert_eq!(rows.of([&slot("x")]), [1, 2, 4]);
        rows.saved(&Saved {
            slots: [slot("x")].into(),
            rows: vec![(slot("x"), 5)],
        });
        assert_eq!(rows.of([&slot("x")]), [5]);
        assert_eq!(rows.of([&slot("y")]), [3]);
        assert_eq!(rows.owner(3), Some(&slot("y")));
        assert_eq!(rows.owner(1), None);
        // A slot saved with no row left owns none.
        rows.saved(&Saved {
            slots: [slot("y")].into(),
            rows: Vec::new(),
        });
        assert!(rows.of([&slot("y")]).is_empty());
    }

    fn loaded<'r>(slot: &'r SlotKey, at_home: bool, value: &'r str) -> Loaded<'r> {
        Loaded {
            slot,
            at_home,
            entity: "X",
            attribute: "a",
            value,
            kind: "member",
            asserted_at: 1.0,
            last_confirmed: 1.0,
            superseded_at: None,
            restored_at: None,
        }
    }

    fn dropped(rows: &[Loaded<'_>]) -> Vec<usize> {
        older_copies(rows).0.into_iter().collect()
    }

    #[test]
    fn of_two_copies_the_one_touched_last_stays() {
        let x = slot("x");
        // A tie: the row written last.
        let rows = [loaded(&x, false, "v"), loaded(&x, true, "v")];
        assert_eq!(dropped(&rows), [0]);
        assert_eq!(older_copies(&rows).1, [x.clone()].into());
        // Removed under today's name, and the other way round.
        for (home_removed, gone) in [(true, 0), (false, 1)] {
            let mut rows = [loaded(&x, false, "v"), loaded(&x, true, "v")];
            rows[usize::from(home_removed)].superseded_at = Some(5.0);
            assert_eq!(dropped(&rows), [gone]);
        }
        // Confirmed again under the other name after today's removal.
        let mut rows = [loaded(&x, false, "v"), loaded(&x, true, "v")];
        rows[1].superseded_at = Some(5.0);
        rows[0].last_confirmed = 6.0;
        assert_eq!(dropped(&rows), [1]);
        // Restored under today's name after the other row was retired, and
        // retired once more after that.
        let mut rows = [loaded(&x, false, "v"), loaded(&x, true, "v")];
        rows[0].superseded_at = Some(5.0);
        rows[1].restored_at = Some(6.0);
        assert_eq!(dropped(&rows), [0]);
        rows[0].superseded_at = Some(7.0);
        assert_eq!(dropped(&rows), [1]);
        // Several copies: one stays, the last of equally late ones, also
        // when all but one are under today's name.
        let mut rows = [
            loaded(&x, false, "v"),
            loaded(&x, true, "v"),
            loaded(&x, true, "v"),
            loaded(&x, true, "v"),
        ];
        rows[1].superseded_at = Some(5.0);
        rows[2].superseded_at = Some(5.0);
        assert_eq!(dropped(&rows), [0, 1, 3]);
        rows[0].last_confirmed = 5.0;
        assert_eq!(dropped(&rows), [0, 1, 3]);
        rows[0].last_confirmed = 6.0;
        assert_eq!(dropped(&rows), [1, 2, 3]);
    }

    #[test]
    fn rows_that_are_not_copies_stay() {
        let (x, y) = (slot("x"), slot("y"));
        let all_stay = |rows: &[Loaded<'_>]| dropped(rows).is_empty();
        // Every row of the slot under today's name: nothing was left behind.
        assert!(all_stay(&[loaded(&x, true, "v"), loaded(&x, true, "v")]));
        assert_eq!(
            dropped(&[
                loaded(&x, true, "v"),
                loaded(&x, true, "v"),
                loaded(&y, false, "v"),
            ])
            .len(),
            0
        );
        // Another slot, value, text, kind or assertion time.
        assert!(all_stay(&[loaded(&x, false, "v"), loaded(&y, true, "v")]));
        assert!(all_stay(&[loaded(&x, false, "v"), loaded(&x, true, "w")]));
        let edits: [fn(&mut Loaded<'_>); 4] = [
            |r| r.entity = "x",
            |r| r.attribute = "A",
            |r| r.kind = "scalar",
            |r| r.asserted_at = 2.0,
        ];
        for edit in edits {
            let mut rows = [loaded(&x, false, "v"), loaded(&x, true, "v")];
            edit(&mut rows[0]);
            assert!(all_stay(&rows));
        }
    }

    #[test]
    fn leftovers_lose_to_the_most_recently_confirmed() {
        let (x, y) = (slot("x"), slot("y"));
        let current = [(0, &x, 5.0), (1, &y, 1.0), (2, &x, 9.0), (3, &x, 7.0)];
        assert_eq!(leftovers(current.into_iter()), [(0, 2), (3, 2)]);
        // Equally recent: the later row stays.
        let current = [(0, &x, 5.0), (1, &x, 5.0)];
        assert_eq!(leftovers(current.into_iter()), [(0, 1)]);
        let current = [(0, &x, 5.0), (1, &y, 5.0)];
        assert_eq!(leftovers(current.into_iter()), []);
    }
}
