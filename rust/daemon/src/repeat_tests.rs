//! A call whose save the database refused changes nothing, and the same call
//! again does what it would have done the first time: the same answer, the
//! same rows, memory and bank alike (#2486).

use super::*;
use crate::http::App;
use crate::read::fact_get::alias_tests::{call, try_call};
use serde_json::{Value, json};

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
                 meta; DELETE FROM store_decisions; DELETE FROM edges; \
                 DELETE FROM entities; CREATE OR REPLACE FUNCTION refuse_write() \
                 RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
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

    /// Memory holds what the bank holds, and nothing waits to be saved.
    async fn agrees(&self, at: &str) {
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
        assert_eq!(self.memory(), stored, "{at}: memory and bank differ");
        let facts = self.ready.cortex.snapshot();
        assert!(
            facts.dirty_slots.is_empty()
                && !facts.meta_dirty
                && self.ready.world.snapshot().dirty_slots.is_empty()
                && self.ready.lessons.snapshot().dirty_slots.is_empty(),
            "{at}: something waits to be saved"
        );
    }
}

/// An answer without what differs from run to run: its times.
fn timeless(v: &Value) -> Value {
    match v {
        Value::Number(n) if n.as_f64().is_some_and(|x| x > 1e9) => json!("a time"),
        Value::Array(a) => a.iter().map(timeless).collect(),
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), timeless(v))).collect(),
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
    async fn ask(&self, bank: &Bank) -> Result<Value, crate::mcp::dispatch::ToolError> {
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

/// A call that was already waiting when another one's COMMIT went
/// unanswered changes nothing: memory may be behind the bank until the next
/// call has read it again. That next call does the work when the COMMIT did
/// not arrive. When it did, the change is there once, and the answer is that
/// of a call with nothing left to do.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_waiting_call_changes_nothing_after_an_unanswered_commit() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let mut failed = Vec::new();
    for case in cases() {
        let name = case.name;
        let bank = filled(&dsn, &model, case.purged).await;
        let before = bank.rows().await;
        let held = bank.ready.write.lock().await;
        let mut ask = Box::pin(case.ask(&bank));
        waits_for_the_lock(&bank, &mut ask).await;
        crate::txn::set_commit_outcome_unknown_for_test(true);
        drop(held);
        if let Ok(v) = ask.await {
            failed.push(format!("{name}, waiting: answered {v}"));
        }
        if bank.rows().await != before {
            failed.push(format!("{name}, waiting: changed the bank"));
        }
        if let Err(e) = case.ask(&bank).await {
            failed.push(format!("{name}, the next call: {e:?}"));
        }
        let after = bank.rows().await;
        if after == before {
            failed.push(format!("{name}, the next call changed nothing"));
        }
        bank.agrees(name).await;
        let nothing_left = timeless(&case.ask(&bank).await.unwrap());
        bank.close().await;

        // Two such calls: the first one's COMMIT arrives, its answer does not.
        let bank = filled(&dsn, &model, case.purged).await;
        let held = bank.ready.write.lock().await;
        let mut first = Box::pin(case.ask(&bank));
        waits_for_the_lock(&bank, &mut first).await;
        let mut second = Box::pin(case.ask(&bank));
        waits_for_the_lock(&bank, &mut second).await;
        crate::txn::lost_answer::arm(1);
        drop(held);
        let (first, second) = tokio::join!(first, second);
        for v in [first, second].into_iter().flatten() {
            failed.push(format!("{name}, landed: answered {v}"));
        }
        if bank.rows().await != after {
            failed.push(format!("{name}, landed: not the change, once"));
        }
        match case.ask(&bank).await {
            Ok(v) if timeless(&v) == nothing_left => (),
            other => failed.push(format!("{name}, landed: the repeat answered {other:?}")),
        }
        if bank.rows().await != after {
            failed.push(format!("{name}, landed: the repeat changed the bank"));
        }
        bank.agrees(name).await;
        bank.close().await;
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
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

/// A save that is already waiting while another call's change goes
/// unconfirmed: `erase` is that other call, `args` the waiting one.
struct Waiting {
    name: &'static str,
    erase: Value,
    table: &'static str,
    tool: &'static str,
    args: Value,
}

/// What `memory_store` keeps of [`PROMOTED`].
const PROMOTED: &str = "sample port: 9002";

impl Waiting {
    async fn ask(&self, bank: &Bank) -> Result<Value, crate::mcp::dispatch::ToolError> {
        if self.tool != "memory_store" {
            return try_call(&bank.app, self.tool, self.args.clone()).await;
        }
        // Promotion is off by default, so this one takes its own settings.
        let ready = bank.shadow.service.ensure_init_inner().await.unwrap();
        let mut memory = bank.shadow.service.config.memory.clone();
        memory.cortex_auto_promote = true;
        crate::store::memory_store(
            &bank.shadow.service,
            &ready,
            &memory,
            &crate::episodes::Caller::default(),
            "fixture",
            self.args.as_object().unwrap(),
        )
        .await
    }

    /// The bank it starts from: [`filled`], a list, and a note that backs a
    /// fact whose slot waits for a save.
    async fn bank(&self, dsn: &str, model: &std::path::Path) -> Bank {
        let bank = filled(dsn, model, false).await;
        for member in ["hammer", "saw"] {
            let tool = json!({"entity": "Sample", "attribute": "tools", "member": member});
            bank.call("memory_set_add", tool).await;
        }
        if self.name == "delete a note" {
            let note = Waiting {
                tool: "memory_store",
                args: json!({"text": "depot port: 7000", "source": "fixture"}),
                name: "",
                erase: Value::Null,
                table: "",
            };
            let out = Box::pin(note.ask(&bank)).await.unwrap();
            assert_eq!(out["cortex_promoted"], 1, "{out}");
            let key = crate::stores::cortex::slot_key("depot", "port");
            bank.ready.cortex.write(|s| s.dirty_slots.insert(key));
        }
        bank
    }

    async fn erase(&self, bank: &Bank) -> Result<Value, crate::mcp::dispatch::ToolError> {
        try_call(&bank.app, "memory_forget", self.erase.clone()).await
    }

    /// The other call and then this one, this one waiting for the write lock
    /// before the other changes anything.
    async fn race(&self, bank: &Bank) -> [Result<Value, crate::mcp::dispatch::ToolError>; 2] {
        let held = bank.ready.write.lock().await;
        let mut first = Box::pin(self.erase(bank));
        waits_for_the_lock(bank, &mut first).await;
        let mut second = Box::pin(self.ask(bank));
        waits_for_the_lock(bank, &mut second).await;
        drop(held);
        tokio::join!(first, second).into()
    }
}

fn waiting_saves() -> Vec<Waiting> {
    let case = |name, scope: &str, entity: &str, attribute: &str, tool, args| Waiting {
        name,
        erase: json!({"scope": scope, "entity": entity, "attribute": attribute}),
        table: if scope == "world" {
            "world_facts"
        } else {
            "facts"
        },
        tool,
        args,
    };
    let slot = |attribute: &str, more: Value| {
        let mut args = json!({"entity": "Sample", "attribute": attribute});
        args.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        args
    };
    vec![
        case(
            "set a fact",
            "fact",
            "Sample",
            "port",
            "memory_fact_set",
            slot("port", json!({"value": "9002", "origin": "user"})),
        ),
        case(
            "add to a list",
            "fact",
            "Sample",
            "tools",
            "memory_set_add",
            slot("tools", json!({"member": "chisel"})),
        ),
        case(
            "remove from a list",
            "fact",
            "Sample",
            "tools",
            "memory_set_remove",
            slot("tools", json!({"member": "saw"})),
        ),
        case(
            "set a world fact",
            "world",
            "Outside",
            "speed",
            "memory_world_set",
            json!({"entity": "Outside", "attribute": "speed", "value": "13",
                   "source_url": "https://example.com/b"}),
        ),
        case(
            "store a note that states a fact",
            "fact",
            "Sample",
            "port",
            "memory_store",
            json!({"text": PROMOTED, "source": "fixture"}),
        ),
        case(
            "delete a note",
            "fact",
            "depot",
            "port",
            "memory_forget",
            json!({"scope": "memory", "substring": "depot port: 7000"}),
        ),
    ]
}

/// The bank's rows without the ids of notes, which differ from run to run,
/// and the notes.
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
    out.sort();
    out
}

/// A save that was already waiting when another call's change went
/// unconfirmed is refused and told to come again: it neither brings back
/// what that change erased nor, when the change was really undone, loses
/// anything. The same call again then does its work, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_waiting_save_is_refused_while_a_change_is_unconfirmed() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let mut failed = Vec::new();
    for case in waiting_saves() {
        for landed in [true, false] {
            let at = format!("{}, landed: {landed}", case.name);
            // What an undisturbed bank holds: after the other call if it
            // landed, and after this one.
            let bank = case.bank(&dsn, &model).await;
            if landed {
                case.erase(&bank).await.unwrap();
            }
            let between = rows_and_notes(&bank).await;
            case.ask(&bank).await.unwrap();
            let after = rows_and_notes(&bank).await;
            // The erased list has no member left to remove.
            let nothing_left = landed && case.tool == "memory_set_remove";
            assert_eq!(between == after, nothing_left, "{at}: the control");
            bank.close().await;

            let bank = case.bank(&dsn, &model).await;
            if landed {
                crate::txn::lost_answer::arm(1);
            } else {
                // A sequence is not rolled back: exactly the first COMMIT
                // is refused.
                bank.shadow
                    .exec(&format!(
                        "DROP SEQUENCE IF EXISTS refusals; CREATE SEQUENCE refusals; \
                         CREATE OR REPLACE FUNCTION refuse_once() RETURNS trigger \
                         LANGUAGE plpgsql AS $$ BEGIN IF nextval('refusals') = 1 THEN \
                         RAISE EXCEPTION 'refused once'; END IF; RETURN NULL; END $$; \
                         CREATE CONSTRAINT TRIGGER refuse_late AFTER INSERT OR UPDATE OR \
                         DELETE ON {} DEFERRABLE INITIALLY DEFERRED FOR EACH ROW \
                         EXECUTE FUNCTION refuse_once()",
                        case.table
                    ))
                    .await;
            }
            let [erased, saved] = case.race(&bank).await;
            if let Ok(v) = erased {
                failed.push(format!("{at}: the unconfirmed call answered {v}"));
            }
            match saved {
                Ok(v) => failed.push(format!("{at}: the waiting call answered {v}")),
                Err(e) => {
                    let told = crate::mcp::envelope::error_payload(case.tool, &e);
                    if told["error"] != crate::fact_set::IN_DOUBT
                        || !told["message"]
                            .as_str()
                            .unwrap()
                            .contains("Make the same call again")
                    {
                        failed.push(format!("{at}: the waiting call was told {told}"));
                    }
                }
            }
            if !landed {
                bank.accept(case.table).await;
            }
            let held = rows_and_notes(&bank).await;
            if held != between {
                failed.push(format!("{at}: the bank holds {held:#?}, not {between:#?}"));
            }
            if let Err(e) = case.ask(&bank).await {
                failed.push(format!("{at}: the repeat answered {e:?}"));
            }
            let held = rows_and_notes(&bank).await;
            if held != after {
                failed.push(format!("{at}: after the repeat {held:#?}, not {after:#?}"));
            }
            let bank = bank.restart(&dsn, &model).await;
            if rows_and_notes(&bank).await != held {
                failed.push(format!("{at}: a stop changed the bank"));
            }
            bank.close().await;
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Each store's save is refused while a change is unconfirmed, and says
/// nothing when there is nothing to save.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_every_store_refuses_its_save_while_a_change_is_unconfirmed() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = filled(&dsn, &model, false).await;
    let (svc, ready) = (&bank.shadow.service, &bank.ready);
    let before = bank.rows().await;
    crate::txn::set_commit_outcome_unknown_for_test(true);
    let save = async || {
        [
            crate::fact_set::save_cortex(svc, ready).await.is_ok(),
            crate::world_tools::save_world(svc, ready).await.is_ok(),
            crate::forget_tools::save_lessons(svc, ready).await.is_ok(),
        ]
    };
    assert_eq!(save().await, [true; 3], "nothing to save");
    ready.cortex.write(|s| s.meta_dirty = true);
    assert_eq!(save().await, [false, true, true], "the facts' log");
    ready.cortex.write(|s| {
        s.meta_dirty = false;
        s.forget("Sample", Some("port"));
        s.meta_dirty = false;
    });
    ready.world.write(|s| s.retire("Outside", None, 1.0));
    ready
        .lessons
        .write(|s| s.retire("Run the press", None, 1.0));
    assert_eq!(save().await, [false; 3], "a changed slot each");
    assert_eq!(bank.rows().await, before);
    // The next call reads the bank again: what was refused is gone.
    bank.call("memory_stats", json!({})).await;
    bank.agrees("after the next call").await;
    assert_eq!(bank.rows().await, before);
    bank.close().await;
}

/// The dream's lesson batch saves from its own copy of the lessons: it
/// leaves a forgotten lesson forgotten and its signals for a later dream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_dreams_lessons_wait_while_a_change_is_unconfirmed() {
    let dsn = test_dsn();
    let model = fixture_model();
    let _guard = DB.lock().await;
    let _flag = crate::txn::tests::TESTS.lock().await;
    let bank = filled(&dsn, &model, false).await;
    bank.shadow
        .exec(&format!(
            "DELETE FROM outcome_signals; INSERT INTO outcome_signals (task, outcome, detail, \
             polarity, origin, created_at) VALUES ('Run the press', 'success', 'clean sheets', \
             '+', 'action', {})",
            crate::episodes::now()
        ))
        .await;
    let claims = json!({"lessons": [{"task": "Run the press", "aspect": "order",
                                     "lesson": "paper before ink"}]});
    let extractor =
        crate::dream::extractor::Extractor::Compat(Box::new(crate::dream::extractor::Compat::new(
            &crate::service::tests::serve_completions(claims.to_string()),
            "fixture-model",
            None,
            1024,
            30.0,
            None,
        )));
    let caller = crate::episodes::Caller::default();
    let dream = || {
        crate::dream::lessons::synthesize_lessons(
            &bank.shadow.service,
            &bank.shadow.service.config.memory,
            &bank.ready,
            &caller,
            "fixture",
            &extractor,
        )
    };
    let forget = json!({"scope": "lesson", "entity": "Run the press", "attribute": "order"});
    crate::txn::lost_answer::arm(1);
    try_call(&bank.app, "memory_forget", forget)
        .await
        .unwrap_err();
    let forgotten = bank.rows().await;
    let signals = async || {
        let count = "SELECT count(*) FROM outcome_signals WHERE consumed_at IS NULL";
        let row = bank.shadow.side.query_one(count, &[]).await.unwrap();
        row.get::<_, i64>(0)
    };
    assert_eq!(signals().await, 1);
    let out = dream().await.unwrap();
    let error = out["error"].as_str().unwrap_or_default();
    assert!(error.starts_with(crate::fact_set::IN_DOUBT), "{out}");
    assert_eq!(out["lessons"], 0, "{out}");
    assert_eq!(bank.rows().await, forgotten);
    assert_eq!(signals().await, 1, "the signal still waits");

    bank.call("memory_stats", json!({})).await;
    let out = dream().await.unwrap();
    assert_eq!(out["lessons"], 1, "{out}");
    assert_eq!(signals().await, 0);
    bank.agrees("after the next dream").await;
    bank.close().await;
}

/// A bank read afresh holds every change that landed, so the call that
/// read it is not refused for an earlier unconfirmed one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_call_that_reads_the_bank_afresh_is_not_refused() {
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
