//! A call whose save the database refused changes nothing, and the same call
//! again does what it would have done the first time: the same answer, the
//! same rows, memory and bank alike (#2486).

use super::*;
use crate::http::App;
use crate::mcp::dispatch::ToolError;
use crate::read::fact_get::alias_tests::{call, try_call};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

/// What a call touches in the bank, in rows a test can compare. Times, ids
/// and clocks differ from run to run and are left out.
const ROWS: [(&str, &str); 7] = [
    (
        "facts",
        "SELECT concat_ws('|', entity, attribute, value, status, kind, support, provenance, \
         supersedes_value, superseded_by_value) FROM facts",
    ),
    (
        "world_facts",
        "SELECT concat_ws('|', entity, attribute, value, status, source_url) FROM world_facts",
    ),
    (
        "lessons",
        "SELECT concat_ws('|', entity, attribute, value, status, about, polarity, \
         entity_id IS NOT NULL, object_entity_id IS NOT NULL) FROM lessons",
    ),
    (
        "store_decisions",
        "SELECT concat_ws('|', store, entity_norm, attribute_norm, action, decided_by, reason, \
         record ->> 'value', record ->> 'lesson') FROM store_decisions",
    ),
    (
        "edges",
        "SELECT concat_ws('|', a.canonical, relation, b.canonical) FROM edges \
         JOIN entities AS a ON a.id = src_id JOIN entities AS b ON b.id = dst_id",
    ),
    (
        "entities",
        "SELECT concat_ws('|', canonical, etype) FROM entities",
    ),
    (
        "the audit log",
        "SELECT concat_ws('|', r ->> 'entity', r ->> 'new_value', r ->> 'decision', \
         r ->> 'reason') FROM meta, jsonb_array_elements(value) AS r \
         WHERE key = 'cortex_supersession_log'",
    ),
];

struct Bank {
    shadow: Shadow,
    ready: Arc<Ready>,
    app: App,
}

impl Bank {
    async fn over(shadow: Shadow, dsn: &str) -> Bank {
        let ready = shadow.service.ensure_init_inner().await.unwrap();
        let principals = Arc::new(crate::auth::PrincipalStore::new());
        let board = Arc::new(crate::board::Board::new(
            shadow.service.config.coordination.clone(),
            dsn.to_string(),
            shadow.service.clone(),
            principals.clone(),
        ));
        let app = App::new(
            shadow.service.clone(),
            crate::auth::EnvTokens::from_lookup(&|_| None),
            principals,
            None,
            board,
        );
        Bank { shadow, ready, app }
    }

    /// An empty bank that accepts every write.
    async fn open(dsn: &str, model: &std::path::Path) -> Bank {
        crate::txn::set_commit_outcome_unknown_for_test(false);
        let shadow = Shadow::open_writer(dsn, model).await;
        for (table, _) in &ROWS[..6] {
            shadow
                .exec(&format!(
                    "DROP TRIGGER IF EXISTS refuse ON {table}; DROP TRIGGER IF EXISTS \
                     refuse_late ON {table}"
                ))
                .await;
        }
        shadow
            .exec(
                "DROP TRIGGER IF EXISTS refuse ON meta; DROP TRIGGER IF EXISTS refuse_late ON \
                 meta; DELETE FROM outcome_signals; DELETE FROM store_decisions; DELETE FROM edges; \
                 DELETE FROM entities; DELETE FROM dream_run_slots; DELETE FROM dream_runs; \
                 DELETE FROM curation_judgments; DELETE FROM episodes; DELETE FROM meta \
                 WHERE key IN ('session_digest_cursor', 'outcome_inference_cursor'); \
                 CREATE OR REPLACE FUNCTION refuse_write() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
                 RAISE EXCEPTION 'the disk is full'; END $$",
            )
            .await;
        Bank::over(shadow, dsn).await
    }

    async fn close(self) {
        let Bank { shadow, ready, app } = self;
        drop((ready, app));
        shadow.close().await;
    }

    /// The daemon stopped without another save, and started again.
    async fn restart(self, dsn: &str, model: &std::path::Path) -> Bank {
        let Bank { shadow, ready, app } = self;
        drop((ready, app));
        Bank::over(shadow.reopen(dsn, model).await, dsn).await
    }

    /// The database refuses `table`, at the statement or only at COMMIT.
    async fn refuse(&self, table: &str, late: bool) {
        self.shadow
            .exec(&if late {
                format!(
                    "CREATE CONSTRAINT TRIGGER refuse_late AFTER INSERT OR UPDATE OR DELETE ON \
                     {table} DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
                     EXECUTE FUNCTION refuse_write()"
                )
            } else {
                format!(
                    "CREATE TRIGGER refuse BEFORE INSERT OR UPDATE OR DELETE ON {table} \
                     FOR EACH ROW EXECUTE FUNCTION refuse_write()"
                )
            })
            .await;
    }

    async fn accept(&self, table: &str) {
        self.shadow
            .exec(&format!(
                "DROP TRIGGER IF EXISTS refuse ON {table}; \
                 DROP TRIGGER IF EXISTS refuse_late ON {table}"
            ))
            .await;
    }

    async fn call(&self, tool: &str, args: Value) -> Value {
        call(&self.app, tool, args).await
    }

    async fn lesson(&self, task: &str, aspect: &str, text: &str) {
        let (svc, ready) = (&self.shadow.service, &self.ready);
        let ws = ready.write.lock().await;
        let caller = crate::episodes::Caller {
            header_session: None,
            transport_session: None,
        };
        let a = crate::lesson_write::LessonWriteArgs {
            task,
            aspect,
            lesson: text,
            about: Some("the press"),
            outcome: "success",
            polarity: "+",
            confidence: 0.8,
            origin: "agent",
            provenance: &[],
            support: &[],
        };
        let mut store = (*ready.lessons.snapshot()).clone();
        crate::lesson_write::write_on(ready, &ws, &caller, "fixture", &a, &mut store)
            .await
            .unwrap();
        ready.lessons.write(|s| *s = store);
        crate::forget_tools::save_lessons(svc, ready).await.unwrap();
    }

    /// The bank's rows, sorted, each with its table.
    async fn rows(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (table, sql) in ROWS {
            for row in self.shadow.side.query(sql, &[]).await.unwrap() {
                out.push(format!("{table}: {}", row.get::<_, String>(0)));
            }
        }
        out.sort();
        out
    }

    /// The facts, world facts and lessons in memory, as [`Bank::rows`] names
    /// them in the bank.
    fn memory(&self) -> Vec<String> {
        let row = |t: &str, e: &str, a: &str, v: &str, s: &str| format!("{t}: {e}|{a}|{v}|{s}");
        let facts = self.ready.cortex.snapshot();
        let world = self.ready.world.snapshot();
        let lessons = self.ready.lessons.snapshot();
        let mut out: Vec<String> = facts
            .records()
            .iter()
            .map(|r| row("facts", &r.entity, &r.attribute, &r.value, &r.status))
            .chain(
                world
                    .records
                    .iter()
                    .map(|r| row("world_facts", &r.entity, &r.attribute, &r.value, &r.status)),
            )
            .chain(
                lessons
                    .records
                    .iter()
                    .map(|r| row("lessons", &r.entity, &r.attribute, &r.value, &r.status)),
            )
            .collect();
        out.sort();
        out
    }

    /// How memory differs from the bank, if it does.
    async fn differs(&self) -> Option<String> {
        let rows = self.rows().await;
        let stored: Vec<String> = rows
            .iter()
            .filter(|r| {
                ["facts:", "world_facts:", "lessons:"]
                    .iter()
                    .any(|t| r.starts_with(t))
            })
            .map(|r| r.split('|').take(4).collect::<Vec<_>>().join("|"))
            .collect();
        let held = self.memory();
        (held != stored).then(|| format!("memory holds {held:#?}, the bank {stored:#?}"))
    }

    /// The slots that wait to be saved.
    fn waiting(&self) -> Vec<String> {
        let facts = self.ready.cortex.snapshot();
        let world = self.ready.world.snapshot();
        let lessons = self.ready.lessons.snapshot();
        let mut out: Vec<String> = facts
            .dirty_slots
            .iter()
            .map(|k| format!("fact {k:?}"))
            .chain(world.dirty_slots.iter().map(|k| format!("world {k:?}")))
            .chain(lessons.dirty_slots.iter().map(|k| format!("lesson {k:?}")))
            .chain(facts.meta_dirty.then(|| "the audit log".into()))
            .collect();
        out.sort();
        out
    }

    /// Memory holds what the bank holds, and nothing waits to be saved.
    async fn agrees(&self, at: &str) {
        assert_eq!(self.differs().await, None, "{at}");
        assert_eq!(self.waiting(), [""; 0], "{at}: something waits to be saved");
    }
}

/// An answer without what differs from run to run: its times, and the ids of
/// notes.
fn timeless(v: &Value) -> Value {
    match v {
        Value::Number(n) if n.as_f64().is_some_and(|x| x > 1e9) => json!("a time"),
        Value::Array(a) => a.iter().map(timeless).collect(),
        Value::Object(m) => m
            .iter()
            .filter(|(k, _)| *k != "superseded_ids")
            .map(|(k, v)| (k.clone(), timeless(v)))
            .collect(),
        other => other.clone(),
    }
}

/// One call, the slots it works on, and the tables its save writes.
struct Case {
    name: &'static str,
    tool: &'static str,
    args: Value,
    tables: &'static [&'static str],
    /// The retired rows are purged first, as compaction does, so a restore
    /// writes from its audit snapshot.
    purged: bool,
}

