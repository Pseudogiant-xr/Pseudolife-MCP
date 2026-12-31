//! Merging, renaming and pruning episodes while PostgreSQL refuses a write:
//! the call answers a failure and changes neither the bank nor memory, and
//! the same call again does all of its work.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank and one
//! process each.

use super::*;

// Each call is a large future: on the heap, or a debug build runs out of the
// test thread's stack.
type Call<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn post<'a>(f: &'a Fixture, path: &'a str, body: Value) -> Call<'a, Value> {
    Box::pin(async move {
        let out = super::http(f, "POST", path, Some(body)).await;
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{path}: {e}: {out}"))
    })
}

fn tool<'a>(f: &'a Fixture, name: &'a str, args: Value, key: &'a str) -> Call<'a, Value> {
    Box::pin(super::tool(f, name, args, Some(key)))
}

/// The key of the session under `title`.
fn key_of(title: &str) -> String {
    title.replace(' ', "-")
}

/// A session with one note, titled, and closed unless `open`.
async fn session(f: &Fixture, title: &str, open: bool) -> String {
    let key = &key_of(title);
    super::start(f, key).await;
    let note = json!({"text": format!("{title} wrote this note")});
    let out = tool(f, "memory_store", note, key).await;
    assert_eq!(out["stored"], true, "{title}: {out}");
    let named = tool(f, "memory_session_title", json!({"title": title}), key).await;
    if !open {
        close(f, key).await;
    }
    named["id"].as_str().expect("an id").to_string()
}

async fn close(f: &Fixture, key: &str) {
    let body = json!({"session_key": key, "run_dream": false});
    post(f, "/api/episode/end", body).await;
}

/// The episodes, notes and outcomes of scenario `n` (their titles, texts and
/// tasks start with it), each episode named by its title: in the bank, and
/// without the outcomes in memory.
#[derive(Debug, PartialEq, Clone)]
struct State {
    bank: BTreeSet<String>,
    outcomes: BTreeSet<String>,
    memory: BTreeSet<String>,
}

async fn state(f: &Fixture, side: &Side, n: &str) -> State {
    let episode = |t: &str, from: f64, to: Option<f64>, parent: Option<&str>| {
        format!("episode {t}, {from:?} to {to:?}, in {parent:?}")
    };
    let note = |text: &str, t: Option<&str>, stamp: Option<&str>| {
        format!("note '{text}' in {t:?}, stamped {stamp:?}")
    };
    let like = format!("{n} %");
    let params: [&(dyn tokio_postgres::types::ToSql + Sync); 1] = [&like];
    let rows = |sql: &'static str| side.client.query(sql, &params);
    let mut bank: BTreeSet<String> = rows(
        "SELECT e.title, e.started_at, e.ended_at, coalesce(p.title, e.parent_id) \
         FROM episodes e LEFT JOIN episodes p ON p.id = e.parent_id WHERE e.title LIKE $1",
    )
    .await
    .unwrap()
    .iter()
    .map(|r| episode(r.get(0), r.get(1), r.get(2), r.get(3)))
    .collect();
    bank.extend(
        rows(
            "SELECT n.text, e.title, n.episode_title FROM entries n \
             LEFT JOIN episodes e ON e.id = n.episode_id WHERE n.text LIKE $1",
        )
        .await
        .unwrap()
        .iter()
        .map(|r| note(r.get(0), r.get(1), r.get(2))),
    );
    let outcomes = rows(
        "SELECT s.task, e.title FROM outcome_signals s \
         LEFT JOIN episodes e ON e.id = s.episode_id WHERE s.task LIKE $1",
    )
    .await
    .unwrap()
    .iter()
    .map(|r| {
        let (task, title): (String, Option<String>) = (r.get(0), r.get(1));
        format!("{task} in {title:?}")
    })
    .collect();
    let ws = f.ready.write.lock().await;
    let title = |id: Option<&str>| id.and_then(|id| ws.log.get(id)).map(|e| e.title.as_str());
    let starts = |s: &str| s.starts_with(&like[..like.len() - 1]);
    let mut memory: BTreeSet<String> = ws
        .log
        .episodes
        .iter()
        .filter(|e| starts(&e.title))
        .map(|e| {
            let parent = e.parent_id.as_deref();
            episode(&e.title, e.started_at, e.ended_at, title(parent).or(parent))
        })
        .collect();
    let resident = f.ready.bank.read().unwrap();
    memory.extend(
        resident
            .entries
            .iter()
            .filter(|e| starts(&e.text))
            .map(|e| {
                note(
                    &e.text,
                    title(e.episode_id.as_deref()),
                    e.episode_title.as_deref(),
                )
            }),
    );
    State {
        bank,
        outcomes,
        memory,
    }
}

