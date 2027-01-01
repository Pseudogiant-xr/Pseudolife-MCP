//! What the bank must hold after each step, from the documented contract:
//! `docs/guide/tools.md` (corrections, forgetting, lists, contenders),
//! `docs/guide/memory-model.md` (which notes supply a fact, lists) and
//! `docs/guide/dreaming.md` (undoing a dream). It knows no daemon type, clock,
//! row id or answer field.
//!
//! Where the guide allows more than one result, or says nothing, a step has
//! several outcomes and the bank may hold any of them. Each such place is
//! marked `Open:`.

use std::collections::{BTreeMap, BTreeSet};

use Op::*;

pub(super) type Name = &'static str;

pub(super) const OLD: Name = "latency µs";
pub(super) const ROLE: Name = "role";
pub(super) const LIST: Name = "colours";
pub(super) const CHOICE: Name = "office";
pub(super) const CITED: Name = "port";
pub(super) const DESK: Name = "desk";
pub(super) const VALUES: [Name; 4] = ["granite", "violin", "harbor", "spruce"];
/// Stands for a text that a slot can hold as its one value, but that is too
/// long for an entry of a list (`unstorable_text` in the guide).
pub(super) const SCROLL: Name = "scroll";

/// One thing a user or an agent does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Op {
    Store(u32),
    /// The first note is corrected by the second.
    Correct(u32, u32),
    ForgetNote(u32),
    Set(Name, Name),
    Add(Name, Name),
    Remove(Name, Name),
    /// An agent's other value beside the one the user stated.
    Challenge,
    Resolve(bool),
    Forget(Name),
    ForgetEntity,
    /// A value written under the entity's second name, before the merge.
    SetOther(Name),
    Merge,
    World(Name),
    ForgetWorld,
    RestoreWorld,
    /// A dream over a stored note, with the claims it takes from the note.
    Dream(u32, Claims),
    Undo,
    Save,
    Restart,
    /// The bank as an older version left it (#2485).
    Legacy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Claims {
    Value(Name),
    Entry(Name, Name),
    Gone(Name, Name),
    Both(Name, Name),
}

impl Claims {
    fn list(self) -> Vec<Claim> {
        match self {
            Claims::Value(v) => vec![Claim::Value(v)],
            Claims::Entry(k, v) => vec![Claim::Entry(k, v)],
            Claims::Gone(k, v) => vec![Claim::Gone(k, v)],
            Claims::Both(v, w) => vec![Claim::Value(v), Claim::Entry(LIST, w)],
        }
    }
}

#[derive(Clone, Copy)]
enum Claim {
    Value(Name),
    Entry(Name, Name),
    Gone(Name, Name),
}

/// What goes wrong during a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    None,
    /// The database refuses the nth writing statement.
    Refused(u32),
    /// The nth COMMIT takes effect, but its answer is lost.
    Unanswered(u32),
    /// The caller goes away after the call was polled n times.
    Cancelled(u32),
}

/// What follows a call that failed or that nobody waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Then {
    Repeat,
    Save,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Step {
    pub op: Op,
    pub fault: Fault,
    pub then: Then,
    /// A second call that overlaps the first: both wait for the write lock.
    pub beside: Option<Op>,
}

pub(super) fn plain(op: Op) -> Step {
    Step {
        op,
        fault: Fault::None,
        then: Then::Repeat,
        beside: None,
    }
}

/// `(slot, kind, value)`. A list of them keeps an extra copy visible.
pub(super) type Row = (String, String, String);
pub(super) fn row(slot: &str, kind: &str, value: &str) -> Row {
    (slot.into(), kind.into(), value.into())
}

/// Who backs a value: a direct write, or the notes it was taken from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Held {
    hand: bool,
    notes: BTreeSet<u32>,
    /// The unread notes that are older than the last direct write.
    over: BTreeSet<u32>,
}

