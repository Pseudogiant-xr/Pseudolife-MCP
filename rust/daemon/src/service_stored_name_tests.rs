//! A fact, world fact or lesson whose row is stored under a name this
//! daemon does not compute (#2485): forgotten or replaced, it stays so after
//! a restart, and no other fact is touched. The rows are written by the
//! service, then given the other stored name, as a bank the Python daemon
//! wrote (or a build with other lowercase tables) holds them.

use super::*;
use crate::episodes::Caller;
use crate::fact_set::CortexWriteArgs;
use crate::set_members::{SetAddArgs, SetRemoveArgs};
use crate::stores::sources::Source;

/// "latency µs" with U+00B5 MICRO SIGN: Python stored it as [`GREEK_NAME`].
const MICRO: &str = "latency \u{b5}s";
/// "latency μs" with U+03BC GREEK SMALL LETTER MU: another fact, whose own
/// name is the one Python gave [`MICRO`].
const GREEK: &str = "latency \u{3bc}s";
const GREEK_NAME: &str = "latency-\u{3bc}s";
/// A name no fold of today gives anything here: a later build's.
const OTHER_NAME: &str = "latency-under-another-fold";
/// The control: stored under the name this daemon computes.
const ASCII: &str = "latency ascii";
const ASCII_NAME: &str = "latency-ascii";

/// The names the journeys run under: the case and what its rows are stored
/// as. The control comes first, so a failure under another name shows it
/// passed.
const CASES: [(&str, &str); 3] = [
    (ASCII, ASCII_NAME),
    (MICRO, GREEK_NAME),
    (MICRO, OTHER_NAME),
];

const TABLES: [&str; 3] = ["facts", "world_facts", "lessons"];

struct Bank {
    shadow: Shadow,
    ready: Arc<Ready>,
}

fn caller() -> Caller {
    Caller {
        header_session: None,
        transport_session: None,
    }
}

impl Bank {
    async fn open(dsn: &str, model: &std::path::Path) -> Bank {
        // A test that failed half-way may have left it set, and the
        // autosave waits while it is.
        crate::txn::set_commit_outcome_unknown_for_test(false);
        let shadow = Shadow::open_writer(dsn, model).await;
        let ready = shadow.service.ensure_init_inner().await.unwrap();
        Bank { shadow, ready }
    }

    async fn close(self) {
        drop(self.ready);
        self.shadow.close().await;
    }

    /// The stores as the next start reads them: whatever was not saved is
    /// gone, as after a crash.
    async fn restart(&self) {
        let db = self.ready.storage.client();
        let cortex = crate::stores::cortex::hydrate(db, crate::bank::DIM)
            .await
            .unwrap();
        let world = crate::stores::world::hydrate(db).await.unwrap();
        let lessons = crate::stores::lessons::hydrate(db).await.unwrap();
        self.ready.cortex.write(|s| *s = cortex);
        self.ready.world.write(|s| *s = world);
        self.ready.lessons.write(|s| *s = lessons);
    }

    /// Stores every row of `entity` under `name`, then restarts.
    async fn stored_as(&self, entity: &str, name: &str) {
        for table in TABLES {
            self.shadow
                .side
                .execute(
                    &format!("UPDATE {table} SET entity_norm = $2 WHERE entity = $1"),
                    &[&entity, &name],
                )
                .await
                .unwrap();
        }
        self.restart().await;
    }

