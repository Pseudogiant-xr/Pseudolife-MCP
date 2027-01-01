//! Text and numbers PostgreSQL cannot store are refused with their field,
//! before memory changes: the value before stays, in memory and in the bank,
//! and the next fact is saved. What it can store is stored.

use super::*;
use crate::episodes::Caller;
use crate::fact_set::CortexWriteArgs;
use crate::set_members::SetAddArgs;
use crate::stores::sources::Source;

const CODE: &str = "unstorable_text";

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

/// `n` bytes of lower-case letters that no compressor shortens.
fn random_text(n: usize) -> String {
    let mut x = 23_u64;
    (0..n)
        .map(|_| {
            // xorshift64
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            char::from(b'a' + u8::try_from(x % 26).unwrap())
        })
        .collect()
}

/// `n` bytes of English, from the dream's prompts.
fn prose(n: usize) -> String {
    let text = include_str!("dream/prompts.rs");
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    text.chars().filter(char::is_ascii).take(n).collect()
}

/// A refusal's answer has the code, names the field, says what to do and
/// does not repeat the text.
fn told(answer: Result<Value, String>, field: &str, advice: &str) {
    let e = answer.expect_err("the write must be refused");
    assert!(e.contains(CODE), "{e}");
    let named = format!("param: Some(String(\"{field}\"))");
    assert!(e.contains(&named), "{e}");
    assert!(e.contains(advice), "{e}");
    assert!(e.len() < 500, "{} bytes", e.len());
}

const NUL: &str = "holds a NUL character, which cannot be stored. Remove it";
const NAMES: &str = "entity and attribute";
const LONG_NAMES: &str = "are too long: together";
const LONG_ITEM: &str = "is too long for a list";

impl Bank {
    async fn open(dsn: &str, model: &std::path::Path) -> Bank {
        crate::txn::set_commit_outcome_unknown_for_test(false);
        let shadow = Shadow::open_writer(dsn, model).await;
        let ready = shadow.service.ensure_init_inner().await.unwrap();
        Bank { shadow, ready }
    }

    async fn close(self) {
        drop(self.ready);
        self.shadow.close().await;
    }

    async fn write(&self, a: CortexWriteArgs) -> Result<Value, String> {
        let (svc, ready) = (&self.shadow.service, &self.ready);
        crate::fact_set::cortex_write(svc, ready, &caller(), "fixture".into(), a)
            .await
            .map_err(|e| format!("{e:?}"))
    }

    fn fact(entity: &str, value: &str) -> CortexWriteArgs {
        let mut a = CortexWriteArgs::new(entity, "target", value);
        a.support = Some("user".into());
        a.source = Source::Hand;
        a
    }

    async fn try_set(&self, entity: &str, value: &str) -> Result<Value, String> {
        self.write(Bank::fact(entity, value)).await
    }

    async fn set(&self, entity: &str, value: &str) {
        self.try_set(entity, value).await.unwrap();
    }

    fn value(&self, entity: &str) -> Option<String> {
        let snap = self.ready.cortex.snapshot();
        snap.lookup(entity, "target").map(|r| r.value.clone())
    }

    async fn add_as(&self, a: SetAddArgs) -> Result<Value, String> {
        let (svc, ready) = (&self.shadow.service, &self.ready);
        crate::set_members::set_add(svc, ready, &caller(), "fixture".into(), a)
            .await
            .map_err(|e| format!("{e:?}"))
    }

    async fn try_add(&self, entity: &str, member: &str) -> Result<Value, String> {
        let mut a = SetAddArgs::new(entity, "uses", member);
        a.source = Source::Hand;
        self.add_as(a).await
    }

