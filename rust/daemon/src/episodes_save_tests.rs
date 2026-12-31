//! What a change to the episode log writes (spec W2.4): the rows PostgreSQL
//! is not known to hold and no others, with the bank always equal to what
//! rewriting every episode after every change left there.
//!
//! Run by `startup_ci.py` (`BANK_IDENTITY_CHECKS`), one fresh bank and one
//! process each, so the process-wide state below belongs to one test.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_postgres::Client;

use super::{Episode, SaveIn};
use crate::background::Duties;
use crate::service::Ready;
use crate::store::gate_tests::{Fixture, Who, fixture_dsn, open, open_at, try_call};

#[path = "episodes_refused_tests.rs"]
mod refused;
#[path = "storable_route_tests.rs"]
mod storable;

/// No extraction model: a closed session starts no dream here.
const YAML: &str = "memory:\n  dream:\n    enabled: false\n";

// ---- the rule before: every episode, rewritten after every change ----------

/// The log as each save saw it, while a test asks for it.
static SAVES: Mutex<Option<Vec<Vec<Episode>>>> = Mutex::new(None);

pub(super) fn note_save(episodes: &[Episode]) {
    if let Some(saves) = SAVES.lock().unwrap().as_mut() {
        saves.push(episodes.to_vec());
    }
}

/// The write-through as it was until this change, into `before.episodes`:
/// every row in log order, each committed on its own, stopping at the first
/// one refused. One call a save, as the round trips are not under test.
const REWRITE_EVERY_ROW: &str = "
CREATE SCHEMA before;
CREATE TABLE before.episodes (LIKE public.episodes INCLUDING ALL);
CREATE FUNCTION before.rewrite(text[], text[], text[], float8[], float8[], bool[], text[], text[])
RETURNS void LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  FOR r IN SELECT * FROM unnest($1, $2, $3, $4, $5, $6, $7, $8) WITH ORDINALITY
    AS e(id, title, hint, started_at, ended_at, closed, session_key, parent_id, n) ORDER BY n
  LOOP
    BEGIN
      INSERT INTO before.episodes VALUES (r.id, r.title, r.hint, r.started_at, r.ended_at,
        r.closed, r.session_key, r.parent_id)
      ON CONFLICT (id) DO UPDATE SET title = EXCLUDED.title, hint = EXCLUDED.hint,
        started_at = EXCLUDED.started_at, ended_at = EXCLUDED.ended_at,
        closed_by_new_start = EXCLUDED.closed_by_new_start,
        session_key = EXCLUDED.session_key, parent_id = EXCLUDED.parent_id;
    EXCEPTION WHEN check_violation THEN RETURN;
    END;
  END LOOP;
END $$";

// ---- the bank, read on a session of the test's own -------------------------

struct Side {
    client: Client,
    task: tokio::task::JoinHandle<()>,
}

/// A row as text (floats print their shortest exact form), and the row
/// version, which a rewrite changes even when no value does.
type Rows = BTreeMap<String, (String, String)>;

impl Side {
    async fn open() -> Side {
        let config = crate::storage::parse_dsn(&fixture_dsn()).unwrap();
        let (client, task) = crate::storage::connect(&config, std::time::Duration::from_secs(10))
            .await
            .unwrap();
        Side { client, task }
    }

    async fn exec(&self, sql: &str) {
        self.client.batch_execute(sql).await.unwrap();
    }

    async fn rows_of(&self, table: &str) -> Rows {
        self.client
            .query(
                &format!(
                    "SELECT id, ROW(id, title, hint, started_at, ended_at, closed_by_new_start, \
                     session_key, parent_id)::text, xmin::text || ' ' || ctid::text FROM {table}"
                ),
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), (r.get(1), r.get(2))))
            .collect()
    }

    async fn rows(&self) -> Rows {
        self.rows_of("public.episodes").await
    }

    /// `count` closed sessions from an earlier day, numbered from `from`,
    /// with the fractional times a daemon stamps.
    async fn seed(&self, from: i32, count: i32) {
        self.client
            .execute(
                "INSERT INTO episodes (id, title, hint, started_at, ended_at, session_key) \
                 SELECT 'old' || lpad(n::text, 8, '0'), 'Session ' || n, \
                 CASE WHEN n % 3 = 0 THEN 'hint ' || n END, \
                 1.7e9 + n * 61.123457, 1.7e9 + n * 61.123457 + 30.654321, 'key-' || n \
                 FROM generate_series($1::int, $1::int + $2::int - 1) AS n",
                &[&from, &count],
            )
            .await
            .unwrap();
    }
}