/// PostgreSQL refuses `events` on `table`, at the statement or at COMMIT.
async fn refuse(side: &Side, (table, events, late): (&str, &str, bool)) {
    let (constraint, when) = if late {
        ("CONSTRAINT", "AFTER")
    } else {
        ("", "BEFORE")
    };
    let deferred = if late {
        "DEFERRABLE INITIALLY DEFERRED"
    } else {
        ""
    };
    side.exec(&format!(
        "CREATE OR REPLACE FUNCTION refuse_write() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'the disk is full'; END $$; \
         CREATE {constraint} TRIGGER refuse {when} {events} ON {table} {deferred} \
         FOR EACH ROW EXECUTE FUNCTION refuse_write()"
    ))
    .await;
}

async fn accept(side: &Side, (table, _, _): (&str, &str, bool)) {
    side.exec(&format!("DROP TRIGGER refuse ON {table}")).await;
}

/// One call on episodes of its own, and what it leaves.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Merge,
    MergeIntoNew,
    Rename,
    Title,
    /// The title opens a session.
    TitleNew,
    Prune,
    /// The empty episode gets a new title, or the one it has.
    RenameEmpty,
    KeepEmpty,
}

const OPS: [Op; 6] = [
    Op::Merge,
    Op::MergeIntoNew,
    Op::Rename,
    Op::Title,
    Op::TitleNew,
    Op::Prune,
];

struct Scenario {
    op: Op,
    n: String,
    /// The two closed sessions and the open one.
    ids: [String; 3],
    path: &'static str,
    body: Value,
}

impl Scenario {
    /// Two closed sessions, the first with a sub-episode and an outcome, and
    /// an open one.
    async fn new(f: &Fixture, side: &Side, op: Op, n: usize) -> Scenario {
        let n = format!("{n:02}");
        let (a, b, t) = (format!("{n} a"), format!("{n} b"), format!("{n} target"));
        let a_id = session(f, &a, true).await;
        let a = key_of(&a);
        let sub = json!({"title": format!("{n} sub")});
        tool(f, "memory_episode_start", sub, &a).await;
        let text = json!({"text": format!("{n} sub wrote this note")});
        tool(f, "memory_store", text, &a).await;
        close(f, &a).await;
        let b_id = session(f, &b, false).await;
        let t_id = session(f, &t, true).await;
        side.exec(&format!(
            "INSERT INTO outcome_signals (task, outcome, episode_id, created_at) \
             VALUES ('{n} outcome', 'success', '{a_id}', 5)"
        ))
        .await;
        if matches!(op, Op::Prune | Op::RenameEmpty | Op::KeepEmpty) {
            side.exec(&format!(
                "INSERT INTO episodes (id, title, started_at, ended_at) \
                 VALUES ('{n}empty', '{n} empty', 1, 2)"
            ))
            .await;
            let ws = &mut f.ready.write.lock().await;
            let mut empty = ws.log.episodes[0].clone();
            (empty.id, empty.title) = (format!("{n}empty"), format!("{n} empty"));
            (empty.started_at, empty.ended_at) = (1.0, Some(2.0));
            (empty.hint, empty.session_key, empty.parent_id) = (None, None, None);
            ws.log.put(empty);
        }
        Scenario::call(op, n, [a_id, b_id, t_id])
    }