    async fn add(&self, entity: &str, member: &str) {
        self.try_add(entity, member).await.unwrap();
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

    /// A world fact as `memory_world_set` writes it.
    async fn world(&self, a: crate::world_tools::WorldWriteArgs<'_>) -> Result<Value, String> {
        let (svc, ready) = (&self.shadow.service, &self.ready);
        let ws = ready.write.lock().await;
        let embedding = crate::world_tools::embed_write(ready, &a, true)
            .await
            .map_err(|e| format!("{e:?}"))?;
        crate::world_tools::write_locked(svc, ready, &ws, &caller(), "fixture", &a, embedding)
            .await
            .map(|(action, _)| json!(action))
            .map_err(|e| format!("{e:?}"))
    }

    fn world_current(&self, entity: &str) -> Vec<String> {
        let snap = self.ready.world.snapshot();
        snap.records
            .iter()
            .filter(|r| r.entity == entity && r.status == "current")
            .map(|r| r.value.clone())
            .collect()
    }

    /// Nothing waits to be saved, and a trial left no row behind.
    async fn clean(&self) -> bool {
        let trials: i64 = self
            .shadow
            .side
            .query_one(
                "SELECT (SELECT count(*) FROM facts WHERE entity = '') \
                 + (SELECT count(*) FROM entities WHERE display = '')",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        let cortex = self.ready.cortex.snapshot();
        trials == 0
            && cortex.dirty_slots.is_empty()
            && !cortex.meta_dirty
            && self.ready.world.snapshot().dirty_slots.is_empty()
            && !crate::txn::commit_outcome_unknown()
    }

    /// Memory and bank hold the same facts, and nothing waits.
    async fn agrees(&self) {
        assert!(self.clean().await, "something waits, or a trial stayed");
        let hold = |s: &crate::stores::cortex::CortexStore| {
            let row = |r: &crate::stores::cortex::CortexRecord| {
                let name = (r.entity.clone(), r.attribute.clone());
                (name, r.value.clone(), r.status.clone())
            };
            let mut out: Vec<_> = s.records().iter().map(row).collect();
            out.sort();
            out
        };
        let db = self.ready.storage.client();
        let stored = crate::stores::cortex::hydrate(db, crate::bank::DIM)
            .await
            .unwrap();
        assert_eq!(hold(&self.ready.cortex.snapshot()), hold(&stored));
    }
}

fn world_fact<'a>(entity: &'a str, value: &'a str) -> crate::world_tools::WorldWriteArgs<'a> {
    crate::world_tools::WorldWriteArgs {
        entity,
        attribute: "speed",
        value,
        confidence: 0.9,
        source_url: "https://example.com/a",
        source_quote: "",
        freshness_class: "volatile",
        retrieved_at: None,
        content_hash: None,
        source_doc_id: None,
    }
}

macro_rules! bank {
    ($bank:ident) => {
        let dsn = test_dsn();
        let model = fixture_model();
        let _guard = DB.lock().await;
        let _flag = crate::txn::tests::TESTS.lock().await;
        let $bank = Bank::open(&dsn, &model).await;
    };
}

/// For each text that cannot be stored the caller is told the field, the
/// value before it stays, and the next fact is saved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_fact_that_cannot_be_stored_is_refused_with_its_field() {
    bank!(bank);
    let long = random_text(3000);
    bank.set("server", "old").await;
    told(bank.try_set("server", "new\0").await, "value", NUL);
    bank.set("after value", "good").await;
    told(bank.try_set("ser\0ver two", "new").await, "entity", NUL);
    bank.set("after entity", "good").await;
    told(bank.try_set(&long, "new").await, NAMES, LONG_NAMES);
    bank.set("after a long entity", "good").await;
    for (attribute, field, advice) in [
        ("tar\0get", "attribute", NUL),
        (long.as_str(), NAMES, LONG_NAMES),
    ] {
        let a = CortexWriteArgs::new("server", attribute, "new");
        told(bank.write(a).await, field, advice);
        // A short item under such a name: the name is what to change.
        let a = SetAddArgs::new("server", attribute, "short");
        told(bank.add_as(a).await, field, advice);
        bank.set("after attribute", "good").await;
    }
    // One key for the fact, whose index takes it; the graph node's name keeps
    // the two spellings apart and does not fit.
    let sharp: String = random_text(24_000)
        .bytes()
        .map(|b| if b < b'n' { "\u{df}" } else { "ss" })
        .collect();
    told(bank.try_set(&sharp, "new").await, NAMES, LONG_NAMES);
    let mut a = Bank::fact("server", "new");
    a.stance = Some("per\0haps".into());
    told(bank.write(a).await, "stance", NUL);
    assert_eq!(bank.value("server").as_deref(), Some("old"));
    bank.agrees().await;
    for entity in ["value", "entity", "a long entity", "attribute"] {
        let entity = format!("after {entity}");
        assert_eq!(bank.value(&entity).as_deref(), Some("good"), "{entity}");
    }
    bank.close().await;
}

/// The same for a list item. PostgreSQL has two errors for "too long"; the
/// one for the longest texts names no index.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_list_item_that_cannot_be_stored_is_refused_with_its_field() {
    bank!(bank);
    bank.add("server", "first").await;
    let long = [random_text(3000), prose(6000), random_text(12_000)];
    for (i, item) in long.iter().enumerate() {
        told(bank.try_add("server", item).await, "member", LONG_ITEM);
        bank.add(&format!("after {i}"), "good").await;
        assert_eq!(bank.members(&format!("after {i}")), ["good"]);
    }
    told(bank.try_add("server", "sec\0ond").await, "member", NUL);
    // A long name that repeats itself fits; the item beside it does not.
    let repeats = "server rack ".repeat(290);
    bank.add(&repeats, "short").await;
    let answer = bank.try_add(&repeats, &random_text(2_800)).await;
    told(answer, "member", LONG_ITEM);
    assert_eq!(bank.members("server"), ["first"]);
    bank.agrees().await;
    bank.close().await;
}