    /// `(value, status)` of the entity's rows, sorted.
    async fn rows(&self, table: &str, entity: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .shadow
            .side
            .query(
                &format!("SELECT value, status FROM {table} WHERE entity = $1"),
                &[&entity],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        out.sort();
        out
    }

    /// The columns a copied row keeps, for an `INSERT ... SELECT`.
    async fn copied_columns(&self, table: &str) -> String {
        self.shadow
            .side
            .query_one(
                "SELECT string_agg(quote_ident(column_name), ', ') FROM \
                 information_schema.columns WHERE table_schema = 'public' \
                 AND table_name = $1 AND column_name NOT IN ('id', 'entity_norm', 'value')",
                &[&table],
            )
            .await
            .unwrap()
            .get(0)
    }

    async fn try_set(&self, entity: &str, value: &str) -> Result<Value, String> {
        let mut a = CortexWriteArgs::new(entity, "target", value);
        a.support = Some("user".into());
        a.source = Source::Hand;
        crate::fact_set::cortex_write(
            &self.shadow.service,
            &self.ready,
            &caller(),
            "fixture".into(),
            a,
        )
        .await
        .map_err(|e| format!("{e:?}"))
    }

    async fn set(&self, entity: &str, value: &str) {
        self.try_set(entity, value).await.unwrap();
    }

    fn value(&self, entity: &str) -> Option<String> {
        let snap = self.ready.cortex.snapshot();
        snap.lookup(entity, "target").map(|r| r.value.clone())
    }

    async fn try_add(&self, entity: &str, member: &str) -> Result<Value, String> {
        let mut a = SetAddArgs::new(entity, "uses", member);
        a.source = Source::Hand;
        crate::set_members::set_add(
            &self.shadow.service,
            &self.ready,
            &caller(),
            "fixture".into(),
            a,
        )
        .await
        .map_err(|e| format!("{e:?}"))
    }

    async fn add(&self, entity: &str, member: &str) {
        self.try_add(entity, member).await.unwrap();
    }

    async fn remove(&self, entity: &str, member: &str) -> Value {
        let a = SetRemoveArgs::new(entity, "uses", member);
        crate::set_members::set_remove(&self.shadow.service, &self.ready, a)
            .await
            .unwrap()
    }

    /// Whether a value of `entity` waits for a decision.
    fn undecided(&self, entity: &str) -> bool {
        let snap = self.ready.cortex.snapshot();
        let mut records = snap.records.iter();
        records.any(|r| r.entity == entity && r.status == "contested")
    }

    fn members(&self, entity: &str) -> Vec<String> {
        let snap = self.ready.cortex.snapshot();
        let mut out: Vec<String> = snap
            .members(entity, "uses")
            .iter()
            .map(|r| r.value.clone())
            .collect();
        out.sort();
        out
    }

    async fn try_world(&self, entity: &str, value: &str, now: f64) -> Result<(), String> {
        self.ready
            .world
            .write(|s| s.write_fact(entity, "speed", value, None, &world_write(now)));
        crate::world_tools::save_world(&self.shadow.service, &self.ready)
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn world(&self, entity: &str, value: &str, now: f64) {
        self.try_world(entity, value, now).await.unwrap();
    }

    fn world_current(&self, entity: &str) -> Vec<String> {
        let snap = self.ready.world.snapshot();
        snap.records
            .iter()
            .filter(|r| r.entity == entity && r.status == "current")
            .map(|r| r.value.clone())
            .collect()
    }

    async fn try_lesson(&self, task: &str, text: &str, now: f64) -> Result<(), String> {
        let w = crate::stores::lessons::LessonWrite {
            about: None,
            outcome: "success",
            polarity: "+",
            confidence: 0.6,
            origin: Some("agent"),
            provenance: &[],
            support: &[],
            now,
            hlc: Some(((now * 1000.0) as i64, 0)),
            valid_time: None,
            writer_id: None,
            session_id: None,
        };
        self.ready
            .lessons
            .write(|s| s.write_fact(task, "approach", text, None, &w));
        crate::forget_tools::save_lessons(&self.shadow.service, &self.ready)
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn lesson(&self, task: &str, text: &str, now: f64) {
        self.try_lesson(task, text, now).await.unwrap();
    }

    /// A lesson whose only source is the note `id`, as the dream records it.
    async fn lesson_from(&self, task: &str, text: &str, now: f64, id: i64) {
        self.lesson(task, text, now).await;
        let name = crate::stores::cortex::norm_key(task);
        self.shadow
            .exec(&format!(
                "UPDATE lessons SET provenance = '[\"entry:{id}\"]' WHERE entity = '{task}'; \
                 INSERT INTO store_decisions (store, entity_norm, attribute_norm, action, \
                 decided_by, reason, record, decided_at) VALUES ('lesson', '{name}', \
                 'approach', 'lineage', 'lesson_synthesis', 'verified_dependencies', \
                 '{{\"lesson\": \"{text}\", \"asserted_at\": {now:?}, \
                 \"source_entry_ids\": [{id}]}}', {now:?})"
            ))
            .await;
        self.restart().await;
    }

    /// The lineage row the dream writes with a lesson: the notes it was
    /// drawn from, under a stored `name`.
    async fn lineage(&self, name: &str, text: &str, now: f64, ids: &[i64]) {
        self.shadow
            .side
            .execute(
                "INSERT INTO store_decisions (store, entity_norm, attribute_norm, action, \
                 decided_by, reason, record, decided_at) VALUES ('lesson', $1, 'approach', \
                 'lineage', 'lesson_synthesis', 'verified_dependencies', $2, $3)",
                &[
                    &name,
                    &json!({"lesson": text, "asserted_at": now, "source_entry_ids": ids}),
                    &now,
                ],
            )
            .await
            .unwrap();
    }

    /// The audit row of a retired lesson, as a forget writes it: by note
    /// (`source_cascade`) or by name (`agent`), at a time.
    async fn retired_by(&self, task: &str, text: &str, now: f64, by: &str, at: f64) {
        let record = json!({"task": task, "aspect": "approach", "lesson": text,
                            "asserted_at": now});
        self.shadow
            .side
            .execute(
                "INSERT INTO store_decisions (store, entity_norm, attribute_norm, action, \
                 decided_by, record, decided_at) \
                 VALUES ('lesson', 'audited', 'approach', 'retire', $1, $2, $3)",
                &[&by, &record, &at],
            )
            .await
            .unwrap();
    }

    /// The notes and the time of each lineage row under a stored name.
    async fn lineage_under(&self, name: &str) -> Vec<(Value, f64)> {
        self.shadow
            .side
            .query(
                "SELECT record->'source_entry_ids', decided_at FROM store_decisions \
                 WHERE store = 'lesson' AND action = 'lineage' AND entity_norm = $1 ORDER BY id",
                &[&name],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect()
    }

    /// A lesson the dream of another version drew from the note `id`: its
    /// row and its lineage stand under `name`.
    async fn learned(&self, task: &str, name: &str, text: &str, now: f64, id: i64) {
        self.lesson(task, text, now).await;
        self.shadow
            .exec(&format!(
                "UPDATE lessons SET provenance = '[\"entry:{id}\"]' WHERE entity = '{task}'"
            ))
            .await;
        self.lineage(name, text, now, &[id]).await;
        self.stored_as(task, name).await;
    }

    /// The dream draws the lesson from the note `id`: its own write and its
    /// save, in one transaction, as `synthesize` makes them.
    async fn dream(&self, task: &str, text: &str, now: f64, id: i64) {
        let claim = crate::dream::stage_calls::LessonClaim {
            task: task.into(),
            aspect: "approach".into(),
            lesson: text.into(),
            about: None,
            polarity: "+".into(),
            outcome: "success".into(),
            confidence: 0.9,
        };
        let emb: Arc<[f32]> = vec![1.0_f32; crate::bank::DIM].into();
        let provenance = [format!("entry:{id}")];
        let mut staged = (*self.ready.lessons.snapshot()).clone();
        let store = &mut staged;
        crate::txn::run(self.ready.storage.client(), |c| async move {
            let w = crate::stores::lessons::LessonWrite {
                about: None,
                outcome: "success",
                polarity: "+",
                confidence: 0.9,
                origin: Some("agent"),
                provenance: &provenance,
                support: &[],
                now,
                hlc: Some(((now * 1000.0) as i64, 0)),
                valid_time: None,
                writer_id: None,
                session_id: None,
            };
            crate::dream::lessons::write_claim(c, store, &claim, &emb, w, now)
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
            let saved = crate::stores::lessons::sync_slot_rows_in(c, store).await?;
            store.mark_saved(&saved);
            Ok::<_, anyhow::Error>(())
        })
        .await
        .unwrap();
        self.ready.lessons.write(|s| *s = staged);
    }

    /// Forgets the note, and says whether the lesson is still served, now
    /// and after a restart, which must agree.
    async fn stands_without(&self, note: &str, task: &str) -> bool {
        self.forget_note(note).await.unwrap();
        crate::forget_tools::ensure_lessons_refreshed(&self.ready)
            .await
            .unwrap();
        let served = !self.lesson_current(task).is_empty();
        self.restart().await;
        assert_eq!(
            !self.lesson_current(task).is_empty(),
            served,
            "{task}: another answer after a restart"
        );
        served
    }

    /// Every value of the three tables, whatever its status and stored name.
    async fn values(&self) -> std::collections::BTreeSet<(String, String, String, String)> {
        let mut out = std::collections::BTreeSet::new();
        for table in TABLES {
            for r in self
                .shadow
                .side
                .query(
                    &format!("SELECT entity, attribute, value FROM {table}"),
                    &[],
                )
                .await
                .unwrap()
            {
                out.insert((table.into(), r.get(0), r.get(1), r.get(2)));
            }
        }
        out
    }

    /// No lesson and no decision is left, in the bank or in memory.
    async fn no_lessons(&self) {
        self.shadow
            .exec("DELETE FROM lessons; DELETE FROM store_decisions")
            .await;
        self.restart().await;
    }

    fn lesson_current(&self, task: &str) -> Vec<String> {
        let snap = self.ready.lessons.snapshot();
        snap.records
            .iter()
            .filter(|r| r.entity == task && r.status == "current")
            .map(|r| r.value.clone())
            .collect()
    }

    /// `memory_forget` at a scope's slot, as the tool runs it.
    async fn try_forget(&self, scope: &str, entity: &str) -> Result<Value, String> {
        let args = json!({"entity": entity});
        crate::forget_tools::forget(
            &self.shadow.service,
            &self.ready,
            scope,
            args.as_object().unwrap(),
        )
        .await
        .map_err(|e| format!("{e:?}"))
    }

    async fn forget(&self, scope: &str, entity: &str) -> Value {
        self.try_forget(scope, entity).await.unwrap()
    }

    /// `memory_graph_review(action="restore_slot")` at one slot.
    async fn restore(
        &self,
        store: crate::graph_review_tools::slots::Store,
        entity: &str,
        attribute: &str,
    ) -> Value {
        crate::graph_review_tools::slots::restore_for_test(
            &self.shadow.service,
            &self.ready,
            store,
            entity,
            attribute,
        )
        .await
        .unwrap()
    }

    /// `memory_forget(scope="memory", text=note)`.
    async fn forget_note(&self, note: &str) -> Result<Value, String> {
        let args = json!({"text": note});
        crate::forget_tools::forget(
            &self.shadow.service,
            &self.ready,
            "memory",
            args.as_object().unwrap(),
        )
        .await
        .map_err(|e| format!("{e:?}"))
    }

    /// A note in the bank and the resident copy; its id.
    async fn note(&self, text: &str, k: usize) -> i64 {
        let id = self.shadow.insert(text, k).await;
        crate::txn::set_commit_outcome_unknown_for_test(true);
        self.shadow.service.ensure_init_inner().await.unwrap();
        assert!(!crate::txn::commit_outcome_unknown());
        id
    }

    /// The entity's rows, every column but the id and the stored name, in a
    /// stable order: what must not change when a row only moves.
    async fn whole(&self, table: &str, entity: &str) -> Vec<Value> {
        self.shadow
            .side
            .query(
                &format!(
                    "SELECT to_jsonb(t) - 'id' - 'entity_norm' FROM {table} t \
                     WHERE entity = $1 ORDER BY value, status, asserted_at"
                ),
                &[&entity],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    }

    /// [`Bank::whole`] of the rows under the name this daemon computes.
    async fn whole_at_home(&self, table: &str, entity: &str) -> Vec<Value> {
        let name = crate::stores::cortex::norm_key(entity);
        self.shadow
            .side
            .query(
                &format!(
                    "SELECT to_jsonb(t) - 'id' - 'entity_norm' FROM {table} t \
                     WHERE entity = $1 AND entity_norm = $2 \
                     ORDER BY value, status, asserted_at"
                ),
                &[&entity, &name],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    }

    /// Copies every row of the table under `name`, unknown to the running
    /// store: what stayed when a version saved a fact beside rows it did
    /// not find. The next change through the store leaves them alone.
    async fn copy_rows(&self, table: &str, name: &str) {
        let columns = self.copied_columns(table).await;
        // Two entities may share the name's index: one name per entity.
        self.shadow
            .exec(&format!(
                "INSERT INTO {table} (entity_norm, value, {columns}) SELECT '{name}' || \
                 CASE WHEN entity = '{MICRO}' THEN '' ELSE '-' || entity_norm END, value, \
                 {columns} FROM {table}"
            ))
            .await;
    }

    /// The row an earlier version wrote under today's name beside a lesson's
    /// row it did not find. Under a name both compute there is one row.
    async fn written_beside(&self, task: &str) {
        let home = crate::stores::cortex::norm_key(task);
        let columns = self.copied_columns("lessons").await;
        self.shadow
            .exec(&format!(
                "INSERT INTO lessons (entity_norm, value, {columns}) SELECT '{home}', value, \
                 {columns} FROM lessons WHERE entity = '{task}' AND entity_norm <> '{home}'"
            ))
            .await;
    }

    /// A single value and a list member of [`MICRO`] with these rows
    /// ([`HISTORIES`]), each one record; "" is today's own name. "other ..."
    /// is another record of the same value, written when it was confirmed, and
    /// "spelled ..." is one with a capital in the name, its value in capitals.
    async fn history(&self, rows: &[(&str, &str, f64, f64)]) {
        self.set(MICRO, "value").await;
        self.add(MICRO, "alpha").await;
        let columns = self.copied_columns("facts").await;
        let home = crate::stores::cortex::norm_key(MICRO);
        self.shadow
            .exec("CREATE TABLE stored_name_model AS SELECT * FROM facts; DELETE FROM facts")
            .await;
        for &(name, end, at, confirmed) in rows {
            let name = if name.is_empty() { home.as_str() } else { name };
            let (end, asserted, value) = match end.split_once(' ') {
                Some(("other", end)) => (end, confirmed, "value"),
                Some(("spelled", end)) => (end, confirmed, "upper(value)"),
                _ => (end, 1000.0, "value"),
            };
            let (status, by) = match end {
                "note" => ("'retired'", "'forgotten source entry 7'"),
                "ended" => ("'retired'", "NULL"),
                "replaced" => ("'superseded'", "'another'"),
                "self" => ("'superseded'", "value"),
                "waiting" => ("'contested'", "NULL"),
                "removed" => (
                    "CASE kind WHEN 'member' THEN 'removed' ELSE 'superseded' END",
                    "CASE kind WHEN 'member' THEN NULL ELSE 'another' END",
                ),
                _ => ("'current'", "NULL"),
            };
            let entity = match value {
                "value" => "entity",
                _ => "upper(left(entity, 1)) || substr(entity, 2)",
            };
            self.shadow
                .exec(&format!(
                    "INSERT INTO facts (entity_norm, value, {columns}) SELECT 'model', value, \
                     {columns} FROM stored_name_model; UPDATE facts SET \
                     entity_norm = '{name}', entity = {entity}, value = {value}, status = {status}, \
                     superseded_by_value = {by}, superseded_at = NULLIF({at:?}, 0), \
                     last_confirmed = {confirmed:?}, asserted_at = {asserted:?} \
                     WHERE entity_norm = 'model'"
                ))
                .await;
        }
        self.shadow.exec("DROP TABLE stored_name_model").await;
    }

    /// Both are served, or neither is, and the table says the same to a graph
    /// name, also while the repair is not saved.
    async fn serves(&self, stands: bool, case: &str) {
        let members: &[&str] = if stands { &["alpha"] } else { &[] };
        assert_eq!(self.members(MICRO), members, "{case}");
        assert_eq!(self.value(MICRO).is_some(), stands, "{case}");
        assert!(!self.undecided(MICRO), "{case}: an open question");
        let home = crate::stores::cortex::norm_key(MICRO);
        for attribute in ["target", "uses"] {
            let mut found = false;
            for name in [home.as_str(), GREEK_NAME, OTHER_NAME] {
                found |= crate::stores::cortex::has_current_row(
                    self.ready.storage.client(),
                    MICRO,
                    attribute,
                    &format!("{name}-{attribute}"),
                )
                .await
                .unwrap();
            }
            assert_eq!(found, stands, "{case}: {attribute} in the table");
        }
    }

    /// The ids of the entity's rows.
    async fn ids(&self, table: &str, entity: &str) -> Vec<i64> {
        self.shadow
            .side
            .query(
                &format!("SELECT id FROM {table} WHERE entity = $1 ORDER BY id"),
                &[&entity],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    }

    /// How many rows the table holds under a stored name.
    async fn under(&self, table: &str, name: &str) -> i64 {
        self.shadow
            .side
            .query_one(
                &format!("SELECT count(*) FROM {table} WHERE entity_norm = $1"),
                &[&name],
            )
            .await
            .unwrap()
            .get(0)
    }

    async fn autosave(&self) {
        use crate::background::Duties;
        self.shadow.service.autosave().await.unwrap();
    }

    /// Nothing is waiting to be saved in any of the three stores.
    fn clean(&self) -> bool {
        self.ready.cortex.snapshot().dirty_slots.is_empty()
            && self.ready.world.snapshot().dirty_slots.is_empty()
            && self.ready.lessons.snapshot().dirty_slots.is_empty()
    }

    /// The row an earlier version left behind when it saved a change beside
    /// it: a copy of the entity's current `value` row holding `old`, still
    /// current, confirmed and asserted earlier, under `name`.
    async fn leave_behind(&self, table: &str, entity: &str, value: &str, old: &str, name: &str) {
        let columns = self.copied_columns(table).await;
        self.shadow
            .exec(&format!(
                "INSERT INTO {table} (entity_norm, value, {columns}) SELECT '{name}', '{old}', \
                 {columns} FROM {table} WHERE entity = '{entity}' AND value = '{value}' \
                 AND status IN ('current', 'contested') LIMIT 1; \
                 UPDATE {table} SET last_confirmed = last_confirmed - 100, \
                 asserted_at = asserted_at - 100 WHERE entity_norm = '{name}' \
                 AND entity = '{entity}' AND value = '{old}'"
            ))
            .await;
    }

    /// Makes every write to the table fail until [`Bank::accept`].
    async fn refuse(&self, table: &str) {
        self.shadow
            .exec(&format!(
                "CREATE FUNCTION stored_name_refusal() RETURNS trigger LANGUAGE plpgsql AS \
                 $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$; \
                 CREATE TRIGGER stored_name_refusal BEFORE INSERT OR DELETE ON {table} \
                 FOR EACH STATEMENT EXECUTE FUNCTION stored_name_refusal();"
            ))
            .await;
    }

    async fn accept(&self, table: &str) {
        self.shadow
            .exec(&format!(
                "DROP TRIGGER stored_name_refusal ON {table}; DROP FUNCTION stored_name_refusal();"
            ))
            .await;
    }
}

fn row(value: &str, status: &str) -> (String, String) {
    (value.into(), status.into())
}

/// Forget by name: the row is gone, and a restart does not bring the fact
/// back. A fact an earlier version already brought back is forgotten the
/// same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_forgotten_fact_stays_forgotten() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (entity, name) in CASES {
        bank.set(entity, "old").await;
        bank.set(entity, "older history follows").await;
        bank.stored_as(entity, name).await;
        assert!(bank.value(entity).is_some(), "{name}: loaded by its text");
        let out = bank.forget("fact", entity).await;
        assert_eq!(out["removed"], json!(2), "{name}: {out}");
        assert_eq!(bank.rows("facts", entity).await, vec![], "{name}");
        bank.restart().await;
        assert_eq!(bank.value(entity), None, "{name}: back after a restart");
        let out = bank.forget("fact", entity).await;
        assert_eq!(out["removed"], json!(0), "{name}: {out}");
    }
    bank.close().await;
}

/// Replace: one current row, the old value once as history, however often
/// the daemon restarts and saves something else afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_replaced_fact_keeps_one_current_row() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (entity, name) in CASES {
        bank.set(entity, "old").await;
        bank.stored_as(entity, name).await;
        bank.set(entity, "new").await;
        for value in ["one", "two"] {
            bank.restart().await;
            assert_eq!(bank.value(entity).as_deref(), Some("new"), "{name}");
            bank.set("unrelated", value).await;
            assert_eq!(
                bank.rows("facts", entity).await,
                vec![row("new", "current"), row("old", "superseded")],
                "{name}"
            );
        }
        bank.forget("fact", entity).await;
    }
    bank.close().await;
}

/// A list: a removed member stays out, an added one joins once, and later
/// writes to the list and to other facts still save.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_changed_list_stays_changed() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (entity, name) in CASES {
        bank.add(entity, "alpha").await;
        bank.add(entity, "beta").await;
        bank.stored_as(entity, name).await;
        let out = bank.remove(entity, "alpha").await;
        assert_eq!(out["action"], json!("member_removed"), "{name}: {out}");
        bank.add(entity, "gamma").await;
        bank.restart().await;
        assert_eq!(bank.members(entity), ["beta", "gamma"], "{name}");
        bank.add(entity, "delta").await;
        bank.set("unrelated", name).await;
        bank.restart().await;
        assert_eq!(bank.members(entity), ["beta", "delta", "gamma"], "{name}");
        assert_eq!(bank.value("unrelated").as_deref(), Some(name));
        bank.forget("fact", entity).await;
    }
    bank.close().await;
}

/// The pair: "latency µs" stored under the name "latency μs" has today.
/// Writing, replacing or forgetting either leaves the other as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_two_facts_meeting_in_one_stored_name_stay_apart() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for gone in [MICRO, GREEK] {
        bank.set(MICRO, "older").await;
        bank.set(MICRO, "micro").await;
        bank.stored_as(MICRO, GREEK_NAME).await;
        bank.set(GREEK, "greek").await;
        let micro = vec![row("micro", "current"), row("older", "superseded")];
        assert_eq!(bank.rows("facts", MICRO).await, micro);
        bank.restart().await;
        assert_eq!(bank.value(MICRO).as_deref(), Some("micro"));
        assert_eq!(bank.value(GREEK).as_deref(), Some("greek"));
        bank.set(GREEK, "greek 2").await;
        assert_eq!(bank.rows("facts", MICRO).await, micro);
        let out = bank.forget("fact", gone).await;
        assert!(out["removed"].as_i64() >= Some(1), "{out}");
        bank.restart().await;
        let kept = if gone == MICRO { GREEK } else { MICRO };
        assert_eq!(bank.value(gone), None);
        assert!(bank.value(kept).is_some(), "forgetting {gone} took {kept}");
        assert_eq!(bank.rows("facts", gone).await, vec![]);
        bank.forget("fact", kept).await;
    }
    // Both under the one stored name at once, as the unique index allows
    // when only one is current: forgetting the first leaves the second.
    bank.set(MICRO, "micro").await;
    bank.set(GREEK, "greek").await;
    bank.shadow
        .exec("UPDATE facts SET status = 'superseded' WHERE value = 'micro'")
        .await;
    bank.stored_as(MICRO, GREEK_NAME).await;
    let out = bank.forget("fact", MICRO).await;
    assert_eq!(out["removed"], json!(1), "{out}");
    assert_eq!(bank.rows("facts", MICRO).await, vec![]);
    assert_eq!(
        bank.rows("facts", GREEK).await,
        vec![row("greek", "current")]
    );
    bank.close().await;
}

/// Forgetting the note a fact came from retires exactly that fact's row,
/// also when another fact's row is stored under the same name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_forgetting_the_note_retires_exactly_its_row() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (k, (entity, name)) in CASES.into_iter().enumerate() {
        let id = bank.note("the note", k + 1).await;
        bank.set(entity, "from the note").await;
        bank.shadow
            .exec(&format!(
                "UPDATE facts SET provenance = '[\"entry:{id}\"]' WHERE value = 'from the note'; \
                 INSERT INTO facts (entity, attribute, entity_norm, attribute_norm, value, \
                 status, confidence, asserted_at, last_confirmed, superseded_at) VALUES \
                 ('{GREEK}', 'target', '{name}', 'target', 'another fact', 'superseded', 1, 1, \
                 1, 2)"
            ))
            .await;
        bank.stored_as(entity, name).await;
        let out = bank.forget_note("the note").await.unwrap();
        assert_eq!(out["deleted_count"], json!(1), "{name}: {out}");
        assert_eq!(out["facts_retired_count"], json!(1), "{name}: {out}");
        let retired = vec![row("from the note", "retired")];
        assert_eq!(bank.rows("facts", entity).await, retired, "{name}");
        assert_eq!(
            bank.rows("facts", GREEK).await,
            vec![row("another fact", "superseded")],
            "{name}"
        );
        // The next save, and the next start, keep it retired.
        bank.set("unrelated", name).await;
        assert_eq!(bank.rows("facts", entity).await, retired, "{name}");
        bank.restart().await;
        assert_eq!(bank.value(entity), None, "{name}");
        bank.forget("fact", entity).await;
        bank.forget("fact", GREEK).await;
    }
    bank.close().await;
}

