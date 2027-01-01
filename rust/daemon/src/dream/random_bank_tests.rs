//! Random sequences of saves, corrections, forgets, dreams and undos through
//! the registered tools on a real bank, with a database that fails, answers
//! that get lost, callers that go away and calls that overlap. After each
//! step the resident copy, and what a fresh start reads from PostgreSQL, must
//! hold what `random_bank_model_tests.rs` says.
//!
//! A difference is shrunk to the fewest steps that still show it and printed
//! with its seed. The differences with an open issue are in [`known`], each by
//! its exact steps and rows. How to run more seeds: `rust/daemon/README.md`.

#[path = "random_bank_model_tests.rs"]
mod model;

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::task::Poll;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{caller, claim, finish_run_row, parse_entries, pass, start_run};
use crate::background::Duties;
use crate::store::gate_tests::{Fixture, Who, open, try_call};
use crate::stores::{cortex, world};
use crate::{bank, txn};
use model::{
    CHOICE, CITED, Claims, DESK, Fault, LIST, Model, Name, OLD, Op, Op::*, ROLE, Row, SCROLL, Step,
    Then, generate, long, plain, row,
};

const ENTITY: &str = "Sample";
const OTHER: &str = "Sample alias";
/// Steps of one random sequence.
const LENGTH: usize = 24;
/// The sequences of an ordinary run; `PL_BANK_SEEDS` names others. The first
/// fails when a dream reads an older note over a correction, the second when an
/// undo puts the old value over a later one, the third when it takes a value
/// said again since, the next two when a refused save is not made up for by the
/// next. The last exercises direct removals between two dreams and their undos.
/// After a change to `generate` or to what the model expects, choose seeds that
/// still do and meet no known fault.
const SEEDS: [u64; 6] = [17, 201, 8007, 464, 796, 2_809_004];
/// How long an ordinary run may take before it stops shortening a sequence.
const SHRINK: Duration = Duration::from_secs(30);
/// A step that takes longer waits for something that does not come.
const PATIENCE: Duration = Duration::from_secs(30);

/// What a failed call left behind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Kept {
    #[default]
    Nothing,
    /// Only in the resident copy, for the next save.
    Unsaved,
    Saved,
}

/// What the bank held instead of the closest state the model allows.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Difference {
    at: Step,
    /// When it showed: once the call was answered, or after what followed.
    when: &'static str,
    view: &'static str,
    missing: Vec<Row>,
    extra: Vec<Row>,
    /// For each step before: what a call that failed had changed all the same.
    kept: Vec<Kept>,
}

fn text(id: u32) -> String {
    format!("sample recorded {id}")
}

/// 3,600 letters that hardly compress: an index entry holds 2,704 bytes.
/// No digits, because a dream drops a number that its note does not state.
fn scroll() -> &'static str {
    static TEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TEXT.get_or_init(|| {
        let mut n = 1_u64;
        let mut letter = || {
            n = n.wrapping_mul(6364136223846793005).wrapping_add(1);
            char::from(b'a' + ((n >> 33) % 26) as u8)
        };
        (0..3600).map(|_| letter()).collect()
    })
}

/// The text of a value of the model, and back; an answer may cut a long one.
fn said(value: Name) -> &'static str {
    if value == SCROLL { scroll() } else { value }
}

fn value(said: &str) -> &str {
    if said.starts_with(&scroll()[..100]) {
        SCROLL
    } else {
        said
    }
}

// ── what the bank holds ──────────────────────────────────────────────────

struct Seen {
    rows: Vec<Row>,
    /// Every record, history included, with what supplies it: the resident
    /// copy and a fresh start agree on these too once nothing is unsaved.
    full: Vec<Row>,
}

fn seen(bank: &bank::Bank, facts: &cortex::CortexStore, world: &world::WorldStore) -> Seen {
    let mut rows = Vec::new();
    let mut full = Vec::new();
    for e in &bank.entries {
        let id = e.text.strip_prefix("sample recorded ").unwrap_or(&e.text);
        let kind = match e.superseded_at {
            None => "live",
            Some(_) => "past",
        };
        rows.push(row("note", kind, id));
        if let Some(text) = e.superseded_by_text.as_deref().filter(|t| !t.is_empty()) {
            let new = text.strip_prefix("sample recorded ").unwrap_or(text);
            rows.push(row("preview", id, new));
        }
    }
    for r in facts.records() {
        let kind = match r.status.as_str() {
            "current" => r.kind.as_str(),
            "contested" => "contested",
            _ => "",
        };
        if !kind.is_empty() {
            rows.push(row(&r.attribute, kind, value(&r.value)));
        }
        let mut by = r.support.clone();
        by.extend(r.provenance.iter().cloned());
        by.sort();
        let state = format!("{} {} {}", r.kind, r.status, by.join(","));
        full.push(row(&r.attribute, &state, value(&r.value)));
    }
    for r in &world.records {
        if r.status == "current" {
            rows.push(row(&r.attribute, "world", value(&r.value)));
        }
        full.push(row(
            &r.attribute,
            &format!("world {}", r.status),
            value(&r.value),
        ));
    }
    rows.sort();
    full.sort();
    Seen { rows, full }
}

fn resident(f: &Fixture) -> Seen {
    let r = &f.ready;
    seen(
        &r.bank.read().unwrap(),
        &r.cortex.snapshot(),
        &r.world.snapshot(),
    )
}

/// What a daemon started now would hold.
async fn startup(f: &Fixture) -> Seen {
    let db = f.ready.storage.client();
    let (bank, stale) = bank::hydrate_config(db, &f.svc.config.memory, bank::DIM)
        .await
        .unwrap();
    assert!(stale.is_empty());
    let facts = cortex::hydrate(db, bank::DIM).await.unwrap();
    let world = world::hydrate(db).await.unwrap();
    seen(&bank, &facts, &world)
}

/// `(in a only, in b only)`, counting copies.
fn apart(a: &[Row], b: &[Row]) -> (Vec<Row>, Vec<Row>) {
    let mut only_b = b.to_vec();
    let mut only_a = a.to_vec();
    only_a.retain(|r| match only_b.iter().position(|o| o == r) {
        Some(i) => {
            only_b.remove(i);
            false
        }
        None => true,
    });
    (only_a, only_b)
}

// ── faults ───────────────────────────────────────────────────────────────