/// The 101st item is stored nowhere but in the history log, which cannot
/// hold it either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_full_list_refuses_an_item_that_cannot_be_logged() {
    bank!(bank);
    // Written at once: one save each would rewrite the whole list every time.
    bank.ready.cortex.write(|s| {
        for i in 0..crate::stores::cortex_members::MAX_CURRENT_MEMBERS {
            s.add_member(&crate::stores::cortex_members::MemberWrite {
                entity: "server",
                attribute: "uses",
                member: &format!("item number {i}"),
                embedding: vec![0.0; crate::bank::DIM].into(),
                confidence: 0.7,
                now: 1.0,
                hlc: (1000, 0),
                writer_id: None,
                session_id: None,
                support: None,
                provenance: Vec::new(),
                source: Source::Hand,
                dream: false,
                said_at: None,
                deliberate: false,
                confirm_only: false,
            });
        }
    });
    crate::fact_set::save_slots(&bank.ready, None)
        .await
        .unwrap();
    told(bank.try_add("server", "one\0more").await, "member", NUL);
    bank.set("after", "good").await;
    // An item that does not join has no length limit.
    for item in ["one more", &random_text(3000)] {
        let capped = bank.try_add("server", item).await.unwrap();
        assert_eq!(capped["action"], "member_capped");
    }
    bank.agrees().await;
    bank.close().await;
}

/// The first item turns the slot's single value into an item too. When that
/// value is too long for one, the answer is about it and not about the item
/// that was sent. An add that parks beside it turns nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_single_value_too_long_for_a_list_stays_as_it_is() {
    bank!(bank);
    let long = random_text(3500);
    let mut a = CortexWriteArgs::new("server", "uses", &long);
    a.support = Some("user".into());
    bank.write(a).await.unwrap();
    let advice = "this slot holds one value of 3500 bytes, too long to become a list item";
    told(bank.try_add("server", "x").await, "member", advice);
    bank.set("after", "good").await;
    let mut a = SetAddArgs::new("server", "uses", "y");
    a.origin = Some("assistant".into());
    assert_eq!(bank.add_as(a).await.unwrap()["action"], "contested");
    let snap = bank.ready.cortex.snapshot();
    assert_eq!(snap.lookup("server", "uses").unwrap().value, long);
    drop(snap);
    bank.agrees().await;
    bank.close().await;
}

/// A long item that does not join the list, but parks beside a total, beside
/// a value of a higher tier or beside a list others built, is parked: a
/// parked text has no length limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_long_item_that_only_parks_is_parked() {
    bank!(bank);
    let long = random_text(3000);
    for (entity, value) in [("a total", "5 bikes"), ("a value", "one bike")] {
        let mut a = CortexWriteArgs::new(entity, "uses", value);
        a.support = Some("user".into());
        bank.write(a).await.unwrap();
    }
    bank.add("a list", "first").await;
    for entity in ["a total", "a value", "a list"] {
        let mut a = SetAddArgs::new(entity, "uses", &long);
        a.origin = Some("assistant".into());
        let out = bank.add_as(a).await.unwrap();
        assert_eq!(out["action"], "contested", "{entity}");
        let snap = bank.ready.cortex.snapshot();
        let parked = snap.contenders_for(entity, "uses");
        assert_eq!(parked.len(), 1, "{entity}");
        assert_eq!(parked[0].value, long, "{entity}");
    }
    // The same text as an item that would join is still refused.
    told(bank.try_add("a list", &long).await, "member", LONG_ITEM);
    bank.agrees().await;
    bank.close().await;
}