/// World facts and lessons retire on a forget: no current row is left, one
/// history row is, and a replace leaves one current row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_world_facts_and_lessons_stay_forgotten_and_replaced() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (entity, name) in CASES {
        bank.world(entity, "1", 1000.0).await;
        bank.lesson(entity, "measure", 1000.0).await;
        bank.stored_as(entity, name).await;
        bank.world(entity, "2", 2000.0).await;
        bank.lesson(entity, "measure twice", 2000.0).await;
        bank.restart().await;
        assert_eq!(bank.world_current(entity), ["2"], "{name}");
        assert_eq!(bank.lesson_current(entity), ["measure twice"], "{name}");
        assert_eq!(
            bank.rows("world_facts", entity).await,
            vec![row("1", "superseded"), row("2", "current")],
            "{name}"
        );
        assert_eq!(
            bank.rows("lessons", entity).await,
            vec![
                row("measure", "superseded"),
                row("measure twice", "current")
            ],
            "{name}"
        );
        bank.stored_as(entity, name).await;
        for scope in ["world", "lesson"] {
            let out = bank.forget(scope, entity).await;
            assert_eq!(out["removed"], json!(1), "{name} {scope}: {out}");
        }
        bank.restart().await;
        assert!(bank.world_current(entity).is_empty(), "{name}");
        assert!(bank.lesson_current(entity).is_empty(), "{name}");
        assert_eq!(
            bank.rows("world_facts", entity).await,
            vec![row("1", "superseded"), row("2", "retired")],
            "{name}"
        );
        assert_eq!(
            bank.rows("lessons", entity).await,
            vec![
                row("measure", "superseded"),
                row("measure twice", "retired")
            ],
            "{name}"
        );
        bank.shadow
            .exec("DELETE FROM world_facts; DELETE FROM lessons")
            .await;
        bank.restart().await;
    }
    // The pair, in both stores.
    bank.world(MICRO, "micro", 1000.0).await;
    bank.lesson(MICRO, "micro", 1000.0).await;
    bank.stored_as(MICRO, GREEK_NAME).await;
    bank.world(GREEK, "greek", 2000.0).await;
    bank.lesson(GREEK, "greek", 2000.0).await;
    bank.restart().await;
    assert_eq!(bank.world_current(MICRO), ["micro"]);
    assert_eq!(bank.world_current(GREEK), ["greek"]);
    assert_eq!(bank.lesson_current(MICRO), ["micro"]);
    assert_eq!(bank.lesson_current(GREEK), ["greek"]);
    bank.close().await;
}

/// Forgetting the note a lesson was drawn from retires the lesson in the
/// running daemon too, not only in the database.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_forgetting_the_note_retires_the_served_lesson() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (k, (entity, name)) in CASES.into_iter().enumerate() {
        let id = bank.note("the lesson's note", k + 1).await;
        bank.lesson(entity, "measure", 1000.0).await;
        bank.shadow
            .exec(&format!(
                "UPDATE lessons SET provenance = '[\"entry:{id}\"]'; \
                 INSERT INTO store_decisions (store, entity_norm, attribute_norm, action, \
                 decided_by, reason, record, decided_at) VALUES ('lesson', '{name}', \
                 'approach', 'lineage', 'lesson_synthesis', 'verified_dependencies', \
                 '{{\"lesson\": \"measure\", \"asserted_at\": 1000.0, \
                 \"source_entry_ids\": [{id}]}}', 1000)"
            ))
            .await;
        bank.stored_as(entity, name).await;
        bank.forget_note("the lesson's note").await.unwrap();
        crate::forget_tools::ensure_lessons_refreshed(&bank.ready)
            .await
            .unwrap();
        assert!(bank.lesson_current(entity).is_empty(), "{name}: served on");
        bank.lesson("unrelated", name, 3000.0).await;
        bank.restart().await;
        assert!(bank.lesson_current(entity).is_empty(), "{name}: came back");
        bank.shadow
            .exec("DELETE FROM lessons; DELETE FROM store_decisions")
            .await;
        bank.restart().await;
    }
    bank.close().await;
}

/// A bank an earlier version already left with both rows, live at once under
/// two names, of every kind: a single value, a contested value, a list
/// member, a world fact, a lesson, and beside them the pair meeting in one
/// stored name. It starts with only the newer served, the autosave puts the
/// rows right without a call, the older values stay as history, and other
/// facts, world facts and lessons save before and after.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_bank_holding_leftovers_repairs_itself() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for repaired_first in [true, false] {
        bank.set(MICRO, "new").await;
        let mut a = CortexWriteArgs::new(MICRO, "target", "contender");
        a.support = Some("agent".into());
        a.force_contend = true;
        crate::fact_set::cortex_write(
            &bank.shadow.service,
            &bank.ready,
            &caller(),
            "fixture".into(),
            a,
        )
        .await
        .unwrap();
        bank.add(MICRO, "alpha").await;
        bank.world(MICRO, "2", 2000.0).await;
        bank.lesson(MICRO, "measure twice", 2000.0).await;
        for (table, value, old) in [
            ("facts", "new", "old"),
            ("facts", "contender", "old contender"),
            ("facts", "alpha", "ALPHA"),
            ("world_facts", "2", "1"),
            ("lessons", "measure twice", "measure"),
        ] {
            bank.leave_behind(table, MICRO, value, old, OTHER_NAME)
                .await;
        }
        // What only the leftover member knows of its backing.
        bank.shadow
            .exec(
                "UPDATE facts SET support = '[\"action\"]', provenance = '[\"seen-before\"]' \
                 WHERE value = 'ALPHA'",
            )
            .await;
        // The pair, one of its rows under the other's name.
        let pair = "jitter \u{b5}s";
        bank.set(pair, "micro").await;
        bank.world(pair, "micro", 1000.0).await;
        bank.lesson(pair, "micro", 1000.0).await;
        bank.stored_as(pair, "jitter-\u{3bc}s").await;

        assert_eq!(bank.value(MICRO).as_deref(), Some("new"));
        assert_eq!(bank.members(MICRO), ["alpha"]);
        assert_eq!(bank.world_current(MICRO), ["2"]);
        assert_eq!(bank.lesson_current(MICRO), ["measure twice"]);
        {
            let snap = bank.ready.cortex.snapshot();
            let alpha = snap.members(MICRO, "uses")[0];
            assert!(alpha.support.iter().any(|t| t == "action"), "{alpha:?}");
            assert!(alpha.provenance.iter().any(|t| t == "seen-before"));
        }
        if repaired_first {
            bank.autosave().await;
            assert!(bank.clean());
        }
        bank.set("unrelated", "fact").await;
        bank.world("unrelated", "world", 3000.0).await;
        bank.lesson("unrelated", "lesson", 3000.0).await;
        bank.set("jitter \u{3bc}s", "greek").await;
        bank.world("jitter \u{3bc}s", "greek", 3000.0).await;
        bank.lesson("jitter \u{3bc}s", "greek", 3000.0).await;
        bank.restart().await;
        assert!(bank.clean(), "a repaired bank starts clean");
        for table in TABLES {
            assert_eq!(bank.under(table, OTHER_NAME).await, 0, "{table}");
        }
        assert_eq!(
            bank.rows("facts", MICRO).await,
            vec![
                row("alpha", "current"),
                row("contender", "contested"),
                row("new", "current"),
                row("old", "superseded"),
                row("old contender", "superseded"),
            ]
        );
        assert_eq!(
            bank.rows("world_facts", MICRO).await,
            vec![row("1", "superseded"), row("2", "current")]
        );
        assert_eq!(
            bank.rows("lessons", MICRO).await,
            vec![
                row("measure", "superseded"),
                row("measure twice", "current")
            ]
        );
        assert_eq!(bank.value("unrelated").as_deref(), Some("fact"));
        assert_eq!(bank.world_current("unrelated"), ["world"]);
        assert_eq!(bank.lesson_current("unrelated"), ["lesson"]);
        for (entity, value) in [(pair, "micro"), ("jitter \u{3bc}s", "greek")] {
            assert_eq!(bank.value(entity).as_deref(), Some(value));
            assert_eq!(bank.world_current(entity), [value]);
            assert_eq!(bank.lesson_current(entity), [value]);
        }
        bank.shadow
            .exec("DELETE FROM facts; DELETE FROM world_facts; DELETE FROM lessons")
            .await;
        bank.restart().await;
    }
    bank.close().await;
}

/// Forgetting the note of a lesson whose older version is still stored as
/// current beside it: the older one is history by then, so a stop straight
/// after the forget does not bring it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_forgetting_the_newer_lesson_does_not_revive_the_older() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let id = bank.note("the newer lesson's note", 1).await;
    bank.lesson(MICRO, "measure twice", 2000.0).await;
    let name = crate::stores::cortex::norm_key(MICRO);
    bank.shadow
        .exec(&format!(
            "UPDATE lessons SET provenance = '[\"entry:{id}\"]'; \
             INSERT INTO store_decisions (store, entity_norm, attribute_norm, action, \
             decided_by, reason, record, decided_at) VALUES ('lesson', '{name}', \
             'approach', 'lineage', 'lesson_synthesis', 'verified_dependencies', \
             '{{\"lesson\": \"measure twice\", \"asserted_at\": 2000.0, \
             \"source_entry_ids\": [{id}]}}', 2000)"
        ))
        .await;
    bank.leave_behind("lessons", MICRO, "measure twice", "measure", OTHER_NAME)
        .await;
    bank.restart().await;
    assert_eq!(bank.lesson_current(MICRO), ["measure twice"]);
    bank.forget_note("the newer lesson's note").await.unwrap();
    assert!(bank.lesson_current(MICRO).is_empty());
    bank.restart().await;
    assert!(
        bank.lesson_current(MICRO).is_empty(),
        "the older lesson is current again"
    );
    assert_eq!(
        bank.rows("lessons", MICRO).await,
        vec![
            row("measure", "superseded"),
            row("measure twice", "retired")
        ]
    );
    bank.shadow.exec("DELETE FROM store_decisions").await;
    bank.close().await;
}

/// What an earlier version left: it wrote a changed fact again under today's
/// name and did not find the old rows. Those are copies, so the later state
/// stands after the update without a call: a removed member stays removed, one
/// added again stays, a retired world fact and lesson stay retired, and a
/// replaced value is in the history once, also when it was given again later. A
/// fact forgotten by name left no copy to tell by: it is there until it is
/// forgotten once more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_leftover_copy_does_not_undo_the_later_change() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let gone = "gone \u{b5}s";
    for (repaired_first, value) in [(true, "new"), (false, "new"), (true, "old"), (false, "old")] {
        bank.set(MICRO, "old").await;
        bank.set(gone, "forgotten").await;
        for member in ["alpha", "beta", "gamma"] {
            bank.add(MICRO, member).await;
        }
        bank.world(MICRO, "1", 1000.0).await;
        bank.lesson(MICRO, "measure", 1000.0).await;
        for table in TABLES {
            bank.copy_rows(table, OTHER_NAME).await;
        }
        bank.set(MICRO, "new").await;
        if value == "old" {
            bank.set(MICRO, value).await;
        }
        bank.remove(MICRO, "alpha").await;
        bank.remove(MICRO, "beta").await;
        bank.add(MICRO, "beta").await;
        for (scope, entity) in [("world", MICRO), ("lesson", MICRO), ("fact", gone)] {
            bank.forget(scope, entity).await;
        }
        let mut later = Vec::new();
        for table in TABLES {
            later.push(bank.whole_at_home(table, MICRO).await);
        }
        // Each start of that version read the old rows again and saved them
        // as one more copy in the history.
        let home = crate::stores::cortex::norm_key(MICRO);
        let columns = bank.copied_columns("facts").await;
        bank.shadow
            .exec(&format!(
                "INSERT INTO facts (entity_norm, value, {columns}) SELECT entity_norm, value, \
                 {columns} FROM facts, generate_series(1, 2) WHERE entity_norm = '{home}' \
                 AND status = 'superseded'"
            ))
            .await;

        bank.restart().await;
        assert_eq!(bank.value(MICRO).as_deref(), Some(value));
        assert_eq!(bank.members(MICRO), ["beta", "gamma"]);
        assert!(bank.world_current(MICRO).is_empty());
        assert!(bank.lesson_current(MICRO).is_empty());
        assert_eq!(bank.value(gone).as_deref(), Some("forgotten"));
        if repaired_first {
            bank.autosave().await;
            assert!(bank.clean());
        }
        bank.forget("fact", gone).await;
        bank.world("unrelated", "world", 3000.0).await;
        bank.lesson("unrelated", "lesson", 3000.0).await;
        bank.restart().await;
        assert!(bank.clean());
        assert_eq!(bank.rows("facts", gone).await, vec![]);
        for (i, table) in TABLES.into_iter().enumerate() {
            assert_eq!(bank.under(table, OTHER_NAME).await, 0, "{table}");
            assert_eq!(bank.whole(table, MICRO).await, later[i], "{table}");
        }
        bank.shadow
            .exec("DELETE FROM facts; DELETE FROM world_facts; DELETE FROM lessons")
            .await;
        bank.restart().await;
    }
    bank.close().await;
}

/// The other way round: a bank taken back to the version with the other
/// fold, changed there and updated again holds the later state under the
/// other name, and that state stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_later_change_under_the_other_name_stands() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    bank.set(MICRO, "old").await;
    bank.add(MICRO, "alpha").await;
    bank.add(MICRO, "beta").await;
    bank.world(MICRO, "1", 1000.0).await;
    bank.lesson(MICRO, "measure", 1000.0).await;
    for table in TABLES {
        bank.copy_rows(table, OTHER_NAME).await;
    }
    bank.shadow
        .exec(&format!(
            "UPDATE facts SET status = 'removed', superseded_at = last_confirmed + 50 \
             WHERE entity_norm = '{OTHER_NAME}' AND value = 'alpha'; \
             UPDATE facts SET status = 'superseded', superseded_at = last_confirmed + 50, \
             superseded_by_value = 'new' WHERE entity_norm = '{OTHER_NAME}' AND value = 'old'; \
             UPDATE world_facts SET status = 'retired', superseded_at = 1050 \
             WHERE entity_norm = '{OTHER_NAME}'; \
             UPDATE lessons SET status = 'retired', superseded_at = 1050 \
             WHERE entity_norm = '{OTHER_NAME}'"
        ))
        .await;
    bank.leave_behind("facts", MICRO, "old", "new", OTHER_NAME)
        .await;
    bank.shadow
        .exec(
            "UPDATE facts SET last_confirmed = last_confirmed + 200, \
             asserted_at = asserted_at + 200 WHERE value = 'new'",
        )
        .await;
    bank.restart().await;
    assert_eq!(bank.value(MICRO).as_deref(), Some("new"));
    assert_eq!(bank.members(MICRO), ["beta"]);
    assert!(bank.world_current(MICRO).is_empty());
    assert!(bank.lesson_current(MICRO).is_empty());
    bank.autosave().await;
    bank.restart().await;
    assert!(bank.clean());
    assert_eq!(
        bank.rows("facts", MICRO).await,
        vec![
            row("alpha", "removed"),
            row("beta", "current"),
            row("new", "current"),
            row("old", "superseded"),
        ]
    );
    for (table, value) in [("world_facts", "1"), ("lessons", "measure")] {
        assert_eq!(
            bank.rows(table, MICRO).await,
            vec![row(value, "retired")],
            "{table}"
        );
    }
    bank.close().await;
}