    /// Another call on the same episodes.
    fn call(op: Op, n: String, ids: [String; 3]) -> Scenario {
        let [a_id, b_id, t_id] = &ids;
        let sources = json!([a_id, b_id]);
        let empty = format!("{n}empty");
        let (path, body) = match op {
            Op::Merge => (
                "/api/episodes/merge",
                json!({"sources": sources, "into": t_id}),
            ),
            Op::MergeIntoNew => (
                "/api/episodes/merge",
                json!({"sources": sources, "title": format!("{n} new")}),
            ),
            Op::Rename => (
                "/api/episodes/rename",
                json!({"id": a_id, "title": format!("{n} renamed")}),
            ),
            Op::Title => ("", json!({"title": format!("{n} renamed")})),
            Op::TitleNew => ("", json!({"title": format!("{n} fresh")})),
            Op::Prune => ("/api/episodes/prune", json!({})),
            Op::RenameEmpty => (
                "/api/episodes/rename",
                json!({"id": empty, "title": format!("{n} filled")}),
            ),
            Op::KeepEmpty => (
                "/api/episodes/rename",
                json!({"id": empty, "title": format!("{n} empty")}),
            ),
        };
        Scenario {
            op,
            n,
            ids,
            path,
            body,
        }
    }

    /// The answer of a success, or the refusal.
    async fn ask(&self, f: &Fixture) -> Result<Value, Value> {
        let session = match self.op {
            Op::Title => Some("target"),
            Op::TitleNew => Some("fresh"),
            _ => None,
        };
        let out = if let Some(session) = session {
            let key = key_of(&format!("{} {session}", self.n));
            tool(f, "memory_session_title", self.body.clone(), &key).await
        } else {
            post(f, self.path, self.body.clone()).await
        };
        if out["ok"] == true || out.get("deleted").is_some() {
            Ok(out)
        } else {
            Err(out)
        }
    }

    /// What is wrong after the call succeeded with `out`, if anything.
    fn faults(&self, out: &Value, before: &State, after: &State) -> Vec<String> {
        let n = &self.n;
        let mut faults = Vec::new();
        let mut check = |what: &str, holds: bool| {
            if !holds {
                faults.push(format!("{what}: {after:#?}"));
            }
        };
        check("memory and bank differ", after.memory == after.bank);
        let has = |line: String| after.bank.contains(&line);
        let gone = |title: &str| {
            let line = format!("episode {n} {title},");
            !after.bank.iter().any(|l| l.starts_with(&line))
        };
        let note = |of: &str, title: &str| {
            format!(
                "note '{n} {of} wrote this note' in Some(\"{title}\"), stamped Some(\"{title}\")"
            )
        };
        match self.op {
            Op::Merge | Op::MergeIntoNew => {
                let title = match self.op {
                    Op::Merge => format!("{n} target"),
                    _ => format!("{n} new"),
                };
                check("a source is left", gone("a") && gone("b"));
                check("a note was left", has(note("a", &title)));
                check("a note was left", has(note("b", &title)));
                check(
                    "a sub-episode's note moved",
                    has(note("sub", &format!("{n} sub"))),
                );
                check(
                    "the sub-episode was left",
                    after.bank.iter().any(|l| {
                        l.starts_with(&format!("episode {n} sub,"))
                            && l.ends_with(&format!("in Some(\"{title}\")"))
                    }),
                );
                check(
                    "the outcome was left",
                    after.outcomes == [format!("{n} outcome in Some({title:?})")].into(),
                );
                check("the count", out["entries_moved"] == 2);
            }
            Op::Rename | Op::Title => {
                let of = if self.op == Op::Rename { "a" } else { "target" };
                check("the old title is left", gone(of));
                check("a stamp is left", has(note(of, &format!("{n} renamed"))));
            }
            Op::TitleNew => {
                check("no session is open", !gone("fresh"));
                check("more is new", after.bank.len() == before.bank.len() + 1);
            }
            Op::Prune => {
                check("the empty episode is left", gone("empty"));
                check("more is gone", after.bank.len() + 1 == before.bank.len());
                check("the count", out["deleted"] == 1);
            }
            Op::RenameEmpty | Op::KeepEmpty => unreachable!("only in pairs"),
        }
        faults
    }
}