impl Drop for Side {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn contents(rows: &Rows) -> BTreeMap<&str, &str> {
    rows.iter()
        .map(|(id, (row, _))| (id.as_str(), row.as_str()))
        .collect()
}

/// The rows of `after` that are new or were written since `before`.
fn written(before: &Rows, after: &Rows) -> BTreeSet<String> {
    after
        .iter()
        .filter(|(id, (_, version))| before.get(*id).is_none_or(|(_, old)| old != version))
        .map(|(id, _)| id.clone())
        .collect()
}

/// Run `sql` over the columns of `episodes`, as eight arrays.
async fn over(side: &Side, sql: &str, episodes: &[Episode]) -> Vec<tokio_postgres::Row> {
    fn column<'a, T>(episodes: &'a [Episode], of: impl Fn(&'a Episode) -> T) -> Vec<T> {
        episodes.iter().map(of).collect()
    }
    side.client
        .query(
            sql,
            &[
                &column(episodes, |e| &e.id),
                &column(episodes, |e| &e.title),
                &column(episodes, |e| &e.hint),
                &column(episodes, |e| e.started_at),
                &column(episodes, |e| e.ended_at),
                &column(episodes, |e| e.closed_by_new_start),
                &column(episodes, |e| &e.session_key),
                &column(episodes, |e| &e.parent_id),
            ],
        )
        .await
        .unwrap()
}

async fn resident(side: &Side, ready: &Ready) -> BTreeMap<String, String> {
    let log = ready.write.lock().await.log.episodes.clone();
    printed(side, &log).await
}

/// Episodes as PostgreSQL prints them for [`Side::rows_of`].
async fn printed(side: &Side, log: &[Episode]) -> BTreeMap<String, String> {
    let rows = over(
        side,
        "SELECT id, ROW(id, title, hint, started_at, ended_at, closed, session_key, \
         parent_id)::text FROM unnest($1::text[], $2::text[], $3::text[], $4::float8[], \
         $5::float8[], $6::bool[], $7::text[], $8::text[]) \
         AS e(id, title, hint, started_at, ended_at, closed, session_key, parent_id)",
        log,
    )
    .await;
    let out: BTreeMap<_, _> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!(out.len(), log.len(), "an id twice");
    out
}

/// The log a start-up, a re-read or a read-only shadow's reload builds from
/// the bank.
async fn loaded(side: &Side) -> super::EpisodeLog {
    let (rows, current) = crate::startup::episode_rows(&side.client).await.unwrap();
    let startup = crate::startup::StartupState::from_parts(
        Arc::new(rows),
        current,
        Default::default(),
        Default::default(),
    );
    super::from_startup(&startup).unwrap().log
}

async fn assert_bank_is_resident(side: &Side, ready: &Ready, when: &str) {
    let rows = side.rows().await;
    let resident = resident(side, ready).await;
    let resident: BTreeMap<&str, &str> = resident
        .iter()
        .map(|(id, row)| (id.as_str(), row.as_str()))
        .collect();
    assert_eq!(contents(&rows), resident, "{when}");
}

// ---- the calls a client makes ----------------------------------------------

async fn http(f: &Fixture, method: &str, path: &str, body: Option<Value>) -> String {
    let body = body.map(|b| b.to_string());
    let response = crate::http::handle(
        axum::extract::State(f.app.clone()),
        crate::http::tests::authed_request(method, path, body.as_deref()),
    )
    .await;
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// What the plugin's SessionStart hook sends.
async fn start(f: &Fixture, key: &str) -> String {
    let path = format!("/api/hook/session-start?session_id={key}&source=startup");
    http(f, "GET", &path, None).await
}

async fn tool(f: &Fixture, name: &str, args: Value, session: Option<&str>) -> Value {
    let who = Who {
        writer: None,
        session,
    };
    try_call(&f.app, name, args, who)
        .await
        .unwrap_or_else(|e| e)
}

async fn index_of(ready: &Ready, key: &str) -> Option<usize> {
    ready.write.lock().await.log.session_root(Some(key))
}

// ---- a proxy that counts requests and loses answers ------------------------

/// Where a fault strikes: the answer to the next `COMMIT` of a transaction
/// that wrote an episode, or to the next episode statement itself.
#[derive(Clone, Copy, Debug, PartialEq)]
enum At {
    Commit,
    Episode,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    /// The server did the work and the connection dies before its answer.
    Lost,
    /// The answer waits for [`Wire::release`]; the connection lives.
    Held,
    /// The answer never comes, and at [`Wire::release`] the connection dies.
    Cut,
}

#[derive(Default)]
struct WireState {
    /// Every statement sent, prepared or executed, on any session.
    requests: Mutex<Vec<String>>,
    fault: Mutex<Option<(At, Answer)>>,
    reached: Notify,
    release: Notify,
}

struct Wire {
    state: Arc<WireState>,
    dsn: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Wire {
    async fn open() -> Wire {
        let dsn = fixture_dsn();
        let config = crate::storage::parse_dsn(&dsn).unwrap();
        let port = config.get_ports().first().copied().unwrap_or(5432);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let own = listener.local_addr().unwrap().port();
        let (from, to) = (format!("127.0.0.1:{port}"), format!("127.0.0.1:{own}"));
        assert_eq!(
            dsn.matches(&from).count(),
            1,
            "the fixture DSN names its port"
        );
        let mut proxied = dsn.replace(&from, &to);
        if !proxied.contains("sslmode=") {
            proxied.push_str(if proxied.contains('?') { "&" } else { "?" });
            proxied.push_str("sslmode=disable");
        }
        let state = Arc::new(WireState::default());
        let shared = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let (client, _) = listener.accept().await.unwrap();
                let server = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                tokio::spawn(relay(client, server, shared.clone()));
            }
        });
        Wire {
            state,
            dsn: proxied,
            task,
        }
    }