impl Case {
    async fn ask(&self, bank: &Bank) -> Result<Value, ToolError> {
        try_call(&bank.app, self.tool, self.args.clone()).await
    }
}

fn cases() -> Vec<Case> {
    let case = |name, tool, args, tables| Case {
        name,
        tool,
        args,
        tables,
        purged: false,
    };
    let restore = |name, store: &str, src: &str, tables| Case {
        purged: true,
        ..case(
            name,
            "memory_graph_review",
            json!({"action": "restore_slot", "store": store, "src": src}),
            tables,
        )
    };
    let forget = |scope: &str, entity: &str, attribute: Option<&str>| {
        let mut args = json!({"scope": scope, "entity": entity});
        if let Some(a) = attribute {
            args["attribute"] = json!(a);
        }
        args
    };
    let resolve =
        |accept: bool| json!({"entity": "Sample", "attribute": "office", "accept": accept});
    vec![
        case(
            "forget one fact",
            "memory_forget",
            forget("fact", "Sample", Some("port")),
            &["facts"],
        ),
        case(
            "forget every fact of an entity",
            "memory_forget",
            forget("fact", "Sample", None),
            &["facts"],
        ),
        case(
            "forget one world fact",
            "memory_forget",
            forget("world", "Outside", Some("speed")),
            &["world_facts", "store_decisions"],
        ),
        case(
            "forget every world fact of an entity",
            "memory_forget",
            forget("world", "Outside", None),
            &["world_facts", "store_decisions"],
        ),
        case(
            "forget one lesson",
            "memory_forget",
            forget("lesson", "Run the press", Some("order")),
            &["lessons", "store_decisions"],
        ),
        case(
            "forget every lesson of a task",
            "memory_forget",
            forget("lesson", "Run the press", None),
            &["lessons", "store_decisions"],
        ),
        case(
            "accept a contender",
            "memory_fact_resolve",
            resolve(true),
            &["facts", "meta"],
        ),
        case(
            "discard a contender",
            "memory_fact_resolve",
            resolve(false),
            &["facts", "meta"],
        ),
        restore(
            "restore one world fact",
            "world",
            "Gone|speed",
            &["world_facts", "store_decisions"],
        ),
        restore(
            "restore every world fact of an entity",
            "world",
            "Gone",
            &["world_facts", "store_decisions"],
        ),
        restore(
            "restore one lesson",
            "lesson",
            "Old task|order",
            &["lessons", "store_decisions", "edges", "entities"],
        ),
        restore(
            "restore every lesson of a task",
            "lesson",
            "Old task",
            &["lessons", "store_decisions"],
        ),
    ]
}

async fn world(bank: &Bank, entity: &str, attribute: &str, value: &str) {
    bank.call(
        "memory_world_set",
        json!({"entity": entity, "attribute": attribute, "value": value,
               "source_url": "https://example.com/a", "source_quote": "as measured"}),
    )
    .await;
}

/// The same bank for every case: facts, one with a contender beside it,
/// world facts and lessons, live and forgotten ones.
async fn filled(dsn: &str, model: &std::path::Path, purged: bool) -> Bank {
    let bank = Bank::open(dsn, model).await;
    for (attribute, value, origin) in [
        ("port", "9000", "user"),
        ("port", "9001", "user"),
        ("color", "green", "user"),
        ("office", "north", "user"),
        ("office", "south", "agent"),
    ] {
        bank.call(
            "memory_fact_set",
            json!({"entity": "Sample", "attribute": attribute, "value": value, "origin": origin}),
        )
        .await;
    }
    for entity in ["Outside", "Gone"] {
        world(&bank, entity, "speed", "12").await;
        world(&bank, entity, "weight", "7").await;
    }
    for task in ["Run the press", "Old task"] {
        bank.lesson(task, "order", "ink before paper").await;
        bank.lesson(task, "speed", "slow at first").await;
    }
    for (scope, entity) in [("world", "Gone"), ("lesson", "Old task")] {
        bank.call("memory_forget", json!({"scope": scope, "entity": entity}))
            .await;
    }
    if !purged {
        return bank;
    }
    bank.shadow
        .exec(
            "DELETE FROM world_facts WHERE status = 'retired'; \
             DELETE FROM lessons WHERE status = 'retired'",
        )
        .await;
    bank.restart(dsn, model).await
}