/// The same for a world fact and each text it carries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_world_fact_that_cannot_be_stored_is_refused_with_its_field() {
    bank!(bank);
    let long = random_text(3000);
    bank.world(world_fact("server", "old")).await.unwrap();
    let mut cases = vec![
        ("value", NUL, world_fact("server", "new\0")),
        (NAMES, LONG_NAMES, world_fact(&long, "new")),
    ];
    for field in ["source_url", "source_quote", "content_hash"] {
        let mut a = world_fact("server", "new");
        match field {
            "source_url" => a.source_url = "https://example.com/\0",
            "source_quote" => a.source_quote = "one\0two",
            _ => a.content_hash = Some("ab\0cd"),
        }
        cases.push((field, NUL, a));
    }
    for (i, (field, advice, a)) in cases.into_iter().enumerate() {
        told(bank.world(a).await, field, advice);
        let next = format!("after {i}");
        bank.world(world_fact(&next, "good")).await.unwrap();
        assert_eq!(bank.world_current(&next), ["good"]);
    }
    assert_eq!(bank.world_current("server"), ["old"]);
    assert!(bank.clean().await);
    bank.close().await;
}

/// A confidence too large for its column is refused; one too small for it
/// is stored as the 0 it is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_confidence_is_stored_as_its_column_holds_it() {
    bank!(bank);
    let advice = "confidence 1e300 is out of range: use 0 to 1.";
    let mut a = Bank::fact("server", "new");
    a.confidence = 1e300;
    told(bank.write(a).await, "confidence", advice);
    let mut a = world_fact("server", "new");
    a.confidence = 1e300;
    told(bank.world(a).await, "confidence", advice);
    for (i, small) in [1e-50, 0.0, 1e-30].into_iter().enumerate() {
        let entity = format!("fact {i}");
        let mut a = Bank::fact(&entity, "new");
        a.confidence = small;
        let held = bank.write(a).await.unwrap();
        assert_eq!(held["confidence"], 0.0, "{small}: {held}");
        let mut a = world_fact(&entity, "new");
        a.confidence = small;
        bank.world(a).await.unwrap();
    }
    bank.agrees().await;
    bank.close().await;
}

/// What stays accepted: an item of 3 KB of prose, a long value, the typed
/// characters of the escape, other control characters, an emoji.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_text_postgresql_can_store_is_stored() {
    bank!(bank);
    let item = prose(3000);
    bank.add("list", &item).await;
    // The same item again, beside the row that holds it.
    let again = bank.try_add("list", &item).await.unwrap();
    assert_eq!(again["action"], "member_confirmed");
    bank.set(&prose(2900), "under a long name").await;
    let backslash = char::from(92);
    let values = [
        prose(12_000),
        random_text(12_000),
        format!("{backslash}u0000 as typed"),
        "bell \u{7} and tab \t".to_string(),
        "\u{1f980}".to_string(),
    ];
    for (i, value) in values.iter().enumerate() {
        bank.set(&format!("fact {i}"), value).await;
    }
    bank.agrees().await;
    assert_eq!(bank.members("list"), [item]);
    for (i, value) in values.iter().enumerate() {
        assert_eq!(bank.value(&format!("fact {i}")).as_ref(), Some(value));
    }
    bank.close().await;
}

/// A long name that cannot be tried, because the connection is gone: the
/// call fails and nothing changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_long_name_is_not_written_untried() {
    bank!(bank);
    bank.set("server", "old").await;
    bank.shadow
        .exec(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
        )
        .await;
    let name = prose(2900);
    let e = bank.try_set(&name, "new").await.unwrap_err();
    assert!(!e.contains(CODE), "{e}");
    let e = bank.try_add("server", &name).await.unwrap_err();
    assert!(!e.contains(CODE), "{e}");
    let snap = bank.ready.cortex.snapshot();
    assert_eq!(snap.records().len(), 1);
    assert!(snap.dirty_slots.is_empty());
    drop(snap);
    bank.close().await;
}

/// Another writer replaces the value, and then a forget removes it, between
/// the check of a long name and its write: the write lands on what it finds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_checked_write_lands_on_what_it_finds() {
    bank!(bank);
    let name = prose(2900);
    bank.set(&name, "first").await;
    let ids = || async {
        let sql = "SELECT last_value FROM facts_id_seq";
        let row = bank.shadow.side.query_one(sql, &[]).await.unwrap();
        row.get::<_, i64>(0)
    };
    for forget in [false, true] {
        let ws = bank.ready.write.lock().await;
        let before = ids().await;
        let between = async {
            // The trial takes ids, and the write waits for the lock held
            // here: from then on the check is done and the change is not.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            while ids().await == before {
                assert!(tokio::time::Instant::now() < deadline, "no trial was made");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            bank.ready.cortex.write(|s| {
                if forget {
                    s.forget(&name, None);
                } else {
                    let i = s.records().iter().rposition(|r| r.status == "current");
                    s.records[i.unwrap()].value = "second".into();
                    s.dirty_slots
                        .insert(crate::stores::cortex::slot_key(&name, "target"));
                }
            });
            crate::fact_set::save_slots(&bank.ready, None)
                .await
                .unwrap();
            drop(ws);
        };
        let (done, ()) = tokio::join!(bank.try_set(&name, "mine"), between);
        let action = if forget { "inserted" } else { "superseded" };
        assert_eq!(done.unwrap()["action"], action);
        assert_eq!(bank.value(&name).as_deref(), Some("mine"));
        bank.agrees().await;
    }
    bank.close().await;
}