/// Two facts another fold kept apart that this one gives one name: both
/// survive the load and the save, the older as history.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_two_facts_joined_by_the_fold_both_survive() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    // One text under its own name, the other as a fold that kept capitals
    // apart would have stored it.
    let (lower, upper) = ("latency joined", "Latency Joined");
    bank.set(upper, "one").await;
    bank.world(upper, "one", 1000.0).await;
    bank.lesson(upper, "one", 1000.0).await;
    for table in TABLES {
        bank.shadow
            .exec(&format!(
                "UPDATE {table} SET entity_norm = 'Latency-Joined', asserted_at = 1000, \
                 last_confirmed = 1000"
            ))
            .await;
        let columns = bank.copied_columns(table).await;
        let rest = columns.replace("entity, ", "");
        assert_ne!(rest, columns);
        bank.shadow
            .exec(&format!(
                "INSERT INTO {table} (entity_norm, entity, value, {rest}) SELECT \
                 'latency-joined', '{lower}', 'two', {rest} FROM {table}; \
                 UPDATE {table} SET last_confirmed = 2000 WHERE value = 'two'"
            ))
            .await;
    }
    bank.restart().await;
    bank.autosave().await;
    bank.restart().await;
    assert!(bank.clean());
    for table in TABLES {
        assert_eq!(
            bank.rows(table, lower).await,
            vec![row("two", "current")],
            "{table}"
        );
        assert_eq!(
            bank.rows(table, upper).await,
            vec![row("one", "superseded")],
            "{table}"
        );
    }
    bank.close().await;
}

/// A bank without leftovers has nothing written at start: every row keeps
/// its id, also one stored under another name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_start_writes_nothing_without_leftovers() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for entity in [ASCII, MICRO] {
        bank.set(entity, "old").await;
        bank.set(entity, "new").await;
        bank.add(entity, "alpha").await;
        bank.add(entity, "beta").await;
        bank.remove(entity, "beta").await;
        bank.world(entity, "1", 1000.0).await;
        bank.world(entity, "2", 2000.0).await;
        bank.lesson(entity, "measure", 1000.0).await;
    }
    bank.stored_as(MICRO, GREEK_NAME).await;
    let ids = async || {
        let mut out: Vec<(i64, String)> = Vec::new();
        for table in TABLES {
            for r in bank
                .shadow
                .side
                .query(
                    &format!("SELECT id, entity_norm FROM {table} ORDER BY id"),
                    &[],
                )
                .await
                .unwrap()
            {
                out.push((r.get(0), r.get(1)));
            }
        }
        out
    };
    let before = ids().await;
    assert_eq!(before.len(), 14);
    bank.restart().await;
    assert!(bank.clean());
    bank.autosave().await;
    assert_eq!(ids().await, before);
    bank.close().await;
}

/// The move of the pair's other fact is part of the save: refused by the
/// database it leaves both as they were, and the next save makes it. The
/// fact that only moves keeps every column but its stored name, its history
/// included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_refused_move_leaves_both_facts() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    bank.set(MICRO, "older").await;
    bank.set(MICRO, "micro").await;
    bank.world(MICRO, "older", 1000.0).await;
    bank.world(MICRO, "micro", 2000.0).await;
    bank.lesson(MICRO, "older", 1000.0).await;
    bank.lesson(MICRO, "micro", 2000.0).await;
    // A graph node its name no longer resolves to, as after an alias moved:
    // a rewrite would look the node up again.
    bank.shadow
        .exec(
            "INSERT INTO entities (canonical, display, created_at) \
             VALUES ('stored-name-node', 'Stored name node', 1); \
             UPDATE facts SET entity_id = (SELECT id FROM entities \
             WHERE canonical = 'stored-name-node'); \
             UPDATE lessons SET entity_id = (SELECT id FROM entities \
             WHERE canonical = 'stored-name-node')",
        )
        .await;
    bank.stored_as(MICRO, GREEK_NAME).await;
    let mut before = Vec::new();
    let mut ids = Vec::new();
    for table in TABLES {
        before.push(bank.whole(table, MICRO).await);
        ids.push(bank.ids(table, MICRO).await);
        assert_eq!(before.last().unwrap().len(), 2, "{table}");
    }
    // Refused at the last step, after the deletes and the inserts.
    for table in TABLES {
        bank.shadow
            .exec(&format!(
                "ALTER TABLE {table} ADD CONSTRAINT stored_name_test_refusal \
                 CHECK (value <> 'greek')"
            ))
            .await;
    }
    bank.try_set(GREEK, "greek").await.unwrap_err();
    bank.try_world(GREEK, "greek", 3000.0).await.unwrap_err();
    bank.try_lesson(GREEK, "greek", 3000.0).await.unwrap_err();
    for (i, table) in TABLES.into_iter().enumerate() {
        assert_eq!(bank.whole(table, MICRO).await, before[i], "{table}");
        assert_eq!(bank.under(table, GREEK_NAME).await, 2, "{table}");
        bank.shadow
            .exec(&format!(
                "ALTER TABLE {table} DROP CONSTRAINT stored_name_test_refusal"
            ))
            .await;
    }
    bank.autosave().await;
    bank.restart().await;
    assert!(bank.clean());
    for (i, table) in TABLES.into_iter().enumerate() {
        assert_eq!(bank.whole(table, MICRO).await, before[i], "{table}");
        assert_eq!(
            bank.ids(table, MICRO).await,
            ids[i],
            "{table}: moved in place"
        );
        assert_eq!(bank.under(table, GREEK_NAME).await, 1, "{table}");
    }
    bank.shadow
        .exec(
            "UPDATE facts SET entity_id = NULL; UPDATE lessons SET entity_id = NULL; \
             DELETE FROM entities WHERE canonical = 'stored-name-node'",
        )
        .await;
    assert_eq!(bank.value(MICRO).as_deref(), Some("micro"));
    assert_eq!(bank.value(GREEK).as_deref(), Some("greek"));
    assert_eq!(bank.world_current(GREEK), ["greek"]);
    assert_eq!(bank.lesson_current(GREEK), ["greek"]);
    bank.close().await;
}

/// A copy of a store saved and published for one slot (a dream's lesson
/// batch, a curation) still knows the rows of the others: the pair's other
/// lesson survives a write to the name its row is stored under.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_published_copy_keeps_the_rows_of_other_slots() {
    use crate::graph_review_tools::slots::{Staged, Store};
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    bank.lesson(MICRO, "older", 1000.0).await;
    bank.lesson(MICRO, "micro", 2000.0).await;
    bank.lesson("unrelated", "first", 1000.0).await;
    bank.world(MICRO, "micro", 1000.0).await;
    bank.world("unrelated", "first", 1000.0).await;
    bank.stored_as(MICRO, GREEK_NAME).await;
    let micro = bank.whole("lessons", MICRO).await;
    for (store, attribute) in [(Store::Lesson, "approach"), (Store::World, "speed")] {
        let mut staged = Staged::of(&bank.ready, store);
        assert_eq!(staged.retire("unrelated", attribute, 3000.0).len(), 1);
        {
            let staged = &mut staged;
            crate::txn::run(bank.ready.storage.client(), |c| async move {
                staged.sync_in(c).await.map(|_| ())
            })
            .await
            .unwrap();
        }
        staged.publish(&bank.ready);
    }
    assert!(bank.clean());
    bank.lesson(GREEK, "greek", 4000.0).await;
    bank.world(GREEK, "greek", 4000.0).await;
    // The published copy also knows the rows it wrote.
    bank.lesson("unrelated", "second", 5000.0).await;
    bank.restart().await;
    assert_eq!(bank.whole("lessons", MICRO).await, micro);
    assert_eq!(bank.lesson_current(MICRO), ["micro"]);
    assert_eq!(bank.lesson_current(GREEK), ["greek"]);
    assert_eq!(bank.world_current(MICRO), ["micro"]);
    assert_eq!(bank.world_current(GREEK), ["greek"]);
    assert_eq!(
        bank.rows("lessons", "unrelated").await,
        vec![row("first", "retired"), row("second", "current")]
    );
    bank.close().await;
}

/// A curation saves two copies in one transaction, the survivor rewritten
/// and then the loser retired, and publishes the second: it knows the rows
/// the first save wrote, so the survivor saves again afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_curation_publishes_the_rows_of_both_its_saves() {
    use crate::graph_review_tools::slots::{Staged, Store};
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (entity, name) in CASES {
        bank.lesson(entity, "keep", 1000.0).await;
        bank.lesson("loser", "fold", 1000.0).await;
        bank.world(entity, "keep", 1000.0).await;
        bank.world("loser", "fold", 1000.0).await;
        bank.stored_as(entity, name).await;
        for (store, attribute) in [(Store::Lesson, "approach"), (Store::World, "speed")] {
            let mut first = Staged::of(&bank.ready, store);
            first.mark_dirty(&crate::stores::cortex::slot_key(entity, attribute));
            let mut second = first.clone();
            assert_eq!(second.retire("loser", attribute, 2000.0).len(), 1);
            {
                let (first, second) = (&mut first, &mut second);
                let loser = crate::stores::cortex::slot_key("loser", attribute);
                crate::txn::run(bank.ready.storage.client(), |c| async move {
                    second.sync_over(first, &loser, c).await
                })
                .await
                .unwrap();
            }
            second.publish(&bank.ready);
        }
        assert!(bank.clean());
        bank.lesson(entity, "keep better", 3000.0).await;
        bank.world(entity, "keep better", 3000.0).await;
        bank.restart().await;
        for table in ["lessons", "world_facts"] {
            assert_eq!(
                bank.rows(table, entity).await,
                vec![row("keep", "superseded"), row("keep better", "current")],
                "{name} {table}"
            );
            assert_eq!(
                bank.rows(table, "loser").await,
                vec![row("fold", "retired")],
                "{name} {table}"
            );
        }
        bank.shadow
            .exec("DELETE FROM world_facts; DELETE FROM lessons")
            .await;
        bank.restart().await;
    }
    bank.close().await;
}

/// A save that fails at its COMMIT has inserted rows whose fate the store
/// cannot see: it remembers them beside the old ones, for the retry. One
/// refused before that was rolled back for certain and leaves nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_failed_commit_leaves_its_rows_known() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    bank.set(MICRO, "old").await;
    bank.world(MICRO, "1", 1000.0).await;
    bank.lesson(MICRO, "measure", 1000.0).await;
    bank.stored_as(MICRO, GREEK_NAME).await;
    let target = crate::stores::cortex::slot_key(MICRO, "target");
    crate::txn::set_commit_outcome_unknown_for_test(false);
    bank.shadow
        .exec(
            "ALTER TABLE facts ADD CONSTRAINT stored_name_test_refusal \
             CHECK (value <> 'refused')",
        )
        .await;
    bank.try_set(MICRO, "refused").await.unwrap_err();
    assert_eq!(bank.ready.cortex.snapshot().rows.of([&target]).len(), 1);
    bank.shadow
        .exec("ALTER TABLE facts DROP CONSTRAINT stored_name_test_refusal")
        .await;
    bank.restart().await;
    for table in TABLES {
        crate::txn::set_commit_outcome_unknown_for_test(false);
        bank.shadow
            .exec(&format!(
                "CREATE FUNCTION stored_name_refuse_commit() RETURNS trigger LANGUAGE \
                 plpgsql AS $$ BEGIN RAISE EXCEPTION 'refused at commit'; END $$; \
                 CREATE CONSTRAINT TRIGGER stored_name_refuse_commit AFTER INSERT ON {table} \
                 DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
                 EXECUTE FUNCTION stored_name_refuse_commit();"
            ))
            .await;
        let (attribute, failed) = match table {
            "facts" => ("target", bank.try_set(MICRO, "new").await.map(|_| ())),
            "world_facts" => ("speed", bank.try_world(MICRO, "2", 2000.0).await),
            _ => (
                "approach",
                bank.try_lesson(MICRO, "measure twice", 2000.0).await,
            ),
        };
        failed.unwrap_err();
        bank.shadow
            .exec(&format!(
                "DROP TRIGGER stored_name_refuse_commit ON {table}; \
                 DROP FUNCTION stored_name_refuse_commit();"
            ))
            .await;
        // The one stored row, and the two inserted ones.
        let slot = crate::stores::cortex::slot_key(MICRO, attribute);
        let known = match table {
            "facts" => bank.ready.cortex.snapshot().rows.of([&slot]).len(),
            "world_facts" => bank.ready.world.snapshot().rows.of([&slot]).len(),
            _ => bank.ready.lessons.snapshot().rows.of([&slot]).len(),
        };
        assert_eq!(known, 3, "{table}");
    }
    crate::txn::set_commit_outcome_unknown_for_test(false);
    bank.autosave().await;
    bank.restart().await;
    assert!(bank.clean());
    assert_eq!(
        bank.rows("facts", MICRO).await,
        vec![row("new", "current"), row("old", "superseded")]
    );
    assert_eq!(bank.world_current(MICRO), ["2"]);
    assert_eq!(bank.lesson_current(MICRO), ["measure twice"]);
    bank.close().await;
}

/// A forget whose save the database refuses answers an error, and the next
/// save finishes it: the fact does not come back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_the_next_save_finishes_a_failed_forget() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (entity, name) in CASES {
        bank.set(entity, "old").await;
        bank.world(entity, "1", 1000.0).await;
        bank.lesson(entity, "measure", 1000.0).await;
        bank.stored_as(entity, name).await;
        for (scope, table) in [
            ("fact", "facts"),
            ("world", "world_facts"),
            ("lesson", "lessons"),
        ] {
            bank.refuse(table).await;
            let failed = bank.try_forget(scope, entity).await;
            bank.accept(table).await;
            failed.expect_err("a forget the database refuses is an error");
            assert_eq!(bank.under(table, name).await, 1, "{name} {scope}");
        }
        bank.set("unrelated", name).await;
        bank.autosave().await;
        bank.restart().await;
        assert_eq!(bank.rows("facts", entity).await, vec![], "{name}");
        assert_eq!(
            bank.rows("world_facts", entity).await,
            vec![row("1", "retired")],
            "{name}"
        );
        assert_eq!(
            bank.rows("lessons", entity).await,
            vec![row("measure", "retired")],
            "{name}"
        );
        bank.shadow
            .exec("DELETE FROM world_facts; DELETE FROM lessons")
            .await;
        bank.restart().await;
    }
    bank.close().await;
}