/// Every write of every call refused once, at its statement, and one at
/// COMMIT: the call answers a failure, bank and memory stay as they were,
/// also when it is repeated too early, and once PostgreSQL takes writes again
/// the same call does all of its work. An episode of another session that
/// waits to be saved is neither saved with it, nor in its way, nor forgotten.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_refused_episode_call_changes_nothing_and_its_repeat_does_the_work() {
    let side = Side::open().await;
    let f = super::open("episode-refused-call", YAML).await;
    let mut faults: Vec<String> = Vec::new();
    let mut n = 0;
    for op in OPS {
        let upsert = "INSERT OR UPDATE";
        let refusals: &[(&str, &str, bool)] = match op {
            Op::Merge | Op::MergeIntoNew => &[
                ("entries", "UPDATE", false),
                ("episodes", upsert, false),
                ("episodes", "DELETE", false),
                ("outcome_signals", "UPDATE", false),
                ("entries", "UPDATE", true),
            ],
            Op::Rename | Op::Title => &[
                ("entries", "UPDATE", false),
                ("episodes", upsert, false),
                ("entries", "UPDATE", true),
            ],
            Op::TitleNew => &[("episodes", upsert, false), ("episodes", upsert, true)],
            Op::Prune => &[("episodes", "DELETE", false), ("episodes", "DELETE", true)],
            Op::RenameEmpty | Op::KeepEmpty => unreachable!("only in pairs"),
        };
        for &refusal in refusals {
            n += 1;
            let at = format!("{op:?}, {refusal:?}");
            let s = Scenario::new(&f, &side, op, n).await;
            let before = state(&f, &side, &s.n).await;
            assert_eq!(before.bank, before.memory, "{at}: the start");
            side.exec(
                "ALTER TABLE episodes ADD CONSTRAINT waits \
                 CHECK (session_key NOT LIKE 'waits-%') NOT VALID",
            )
            .await;
            let waits = format!("waits-{n}");
            super::start(&f, &waits).await;
            refuse(&side, refusal).await;
            for _ in 0..2 {
                if let Ok(out) = s.ask(&f).await {
                    faults.push(format!("{at}: the refused call answered {out}"));
                }
            }
            if state(&f, &side, &s.n).await != before {
                faults.push(format!("{at}: the refused call changed something"));
            }
            accept(&side, refusal).await;
            match s.ask(&f).await {
                Err(out) => faults.push(format!("{at}: the repeat answered {out}")),
                Ok(out) => {
                    let after = state(&f, &side, &s.n).await;
                    let wrong = s.faults(&out, &before, &after);
                    faults.extend(wrong.into_iter().map(|w| format!("{at}: {w}")));
                }
            }
            // After an unanswered COMMIT the bank was read again, which drops
            // what waited, as a restart does.
            if !refusal.2 && index_of(&f.ready, &waits).await.is_none() {
                faults.push(format!("{at}: another session's episode is forgotten"));
            }
            side.exec("ALTER TABLE episodes DROP CONSTRAINT waits")
                .await;
        }
    }
    assert!(faults.is_empty(), "{}", faults.join("\n"));
    super::start(&f, "last").await;
    assert_bank_is_resident(&side, &f.ready, "after the last change").await;
}