/// For every call, each table its save writes, and a refusal at the
/// statement or at COMMIT: the refused call is an error that changes
/// neither memory nor bank, however often it is repeated; the next one
/// answers and saves what an undisturbed call does, and a stop right after
/// it loses nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_repeated_call_after_a_refused_save_does_its_work() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let mut failed = Vec::new();
    for case in cases() {
        let bank = filled(&dsn, &model, case.purged).await;
        let before = bank.rows().await;
        let answer = timeless(&case.ask(&bank).await.unwrap());
        let after = bank.rows().await;
        assert_ne!(before, after, "{}: the control changed nothing", case.name);
        bank.agrees(case.name).await;
        bank.close().await;
        for (i, table) in case.tables.iter().enumerate() {
            // One transaction holds every table's write, so one of them is
            // enough for a refusal at COMMIT.
            for late in [false, true].into_iter().take(if i == 0 { 2 } else { 1 }) {
                let at = format!("{}, {table} refused, late: {late}", case.name);
                let bank = filled(&dsn, &model, case.purged).await;
                let held = bank.memory();
                bank.refuse(table, late).await;
                for _ in 0..2 {
                    if let Ok(v) = case.ask(&bank).await {
                        failed.push(format!("{at}: the refused call answered {v}"));
                    }
                }
                if bank.rows().await != before {
                    failed.push(format!("{at}: the refused call changed the bank"));
                }
                if bank.memory() != held {
                    failed.push(format!("{at}: the refused call changed memory"));
                }
                bank.accept(table).await;
                match case.ask(&bank).await {
                    Ok(v) if timeless(&v) == answer => (),
                    other => failed.push(format!("{at}: the repeat answered {other:?}")),
                }
                let bank = bank.restart(&dsn, &model).await;
                if bank.rows().await != after {
                    failed.push(format!(
                        "{at}: after a stop the bank holds {:#?}, not {after:#?}",
                        bank.rows().await
                    ));
                } else {
                    bank.agrees(&at).await;
                }
                bank.close().await;
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A call that finds nothing answers as it always did and writes nothing,
/// also while another call's failed save still waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_call_that_finds_nothing_writes_nothing() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = filled(&dsn, &model, false).await;
    let tables = ["facts", "world_facts", "lessons", "store_decisions", "meta"];
    for table in tables {
        bank.refuse(table, false).await;
    }
    let mut waits = json!({"entity": "Other", "attribute": "port", "value": "1"});
    try_call(&bank.app, "memory_fact_set", waits.clone())
        .await
        .unwrap_err();
    waits["source_url"] = json!("https://example.com/b");
    try_call(&bank.app, "memory_world_set", waits)
        .await
        .unwrap_err();
    let before = bank.rows().await;
    for scope in ["fact", "world", "lesson"] {
        let out = bank
            .call("memory_forget", json!({"scope": scope, "entity": "Nobody"}))
            .await;
        assert_eq!(out["removed"], 0, "{out}");
        assert_eq!(
            out["note"],
            "Nothing removed: no slot matches this entity/attribute."
        );
    }
    let out = bank
        .call(
            "memory_fact_resolve",
            json!({"entity": "Sample", "attribute": "color", "accept": true}),
        )
        .await;
    assert_eq!(out["reason"], "no_contender", "{out}");
    for (store, src, reason) in [
        ("world", "Outside|speed", "slot_live"),
        ("lesson", "Run the press", "slot_live"),
        ("world", "Nobody", "nothing_retired"),
    ] {
        let args = json!({"action": "restore_slot", "store": store, "src": src});
        let out = bank.call("memory_graph_review", args).await;
        assert_eq!(out["restored"], 0, "{out}");
        assert_eq!(out["reason"], reason, "{out}");
    }
    assert_eq!(bank.rows().await, before);
    // The two that wait are still there for the next save.
    for table in tables {
        bank.accept(table).await;
    }
    assert_eq!(bank.ready.cortex.snapshot().dirty_slots.len(), 1);
    assert_eq!(bank.ready.world.snapshot().dirty_slots.len(), 1);
    bank.close().await;
}

/// What another caller wrote between the refused call and its repeat stays:
/// a restore finds the slot live and records no restore, and a resolve
/// finds the dispute the other caller settled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_repeat_keeps_what_another_caller_wrote_in_between() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = filled(&dsn, &model, true).await;
    let restores = [("world", "Gone|speed"), ("lesson", "Old task|order")]
        .map(|(store, src)| json!({"action": "restore_slot", "store": store, "src": src}));
    let resolve = json!({"entity": "Sample", "attribute": "office", "accept": true});
    let tables = ["facts", "world_facts", "lessons"];
    for table in tables {
        bank.refuse(table, false).await;
    }
    for args in restores.clone() {
        try_call(&bank.app, "memory_graph_review", args)
            .await
            .unwrap_err();
    }
    try_call(&bank.app, "memory_fact_resolve", resolve.clone())
        .await
        .unwrap_err();
    for table in tables {
        bank.accept(table).await;
    }
    world(&bank, "Gone", "speed", "40").await;
    bank.lesson("Old task", "order", "paper before ink").await;
    let mut settled = resolve.clone();
    settled["accept"] = json!(false);
    let out = bank.call("memory_fact_resolve", settled).await;
    assert_eq!(out["resolved"], true, "{out}");
    let before = bank.rows().await;
    for args in restores {
        let out = bank.call("memory_graph_review", args).await;
        assert_eq!(out["reason"], "slot_live", "{out}");
    }
    let out = bank.call("memory_fact_resolve", resolve).await;
    assert_eq!(out["reason"], "no_contender", "{out}");
    assert_eq!(bank.rows().await, before);
    let live = |table: &str| {
        before
            .iter()
            .filter(|r| r.starts_with(table) && r.contains("|current"))
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(live("world_facts: Gone|speed").contains("|40|"));
    assert!(live("lessons: Old task|order").contains("paper before ink"));
    assert!(live("facts: Sample|office").contains("|north|"));
    bank.agrees("after the repeats").await;
    bank.close().await;
}

/// Each call saves its own slots alone: one that another caller's refused
/// write left waiting is neither saved half-done nor forgotten.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_call_leaves_another_callers_unsaved_slot_waiting() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let mut failed = Vec::new();
    for case in cases() {
        let bank = filled(&dsn, &model, case.purged).await;
        for table in ["facts", "world_facts"] {
            bank.refuse(table, false).await;
        }
        let mut other = json!({"entity": "Other", "attribute": "port", "value": "1"});
        try_call(&bank.app, "memory_fact_set", other.clone())
            .await
            .unwrap_err();
        other["source_url"] = json!("https://example.com/b");
        try_call(&bank.app, "memory_world_set", other)
            .await
            .unwrap_err();
        let lesson = crate::stores::cortex::slot_key("Other task", "order");
        bank.ready
            .lessons
            .write(|s| s.dirty_slots.insert(lesson.clone()));
        for table in ["facts", "world_facts"] {
            bank.accept(table).await;
        }
        case.ask(&bank).await.unwrap();
        // A resolve saves the log of every fact change, and so first the
        // facts that wait.
        let resolve = case.tool == "memory_fact_resolve";
        let rows = bank.rows().await;
        let saved = |table: &str| rows.iter().any(|r| r.starts_with(table));
        if saved("facts: Other|") != resolve || saved("world_facts: Other|") {
            failed.push(format!("{}: another caller's slots: {rows:#?}", case.name));
        }
        let other = crate::stores::cortex::slot_key("Other", "port");
        for (store, slots, key) in [
            ("fact", &bank.ready.cortex.snapshot().dirty_slots, &other),
            ("world", &bank.ready.world.snapshot().dirty_slots, &other),
            (
                "lesson",
                &bank.ready.lessons.snapshot().dirty_slots,
                &lesson,
            ),
        ] {
            let waits = Some(key).filter(|_| !(resolve && store == "fact"));
            if !slots.iter().eq(waits) {
                failed.push(format!("{}: waiting {store} slots: {slots:?}", case.name));
            }
        }
        bank.close().await;
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The log of fact changes never names a value that the bank does not hold:
/// a resolve, which saves the whole log, first saves the fact another call
/// could not, and changes nothing while that is still refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_resolve_logs_no_change_that_is_not_saved() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    for accept in [true, false] {
        let bank = filled(&dsn, &model, false).await;
        let before = bank.rows().await;
        let set = json!({"entity": "Sample", "attribute": "port", "value": "9002",
                         "origin": "user"});
        let resolve = json!({"entity": "Sample", "attribute": "office", "accept": accept});
        bank.refuse("facts", false).await;
        try_call(&bank.app, "memory_fact_set", set)
            .await
            .unwrap_err();
        try_call(&bank.app, "memory_fact_resolve", resolve.clone())
            .await
            .unwrap_err();
        assert_eq!(bank.rows().await, before, "accept: {accept}");
        bank.accept("facts").await;
        let out = bank.call("memory_fact_resolve", resolve).await;
        assert_eq!(out["resolved"], true, "{out}");
        let bank = bank.restart(&dsn, &model).await;
        let rows = bank.rows().await;
        let named = |table: &str| {
            rows.iter()
                .any(|r| r.starts_with(table) && r.contains("9002"))
        };
        assert!(
            named("the audit log:") && named("facts: Sample|port|9002|current"),
            "accept: {accept}: {rows:#?}"
        );
        bank.close().await;
    }
}

/// A lesson that a forgotten note already retired in the bank, and that
/// memory has not caught up with, is not retired a second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_lesson_retired_in_the_bank_alone_is_caught_up_with_first() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = filled(&dsn, &model, false).await;
    bank.shadow
        .exec(
            "UPDATE lessons SET status = 'retired', superseded_at = 5, \
             superseded_by_value = 'source_forgotten' \
             WHERE entity = 'Run the press' AND attribute = 'order'",
        )
        .await;
    crate::forget_tools::set_lesson_refresh_pending_for_test();
    // While the lessons cannot be read, a world fact is no concern of theirs.
    let rename = "ALTER TABLE lessons RENAME COLUMN";
    bank.shadow
        .exec(&format!("{rename} superseded_by_value TO unreadable"))
        .await;
    let forget = |entity: &str| json!({"scope": "world", "entity": entity});
    let nobody = try_call(&bank.app, "memory_forget", forget("Nobody")).await;
    let outside = try_call(&bank.app, "memory_forget", forget("Outside")).await;
    bank.shadow
        .exec(&format!("{rename} unreadable TO superseded_by_value"))
        .await;
    assert_eq!(nobody.unwrap()["removed"], 0);
    assert_eq!(outside.unwrap()["removed"], 2);
    let out = bank
        .call(
            "memory_forget",
            json!({"scope": "lesson", "entity": "Run the press"}),
        )
        .await;
    assert_eq!(out["removed"], 1, "{out}");
    let audits = bank.rows().await;
    assert!(
        !audits
            .iter()
            .any(|r| r.starts_with("store_decisions: lesson|run the press|order|")),
        "{audits:#?}"
    );
    bank.agrees("after the forget").await;
    bank.close().await;
}

/// `ask` until it is past its init and in the task that takes the write
/// lock, which the test holds.
async fn waits_for_the_lock<T>(bank: &Bank, ask: &mut (impl Future<Output = T> + Unpin)) {
    let others = bank.ready.writes.running();
    let started = async {
        while bank.ready.writes.running() == others {
            tokio::select! {
                _ = &mut *ask => panic!("the call did not wait"),
                () = tokio::time::sleep(Duration::from_millis(5)) => (),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(60), started)
        .await
        .expect("the call reaches the write lock");
}

/// Compaction purged a slot's last records from memory and its save failed,
/// so the bank still holds them. A forget of the whole entity erases them
/// with the rest. A forget of that slot alone finds nothing, says so and
/// writes nothing: the slot still waits for the next save.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_forget_erases_history_that_waits_to_be_purged() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = filled(&dsn, &model, false).await;
    // What a purge whose save failed leaves: gone here, the slot dirty.
    bank.ready
        .cortex
        .write(|c| c.forget("Sample", Some("color")));
    let before = bank.rows().await;
    let color = |rows: &[String]| {
        let of_slot = rows
            .iter()
            .filter(|r| r.starts_with("facts: Sample|color|"));
        of_slot.count()
    };
    assert_ne!(color(&before), 0, "{before:#?}");
    let slot = json!({"scope": "fact", "entity": "Sample", "attribute": "color"});
    let out = bank.call("memory_forget", slot).await;
    assert_eq!(out["removed"], 0, "{out}");
    assert_eq!(bank.rows().await, before);
    assert_eq!(bank.ready.cortex.snapshot().dirty_slots.len(), 1);

    let entity = json!({"scope": "fact", "entity": "Sample"});
    let out = bank.call("memory_forget", entity).await;
    assert_eq!(out["removed"], 4, "{out}");
    let rows = bank.rows().await;
    assert_eq!(color(&rows), 0, "{rows:#?}");
    bank.agrees("after the forget").await;
    bank.close().await;
}

/// Forgetting a lesson that is not there has nothing to do, so it answers
/// that also while memory cannot catch up with the bank's lessons.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_forgetting_no_lesson_needs_no_catching_up() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = filled(&dsn, &model, false).await;
    crate::forget_tools::set_lesson_refresh_pending_for_test();
    let rename = "ALTER TABLE lessons RENAME COLUMN";
    bank.shadow
        .exec(&format!("{rename} superseded_by_value TO unreadable"))
        .await;
    let forget = |task: &str| json!({"scope": "lesson", "entity": task});
    let none = try_call(&bank.app, "memory_forget", forget("No such task")).await;
    let one = try_call(&bank.app, "memory_forget", forget("Run the press")).await;
    bank.shadow
        .exec(&format!("{rename} unreadable TO superseded_by_value"))
        .await;
    assert_eq!(none.unwrap()["removed"], 0);
    assert!(one.is_err(), "there is a lesson to forget: {one:?}");
    let out = bank.call("memory_forget", forget("Run the press")).await;
    assert_eq!(out["removed"], 2, "{out}");
    bank.close().await;
}

/// The way to the test database, which can lose the answer to a COMMIT:
/// the database takes it, the answer goes nowhere, and once told to, the
/// door drops that connection. Later connections pass.
#[derive(Default)]
struct Door {
    armed: AtomicBool,
    landed: Notify,
    cut: Notify,
}