/// Names the trial takes fit every index they can come to later: with a
/// longer status, a trace, an audit row, an event, a graph node. An index
/// over these names that is not in the list below needs a look at
/// `storable.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_names_that_pass_the_trial_fit_every_index() {
    bank!(bank);
    let side = &bank.shadow.side;
    let sql = "SELECT indexname::text FROM pg_indexes WHERE schemaname = 'public' \
               AND indexdef ~ '(entity|attribute|value|actor)_norm|canonical|alias' \
               ORDER BY indexname::text COLLATE \"C\"";
    let rows = side.query(sql, &[]).await.unwrap();
    let found: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    let known = [
        "chronicle_events_actor_idx",
        "entities_canonical_key",
        "entity_aliases_pkey",
        "entity_kinds_pkey",
        "facts_member_current_uq",
        "facts_slot_contested_uq",
        "facts_slot_current_scalar_uq",
        "facts_slot_idx",
        "lessons_slot_current_uq",
        "lessons_slot_idx",
        "memory_trace_invalidations_pkey",
        "memory_traces_pkey",
        "slot_reads_pkey",
        "store_decisions_slot_idx",
        "world_facts_slot_current_uq",
        "world_facts_slot_idx",
    ];
    assert_eq!(found, known);
    let entry = bank.shadow.insert("a note", 1).await;
    let columns = "entity, attribute, value, confidence, asserted_at, last_confirmed, \
                   entity_norm, attribute_norm, status";
    let mut later: Vec<String> = Vec::new();
    for table in ["facts", "world_facts", "lessons"] {
        for status in ["current", "superseded", "contested", "retired", "removed"] {
            later.push(format!(
                "INSERT INTO {table} ({columns}) VALUES ('', '', '', 0, 0, 0, $1, $2, '{status}')"
            ));
        }
    }
    later.push(format!(
        "INSERT INTO memory_traces (entity_norm, attribute_norm, entry_id, created_at) \
         VALUES ($1, $2, {entry}, 0)"
    ));
    later.push(
        "INSERT INTO memory_trace_invalidations (entity_norm, attribute_norm, source_entry_id, \
         invalidated_at, cause) VALUES ($1, $2, 1, 0, '')"
            .into(),
    );
    later.push("INSERT INTO slot_reads (entity_norm, attribute_norm) VALUES ($1, $2)".into());
    for store in ["world", "lesson"] {
        later.push(format!(
            "INSERT INTO store_decisions (store, entity_norm, attribute_norm, action, decided_at) \
             VALUES ('{store}', $1, $2, 'retire', 0)"
        ));
    }
    later.push(
        "INSERT INTO chronicle_events (recorded_at, occurred_at, actor, description, actor_norm, \
         description_norm) VALUES (0, now(), '', '', $1, $2)"
            .into(),
    );
    later.push("INSERT INTO entities (canonical, display, created_at) VALUES ($1, $2, 0)".into());
    let base = random_text(2_800);
    let (mut passed, mut refused) = (0, 0);
    for n in 2_640..2_690 {
        for cut in [n - 1, n / 2] {
            let (entity, attribute) = (&base[..cut], &base[cut..n]);
            let db = bank.ready.storage.client();
            if let Err(e) = crate::storable::fits(db, entity, attribute, None).await {
                assert!(format!("{e:?}").contains(CODE), "{e:?}");
                refused += 1;
                continue;
            }
            passed += 1;
            for sql in &later {
                side.batch_execute("BEGIN").await.unwrap();
                let done = side.execute(sql.as_str(), &[&entity, &attribute]).await;
                side.batch_execute("ROLLBACK").await.unwrap();
                done.unwrap_or_else(|e| panic!("{n} bytes, cut at {cut}: {sql}: {e:?}"));
            }
        }
    }
    assert!(passed > 20 && refused > 20, "{passed} and {refused}");
    bank.close().await;
}