/// Lets `ask` run until it waits for the write lock, which the caller holds:
/// it is past the check that every call starts with, and among the writes.
async fn waits_for_the_lock<T>(f: &Fixture, ask: &mut (impl Future<Output = T> + Unpin)) {
    let others = f.ready.writes.running();
    let started = async {
        while f.ready.writes.running() == others {
            tokio::select! {
                _ = &mut *ask => panic!("the call did not wait"),
                () = tokio::time::sleep(std::time::Duration::from_millis(5)) => (),
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), started)
        .await
        .expect("the call reaches the write lock");
}

/// Until both ends of the session `pid` know that it is gone.
async fn gone(ready: &Ready, side: &Side, pid: i32) {
    let ended = async {
        loop {
            let left = "SELECT count(*) FROM pg_stat_activity WHERE pid = $1";
            let row = side.client.query_one(left, &[&pid]).await.unwrap();
            if row.get::<_, i64>(0) == 0 && ready.storage.client().is_closed() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    let ended = tokio::time::timeout(std::time::Duration::from_secs(60), ended).await;
    ended.expect("the lost session ends");
}

/// Two scenarios print the same when they are in the same state: without
/// their number, the ids and the times.
fn plain(n: &str, what: String) -> String {
    let varies = regex::Regex::new(r"[0-9a-f]{32}|\b\d{10}\.\d+").unwrap();
    let what = varies.replace_all(&what, "…").into_owned();
    what.replace(&format!("{n} "), "NN ")
        .replace(&format!("{n}empty"), "NNempty")
}

/// The same call twice, the first with its COMMIT's answer lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_episode_call_during_a_lost_commit_answer_never_works_from_old_memory() {
    let pairs: Vec<(Op, Op)> = OPS.iter().map(|&op| (op, op)).collect();
    during_a_lost_answer("episode-lost-answer", &pairs).await;
}

/// Two different calls, the first with its COMMIT's answer lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn another_episode_call_during_a_lost_commit_answer_never_works_from_old_memory() {
    let pairs = [
        (Op::Rename, Op::Merge),
        (Op::Merge, Op::Rename),
        (Op::Title, Op::Merge),
        (Op::RenameEmpty, Op::Prune),
        (Op::Prune, Op::RenameEmpty),
        (Op::RenameEmpty, Op::KeepEmpty),
    ];
    during_a_lost_answer("episode-lost-answer-2", &pairs).await;
}

/// The connection is cut after the database took the COMMIT of one call and
/// before its answer arrived, while another call is made. A call that already
/// waited holds the lost connection: it answers a failure, and made again it
/// does its work. A call that gets the new connection before the first one
/// has even heard of the loss reads the bank again and does its work at once.
/// Either way the end is that of the two calls made one after the other.
async fn during_a_lost_answer(root: &str, pairs: &[(Op, Op)]) {
    let side = Side::open().await;
    let wire = Wire::open().await;
    let f = super::open_at(root, YAML, wire.dsn.clone()).await;
    let mut faults: Vec<String> = Vec::new();
    let mut n = 0;
    for &(first, second) in pairs {
        let mut both = async || {
            n += 1;
            // Any of the two may need the empty episode.
            let needs = [first, second];
            let needs = needs.iter().find(|op| !OPS[..5].contains(op));
            let made = Scenario::new(&f, &side, *needs.unwrap_or(&first), n).await;
            let call = |op| Scenario::call(op, made.n.clone(), made.ids.clone());
            (call(first), call(second), made.n.clone())
        };
        let seen = async |n: &str| plain(n, format!("{:#?}", state(&f, &side, n).await));
        let said = |n: &str, out: &Result<Value, Value>| plain(n, format!("{out:?}"));

        // One after the other, undisturbed.
        let (one, two, n) = both().await;
        let before = seen(&n).await;
        one.ask(&f).await.unwrap();
        let between = seen(&n).await;
        assert_ne!(before, between, "{first:?}: the control changed nothing");
        let answer = said(&n, &two.ask(&f).await);
        let after = seen(&n).await;

        for reconnects in [false, true] {
            let at = format!("{second:?} after {first:?}, on the new connection: {reconnects}");
            let (one, two, n) = both().await;
            let ready = f.svc.ensure_init_inner().await.unwrap();
            let pid = "SELECT pg_backend_pid()";
            let pid = ready.storage.client().query_one(pid, &[]).await.unwrap();
            let heard = crate::txn::unheard::arm();
            wire.arm(super::At::Commit, super::Answer::Cut);
            let mut one = Box::pin(one.ask(&f));
            waits_for_the_lock(&f, &mut one).await;
            let minute = std::time::Duration::from_secs(60);
            let reached = tokio::time::timeout(minute, wire.state.reached.notified());
            reached.await.expect("the COMMIT reaches the database");
            assert!(f.ready.write.try_lock().is_err(), "{at}");
            let mut asked = Box::pin(two.ask(&f));
            if !reconnects {
                waits_for_the_lock(&f, &mut asked).await;
            }
            wire.state.release.notify_one();
            gone(&ready, &side, pid.get(0)).await;
            if reconnects {
                // Until it waits for the first call, be it to read the bank
                // or, wrongly, to write.
                while f.ready.writes.running() < 2 && !crate::txn::commit_outcome_unknown() {
                    tokio::select! {
                        out = &mut asked => panic!("{at}: it did not wait: {out:?}"),
                        () = tokio::time::sleep(std::time::Duration::from_millis(5)) => (),
                    }
                }
            }
            drop(heard);
            let (lost, mut out) = tokio::join!(one, asked);
            if let Ok(out) = lost {
                faults.push(format!("{at}: the call that lost its answer gave {out}"));
            }
            if !reconnects {
                if let Ok(out) = &out {
                    faults.push(format!("{at}: the waiting call answered {out}"));
                }
                // What the bank holds is what counts until it is read again.
                let bank = |s: &str| s.split("    memory: ").next().unwrap().to_string();
                let held = seen(&n).await;
                if bank(&held) != bank(&between) {
                    faults.push(format!("{at}: holds {held}, not {between}"));
                }
                out = two.ask(&f).await;
            }
            if said(&n, &out) != answer {
                faults.push(format!("{at}: answered {}, not {answer}", said(&n, &out)));
            }
            let held = seen(&n).await;
            if held != after {
                faults.push(format!("{at}: in the end {held}, not {after}"));
            }
        }
    }
    assert!(faults.is_empty(), "{}", faults.join("\n"));
    super::start(&f, "last").await;
    assert_bank_is_resident(&side, &f.ready, "after the last change").await;
}

/// A call that waited on a lost connection fails also when memory holds
/// nothing for it to do, because memory may be behind the bank.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_episode_call_with_nothing_to_do_fails_on_a_lost_connection() {
    let side = Side::open().await;
    let f = super::open("episode-nothing-to-do", YAML).await;
    session(&f, "01 a", true).await;
    let calls = [
        ("rename", json!({"id": "gone", "title": "01 b"})),
        ("prune", json!({})),
        ("merge", json!({"sources": ["gone"], "title": "01 b"})),
        ("", json!({"title": "01 b", "episode": "gone"})),
    ];
    let mut faults: Vec<String> = Vec::new();
    for (call, body) in calls {
        let ask = async || match call {
            "" => tool(&f, "memory_session_title", body.clone(), &key_of("01 a")).await,
            _ => post(&f, &format!("/api/episodes/{call}"), body.clone()).await,
        };
        let connected = ask().await;
        assert!(connected.get("error").is_none(), "{call}: {connected}");
        let ready = f.svc.ensure_init_inner().await.unwrap();
        let pid = "SELECT pg_backend_pid()";
        let pid = ready.storage.client().query_one(pid, &[]).await.unwrap();
        let held = ready.write.lock().await;
        let mut waiting = Box::pin(ask());
        waits_for_the_lock(&f, &mut waiting).await;
        let pid: i32 = pid.get(0);
        side.exec(&format!("SELECT pg_terminate_backend({pid})"))
            .await;
        gone(&ready, &side, pid).await;
        drop(held);
        let out = waiting.await;
        if out.get("ok").is_some() || out.get("deleted").is_some() {
            faults.push(format!("{call} answered {out}"));
        }
        let again = ask().await;
        assert_eq!(again, connected, "{call}, made again");
    }
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

/// A merge into an episode that lies below one of its sources puts it where
/// the topmost of these stood, not below itself, where it would not count as
/// a session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_merge_into_an_episode_below_a_source_takes_the_place_of_the_source() {
    let side = Side::open().await;
    let f = super::open("episode-merge-below", YAML).await;
    // The sources among a chain of episodes, each below the one before; the
    // last one is the target.
    for (n, (chain, sources, parents)) in [
        (2, &[0][..], &[(1, None)][..]),
        (3, &[0, 1], &[(2, None)]),
        (3, &[0], &[(2, None), (1, Some(2))]),
        (3, &[1], &[(0, None), (2, Some(0))]),
        (4, &[0, 2], &[(3, None), (1, Some(3))]),
    ]
    .into_iter()
    .enumerate()
    {
        let key = format!("chain-{n}");
        let mut ids = vec![session(&f, &key, true).await];
        for i in 1..chain {
            let sub = json!({"title": format!("{key} sub {i}")});
            let sub = tool(&f, "memory_episode_start", sub, &key).await;
            ids.push(sub["id"].as_str().expect("an id").to_string());
        }
        close(&f, &key).await;
        let from: Vec<&String> = sources.iter().map(|&i| &ids[i]).collect();
        let body = json!({"sources": from, "into": ids[chain - 1]});
        let out = post(&f, "/api/episodes/merge", body).await;
        assert_eq!(out["ok"], true, "{key}: {out}");
        let sql = "SELECT id, parent_id FROM episodes WHERE id = ANY($1)";
        let rows = side.client.query(sql, &[&ids]).await.unwrap();
        let left: BTreeSet<(String, Option<String>)> =
            rows.iter().map(|r| (r.get(0), r.get(1))).collect();
        let right = parents
            .iter()
            .map(|&(i, p): &(usize, Option<usize>)| (ids[i].clone(), p.map(|p| ids[p].clone())))
            .collect();
        assert_eq!(left, right, "{key}");
        assert_bank_is_resident(&side, &f.ready, &key).await;
    }
}