/// A save whose COMMIT landed with its reply lost, then saved again before
/// the bank is read again (a dream pass goes on writing): the rows of the
/// first save are replaced, not met as strangers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_save_after_a_lost_reply_replaces_its_rows() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (entity, name) in CASES {
        bank.set(entity, "old").await;
        bank.stored_as(entity, name).await;
        // The first save as the store sees it when the reply is lost: the
        // rows it inserted are in the bank, and the save reported a failure.
        let before = bank.ready.cortex.snapshot();
        let slot = before.lookup(entity, "target").unwrap().key().clone();
        let mut inserted = Vec::new();
        crate::stores::cortex_sync::sync_slots(
            bank.ready.storage.client(),
            &before,
            [slot.clone()].into(),
            &mut inserted,
        )
        .await
        .unwrap();
        drop(before);
        assert_eq!(inserted.len(), 1);
        crate::txn::set_commit_outcome_unknown_for_test(true);
        bank.ready.cortex.write(|s| {
            s.dirty_slots.insert(slot.clone());
            s.rows.unanswered(&inserted);
        });
        crate::txn::set_commit_outcome_unknown_for_test(false);
        bank.set(entity, "new").await;
        assert_eq!(
            bank.rows("facts", entity).await,
            vec![row("new", "current"), row("old", "superseded")],
            "{name}"
        );
        bank.forget("fact", entity).await;
    }
    bank.close().await;
}

/// A row this daemon never loaded holds the name a value is about to take:
/// the save fails and deletes nothing, and the next call has read the bank
/// again, so the write then lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_row_never_loaded_is_not_deleted() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    crate::txn::set_commit_outcome_unknown_for_test(false);
    let bank = Bank::open(&dsn, &model).await;
    bank.shadow
        .exec(&format!(
            "INSERT INTO facts (entity, attribute, entity_norm, attribute_norm, value, status, \
             confidence, asserted_at, last_confirmed) VALUES ('{MICRO}', 'target', \
             '{GREEK_NAME}', 'target', 'unseen', 'current', 1, 1, 1)"
        ))
        .await;
    let e = bank.try_set(GREEK, "greek").await.unwrap_err();
    assert!(e.contains("none this daemon loaded or wrote"), "{e}");
    assert_eq!(
        bank.rows("facts", MICRO).await,
        vec![row("unseen", "current")]
    );
    assert!(crate::txn::commit_outcome_unknown());
    bank.shadow.service.ensure_init_inner().await.unwrap();
    assert!(!crate::txn::commit_outcome_unknown());
    // The refusal does not repeat: an unrelated fact saves, and so does the
    // refused one.
    bank.set("unrelated", "saved").await;
    assert!(bank.clean());
    bank.set(GREEK, "greek").await;
    assert!(bank.clean() && !crate::txn::commit_outcome_unknown());
    bank.restart().await;
    assert_eq!(bank.value("unrelated").as_deref(), Some("saved"));
    assert_eq!(bank.value(MICRO).as_deref(), Some("unseen"));
    assert_eq!(bank.value(GREEK).as_deref(), Some("greek"));
    bank.close().await;
}

/// A save whose caller was cancelled after its COMMIT landed recorded none
/// of the rows it wrote. A forget already waiting for the write lock then
/// runs before the bank is read again: it must not answer that the fact is
/// gone while those rows are there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_forget_never_misses_rows_it_does_not_know() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (entity, name) in CASES {
        bank.set(entity, "old").await;
        bank.world(entity, "1", 1000.0).await;
        bank.lesson(entity, "measure", 1000.0).await;
        bank.stored_as(entity, name).await;
        let db = bank.ready.storage.client();
        for (scope, table) in [
            ("fact", "facts"),
            ("world", "world_facts"),
            ("lesson", "lessons"),
        ] {
            // The cancelled save: committed, nothing recorded.
            match scope {
                "fact" => {
                    let snap = bank.ready.cortex.snapshot();
                    let slot = crate::stores::cortex::slot_key(entity, "target");
                    crate::stores::cortex_sync::sync_slots(
                        db,
                        &snap,
                        [slot].into(),
                        &mut Vec::new(),
                    )
                    .await
                    .unwrap();
                }
                "world" => {
                    let mut copy = (*bank.ready.world.snapshot()).clone();
                    copy.dirty_slots
                        .insert(crate::stores::cortex::slot_key(entity, "speed"));
                    crate::stores::world::sync_slot_rows(db, &copy, &mut Vec::new())
                        .await
                        .unwrap();
                }
                _ => {
                    let mut copy = (*bank.ready.lessons.snapshot()).clone();
                    copy.dirty_slots
                        .insert(crate::stores::cortex::slot_key(entity, "approach"));
                    crate::stores::lessons::sync_slot_rows(db, &copy, &mut Vec::new())
                        .await
                        .unwrap();
                }
            }
            let written = bank.ids(table, entity).await;
            assert_eq!(written.len(), 1, "{name} {scope}");
            bank.try_forget(scope, entity)
                .await
                .expect_err("rows it does not know are in the bank");
            assert_eq!(bank.ids(table, entity).await, written, "{name} {scope}");
            // The next call reads the bank again first, and then it works.
            assert!(crate::txn::commit_outcome_unknown(), "{name} {scope}");
            bank.shadow.service.ensure_init_inner().await.unwrap();
            let out = bank.forget(scope, entity).await;
            assert_eq!(out["removed"], json!(1), "{name} {scope}: {out}");
        }
        bank.restart().await;
        assert_eq!(bank.value(entity), None, "{name}");
        assert!(bank.world_current(entity).is_empty(), "{name}");
        assert!(bank.lesson_current(entity).is_empty(), "{name}");
        bank.shadow
            .exec("DELETE FROM world_facts; DELETE FROM lessons")
            .await;
        bank.restart().await;
    }
    bank.close().await;
}

/// Several facts in a ring or a row, each stored under the next one's name:
/// writing one moves the others, whatever the order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_facts_that_hold_each_others_names_all_move() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let facts = ["ring one", "ring two", "ring three", "ring four"];
    for closed in [true, false] {
        for fact in facts {
            bank.set(fact, fact).await;
        }
        // Out of every name first: the test's own renames meet the indexes.
        bank.shadow
            .exec("UPDATE facts SET entity_norm = 'parked ' || id")
            .await;
        for (i, fact) in facts.iter().enumerate() {
            let next = match facts.get(i + 1) {
                Some(next) => crate::stores::cortex::norm_key(next),
                None if closed => crate::stores::cortex::norm_key(facts[0]),
                None => "nobody".to_string(),
            };
            bank.shadow
                .side
                .execute(
                    "UPDATE facts SET entity_norm = $2 WHERE entity = $1",
                    &[fact, &next],
                )
                .await
                .unwrap();
        }
        bank.restart().await;
        assert!(bank.clean());
        bank.set(facts[3], "changed").await;
        bank.restart().await;
        assert!(bank.clean());
        for fact in &facts[..3] {
            assert_eq!(bank.value(fact).as_deref(), Some(*fact), "closed {closed}");
        }
        assert_eq!(bank.value(facts[3]).as_deref(), Some("changed"));
        for fact in facts {
            bank.forget("fact", fact).await;
        }
        assert_eq!(bank.under("facts", "nobody").await, 0);
    }
    bank.close().await;
}

/// A forget saves only the slots it touches first. When the row in the way
/// of one belongs to a slot that is itself waiting to be saved, everything
/// waiting is saved instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_partial_save_takes_a_waiting_neighbour_along() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    bank.set(GREEK, "greek").await;
    let greek = crate::stores::cortex::slot_key(GREEK, "target");
    bank.shadow
        .exec("UPDATE facts SET entity_norm = 'parked'")
        .await;
    bank.set(MICRO, "new").await;
    bank.leave_behind("facts", MICRO, "new", "old", GREEK_NAME)
        .await;
    bank.restart().await;
    // The leftover makes the micro sign's slot wait; the Greek one joins it.
    let micro = crate::stores::cortex::slot_key(MICRO, "target");
    bank.ready
        .cortex
        .write(|s| s.dirty_slots.insert(greek.clone()));
    let waiting = bank.ready.cortex.snapshot().dirty_slots.clone();
    assert_eq!(waiting, [greek.clone(), micro].into());
    crate::fact_set::save_slots(&bank.ready, Some(&[greek].into()))
        .await
        .unwrap();
    assert!(bank.clean());
    bank.restart().await;
    assert!(bank.clean());
    assert_eq!(bank.value(GREEK).as_deref(), Some("greek"));
    assert_eq!(
        bank.rows("facts", MICRO).await,
        vec![row("new", "current"), row("old", "superseded")]
    );
    bank.close().await;
}

/// The same when both copies come from one save: the earlier version read
/// the leftover back, the user forgot the lesson again and then restored it,
/// so a retired and a current copy were written together.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_restore_stands_among_copies_of_one_save() {
    use crate::graph_review_tools::slots::Store;
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    bank.world(MICRO, "1", 1000.0).await;
    bank.lesson(MICRO, "measure", 1000.0).await;
    for table in ["world_facts", "lessons"] {
        bank.copy_rows(table, OTHER_NAME).await;
    }
    bank.forget("world", MICRO).await;
    bank.forget("lesson", MICRO).await;
    // The retired copy the second forget left beside the restored one.
    let home = crate::stores::cortex::norm_key(MICRO);
    for (store, table, attribute) in [
        (Store::World, "world_facts", "speed"),
        (Store::Lesson, "lessons", "approach"),
    ] {
        let columns = bank.copied_columns(table).await;
        let retired = format!("retired {table}");
        bank.shadow
            .exec(&format!(
                "INSERT INTO {table} (entity_norm, value, {columns}) SELECT '{retired}', value, \
                 {columns} FROM {table} WHERE entity_norm = '{home}'"
            ))
            .await;
        let out = bank.restore(store, MICRO, attribute).await;
        assert_eq!(out["restored"], json!(1), "{out}");
        bank.shadow
            .exec(&format!(
                "UPDATE {table} SET entity_norm = '{home}' WHERE entity_norm = '{retired}'"
            ))
            .await;
    }
    bank.restart().await;
    assert_eq!(bank.world_current(MICRO), ["1"]);
    assert_eq!(bank.lesson_current(MICRO), ["measure"]);
    bank.autosave().await;
    bank.restart().await;
    assert!(bank.clean());
    for (table, value) in [("world_facts", "1"), ("lessons", "measure")] {
        assert_eq!(
            bank.rows(table, MICRO).await,
            vec![row(value, "current")],
            "{table}"
        );
    }
    bank.shadow.exec("DELETE FROM store_decisions").await;
    bank.close().await;
}

/// A restore gives a retired world fact or lesson back without a time of its
/// own on the row. The row an earlier version left behind may say it was
/// retired after that record was last confirmed: the restore was later, so
/// the record stays current. Retired once more, it stays retired.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_leftover_does_not_undo_a_restore() {
    use crate::graph_review_tools::slots::Store;
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for retired_again in [false, true] {
        bank.world(MICRO, "1", 1000.0).await;
        bank.lesson(MICRO, "measure", 1000.0).await;
        bank.forget("world", MICRO).await;
        bank.forget("lesson", MICRO).await;
        // Retired under the other name; that version then wrote the
        // restored copy beside it.
        for table in ["world_facts", "lessons"] {
            bank.copy_rows(table, OTHER_NAME).await;
        }
        for (store, attribute) in [(Store::World, "speed"), (Store::Lesson, "approach")] {
            let out = bank.restore(store, MICRO, attribute).await;
            assert_eq!(out["restored"], json!(1), "{out}");
        }
        if retired_again {
            bank.forget("world", MICRO).await;
            bank.forget("lesson", MICRO).await;
        }
        bank.restart().await;
        let (status, served) = match retired_again {
            true => ("retired", 0),
            false => ("current", 1),
        };
        assert_eq!(bank.world_current(MICRO).len(), served);
        assert_eq!(bank.lesson_current(MICRO).len(), served);
        bank.autosave().await;
        bank.restart().await;
        assert!(bank.clean());
        assert_eq!(
            bank.rows("world_facts", MICRO).await,
            vec![row("1", status)]
        );
        assert_eq!(
            bank.rows("lessons", MICRO).await,
            vec![row("measure", status)]
        );
        bank.shadow
            .exec("DELETE FROM world_facts; DELETE FROM lessons; DELETE FROM store_decisions")
            .await;
        bank.restart().await;
    }
    bank.close().await;
}

/// A lesson retired because its note was forgotten, then restored by an
/// earlier version, which left the retired row under the other name. Until
/// the start's repair is written, that row is still in the table. Forgetting
/// another lesson's note then retires that other lesson only, though both
/// lessons have the same text and time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_forgotten_note_retires_no_restored_lesson() {
    use crate::graph_review_tools::slots::Store;
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let first = bank.note("the restored lesson's note", 1).await;
    let second = bank.note("the other lesson's note", 2).await;
    bank.lesson_from(MICRO, "measure", 1000.0, first).await;
    bank.forget_note("the restored lesson's note")
        .await
        .unwrap();
    assert!(bank.lesson_current(MICRO).is_empty());
    bank.copy_rows("lessons", OTHER_NAME).await;
    let out = bank.restore(Store::Lesson, MICRO, "approach").await;
    assert_eq!(out["restored"], json!(1), "{out}");
    bank.lesson_from(ASCII, "measure", 1000.0, second).await;
    bank.restart().await;
    let both = vec![row("measure", "current"), row("measure", "retired")];
    assert_eq!(bank.lesson_current(MICRO), ["measure"]);
    assert_eq!(bank.lesson_current(ASCII), ["measure"]);
    bank.forget_note("the other lesson's note").await.unwrap();
    // The repair had not been written when the forget chose.
    assert_eq!(bank.rows("lessons", MICRO).await, both);
    assert!(bank.lesson_current(ASCII).is_empty(), "served on");
    assert_eq!(
        bank.lesson_current(MICRO),
        ["measure"],
        "the restore undone"
    );
    bank.autosave().await;
    bank.restart().await;
    assert!(bank.clean());
    for (task, status) in [(MICRO, "current"), (ASCII, "retired")] {
        assert_eq!(
            bank.rows("lessons", task).await,
            vec![row("measure", status)],
            "{task}"
        );
    }
    bank.shadow.exec("DELETE FROM store_decisions").await;
    bank.close().await;
}

/// A lesson whose note was forgotten, that the user restored and a new note
/// confirmed after a restart, stays when another lesson's note is forgotten.
/// 0.32.0 wrote its retired row once more under today's name with that
/// confirmation, and the forget then hid the lesson until the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_restored_lesson_stays_when_another_note_is_forgotten() {
    use crate::graph_review_tools::slots::Store;
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let other = "the other lesson";
    for (k, (task, name)) in CASES.into_iter().enumerate() {
        let notes = ["its first note", "its new note", "the other's note"];
        let notes = notes.map(|n| format!("{n} {k}"));
        let first = bank.note(&notes[0], 3 * k + 1).await;
        let others = bank.note(&notes[2], 3 * k + 2).await;
        bank.learned(task, name, "measure", 1000.0, first).await;
        let home = crate::stores::cortex::norm_key(other);
        bank.learned(other, &home, "wait", 1000.0, others).await;
        assert!(!bank.stands_without(&notes[0], task).await, "{name}");
        let out = bank.restore(Store::Lesson, task, "approach").await;
        assert_eq!(out["restored"], json!(1), "{name}: {out}");
        bank.restart().await;
        let new = bank.note(&notes[1], 3 * k + 3).await;
        bank.dream(task, "measure", 3000.0, new).await;
        assert!(
            bank.stands_without(&notes[2], task).await,
            "{name}: hidden by another lesson's note"
        );
        assert!(bank.lesson_current(other).is_empty(), "{name}: served on");
        assert!(!bank.stands_without(&notes[1], task).await, "{name}");
        bank.no_lessons().await;
    }
    bank.close().await;
}