impl Held {
    fn hand(over: &BTreeSet<u32>) -> Held {
        Held {
            hand: true,
            notes: BTreeSet::new(),
            over: over.clone(),
        }
    }
    fn note(id: u32) -> Held {
        Held {
            hand: false,
            notes: BTreeSet::from([id]),
            over: BTreeSet::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Slot {
    One(Name, Held),
    Many(BTreeMap<Name, Held>),
}

/// What one dream did to one slot, for its undo.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Change {
    slot: Name,
    claim: Did,
    /// The slot as the dream found it.
    before: Option<Slot>,
    /// Somebody wrote what the dream had written, or deleted it.
    touched: bool,
    /// A direct removal since the replacement matters only on an empty slot.
    removed_by_hand: bool,
    /// Another dream confirmed it since, or the note behind it was forgotten.
    unsure: bool,
    /// The same of another entry of the list: this one is undone all the
    /// same, but whether the rest reads as a list is open.
    mixed: bool,
}

impl Change {
    fn doubt(&mut self, value: Name) {
        match self.claim {
            Did::Wrote(v) | Did::Added(v) | Did::Removed(v) if v == value => self.unsure = true,
            _ => self.mixed = true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Did {
    Wrote(Name),
    Added(Name),
    Removed(Name),
    Confirmed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    failed: bool,
    changes: Vec<Change>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Model {
    /// Each note, and whether it is current.
    notes: BTreeMap<u32, bool>,
    /// Notes held twice, because a save was repeated after it had landed.
    twice: BTreeSet<u32>,
    /// Notes no dream has read yet.
    pub fresh: BTreeSet<u32>,
    pub forgotten: BTreeSet<u32>,
    /// The replacement text still visible on each retired note.
    previews: BTreeMap<u32, u32>,
    slots: BTreeMap<Name, Slot>,
    /// List entries taken out by hand, and the unread notes older than that.
    taken: BTreeMap<(Name, Name), BTreeSet<u32>>,
    contender: bool,
    other: Option<Name>,
    world: Option<Name>,
    retired: Option<Name>,
    /// Every value a slot has had since it was last forgotten.
    past: BTreeMap<Name, BTreeSet<Name>>,
    /// Values that were deleted with their slot and not written since.
    pub erased: BTreeMap<Name, BTreeSet<Name>>,
    /// Support across all versions, including history after an undo.
    journal: BTreeMap<(Name, Name), Held>,
    /// Dreams that can still be undone, and failed ones, oldest first.
    runs: Vec<Run>,
    pub merged: bool,
}

impl Model {
    pub fn rows(&self) -> Vec<Row> {
        let mut out = Vec::new();
        for (id, current) in &self.notes {
            let kind = if *current { "live" } else { "past" };
            let copies = 1 + usize::from(self.twice.contains(id));
            out.extend(vec![row("note", kind, &id.to_string()); copies]);
            if let Some(new) = self.previews.get(id) {
                out.push(row("preview", &id.to_string(), &new.to_string()));
            }
        }
        for (k, slot) in &self.slots {
            match slot {
                Slot::One(v, _) => out.push(row(k, "scalar", v)),
                Slot::Many(m) => out.extend(m.keys().map(|v| row(k, "member", v))),
            }
        }
        if self.contender {
            out.push(row(CHOICE, "contested", "south"));
        }
        if let Some(v) = self.other {
            out.push(row(DESK, "scalar", v));
        }
        if let Some(v) = self.world {
            out.push(row(CITED, "world", v));
        }
        out.sort();
        out
    }

    /// The one value a caller reads at a slot that holds no list.
    pub fn value(&self, slot: Name) -> Option<Name> {
        match self.slots.get(slot) {
            Some(Slot::One(v, _)) => Some(v),
            _ if slot == DESK => self.other,
            _ => None,
        }
    }

    pub fn empty(&self, slot: Name) -> bool {
        !(self.slots.contains_key(slot) || slot == CHOICE && self.contender)
    }

    fn members(&self, slot: Name) -> Vec<Name> {
        match self.slots.get(slot) {
            Some(Slot::Many(m)) => m.keys().copied().collect(),
            _ => Vec::new(),
        }
    }

    /// Whether `value` can join the list at `slot`, which makes an entry of a
    /// single value there too.
    fn fits(&self, slot: Name, value: Name) -> bool {
        value != SCROLL && self.value(slot) != Some(SCROLL)
    }

    fn wrote(&mut self, slot: Name, value: Name) {
        self.past.entry(slot).or_default().insert(value);
        if let Some(gone) = self.erased.get_mut(slot) {
            gone.remove(value);
        }
    }

    pub fn journal_cleared(&self, slot: &str, value: &str) -> bool {
        self.journal
            .iter()
            .any(|(&(k, v), h)| k == slot && v == value && !h.hand && h.notes.is_empty())
    }

    fn touch(&mut self, slot: Name, value: Option<Name>, removal: bool) {
        for c in self.runs.iter_mut().flat_map(|r| &mut r.changes) {
            if c.slot != slot {
                continue;
            }
            match (c.claim, value) {
                (Did::Wrote(_), _) if removal => c.removed_by_hand = true,
                (Did::Added(w), Some(v)) if removal && v != w => c.mixed = true,
                // Another entry of the same list: the undo leaves it, and
                // whether the rest reads as a list is open.
                (Did::Added(w) | Did::Removed(w), Some(v)) if v != w => c.unsure = true,
                _ => c.touched = true,
            }
        }
    }

    fn set(&mut self, slot: Name, value: Name) {
        let held = match self.slots.get(slot) {
            // A list refuses a single value.
            Some(Slot::Many(_)) => return,
            Some(Slot::One(v, held)) if *v == value => Held {
                hand: true,
                over: self.fresh.clone(),
                ..held.clone()
            },
            _ => Held::hand(&self.fresh),
        };
        self.journal.entry((slot, value)).or_default().hand = true;
        self.touch(slot, None, false);
        self.slots.insert(slot, Slot::One(value, held));
        self.wrote(slot, value);
    }

    /// A single value becomes the first entry of the list.
    fn add(&mut self, slot: Name, value: Name, by: Held) {
        if by.hand {
            self.journal.entry((slot, value)).or_default().hand = true;
        }
        let mut members = match self.slots.remove(slot) {
            Some(Slot::Many(m)) => m,
            Some(Slot::One(v, held)) => BTreeMap::from([(v, held)]),
            None => BTreeMap::new(),
        };
        let held = members.entry(value).or_default();
        held.hand |= by.hand;
        held.notes.extend(by.notes);
        held.over.extend(by.over);
        self.slots.insert(slot, Slot::Many(members));
        self.wrote(slot, value);
    }

    fn remove(&mut self, slot: Name, value: Name) -> bool {
        let Some(Slot::Many(m)) = self.slots.get_mut(slot) else {
            return false;
        };
        let was = m.remove(value).is_some();
        if m.is_empty() {
            self.slots.remove(slot);
        }
        was
    }

    fn erase(&mut self, slot: Name) {
        // The run stays even if it has no changes left to undo.
        for run in &mut self.runs {
            run.changes.retain(|change| change.slot != slot);
        }
        self.slots.remove(slot);
        self.taken.retain(|(k, _), _| *k != slot);
        if slot == CHOICE {
            self.contender = false;
        }
        self.journal.retain(|(k, _), _| *k != slot);
        let past = self.past.remove(slot).unwrap_or_default();
        self.erased.entry(slot).or_default().extend(past);
    }

    /// Forgetting a note retires what only notes that are gone or no longer
    /// current supplied.
    fn forget_note(&mut self, id: u32) {
        self.notes.remove(&id);
        self.fresh.remove(&id);
        self.twice.remove(&id);
        self.forgotten.insert(id);
        self.previews.retain(|old, new| *old != id && *new != id);
        for h in self.journal.values_mut() {
            h.notes.remove(&id);
        }
        let notes = self.notes.clone();
        let orphan = |held: &mut Held| {
            held.notes.remove(&id) && !held.hand && !held.notes.iter().any(|n| notes[n])
        };
        let mut hit = Vec::new();
        self.slots.retain(|k, slot| match slot {
            Slot::One(v, held) => {
                let gone = orphan(held);
                if gone {
                    hit.push((*k, *v));
                }
                !gone
            }
            Slot::Many(m) => {
                m.retain(|v, held| {
                    let gone = orphan(held);
                    if gone {
                        hit.push((*k, *v));
                    }
                    !gone
                });
                !m.is_empty()
            }
        });
        for c in self.runs.iter_mut().flat_map(|r| &mut r.changes) {
            // Open: a dream replaced a value, its note was forgotten, and
            // the dream is undone. The guide says both that the old value is
            // current again and that a value that is gone is skipped.
            for (k, v) in &hit {
                if *k == c.slot {
                    c.doubt(v);
                }
            }
            match &mut c.before {
                Some(Slot::One(_, held)) => {
                    if held.notes.remove(&id) && !held.hand && held.notes.is_empty() {
                        c.before = None;
                    }
                }
                Some(Slot::Many(m)) => {
                    m.retain(|_, h| !(h.notes.remove(&id) && !h.hand && h.notes.is_empty()));
                    if m.is_empty() {
                        c.before = None;
                    }
                }
                None => {}
            }
        }
    }

    /// The guide: a dream that reads a note older than somebody's correction
    /// leaves the correction as it is.
    fn outdated(&self, id: u32, slot: Name, value: Name, gone: bool) -> bool {
        let taken = || {
            !gone
                && self
                    .taken
                    .get(&(slot, value))
                    .is_some_and(|o| o.contains(&id))
        };
        match self.slots.get(slot) {
            Some(Slot::One(v, held)) => *v != value && held.over.contains(&id),
            Some(Slot::Many(m)) => match m.get(value) {
                Some(held) => gone && held.over.contains(&id),
                None => taken(),
            },
            None => taken(),
        }
    }

    fn claim(&mut self, id: u32, claim: Claim) -> Option<Change> {
        let (slot, value) = match claim {
            Claim::Value(v) => (ROLE, v),
            Claim::Entry(k, v) | Claim::Gone(k, v) => (k, v),
        };
        if self.outdated(id, slot, value, matches!(claim, Claim::Gone(..))) {
            return None;
        }
        let before = self.slots.get(slot).cloned();
        let did = match (claim, &before) {
            // A single value for a list is dropped.
            (Claim::Value(_), Some(Slot::Many(_))) => return None,
            (Claim::Value(_), Some(Slot::One(v, held))) if *v == value => {
                let mut held = held.clone();
                held.notes.insert(id);
                self.slots.insert(slot, Slot::One(v, held));
                Did::Confirmed
            }
            (Claim::Value(_), _) => {
                self.slots.insert(slot, Slot::One(value, Held::note(id)));
                self.wrote(slot, value);
                Did::Wrote(value)
            }
            (Claim::Entry(..), _) if !self.fits(slot, value) => return None,
            // An older note that says the value too makes no list of it.
            (Claim::Entry(..), Some(Slot::One(v, held)))
                if *v == value && held.over.contains(&id) =>
            {
                let mut held = held.clone();
                held.notes.insert(id);
                self.slots.insert(slot, Slot::One(v, held));
                Did::Confirmed
            }
            (Claim::Entry(..), _) => {
                let had = self.members(slot).contains(&value) || self.value(slot) == Some(value);
                self.add(slot, value, Held::note(id));
                if had {
                    Did::Confirmed
                } else {
                    Did::Added(value)
                }
            }
            (Claim::Gone(..), _) => {
                if !self.remove(slot, value) {
                    return None;
                }
                Did::Removed(value)
            }
        };
        if !matches!(did, Did::Removed(_)) {
            self.journal
                .entry((slot, value))
                .or_default()
                .notes
                .insert(id);
        }
        // The guide: the bank may not tell a later write of the same value
        // from a dream's confirm of it, and then the value stays.
        for c in self.runs.iter_mut().flat_map(|r| &mut r.changes) {
            if c.slot == slot && did == Did::Confirmed {
                c.doubt(value);
            }
        }
        Some(Change {
            slot,
            claim: did,
            before,
            touched: false,
            removed_by_hand: false,
            unsure: false,
            mixed: false,
        })
    }

    /// The states a slot may be in once this change is undone.
    fn undone(self, c: &Change) -> Vec<Model> {
        let mut out = Vec::new();
        let mut back = self.clone();
        let mut possible = !c.touched;
        match c.claim {
            // Nothing but the note behind it changed, so nothing does now.
            Did::Confirmed => {}
            Did::Wrote(_) if c.removed_by_hand && !self.slots.contains_key(c.slot) => {
                return vec![self];
            }
            Did::Wrote(v) => {
                possible &= c.unsure || back.value(c.slot) == Some(v);
                match &c.before {
                    Some(slot) => {
                        back.slots.insert(c.slot, slot.clone());
                    }
                    None => {
                        back.slots.remove(c.slot);
                    }
                }
            }
            Did::Added(v) => {
                let there = back.remove(c.slot, v);
                if let Some(Slot::One(w, _)) = c.before
                    && back.members(c.slot) == [w]
                {
                    let single = c.before.clone().unwrap();
                    if possible && (c.unsure || c.mixed) {
                        out.push(back.clone());
                    }
                    back.slots.insert(c.slot, single);
                    // Open: the entry was removed by hand before the undo.
                    // The other value stays, as a list or as it was.
                    if !there {
                        out.push(back.clone());
                    }
                }
            }
            Did::Removed(v) => match &c.before {
                Some(Slot::Many(m)) if m.contains_key(v) => {
                    // A single value written since keeps the slot.
                    if back.value(c.slot).is_none() {
                        back.add(c.slot, v, m[v].clone());
                    }
                }
                _ => {}
            },
        }
        if possible {
            out.push(back);
        }
        if c.touched || c.unsure || !possible {
            out.push(self);
        }
        out
    }

    /// An interrupted dream keeps its saved changes. An empty failure
    /// is passed over on the way to the newest remaining dream.
    fn undo(&self, partly: bool) -> Vec<Model> {
        let mut base = self.clone();
        let run = loop {
            let Some(run) = base.runs.pop() else {
                return vec![base];
            };
            if !run.failed || !run.changes.is_empty() {
                break run;
            }
        };
        // Each entry: the bank so far, and what is still to be undone.
        let mut states = vec![(base, Vec::new())];
        for c in run.changes.iter().rev() {
            let mut next = Vec::new();
            for (m, left) in states {
                if partly {
                    let mut left = left.clone();
                    left.insert(0, c.clone());
                    next.push((m.clone(), left));
                }
                next.extend(m.undone(c).into_iter().map(|m| (m, left.clone())));
            }
            states = next;
        }
        let mut out = Vec::new();
        for (m, left) in states {
            if partly {
                let mut open = m.clone();
                open.runs.push(Run {
                    failed: false,
                    changes: left.clone(),
                });
                out.push(open);
            }
            if left.is_empty() {
                out.push(m);
            }
        }
        out
    }

    /// Whether the step does something here. The generator and the
    /// shrinking keep to such steps.
    pub fn valid(&self, op: Op) -> bool {
        match op {
            Store(id) => !self.notes.contains_key(&id) && !self.forgotten.contains(&id),
            // Two notes with the text leave the correction without a target.
            Correct(id, new) => {
                self.notes.get(&id) == Some(&true)
                    && !self.twice.contains(&id)
                    && self.valid(Store(new))
            }
            ForgetNote(id) => self.notes.contains_key(&id),
            Set(k, _) => self.members(k).is_empty(),
            Remove(k, v) => self.members(k).contains(&v),
            Challenge => self.value(CHOICE) == Some("north") && !self.contender,
            Resolve(_) => self.contender,
            Merge => !self.merged,
            ForgetWorld => self.world.is_some(),
            RestoreWorld => self.retired.is_some(),
            Dream(id, _) => self.fresh.contains(&id),
            Undo => !self.runs.is_empty(),
            Legacy => self.value(OLD).is_some(),
            Forget(_) | ForgetEntity | Add(..) | SetOther(_) | World(_) | Save | Restart => true,
        }
    }

    /// Every state the bank may be in after the call was answered.
    pub fn after(&self, op: Op) -> Vec<Model> {
        let mut m = self.clone();
        if !matches!(op, Undo | Challenge) && !self.valid(op) {
            return vec![m];
        }
        match op {
            Store(id) => {
                m.notes.insert(id, true);
                m.fresh.insert(id);
            }
            Correct(id, new) => {
                m.notes.insert(id, false);
                m.previews.insert(id, new);
                return m.after(Store(new));
            }
            ForgetNote(id) => m.forget_note(id),
            Set(k, v) => m.set(k, v),
            Add(k, v) if !m.fits(k, v) => {}
            Add(k, v) => {
                m.touch(k, Some(v), false);
                m.add(k, v, Held::hand(&self.fresh));
            }
            Remove(k, v) => {
                // valid(op) above checked that the member is present.
                m.remove(k, v);
                m.touch(k, Some(v), true);
                m.taken.insert((k, v), m.fresh.clone());
            }
            Challenge => match self.value(CHOICE) {
                Some("north") => {
                    m.contender = true;
                    m.wrote(CHOICE, "south");
                }
                _ => m.set(CHOICE, "south"),
            },
            Resolve(accept) => {
                m.contender = false;
                if accept {
                    m.set(CHOICE, "south");
                }
            }
            Forget(k) => m.erase(k),
            ForgetEntity => {
                for k in [ROLE, LIST, CHOICE, OLD] {
                    m.erase(k);
                }
                // Open: whether forgetting an entity reaches the facts that
                // stand under a name merged into it.
                if m.merged && m.other.is_some() {
                    let kept = m.clone();
                    m.other = None;
                    return vec![m, kept];
                }
            }
            SetOther(v) => m.other = Some(v),
            Merge => m.merged = true,
            World(v) => {
                m.world = Some(v);
                m.retired = None;
            }
            ForgetWorld => m.retired = m.world.take(),
            RestoreWorld => m.world = m.retired.take(),
            Dream(id, claims) => {
                let changes = claims
                    .list()
                    .into_iter()
                    .filter_map(|c| m.claim(id, c))
                    .collect();
                m.runs.push(Run {
                    failed: false,
                    changes,
                });
                m.fresh.clear();
            }
            Undo => return m.undo(false),
            Save | Restart | Legacy => {}
        }
        vec![m]
    }

    /// After its note was forgotten beside a dream that had already read it:
    /// the dream writes nothing and is on record as a finished, empty run.
    pub fn overtaken(&self) -> Model {
        let mut m = self.clone();
        m.runs.push(Run {
            failed: false,
            changes: Vec::new(),
        });
        m
    }

    /// The states after a dream that was answered although a write of it was
    /// refused: that was the one that marks it as finished. Its claims are
    /// there and can still be undone.
    pub fn unmarked(&self, op: Op) -> Vec<Model> {
        let mut out = self.after(op);
        for mut m in out.clone() {
            if let Some(run) = m.runs.last_mut() {
                run.failed = true;
            }
            out.push(m);
        }
        out
    }

    /// The states after a call that failed is made once more.
    pub fn again(&self, op: Op) -> Vec<Model> {
        let mut out = self.after(op);
        // The shipped setting stores every note, a second copy too.
        if let Store(id) | Correct(_, id) = op {
            for mut m in out.clone() {
                if m.notes.contains_key(&id) {
                    m.twice.insert(id);
                    out.push(m);
                }
            }
        }
        out
    }

    /// Every state the bank may be in after the call failed: the old one, the
    /// new one, or between them where the guide says that a call goes in parts.
    pub fn between(&self, op: Op) -> Vec<Model> {
        let mut out = vec![self.clone()];
        if !matches!(op, Undo | Challenge) && !self.valid(op) {
            return out;
        }
        out.extend(self.after(op));
        match op {
            Undo => out.extend(self.undo(true)),
            // The guide: a failure of the storage is not rolled back.
            Correct(_, new) => out.extend(self.after(Store(new))),
            // A failed dream keeps the claims it had written.
            Dream(id, claims) => {
                let mut m = self.clone();
                // The unfinished pass has not acknowledged this note yet.
                m.runs.push(Run {
                    failed: true,
                    changes: Vec::new(),
                });
                out.push(m.clone());
                for c in claims.list() {
                    if let Some(change) = m.claim(id, c) {
                        m.runs.last_mut().unwrap().changes.push(change);
                    }
                    out.push(m.clone());
                }
            }
            _ => {}
        }
        out
    }
}

/// Fixed integer arithmetic, so a seed gives the same steps everywhere.
struct Dice(u64);
impl Dice {
    fn roll(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        (self.0 >> 33) as usize % n
    }
    fn of<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.roll(from.len())]
    }
}

/// A call that takes the write lock more than once, or not at all.
pub(super) fn long(op: Op) -> bool {
    matches!(op, Dream(..) | Undo | Merge)
}

fn choose(d: &mut Dice, m: &Model, id: u32) -> Op {
    let v = match d.roll(12) {
        0 => SCROLL,
        _ => d.of(&VALUES),
    };
    let k = d.of(&[ROLE, LIST, LIST]);
    let notes: Vec<u32> = m.notes.keys().copied().collect();
    let fresh: Vec<u32> = m.fresh.iter().copied().collect();
    let some = |d: &mut Dice, from: &[u32]| if from.is_empty() { 0 } else { d.of(from) };
    // What the last dream wrote is written again, forgotten or undone more
    // often than chance would have it.
    if let Some(c) = m.runs.last().and_then(|r| r.changes.last())
        && d.roll(5) == 0
    {
        return match d.roll(7) {
            0 | 1 if c.slot == ROLE => Set(ROLE, v),
            0 | 1 => Add(c.slot, v),
            2 => Forget(c.slot),
            3 => ForgetNote(some(d, &notes)),
            _ => Undo,
        };
    }
    match d.roll(40) {
        0..=4 => Store(id),
        5 | 6 => Correct(some(d, &notes), id),
        7..=9 => ForgetNote(some(d, &notes)),
        10..=12 => Set(ROLE, v),
        13 | 14 => Add(k, v),
        15 | 16 => {
            let has = m.members(k);
            Remove(k, if has.is_empty() { v } else { d.of(&has) })
        }
        17 | 18 if m.contender => Resolve(d.roll(2) == 1),
        17 | 18 if m.value(CHOICE) == Some("north") => Challenge,
        17 | 18 => Set(CHOICE, "north"),
        19 | 20 => Forget(d.of(&[ROLE, LIST, CHOICE])),
        21 => ForgetEntity,
        22 => SetOther(v),
        23 => Merge,
        24 => World(v),
        25 => ForgetWorld,
        26 => RestoreWorld,
        27..=32 => {
            let claims = match d.roll(8) {
                0..=2 => Claims::Value(v),
                3 | 4 => Claims::Entry(k, v),
                5 => Claims::Gone(k, v),
                _ => Claims::Both(v, d.of(&VALUES)),
            };
            Dream(some(d, &fresh), claims)
        }
        33..=36 => Undo,
        37 => Save,
        _ => Restart,
    }
}

/// Exercise #2809 in different orders. A direct call or the undo of a
/// second dream can take the last member. Reopen at a random boundary.
fn removals(d: &mut Dice) -> Vec<Step> {
    let mut values = VALUES;
    for i in 1..values.len() {
        values.swap(i, d.roll(i + 1));
    }
    let [old, new, extra, last] = values;
    let mut ops = vec![Set(ROLE, old), Store(1), Dream(1, Claims::Value(new))];
    if d.roll(2) == 0 {
        ops.extend([Add(LIST, extra), Remove(LIST, extra)]);
    }
    let mut take = vec![new];
    if d.roll(2) == 0 {
        ops.push(Add(ROLE, extra));
        take.push(extra);
    }
    ops.extend([Store(2), Dream(2, Claims::Entry(ROLE, last))]);
    if d.roll(2) == 0 {
        take.push(last);
    }
    while !take.is_empty() {
        ops.push(Remove(ROLE, take.swap_remove(d.roll(take.len()))));
    }
    ops.extend([Undo, Undo]);
    ops.insert(d.roll(ops.len()), Restart);
    ops.into_iter().map(plain).collect()
}

pub(super) fn generate(seed: u64, length: usize) -> Vec<Step> {
    let mut d = Dice(seed);
    // Keep the earlier recorded seeds reproducible.
    if seed >= 2_809_000 && seed.is_multiple_of(4) {
        return removals(&mut d);
    }
    let mut m = Model::default();
    let mut steps = Vec::new();
    let mut id = 0;
    while steps.len() < length {
        id += 2;
        let op = choose(&mut d, &m, id - 1);
        if !m.valid(op) {
            continue;
        }
        let mut step = plain(op);
        // Two steps of three go undisturbed, so faults meet a bank with
        // something in it.
        match d.roll(12) {
            0 => step.fault = Fault::Refused(1 + d.roll(12) as u32),
            1 | 2 => step.fault = Fault::Unanswered(1 + d.roll(4) as u32),
            3 => step.fault = Fault::Cancelled(1 + d.roll(24) as u32),
            _ => {}
        }
        if d.roll(6) == 0 {
            let other = choose(&mut d, &m, id);
            // Half of them aim at what the first call touches.
            let other = match (d.roll(2), op) {
                (0, Store(i) | Correct(_, i)) => ForgetNote(i),
                (0, Set(k, _) | Add(k, _) | Remove(k, _)) => Forget(k),
                _ => other,
            };
            let fits = m.valid(other) || m.after(op)[0].valid(other);
            // The daemon refuses a dream or an undo beside another one.
            let dreams = |op| matches!(op, Dream(..) | Undo);
            let fits = fits && !(dreams(op) && dreams(other));
            if fits && !matches!(other, Save | Restart | Legacy) {
                step.beside = Some(other);
            }
        }
        if matches!(op, Restart | Legacy) {
            step = plain(op);
        }
        step.then = d.of(&[Then::Repeat, Then::Repeat, Then::Save, Then::Restart]);
        if step.beside.is_some_and(long) || step.beside.is_some() && long(op) {
            // Which run a repeated undo names depends on how far both got.
            step.then = d.of(&[Then::Save, Then::Restart]);
        }
        m = m.after(op).remove(0);
        if let Some(other) = step.beside {
            m = m.after(other).remove(0);
        }
        steps.push(step);
    }
    steps.push(plain(Restart));
    steps
}