/// A trigger on every table counts the writing statements down and refuses
/// the one that is asked for. The counter is a sequence, because a rollback
/// does not take a sequence back.
async fn install_refusals(f: &Fixture) {
    let sql = "CREATE SCHEMA fault; CREATE SEQUENCE fault.left MINVALUE -9000000000 START 1;
        CREATE FUNCTION fault.refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
          IF nextval('fault.left') = 0 THEN RAISE EXCEPTION 'fixture refusal'; END IF;
          RETURN NULL; END $$;
        DO $$ DECLARE t text; BEGIN
          FOR t IN SELECT tablename FROM pg_tables WHERE schemaname = 'public' LOOP
            EXECUTE format('CREATE TRIGGER refuse BEFORE INSERT OR UPDATE OR DELETE ON
              public.%I FOR EACH STATEMENT EXECUTE FUNCTION fault.refuse()', t);
          END LOOP; END $$";
    let db = f.ready.storage.client();
    db.batch_execute(sql).await.unwrap();
    // No PostgreSQL is stopped here, so a COMMIT need not wait for the disk.
    let name: String = db
        .query_one("SELECT current_database()::text", &[])
        .await
        .unwrap()
        .get(0);
    let quick = format!("ALTER DATABASE \"{name}\" SET synchronous_commit TO off");
    db.batch_execute(&quick).await.unwrap();
}

async fn arm(f: &Fixture, fault: Fault) {
    // A counter above zero never comes back to it.
    let left = match fault {
        Fault::Refused(n) => 1 - i64::from(n),
        _ => 1,
    };
    f.ready
        .storage
        .client()
        .execute("SELECT setval('fault.left', $1, false)", &[&left])
        .await
        .unwrap();
    txn::lost_answer::arm(match fault {
        Fault::Unanswered(n) => n,
        _ => 0,
    });
}

/// The tables that a new bank leaves empty, and its `meta` rows: a sequence
/// starts from them, so none sees what another one left.
struct Blank {
    tables: Vec<String>,
    meta: Vec<(String, Value)>,
}

/// The names in `tables` that hold a row, or hold none.
async fn holding(f: &Fixture, tables: &[String], rows: bool) -> Vec<String> {
    let db = f.ready.storage.client();
    let each: Vec<String> = tables
        .iter()
        .map(|t| format!("SELECT '{t}' WHERE EXISTS (SELECT 1 FROM public.\"{t}\") = {rows}"))
        .collect();
    let found = db.query(&each.join(" UNION ALL "), &[]).await.unwrap();
    found.iter().map(|r| r.get(0)).collect()
}

async fn blank(f: &Fixture) -> Blank {
    let db = f.ready.storage.client();
    let sql = "SELECT tablename::text FROM pg_tables WHERE schemaname = 'public'";
    let all = db.query(sql, &[]).await.unwrap();
    let all: Vec<String> = all.iter().map(|r| r.get(0)).collect();
    let meta = db.query("SELECT key, value FROM meta", &[]).await.unwrap();
    Blank {
        tables: holding(f, &all, false).await,
        meta: meta.iter().map(|r| (r.get(0), r.get(1))).collect(),
    }
}

async fn wipe(f: Fixture, blank: &Blank) -> Fixture {
    f.ready.writes.drain().await;
    let db = f.ready.storage.client();
    arm(&f, Fault::None).await;
    let used = holding(&f, &blank.tables, true).await;
    if !used.is_empty() {
        let used: Vec<String> = used.iter().map(|t| format!("public.\"{t}\"")).collect();
        let sql = format!("TRUNCATE {} RESTART IDENTITY CASCADE", used.join(", "));
        db.batch_execute(&sql).await.unwrap();
    }
    db.batch_execute("DELETE FROM meta").await.unwrap();
    for (key, value) in &blank.meta {
        db.execute(
            "INSERT INTO meta (key, value) VALUES ($1, $2)",
            &[key, value],
        )
        .await
        .unwrap();
    }
    txn::take_commit_outcome_unknown();
    Box::pin(f.reopen()).await
}

// ── the calls ────────────────────────────────────────────────────────────

async fn call(f: &Fixture, tool: &str, args: Value) -> Result<Value, Value> {
    let answer = Box::pin(try_call(&f.app, tool, args, Who::default())).await?;
    // An undo that did not finish says so in an ordinary answer.
    if answer.get("error").is_some() || answer["finished"] == false {
        Err(answer)
    } else {
        Ok(answer)
    }
}

fn request(op: Op) -> (&'static str, Value) {
    let fact = |k: Name| json!({"entity": ENTITY, "attribute": k});
    let with = |mut args: Value, key: &str, value: Name| {
        args[key] = json!(said(value));
        args
    };
    match op {
        Store(i) => ("memory_store", json!({"text": text(i)})),
        Correct(i, j) => (
            "memory_supersede",
            json!({"old_text": text(i), "new_text": text(j)}),
        ),
        ForgetNote(i) => ("memory_forget", json!({"scope": "memory", "text": text(i)})),
        Set(k, v) => {
            let mut args = with(fact(k), "value", v);
            args["confidence"] = json!(1.0);
            args["origin"] = json!(if k == CHOICE { "user" } else { "agent" });
            ("memory_fact_set", args)
        }
        SetOther(v) => (
            "memory_fact_set",
            json!({"entity": OTHER, "attribute": DESK, "value": said(v)}),
        ),
        Challenge => ("memory_fact_set", with(fact(CHOICE), "value", "south")),
        Resolve(accept) => {
            let mut args = fact(CHOICE);
            args["accept"] = json!(accept);
            ("memory_fact_resolve", args)
        }
        Add(k, v) => ("memory_set_add", with(fact(k), "member", v)),
        Remove(k, v) => ("memory_set_remove", with(fact(k), "member", v)),
        Forget(k) => ("memory_forget", with(fact(k), "scope", "fact")),
        ForgetEntity => ("memory_forget", json!({"scope": "fact", "entity": ENTITY})),
        World(v) => ("memory_world_set", with(fact(CITED), "value", v)),
        ForgetWorld => ("memory_forget", with(fact(CITED), "scope", "world")),
        RestoreWorld => (
            "memory_graph_review",
            json!({"action": "restore_slot", "store": "world",
                   "src": format!("{ENTITY}|{CITED}")}),
        ),
        _ => unreachable!("{op:?} is not one tool call"),
    }
}

/// Files the merge as the deep dream does, so that the call under test is
/// the reviewer's accept.
async fn propose_merge(f: &Fixture) -> i64 {
    use crate::storage::graph::{ensure_entity, norm_name};
    let db = f.ready.storage.client();
    let mut ids = Vec::new();
    for name in [OTHER, ENTITY] {
        ids.push(
            ensure_entity(db, &norm_name(name), Some(name), None)
                .await
                .unwrap(),
        );
    }
    // One pair has one proposal: after a merge that failed it is still there.
    db.execute(
        "INSERT INTO entity_proposals (kind, entity_id, into_id, score, reason, created_at)
         VALUES ('merge', $1, $2, 0.9, 'fixture', 1) ON CONFLICT DO NOTHING",
        &[&ids[0], &ids[1]],
    )
    .await
    .unwrap();
    db.query_one(
        "SELECT id FROM entity_proposals
         WHERE kind = 'merge' AND entity_id = $1 AND into_id = $2",
        &[&ids[0], &ids[1]],
    )
    .await
    .unwrap()
    .get(0)
}

/// The daemon's dream pass (`run_locked`) with the claims given instead of
/// extracted: pull, the pass's own write loop, acknowledgement, run row.
async fn dream(f: &Fixture, id: u32, claims: Claims) -> Result<Value, Value> {
    let wrong = |e: crate::mcp::dispatch::ToolError| json!(format!("{e:?}"));
    let (svc, ready) = (&f.svc, &f.ready);
    svc.ensure_init().await.map_err(|e| json!(e.to_string()))?;
    let cfg = svc.runtime_config();
    let pulled = {
        let _ws = ready.write.lock().await;
        crate::dream::service::pull(ready, &cfg.dream, 50)
            .await
            .map_err(wrong)?
    };
    let entries = parse_entries(&pulled);
    let Some(src) = entries.iter().position(|e| e.text == text(id)) else {
        return Err(json!({"error": "note not pulled", "pulled": pulled}));
    };
    let run = start_run(ready, 0.0, entries.len() as i32, "fixture")
        .await
        .map_err(wrong)?;
    let who = caller();
    let mut pass = pass(svc, ready, &who, run);
    pass.batch_text = text(id);
    let src_id = entries[src].db_id;
    pass.entries = entries;
    let list = match claims {
        Claims::Value(v) => vec![claim(ENTITY, ROLE, said(v), None)],
        Claims::Entry(k, v) => vec![claim(ENTITY, k, said(v), Some("add"))],
        Claims::Gone(k, v) => vec![claim(ENTITY, k, said(v), Some("remove"))],
        Claims::Both(v, w) => vec![
            claim(ENTITY, ROLE, said(v), None),
            claim(ENTITY, LIST, said(w), Some("add")),
        ],
    };
    let mut done = Ok(());
    for c in &list {
        let wrote = pass
            .claim(c, src_id, Some(src), &HashSet::new(), &mut vec![])
            .await;
        // Like the real pass: a value too long to store does not fail the dream.
        done = pass.kept(wrote, src_id);
        if done.is_err() {
            break;
        }
    }
    let mut status = "failed";
    let mut out = Ok(json!({"run_id": run}));
    match done {
        Err(e) => out = Err(wrong(e)),
        Ok(()) => {
            let token = pulled["commit_token"].as_str().unwrap_or("");
            let ack = {
                let _ws = ready.write.lock().await;
                crate::dream::service::commit(ready, &cfg.dream, &svc.persist_errors, token).await
            };
            match ack.map_err(wrong) {
                Err(e) => return Err(e),
                Ok(ack) if ack.get("error").is_some() => out = Err(ack),
                Ok(_) => status = "committed",
            }
        }
    }
    let row = finish_run_row(ready, run, status, Some(0.0), list.len() as i32, json!({})).await;
    if let Err(e) = row {
        // The pass logs this and goes on (`Pass::finish_run`).
        eprintln!("run row not finished: {e:?}");
    }
    out
}

/// The newest dream that an undo can name.
async fn latest_run(f: &Fixture) -> Option<i64> {
    f.ready
        .storage
        .client()
        .query_opt(
            "SELECT id FROM dream_runs WHERE status = 'committed' \
             OR (status IN ('failed', 'running') AND EXISTS (SELECT 1 FROM dream_run_slots \
             WHERE run_id = dream_runs.id)) ORDER BY id DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .map(|r| r.get(0))
}

/// The newest dream on record, and whether it finished without a change.
async fn newest_run(f: &Fixture) -> (i64, bool) {
    f.ready
        .storage
        .client()
        .query_opt(
            "SELECT id, status = 'committed' AND NOT EXISTS (SELECT 1 FROM dream_run_slots \
             WHERE run_id = dream_runs.id) FROM dream_runs ORDER BY id DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .map_or((0, false), |r| (r.get(0), r.get(1)))
}

type Call<'a> = Pin<Box<dyn Future<Output = Result<Value, Value>> + 'a>>;

/// The call behind `op`. A repeat makes the same call, ids included.
async fn prepare(f: &Fixture, op: Op) -> (Op, Value) {
    let args = match op {
        Undo => json!({"action": "rollback", "run_id": latest_run(f).await}),
        Merge => json!({"action": "accept_merge", "proposal_id": propose_merge(f).await}),
        Dream(..) | Save => Value::Null,
        _ => request(op).1,
    };
    (op, args)
}

fn start<'a>(f: &'a Fixture, (op, args): &(Op, Value)) -> Call<'a> {
    let args = args.clone();
    match *op {
        Dream(id, claims) => Box::pin(dream(f, id, claims)),
        Save => Box::pin(async {
            f.svc
                .autosave()
                .await
                .map_err(|e| json!(format!("{e:?}")))?;
            Ok(Value::Null)
        }),
        Undo => Box::pin(async move {
            let answer = call(f, "memory_dream", args).await?;
            if let Some(details) = answer["details"].as_array() {
                for detail in details {
                    if detail["outcome"] == "skipped:already_gone" {
                        assert!(detail.get("previous_value").is_none(), "{detail}");
                    }
                }
            }
            Ok(answer)
        }),
        Merge => Box::pin(call(f, "memory_graph_review", args)),
        op => Box::pin(call(f, request(op).0, args)),
    }
}

/// Polls `calls[from]` `n` times, giving the bank and the call's own task time
/// between. `None`: it was not answered.
async fn poll(call: &mut Call<'_>, n: u32) -> Option<Result<Value, Value>> {
    for _ in 0..n {
        if let Poll::Ready(out) = futures::poll!(call.as_mut()) {
            return Some(out);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    None
}

// ── one step ─────────────────────────────────────────────────────────────

fn distinct(models: Vec<Model>) -> Vec<Model> {
    let mut out: Vec<Model> = Vec::new();
    for m in models {
        if !out.contains(&m) {
            out.push(m);
        }
    }
    assert!(out.len() < 4096, "the model does not say what must hold");
    out
}

fn each(models: &[Model], next: impl Fn(&Model) -> Vec<Model>) -> Vec<Model> {
    distinct(models.iter().flat_map(next).collect())
}

struct Bench {
    f: Option<Fixture>,
    /// What the bank may hold.
    may: Vec<Model>,
    /// The resident rows, and those that a fresh start read, when they were
    /// last compared.
    held: [Vec<Row>; 2],
    /// By the last call, if it failed.
    kept: Kept,
    /// Two overlapping calls were not seen in their order.
    unordered: bool,
}

impl Bench {
    fn f(&self) -> &Fixture {
        self.f.as_ref().unwrap()
    }

    /// The next call reads the bank again after a lost COMMIT answer. Then
    /// the resident copy and a fresh start each hold an allowed state, and
    /// `settled`, when nothing waits to be saved, the same one.
    async fn compare(
        &mut self,
        at: Step,
        when: &'static str,
        settled: bool,
    ) -> Result<(), Difference> {
        self.f().svc.ensure_init().await.unwrap();
        let views = [
            ("resident", resident(self.f())),
            ("startup", startup(self.f()).await),
        ];
        for (view, seen) in &views {
            let near = self
                .may
                .iter()
                .map(|m| apart(&m.rows(), &seen.rows))
                .min_by_key(|(missing, extra)| missing.len() + extra.len())
                .unwrap();
            if near != (vec![], vec![]) {
                let (missing, extra) = near;
                return Err(Difference {
                    at,
                    when,
                    view,
                    missing,
                    extra,
                    kept: vec![],
                });
            }
            if settled {
                self.may.retain(|m| m.rows() == seen.rows);
            }
        }
        self.held = [views[0].1.rows.clone(), views[1].1.rows.clone()];
        let (missing, extra) = apart(&views[0].1.full, &views[1].1.full);
        if settled && !(missing.is_empty() && extra.is_empty()) {
            return Err(Difference {
                at,
                when,
                view: "copy",
                missing,
                extra,
                kept: vec![],
            });
        }
        Ok(())
    }

    async fn restart(&mut self, old_version: bool) {
        let before = self.f.take().unwrap();
        if old_version {
            // Python's casefold stored a Greek mu for the micro sign.
            let sql = "UPDATE facts SET attribute_norm = 'latency-μs' WHERE attribute = $1";
            let n = before.ready.storage.client().execute(sql, &[&OLD]).await;
            assert_eq!(n.unwrap(), 1);
        }
        self.f = Some(Box::pin(before.reopen()).await);
    }

    async fn step(&mut self, at: Step) -> Result<(), Difference> {
        if matches!(at.op, Restart | Legacy) {
            self.restart(at.op == Legacy).await;
            return self.read(at, "restart").await;
        }
        let f = self.f();
        let first = prepare(f, at.op).await;
        let (last_run, _) = newest_run(f).await;
        let mut ordered = false;
        let (one, two) = match at.beside {
            None => {
                arm(f, at.fault).await;
                let mut one = start(f, &first);
                let one = match at.fault {
                    Fault::Cancelled(n) => poll(&mut one, n).await,
                    _ => Some(one.await),
                };
                (one, None)
            }
            Some(op) => {
                // Both calls pass their first check of the bank and wait for
                // the write lock, the first one ahead.
                let second = prepare(f, op).await;
                let lock = f.ready.write.lock().await;
                let (mut one, mut two) = (start(f, &first), start(f, &second));
                let early = poll(&mut one, 25).await;
                // The lock serves in turn. If this place, taken before the
                // second call started, does not get it at once, the first
                // call is ahead. On a slow machine it may not be there yet.
                let mut place = Box::pin(f.ready.write.lock());
                assert!(futures::poll!(place.as_mut()).is_pending());
                let late = poll(&mut two, 12).await;
                arm(f, at.fault).await;
                drop(lock);
                ordered = early.is_some() || futures::poll!(place.as_mut()).is_pending();
                drop(place);
                if let (Fault::Cancelled(n), None) = (at.fault, &early) {
                    let gone = poll(&mut one, n).await;
                    // A caller that went away holds nothing.
                    drop(one);
                    let one = gone;
                    let two = if late.is_some() {
                        late
                    } else {
                        Some(two.await)
                    };
                    (one, two)
                } else {
                    let (one, two) = tokio::join!(
                        async {
                            if early.is_some() {
                                early
                            } else {
                                Some(one.await)
                            }
                        },
                        async {
                            if late.is_some() {
                                late
                            } else {
                                Some(two.await)
                            }
                        },
                    );
                    (one, two)
                }
            }
        };
        f.ready.writes.drain().await;
        arm(f, Fault::None).await;
        let (run, empty) = newest_run(f).await;
        let empty_run = empty && run > last_run;
        let sure = |out: &Option<Result<Value, Value>>| matches!(out, Some(Ok(_)));
        // The second call waited behind the first, unless one of them does not
        // wait for that lock once.
        self.unordered |= at.beside.is_some() && !ordered;
        let in_line = ordered && at.beside.is_some_and(|op| !long(op) && !long(at.op));
        let calm = at.fault == Fault::None;
        let next = |op: Op, sure: bool| {
            move |m: &Model| match (sure, op) {
                (false, _) => m.between(op),
                (true, Dream(..)) if !calm => m.unmarked(op),
                (true, _) => m.after(op),
            }
        };
        // A plain call that is refused is still held to the new state: only a
        // fault or a second call can excuse the old one.
        let undisturbed = at.fault == Fault::None && at.beside.is_none();
        let ok = sure(&one) || undisturbed;
        if !ok || (at.beside.is_some() && !sure(&two)) {
            eprintln!("  {at:?}: {one:?} {two:?}");
        }
        let before = self.may.clone();
        self.may = each(&before, next(at.op, ok));
        let mut settled = ok;
        if let Some(op) = at.beside {
            let ok2 = sure(&two);
            settled &= ok2;
            let mut may = each(&self.may, next(op, ok2));
            if !in_line {
                // Only where the bank shows that empty run and the note is gone.
                if let (Dream(id, _), ForgetNote(gone), true) = (at.op, op, empty_run)
                    && id == gone
                {
                    let mut without = each(&before, next(op, ok2));
                    without.retain(|m| m.forgotten.contains(&gone));
                    may.extend(each(&without, |m| vec![m.overtaken()]));
                }
                may.extend(each(&each(&before, next(op, ok2)), next(at.op, ok)));
            }
            self.may = distinct(may);
        }
        if settled {
            return self.read(at, "answered").await;
        }
        self.compare(at, "failed", false).await?;
        let was = before[0].rows();
        self.kept = match &self.held {
            [_, stored] if *stored != was => Kept::Saved,
            [resident, _] if *resident != was => Kept::Unsaved,
            _ => Kept::Nothing,
        };
        match at.then {
            Then::Repeat => {
                let mut again = vec![(at.op, first.1, ok)];
                if let Some(op) = at.beside {
                    again.push((op, prepare(self.f(), op).await.1, sure(&two)));
                }
                // A repeated dream is another pass. An undo takes back
                // only that pass, even if it merely confirmed a claim
                // already saved by the interrupted one.
                let mut may = if at.beside.is_none() && matches!(at.op, Dream(..)) {
                    self.may.retain(|m| m.rows() == self.held[1]);
                    self.may.clone()
                } else if at.beside.is_none() {
                    before
                } else {
                    self.may.clone()
                };
                for (op, args, ok) in again {
                    if !ok {
                        let out = start(self.f(), &(op, args)).await;
                        eprintln!("  repeated {op:?}: {out:?}");
                        may = each(&may, |m| m.again(op));
                    }
                }
                self.may = may;
                self.read(at, "repeated").await
            }
            Then::Save => {
                start(self.f(), &(Save, Value::Null)).await.unwrap();
                self.read(at, "saved").await
            }
            Then::Restart => {
                // What was saved by now is what the new daemon starts with.
                let stored = self.held[1].clone();
                self.may.retain(|m| m.rows() == stored);
                self.restart(false).await;
                self.read(at, "restart").await
            }
        }
    }

    /// [`Bench::compare`], then the read tools: what was forgotten is in no
    /// answer, and a merged entity answers under both names.
    async fn read(&mut self, at: Step, when: &'static str) -> Result<(), Difference> {
        self.compare(at, when, true).await?;
        let f = self.f();
        let get = async |entity: &str, slot: Name| {
            let args = json!({"entity": entity, "attribute": slot});
            let out = call(f, "memory_fact_get", args).await.unwrap();
            out["record"]["value"]
                .as_str()
                .map(|v| value(v).to_string())
        };
        let mut wrong = Vec::new();
        // Rows alike, the models left differ in what a later undo does and in
        // whether a refused forget of an empty slot took its history.
        let m = &self.may[0];
        let gone_from = |slot: &str, v: &str| {
            let gone = |m: &Model| {
                m.erased
                    .iter()
                    .any(|(k, all)| *k == slot && all.contains(v))
            };
            self.may.iter().all(gone)
        };
        for slot in [ROLE, CHOICE, DESK] {
            let want = m.value(slot).map(String::from);
            for entity in [ENTITY, OTHER] {
                let own = if slot == DESK { OTHER } else { ENTITY };
                if (entity == own || m.merged)
                    && (want.is_some() || m.empty(slot))
                    && get(entity, slot).await != want
                {
                    wrong.push(row(slot, "fact_get", entity));
                }
            }
        }
        for slot in m.erased.keys() {
            let args = json!({"entity": ENTITY, "attribute": slot});
            let past = call(f, "memory_history", args).await.unwrap();
            for v in past["versions"].as_array().unwrap() {
                let v = value(v["value"].as_str().unwrap());
                if gone_from(slot, v) {
                    wrong.push(row(slot, "history", v));
                }
            }
        }
        if !m.erased.is_empty() || !m.forgotten.is_empty() {
            let db = f.ready.storage.client();
            let sql = "SELECT attribute, prev_value, new_value FROM dream_run_slots \
                       WHERE entity=$1 AND kind <> 'event'";
            for r in db.query(sql, &[&ENTITY]).await.unwrap() {
                let attr: &str = r.get(0);
                for v in [r.get::<_, Option<&str>>(1), r.get(2)]
                    .into_iter()
                    .flatten()
                {
                    if gone_from(attr, value(v))
                        || self.may.iter().all(|m| m.journal_cleared(attr, value(v)))
                    {
                        wrong.push(row(attr, "journal", value(v)));
                    }
                }
            }
        }
        let args = json!({"query": "sample recorded", "top_k": 50, "min_score": 0.0,
                          "rerank": false, "verbose": true});
        let found = call(f, "memory_search", args).await.unwrap();
        for e in found["entries"].as_array().unwrap() {
            for field in ["text", "superseded_by_text"] {
                let gone = |m: &Model| m.forgotten.iter().any(|i| e[field] == text(*i));
                if self.may.iter().all(gone) {
                    wrong.push(row("note", field, e[field].as_str().unwrap()));
                }
            }
        }
        for r in found["cortex"].as_array().into_iter().flatten() {
            let v = value(r["value"].as_str().unwrap());
            if let Some(slot) = r["attribute"].as_str().filter(|k| gone_from(k, v)) {
                wrong.push(row(slot, "search", v));
            }
        }
        match wrong.is_empty() {
            true => Ok(()),
            false => Err(Difference {
                at,
                when,
                view: "read",
                missing: vec![],
                extra: wrong,
                kept: vec![],
            }),
        }
    }
}

// ── sequences ────────────────────────────────────────────────────────────

struct Runner {
    /// Later than this a sequence is shortened no further.
    until: Instant,
    f: Option<Fixture>,
    blank: Blank,
    /// Of the last sequence played.
    unordered: bool,
}

impl Runner {
    async fn new(until: Instant) -> Runner {
        let yaml = "memory:\n  surprise_threshold: 0.0\n  cortex:\n    \
                    dream_slot_match_threshold: 0.0\n";
        let f = open("random-bank", yaml).await;
        let blank = blank(&f).await;
        install_refusals(&f).await;
        arm(&f, Fault::None).await;
        Runner {
            until,
            f: Some(f),
            blank,
            unordered: false,
        }
    }

    /// The first difference of the sequence on an empty bank.
    async fn play(&mut self, steps: &[Step]) -> Option<(usize, Difference)> {
        let f = Box::pin(wipe(self.f.take().unwrap(), &self.blank)).await;
        let mut bench = Bench {
            f: Some(f),
            may: vec![Model::default()],
            held: Default::default(),
            kept: Kept::Nothing,
            unordered: false,
        };
        let mut kept = Vec::new();
        let mut out = None;
        for (i, step) in steps.iter().enumerate() {
            let done = tokio::time::timeout(PATIENCE, Box::pin(bench.step(*step))).await;
            let Ok(done) = done else {
                panic!("no answer: {:?}", &steps[..=i]);
            };
            if let Err(d) = done {
                out = Some((i, Difference { kept, ..d }));
                break;
            }
            kept.push(std::mem::take(&mut bench.kept));
        }
        self.f = bench.f.take();
        self.unordered = bench.unordered;
        out
    }

    async fn shows(&mut self, steps: &[Step], like: &Difference) -> Option<Difference> {
        if Instant::now() > self.until || !in_order(steps) {
            return None;
        }
        let (_, d) = self.play(steps).await?;
        let same = |a: &[Row], b: &[Row]| {
            // Without the number of the note, which a step less may change.
            let kinds = |r: &[Row]| {
                r.iter()
                    .map(|r| (r.0.clone(), r.1.split("entry:").next().map(String::from)))
                    .collect::<Vec<_>>()
            };
            kinds(a) == kinds(b)
        };
        (d.when == like.when
            && d.view == like.view
            && same(&d.missing, &like.missing)
            && same(&d.extra, &like.extra))
        .then_some(d)
    }

    /// Drops steps, then parts of steps, until nothing more can go.
    async fn shrink(&mut self, mut steps: Vec<Step>, mut d: Difference) -> (Vec<Step>, Difference) {
        loop {
            let before = steps.clone();
            let mut size = steps.len().div_ceil(2);
            while size > 0 {
                let mut i = 0;
                while i + size <= steps.len() {
                    let mut fewer = steps.clone();
                    fewer.drain(i..i + size);
                    only_fitting(&mut fewer);
                    let mut tries = vec![fewer.clone()];
                    // Without the step (or a dream and its undo), the call may write fewer rows
                    // before the place where the fault has to strike, or more.
                    if let (1 | 2, Some(j)) =
                        (size, fewer.iter().position(|s| s.fault != Fault::None))
                    {
                        tries.extend(elsewhere(fewer[j]).into_iter().map(|s| {
                            let mut timed = fewer.clone();
                            timed[j] = s;
                            timed
                        }));
                    }
                    let mut went = false;
                    for few in tries {
                        if let Some(new) = Box::pin(self.shows(&few, &d)).await {
                            (steps, d) = (few, new);
                            went = true;
                            break;
                        }
                    }
                    if !went {
                        i += if size == 2 { 1 } else { size };
                    }
                }
                size = if size == 3 { 2 } else { size / 2 };
            }
            for i in 0..steps.len() {
                for simple in simpler(steps[i]) {
                    let mut other = steps.clone();
                    other[i] = simple;
                    if let Some(new) = Box::pin(self.shows(&other, &d)).await {
                        (steps, d) = (other, new);
                        break;
                    }
                }
            }
            // The two calls one after the other, the fault in the second.
            for i in 0..steps.len() {
                let Some(op) = steps[i].beside else { continue };
                let second = Step {
                    op,
                    beside: None,
                    ..steps[i]
                };
                // The same step again when no fault is in it.
                for second in elsewhere(second).into_iter().chain([second]) {
                    let mut other = steps.clone();
                    other.splice(i..=i, [plain(steps[i].op), second]);
                    if let Some(new) = Box::pin(self.shows(&other, &d)).await {
                        (steps, d) = (other, new);
                        break;
                    }
                }
            }
            if steps == before {
                return (steps, d);
            }
        }
    }
}

/// Every step does something in the state the ones before it lead to.
fn in_order(steps: &[Step]) -> bool {
    let mut m = Model::default();
    steps.iter().all(|s| {
        let mut fits = m.valid(s.op);
        let after = m.after(s.op).remove(0);
        if let Some(op) = s.beside {
            fits &= m.valid(op) || after.valid(op);
        }
        m = after;
        if let Some(op) = s.beside {
            m = m.after(op).remove(0);
        }
        fits
    })
}

/// Takes out what depended on a step that went out.
fn only_fitting(steps: &mut Vec<Step>) {
    while let Some(bad) = (0..steps.len()).find(|&n| !in_order(&steps[..=n])) {
        steps.remove(bad);
    }
}

/// The same fault at the other places of the call, the first one first.
fn elsewhere(s: Step) -> Vec<Step> {
    let (make, n): (fn(u32) -> Fault, u32) = match s.fault {
        Fault::None => return Vec::new(),
        Fault::Refused(_) => (Fault::Refused, 12),
        Fault::Unanswered(_) => (Fault::Unanswered, 5),
        Fault::Cancelled(n) => (Fault::Cancelled, n),
    };
    (1..=n)
        .map(|n| Step {
            fault: make(n),
            ..s
        })
        .collect()
}

/// The same fault, earlier in the call.
fn earlier(s: Step) -> Vec<Step> {
    let all = elsewhere(s);
    let here = all.iter().position(|o| *o == s).unwrap_or(all.len());
    all[..here].to_vec()
}

fn simpler(s: Step) -> Vec<Step> {
    let mut out = Vec::new();
    if s.beside.is_some() {
        out.push(plain(s.op));
        out.extend(s.beside.map(plain));
        out.push(Step { beside: None, ..s });
        out.extend(elsewhere(Step { beside: None, ..s }));
    }
    if s.fault != Fault::None {
        out.push(Step {
            fault: Fault::None,
            ..s
        });
    }
    if let Correct(_, new) = s.op {
        out.push(Step {
            op: Store(new),
            ..s
        });
    }
    if let Dream(id, Claims::Both(v, w)) = s.op {
        for c in [Claims::Value(v), Claims::Entry(LIST, w)] {
            let one = Step {
                op: Dream(id, c),
                ..s
            };
            out.push(one);
            out.extend(elsewhere(one));
        }
    }
    if let Fault::Cancelled(_) = s.fault {
        for fault in [Fault::Unanswered(3), Fault::Refused(6)] {
            out.extend(earlier(Step { fault, ..s }));
        }
    }
    out.extend(earlier(s));
    out
}

// ── known faults ─────────────────────────────────────────────────────────

fn with(op: Op, fault: Fault, then: Then) -> Step {
    Step {
        fault,
        then,
        ..plain(op)
    }
}

/// The shortest sequence of each open issue, as the shrinking leaves it.
fn witnesses() -> Vec<(u32, Vec<Step>)> {
    vec![
        (
            2485,
            vec![
                plain(Set(OLD, "granite")),
                plain(Legacy),
                plain(Forget(OLD)),
            ],
        ),
        (
            2486,
            vec![
                plain(Set(ROLE, "granite")),
                with(Forget(ROLE), Fault::Refused(1), Then::Repeat),
            ],
        ),
        (
            2778,
            vec![Step {
                beside: Some(ForgetNote(1)),
                ..with(Store(1), Fault::Unanswered(1), Then::Restart)
            }],
        ),
        (
            2486,
            vec![
                plain(Set(CHOICE, "north")),
                plain(Challenge),
                with(Resolve(true), Fault::Refused(1), Then::Repeat),
            ],
        ),
        (
            2486,
            vec![
                plain(Set(CHOICE, "north")),
                plain(Challenge),
                with(Resolve(false), Fault::Refused(1), Then::Repeat),
            ],
        ),
    ]
}

/// The issue that these steps and this difference are. Each arm names every
/// step and every row: one step more, or one row more, is a new difference.
fn known(steps: &[Step], d: &Difference) -> Option<u32> {
    let (last, before) = steps.split_last()?;
    let ops: Vec<Op> = before.iter().map(|s| s.op).collect();
    let calm = before.iter().all(|s| *s == plain_like(*s));
    let shown = (d.when, d.view);
    let only = |extra: &[Row], missing: &[Row]| {
        let sorted = |rows: &[Row]| {
            let mut out = rows.to_vec();
            out.sort();
            out
        };
        sorted(&d.extra) == sorted(extra) && sorted(&d.missing) == sorted(missing)
    };
    // What one write leaves.
    let written = |op: Op| match op {
        Set(k, v) => Some(row(k, "scalar", v)),
        Add(k, v) => Some(row(k, "member", v)),
        World(v) => Some(row(CITED, "world", v)),
        _ => None,
    };
    // The same from a single call, or from a dream over a new note.
    let one = match ops[..] {
        [op] => written(op),
        [Store(i), Dream(j, Claims::Value(v))] if i == j => Some(row(ROLE, "scalar", v)),
        [Store(i), Dream(j, Claims::Entry(k, v))] if i == j => Some(row(k, "member", v)),
        _ => None,
    };
    let forgets = |op: Op, k: &str| match op {
        Forget(f) => f == k,
        ForgetEntity => k != CITED,
        ForgetWorld => k == CITED,
        _ => false,
    };
    // The bank before the last step, without a fault.
    let held = || {
        ops.iter()
            .fold(Model::default(), |m, op| m.after(*op).remove(0))
    };
    // Not when only the answer was lost: then the forget is in the bank.
    let unsaved = matches!(last.fault, Fault::Refused(_) | Fault::Cancelled(_));

    // #2485: an old name, forgotten.
    if let ([Set(k, v), Legacy], Forget(k2)) = (&ops[..], last.op)
        && calm
        && *last == plain_like(*last)
        && *k == OLD
        && k2 == OLD
        && shown == ("answered", "startup")
        && only(&[row(OLD, "scalar", v)], &[])
    {
        return Some(2485);
    }
    // #2486: a forget whose save failed is made again and finds nothing to
    // save. All that it forgot is back, or the history of an empty slot.
    if calm
        && unsaved
        && last.beside.is_none()
        && matches!(last.op, Forget(_) | ForgetEntity)
        && d.when == "repeated"
        && d.missing.is_empty()
    {
        let mut facts = held().rows();
        facts.retain(|r| {
            [OLD, ROLE, LIST, CHOICE]
                .iter()
                .any(|k| r.0 == *k && forgets(last.op, k))
        });
        let past = |r: &Row| {
            let here = |k, v| forgets(last.op, k) && r.0 == k && r.2 == v;
            ops.iter().any(|op| match *op {
                Set(k, v) | Add(k, v) | Dream(_, Claims::Entry(k, v)) => here(k, v),
                Dream(_, Claims::Value(v)) => here(ROLE, v),
                Dream(_, Claims::Both(v, w)) => here(ROLE, v) || here(LIST, w),
                _ => false,
            })
        };
        if match d.view {
            "startup" => !facts.is_empty() && d.extra == facts,
            "copy" => facts.is_empty() && d.extra.iter().all(past),
            _ => false,
        } {
            return Some(2486);
        }
    }
    // The same of a world fact, or when the second forget is another caller's,
    // who waited.
    if let Some(r) = &one
        && calm
        && unsaved
        && forgets(last.op, &r.0)
        && match last.beside {
            None => last.op == ForgetWorld && shown == ("repeated", "startup"),
            Some(op) => forgets(op, &r.0) && shown == ("failed", "startup"),
        }
        && only(std::slice::from_ref(r), &[])
    {
        return Some(2486);
    }
    // With #2486: a dispute was settled, the save failed, and the repeat finds
    // it settled and saves nothing.
    if let Resolve(accept) = last.op
        && calm
        && ops.len() == 2
        && let (Set(CHOICE, v), Challenge) = (ops[0], ops[1])
        && matches!(last.fault, Fault::Refused(_))
        && last.beside.is_none()
        && shown == ("repeated", "startup")
    {
        let disputed = row(CHOICE, "contested", "south");
        let (extra, missing) = if accept {
            (
                vec![disputed, row(CHOICE, "scalar", v)],
                vec![row(CHOICE, "scalar", "south")],
            )
        } else {
            (vec![disputed], vec![])
        };
        if d.extra == extra && d.missing == missing {
            return Some(2486);
        }
    }
    // #2778: a forget that waited behind a save whose answer was lost.
    if ops.is_empty()
        && matches!(last.fault, Fault::Unanswered(_) | Fault::Cancelled(_))
        && d.when == "failed"
        && let Some(forget) = last.beside
    {
        let left = match (last.op, forget) {
            (Store(i), ForgetNote(j)) if i == j => {
                d.missing.is_empty() && d.extra == [row("note", "live", &i.to_string())]
            }
            (op, forget) => written(op)
                .is_some_and(|r| forgets(forget, &r.0) && only(std::slice::from_ref(&r), &[])),
        };
        if left {
            return Some(2778);
        }
    }
    None
}

/// The step as it is without a fault; `then` means nothing in it.
fn plain_like(s: Step) -> Step {
    Step {
        then: s.then,
        ..plain(s.op)
    }
}

async fn check(runner: &mut Runner, seed: u64, steps: Vec<Step>, found: &mut Vec<String>) {
    let mut left = steps;
    // A known fault is taken out and the rest of the sequence goes on.
    while let Some((i, d)) = Box::pin(runner.play(&left)).await {
        let first = d.clone();
        let (few, short) = Box::pin(runner.shrink(left[..=i].to_vec(), d)).await;
        match known(&few, &short) {
            Some(issue) => eprintln!("seed={seed} known #{issue}: {few:?}"),
            None => {
                eprintln!("seed={seed} first {first:?}");
                eprintln!("seed={seed} NEW {few:?} {short:?}");
                if Instant::now() > runner.until {
                    eprintln!("time was up before this was the shortest, run seed {seed} alone");
                }
                found.push(format!("seed {seed}: {few:#?}\n{short:#?}"));
            }
        }
        left.remove(i);
        only_fitting(&mut left);
    }
    eprintln!("seed={seed} done");
}

/// Seed 3002: the second dream's only claim is too long for a list. The real
/// pass counts that and finishes, so the undo takes that empty run and not the
/// dream before it. [`dream`] has to end its run the same way.
fn refused_entry() -> Vec<Step> {
    [
        Set(ROLE, "violin"),
        Store(11),
        Dream(11, Claims::Both("harbor", "harbor")),
        Store(31),
        Dream(31, Claims::Entry(LIST, SCROLL)),
        Undo,
    ]
    .map(plain)
    .into()
}

#[tokio::test]
#[ignore = "startup_ci.py supplies a disposable bank and the offline embedder"]
async fn bank_operations() {
    let started = Instant::now();
    let set = |name| std::env::var(name).ok();
    let seeds: Vec<u64> = match set("PL_BANK_SEEDS") {
        None => SEEDS.to_vec(),
        Some(range) => {
            let (from, to) = range.split_once("..").expect("<first>..<end>");
            (from.parse().unwrap()..to.parse().unwrap()).collect()
        }
    };
    let seconds = set("PL_BANK_SECONDS").map(|s| s.parse().unwrap());
    let last = started + Duration::from_secs(seconds.unwrap_or(u64::from(u32::MAX)));
    // The checks of startup_ci.py have a minute; random_bank.py has more.
    let until = seconds.map_or(started + SHRINK, |_| last + 6 * SHRINK);
    let mut runner = Runner::new(until).await;
    let mut found = Vec::new();
    let journal = [
        Store(1),
        Dream(1, Claims::Both("granite", "harbor")),
        Store(2),
        Dream(2, Claims::Value("violin")),
        ForgetNote(1),
        Undo,
        Undo,
    ]
    .map(plain);
    if let Some((i, d)) = Box::pin(runner.play(&journal)).await {
        found.push(format!("journal step {i}: {d:#?}"));
    }
    for (issue, steps) in witnesses() {
        match Box::pin(runner.play(&steps)).await {
            None if runner.unordered => {
                eprintln!("known #{issue} was not tried: the two calls came in another order")
            }
            None => eprintln!("known #{issue} does not show any more"),
            Some((_, d)) if known(&steps, &d) == Some(issue) => {}
            Some((_, d)) => found.push(format!("known #{issue} changed: {d:#?}")),
        }
    }
    if let Some((_, d)) = Box::pin(runner.play(&refused_entry())).await {
        found.push(format!("an undo after a refused entry: {d:#?}"));
    }
    for seed in seeds {
        if Instant::now() > last {
            eprintln!("time is up before seed={seed}");
            break;
        }
        eprintln!("seed={seed}");
        let steps = generate(seed, LENGTH);
        Box::pin(check(&mut runner, seed, steps, &mut found)).await;
    }
    assert!(found.is_empty(), "{}", found.join("\n\n"));
}

/// Seed 930233: the second dream had read its note when the note was
/// forgotten. It wrote nothing, and an undo takes back that empty run.
#[test]
fn an_undo_takes_the_empty_run_of_an_overtaken_dream_first() {
    let mut m = Model::default();
    for op in [
        Set(ROLE, "spruce"),
        Store(3),
        Dream(3, Claims::Value("violin")),
        Store(25),
        ForgetNote(25),
    ] {
        m = m.after(op).remove(0);
    }
    m = m.overtaken();
    for want in ["violin", "spruce"] {
        m = m.after(Undo).remove(0);
        assert_eq!(m.value(ROLE), Some(want));
    }
}

#[test]
fn an_undo_leaves_an_entry_that_was_put_back() {
    let after = |ops: &[Op]| {
        let one = |ms: Vec<Model>, op: &Op| each(&ms, |m| m.after(*op));
        let mut roles: Vec<Vec<Row>> = ops
            .iter()
            .fold(vec![Model::default()], one)
            .iter()
            .map(|m| m.rows().into_iter().filter(|r| r.0 == ROLE).collect())
            .collect();
        roles.sort();
        roles
    };
    let mut ops = vec![
        Set(ROLE, "granite"),
        Store(1),
        Dream(1, Claims::Entry(ROLE, "violin")),
        Remove(ROLE, "violin"),
        Undo,
    ];
    let left = |kind| vec![row(ROLE, kind, "granite")];
    assert_eq!(after(&ops), [left("member"), left("scalar")]);
    ops.insert(4, Add(ROLE, "violin"));
    let both = ["granite", "violin"].map(|v| row(ROLE, "member", v));
    assert_eq!(after(&ops), [both.to_vec()]);
}

#[test]
fn undo_after_a_direct_removal_keeps_an_empty_slot_empty() {
    for seed in (2_809_000..2_809_400).step_by(4) {
        let steps = generate(seed, LENGTH);
        assert!(in_order(&steps), "{steps:?}");
        let models = steps.iter().fold(vec![Model::default()], |ms, step| {
            each(&ms, |m| m.after(step.op))
        });
        assert!(!models.is_empty());
        for m in models {
            assert!(m.rows().iter().all(|r| r.0 != ROLE), "{steps:?}");
        }
    }
}