/// Renaming an episode to the title it already has repairs the notes that an
/// earlier version left under an old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn renaming_again_repairs_the_titles_left_on_notes() {
    let side = Side::open().await;
    let f = super::open("episode-old-stamps", YAML).await;
    let id = session(&f, "01 a", false).await;
    let right = state(&f, &side, "01").await;
    for stale in ["'an old title'", "NULL"] {
        side.exec(&format!("UPDATE entries SET episode_title = {stale}"))
            .await;
        assert_ne!(state(&f, &side, "01").await, right);
        let body = json!({"id": id, "title": "01 a"});
        let out = post(&f, "/api/episodes/rename", body).await;
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(state(&f, &side, "01").await, right, "{stale}");
    }
}

/// Closing a session derives its title. When the answer to that save is
/// lost, the episode and its notes agree on the title once the bank is read
/// again, and closing it again closes it. When the save is refused, the
/// session still closes, under the title it had.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_close_whose_title_was_not_confirmed_leaves_one_title() {
    let side = Side::open().await;
    let wire = Wire::open().await;
    let f = super::open_at("episode-close-title", YAML, wire.dsn.clone()).await;
    for lost in [true, false] {
        let key = format!("lost-{lost}");
        super::start(&f, &key).await;
        let note = json!({"text": format!("a note of {key}")});
        tool(&f, "memory_store", note, &key).await;
        let refusal = ("entries", "UPDATE", false);
        if lost {
            wire.arm(super::At::Commit, super::Answer::Lost);
        } else {
            refuse(&side, refusal).await;
        }
        close(&f, &key).await;
        if lost {
            assert!(wire.fired(), "the title is saved first");
            close(&f, &key).await;
        } else {
            accept(&side, refusal).await;
        }
        let sql = "SELECT e.title, n.episode_title, e.ended_at IS NOT NULL FROM episodes e \
                   JOIN entries n ON n.episode_id = e.id WHERE e.session_key = $1";
        let row = side.client.query_one(sql, &[&key]).await.unwrap();
        let (title, stamp, closed): (String, String, bool) = (row.get(0), row.get(1), row.get(2));
        assert_eq!(title, stamp, "{key}");
        assert!(closed, "{key}");
        assert_eq!(crate::episodes::is_generic_title(&title), !lost, "{title}");
        assert_bank_is_resident(&side, &f.ready, &key).await;
    }
}