/// A lesson is still retired with its only note once a save has given its row
/// today's name: a change to the lesson, the repair of a bank holding a copy
/// of the row, or another lesson that needs the name it is stored under.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_renamed_lesson_still_goes_with_its_note() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let mut k = 0;
    for (task, name) in CASES {
        for renamed_by in ["a change", "the repair", "another lesson"] {
            k += 1;
            let case = format!("{name}, {renamed_by}");
            let note = format!("the note of case {k}");
            let id = bank.note(&note, k).await;
            bank.learned(task, name, "measure", 1000.0, id).await;
            match renamed_by {
                "a change" => bank.lesson(task, "measure", 2000.0).await,
                "the repair" => {
                    bank.written_beside(task).await;
                    bank.restart().await;
                    bank.autosave().await;
                }
                _ => bank.lesson(GREEK, "another", 2000.0).await,
            }
            assert_eq!(bank.lesson_current(task), ["measure"], "{case}");
            if (name, renamed_by) != (OTHER_NAME, "another lesson") {
                let home = crate::stores::cortex::norm_key(task);
                assert_eq!(bank.under("lessons", &home).await, 1, "{case}");
            }
            assert!(!bank.stands_without(&note, task).await, "{case}: served on");
            bank.no_lessons().await;
        }
    }
    bank.close().await;
}

/// A lesson that a second note confirmed stays while either note is there,
/// and goes with the last: the dream confirming it in the save that renames
/// its row, and a bank where an earlier version did so, which recorded no
/// lineage for the second note.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_confirmed_lesson_stays_until_both_notes_are_forgotten() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let mut k = 0;
    for (task, name) in CASES {
        for confirmed_earlier in [false, true] {
            for first_goes_first in [true, false] {
                k += 2;
                let case = format!("{name}, {confirmed_earlier}, {first_goes_first}");
                let notes = [
                    format!("the first note {k}"),
                    format!("the second note {k}"),
                ];
                let first = bank.note(&notes[0], k).await;
                let second = bank.note(&notes[1], k + 1).await;
                bank.learned(task, name, "measure", 1000.0, first).await;
                if confirmed_earlier {
                    let home = crate::stores::cortex::norm_key(task);
                    bank.written_beside(task).await;
                    bank.shadow
                        .exec(&format!(
                            "UPDATE lessons SET last_confirmed = 2000, provenance = \
                             '[\"entry:{first}\", \"entry:{second}\"]' \
                             WHERE entity_norm = '{home}'"
                        ))
                        .await;
                    if home == name {
                        // Under a name both compute, that version did record it.
                        bank.lineage(name, "measure", 1000.0, &[second]).await;
                    }
                    bank.restart().await;
                    bank.autosave().await;
                } else {
                    bank.dream(task, "measure", 2000.0, second).await;
                }
                assert_eq!(
                    bank.rows("lessons", task).await,
                    vec![row("measure", "current")],
                    "{case}"
                );
                let (one, other) = match first_goes_first {
                    true => (&notes[0], &notes[1]),
                    false => (&notes[1], &notes[0]),
                };
                assert!(
                    bank.stands_without(one, task).await,
                    "{case}: retired though a note still supports it"
                );
                assert!(!bank.stands_without(other, task).await, "{case}: served on");
                bank.no_lessons().await;
            }
        }
    }
    bank.close().await;
}

/// An earlier version wrote a confirmed lesson beside its old row. A forget of
/// the first note retired the old row there and rightly left the lesson, which
/// a second note supports. The update leaves it too, while that note is in the
/// bank as the forget counts it, superseded or not. A lesson forgotten by name
/// or replaced stays so, whatever note still names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_the_repair_keeps_a_lesson_another_note_supports() {
    const BY_NOTE: &str = "status = 'retired', superseded_by_value = 'source_forgotten'";
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let home = crate::stores::cortex::norm_key(MICRO);
    const BY_NAME: &str = "status = 'retired', superseded_by_value = NULL";
    const REPLACED: &str = "status = 'superseded', superseded_by_value = 'another'";
    for (k, (old_row, audited, beside, second_note, stands)) in [
        (BY_NOTE, "source_cascade", None, "there", "current"),
        (BY_NOTE, "source_cascade", None, "superseded", "current"),
        (BY_NOTE, "source_cascade", None, "gone", "retired"),
        (BY_NAME, "agent", None, "there", "retired"),
        // The mark of an earlier forget by note, which a restore left there.
        (BY_NOTE, "agent", None, "there", "retired"),
        (REPLACED, "", None, "there", "superseded"),
        // Forgotten by name or replaced first, back at that version's next
        // start, confirmed, and then its first note forgotten.
        (BY_NOTE, "source_cascade", Some(BY_NAME), "there", "retired"),
        (
            BY_NOTE,
            "source_cascade",
            Some(REPLACED),
            "there",
            "retired",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let case = format!("{old_row} by {audited}, {beside:?}, second note {second_note}");
        bank.retired_by(MICRO, "measure", 1000.0, "source_cascade", 1500.0)
            .await;
        bank.retired_by(MICRO, "measure", 1000.0, audited, 3000.0)
            .await;
        let first = bank.note("the first note", 2 * k + 1).await;
        let second = bank.note("the second note", 2 * k + 2).await;
        bank.learned(MICRO, GREEK_NAME, "measure", 1000.0, first)
            .await;
        bank.written_beside(MICRO).await;
        bank.shadow
            .exec(&format!(
                "UPDATE lessons SET last_confirmed = 2000, provenance = \
                 '[\"entry:{first}\", \"entry:{second}\"]' WHERE entity_norm = '{home}'; \
                 UPDATE lessons SET {old_row}, superseded_at = 3000 \
                 WHERE entity_norm = '{GREEK_NAME}'"
            ))
            .await;
        if let Some(ended) = beside {
            let columns = bank.copied_columns("lessons").await;
            bank.shadow
                .exec(&format!(
                    "INSERT INTO lessons (entity_norm, value, {columns}) SELECT 'beside', value, \
                     {columns} FROM lessons WHERE entity_norm = '{home}'; \
                     UPDATE lessons SET {ended}, superseded_at = 1500, last_confirmed = 1000, \
                     entity_norm = '{home}' WHERE entity_norm = 'beside'"
                ))
                .await;
        }
        bank.forget_note("the first note").await.unwrap();
        match second_note {
            "gone" => drop(bank.forget_note("the second note").await.unwrap()),
            "superseded" => {
                bank.shadow
                    .exec(&format!(
                        "UPDATE entries SET superseded_at = 2500 WHERE id = {second}"
                    ))
                    .await
            }
            _ => {}
        }
        for written in [false, true] {
            bank.restart().await;
            assert_eq!(
                !bank.lesson_current(MICRO).is_empty(),
                stands == "current",
                "{case}, {written}"
            );
            bank.autosave().await;
        }
        assert!(bank.clean());
        assert_eq!(
            bank.rows("lessons", MICRO).await,
            vec![row("measure", stands)],
            "{case}"
        );
        if second_note != "gone" {
            let served = bank.stands_without("the second note", MICRO).await;
            assert!(!served, "{case}: served on");
        }
        bank.no_lessons().await;
    }
    // The other way round, the row under today's name retired: that version had
    // stopped serving the lesson.
    let first = bank.note("the first note", 1).await;
    let second = bank.note("the second note", 2).await;
    bank.learned(MICRO, GREEK_NAME, "measure", 1000.0, first)
        .await;
    bank.written_beside(MICRO).await;
    bank.retired_by(MICRO, "measure", 1000.0, "source_cascade", 3000.0)
        .await;
    bank.shadow
        .exec(&format!(
            "UPDATE lessons SET provenance = '[\"entry:{first}\", \"entry:{second}\"]'; \
             UPDATE lessons SET {BY_NOTE}, superseded_at = 3000 WHERE entity_norm = '{home}'"
        ))
        .await;
    bank.restart().await;
    assert!(bank.lesson_current(MICRO).is_empty(), "came back");
    bank.no_lessons().await;
    bank.close().await;
}

/// The histories a fact or list member can have on a bank that 0.23.0 to 0.29.0
/// used: its rows, each as (stored name, how it ended, when, confirmed last),
/// and whether an update serves it. "note" is that version's forget by note,
/// which retired by stored name; "self" the copy its start set aside.
type History<'h> = (&'h str, &'h [(&'h str, &'h str, f64, f64)], bool);

const HISTORIES: [History<'static>; 36] = [
    (
        "written again with its list or fact, its old row forgotten",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            ("", "current", 0.0, 1000.0),
        ],
        true,
    ),
    (
        "the same, the new row written first",
        &[
            ("", "current", 0.0, 1000.0),
            (GREEK_NAME, "note", 3000.0, 1000.0),
        ],
        true,
    ),
    (
        "confirmed before the forget",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            ("", "current", 0.0, 2000.0),
        ],
        true,
    ),
    (
        "confirmed after the forget",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            ("", "current", 0.0, 4000.0),
        ],
        true,
    ),
    (
        "with the copies of two starts",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            ("", "self", 1000.0, 1000.0),
            ("", "self", 2000.0, 1000.0),
            ("", "current", 0.0, 2000.0),
        ],
        true,
    ),
    // A bank taken back to the Python daemon and forward again: a start set the
    // copy under today's name aside, and wrote that after the row that stayed.
    (
        "a copy set aside at a start, written last",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "current", 0.0, 2000.0),
            ("", "self", 2000.0, 1000.0),
        ],
        true,
    ),
    (
        "old rows under two names",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            (OTHER_NAME, "note", 3500.0, 1000.0),
            ("", "current", 0.0, 1000.0),
        ],
        true,
    ),
    (
        "every note forgotten there, so both rows went",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            ("", "note", 3500.0, 2000.0),
        ],
        false,
    ),
    (
        "removed, then its note forgotten",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            ("", "removed", 2500.0, 1000.0),
        ],
        false,
    ),
    (
        "removed, back at a start, then its note forgotten",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            ("", "removed", 2500.0, 1000.0),
            ("", "current", 0.0, 1000.0),
        ],
        false,
    ),
    // The user removed the value, a start of 0.29.0 showed it again, and a new
    // note or the user gave it again. Only then its old note was forgotten.
    // This row expected the value to go, because it had once been removed. But
    // the removal is older than the value given again, 0.29.0 went on serving
    // it, and the same steps under a plain name keep it.
    (
        "removed, back and given again, then its old note forgotten",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            ("", "removed", 2500.0, 1000.0),
            ("", "current", 0.0, 2800.0),
        ],
        true,
    ),
    (
        "the same, the row it was given again in written first",
        &[
            ("", "current", 0.0, 2800.0),
            ("", "removed", 2500.0, 1000.0),
            (GREEK_NAME, "note", 3000.0, 1000.0),
        ],
        true,
    ),
    (
        "replaced, back at a start, then its note forgotten",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            ("", "replaced", 2500.0, 1000.0),
            ("", "current", 0.0, 1000.0),
        ],
        false,
    ),
    (
        "rolled back, back at a start, then its note forgotten",
        &[
            (GREEK_NAME, "note", 3000.0, 1000.0),
            ("", "ended", 2500.0, 1000.0),
            ("", "current", 0.0, 1000.0),
        ],
        false,
    ),
    (
        "its newer note forgotten, served again from the old row",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "note", 3000.0, 2000.0),
        ],
        true,
    ),
    (
        "the same, the old row written last",
        &[
            ("", "note", 3000.0, 2000.0),
            (GREEK_NAME, "current", 0.0, 1000.0),
        ],
        true,
    ),
    (
        "the same, with the copy of a later start",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "note", 3000.0, 2000.0),
            ("", "current", 0.0, 1000.0),
        ],
        true,
    ),
    (
        "removed too, served again from the old row",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "removed", 2500.0, 1000.0),
            ("", "note", 3000.0, 2000.0),
        ],
        false,
    ),
    (
        "the old row rolled back, not forgotten with a note",
        &[
            (GREEK_NAME, "ended", 3000.0, 1000.0),
            ("", "current", 0.0, 2000.0),
        ],
        false,
    ),
    (
        "removed under today's name, the old row left",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "removed", 2500.0, 1000.0),
        ],
        false,
    ),
    (
        "removed under the old name, confirmed later under today's",
        &[
            (GREEK_NAME, "removed", 1500.0, 1000.0),
            ("", "current", 0.0, 2000.0),
        ],
        true,
    ),
    (
        "accepted, put up again at a start, that copy rejected",
        &[
            (GREEK_NAME, "waiting", 0.0, 1000.0),
            ("", "current", 0.0, 2000.0),
            ("", "ended", 3000.0, 1000.0),
        ],
        true,
    ),
    (
        "accepted, put up again at a start, that copy replaced by another value",
        &[
            (GREEK_NAME, "waiting", 0.0, 1000.0),
            ("", "replaced", 3000.0, 1000.0),
            ("", "current", 0.0, 2000.0),
        ],
        true,
    ),
    (
        "accepted, its copy rejected, then removed or replaced",
        &[
            (GREEK_NAME, "waiting", 0.0, 1000.0),
            ("", "ended", 3000.0, 1000.0),
            ("", "removed", 3500.0, 2000.0),
        ],
        false,
    ),
    (
        "rejected, and nothing accepted",
        &[
            (GREEK_NAME, "waiting", 0.0, 1000.0),
            ("", "ended", 3000.0, 1000.0),
        ],
        false,
    ),
    // Judged per value, not per record: that a value was given again can stand
    // in a row that a forgotten note retired, and be another record.
    (
        "replaced, given again, and that note forgotten too",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "replaced", 2000.0, 1000.0),
            ("", "note", 3000.0, 2500.0),
        ],
        true,
    ),
    (
        "the same, given again as another record",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "replaced", 2000.0, 1000.0),
            ("", "other note", 3000.0, 2500.0),
        ],
        true,
    ),
    (
        "the same, given again in another spelling",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "replaced", 2000.0, 1000.0),
            ("", "spelled note", 3000.0, 2500.0),
        ],
        true,
    ),
    (
        "removed in another spelling after it was given",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "spelled removed", 3000.0, 2500.0),
        ],
        false,
    ),
    (
        "replaced after it was given again as another record",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "other note", 3000.0, 1500.0),
            ("", "replaced", 2000.0, 1000.0),
        ],
        false,
    ),
    (
        "forgotten by name, given again as another record and removed",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "other removed", 3000.0, 2500.0),
        ],
        false,
    ),
    (
        "the same, the old row written last",
        &[
            ("", "other removed", 3000.0, 2500.0),
            (GREEK_NAME, "current", 0.0, 1000.0),
        ],
        false,
    ),
    (
        "given again in the moment it was replaced, and that note forgotten",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "replaced", 2000.0, 1000.0),
            ("", "other note", 3000.0, 2000.0),
        ],
        true,
    ),
    (
        "set aside as replaced by itself, the row that did it tidied away",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "self", 2000.0, 1000.0),
        ],
        true,
    ),
    (
        "rolled back, then put up again as a question and rejected",
        &[
            (GREEK_NAME, "current", 0.0, 1000.0),
            ("", "ended", 2000.0, 1000.0),
            (GREEK_NAME, "other waiting", 0.0, 2500.0),
            ("", "other ended", 3000.0, 2500.0),
        ],
        false,
    ),
    (
        "ended and current under today's name alone: nothing to repair",
        &[
            ("", "replaced", 2500.0, 1000.0),
            ("", "current", 0.0, 1000.0),
        ],
        true,
    ),
];