    /// The requests since the last call, without `SELECT 1`: besides one in
    /// each transaction, a call probes a session last used over a second
    /// ago with it, so their number depends on the clock.
    fn requests(&self) -> Vec<String> {
        let mut requests = std::mem::take(&mut *self.state.requests.lock().unwrap());
        requests.retain(|r| r.trim() != "Q SELECT 1");
        requests
    }

    fn arm(&self, at: At, answer: Answer) {
        *self.state.fault.lock().unwrap() = Some((at, answer));
    }

    fn fired(&self) -> bool {
        self.state.fault.lock().unwrap().is_none()
    }
}

/// One daemon session through the proxy, until either side ends or the
/// armed fault closes both.
async fn relay(client: TcpStream, server: TcpStream, state: Arc<WireState>) {
    for stream in [&client, &server] {
        stream.set_nodelay(true).unwrap();
    }
    let (from_client, to_client) = client.into_split();
    let (from_server, to_server) = server.into_split();
    // The request whose answer the fault strikes, by its number on this
    // session, set before that request reaches the server.
    let struck: Mutex<Option<(usize, Answer)>> = Mutex::new(None);
    tokio::select! {
        _ = pass_requests(from_client, to_server, &state, &struck) => {}
        _ = pass_answers(from_server, to_client, &state, &struck) => {}
    }
}

/// A message after the startup one: its type, its length and its body.
async fn message(from: &mut BufReader<OwnedReadHalf>) -> std::io::Result<(u8, Vec<u8>)> {
    let tag = from.read_u8().await?;
    let length = from.read_u32().await?;
    let mut frame = vec![tag];
    frame.extend(length.to_be_bytes());
    frame.resize(length as usize + 1, 0);
    from.read_exact(&mut frame[5..]).await?;
    Ok((tag, frame))
}

async fn pass_requests(
    from_client: OwnedReadHalf,
    mut to_server: OwnedWriteHalf,
    state: &WireState,
    struck: &Mutex<Option<(usize, Answer)>>,
) -> std::io::Result<()> {
    let mut from_client = BufReader::new(from_client);
    // The startup message has no type byte.
    let length = from_client.read_u32().await?;
    let mut startup = length.to_be_bytes().to_vec();
    startup.resize(length as usize, 0);
    from_client.read_exact(&mut startup[4..]).await?;
    to_server.write_all(&startup).await?;
    let mut sent = 0;
    // The statement last prepared writes an episode; the open transaction
    // executed one.
    let (mut prepared, mut wrote) = (false, false);
    loop {
        let (tag, frame) = message(&mut from_client).await?;
        let text = String::from_utf8_lossy(&frame[5..]);
        if matches!(tag, b'Q' | b'S') {
            sent += 1;
        }
        if matches!(tag, b'Q' | b'P' | b'E') {
            let statement = format!("{} {}", char::from(tag), text.replace('\0', " "));
            state.requests.lock().unwrap().push(statement);
        }
        let mut strike = None;
        match tag {
            b'P' => {
                let writes = ["INSERT INTO episodes", "DELETE FROM episodes"];
                prepared = writes.iter().any(|w| text.contains(w));
            }
            // Answered with the `Sync` that follows.
            b'E' if prepared => {
                wrote = true;
                strike = Some((At::Episode, sent + 1));
            }
            b'Q' if text.starts_with("BEGIN") => wrote = false,
            b'Q' if text.starts_with("COMMIT") && wrote => strike = Some((At::Commit, sent)),
            _ => {}
        }
        if let Some((here, number)) = strike
            && let Some((_, answer)) = state.fault.lock().unwrap().take_if(|(at, _)| *at == here)
        {
            *struck.lock().unwrap() = Some((number, answer));
        }
        to_server.write_all(&frame).await?;
    }
}

