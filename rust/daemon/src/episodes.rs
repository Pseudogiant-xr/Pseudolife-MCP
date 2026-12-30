//! Episodes on the write path (spec W2) and the caller's session (W0.3).
//!
//! The episode log is resident like Python's `EpisodeManager`
//! (`memory/episodes.py`) and written through on every change: each row
//! PostgreSQL is not known to hold ([`EpisodeLog::save`], in place of
//! Python's rewrite of every row). `WriteState` holds every other
//! piece of resident state the write path reads: the active-session pointer,
//! tombstones, deferred-empty roots, handle touches and the store's
//! coreference anchor. It lives behind `Ready.write`, which plays the part of
//! the Python service lock for writes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::txn;

static SEQ: AtomicU64 = AtomicU64::new(1);

/// `MemoryEntry.seq`: `itertools.count(1)` shared by every entry the process
/// builds (`memory/titans_memory.py:23`).
pub fn next_seq() -> u64 {
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// `time.time()`.
pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// `time.strftime("session - %Y-%m-%d %H:%M")`, daemon-local time.
pub fn generic_title() -> String {
    chrono::Local::now()
        .format("session - %Y-%m-%d %H:%M")
        .to_string()
}

/// `GENERIC_TITLE_RE` (`session_title.py:23`): `^session - \d{4}-\d{2}-\d{2}
/// \d{2}:\d{2}$`, where Python's `$` also matches before one final `\n` and
/// `\d` is any Unicode decimal digit (general category Nd, CPython 3.11's
/// `str.isdecimal`).
pub fn is_generic_title(title: &str) -> bool {
    let t = title.strip_suffix('\n').unwrap_or(title);
    let Some(rest) = t.strip_prefix("session - ") else {
        return false;
    };
    let shape = "dddd-dd-dd dd:dd";
    rest.chars().count() == shape.len()
        && shape.chars().zip(rest.chars()).all(|(s, c)| match s {
            'd' => crate::graph_review::is_decimal(c),
            other => other == c,
        })
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct Episode {
    pub id: String,
    pub title: String,
    pub started_at: f64,
    pub ended_at: Option<f64>,
    pub hint: Option<String>,
    pub closed_by_new_start: bool,
    pub session_key: Option<String>,
    pub parent_id: Option<String>,
    #[serde(skip)]
    pub saved: Saved,
}

/// The row PostgreSQL confirmed it holds for an [`Episode`], or none: never
/// written, or its last write failed or went unanswered. It lives in the
/// episode it describes, so an episode removed from the log takes its
/// record along and one created again under the same id is written.
///
/// Only [`EpisodeLog::save`], [`EpisodeLog::put`] and [`from_startup`] record one. A clone starts
/// without (it is a different claim about the bank), and episodes compare by
/// their columns alone.
#[derive(Debug, Default)]
pub struct Saved(Option<Box<Episode>>);

impl Clone for Saved {
    fn clone(&self) -> Self {
        Saved(None)
    }
}

impl PartialEq for Saved {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Saved {
    fn of(row: &Episode) -> Self {
        Saved(Some(Box::new(row.clone())))
    }

    /// Whether the record is exactly `ep`'s columns: the timestamps by
    /// their bits, since `0.0 == -0.0`.
    fn holds(&self, ep: &Episode) -> bool {
        let bits = |e: &Episode| (e.started_at.to_bits(), e.ended_at.map(f64::to_bits));
        self.0
            .as_deref()
            .is_some_and(|row| row == ep && bits(row) == bits(ep))
    }
}

/// How often this process replaced its writer session over the same resident
/// state ([`writer_session_replaced`]).
static REPLACED_SESSIONS: AtomicU64 = AtomicU64::new(0);

/// The writer session was lost and replaced, and the resident log stays. No
/// other daemon held the bank meanwhile, but the server may have come back
/// without rows it had confirmed (a crash with asynchronous commit, a standby
/// a moment behind), so no record made before counts any more: the next save
/// writes every episode once. Called without the log's lock, since a write
/// waiting on the lost session may hold it.
pub(crate) fn writer_session_replaced() {
    REPLACED_SESSIONS.fetch_add(1, Ordering::SeqCst);
}

/// How [`EpisodeLog::save`] sends a row.
#[derive(Clone, Copy)]
pub(crate) enum SaveIn {
    /// Each row in its own writer transaction.
    Transactions,
    /// On the client a [`txn::with_client`] body borrowed, where a
    /// transaction of `txn::run` must not nest: each statement commits alone.
    BorrowedClient,
}

/// Refuses a change that is saved before memory takes it, while the outcome
/// of an earlier COMMIT is unknown: memory may be behind the bank until the
/// next call has read it again (`Service::init`). The caller holds the write
/// lock.
pub(crate) fn refuse_in_doubt() -> Result<(), String> {
    if txn::commit_outcome_unknown() {
        return Err(
            "an earlier write may or may not have been saved; nothing was changed, and the \
             next call reads the bank again first"
                .into(),
        );
    }
    Ok(())
}

/// Why such a change failed, and what became of it.
pub(crate) fn not_saved(what: &str, e: tokio_postgres::Error) -> String {
    let e = crate::storage::error_text(&e);
    if txn::commit_outcome_unknown() {
        format!(
            "{what} may or may not have been saved ({e}); the next call reads the bank again first"
        )
    } else {
        format!("{what} was not saved and nothing was changed: {e}")
    }
}

/// One episode's row, on the client of a transaction the caller holds.
pub(crate) async fn upsert(client: &Client, ep: &Episode) -> Result<(), tokio_postgres::Error> {
    client
        .execute(
            "INSERT INTO episodes (id, title, hint, started_at, ended_at, \
             closed_by_new_start, session_key, parent_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (id) DO UPDATE SET title = EXCLUDED.title, \
             hint = EXCLUDED.hint, started_at = EXCLUDED.started_at, \
             ended_at = EXCLUDED.ended_at, \
             closed_by_new_start = EXCLUDED.closed_by_new_start, \
             session_key = EXCLUDED.session_key, parent_id = EXCLUDED.parent_id",
            &[
                &ep.id,
                &ep.title,
                &ep.hint,
                &ep.started_at,
                &ep.ended_at,
                &ep.closed_by_new_start,
                &ep.session_key,
                &ep.parent_id,
            ],
        )
        .await
        .map(|_| ())
}

/// One episode owner shared by stores and background reaping.
pub use crate::background_sessions::Sessions as EpisodeLog;

impl EpisodeLog {
    /// Write every episode PostgreSQL is not known to hold, in log order,
    /// each committed on its own; a failure is logged and ends the walk
    /// (spec W2.4). Comparing each episode with its record, rather than
    /// marking the changed ones, also saves an edit whose author forgot to
    /// save it, and any row whose last write did not succeed.
    ///
    /// The record is cleared before the row is sent and set once its commit
    /// is confirmed. Kept until then, it would still name the old row when a
    /// change whose answer was lost is undone (a session closed, then
    /// resumed), and that row would be skipped while the bank held the
    /// change.
    pub(crate) async fn save(&mut self, client: &Client, how: SaveIn) {
        #[cfg(test)]
        save_tests::note_save(&self.episodes);
        let sessions = REPLACED_SESSIONS.load(Ordering::SeqCst);
        if self.recorded_in != sessions {
            for ep in &mut self.episodes {
                ep.saved = Saved::default();
            }
            self.recorded_in = sessions;
        }
        for ep in &mut self.episodes {
            if ep.saved.holds(ep) {
                continue;
            }
            ep.saved = Saved::default();
            let row = &*ep;
            let written = match how {
                SaveIn::Transactions => txn::run(client, |c| upsert(c, row)).await,
                SaveIn::BorrowedClient => upsert(client, row).await,
            };
            if let Err(e) = written {
                eprintln!("episode write-through failed: {e}");
                return;
            }
            ep.saved = Saved::of(ep);
        }
    }

    /// Whether PostgreSQL is known to hold exactly `row`.
    pub(crate) fn holds(&self, row: &Episode) -> bool {
        self.recorded_in == REPLACED_SESSIONS.load(Ordering::SeqCst)
            && self.get(&row.id).is_some_and(|ep| ep.saved.holds(row))
    }

    /// The log takes `row`, whose commit is confirmed.
    pub(crate) fn put(&mut self, mut row: Episode) {
        row.saved = Saved::of(&row);
        match self.index(&row.id) {
            Some(i) => self.episodes[i] = row,
            None => self.episodes.push(row),
        }
    }

    pub fn index(&self, id: &str) -> Option<usize> {
        self.episodes.iter().position(|e| e.id == id)
    }

    pub fn get(&self, id: &str) -> Option<&Episode> {
        self.episodes.iter().find(|e| e.id == id)
    }

    /// None means this is not a session alias; an empty list is a known
    /// closed alias and must never fall through to handle resumption.
    fn open_session_alias(&self, handle: &str) -> Option<Vec<usize>> {
        let roots: Vec<_> = (0..self.episodes.len())
            .filter(|&i| {
                let e = &self.episodes[i];
                e.parent_id.is_none() && e.session_key.as_deref() == Some(handle)
            })
            .collect();
        if roots.is_empty() {
            return None;
        }
        Some(
            roots
                .into_iter()
                .filter(|&i| self.episodes[i].ended_at.is_none())
                .collect(),
        )
    }

    /// `open_leaf_for`: the deepest open episode for the key. Python's
    /// `max(..., key=started_at)` keeps the first of equal maxima.
    pub fn open_leaf_for(&self, key: Option<&str>) -> Option<usize> {
        let key = key?;
        let open: Vec<usize> = (0..self.episodes.len())
            .filter(|&i| {
                let e = &self.episodes[i];
                e.ended_at.is_none() && e.session_key.as_deref() == Some(key)
            })
            .collect();
        if open.is_empty() {
            return None;
        }
        let parents: Vec<&str> = open
            .iter()
            .filter_map(|&i| self.episodes[i].parent_id.as_deref())
            .collect();
        let leaves: Vec<usize> = open
            .iter()
            .copied()
            .filter(|&i| !parents.contains(&self.episodes[i].id.as_str()))
            .collect();
        let candidates = if leaves.is_empty() { &open } else { &leaves };
        let mut best = candidates[0];
        for &i in &candidates[1..] {
            if self.episodes[i].started_at > self.episodes[best].started_at {
                best = i;
            }
        }
        Some(best)
    }

    /// `open_episode`: the global current leaf when it is still open.
    /// `MemoryService._episode_subtree`: each requested id plus every
    /// episode whose parent chain reaches one, sorted (the caller uses it
    /// as a set, and the event log records it sorted).
    pub fn episode_subtree(&self, ids: &[String]) -> Vec<String> {
        let want: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
        let mut out: std::collections::BTreeSet<String> = ids.iter().cloned().collect();
        for ep in &self.episodes {
            let mut cur = Some(ep);
            let mut seen = std::collections::HashSet::new();
            while let Some(c) = cur {
                if !seen.insert(c.id.as_str()) {
                    break;
                }
                if want.contains(c.id.as_str()) {
                    if !crate::mutants::active("search-no-subtree") {
                        out.insert(ep.id.clone());
                    }
                    break;
                }
                cur = c.parent_id.as_deref().and_then(|p| self.get(p));
            }
        }
        out.into_iter().collect()
    }

    pub fn open_episode(&self) -> Option<usize> {
        let i = self.index(self.current_id.as_deref()?)?;
        self.episodes[i].ended_at.is_none().then_some(i)
    }

    /// `start_session` with a key whose open leaf is known absent.
    pub fn start_session(&mut self, title: String, key: Option<String>) -> usize {
        if key.is_some()
            && let Some(i) = self.open_leaf_for(key.as_deref())
        {
            return i;
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.episodes.push(Episode {
            id: id.clone(),
            title,
            started_at: now(),
            ended_at: None,
            hint: None,
            closed_by_new_start: false,
            session_key: key,
            parent_id: None,
            saved: Saved::default(),
        });
        self.current_id = Some(id);
        self.episodes.len() - 1
    }

    /// `stamp`: the episode an entry stored under `key` lands on.
    pub fn stamp_target(&self, key: Option<&str>) -> Option<usize> {
        match key {
            Some(k) => self.open_leaf_for(Some(k)),
            None => self.open_episode(),
        }
    }

    /// `_session_root_locked`: the first open root with the key.
    pub fn session_root(&self, key: Option<&str>) -> Option<usize> {
        let key = key.filter(|k| !k.is_empty())?;
        self.episodes.iter().position(|e| {
            e.session_key.as_deref() == Some(key) && e.parent_id.is_none() && e.ended_at.is_none()
        })
    }

    /// `_descends_from`: the parent chain from `i` reaches `root_id`
    /// (`i` itself included), stopping at a cycle.
    pub fn descends_from(&self, i: usize, root_id: &str) -> bool {
        let mut seen = std::collections::HashSet::new();
        let mut cur = Some(&self.episodes[i]);
        while let Some(c) = cur {
            if !seen.insert(c.id.as_str()) {
                break;
            }
            if c.id == root_id {
                return true;
            }
            cur = c.parent_id.as_deref().and_then(|p| self.get(p));
        }
        false
    }

    /// `open_subtree_leaf`: the key's open leaf when it lies strictly below
    /// `root_id`, else None.
    pub fn open_subtree_leaf(&self, root_id: &str, key: Option<&str>) -> Option<usize> {
        let leaf = self.open_leaf_for(key)?;
        (self.episodes[leaf].id != root_id && self.descends_from(leaf, root_id)).then_some(leaf)
    }

    /// `start_nested`: a sub-episode under `parent`, or else under the key's
    /// open leaf (with a key) or the global current leaf (without one); a
    /// root when nothing is open. It inherits the parent's key when given
    /// none, and becomes current.
    pub fn start_nested(
        &mut self,
        title: String,
        hint: Option<String>,
        key: Option<String>,
        parent: Option<usize>,
    ) -> usize {
        let parent = parent.or_else(|| match key.as_deref() {
            Some(k) => self.open_leaf_for(Some(k)),
            None => self.open_episode(),
        });
        let parent_id = parent.map(|p| self.episodes[p].id.clone());
        let session_key = key.or_else(|| parent.and_then(|p| self.episodes[p].session_key.clone()));
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.episodes.push(Episode {
            id: id.clone(),
            title,
            started_at: now(),
            ended_at: None,
            hint,
            closed_by_new_start: false,
            session_key,
            parent_id,
            saved: Saved::default(),
        });
        self.current_id = Some(id);
        self.episodes.len() - 1
    }

    /// `end_episode`: close exactly `i`; when it was current, current pops
    /// to its parent if that is still open, else to none.
    pub fn end_episode(&mut self, i: usize) -> usize {
        self.episodes[i].ended_at = Some(now());
        let parent = self.episodes[i]
            .parent_id
            .as_deref()
            .and_then(|p| self.index(p));
        let leaf = parent.filter(|&p| self.episodes[p].ended_at.is_none());
        if self.current_id.as_deref() == Some(self.episodes[i].id.as_str()) {
            self.current_id = leaf.map(|p| self.episodes[p].id.clone());
        }
        i
    }

    /// `end_leaf`: close the key's open leaf (with a key) or the global
    /// current leaf (without one); without a key and with nothing open,
    /// current is cleared.
    pub fn end_leaf(&mut self, key: Option<&str>) -> Option<usize> {
        let leaf = match key {
            Some(k) => self.open_leaf_for(Some(k)),
            None => self.open_episode(),
        };
        let Some(i) = leaf else {
            if key.is_none() {
                self.current_id = None;
            }
            return None;
        };
        Some(self.end_episode(i))
    }
}

/// Who is calling: the headers the shim and hooks send (`writer_context.py`).
#[derive(Debug, Clone, Default)]
pub struct Caller {
    /// `X-PL-Session`, raw (tier 1).
    pub header_session: Option<String>,
    /// `mcp-session-id` when `PSEUDOLIFE_LEGACY_TRANSPORT_SESSION` allows it.
    pub transport_session: Option<String>,
}

/// What [`WriteState::attribute`] made of a write's `episode` handle.
pub struct Attribution {
    pub caller: Caller,
    pub root: Option<String>,
    pub warning: Option<&'static str>,
}

/// The write path's resident state (Python keeps it on `MemoryService`).
#[derive(Debug, Default)]
pub struct WriteState {
    pub log: EpisodeLog,
    /// `_active_session`: `(session_id, ts)`.
    pub active_session: Option<(String, f64)>,
    /// `ContinuumMemorySystem._last_entity_seen` (never persisted).
    pub last_entity_seen: Option<String>,
    /// `_interaction_count` (Python persists it in the `cms_counters` row).
    pub interaction_count: u64,
    /// `_surprise_history` per band, last 100 (Python persists it in `cms_counters`).
    pub surprise_history: HashMap<String, Vec<f64>>,
    /// `_entity_kind_cache`: `entity_kinds` (entity_norm -> kind), read on the
    /// first `freshness_class="auto"` fact write and kept for the process.
    pub entity_kinds: Option<HashMap<String, String>>,
    /// The entries `memory_forget` deleted, and the digests it retired, in
    /// this process (#2377), so a writer settling a source it read before
    /// the forget can tell a forgotten note from one the capacity limit
    /// dropped; `memory_reinstate` takes out an entry it makes live again. Only a read
    /// started before a forget and written after it needs this, and both
    /// run in one process, so it is never persisted.
    pub forgotten_entries: std::collections::HashSet<i64>,
}

fn duration(raw: Option<&str>, default: f64) -> Result<f64, String> {
    crate::background::seconds(raw, default).map_err(|_| {
        format!(
            "could not convert string to float: {}",
            crate::storage::py_repr(raw.unwrap_or(""))
        )
    })
}

fn env_f64(name: &str, default: f64) -> Result<f64, String> {
    duration(std::env::var(name).ok().as_deref(), default)
}

fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn py_float(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(0.0)
}

/// Build write state from the complete startup candidate before publishing
/// Ready: at a cold start, a re-read after an unknown COMMIT outcome, and a
/// read-only shadow's reload. Each episode is recorded as the row just read.
pub fn from_startup(startup: &crate::startup::StartupState) -> anyhow::Result<WriteState> {
    let sessions = REPLACED_SESSIONS.load(Ordering::SeqCst);
    let mut ws = WriteState {
        log: EpisodeLog {
            episodes: startup
                .episodes
                .iter()
                .cloned()
                .map(|row| {
                    let mut ep: Episode = serde_json::from_value(row)?;
                    ep.saved = Saved::of(&ep);
                    Ok(ep)
                })
                .collect::<Result<_, serde_json::Error>>()?,
            current_id: startup.current_episode.clone(),
            recorded_in: sessions,
            ..Default::default()
        },
        ..Default::default()
    };
    if let Some(raw) = startup.metadata["active_session"].as_array() {
        ws.active_session = Some((py_str(&raw[0]), py_float(raw.get(1))));
    }
    if let Some(raw) = startup.metadata["episode_tombstones"].as_object() {
        for (id, value) in raw {
            ws.log.tombstones.insert(
                id.clone(),
                (py_str(&value[0]), py_float(value.get(1)), py_str(&value[2])),
            );
        }
    }
    if let Some(raw) = startup.metadata["deferred_empty_roots"].as_object() {
        ws.log.deferred = raw
            .iter()
            .map(|(id, ts)| (id.clone(), py_float(Some(ts))))
            .collect();
    }
    Ok(ws)
}

impl WriteState {
    /// `_active_session_id` (`service.py:983-1011`).
    pub fn active_session_id(&self) -> Result<Option<String>, String> {
        let Some((id, ts)) = self.active_session.as_ref() else {
            return Ok(None);
        };
        let ttl = env_f64("PSEUDOLIFE_ACTIVE_SESSION_TTL_SECONDS", 21600.0)?;
        if ttl > 0.0 && now() - ts > ttl {
            return Ok(None);
        }
        Ok(Some(id.clone()))
    }

    /// `_resolve_writer`'s session (spec W0.3).
    pub fn resolve_session(&self, caller: &Caller) -> Result<Option<String>, String> {
        if let Some(s) = caller.header_session.as_ref().filter(|s| !s.is_empty()) {
            return Ok(Some(s.clone()));
        }
        if let Some(a) = self.active_session_id()? {
            return Ok(Some(a));
        }
        Ok(caller.transport_session.clone().filter(|s| !s.is_empty()))
    }

    /// `_persist_episodes` (spec W2.4), writing only what the bank is not
    /// known to hold ([`EpisodeLog::save`]).
    pub async fn persist_episodes(&mut self, client: &Client) {
        self.log.save(client, SaveIn::Transactions).await;
    }

    /// `_reopen_client_session_locked`: best effort.
    async fn reopen_client_session(client: &Client, key: Option<&str>) {
        let Some(key) = key.filter(|k| !k.is_empty()) else {
            return;
        };
        let res = txn::run(client, |c| async move {
            c.execute(
                "UPDATE client_sessions SET ended_at = NULL, end_reason = NULL \
                 WHERE session_key = $1 AND ended_at IS NOT NULL",
                &[&key],
            )
            .await
            .map(|_| ())
        })
        .await;
        if let Err(e) = res {
            eprintln!("client-session reopen failed: {e}");
        }
    }

    /// `_persist_tombstones`: best effort.
    async fn persist_tombstones(&self, client: &Client) {
        let mut map = serde_json::Map::new();
        for (tid, (key, ended, title)) in &self.log.tombstones {
            map.insert(
                tid.clone(),
                json!({"session_key": key, "ended_at": ended, "title": title}),
            );
        }
        if let Err(e) = txn::set_meta(client, "episode_tombstones", &Value::Object(map)).await {
            eprintln!("episode tombstone write-through failed: {e}");
        }
    }

    /// `_resume_closed_session_locked` (spec W2.2).
    pub async fn resume_closed_session(
        &mut self,
        client: &Client,
        key: &str,
    ) -> Result<Option<usize>, String> {
        let window = env_f64("PSEUDOLIFE_SESSION_RESUME_SECONDS", 21600.0)?;
        if window <= 0.0 {
            return Ok(None);
        }
        // `max(closed, key=ended_at)`: the first of equal maxima.
        let mut last: Option<usize> = None;
        for (i, e) in self.log.episodes.iter().enumerate() {
            if e.session_key.as_deref() == Some(key)
                && e.parent_id.is_none()
                && let Some(ended) = e.ended_at
                && last.is_none_or(|l| ended > self.log.episodes[l].ended_at.unwrap_or(0.0))
            {
                last = Some(i);
            }
        }
        let Some(i) = last else {
            return Ok(None);
        };
        if now() - self.log.episodes[i].ended_at.unwrap_or(0.0) > window {
            return Ok(None);
        }
        let ep = &mut self.log.episodes[i];
        ep.ended_at = None;
        ep.closed_by_new_start = false;
        let id = ep.id.clone();
        self.log.current_id = Some(id.clone());
        self.log.touches.insert(id, now());
        self.persist_episodes(client).await;
        let key = self.log.episodes[i].session_key.clone();
        Self::reopen_client_session(client, key.as_deref()).await;
        Ok(Some(i))
    }

    /// `_ensure_session_episode` (spec W2.2).
    pub async fn ensure_session_episode(
        &mut self,
        client: &Client,
        key: Option<&str>,
    ) -> Result<(), String> {
        let Some(key) = key.filter(|k| !k.is_empty()) else {
            return Ok(());
        };
        if self.log.open_leaf_for(Some(key)).is_some() {
            return Ok(());
        }
        if self.resume_closed_session(client, key).await?.is_some() {
            return Ok(());
        }
        self.log
            .start_session(generic_title(), Some(key.to_string()));
        self.persist_episodes(client).await;
        Ok(())
    }

    /// `_handle_resume_window`: a non-number falls back to 30 days.
    fn handle_resume_window() -> f64 {
        env_f64("PSEUDOLIFE_HANDLE_RESUME_SECONDS", 2_592_000.0).unwrap_or(2_592_000.0)
    }

    pub fn handle_warning(&self, handle: Option<&str>, caller: &Caller) -> &'static str {
        if let Some(handle) = handle {
            if self.log.episodes.iter().any(|e| {
                e.parent_id.is_none()
                    && e.session_key.as_deref() == Some(handle)
                    && e.ended_at.is_some()
            }) {
                return "This session's episode is closed; call memory_session_title without episode to start a new episode.";
            }
            if caller.header_session.as_deref() == Some(handle) {
                return "No open episode matches this session id; call memory_session_title without episode, then retry.";
            }
        }
        "unknown or closed episode handle"
    }

    /// What an `episode` handle gives a write, by `memory_store`'s rules: the
    /// caller to stamp the write with (the handle's session, unless an
    /// `X-PL-Session` header outranks it), the root the handle names, and the
    /// warning when it names none. Without a handle the caller is unchanged.
    pub async fn attribute(
        &mut self,
        client: &Client,
        caller: &Caller,
        handle: Option<&str>,
    ) -> Attribution {
        let mut out = Attribution {
            caller: caller.clone(),
            root: None,
            warning: None,
        };
        let Some(handle) = handle.filter(|h| !h.is_empty()) else {
            return out;
        };
        if crate::mutants::active("mcp-handle-no-write-stamp") {
            return out;
        }
        match self.resolve_handle(client, Some(handle)).await {
            Some((root, key)) => {
                if caller.header_session.as_deref().is_none_or(str::is_empty) {
                    out.caller.header_session = key;
                }
                out.root = Some(root);
            }
            None => out.warning = Some(self.handle_warning(Some(handle), caller)),
        }
        out
    }

    /// `_resolve_episode_handle` with `resume=True` (spec W2.3): the root id
    /// and its session key, or None on any miss.
    pub async fn resolve_handle(
        &mut self,
        client: &Client,
        handle: Option<&str>,
    ) -> Option<(String, Option<String>)> {
        self.resolve_handle_with(client, handle, true).await
    }

    /// `_resolve_episode_handle`: with `resume` false (the lifecycle calls)
    /// only an open root resolves, still touched; a closed or swept one is
    /// a miss, never reopened.
    pub async fn resolve_handle_with(
        &mut self,
        client: &Client,
        handle: Option<&str>,
        resume: bool,
    ) -> Option<(String, Option<String>)> {
        let handle = handle.filter(|h| h.chars().count() >= 8)?;
        // The board advertises the host session key. Only an exact alias
        // of one open root resolves; aliases never reopen closed roots.
        if let Some(aliases) = self.log.open_session_alias(handle) {
            let [index] = aliases[..] else {
                return None;
            };
            let root = &self.log.episodes[index];
            let found = (root.id.clone(), root.session_key.clone());
            self.log.touches.insert(found.0.clone(), now());
            return Some(found);
        }
        let open: Vec<usize> = (0..self.log.episodes.len())
            .filter(|&i| {
                let e = &self.log.episodes[i];
                e.parent_id.is_none() && e.ended_at.is_none() && e.id.starts_with(handle)
            })
            .collect();
        if open.len() == 1 {
            let e = &self.log.episodes[open[0]];
            e.session_key.as_ref()?;
            let found = (e.id.clone(), e.session_key.clone());
            self.log.touches.insert(found.0.clone(), now());
            return Some(found);
        }
        if open.len() > 1 || !resume {
            return None;
        }
        let window = Self::handle_resume_window();
        if window <= 0.0 {
            return None;
        }
        let t = now();
        let closed: Vec<usize> = (0..self.log.episodes.len())
            .filter(|&i| {
                let e = &self.log.episodes[i];
                e.parent_id.is_none()
                    && e.ended_at.is_some()
                    && e.session_key.as_deref().is_some_and(|k| !k.is_empty())
                    && e.id.starts_with(handle)
            })
            .collect();
        if closed.len() > 1 {
            return None;
        }
        if let [i] = closed[..] {
            if t - self.log.episodes[i].ended_at.unwrap_or(0.0) > window {
                return None;
            }
            let ep = &mut self.log.episodes[i];
            ep.ended_at = None;
            ep.closed_by_new_start = false;
            let found = (ep.id.clone(), ep.session_key.clone());
            self.log.touches.insert(found.0.clone(), t);
            self.persist_episodes(client).await;
            Self::reopen_client_session(client, found.1.as_deref()).await;
            return Some(found);
        }
        let tomb: Vec<usize> = (0..self.log.tombstones.len())
            .filter(|&i| {
                self.log
                    .tombstones
                    .get_index(i)
                    .unwrap()
                    .0
                    .starts_with(handle)
            })
            .collect();
        let [ti] = tomb[..] else {
            return None;
        };
        let (tid, (key, ended_at, title)) = self.log.tombstones.get_index(ti)?;
        let (tid, key, ended_at, title) = (tid.clone(), key.clone(), *ended_at, title.clone());
        if t - ended_at > window {
            return None;
        }
        self.log.episodes.push(Episode {
            id: tid.clone(),
            title: if title.is_empty() {
                generic_title()
            } else {
                title
            },
            started_at: t,
            ended_at: None,
            hint: None,
            closed_by_new_start: false,
            session_key: Some(key.clone()),
            parent_id: None,
            saved: Saved::default(),
        });
        self.log.tombstones.shift_remove_index(ti);
        self.persist_tombstones(client).await;
        self.log.touches.insert(tid.clone(), t);
        self.persist_episodes(client).await;
        Self::reopen_client_session(client, Some(&key)).await;
        Some((tid, Some(key)))
    }
}

#[cfg(test)]
#[path = "episodes_save_tests.rs"]
pub(crate) mod save_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(
        id: &str,
        key: Option<&str>,
        parent: Option<&str>,
        started: f64,
        ended: Option<f64>,
    ) -> Episode {
        Episode {
            id: id.into(),
            title: "t".into(),
            started_at: started,
            ended_at: ended,
            hint: None,
            closed_by_new_start: false,
            session_key: key.map(String::from),
            parent_id: parent.map(String::from),
            saved: Saved::default(),
        }
    }

    #[test]
    fn board_session_alias_is_exact_and_never_reopens_closed_or_ambiguous_roots() {
        let key = "01234567-89ab-4cde-8fab-0123456789ab";
        let mut log = EpisodeLog {
            episodes: vec![
                ep("root", Some(key), None, 1.0, None),
                ep("child", Some(key), Some("root"), 2.0, None),
            ],
            ..Default::default()
        };
        assert_eq!(log.open_session_alias(key), Some(vec![0]));
        assert_eq!(log.open_session_alias(&key[..12]), None);
        log.episodes[0].ended_at = Some(3.0);
        assert_eq!(log.open_session_alias(key), Some(vec![]));
        log.episodes[0].ended_at = None;
        log.episodes
            .push(ep("second-root", Some(key), None, 4.0, None));
        assert_eq!(log.open_session_alias(key), Some(vec![0, 2]));
    }

    #[test]
    fn hookless_board_alias_warning_names_the_bootstrap_and_distinguishes_closed() {
        let key = "01234567-89ab-4cde-8fab-0123456789ab";
        let caller = Caller {
            header_session: Some(key.into()),
            ..Default::default()
        };
        let mut ws = WriteState::default();
        assert_eq!(
            ws.handle_warning(Some(key), &caller),
            "No open episode matches this session id; call memory_session_title without episode, then retry."
        );
        ws.log
            .episodes
            .push(ep("closed-root", Some(key), None, 1.0, Some(2.0)));
        assert_eq!(
            ws.handle_warning(Some(key), &caller),
            "This session's episode is closed; call memory_session_title without episode to start a new episode."
        );
        assert_eq!(
            ws.handle_warning(Some("unknown"), &caller),
            "unknown or closed episode handle"
        );
    }

    #[test]
    fn open_leaf_prefers_the_deepest_then_the_first_latest() {
        let mut log = EpisodeLog {
            episodes: vec![
                ep("root", Some("k"), None, 1.0, None),
                ep("child", Some("k"), Some("root"), 2.0, None),
                ep("other", Some("j"), None, 3.0, None),
            ],
            current_id: None,
            ..Default::default()
        };
        assert_eq!(log.open_leaf_for(Some("k")), Some(1));
        log.episodes[1].ended_at = Some(4.0);
        assert_eq!(log.open_leaf_for(Some("k")), Some(0));
        // Two open leaves with one start time: the first wins, as max() does.
        log.episodes = vec![
            ep("a", Some("k"), None, 5.0, None),
            ep("b", Some("k"), None, 5.0, None),
        ];
        assert_eq!(log.open_leaf_for(Some("k")), Some(0));
        assert_eq!(log.open_leaf_for(None), None);
    }

    #[test]
    fn store_and_reaper_share_roots_touches_and_tombstones() {
        let mut ws = WriteState::default();
        let i = ws.log.start_session("fixture".into(), Some("key".into()));
        let id = ws.log.episodes[i].id.clone();
        ws.log.episodes[i].started_at = 1.0;
        ws.log.touches.insert(id.clone(), 95.0);
        assert!(
            ws.log
                .reap(10.0, 100.0, 100.0, 20.0, 1000.0, &[])
                .closed
                .is_empty()
        );
        let closed = ws.log.reap(10.0, 105.0, 105.0, 20.0, 1000.0, &[]);
        assert_eq!(closed.closed, vec![id.clone()]);
        assert_eq!(ws.log.stamp_target(Some("key")), None);
        assert_eq!(ws.log.current_id, None);
        assert_eq!(ws.log.deferred[&id], 105.0);
        let swept = ws.log.reap(10.0, 126.0, 126.0, 20.0, 1000.0, &[]);
        assert_eq!(swept.deleted, vec![id.clone()]);
        assert_eq!(ws.log.get(&id), None);
        assert_eq!(
            ws.log.tombstones[&id],
            ("key".into(), 105.0, "fixture".into())
        );
    }

    #[test]
    fn nested_episodes_anchor_pop_and_stay_inside_their_subtree() {
        let mut log = EpisodeLog {
            episodes: vec![
                ep("root", Some("k"), None, 1.0, None),
                ep("peer", Some("k"), None, 2.0, None),
            ],
            current_id: Some("peer".into()),
            ..Default::default()
        };
        // An explicit parent pins the nest; the key is inherited from it.
        let a = log.start_nested("a".into(), Some("h".into()), None, Some(0));
        assert_eq!(log.episodes[a].parent_id.as_deref(), Some("root"));
        assert_eq!(log.episodes[a].session_key.as_deref(), Some("k"));
        assert_eq!(log.current_id.as_deref(), Some(log.episodes[a].id.as_str()));
        let a_id = log.episodes[a].id.clone();
        // Key leaf lookup picks the deepest open leaf; the subtree check
        // keeps it to its own root.
        assert_eq!(log.open_subtree_leaf("root", Some("k")), Some(a));
        assert_eq!(log.open_subtree_leaf("peer", Some("k")), None);
        assert_eq!(log.open_subtree_leaf(&a_id, Some("k")), None);
        assert_eq!(log.open_subtree_leaf("root", None), None);
        // Without a parent or key, the global current leaf is the parent.
        let b = log.start_nested("b".into(), None, None, None);
        assert_eq!(log.episodes[b].parent_id.as_deref(), Some(a_id.as_str()));
        // Closing the current leaf pops to its open parent.
        let closed = log.end_leaf(Some("k")).unwrap();
        assert_eq!(closed, b);
        assert!(log.episodes[b].ended_at.is_some());
        assert_eq!(log.current_id.as_deref(), Some(a_id.as_str()));
        // Closing a non-current episode leaves current alone.
        log.current_id = Some("peer".into());
        log.end_episode(a);
        assert_eq!(log.current_id.as_deref(), Some("peer"));
        // Nothing open and no key: current clears.
        log.current_id = Some(a_id.clone());
        assert_eq!(log.end_leaf(None), None);
        assert_eq!(log.current_id, None);
        // A keyed start with nothing open becomes a root.
        let c = log.start_nested("c".into(), None, Some("j".into()), None);
        assert_eq!(log.episodes[c].parent_id, None);
        assert_eq!(log.episodes[c].session_key.as_deref(), Some("j"));
    }

    #[test]
    fn duration_settings_preserve_underscores_and_refuse_invalid_values() {
        assert_eq!(duration(Some("0_0"), 21600.0), Ok(0.0));
        assert_eq!(duration(Some("2_592_000"), 0.0), Ok(2592000.0));
        assert_eq!(
            duration(Some("bad"), 21600.0),
            Err("could not convert string to float: 'bad'".into())
        );
        assert!(duration(Some("2__0"), 21600.0).is_err());
        assert_eq!(duration(None, 21600.0), Ok(21600.0));
    }

    #[test]
    fn generic_title_shape() {
        assert!(is_generic_title("session - 2026-10-09 15:04"));
        assert!(is_generic_title("session - 2026-10-09 15:04\n"));
        assert!(!is_generic_title("session - 2026-10-09 15:04\n\n"));
        assert!(!is_generic_title("session"));
        assert!(!is_generic_title("Session - 2026-10-09 15:04"));
        assert!(!is_generic_title("session - 2026-10-09 15:4"));
        assert!(is_generic_title(&generic_title()));
    }

    /// Values from CPython 3.11's `GENERIC_TITLE_RE.match`: `\d` takes any
    /// Unicode decimal digit (Arabic-Indic, Devanagari, mixed with ASCII),
    /// never a digit-valued superscript.
    #[test]
    fn generic_title_takes_unicode_decimal_digits() {
        assert!(is_generic_title(
            "session - \u{662}\u{660}\u{662}\u{666}-\u{661}\u{660}-\u{660}\u{669} \u{661}\u{665}:\u{660}\u{664}"
        ));
        assert!(is_generic_title(
            "session - \u{968}\u{966}\u{968}\u{96c}-\u{967}\u{966}-\u{966}\u{96f} \u{967}\u{96b}:\u{966}\u{96a}\n"
        ));
        assert!(is_generic_title("session - 2026-10-09 15:0\u{664}"));
        assert!(!is_generic_title(
            "session - \u{b2}\u{2070}\u{b2}\u{2076}-10-09 15:04"
        ));
        assert!(!is_generic_title("session - 2026-10-09 15:0\u{664}\u{664}"));
    }
}