/// An update hides nothing that the version before still served, or served
/// again at its next start, unless someone removed or replaced it, and it
/// decides that from the stored rows alone. So it answers the same however the
/// first save goes, also with another note forgotten before it, and a graph
/// name finds the fact in the table exactly when the daemon serves it. A
/// rejected value never waits for a decision again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_an_update_keeps_what_the_version_before_served() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let mut k = 0;
    for (what, rows, stands) in HISTORIES {
        for first_save in ["comes", "fails", "never comes"] {
            k += 1;
            let case = format!("{what}; the first save {first_save}");
            bank.history(rows).await;
            let id = bank.note("another note", k).await;
            bank.shadow
                .exec(&format!(
                    "INSERT INTO memory_traces (entity_norm, attribute_norm, entry_id, \
                     created_at) SELECT DISTINCT entity_norm, attribute_norm, {id}, 1 FROM facts"
                ))
                .await;
            bank.restart().await;
            bank.serves(stands, &case).await;
            bank.forget_note("another note").await.unwrap();
            bank.serves(stands, &case).await;
            match first_save {
                "comes" => bank.autosave().await,
                "fails" => {
                    bank.refuse("facts").await;
                    let waiting = !bank.clean();
                    let saved = crate::fact_set::save_cortex(&bank.shadow.service, &bank.ready);
                    assert_eq!(saved.await.is_err(), waiting, "{case}");
                    bank.accept("facts").await;
                }
                _ => {}
            }
            bank.serves(stands, &case).await;
            bank.restart().await;
            bank.serves(stands, &case).await;
            bank.autosave().await;
            bank.serves(stands, &case).await;
            bank.restart().await;
            assert!(bank.clean(), "{case}");
            bank.serves(stands, &case).await;
            for name in [GREEK_NAME, OTHER_NAME] {
                assert_eq!(bank.under("facts", name).await, 0, "{case}");
            }
            bank.shadow
                .exec("DELETE FROM facts; DELETE FROM entries")
                .await;
            bank.restart().await;
        }
    }
    bank.close().await;
}

/// A graph name that is a fact's slot key finds the fact's node, and a node of
/// its own once the fact has ended: the same one before the start's repair is
/// saved as after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_graph_name_finds_the_same_node_before_and_after_the_first_save() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let home = crate::stores::cortex::norm_key(MICRO);
    for (what, rows, stands) in HISTORIES {
        for saved in [false, true] {
            bank.history(rows).await;
            bank.restart().await;
            if saved {
                bank.autosave().await;
            }
            let name = format!("{home}-target");
            let node = crate::graph_write_tools::resolve_or_create(
                bank.ready.storage.client(),
                &name,
                None,
            )
            .await
            .unwrap();
            let owner = if stands { MICRO } else { name.as_str() };
            assert_eq!(
                node["canonical"],
                json!(crate::storage::graph::norm_name(owner)),
                "{what}; saved {saved}"
            );
            bank.shadow
                .exec("DELETE FROM facts; DELETE FROM entities")
                .await;
            bank.restart().await;
        }
    }
    bank.close().await;
}

/// A lesson retired with its note, restored and confirmed keeps the mark of
/// that retirement. Forgotten by name after that, by a version that left its
/// old row current, it stays forgotten, whatever note still names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_lesson_forgotten_by_name_after_a_restore_stays_forgotten() {
    use crate::graph_review_tools::slots::Store;
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let home = crate::stores::cortex::norm_key(MICRO);
    let first = bank.note("the first note", 1).await;
    let second = bank.note("the second note", 2).await;
    bank.learned(MICRO, &home, "measure", 1000.0, first).await;
    assert!(!bank.stands_without("the first note", MICRO).await);
    let out = bank.restore(Store::Lesson, MICRO, "approach").await;
    assert_eq!(out["restored"], json!(1), "{out}");
    bank.dream(MICRO, "measure", 2000.0, second).await;
    bank.copy_rows("lessons", GREEK_NAME).await;
    bank.forget("lesson", MICRO).await;
    for _written in [false, true] {
        bank.restart().await;
        assert!(bank.lesson_current(MICRO).is_empty(), "came back");
        bank.autosave().await;
    }
    assert_eq!(
        bank.rows("lessons", MICRO).await,
        vec![row("measure", "retired")]
    );
    bank.no_lessons().await;
    bank.close().await;
}

/// A list forgotten by name before the update leaves its old entries. A single
/// value set after that, equal to one of them, stands beside it. The next entry
/// makes the slot a list again: the value joins the equal entry, and that save
/// and those after it succeed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_single_value_joins_the_equal_entry_of_its_list() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for member in ["alpha", "beta"] {
        bank.add(MICRO, member).await;
    }
    bank.set(MICRO, "alpha").await;
    let old = format!(
        "UPDATE facts SET entity_norm = '{GREEK_NAME}' WHERE kind = 'member'; \
         UPDATE facts SET attribute = 'uses', attribute_norm = 'uses' WHERE kind <> 'member'"
    );
    bank.shadow.exec(&old).await;
    bank.restart().await;
    bank.add(MICRO, "gamma").await;
    bank.set(ASCII, "saved too").await;
    bank.restart().await;
    assert_eq!(bank.members(MICRO), ["alpha", "beta", "gamma"]);
    assert_eq!(bank.value(ASCII).as_deref(), Some("saved too"));
    assert!(bank.clean());
    bank.close().await;
}

/// A single value an earlier version turned into a list entry: the value's own
/// row ended then, later than the entry was given, and its old row is still
/// there. The entry stays, and the value does not come back beside the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_single_value_turned_into_an_entry_stays_one() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    bank.set(MICRO, "alpha").await;
    bank.shadow
        .exec("UPDATE facts SET attribute = 'uses', attribute_norm = 'uses'")
        .await;
    bank.restart().await;
    bank.copy_rows("facts", GREEK_NAME).await;
    bank.add(MICRO, "beta").await;
    let current = "SELECT kind || ' ' || value FROM facts WHERE status = 'current' ORDER BY 1";
    for saved in [false, true] {
        bank.restart().await;
        assert_eq!(bank.members(MICRO), ["alpha", "beta"], "saved {saved}");
        if saved {
            let rows = bank.shadow.side.query(current, &[]).await.unwrap();
            let rows: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
            assert_eq!(rows, ["member alpha", "member beta"]);
        }
        bank.autosave().await;
    }
    bank.close().await;
}

/// The deep dream's merge of two lessons, one of which had another stored
/// name, and its undo: the lesson it gives back still goes with its note.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_merged_and_restored_lesson_still_goes_with_its_note() {
    use crate::graph_review_tools::slots::Store;
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    for (k, renamed_first) in [false, true].into_iter().enumerate() {
        let id = bank.note("the merged lesson's note", k + 1).await;
        bank.learned(MICRO, OTHER_NAME, "measure", 1000.0, id).await;
        bank.lesson(ASCII, "measure", 1000.0).await;
        if renamed_first {
            bank.lesson(MICRO, "measure", 2000.0).await;
        }
        let merged = crate::dream::curation_judge::fold_for_test(&bank.ready, ASCII, MICRO)
            .await
            .unwrap();
        // Under its old name the merge does not find the row, and is refused.
        assert_eq!(merged, renamed_first);
        assert_eq!(bank.lesson_current(MICRO).is_empty(), renamed_first);
        if renamed_first {
            let out = bank.restore(Store::Lesson, MICRO, "approach").await;
            assert_eq!(out["restored"], json!(1), "{out}");
            assert_eq!(bank.lesson_current(MICRO), ["measure"]);
        }
        let served = bank.stands_without("the merged lesson's note", MICRO).await;
        assert!(!served, "{renamed_first}: served on");
        assert_eq!(bank.lesson_current(ASCII), ["measure"]);
        bank.shadow
            .exec("DELETE FROM meta WHERE key LIKE 'curation%'")
            .await;
        bank.no_lessons().await;
    }
    bank.close().await;
}

/// Two lessons whose lineage stands under one stored name, alike in text or
/// in time but not in both: each goes with its own note, and the other stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_two_lessons_under_one_name_keep_their_own_notes() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let mut k = 0;
    for (text, now) in [("measure", 2000.0), ("measure twice", 1000.0)] {
        for micro_goes in [true, false] {
            k += 2;
            let notes = [format!("the micro note {k}"), format!("the greek note {k}")];
            let micro = bank.note(&notes[0], k).await;
            let greek = bank.note(&notes[1], k + 1).await;
            bank.learned(MICRO, GREEK_NAME, "measure", 1000.0, micro)
                .await;
            // Its name is taken, so the other lesson's row moves.
            bank.dream(GREEK, text, now, greek).await;
            assert_eq!(
                bank.lineage_under(GREEK_NAME).await.len(),
                2,
                "the lineage of both"
            );
            let home = crate::stores::cortex::norm_key(MICRO);
            assert_eq!(
                bank.lineage_under(&home).await,
                [(json!([micro]), 1000.0)],
                "{text}"
            );
            let (note, gone, stays, left) = match micro_goes {
                true => (&notes[0], MICRO, GREEK, text),
                false => (&notes[1], GREEK, MICRO, "measure"),
            };
            assert!(!bank.stands_without(note, gone).await, "{gone}: served on");
            assert_eq!(bank.lesson_current(stays), [left]);
            bank.no_lessons().await;
        }
    }
    bank.close().await;
}

/// The lineage row belongs to the save: a save the database refuses writes
/// none, the retry writes one, and later saves and starts write no more. A
/// lesson without lineage, which no forget retires, gets none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_repeated_save_writes_one_lineage_row() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let home = crate::stores::cortex::norm_key(MICRO);
    bank.learned(MICRO, OTHER_NAME, "measure", 1000.0, 1).await;
    bank.shadow
        .exec(
            "ALTER TABLE lessons ADD CONSTRAINT stored_name_test_refusal \
             CHECK (last_confirmed < 2000)",
        )
        .await;
    bank.try_lesson(MICRO, "measure", 2000.0).await.unwrap_err();
    assert_eq!(bank.lineage_under(&home).await, []);
    assert_eq!(bank.under("lessons", OTHER_NAME).await, 1);
    bank.shadow
        .exec("ALTER TABLE lessons DROP CONSTRAINT stored_name_test_refusal")
        .await;
    let one = [(json!([1]), 1000.0)];
    bank.autosave().await;
    assert!(bank.clean());
    assert_eq!(bank.lineage_under(&home).await, one);
    bank.lesson(MICRO, "measure", 3000.0).await;
    bank.restart().await;
    bank.lesson(MICRO, "measure", 4000.0).await;
    assert_eq!(bank.lineage_under(&home).await, one);
    assert_eq!(bank.lineage_under(OTHER_NAME).await, one, "history");
    bank.no_lessons().await;

    // Refused only at its COMMIT, and a COMMIT that landed with its reply
    // lost: the next save, before or after the bank is read again, adds none.
    for (landed, reread) in [(false, false), (false, true), (true, false), (true, true)] {
        bank.learned(MICRO, OTHER_NAME, "measure", 1000.0, 1).await;
        if landed {
            let mut waiting = (*bank.ready.lessons.snapshot()).clone();
            let slot = crate::stores::cortex::slot_key(MICRO, "approach");
            waiting.dirty_slots.insert(slot.clone());
            let mut inserted = Vec::new();
            crate::stores::lessons::sync_slot_rows(
                bank.ready.storage.client(),
                &waiting,
                &mut inserted,
            )
            .await
            .unwrap();
            crate::txn::set_commit_outcome_unknown_for_test(true);
            bank.ready.lessons.write(|s| {
                s.dirty_slots.insert(slot);
                s.rows.unanswered(&inserted);
            });
            crate::txn::set_commit_outcome_unknown_for_test(false);
        } else {
            bank.shadow
                .exec(
                    "CREATE FUNCTION stored_name_refuse_commit() RETURNS trigger LANGUAGE \
                     plpgsql AS $$ BEGIN RAISE EXCEPTION 'refused at commit'; END $$; \
                     CREATE CONSTRAINT TRIGGER stored_name_refuse_commit AFTER INSERT ON lessons \
                     DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
                     EXECUTE FUNCTION stored_name_refuse_commit();",
                )
                .await;
            bank.try_lesson(MICRO, "measure", 2000.0).await.unwrap_err();
            bank.shadow
                .exec(
                    "DROP TRIGGER stored_name_refuse_commit ON lessons; \
                     DROP FUNCTION stored_name_refuse_commit();",
                )
                .await;
            crate::txn::set_commit_outcome_unknown_for_test(false);
        }
        assert_eq!(
            bank.lineage_under(&home).await.len(),
            usize::from(landed),
            "{landed}, {reread}"
        );
        if reread {
            bank.restart().await;
        }
        bank.lesson(MICRO, "measure", 3000.0).await;
        assert!(bank.clean());
        assert_eq!(bank.lineage_under(&home).await, one, "{landed}, {reread}");
        assert_eq!(bank.under("lessons", OTHER_NAME).await, 0);
        bank.no_lessons().await;
    }

    bank.learned(MICRO, OTHER_NAME, "measure", 1000.0, 1).await;
    bank.shadow.exec("DELETE FROM store_decisions").await;
    bank.lesson(MICRO, "measure", 2000.0).await;
    assert_eq!(bank.lineage_under(&home).await, []);
    bank.no_lessons().await;
    bank.close().await;
}