impl Door {
    /// A door before `dsn`, and the DSN that goes through it.
    async fn before(dsn: &str) -> (Arc<Door>, String) {
        let (head, tail) = dsn.split_once('@').expect("a DSN with a login");
        let (server, name) = tail.split_once('/').expect("a DSN with a database");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let through = format!("{head}@{}/{name}", listener.local_addr().unwrap());
        let door = Arc::new(Door::default());
        let (this, server) = (door.clone(), server.to_string());
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let server = TcpStream::connect(&server).await.unwrap();
                // Or every small message waits for the other side's delayed ACK.
                client.set_nodelay(true).unwrap();
                server.set_nodelay(true).unwrap();
                tokio::spawn(this.clone().carry(client, server));
            }
        });
        (door, through)
    }

    async fn carry(self: Arc<Self>, mut client: TcpStream, mut server: TcpStream) {
        let (mut from_client, mut to_client) = client.split();
        let (mut from_server, mut to_server) = server.split();
        let (mut asked, mut answered) = (vec![0u8; 16384], vec![0u8; 16384]);
        let mut held = false;
        loop {
            tokio::select! {
                n = from_client.read(&mut asked) => {
                    let Ok(n @ 1..) = n else { return };
                    let commit = asked[..n].windows(7).any(|w| w == b"COMMIT\0");
                    held |= commit && self.armed.swap(false, Ordering::SeqCst);
                    if to_server.write_all(&asked[..n]).await.is_err() {
                        return;
                    }
                }
                n = from_server.read(&mut answered) => {
                    let Ok(n @ 1..) = n else { return };
                    if held {
                        self.landed.notify_one();
                        return self.cut.notified().await;
                    }
                    if to_client.write_all(&answered[..n]).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

/// The writer's own session in the database.
async fn backend(ready: &Ready) -> i32 {
    let client = ready.storage.client();
    let row = client.query_one("SELECT pg_backend_pid()", &[]).await;
    row.unwrap().get(0)
}

/// Until both ends of the lost session know that it is gone.
async fn gone(bank: &Bank, pid: i32) {
    let ended = async {
        loop {
            let left = "SELECT count(*) FROM pg_stat_activity WHERE pid = $1";
            let row = bank.shadow.side.query_one(left, &[&pid]).await.unwrap();
            if row.get::<_, i64>(0) == 0 && bank.ready.storage.client().is_closed() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let ended = tokio::time::timeout(Duration::from_secs(60), ended).await;
    ended.expect("the lost session ends");
}

/// A call of [`Pair`]: a tool, `memory_store` with facts promoted, `fold`,
/// the dream's merge of two world facts that say the same, or `lesson`, the
/// lesson the dream draws from an outcome.
struct Ask {
    tool: &'static str,
    args: Value,
}

impl Ask {
    async fn ask(&self, bank: &Bank) -> Result<Value, ToolError> {
        let service = &bank.shadow.service;
        match self.tool {
            "memory_store" => {
                let ready = service.ensure_init_inner().await.map_err(lost)?;
                let mut memory = service.config.memory.clone();
                memory.cortex_auto_promote = true;
                let caller = crate::episodes::Caller::default();
                let args = self.args.as_object().unwrap();
                crate::store::memory_store(service, &ready, &memory, &caller, "fixture", args).await
            }
            "fold" => {
                let ready = service.ensure_init_inner().await.map_err(lost)?;
                let writes = ready.writes.clone();
                let service = service.clone();
                let fold = async move { fold_twins(&service, &ready, false).await };
                match writes.spawn(fold).await.unwrap()? {
                    true => Ok(json!({"folded": true})),
                    false => Err(lost("not folded".into())),
                }
            }
            "lesson" => {
                let ready = service.ensure_init_inner().await.map_err(lost)?;
                let (service, writes) = (service.clone(), ready.writes.clone());
                let lesson = json!({"task": "Run the press", "aspect": "order", "polarity": "+",
                                    "lesson": "paper before ink", "about": "the press",
                                    "outcome": "success", "confidence": 0.8});
                let model = crate::dream::run::preimage_tests::storable_claims::model(
                    json!({"claims": []}),
                    json!({"lessons": [lesson]}),
                );
                let write = async move {
                    let mut memory = service.config.memory.clone();
                    memory.lessons_synthesis_max_signals = 1;
                    let caller = Default::default();
                    crate::dream::lessons::synthesize_lessons(
                        &service, &memory, &ready, &caller, "fixture", &model,
                    )
                    .await
                };
                writes.spawn(write).await.unwrap()
            }
            "outcomes" | "digest" => reads_the_session(bank, self.tool, || ()).await,
            tool => try_call(&bank.app, tool, self.args.clone()).await,
        }
    }

    /// The table its save writes first.
    fn table(&self) -> &'static str {
        let args = self.args.to_string();
        match self.tool {
            "memory_store" => "entries",
            _ if args.contains("substring") => "entries",
            _ if args.contains("world") => "world_facts",
            _ if args.contains("lesson") => "lessons",
            _ => "facts",
        }
    }

    /// Whether it is an undo, whose first COMMIT only admits it: the second
    /// one takes the fact back.
    fn undoes(&self) -> bool {
        self.tool == "memory_dream"
    }
}

fn lost(why: String) -> ToolError {
    crate::fact_set::internal(why)
}

/// The dream's step that has a model read a closed session from memory and
/// saves what it makes of it: an outcome, or a digest. The model says
/// whether it read [`NOTE`]; `asked` runs before each of its answers.
async fn reads_the_session(
    bank: &Bank,
    step: &'static str,
    asked: impl Fn() + Send + 'static,
) -> Result<Value, ToolError> {
    use crate::dream::stages::{generate_digests_stage, infer_outcomes_stage};

    let service = bank.shadow.service.clone();
    let ready = service.ensure_init_inner().await.map_err(lost)?;
    let model = crate::dream::run::preimage_tests::storable_claims::model_that(move |body| {
        asked();
        let read = match body.contains(NOTE) {
            true => "The office note was read.",
            false => "Only the press was read.",
        };
        let outcome = json!({"task": "Clean the press", "outcome": "success", "detail": read});
        (200, json!({"outcomes": [outcome], "digest": read}))
    });
    let writes = ready.writes.clone();
    let run = async move {
        let mut cfg = service.runtime_config().dream.clone();
        cfg.digest_enabled = true;
        match step {
            "digest" => generate_digests_stage(&service, &cfg, &ready, &model).await,
            _ => infer_outcomes_stage(&service, &ready, &model).await,
        }
    };
    writes.spawn(run).await.unwrap()
}

async fn fold_twins(service: &Service, ready: &Ready, judge: bool) -> Result<bool, ToolError> {
    let twins = ["Second twin", "First twin"];
    crate::dream::curation_judge::fold_world_twins(service, ready, twins, judge).await
}

/// An answer, or a refusal the caller reads, in a form a test can compare.
fn said(answer: &Result<Value, ToolError>) -> String {
    match answer {
        Ok(v) => timeless(v).to_string(),
        Err(e) => format!("{e:?}"),
    }
}

/// The refusal of a call that could not read the bank again.
fn unconfirmed(answer: &Result<Value, ToolError>) -> bool {
    matches!(answer, Err(ToolError::Refused { code, detail: Some(d), .. })
        if code == "earlier_save_unconfirmed" && d.contains(" again: the daemon first reads what was saved"))
}

/// Two calls, the second one made while the first is saving.
struct Pair {
    name: String,
    purged: bool,
    first: Ask,
    second: Ask,
}

impl Pair {
    async fn bank(&self, dsn: &str, model: &std::path::Path) -> Bank {
        let mut bank = filled(dsn, model, self.purged).await;
        for member in ["hammer", "saw"] {
            let tool = json!({"entity": "Sample", "attribute": "tools", "member": member});
            bank.call("memory_set_add", tool).await;
        }
        if self.second.tool == "fold" {
            for twin in ["First twin", "Second twin"] {
                world(&bank, twin, "pace", "40").await;
            }
            let service = &bank.shadow.service;
            assert!(fold_twins(service, &bank.ready, true).await.unwrap());
            // A save the database refused, which still waits.
            bank.refuse("world_facts", false).await;
            let set = json!({"entity": "Outside", "attribute": "speed", "value": "13",
                             "source_url": "https://example.com/b"});
            try_call(&bank.app, "memory_world_set", set)
                .await
                .unwrap_err();
            bank.accept("world_facts").await;
        }
        if self.first.undoes() {
            dream_run(&bank).await;
            behind()[1].body(&bank).await.unwrap();
        }
        if self.second.tool == "lesson" {
            bank.shadow
                .exec(
                    "INSERT INTO outcome_signals (task, outcome, detail, polarity, origin, \
                     created_at) SELECT 'Run the press', 'success', detail, '+', 'agent', \
                     extract(epoch FROM now()) - age FROM (VALUES ('paper first', 60), \
                     ('ink last', 30)) AS s (detail, age)",
                )
                .await;
        }
        if matches!(self.second.tool, "outcomes" | "digest") {
            for text in [NOTE, "the press was cleaned"] {
                let note = json!({"text": text, "source": "fixture"});
                bank.call("memory_store", note).await;
            }
            bank.shadow
                .exec(
                    "INSERT INTO episodes (id, title, started_at, ended_at, session_key) VALUES \
                     ('closed', 'a closed session', 1000, 2000, 'closed'); \
                     UPDATE entries SET episode_id = 'closed'",
                )
                .await;
            bank = bank.restart(dsn, model).await;
        }
        if self.second.args["substring"] == NOTE && self.first.tool != "memory_store" {
            let note = json!({"text": NOTE, "source": "fixture"});
            bank.call("memory_store", note).await;
            // The note alone backs the disputed fact.
            let id = bank.ready.bank.read().unwrap().entries.last().unwrap().id;
            let backs = format!("entry:{id}");
            bank.shadow
                .exec(&format!(
                    "UPDATE facts SET provenance = '[\"{backs}\"]' WHERE value = 'north'"
                ))
                .await;
            bank.ready.cortex.write(|c| {
                let north = c.records.iter_mut().find(|r| r.value == "north");
                north.unwrap().provenance = vec![backs];
            });
        }
        bank
    }
}

const NOTE: &str = "the note about the office";

fn pairs() -> Vec<Pair> {
    let ask = |tool, args| Ask { tool, args };
    let forget = |scope: &str, entity: &str, attribute: &str| {
        let args = json!({"scope": scope, "entity": entity, "attribute": attribute});
        ask("memory_forget", args)
    };
    let forget_note = || {
        let args = json!({"scope": "memory", "substring": NOTE});
        ask("memory_forget", args)
    };
    let restore = |store: &str, src: &str| {
        let args = json!({"action": "restore_slot", "store": store, "src": src});
        ask("memory_graph_review", args)
    };
    let sample = |tool, attribute: &str, key: &str, value: &str| {
        let mut args = json!({"entity": "Sample", "attribute": attribute, key: value});
        if tool == "memory_fact_set" {
            args["origin"] = json!("user");
        }
        ask(tool, args)
    };
    let note = || ask("memory_store", json!({"text": NOTE, "source": "fixture"}));
    let pair = |name: &str, first, second| Pair {
        name: name.into(),
        purged: false,
        first,
        second,
    };
    // Each call once: that of a whole entity saves the same way.
    let mut all: Vec<Pair> = cases()
        .into_iter()
        .filter(|c| !c.name.contains(" every "))
        .map(|c| Pair {
            name: format!("{}, twice", c.name),
            purged: c.purged,
            first: ask(c.tool, c.args.clone()),
            second: ask(c.tool, c.args),
        })
        .collect();
    all.extend([
        pair(
            "a fact set after its forget",
            forget("fact", "Sample", "port"),
            sample("memory_fact_set", "port", "value", "9002"),
        ),
        pair(
            "a fact set after another fact's forget",
            forget("fact", "Sample", "port"),
            sample("memory_fact_set", "size", "value", "fifty feet"),
        ),
        pair(
            "a fact set after the undo of the dream that wrote it",
            ask("memory_dream", json!({"action": "rollback", "run_id": 1})),
            sample("memory_fact_set", "size", "value", "fifty feet"),
        ),
        pair(
            "a member added after the list's forget",
            forget("fact", "Sample", "tools"),
            sample("memory_set_add", "tools", "member", "chisel"),
        ),
        pair(
            "a member removed after the list's forget",
            forget("fact", "Sample", "tools"),
            sample("memory_set_remove", "tools", "member", "saw"),
        ),
        pair(
            "a single value set after a list's forget",
            forget("fact", "Sample", "tools"),
            sample("memory_fact_set", "tools", "value", "a hammer"),
        ),
        pair(
            "a world fact set after its forget",
            forget("world", "Outside", "speed"),
            ask(
                "memory_world_set",
                json!({"entity": "Outside", "attribute": "speed", "value": "13",
                       "source_url": "https://example.com/b"}),
            ),
        ),
        pair(
            "a note that states a fact after its forget",
            forget("fact", "Sample", "port"),
            ask(
                "memory_store",
                json!({"text": "sample port: 9002", "source": "fixture"}),
            ),
        ),
        pair(
            "a note deleted after the fact it does not back was accepted",
            ask(
                "memory_fact_resolve",
                json!({"entity": "Sample", "attribute": "office", "accept": true}),
            ),
            forget_note(),
        ),
        pair(
            "a world fact's forget after its restore",
            restore("world", "Gone|speed"),
            forget("world", "Gone", "speed"),
        ),
        pair(
            "a lesson's forget after its restore",
            restore("lesson", "Old task|order"),
            forget("lesson", "Old task", "order"),
        ),
        pair(
            "a world fact's restore after its forget",
            forget("world", "Outside", "speed"),
            restore("world", "Outside|speed"),
        ),
        pair(
            "a contender accepted after the slot's forget",
            forget("fact", "Sample", "office"),
            ask(
                "memory_fact_resolve",
                json!({"entity": "Sample", "attribute": "office", "accept": true}),
            ),
        ),
        pair(
            "a member added after a single value's forget",
            forget("fact", "Sample", "port"),
            sample("memory_set_add", "port", "member", "9002"),
        ),
        pair(
            "a dream's merge after a world fact's forget",
            forget("world", "Outside", "speed"),
            ask("fold", Value::Null),
        ),
        pair(
            "a dream's lesson after the lesson's forget",
            forget("lesson", "Run the press", "order"),
            ask("lesson", Value::Null),
        ),
        pair(
            "a dream's outcome after a note's forget",
            forget_note(),
            ask("outcomes", Value::Null),
        ),
        pair(
            "a dream's digest after a note's forget",
            forget_note(),
            ask("digest", Value::Null),
        ),
        pair(
            "a fact set after another value of it",
            sample("memory_fact_set", "size", "value", "forty feet"),
            sample("memory_fact_set", "size", "value", "fifty feet"),
        ),
        pair(
            "a member added after another one",
            sample("memory_set_add", "tools", "member", "chisel"),
            sample("memory_set_add", "tools", "member", "plane"),
        ),
        pair(
            "a member removed after another one was added",
            sample("memory_set_add", "tools", "member", "chisel"),
            sample("memory_set_remove", "tools", "member", "saw"),
        ),
        pair(
            "a world fact set after its restore",
            restore("world", "Gone|speed"),
            ask(
                "memory_world_set",
                json!({"entity": "Gone", "attribute": "speed", "value": "13",
                       "source_url": "https://example.com/b"}),
            ),
        ),
        pair(
            "a note corrected after its store",
            note(),
            ask(
                "memory_supersede",
                json!({"old_text": NOTE, "new_text": "the office moved south"}),
            ),
        ),
        pair(
            "a note merged after its store",
            note(),
            ask(
                "memory_consolidate",
                json!({"replaces": [NOTE], "new_text": "the office moved south"}),
            ),
        ),
    ]);
    all
}

/// The bank's rows without the ids of notes, which differ from run to run,
/// the notes, and the outcomes with whether a lesson was made of them.
async fn rows_and_notes(bank: &Bank) -> Vec<String> {
    let id = regex::Regex::new(r"entry[: ]\d+").unwrap();
    let mut out: Vec<String> = bank
        .rows()
        .await
        .iter()
        .map(|r| id.replace_all(r, "entry:n").into_owned())
        .collect();
    let notes = "SELECT 'note: ' || text FROM entries ORDER BY text";
    let notes = bank.shadow.side.query(notes, &[]).await.unwrap();
    out.extend(notes.iter().map(|r| r.get::<_, String>(0)));
    let outcomes = "SELECT concat_ws('|', 'outcome: ' || task, detail, consumed_at IS NOT NULL) \
                    FROM outcome_signals";
    let outcomes = bank.shadow.side.query(outcomes, &[]).await.unwrap();
    out.extend(outcomes.iter().map(|r| r.get::<_, String>(0)));
    out.sort();
    out
}

/// The connection is cut after the database took a COMMIT and before its
/// answer arrived, while another call is made. A call that already waited
/// holds the lost connection: it cannot read the bank again, says so and
/// saves nothing, and made again it does its work. A call that gets the new connection before
/// the first one has even heard of the loss reads the bank again and does
/// its work at once. Either way the bank is that of the two calls made one
/// after the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_call_during_a_lost_commit_answer_never_works_from_old_memory() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let (door, through) = Door::before(&dsn).await;
    let mut failed = Vec::new();
    // A dream's lesson reads the database first, and fails there. The first
    // COMMIT of an undo saves no fact.
    let cut = |p: &&Pair| p.second.tool != "lesson" && !p.first.undoes();
    for pair in pairs().iter().filter(cut) {
        // One after the other, undisturbed.
        let bank = pair.bank(&dsn, &model).await;
        let before = rows_and_notes(&bank).await;
        pair.first.ask(&bank).await.unwrap();
        let between = rows_and_notes(&bank).await;
        assert_ne!(
            before, between,
            "{}: the control changed nothing",
            pair.name
        );
        let answer = timeless(&pair.second.ask(&bank).await.unwrap());
        let after = rows_and_notes(&bank).await;
        // A deleted note leaves the slots it was a source of waiting.
        let waiting = bank.waiting();
        bank.close().await;

        for reconnects in [false, true] {
            let at = format!("{}, on the new connection: {reconnects}", pair.name);
            let bank = pair.bank(&through, &model).await;
            let pid = backend(&bank.ready).await;
            let heard = crate::txn::unheard::arm();
            door.armed.store(true, Ordering::SeqCst);
            let mut first = Box::pin(pair.first.ask(&bank));
            waits_for_the_lock(&bank, &mut first).await;
            let landed = tokio::time::timeout(Duration::from_secs(60), door.landed.notified());
            landed.await.expect("the COMMIT reaches the database");
            // The first call holds the write lock until it has heard.
            assert!(bank.ready.write.try_lock().is_err(), "{at}");
            let mut second = Box::pin(pair.second.ask(&bank));
            if !reconnects {
                waits_for_the_lock(&bank, &mut second).await;
            }
            door.cut.notify_one();
            gone(&bank, pid).await;
            if reconnects {
                // Until it waits for the first call, be it to read the bank
                // or, wrongly, to write.
                while bank.ready.writes.running() < 2 && !crate::txn::commit_outcome_unknown() {
                    tokio::select! {
                        out = &mut second => panic!("{at}: it did not wait: {out:?}"),
                        () = tokio::time::sleep(Duration::from_millis(5)) => (),
                    }
                }
            }
            drop(heard);
            let (first, second) = tokio::join!(first, second);
            if let Ok(v) = first {
                failed.push(format!("{at}: the call that lost its answer gave {v}"));
            }
            if reconnects {
                match second {
                    Ok(v) if timeless(&v) == answer => (),
                    other => failed.push(format!("{at}: answered {other:?}, not {answer}")),
                }
            } else {
                if !unconfirmed(&second) {
                    failed.push(format!("{at}: answered {second:?}"));
                }
                let held = rows_and_notes(&bank).await;
                if held != between {
                    failed.push(format!("{at}: holds {held:#?}, not {between:#?}"));
                }
                match pair.second.ask(&bank).await {
                    Ok(v) if timeless(&v) == answer => (),
                    other => failed.push(format!("{at}: the repeat gave {other:?}, not {answer}")),
                }
            }
            let held = rows_and_notes(&bank).await;
            if held != after {
                failed.push(format!("{at}: in the end {held:#?}, not {after:#?}"));
            }
            if let Some(how) = bank.differs().await {
                failed.push(format!("{at}: in the end {how}"));
            }
            if bank.waiting() != waiting {
                failed.push(format!("{at}: waits {:?}, not {waiting:?}", bank.waiting()));
            }
            bank.close().await;
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The COMMIT of a save landed, its answer was lost and the connection
/// lives, while another call waits for the write lock that the save holds
/// (#2730). Every tool then reads what the bank holds before it chooses: it
/// answers and leaves what the two calls one after the other do, also after
/// a restart. When the bank cannot be read it changes nothing and says so,
/// and the same call made again does its work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_call_behind_a_landed_save_works_from_what_it_saved() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let mut failed = Vec::new();
    for pair in pairs() {
        let bank = pair.bank(&dsn, &model).await;
        pair.first.ask(&bank).await.unwrap();
        let between = rows_and_notes(&bank).await;
        let answer = said(&pair.second.ask(&bank).await);
        let after = rows_and_notes(&bank).await;
        bank.close().await;

        for unreadable in [false, true] {
            let at = format!("{}, the bank unreadable: {unreadable}", pair.name);
            let mut bank = pair.bank(&dsn, &model).await;
            let memory = (bank.memory(), notes_in_memory(&bank));
            let heard = crate::txn::unheard::arm();
            crate::txn::lost_answer::arm(if pair.first.undoes() { 2 } else { 1 });
            let mut first = Box::pin(pair.first.ask(&bank));
            waits_for_the_lock(&bank, &mut first).await;
            let landed = async {
                while rows_and_notes(&bank).await != between {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let landed = tokio::time::timeout(Duration::from_secs(60), landed).await;
            landed.expect("the first call's COMMIT lands");
            assert!(bank.ready.write.try_lock().is_err(), "{at}");
            let mut second = Box::pin(pair.second.ask(&bank));
            waits_for_the_lock(&bank, &mut second).await;
            let held = (bank.memory(), notes_in_memory(&bank));
            let fails = &bank.shadow.service.reread_fails;
            fails.store(unreadable, Ordering::SeqCst);
            drop(heard);
            let (first, mut out) = tokio::join!(first, second);
            // An undo answers that it has not finished.
            if let Ok(v) = first
                && v["finished"] != json!(false)
            {
                failed.push(format!("{at}: the call that lost its answer gave {v}"));
            }
            if unreadable {
                if !unconfirmed(&out) {
                    failed.push(format!("{at}: answered {out:?}"));
                }
                if rows_and_notes(&bank).await != between {
                    failed.push(format!("{at}: the refused call changed the bank"));
                }
                // A failed restore takes its own change back.
                if ![memory, held].contains(&(bank.memory(), notes_in_memory(&bank))) {
                    failed.push(format!("{at}: the refused call changed memory"));
                }
                out = pair.second.ask(&bank).await;
            }
            if said(&out) != answer {
                failed.push(format!("{at}: answered {out:?}, not {answer}"));
            }
            for restarted in [false, true] {
                let rows = rows_and_notes(&bank).await;
                if rows != after {
                    let how = apart(&rows, &after);
                    failed.push(format!("{at}, restarted: {restarted}: the bank {how}"));
                }
                if let Err(how) = memory_is_the_bank(&bank).await {
                    failed.push(format!("{at}, restarted: {restarted}: {how}"));
                }
                if restarted {
                    break;
                }
                bank = bank.restart(&dsn, &model).await;
            }
            bank.close().await;
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A forget is cut off after its COMMIT while the model writes a digest from
/// the forgotten note, and no other call comes. The digest is not saved, and
/// when the bank cannot be read the dream says so. The next dream writes one
/// without the note.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_digest_is_not_saved_from_a_note_forgotten_meanwhile() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let pairs = pairs();
    let pair = pairs.iter().find(|p| p.second.tool == "digest").unwrap();
    let digests = async |bank: &Bank| {
        let mut rows = rows_and_notes(bank).await;
        rows.retain(|r| r.contains("Session digest"));
        rows
    };
    for unreadable in [false, true] {
        let bank = pair.bank(&dsn, &model).await;
        let (asked, mut waits) = tokio::sync::mpsc::unbounded_channel();
        let (answer, answers) = std::sync::mpsc::channel::<()>();
        let mut digest = Box::pin(reads_the_session(&bank, "digest", move || {
            let _ = asked.send(());
            let _ = answers.recv();
        }));
        tokio::select! {
            _ = waits.recv() => {}
            out = &mut digest => panic!("the model was not asked: {out:?}"),
        }
        crate::txn::lost_answer::arm(1);
        pair.first.ask(&bank).await.unwrap_err();
        let fails = &bank.shadow.service.reread_fails;
        fails.store(unreadable, Ordering::SeqCst);
        drop(answer);
        let out = digest.await;
        assert_eq!(unconfirmed(&out), unreadable, "{out:?}");
        let none: [String; 0] = [];
        assert_eq!(digests(&bank).await, none, "{out:?}");
        // A refused dream leaves memory to the next call that reads the bank.
        if !unreadable {
            memory_is_the_bank(&bank).await.unwrap();
        }
        pair.second.ask(&bank).await.unwrap();
        let saved = digests(&bank).await;
        assert!(
            matches!(&saved[..], [d] if d.contains("Only the press was read.")),
            "{saved:?}"
        );
        memory_is_the_bank(&bank).await.unwrap();
        bank.close().await;
    }
}

/// The database refuses a COMMIT on a connection that lives: nothing was
/// saved and memory was not changed, so a call that already waited decides
/// from the truth and does its work as if the refused one had never been.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_waiting_call_does_its_work_after_a_refused_commit() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let mut failed = Vec::new();
    // The first test covers a refused call that is made again. The first
    // COMMIT of an undo saves no fact.
    let refused = |p: &&Pair| !p.name.ends_with(", twice") && !p.first.undoes();
    for pair in pairs().iter().filter(refused) {
        let at = &pair.name;
        let mut bank = pair.bank(&dsn, &model).await;
        // The refused COMMIT has the bank read again, and an edit whose own
        // save had failed before goes with what memory held.
        if !bank.waiting().is_empty() {
            bank = bank.restart(&dsn, &model).await;
        }
        let answer = said(&pair.second.ask(&bank).await);
        let after = rows_and_notes(&bank).await;
        // A deleted note leaves the slots it was a source of waiting.
        let waiting = bank.waiting();
        bank.close().await;

        let bank = pair.bank(&dsn, &model).await;
        let table = pair.first.table();
        // A sequence is not rolled back: exactly the first COMMIT is refused.
        bank.shadow
            .exec(&format!(
                "DROP SEQUENCE IF EXISTS refusals; CREATE SEQUENCE refusals; \
                 CREATE OR REPLACE FUNCTION refuse_once() RETURNS trigger \
                 LANGUAGE plpgsql AS $$ BEGIN IF nextval('refusals') = 1 THEN \
                 RAISE EXCEPTION 'refused once'; END IF; RETURN NULL; END $$; \
                 CREATE CONSTRAINT TRIGGER refuse_late AFTER INSERT OR UPDATE OR \
                 DELETE ON {table} DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
                 EXECUTE FUNCTION refuse_once()"
            ))
            .await;
        // The first call has the write lock before the second one asks: it
        // stops there until it hears of the refusal.
        let heard = crate::txn::unheard::arm();
        let mut first = Box::pin(pair.first.ask(&bank));
        waits_for_the_lock(&bank, &mut first).await;
        let holds = async {
            while bank.ready.write.try_lock().is_ok() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let holds = tokio::time::timeout(Duration::from_secs(60), holds).await;
        holds.expect("the first call takes the write lock");
        let mut second = Box::pin(pair.second.ask(&bank));
        waits_for_the_lock(&bank, &mut second).await;
        drop(heard);
        let (first, second) = tokio::join!(first, second);
        if let Ok(v) = first {
            failed.push(format!("{at}: the refused call gave {v}"));
        }
        if said(&second) != answer {
            failed.push(format!("{at}: answered {second:?}, not {answer}"));
        }
        bank.accept(table).await;
        let held = rows_and_notes(&bank).await;
        if held != after {
            failed.push(format!("{at}: holds {held:#?}, not {after:#?}"));
        }
        if let Some(how) = bank.differs().await {
            failed.push(format!("{at}: {how}"));
        }
        if bank.waiting() != waiting {
            failed.push(format!("{at}: waits {:?}, not {waiting:?}", bank.waiting()));
        }
        bank.close().await;
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A forget, and a save before it that touches what the forget covers.
struct Behind {
    name: &'static str,
    /// As [`Case::purged`].
    purged: bool,
    save: Ask,
    forget: Ask,
    /// What the forget must leave of the saved value: nothing in any
    /// current state.
    saved: &'static str,
}

/// For each scope a save that memory shows only once its COMMIT is
/// confirmed: a dream's fact ([`Behind::body`]), a restore from the audit
/// row, a note.
fn behind() -> Vec<Behind> {
    let case = |name, tool, args, forget, saved| Behind {
        name,
        purged: tool == "memory_graph_review",
        save: Ask { tool, args },
        forget: Ask {
            tool: "memory_forget",
            args: forget,
        },
        saved,
    };
    let set = |entity: &str| json!({"entity": entity, "attribute": "size", "value": "forty feet"});
    let restore =
        |store: &str, src: &str| json!({"action": "restore_slot", "store": store, "src": src});
    vec![
        case(
            "a second fact of the entity",
            "memory_fact_set",
            set("Sample"),
            json!({"scope": "fact", "entity": "Sample"}),
            "facts: Sample|size|forty feet|current",
        ),
        case(
            "the only fact of the slot",
            "memory_fact_set",
            set("Sample"),
            json!({"scope": "fact", "entity": "Sample", "attribute": "size"}),
            "facts: Sample|size|forty feet|current",
        ),
        case(
            "a world fact",
            "memory_graph_review",
            restore("world", "Gone|speed"),
            json!({"scope": "world", "entity": "Gone"}),
            "world_facts: Gone|speed|12|current",
        ),
        case(
            "a lesson",
            "memory_graph_review",
            restore("lesson", "Old task|order"),
            json!({"scope": "lesson", "entity": "Old task"}),
            "lessons: Old task|order|ink before paper|current",
        ),
        case(
            "a note",
            "memory_store",
            json!({"text": NOTE, "source": "fixture"}),
            json!({"scope": "memory", "substring": NOTE}),
            "note: the note about the office",
        ),
    ]
}

/// The run of the dream that writes the fact of [`Behind::body`].
async fn dream_run(bank: &Bank) {
    bank.shadow
        .exec(
            "DELETE FROM dream_runs; INSERT INTO dream_runs (id, started_at, cursor_before, \
             status) VALUES (1, 1000, 0, 'committed')",
        )
        .await;
}

impl Behind {
    async fn bank(&self, dsn: &str, model: &std::path::Path) -> Bank {
        let bank = filled(dsn, model, self.purged).await;
        dream_run(&bank).await;
        bank
    }

    /// The save's own body, which a caller can drop part way: the tools run
    /// theirs in a task that outlives the caller. The fact is written as a
    /// dream writes it, since the tool's own write shows in memory first.
    fn body(&self, bank: &Bank) -> impl Future<Output = Result<Value, ToolError>> + use<> {
        let (service, ready) = (bank.shadow.service.clone(), bank.ready.clone());
        let (tool, args) = (self.save.tool, self.save.args.as_object().unwrap().clone());
        async move {
            let caller = crate::episodes::Caller::default();
            match tool {
                "memory_store" => {
                    let memory = &service.config.memory;
                    crate::store::store_body(&service, &ready, memory, &caller, "fixture", &args)
                        .await
                }
                "memory_fact_set" => {
                    let text = |key: &str| args[key].as_str().unwrap();
                    let (entity, attribute, value) =
                        (text("entity"), text("attribute"), text("value"));
                    let mut a = crate::fact_set::CortexWriteArgs::new(entity, attribute, value);
                    a.dream = true;
                    a.journal = Some(crate::dream::run::journal::Journal::of_claim(
                        1, entity, attribute, value,
                    ));
                    crate::fact_set::cortex_write(&service, &ready, &caller, "fixture".into(), a)
                        .await
                }
                _ => {
                    use crate::graph_review_tools::slots;
                    let plan = slots::plan("restore_slot", &args).unwrap();
                    let ws = ready.write.lock().await;
                    slots::run(&service, &ready, &ws, &caller, "fixture", plan).await
                }
            }
        }
    }
}

/// The notes in memory, as [`rows_and_notes`] names them in the bank.
fn notes_in_memory(bank: &Bank) -> Vec<String> {
    let held = bank.ready.bank.read().unwrap();
    let mut out: Vec<String> = held
        .entries
        .iter()
        .map(|e| format!("note: {}", e.text.as_str()))
        .collect();
    out.sort();
    out
}

/// What `rows` holds beside `expected`, and what it lacks.
fn apart(rows: &[String], expected: &[String]) -> String {
    let without = |a: &[String], b: &[String]| -> Vec<String> {
        a.iter().filter(|r| !b.contains(r)).cloned().collect()
    };
    let (more, less) = (without(rows, expected), without(expected, rows));
    format!("also holds {more:?} and lacks {less:?}")
}

/// Memory holds the bank's facts, world facts, lessons and notes.
async fn memory_is_the_bank(bank: &Bank) -> Result<(), String> {
    if let Some(how) = bank.differs().await {
        return Err(how);
    }
    let mut stored = rows_and_notes(bank).await;
    stored.retain(|r| r.starts_with("note: "));
    let held = notes_in_memory(bank);
    match held == stored {
        true => Ok(()),
        false => Err(format!("memory holds {held:?}, the bank {stored:?}")),
    }
}

/// A save is dropped after the database took its COMMIT and before memory
/// shows it, while a forget waits for the write lock that the save holds
/// (#2778). The forget covers what was saved: it answers and leaves what the
/// two calls one after the other do, also after a restart. When the bank
/// cannot be read again it changes nothing and says so, and the same call
/// made again does all of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_forget_behind_a_cut_off_save_misses_nothing() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let mut failed = Vec::new();
    for case in behind() {
        let bank = case.bank(&dsn, &model).await;
        case.body(&bank).await.unwrap();
        let saved = rows_and_notes(&bank).await;
        let shown = |rows: &[String]| rows.iter().any(|r| r.starts_with(case.saved));
        assert!(shown(&saved), "{}: {saved:#?}", case.name);
        let answer = timeless(&case.forget.ask(&bank).await.unwrap());
        let after = rows_and_notes(&bank).await;
        assert!(!shown(&after), "{}: {after:#?}", case.name);
        bank.close().await;

        for unreadable in [false, true] {
            let at = format!("{}, the bank unreadable: {unreadable}", case.name);
            let mut bank = case.bank(&dsn, &model).await;
            let held = (bank.memory(), notes_in_memory(&bank));
            let (landed, _) = crate::dream::rollback::gap::install("commit-reply");
            let mut save = Box::pin(case.body(&bank));
            tokio::select! {
                out = &mut save => panic!("{at}: the save was not held: {out:?}"),
                () = landed.notified() => (),
            }
            assert!(bank.ready.write.try_lock().is_err(), "{at}");
            assert_eq!(rows_and_notes(&bank).await, saved, "{at}: it landed");
            let mut forget = Box::pin(case.forget.ask(&bank));
            waits_for_the_lock(&bank, &mut forget).await;
            bank.shadow
                .service
                .reread_fails
                .store(unreadable, Ordering::SeqCst);
            assert!(!crate::txn::commit_outcome_unknown(), "{at}");
            drop(save);
            let mut out = forget.await;
            if unreadable {
                if !unconfirmed(&out) {
                    failed.push(format!("{at}: answered {out:?}"));
                }
                if rows_and_notes(&bank).await != saved {
                    failed.push(format!("{at}: the refused forget changed the bank"));
                }
                if (bank.memory(), notes_in_memory(&bank)) != held {
                    failed.push(format!("{at}: the refused forget changed memory"));
                }
                out = case.forget.ask(&bank).await;
            }
            match out {
                Ok(v) if timeless(&v) == answer => (),
                other => failed.push(format!("{at}: answered {other:?}, not {answer}")),
            }
            // The next call, whatever it is.
            bank.call(
                "memory_fact_get",
                json!({"entity": "Sample", "attribute": "size"}),
            )
            .await;
            for restarted in [false, true] {
                let rows = rows_and_notes(&bank).await;
                if rows != after {
                    failed.push(format!(
                        "{at}, restarted: {restarted}: the bank {}",
                        apart(&rows, &after)
                    ));
                }
                if let Err(how) = memory_is_the_bank(&bank).await {
                    failed.push(format!("{at}, restarted: {restarted}: {how}"));
                }
                if restarted {
                    break;
                }
                bank = bank.restart(&dsn, &model).await;
            }
            bank.close().await;
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// While a forget behind a cut-off save reads the bank again, memory is still
/// the old one: a call made then waits, and answers and leaves what it would
/// after the calls before it, one after the other. So it does when that read
/// fails and the forget changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_call_during_a_forgets_reread_is_not_served_old_memory() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let slot = json!({"entity": "Sample", "attribute": "size"});
    let read = || Ask {
        tool: "memory_fact_get",
        args: slot.clone(),
    };
    let write = || Ask {
        tool: "memory_fact_set",
        args: json!({"entity": "Sample", "attribute": "size", "value": "fifty feet"}),
    };
    let case = behind().remove(1);
    assert_eq!(case.forget.args["attribute"], slot["attribute"]);
    // An entity's id comes from a sequence and differs from run to run.
    let plain = |v: &Value| {
        let mut v = timeless(v);
        if let Some(entity) = v.get_mut("entity_ref").and_then(Value::as_object_mut) {
            entity.remove("entity_id");
        }
        v
    };
    let mut failed = Vec::new();
    for (unreadable, third) in [
        (false, read()),
        (false, write()),
        (true, read()),
        (true, write()),
    ] {
        let at = format!("{}, the bank unreadable: {unreadable}", third.tool);
        let bank = case.bank(&dsn, &model).await;
        case.body(&bank).await.unwrap();
        if !unreadable {
            case.forget.ask(&bank).await.unwrap();
        }
        let answer = plain(&third.ask(&bank).await.unwrap());
        let after = rows_and_notes(&bank).await;
        bank.close().await;

        let bank = case.bank(&dsn, &model).await;
        let (landed, _) = crate::dream::rollback::gap::install("commit-reply");
        let mut save = Box::pin(case.body(&bank));
        tokio::select! {
            out = &mut save => panic!("{at}: the save was not held: {out:?}"),
            () = landed.notified() => (),
        }
        let mut forget = Box::pin(case.forget.ask(&bank));
        waits_for_the_lock(&bank, &mut forget).await;
        let service = bank.shadow.service.clone();
        let (reached, read_done) = tokio::sync::oneshot::channel();
        let (go, released) = tokio::sync::oneshot::channel();
        *service.reread_gate.lock().unwrap() = Some((reached, released));
        service.reread_fails.store(unreadable, Ordering::SeqCst);
        drop(save);
        tokio::select! {
            out = &mut forget => panic!("{at}: the forget read nothing again: {out:?}"),
            reached = read_done => reached.unwrap(),
        }
        // Nothing of what was read is in memory yet.
        if !crate::txn::commit_outcome_unknown() {
            failed.push(format!("{at}: the doubt ended before memory was right"));
        }
        // It cannot answer before the forget goes on, however long this waits.
        let mut third = Box::pin(third.ask(&bank));
        let early = tokio::time::timeout(Duration::from_secs(2), &mut third).await;
        go.send(()).unwrap();
        let (forget, third) = match early {
            Ok(early) => {
                drop(third);
                failed.push(format!("{at}: answered from old memory: {early:?}"));
                (forget.await, early)
            }
            Err(_) => tokio::join!(forget, third),
        };
        match &forget {
            Ok(_) if !unreadable => (),
            Err(ToolError::Refused { code, .. })
                if unreadable && code == "earlier_save_unconfirmed" => {}
            other => failed.push(format!("{at}: the forget answered {other:?}")),
        }
        match third {
            Ok(v) if plain(&v) == answer => (),
            other => failed.push(format!("{at}: answered {other:?}, not {answer}")),
        }
        let rows = rows_and_notes(&bank).await;
        if rows != after {
            failed.push(format!("{at}: the bank {}", apart(&rows, &after)));
        }
        if let Err(how) = memory_is_the_bank(&bank).await {
            failed.push(format!("{at}: {how}"));
        }
        bank.close().await;
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Behind a save that succeeded, or that the database refused before its
/// COMMIT, a call goes through as it always did, and the bank is not read
/// again: memory is known to be right. Every forget of [`behind`], and each
/// other tool once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_call_behind_an_ordinary_save_reads_nothing_again() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let mut failed = Vec::new();
    let mut seen = HashSet::from(["memory_forget"]);
    let others = pairs()
        .into_iter()
        .filter(|p| !p.name.ends_with(", twice") && seen.insert(p.second.tool));
    let forgets = behind().into_iter().map(|b| Pair {
        name: b.name.into(),
        purged: b.purged,
        first: b.save,
        second: b.forget,
    });
    for case in forgets.chain(others) {
        let table = case.first.table();
        // Exactly the first write is refused: a sequence is not rolled back.
        let refuse_once = async |bank: &Bank| {
            bank.shadow
                .exec(&format!(
                    "DROP SEQUENCE IF EXISTS refusals; CREATE SEQUENCE refusals; \
                     CREATE OR REPLACE FUNCTION refuse_once() RETURNS trigger \
                     LANGUAGE plpgsql AS $$ BEGIN IF nextval('refusals') = 1 THEN \
                     RAISE EXCEPTION 'refused once'; END IF; \
                     IF TG_OP = 'DELETE' THEN RETURN OLD; END IF; RETURN NEW; END $$; \
                     DROP TRIGGER IF EXISTS refuse ON {table}; \
                     CREATE TRIGGER refuse BEFORE INSERT OR UPDATE OR DELETE ON {table} \
                     FOR EACH ROW EXECUTE FUNCTION refuse_once()"
                ))
                .await;
        };
        for refused in [false, true] {
            let at = format!("{}, its save refused: {refused}", case.name);
            let bank = case.bank(&dsn, &model).await;
            if refused {
                refuse_once(&bank).await;
            }
            assert_eq!(case.first.ask(&bank).await.is_err(), refused, "{at}");
            let answer = said(&case.second.ask(&bank).await);
            let after = rows_and_notes(&bank).await;
            bank.accept(table).await;
            bank.close().await;

            let bank = case.bank(&dsn, &model).await;
            if refused {
                refuse_once(&bank).await;
            }
            // The save stops at its table, with the write lock in its hands.
            bank.shadow
                .exec(&format!(
                    "BEGIN; LOCK TABLE {table} IN SHARE ROW EXCLUSIVE MODE"
                ))
                .await;
            let mut save = Box::pin(case.first.ask(&bank));
            waits_for_the_lock(&bank, &mut save).await;
            let holds = async {
                while bank.ready.write.try_lock().is_ok() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let holds = tokio::time::timeout(Duration::from_secs(60), holds).await;
            holds.expect("the save takes the write lock");
            let mut second = Box::pin(case.second.ask(&bank));
            waits_for_the_lock(&bank, &mut second).await;
            let (reached, _) = tokio::sync::oneshot::channel();
            let (_go, go) = tokio::sync::oneshot::channel();
            *bank.shadow.service.reread_gate.lock().unwrap() = Some((reached, go));
            bank.shadow.exec("COMMIT").await;
            let (save, second) = tokio::join!(save, second);
            if save.is_err() != refused {
                failed.push(format!("{at}: the save answered {save:?}"));
            }
            if said(&second) != answer {
                failed.push(format!("{at}: answered {second:?}, not {answer}"));
            }
            if bank
                .shadow
                .service
                .reread_gate
                .lock()
                .unwrap()
                .take()
                .is_none()
            {
                failed.push(format!("{at}: the bank was read again"));
            }
            bank.accept(table).await;
            let rows = rows_and_notes(&bank).await;
            if rows != after {
                failed.push(format!("{at}: the bank {}", apart(&rows, &after)));
            }
            if let Err(how) = memory_is_the_bank(&bank).await {
                failed.push(format!("{at}: {how}"));
            }
            bank.close().await;
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A bank read from scratch holds whatever an unanswered COMMIT brought, so
/// the call after it does not read everything a second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_bank_read_from_scratch_is_not_read_again() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = filled(&dsn, &model, false).await;
    crate::txn::set_commit_outcome_unknown_for_test(true);
    bank.shadow.service.inner.lock().await.ready = None;
    let set = json!({"entity": "Sample", "attribute": "port", "value": "9002", "origin": "user"});
    let out = bank.call("memory_fact_set", set).await;
    assert_eq!(out["action"], "superseded", "{out}");
    assert!(!crate::txn::commit_outcome_unknown());
    bank.close().await;
}

/// The answer lost is that of reopening the note's episode: the note goes
/// down with the connection, and the same call again stores it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_note_is_stored_once_when_reopening_its_episode_lost_the_answer() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let (door, through) = Door::before(&dsn).await;
    let bank = filled(&through, &model, false).await;
    let now = crate::episodes::now();
    bank.shadow
        .exec(&format!(
            "INSERT INTO episodes (id, title, started_at, ended_at, session_key,              closed_by_new_start) VALUES ('0123456789abcdef', 'Printing', {}, {}, 'print', false)",
            now - 60.0,
            now - 5.0
        ))
        .await;
    let bank = bank.restart(&through, &model).await;
    let store = Ask {
        tool: "memory_store",
        args: json!({"text": "sample port: 9002", "source": "fixture",
                     "episode": "0123456789abcdef"}),
    };
    let pid = backend(&bank.ready).await;
    door.armed.store(true, Ordering::SeqCst);
    let mut first = Box::pin(store.ask(&bank));
    waits_for_the_lock(&bank, &mut first).await;
    let landed = tokio::time::timeout(Duration::from_secs(60), door.landed.notified());
    landed.await.expect("the COMMIT reaches the database");
    let open = "SELECT ended_at IS NULL FROM episodes WHERE id = '0123456789abcdef'";
    let row = bank.shadow.side.query_one(open, &[]).await.unwrap();
    assert!(row.get::<_, bool>(0), "the COMMIT is that of the reopening");
    door.cut.notify_one();
    let out = first.await;
    assert!(matches!(out, Err(ToolError::Internal(_))), "{out:?}");
    gone(&bank, pid).await;
    let notes = async || {
        let rows = rows_and_notes(&bank).await;
        rows.iter().filter(|r| r.starts_with("note: ")).count()
    };
    assert_eq!(notes().await, 0);
    let out = store.ask(&bank).await.unwrap();
    assert_eq!(out["cortex_promoted"], 1, "{out}");
    assert_eq!(notes().await, 1);
    bank.agrees("after the repeat").await;
    bank.close().await;
}
