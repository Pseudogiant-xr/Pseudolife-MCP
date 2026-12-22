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
use tokio_postgres::Client;

use super::cortex::SlotKey;

/// Slot to the ids of its stored rows.
#[derive(Debug, Clone, Default)]
pub struct StoredRows(HashMap<SlotKey, Vec<i64>>);

/// What one committed save wrote.
#[derive(Debug, Clone, Default)]
pub struct Saved {
    /// Every slot whose rows were rewritten: those asked for, and any other
    /// whose live row had to move out of their way ([`clear`]).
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

    /// The slot the row belongs to. A scan: only a collision asks.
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

/// A live row about to be inserted, as the partial unique indexes see it:
/// one current scalar and one contested row per stored name, one current
/// member per name and `value_norm` in `facts`; one current row per name in
/// the other two.
#[derive(Debug, Clone)]
pub struct Live {
    pub slot: SlotKey,
    pub status: String,
    pub kind: String,
    pub value_norm: Option<String>,
}

impl Table {
    fn delete(self) -> &'static str {
        match self {
            Table::Facts => "DELETE FROM facts WHERE id = ANY($1)",
            Table::WorldFacts => "DELETE FROM world_facts WHERE id = ANY($1)",
            Table::Lessons => "DELETE FROM lessons WHERE id = ANY($1)",
        }
    }

    /// The stored rows a live row to insert would collide with: `$1` / `$2`
    /// the names, and for `facts` `$3` status, `$4` kind, `$5` `value_norm`.
    fn collisions(self) -> &'static str {
        match self {
            Table::Facts => {
                "SELECT DISTINCT t.id FROM unnest($1::text[], $2::text[], $3::text[], \
                 $4::text[], $5::text[]) AS n(e, a, status, kind, value_norm) \
                 JOIN facts t ON t.entity_norm = n.e AND t.attribute_norm = n.a \
                 AND t.status = n.status WHERE n.status = 'contested' \
                 OR (n.status = 'current' AND t.kind = n.kind \
                     AND (n.kind <> 'member' OR t.value_norm = n.value_norm))"
            }
            Table::WorldFacts => {
                "SELECT DISTINCT t.id FROM unnest($1::text[], $2::text[]) AS n(e, a) \
                 JOIN world_facts t ON t.entity_norm = n.e AND t.attribute_norm = n.a \
                 AND t.status = 'current'"
            }
            Table::Lessons => {
                "SELECT DISTINCT t.id FROM unnest($1::text[], $2::text[]) AS n(e, a) \
                 JOIN lessons t ON t.entity_norm = n.e AND t.attribute_norm = n.a \
                 AND t.status = 'current'"
            }
        }
    }
}

/// Inside the save's transaction, before its inserts: delete the rows of
/// `slots`, by id. Another slot's row may be stored under the very name a
/// live row is about to take, and the unique indexes allow one. Its slot
/// then joins `slots`, so the caller writes that fact's rows again, as they
/// are, under their own name; repeated until nothing collides. `live` names
/// the live rows the caller will insert for a set of slots.
///
/// A row in the way that this store never loaded or wrote belongs to a fact
/// it does not know: the save fails and deletes nothing, and the next call
/// reads the bank again first ([`crate::txn::reread_the_bank`]).
pub async fn clear(
    c: &Client,
    table: Table,
    rows: &StoredRows,
    slots: &mut BTreeSet<SlotKey>,
    live: impl Fn(&BTreeSet<SlotKey>) -> Vec<Live>,
) -> Result<()> {
    let mut cleared: BTreeSet<SlotKey> = BTreeSet::new();
    while cleared.len() < slots.len() {
        let ids = rows.of(slots.difference(&cleared));
        if !ids.is_empty() {
            c.execute(table.delete(), &[&ids]).await?;
        }
        cleared.clone_from(slots);
        for id in collisions(c, table, &live(slots)).await? {
            let Some(owner) = rows.owner(id).filter(|slot| !cleared.contains(*slot)) else {
                crate::txn::reread_the_bank();
                bail!(
                    "{table:?} row {id} holds the stored name of a value being saved and \
                     belongs to nothing this daemon loaded; nothing was changed, and the next \
                     call reads the bank again first"
                );
            };
            slots.insert(owner.clone());
        }
    }
    Ok(())
}

async fn collisions(c: &Client, table: Table, live: &[Live]) -> Result<Vec<i64>> {
    if live.is_empty() {
        return Ok(Vec::new());
    }
    let entities: Vec<&str> = live.iter().map(|l| l.slot.0.as_str()).collect();
    let attributes: Vec<&str> = live.iter().map(|l| l.slot.1.as_str()).collect();
    let found = match table {
        Table::Facts => {
            let statuses: Vec<&str> = live.iter().map(|l| l.status.as_str()).collect();
            let kinds: Vec<&str> = live.iter().map(|l| l.kind.as_str()).collect();
            let values: Vec<Option<&str>> = live.iter().map(|l| l.value_norm.as_deref()).collect();
            c.query(
                table.collisions(),
                &[&entities, &attributes, &statuses, &kinds, &values],
            )
            .await?
        }
        Table::WorldFacts | Table::Lessons => {
            c.query(table.collisions(), &[&entities, &attributes])
                .await?
        }
    };
    Ok(found.iter().map(|r| r.get(0)).collect())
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
}

/// The rows a load leaves out because a later state of the same record is
/// stored beside them, by index, and their slots.
///
/// A version that did not find a fact's rows by name wrote every record of
/// it again under its own name and left the old rows, and after the next
/// start wrote those as well (#2485). Rows with the same text, value, kind
/// and assertion time are copies of one record, and the one touched last
/// holds its state: a removed member, a retired lesson, a replaced value.
/// "Last" is by the records' own times, the later of `superseded_at` and
/// `last_confirmed`, since a bank taken back to the other version and
/// forward again holds the later state under the other name; on a tie a row
/// under today's name stays, the last of several. A slot with rows under
/// today's name only is untouched, and so is a row with no copy: that may
/// be another fact, which some other fold kept apart.
pub fn older_copies(rows: &[Loaded<'_>]) -> (BTreeSet<usize>, BTreeSet<SlotKey>) {
    type Record<'r> = (&'r SlotKey, &'r str, &'r str, &'r str, &'r str, u64);
    let mut out = (BTreeSet::new(), BTreeSet::new());
    if rows.iter().all(|r| r.at_home) {
        return out;
    }
    let apart: BTreeSet<&SlotKey> = rows.iter().filter(|r| !r.at_home).map(|r| r.slot).collect();
    let touched = |r: &Loaded<'_>| {
        r.superseded_at
            .map_or(r.last_confirmed, |at| at.max(r.last_confirmed))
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
        let later = touched(r)
            .total_cmp(&touched(best))
            .then(r.at_home.cmp(&best.at_home));
        let older = if later.is_ge() {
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
        }
    }

    fn dropped(rows: &[Loaded<'_>]) -> Vec<usize> {
        older_copies(rows).0.into_iter().collect()
    }

    #[test]
    fn of_two_copies_the_one_touched_last_stays() {
        let x = slot("x");
        // A tie: today's name.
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