/// The save that renames a lesson is cancelled while its COMMIT is held, with
/// a forget of the lesson's note waiting behind it. The forget changes nothing
/// and asks to be called again. The COMMIT lands, the next call reads the bank,
/// and one renamed row and one lineage row stand there, also after a further
/// save. The forget then retires the lesson.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_cancelled_lesson_save_keeps_the_lesson_with_its_note() {
    use crate::background::Duties;
    const HOLD: i64 = 2488;
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let home = crate::stores::cortex::norm_key(MICRO);
    bank.shadow
        .exec(&format!(
            "CREATE FUNCTION stored_name_held_commit() RETURNS trigger LANGUAGE plpgsql \
             SET lock_timeout TO 0 AS \
             $$ BEGIN PERFORM pg_advisory_xact_lock({HOLD}); RETURN NULL; END $$; \
             CREATE CONSTRAINT TRIGGER stored_name_held_commit AFTER INSERT ON lessons \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
             EXECUTE FUNCTION stored_name_held_commit();"
        ))
        .await;
    for (k, saved_between) in [false, true].into_iter().enumerate() {
        let id = bank.note("the cancelled save's note", k + 1).await;
        bank.learned(MICRO, OTHER_NAME, "measure", 1000.0, id).await;
        let slot = crate::stores::cortex::slot_key(MICRO, "approach");
        bank.ready.lessons.write(|s| s.dirty_slots.insert(slot));
        bank.shadow
            .exec(&format!("SELECT pg_advisory_lock({HOLD})"))
            .await;
        let svc = bank.shadow.service.clone();
        let save = tokio::spawn(async move { svc.autosave().await.map_err(|e| format!("{e:?}")) });
        // Its COMMIT is on the wire, and held.
        loop {
            assert!(!save.is_finished(), "the COMMIT was not held");
            let held: bool = bank
                .shadow
                .side
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' \
                     AND objid = $1::bigint::oid AND NOT granted)",
                    &[&HOLD],
                )
                .await
                .unwrap()
                .get(0);
            if held {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let mut queued = std::pin::pin!(bank.forget_note("the cancelled save's note"));
        let waits = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(queued.as_mut().poll(cx).is_pending())
        });
        assert!(waits.await, "the forget did not wait for the save");
        save.abort();
        assert!(save.await.unwrap_err().is_cancelled());
        // The save let go of the writer lock, and nobody else can take it: it
        // went to the forget, which was next in line.
        assert!(bank.ready.write.try_lock().is_err(), "nobody was waiting");
        let e = queued.await.unwrap_err();
        assert!(e.contains("bank_reread_pending"), "{e}");
        bank.shadow
            .exec(&format!("SELECT pg_advisory_unlock({HOLD})"))
            .await;
        bank.shadow.service.ensure_init_inner().await.unwrap();
        if saved_between {
            bank.lesson(MICRO, "measure", 3000.0).await;
        }
        assert_eq!(bank.under("lessons", OTHER_NAME).await, 0, "it landed");
        assert_eq!(bank.under("lessons", &home).await, 1);
        assert_eq!(
            bank.lineage_under(&home).await,
            [(json!([id]), 1000.0)],
            "{saved_between}"
        );
        assert_eq!(bank.lesson_current(MICRO), ["measure"]);
        let served = bank
            .stands_without("the cancelled save's note", MICRO)
            .await;
        assert!(!served, "{saved_between}: served on");
        bank.no_lessons().await;
    }
    bank.shadow
        .exec(
            "DROP TRIGGER stored_name_held_commit ON lessons; \
             DROP FUNCTION stored_name_held_commit()",
        )
        .await;
    bank.close().await;
}

/// A retired lesson's row is renamed too. `restore_slot` still finds its
/// retirement when only the audit row is left of it, and the lesson it gives
/// back goes with its note again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_renamed_lesson_can_still_be_restored() {
    use crate::graph_review_tools::slots::Store;
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let home = crate::stores::cortex::norm_key(MICRO);
    let id = bank.note("the restored lesson's note", 1).await;
    for row_purged in [false, true] {
        bank.learned(MICRO, OTHER_NAME, "measure", 1000.0, id).await;
        bank.forget("lesson", MICRO).await;
        assert_eq!(bank.lineage_under(&home).await, [(json!([id]), 1000.0)]);
        if row_purged {
            bank.shadow.exec("DELETE FROM lessons").await;
        }
        bank.restart().await;
        let out = bank.restore(Store::Lesson, MICRO, "approach").await;
        assert_eq!(out["restored"], json!(1), "{row_purged}: {out}");
        assert_eq!(bank.lesson_current(MICRO), ["measure"]);
        if !row_purged {
            assert!(
                !bank
                    .stands_without("the restored lesson's note", MICRO)
                    .await,
                "served on"
            );
        }
        bank.no_lessons().await;
    }
    bank.close().await;
}

/// The repair of a damaged bank deletes duplicates of a record only: every
/// value stored before it, of any status and under any name, is stored after
/// it. The one exception is a list member stored twice in two spellings,
/// which one list cannot hold: the spelling confirmed last stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_the_repair_keeps_every_value() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let (pair, twin) = ("jitter \u{b5}s", "jitter \u{3bc}s");
    for entity in [MICRO, ASCII] {
        bank.set(entity, "first").await;
        bank.set(entity, "second").await;
        for member in ["alpha", "beta", "gamma"] {
            bank.add(entity, member).await;
        }
        bank.remove(entity, "gamma").await;
        // Two values of one time, which only their text tells apart.
        for value in ["1", "2"] {
            bank.world(entity, value, 1000.0).await;
            bank.lesson(entity, &format!("measure {value}"), 1000.0)
                .await;
        }
    }
    // Each row again under another name, as an earlier version left them,
    // then changes made beside them, and older values left as current.
    for table in TABLES {
        bank.copy_rows(table, OTHER_NAME).await;
    }
    bank.set(MICRO, "third").await;
    bank.remove(MICRO, "alpha").await;
    bank.forget("world", ASCII).await;
    bank.lesson(MICRO, "measure 3", 3000.0).await;
    // A lesson and facts one of whose rows was retired with its note.
    bank.shadow
        .exec(&format!(
            "UPDATE lessons SET status = 'retired', superseded_at = 4000, \
             superseded_by_value = 'source_forgotten' WHERE entity = '{ASCII}' \
             AND status = 'current' AND entity_norm <> '{ASCII_NAME}'; \
             UPDATE facts SET status = 'retired', superseded_at = last_confirmed + 1, \
             superseded_by_value = 'forgotten source entry 1' WHERE entity = '{ASCII}' \
             AND status = 'current' AND entity_norm <> '{ASCII_NAME}'"
        ))
        .await;
    for (table, value, old) in [
        ("facts", "third", "left as current"),
        ("facts", "beta", "BETA"),
        ("world_facts", "2", "left as current"),
        ("lessons", "measure 3", "measure 0"),
    ] {
        bank.leave_behind(table, MICRO, value, old, "latency-once-more")
            .await;
    }
    // And one stored under the name another one needs.
    bank.set(pair, "micro").await;
    bank.world(pair, "micro", 1000.0).await;
    bank.lesson(pair, "micro", 1000.0).await;
    bank.stored_as(pair, "jitter-\u{3bc}s").await;
    let mut before = bank.values().await;
    let rows = async || {
        let mut n = 0;
        for table in TABLES {
            for entity in [MICRO, ASCII] {
                n += bank.rows(table, entity).await.len();
            }
        }
        n
    };
    let stored = rows().await;
    bank.restart().await;
    assert!(!bank.clean());
    bank.autosave().await;
    assert!(rows().await < stored, "nothing was repaired");
    bank.set(twin, "greek").await;
    bank.world(twin, "greek", 5000.0).await;
    bank.lesson(twin, "greek", 5000.0).await;
    bank.restart().await;
    assert!(bank.clean());
    let spelling = |v: &str| ("facts".into(), MICRO.into(), "uses".into(), v.to_string());
    assert!(before.remove(&spelling("BETA")), "stored twice");
    let after = bank.values().await;
    assert!(after.contains(&spelling("beta")));
    let gone: Vec<_> = before.difference(&after).collect();
    assert!(gone.is_empty(), "no longer stored: {gone:?}");
    bank.close().await;
}

/// Two list members an older fold gave one key and this one tells apart,
/// under two stored names: the list still moves out of another one's way,
/// each member with the key it has today.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_list_moves_with_members_an_older_key_joined() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let (micro, greek) = ("10 \u{b5}s", "10 \u{3bc}s");
    // Python's list, then what the earlier version added after forgetting
    // it by a name that missed these rows.
    bank.add(MICRO, micro).await;
    bank.add(MICRO, greek).await;
    bank.shadow
        .exec(&format!(
            "UPDATE facts SET entity_norm = '{GREEK_NAME}', value_norm = '{greek}' \
             WHERE value = '{micro}'"
        ))
        .await;
    bank.restart().await;
    assert!(bank.clean());
    let ids = bank.ids("facts", MICRO).await;
    bank.add(GREEK, greek).await;
    // It does not get in the way of anything else either.
    bank.set("unrelated", "saved").await;
    bank.restart().await;
    assert!(bank.clean());
    let mut both = vec![micro.to_string(), greek.to_string()];
    both.sort();
    assert_eq!(bank.members(MICRO), both);
    assert_eq!(bank.members(GREEK), [greek]);
    assert_eq!(bank.ids("facts", MICRO).await, ids, "moved in place");
    assert_eq!(bank.value("unrelated").as_deref(), Some("saved"));
    bank.close().await;
}

/// A forget that names a whole entity, or a note, chooses what to forget
/// from the stores. While the bank holds a commit they have not read, it
/// changes nothing and says to call again; the next call has read the bank
/// and finds everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_a_forget_waits_for_a_commit_it_has_not_read() {
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    let id = bank.note("the note", 1).await;
    bank.set(ASCII, "known").await;
    bank.world(ASCII, "known", 1000.0).await;
    bank.lesson(ASCII, "known", 1000.0).await;
    // Another attribute of each, committed by a dream that was cancelled
    // before it could publish it.
    let late = |table: &str, extra: &str, values: &str| {
        format!(
            "INSERT INTO {table} (entity, attribute, entity_norm, attribute_norm, value, status, \
             confidence, asserted_at, last_confirmed{extra}) VALUES ('{ASCII}', 'late', \
             '{ASCII_NAME}', 'late', 'late', 'current', 1, 1, 1{values})"
        )
    };
    bank.shadow
        .exec(&late(
            "facts",
            ", provenance",
            &format!(", '[\"entry:{id}\"]'"),
        ))
        .await;
    bank.shadow.exec(&late("world_facts", "", "")).await;
    bank.shadow.exec(&late("lessons", "", "")).await;
    let count = async |table: &str| bank.ids(table, ASCII).await.len();
    crate::txn::set_commit_outcome_unknown_for_test(true);
    let e = bank.forget_note("the note").await.unwrap_err();
    assert!(e.contains("bank_reread_pending"), "{e}");
    for scope in ["fact", "world", "lesson"] {
        let e = bank.try_forget(scope, ASCII).await.unwrap_err();
        assert!(e.contains("bank_reread_pending"), "{scope}: {e}");
    }
    assert!(
        bank.clean(),
        "a refused forget changes nothing in memory either"
    );
    assert_eq!(bank.value(ASCII).as_deref(), Some("known"));
    for table in TABLES {
        assert_eq!(count(table).await, 2, "{table}");
    }
    bank.shadow.service.ensure_init_inner().await.unwrap();
    let out = bank.forget_note("the note").await.unwrap();
    assert_eq!(out["facts_retired_count"], json!(1), "{out}");
    let out = bank.forget("fact", ASCII).await;
    assert_eq!(out["removed"], json!(2), "{out}");
    for (scope, table) in [("world", "world_facts"), ("lesson", "lessons")] {
        let out = bank.forget(scope, ASCII).await;
        assert_eq!(out["removed"], json!(2), "{scope}: {out}");
        let live = bank.rows(table, ASCII).await;
        assert!(live.iter().all(|r| r.1 == "retired"), "{live:?}");
    }
    assert_eq!(count("facts").await, 0);
    bank.close().await;
}

/// A save cancelled while its COMMIT is on the wire, for real: a deferred
/// trigger holds the COMMIT until the test lets go of a lock, the caller is
/// dropped, and the COMMIT then lands. A forget behind it refuses. Once the
/// bank is read again the retry works, also when another write succeeded in
/// between.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn db_a_forget_works_after_the_reread_of_a_cancelled_commit() {
    const HOLD: i64 = 2485;
    let Some(dsn) = test_dsn() else { return };
    let Some(model) = fixture_model() else { return };
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = Bank::open(&dsn, &model).await;
    bank.shadow
        .exec(&format!(
            "CREATE FUNCTION stored_name_held_commit() RETURNS trigger LANGUAGE plpgsql \
             SET lock_timeout TO 0 AS \
             $$ BEGIN PERFORM pg_advisory_xact_lock({HOLD}); RETURN NULL; END $$; \
             CREATE CONSTRAINT TRIGGER stored_name_held_commit AFTER INSERT ON facts \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.value = 'late') \
             EXECUTE FUNCTION stored_name_held_commit();"
        ))
        .await;
    for write_between in [false, true] {
        bank.set(ASCII, "known").await;
        bank.shadow
            .exec(&format!("SELECT pg_advisory_lock({HOLD})"))
            .await;
        let (svc, ready) = (bank.shadow.service.clone(), bank.ready.clone());
        let save = tokio::spawn(async move {
            let mut a = CortexWriteArgs::new(ASCII, "another attribute", "late");
            a.support = Some("user".into());
            crate::fact_set::cortex_write(&svc, &ready, &caller(), "fixture".into(), a).await
        });
        // Its COMMIT is on the wire, and held.
        loop {
            assert!(!save.is_finished(), "the COMMIT was not held");
            let held: bool = bank
                .shadow
                .side
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' \
                     AND objid = $1::bigint::oid AND NOT granted)",
                    &[&HOLD],
                )
                .await
                .unwrap()
                .get(0);
            if held {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let (svc, ready) = (bank.shadow.service.clone(), bank.ready.clone());
        let queued = tokio::spawn(async move {
            let args = json!({"entity": ASCII});
            crate::forget_tools::forget(&svc, &ready, "fact", args.as_object().unwrap())
                .await
                .map_err(|e| format!("{e:?}"))
        });
        save.abort();
        assert!(save.await.unwrap_err().is_cancelled());
        let e = queued.await.unwrap().unwrap_err();
        assert!(e.contains("bank_reread_pending"), "{e}");
        bank.shadow
            .exec(&format!("SELECT pg_advisory_unlock({HOLD})"))
            .await;
        // The next call reads the bank: the cancelled save's fact is there.
        bank.shadow.service.ensure_init_inner().await.unwrap();
        assert_eq!(bank.ids("facts", ASCII).await.len(), 2, "the COMMIT landed");
        if write_between {
            bank.set("unrelated", "written in between").await;
        }
        let out = bank.forget("fact", ASCII).await;
        assert_eq!(out["removed"], json!(2), "{out}");
    }
    bank.shadow
        .exec(
            "DROP TRIGGER stored_name_held_commit ON facts; \
             DROP FUNCTION stored_name_held_commit()",
        )
        .await;
    bank.close().await;
}