async fn pass_answers(
    from_server: OwnedReadHalf,
    mut to_client: OwnedWriteHalf,
    state: &WireState,
    struck: &Mutex<Option<(usize, Answer)>>,
) -> std::io::Result<()> {
    let mut from_server = BufReader::new(from_server);
    // `ReadyForQuery` ends an answer, and a statement outside a transaction
    // has committed only by then. The first one ends the startup.
    let mut number = 0;
    let mut answer = Vec::new();
    loop {
        let (tag, frame) = message(&mut from_server).await?;
        answer.extend(frame);
        if number > 0 && tag != b'Z' {
            continue;
        }
        let fault = struck.lock().unwrap().take_if(|(at, _)| *at == number);
        if let Some((_, fault)) = fault {
            state.reached.notify_one();
            match fault {
                Answer::Lost => return Ok(()),
                Answer::Held => state.release.notified().await,
                Answer::Cut => {
                    state.release.notified().await;
                    return Ok(());
                }
            }
        }
        to_client.write_all(&answer).await?;
        answer.clear();
        if tag == b'Z' {
            number += 1;
        }
    }
}

// ---- the tests -------------------------------------------------------------

/// A session start writes its own episode and nothing else, and asks the
/// database for the same amount of work on a bank with 5 stored episodes and
/// with 500. Every other row keeps its values and its row version, after a
/// real restart read them back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_new_session_costs_the_same_whatever_the_bank_holds() {
    let wire = Wire::open().await;
    let side = Side::open().await;
    let mut f = open_at("episode-cost", YAML, wire.dsn.clone()).await;
    let mut costs = Vec::new();
    for (from, count) in [(0, 5), (5, 495)] {
        side.seed(from, count).await;
        f = f.reopen().await;
        let before = side.rows().await;
        let key = format!("new-{count}");
        wire.requests();
        let answer = start(&f, &key).await;
        costs.push(wire.requests());
        let after = side.rows().await;
        let root = {
            let ws = f.ready.write.lock().await;
            let i = ws.log.session_root(Some(&key)).expect("the session's root");
            ws.log.episodes[i].id.clone()
        };
        assert!(
            answer.contains(&format!("Session episode: {}", &root[..12])),
            "{answer}"
        );
        assert_eq!(written(&before, &after), BTreeSet::from([root.clone()]));
        assert_eq!(after.len(), before.len() + 1);
        assert_bank_is_resident(&side, &f.ready, "after the start").await;
        let found = tool(&f, "memory_search", json!({"query": "session"}), Some(&key)).await;
        assert!(found["entries"].is_array(), "{found}");
    }
    assert_eq!(
        costs[0].len(),
        costs[1].len(),
        "requests at 5 and at 500 episodes: {costs:#?}"
    );
}

/// A start whose row PostgreSQL refuses answers as any start does, and the
/// next change to another episode saves both rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_start_that_was_not_saved_is_saved_by_the_next_change() {
    let side = Side::open().await;
    let f = open("episode-refused", YAML).await;
    start(&f, "other").await;
    start(&f, "untouched").await;
    side.exec("ALTER TABLE episodes ADD CONSTRAINT refuse CHECK (session_key <> 'refused')")
        .await;
    let answer = start(&f, "refused").await;
    side.exec("ALTER TABLE episodes DROP CONSTRAINT refuse")
        .await;
    let root = {
        let ws = f.ready.write.lock().await;
        let i = ws.log.session_root(Some("refused")).unwrap();
        ws.log.episodes[i].id.clone()
    };
    assert!(answer.contains(&format!("Session episode: {}", &root[..12])));
    let before = side.rows().await;
    assert!(!before.contains_key(&root), "the row was refused");
    let named = tool(
        &f,
        "memory_session_title",
        json!({"title": "Another session"}),
        Some("other"),
    )
    .await;
    assert_eq!(named["ok"], true, "{named}");
    let after = side.rows().await;
    let other = named["id"].as_str().unwrap().to_string();
    assert_eq!(written(&before, &after), BTreeSet::from([root, other]));
    assert_bank_is_resident(&side, &f.ready, "after the next change").await;
    let f = f.reopen().await;
    assert_eq!(side.rows().await, after, "a restart writes no episode");
    assert_bank_is_resident(&side, &f.ready, "after a restart").await;
}

/// The bank commits a start and the answer never arrives: the next call
/// reads the bank again, both sides then agree, and the change after that
/// writes its own row only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_start_whose_commit_went_unanswered_is_neither_lost_nor_repeated() {
    let wire = Wire::open().await;
    let side = Side::open().await;
    let f = open_at("episode-unanswered", YAML, wire.dsn.clone()).await;
    start(&f, "other").await;
    wire.arm(At::Commit, Answer::Lost);
    start(&f, "lost").await;
    assert!(wire.fired());
    assert!(crate::txn::commit_outcome_unknown());
    let before = side.rows().await;
    assert_eq!(before.len(), 2, "the lost start is in the bank");
    let ready = f.svc.ensure_init().await.unwrap();
    assert!(!crate::txn::commit_outcome_unknown());
    assert_bank_is_resident(&side, &ready, "after the re-read").await;
    assert!(index_of(&ready, "lost").await.is_some());
    let named = tool(
        &f,
        "memory_session_title",
        json!({"title": "Another session"}),
        Some("other"),
    )
    .await;
    let after = side.rows().await;
    let other = named["id"].as_str().expect("named").to_string();
    assert_eq!(written(&before, &after), BTreeSet::from([other]));
    assert_bank_is_resident(&side, &ready, "after the next change").await;
}

/// The idle reaper's statements commit one by one and set no re-read: a
/// close whose answer was lost with its connection stays resident, and the
/// next change after the reconnect saves it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn an_idle_close_whose_answer_was_lost_is_saved_by_the_next_change() {
    let wire = Wire::open().await;
    let side = Side::open().await;
    let f = open_at("episode-idle", YAML, wire.dsn.clone()).await;
    for key in ["a", "b", "c"] {
        start(&f, key).await;
    }
    wire.arm(At::Episode, Answer::Lost);
    f.svc.reap(0.0).await.unwrap();
    assert!(wire.fired());
    assert!(!crate::txn::commit_outcome_unknown());
    // The first close is in the bank, the other two are not.
    let open_rows = |rows: &Rows| {
        contents(rows)
            .values()
            .filter(|row| row.contains(",,f,"))
            .count()
    };
    assert_eq!(open_rows(&side.rows().await), 2);
    start(&f, "next").await;
    let ready = f.svc.ensure_init().await.unwrap();
    assert_bank_is_resident(&side, &ready, "after the next change").await;
    assert_eq!(open_rows(&side.rows().await), 1);
}

/// The server came back without rows it had confirmed (a crash with
/// asynchronous commit, a standby a moment behind) and no other daemon held
/// the bank, so the resident log stays: the next change to any episode
/// brings them back, as rewriting every row did, and the one after that
/// writes its own row only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn rows_lost_while_disconnected_come_back_with_the_next_change() {
    let side = Side::open().await;
    let f = open("episode-reconnect", YAML).await;
    for key in ["lost", "stale", "other"] {
        start(&f, key).await;
    }
    side.exec(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = current_database() AND pid <> pg_backend_pid()",
    )
    .await;
    // Until the daemon's side has noticed, a call may still use the session.
    for _ in 0..1000 {
        if f.ready.storage.client().is_closed() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(f.ready.storage.client().is_closed(), "the session is lost");
    side.exec(
        "DELETE FROM episodes WHERE session_key = 'lost'; \
         UPDATE episodes SET title = 'before' WHERE session_key = 'stale'",
    )
    .await;
    let title = |title: &str| json!({"title": title});
    tool(&f, "memory_session_title", title("One"), Some("other")).await;
    let ready = f.svc.ensure_init().await.unwrap();
    assert_bank_is_resident(&side, &ready, "after the next change").await;
    let before = side.rows().await;
    assert_eq!(before.len(), 3);
    let named = tool(&f, "memory_session_title", title("Two"), Some("other")).await;
    let other = named["id"].as_str().expect("named").to_string();
    assert_eq!(
        written(&before, &side.rows().await),
        BTreeSet::from([other]),
        "once is enough"
    );
}

/// A read-only shadow sees what a writer saved row by row, a new session,
/// then a change to one stored episode, and sees it again after a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_shadow_reloads_what_a_save_wrote() {
    use crate::service::shadow_refresh_tests::{Shadow, fixture_model};
    let (dsn, model) = (fixture_dsn(), fixture_model());
    let mut shadow = Shadow::open(&dsn, &model).await;
    let side = Side::open().await;
    side.seed(0, 5).await;
    let ready = shadow.service.ensure_init().await.unwrap();
    assert_bank_is_resident(&side, &ready, "the shadow's start").await;
    drop(ready);
    let mut writer = loaded(&side).await;
    for change in ["a new session", "an old one renamed"] {
        let i = match change {
            "a new session" => writer.start_session("New".into(), Some("new".into())),
            _ => 2,
        };
        writer.episodes[i].title = change.into();
        let before = side.rows().await;
        writer.save(&side.client, SaveIn::BorrowedClient).await;
        assert_eq!(
            written(&before, &side.rows().await),
            BTreeSet::from([writer.episodes[i].id.clone()]),
            "{change}"
        );
        // Asks the bank now, not at the shadow's next look.
        let ready = shadow.service.refresh_writer_session().await.unwrap();
        assert_bank_is_resident(&side, &ready, change).await;
        drop(ready);
        let kept = side.rows().await;
        shadow = shadow.reopen(&dsn, &model).await;
        let ready = shadow.service.ensure_init().await.unwrap();
        assert_eq!(side.rows().await, kept, "a restart writes no episode");
        let when = format!("{change}, then the shadow restarted");
        assert_bank_is_resident(&side, &ready, &when).await;
    }
    shadow.close().await;
}

/// A call dropped while its write is on the wire, at each point and for both
/// writers: the change is saved by the next one, also when it was undone in
/// between and the episode reads again as it did when it was last confirmed.
/// The bank then holds the undone change, so skipping the row loses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn a_dropped_write_is_made_again_even_when_the_change_was_undone() {
    let wire = Wire::open().await;
    let side = Side::open().await;
    let f = open_at("episode-dropped", YAML, wire.dsn.clone()).await;
    for key in ["changed", "sibling", "untouched"] {
        start(&f, key).await;
    }
    let cases = [
        (SaveIn::Transactions, At::Commit),
        (SaveIn::Transactions, At::Episode),
        (SaveIn::BorrowedClient, At::Episode),
    ];
    async fn save(ready: &Ready, log: &mut super::EpisodeLog, how: SaveIn) {
        let client = ready.storage.client();
        match how {
            SaveIn::Transactions => log.save(client, how).await,
            SaveIn::BorrowedClient => {
                let _ = crate::txn::with_client(client, |c| async move {
                    log.save(c, how).await;
                    Ok::<_, tokio_postgres::Error>(())
                })
                .await;
            }
        }
    }
    for (n, (how, at)) in cases.into_iter().enumerate() {
        for undone in [true, false] {
            let ready = f.svc.ensure_init().await.unwrap();
            let when = format!("case {n} at {at:?}, undone: {undone}");
            let i = index_of(&ready, "changed").await.unwrap();
            let sibling = index_of(&ready, "sibling").await.unwrap();
            let before = side.rows().await;
            let title = ready.write.lock().await.log.episodes[i].title.clone();
            wire.arm(at, Answer::Held);
            let held = {
                let ready = ready.clone();
                tokio::spawn(async move {
                    let mut ws = ready.write.lock().await;
                    ws.log.episodes[i].title = format!("changed {n} {undone}");
                    save(&ready, &mut ws.log, how).await;
                })
            };
            wire.state.reached.notified().await;
            held.abort();
            assert!(held.await.unwrap_err().is_cancelled(), "{when}");
            wire.state.release.notify_one();
            let mut ws = ready.write.lock().await;
            if undone {
                ws.log.episodes[i].title = title;
            }
            ws.log.episodes[sibling].title = format!("sibling {n} {undone}");
            let (changed, sibling) = (
                ws.log.episodes[i].id.clone(),
                ws.log.episodes[sibling].id.clone(),
            );
            save(&ready, &mut ws.log, how).await;
            drop(ws);
            assert_bank_is_resident(&side, &ready, &when).await;
            assert_eq!(
                written(&before, &side.rows().await),
                BTreeSet::from([changed, sibling]),
                "{when}"
            );
            let ready = f.svc.ensure_init().await.unwrap();
            assert_bank_is_resident(&side, &ready, &format!("{when}, re-read")).await;
        }
    }
}

/// Any mix of the calls that change an episode leaves the bank as rewriting
/// every episode after every change left it: resumed, reopened by handle and
/// from a tombstone, nested, titled, renamed, merged, pruned, closed empty
/// and filled, reaped, edited without a save, refused by PostgreSQL, and read
/// back by a restart. The old rule runs beside it on the same log, into a
/// table of its own. After every step the rows load as the log they came
/// from, and after the first step of each kind a real restart loads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn any_sequence_leaves_the_bank_as_rewriting_every_row_did() {
    let side = Side::open().await;
    let mut f = open("episode-sequences", YAML).await;
    side.exec(REWRITE_EVERY_ROW).await;
    let mut seen: BTreeMap<&'static str, usize> = BTreeMap::new();
    // Far apart: near seeds run nearly the same sequence, some steps later.
    for seed in [1u64, 1000, 2000] {
        // splitmix64
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut pick = move |n: usize| {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((z ^ (z >> 31)) % n as u64) as usize
        };
        // Pruned, merged and swept ids: handles that may name a tombstone.
        let mut gone: Vec<String> = Vec::new();
        // How a tombstone comes about and is reopened, before the random part.
        let opening = ["start", "reap", "age", "reap", "by handle"];
        for step in 0..80 {
            let key = format!("s{seed}-{}", pick(6));
            let some = |known: &[String], n: usize| known.get(n).cloned().unwrap_or_default();
            // An episode of the log as a rule, else one no longer in it.
            let (current, swept): (Vec<String>, Vec<String>) = {
                let log = &f.ready.write.lock().await.log;
                let ids = log.episodes.iter().map(|e| e.id.clone()).collect();
                // By when they ended: a restart reads them back by random id.
                let mut swept: Vec<_> = log.tombstones.iter().collect();
                swept.sort_by(|(_, a), (_, b)| a.1.total_cmp(&b.1));
                (ids, swept.into_iter().map(|(id, _)| id.clone()).collect())
            };
            let from = match pick(4) {
                n if !swept.is_empty() && (n == 0 || step < opening.len()) => &swept,
                1 => &gone,
                _ => &current,
            };
            let id = some(from, pick(from.len().max(1)));
            let handle: String = id.chars().take(12).collect();
            let log =
                |ready: Arc<Ready>| async move { ready.write.lock().await.log.episodes.clone() };
            let before = log(f.ready.clone()).await;
            *SAVES.lock().unwrap() = Some(Vec::new());
            let refused = step >= opening.len() && pick(12) == 0;
            if refused {
                // This step's title only: a row PostgreSQL once took is
                // never refused later.
                side.exec(&format!(
                    "ALTER TABLE public.episodes ADD CONSTRAINT refuse \
                     CHECK (title <> 'refused {seed} {step}'); \
                     ALTER TABLE before.episodes ADD CONSTRAINT refuse \
                     CHECK (title <> 'refused {seed} {step}')"
                ))
                .await;
            }
            let title = if refused {
                format!("refused {seed} {step}")
            } else {
                format!("Title {step}")
            };
            let op = if refused {
                ["title", "rename", "nested"][pick(3)]
            } else if step < opening.len() {
                opening[step]
            } else {
                [
                    "start",
                    "start",
                    "store",
                    "store",
                    "by handle",
                    "by handle",
                    "nested",
                    "nested by handle",
                    "end nested",
                    "end nested",
                    "end nested",
                    "title",
                    "title by handle",
                    "rename",
                    "merge",
                    "merge new",
                    "close",
                    "close",
                    "prune",
                    "reap",
                    "age",
                    "age",
                    "edit",
                    "restart",
                ][pick(24)]
            };
            let text = json!({"text": format!("note {seed} {step}")});
            let with = |mut args: Value| {
                args["episode"] = json!(handle);
                args
            };
            let done: Value = match op {
                "start" => json!(start(&f, &key).await),
                "store" => tool(&f, "memory_store", text, Some(&key)).await,
                "by handle" => tool(&f, "memory_store", with(text), None).await,
                "nested" => {
                    tool(
                        &f,
                        "memory_episode_start",
                        json!({"title": title}),
                        Some(&key),
                    )
                    .await
                }
                "nested by handle" => {
                    let args = with(json!({"title": title, "hint": "why"}));
                    tool(&f, "memory_episode_start", args, None).await
                }
                "end nested" => tool(&f, "memory_episode_end", json!({}), Some(&key)).await,
                "title" => {
                    tool(
                        &f,
                        "memory_session_title",
                        json!({"title": title}),
                        Some(&key),
                    )
                    .await
                }
                "title by handle" => {
                    let args = with(json!({"title": title}));
                    tool(&f, "memory_session_title", args, None).await
                }
                "rename" | "merge" | "merge new" | "prune" | "close" => {
                    let (path, body) = match op {
                        "rename" => ("/api/episodes/rename", json!({"id": id, "title": title})),
                        "prune" => ("/api/episodes/prune", json!({"include_open": pick(3) == 0})),
                        "close" => (
                            "/api/episode/end",
                            json!({"session_key": key, "run_dream": false}),
                        ),
                        _ => {
                            let sources: Vec<String> = (0..3)
                                .map(|_| some(&current, pick(current.len().max(1))))
                                .collect();
                            let mut body = json!({"sources": sources});
                            if op == "merge" {
                                body["into"] = json!(id);
                            } else {
                                body["title"] = json!(title);
                            }
                            ("/api/episodes/merge", body)
                        }
                    };
                    let answer = http(&f, "POST", path, Some(body)).await;
                    serde_json::from_str(&answer).unwrap_or(Value::Null)
                }
                "reap" => {
                    f.svc.reap(0.0).await.unwrap();
                    Value::Null
                }
                // Seven hours pass: past the resume window, so the reaper
                // sweeps what it closed empty. Nothing saves these edits.
                "age" => {
                    for ep in &mut f.ready.write.lock().await.log.episodes {
                        ep.started_at -= 25200.0;
                        ep.ended_at = ep.ended_at.map(|t| t - 25200.0);
                    }
                    Value::Null
                }
                // A field someone changed and forgot to save.
                "edit" => {
                    let mut ws = f.ready.write.lock().await;
                    if let Some(i) = ws.log.index(&id) {
                        ws.log.episodes[i].hint = Some(format!("edited {step}"));
                    }
                    Value::Null
                }
                "restart" => {
                    let resident_before = resident(&side, &f.ready).await;
                    let rows = side.rows().await;
                    let saved = contents(&rows)
                        == resident_before
                            .iter()
                            .map(|(id, row)| (id.as_str(), row.as_str()))
                            .collect();
                    f = f.reopen().await;
                    assert_bank_is_resident(&side, &f.ready, "a restart").await;
                    if saved {
                        assert_eq!(resident(&side, &f.ready).await, resident_before);
                        *seen.entry("restart with all saved").or_default() += 1;
                    }
                    Value::Null
                }
                _ => unreachable!(),
            };
            let when = format!("seed {seed} step {step} {op}: {done}");
            // What the old rule would have done at each of those saves.
            let saves = SAVES.lock().unwrap().take().unwrap();
            for episodes in &saves {
                let sql = "SELECT before.rewrite($1, $2, $3, $4, $5, $6, $7, $8)";
                over(&side, sql, episodes).await;
            }
            let after = log(f.ready.clone()).await;
            let ids =
                |log: &[Episode]| -> HashSet<String> { log.iter().map(|e| e.id.clone()).collect() };
            let (old, new) = (ids(&before), ids(&after));
            if op != "restart" {
                for id in old.difference(&new) {
                    side.client
                        .execute("DELETE FROM before.episodes WHERE id = $1", &[id])
                        .await
                        .unwrap();
                }
            }
            let bank = side.rows().await;
            let oracle = side.rows_of("before.episodes").await;
            assert_eq!(contents(&bank), contents(&oracle), "{when}");
            // What a restart now would load, and whether that is all of it.
            let start_up = printed(&side, &loaded(&side).await.episodes).await;
            assert!(
                contents(&bank)
                    .into_iter()
                    .eq(start_up.iter().map(|(id, row)| (id.as_str(), row.as_str()))),
                "{when}"
            );
            let all_saved = start_up == resident(&side, &f.ready).await;
            if refused {
                side.exec(
                    "ALTER TABLE public.episodes DROP CONSTRAINT refuse; \
                     ALTER TABLE before.episodes DROP CONSTRAINT refuse",
                )
                .await;
            }
            // Which of the class this step really was. It counts when a
            // restart right after it would load the log as it stands; a
            // refusal, when it would not. The first of each is followed by
            // a real restart.
            let mut restart = false;
            let mut note = |what: &'static str, yes: bool| {
                if yes && all_saved != (what == "held back by a refusal") {
                    let count = seen.entry(what).or_default();
                    *count += 1;
                    restart |= *count == 1 && all_saved;
                }
            };
            let closed = |log: &[Episode]| -> HashSet<String> {
                log.iter()
                    .filter(|e| e.ended_at.is_some())
                    .map(|e| e.id.clone())
                    .collect()
            };
            let reopened = closed(&before)
                .difference(&closed(&after))
                .any(|id| new.contains(id));
            note(
                "resumed by its key",
                reopened && matches!(op, "start" | "store" | "nested"),
            );
            note(
                "opened by a store",
                op == "store" && done["stored"] == true && new.difference(&old).count() == 1,
            );
            note("reopened by handle", reopened && op.ends_with("by handle"));
            note(
                "reopened from a tombstone",
                new.iter().any(|id| gone.contains(id)),
            );
            note(
                "nested",
                op.starts_with("nested") && done["parent_id"].is_string(),
            );
            note(
                "nested closed",
                op == "end nested" && done["ended_at"].is_number(),
            );
            note("titled", op == "title" && done["ok"] == true);
            note("renamed", op == "rename" && done["ok"] == true);
            note("merged", op == "merge" && done["ok"] == true);
            note(
                "merged into a new one",
                op == "merge new" && done["ok"] == true,
            );
            note("closed empty", op == "close" && old.len() > new.len());
            note(
                "closed filled",
                op == "close" && done["ended_at"].is_number(),
            );
            note("pruned", op == "prune" && old.len() > new.len());
            note(
                "reaped several",
                op == "reap" && closed(&after).difference(&closed(&before)).count() > 1,
            );
            note("swept by the reaper", op == "reap" && old.len() > new.len());
            note("held back by a refusal", refused);
            if restart {
                let state =
                    |log: &super::EpisodeLog| (log.tombstones.clone(), log.deferred.clone());
                let before = state(&f.ready.write.lock().await.log);
                let kept = resident(&side, &f.ready).await;
                f = f.reopen().await;
                assert_eq!(
                    resident(&side, &f.ready).await,
                    kept,
                    "restart after {when}"
                );
                let mut after = state(&f.ready.write.lock().await.log);
                // Read back in another order.
                after.0.sort_by_key(|id, _| before.0.get_index_of(id));
                after.1.sort_by_key(|id, _| before.1.get_index_of(id));
                assert_eq!(after, before, "restart after {when}");
            }
            gone.retain(|id| !new.contains(id));
            let left = before.iter().filter(|e| !new.contains(&e.id));
            gone.extend(left.map(|e| e.id.clone()));
        }
    }
    for what in [
        "opened by a store",
        "resumed by its key",
        "reopened by handle",
        "reopened from a tombstone",
        "nested",
        "nested closed",
        "titled",
        "renamed",
        "merged",
        "merged into a new one",
        "closed empty",
        "closed filled",
        "pruned",
        "reaped several",
        "swept by the reaper",
        "held back by a refusal",
        "restart with all saved",
    ] {
        assert!(seen.contains_key(what), "no step was {what}: {seen:?}");
    }
    println!("{seen:?}");
}
