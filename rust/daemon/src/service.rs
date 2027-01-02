//! The lazy initialization lifecycle (spec section L, `service.py:1223-1467,
//! 6192-6224`): storage first, then the embedder, then hydration, with the
//! exact failure recording and retry backoff of `MemoryService._ensure_init`.

use crate::bank::Bank;
use crate::config::{BootConfig, Config, DaemonEnv};
use crate::embed::Embedder;
use crate::startup::StartupState;
use crate::storage::{OpenError, Storage};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// `INIT_RETRY_BASE_SECONDS`, `INIT_RETRY_MAX_SECONDS` (`service.py:89-90`).
const RETRY_BASE_S: f64 = 5.0;
const RETRY_MAX_S: f64 = 60.0;

// A disposable 100,000-row bank measured 45.6 ms/probe (median), 721.6 ms
// for 16 probes. Reuse for one second to amortize bursts; the shadow proof
// verifies that 16 concurrent readers share one probe after expiry.
const SHADOW_PROBE_REUSE: Duration = Duration::from_secs(1);
/// How long a commit-unknown re-read waits for the writes already holding
/// the resident copy's writer mutex: a bound, so a writer that called back
/// into initialization could not hold the service forever (no such path
/// exists; reviewed 2026-11-07). Not measured; long enough for a deep-dream
/// apply, which holds the mutex across its graph load and plan and can pass
/// 10 s on a large bank (review of 2026-11-07), since every call queued
/// behind the service mutex waits on this too. On timeout the call answers
/// an error and the next call tries again.
const COMMIT_UNKNOWN_WRITER_WAIT: Duration = Duration::from_secs(120);

pub const READ_ONLY_MESSAGE: &str = "read-only shadow: this daemon cannot change the bank; send writes to the active writer daemon instead";

/// What a request needs once init has completed.
///
/// A reconnect that keeps the bank (no other writer in the gap) republishes
/// the same resident state over the new session ([`Ready::over`]), so every
/// field but `storage` is shared between the two.
pub struct Ready {
    /// The writer session, for the write-path slices.
    pub storage: Arc<Storage>,
    pub embedder: Arc<Embedder>,
    pub bank: Arc<std::sync::RwLock<Bank>>,
    /// Lock order: Service.inner, then write, then the storage writer.
    /// Stores and background reaping share this episode state and lock.
    pub write: Arc<tokio::sync::Mutex<crate::episodes::WriteState>>,
    pub writes: crate::store::WriteTasks,
    /// Complete durable startup inputs for the read/write slices.
    #[allow(dead_code)] // W2-D/E adopt these inputs when their stores land.
    pub startup: Arc<StartupState>,
    /// The resident cortex; `fact_set.rs` writes it under `write`.
    pub cortex: Arc<crate::stores::cortex::SharedCortex>,
    /// The resident world cortex (`world_tools.rs` writes it under `write`).
    pub world: Arc<crate::stores::world::SharedWorld>,
    /// The resident lesson store (`memory_forget` retires lessons under
    /// `write`; the dream's synthesis is not ported).
    pub lessons: Arc<crate::stores::lessons::SharedLessons>,
    /// The service hybrid logical clock (`MemoryService._hlc`).
    pub hlc: Arc<std::sync::Mutex<crate::hlc::Clock>>,
    /// The dream's acknowledgement state (`dream::service`). Lock order:
    /// `write`, then this.
    pub dream: Arc<tokio::sync::Mutex<crate::dream::service::Tracking>>,
    /// The dream pass's process-local state (`dream::run::RunState`): the
    /// single-flight guard, the per-batch failure counter, the alias-name
    /// memo, the stall tracker and the last extractor record. Only the
    /// claim journal guard may be held while waiting for `write`.
    pub dream_run: Arc<crate::dream::run::RunState>,
}

impl Ready {
    /// The same resident state over a replacement writer session: what
    /// `PostgresStorage.conn` gives its owner after a reconnect that found
    /// no other writer (the resident copy is still the bank's).
    fn over(&self, storage: Arc<Storage>) -> Ready {
        Ready {
            storage,
            embedder: self.embedder.clone(),
            bank: self.bank.clone(),
            write: self.write.clone(),
            writes: self.writes.clone(),
            startup: self.startup.clone(),
            cortex: self.cortex.clone(),
            world: self.world.clone(),
            lessons: self.lessons.clone(),
            hlc: self.hlc.clone(),
            dream: self.dream.clone(),
            dream_run: self.dream_run.clone(),
        }
    }

    /// For a call that has just taken `write` and may answer from memory
    /// alone. On a writer session that ended while it waited, the call before
    /// it may have saved what memory does not show yet: the answer is then the
    /// error this call's own save would give (#2486). A `COMMIT` refused on a
    /// session that lives changed nothing, so it stops no call here.
    pub(crate) fn still_connected(&self) -> Result<(), &'static str> {
        match self.storage.client().is_closed() {
            true => Err("the PostgreSQL connection was lost while the call waited"),
            false => Ok(()),
        }
    }

    /// `self._hlc.tick()`, with the clock re-seeded first from the stored
    /// high-water mark as `_reseed_hlc` seeds it (`service.py:1642-1669`).
    /// Observing the same mark again is a no-op, and the mark changes only
    /// when a reseed runs, so this equals observing once per reseed.
    pub fn tick_hlc(&self) -> (i64, i64) {
        let high = self.startup.clock_state().hlc_highwater;
        let mut clock = self.hlc.lock().expect("hlc lock");
        if high > (0, 0) {
            clock.observe(high.0, high.1);
        }
        clock.tick()
    }
}

/// Lock-free view for `/health` (it never waits on init, spec L7).
#[derive(Clone, Default)]
pub struct Snapshot {
    pub init_refusal: Option<String>,
    pub not_ready: Option<String>,
    pub bank_identity_error: Option<String>,
    pub storage: Option<Arc<Storage>>,
    pub embedder: Option<Value>,
    /// The published stores' startup state, once an init has completed its
    /// clock reseed: `/health` `ready` reads its live reseed flag
    /// (`MemoryService.coordination_tier_ready`).
    pub startup: Option<Arc<crate::startup::StartupState>>,
    /// The ready service, published with `startup`: `/health` reads the
    /// resident bank and the dream's tracking state from it, as Python
    /// reads `svc._cms` and `svc._dream_tracking_error`, without the lock.
    pub ready: Option<Arc<Ready>>,
}

#[derive(Default)]
struct Inner {
    storage: Option<Arc<Storage>>,
    embedder: Option<Arc<Embedder>>,
    ready: Option<Arc<Ready>>,
    /// Read-only only: what the resident stores were built from.
    shadow: Option<crate::shadow::ShadowState>,
    shadow_probed_at: Option<Instant>,
    failures: u32,
    backoff_s: f64,
    retry_at: Option<Instant>,
}

pub struct Service {
    pub writes: crate::store::WriteTasks,
    /// `MemoryService._persist_errors`: durable saves that failed (served
    /// by `/health`).
    pub persist_errors: std::sync::atomic::AtomicU64,
    pub session_dream: Arc<dyn crate::background_sessions::SessionDream>,
    pub release_check: Arc<crate::release_check::ReleaseCheck>,
    pub config: BootConfig,
    /// The running settings: one snapshot, replaced whole by a Console save
    /// after its file was replaced. A channel, so a save also wakes the sweep
    /// loop, which waits by these settings.
    runtime_config: tokio::sync::watch::Sender<Arc<Config>>,
    pub env: DaemonEnv,
    pub data_dir: PathBuf,
    pub auth_configured: bool,
    dsn: String,
    model_dir: Option<PathBuf>,
    ort_threads: usize,
    /// The service lock: one init at a time; callers wait on it.
    inner: tokio::sync::Mutex<Inner>,
    snap: RwLock<Snapshot>,
    bank_identity_wake: tokio::sync::Notify,
    /// This service's own handle and the board's, installed once at
    /// startup (`install`): the background dream work needs an owned
    /// service (the dream pass spawns), and the stall notice the board.
    handle: std::sync::OnceLock<std::sync::Weak<Service>>,
    board: std::sync::OnceLock<std::sync::Weak<crate::board::Board>>,
    /// `MemoryService._hlc`: one clock for the process, which a rehydrate
    /// reseeds but never replaces, so it never runs backwards.
    hlc: Arc<std::sync::Mutex<crate::hlc::Clock>>,
    /// The dream's process state (`_dream_run_guard`, the stall tracker, the
    /// lesson cursors, the alias memo, the last extractor): service
    /// attributes in Python, kept across a rehydrate, so a pass still
    /// running over a superseded ready service keeps its single flight.
    dream_run: Arc<crate::dream::run::RunState>,
    /// `/health`'s last `dream_tracking_error` code and the tracking state
    /// it was read from (its address), for a read that finds it busy.
    pub(crate) health_tracking_code: std::sync::Mutex<Option<(usize, Option<String>)>>,
    /// The counters the row carries that this daemon does not maintain.
    counters_carry: std::sync::Mutex<crate::counters::Carry>,
    /// `_last_saved_fingerprint`; `None` until a save (or after a re-read).
    last_saved: std::sync::Mutex<Option<crate::counters::Fingerprint>>,
    /// `_counters_save_pending`: the last counters write failed.
    counters_pending: std::sync::atomic::AtomicBool,
    /// A `weights.pt` the bank has no counters row for (`/health`).
    pub(crate) counters_import: std::sync::Mutex<Option<String>>,
    /// Test seam: an initialization waits here, still holding the service
    /// mutex, between verifying the writer session and the rehydrate that
    /// follows (taken, so the test sees it was reached).
    #[cfg(test)]
    pub(crate) verify_gate: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// Test seam: a full initialization waits here, holding the service
    /// mutex, after its read of the row versions and meta (taken).
    #[cfg(test)]
    pub(crate) preread_gate: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// Test seam: a commit-unknown re-read signals the first channel once it
    /// has read the bank, then waits for the second before it swaps the
    /// stores in (taken).
    #[cfg(test)]
    pub(crate) reread_gate: std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    /// Test seam: a dream that is about to promote a parked value signals
    /// the first channel, then waits for the second before it does (taken).
    #[cfg(test)]
    pub(crate) promote_gate: std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    /// Test seam: the next commit-unknown re-read fails after its read.
    #[cfg(test)]
    pub(crate) reread_fails: std::sync::atomic::AtomicBool,
    /// Test seam: the next shadow bank patch signals the first channel on
    /// its blocking thread, then waits for the second before it applies.
    #[cfg(test)]
    pub(crate) patch_gate: std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    /// `/health`'s last `capacity_warning` and the bank it was read from
    /// (its address), for a read that finds the bank's lock held.
    pub(crate) health_capacity: std::sync::Mutex<Option<crate::health::CapacityCache>>,
}

impl Service {
    pub fn new(
        mut config: Config,
        env: DaemonEnv,
        data_dir: PathBuf,
        dsn: String,
        auth_configured: bool,
    ) -> Service {
        config.read_only |= env.read_only;
        if config.read_only {
            config.memory.retrieval_log_enabled = false;
            config.memory.cortex.read_tracking = false;
            config.dream.enabled = false;
            for key in [
                "memory.retrieval_log.enabled",
                "memory.cortex.read_tracking",
                "memory.dream.enabled",
            ] {
                config.user_leaves.insert(key.into(), json!(false));
            }
        }
        let model_dir = std::env::var_os("PSEUDOLIFE_DAEMON_ONNX_DIR").map(PathBuf::from);
        let ort_threads = std::env::var("PSEUDOLIFE_DAEMON_ORT_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4);
        Service {
            writes: crate::store::WriteTasks::default(),
            persist_errors: std::sync::atomic::AtomicU64::new(0),
            session_dream: Arc::new(crate::background_sessions::DeferredSessionDream),
            release_check: Arc::new(crate::release_check::ReleaseCheck::default()),
            runtime_config: tokio::sync::watch::Sender::new(Arc::new(config.clone())),
            config: config.into(),
            env,
            data_dir,
            auth_configured,
            dsn,
            model_dir,
            ort_threads,
            inner: tokio::sync::Mutex::new(Inner::default()),
            snap: RwLock::new(Snapshot::default()),
            bank_identity_wake: tokio::sync::Notify::new(),
            handle: std::sync::OnceLock::new(),
            board: std::sync::OnceLock::new(),
            hlc: Arc::default(),
            dream_run: Arc::default(),
            health_tracking_code: std::sync::Mutex::new(None),
            counters_carry: Default::default(),
            last_saved: std::sync::Mutex::new(None),
            counters_pending: std::sync::atomic::AtomicBool::new(false),
            counters_import: std::sync::Mutex::new(None),
            #[cfg(test)]
            verify_gate: std::sync::Mutex::new(None),
            #[cfg(test)]
            preread_gate: std::sync::Mutex::new(None),
            #[cfg(test)]
            reread_gate: std::sync::Mutex::new(None),
            #[cfg(test)]
            promote_gate: std::sync::Mutex::new(None),
            #[cfg(test)]
            reread_fails: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            patch_gate: std::sync::Mutex::new(None),
            health_capacity: std::sync::Mutex::new(None),
        }
    }

    /// A stable configuration for one operation. Restart-only fields retain
    /// their boot values even when the Console has saved another value.
    pub(crate) fn runtime_config(&self) -> Arc<Config> {
        self.runtime_config.borrow().clone()
    }

    /// The running settings and every later save, for a loop that waits by
    /// them.
    pub(crate) fn config_changes(&self) -> tokio::sync::watch::Receiver<Arc<Config>> {
        self.runtime_config.subscribe()
    }

    /// Replace the running settings with `next`. Only the Console's save
    /// calls it, under its write lock and after the file was replaced, so
    /// nothing here can fail. A run that is going keeps the snapshot it took.
    pub(crate) fn publish_config(&self, mut next: Config) {
        let current = self.runtime_config();
        // An in-flight dream keeps its old revision. Its failure cannot
        // pause a repaired extractor, even after a disable/enable cycle.
        next.dream.revision = if current.dream == next.dream {
            current.dream.revision.clone()
        } else {
            Arc::new(())
        };
        let schedule = |c: &Config| (c.dream.enabled, c.dream.sweep_interval_seconds);
        if schedule(&current) != schedule(&next) {
            // Before the new interval can be read: the overdue rule must not
            // hold the time waited under the old schedule against the new one.
            self.dream_run
                .stall
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .wait_anew(next.dream.sweep_interval_seconds);
        }
        let judges_change = current.dream != next.dream || current.deep_dream != next.deep_dream;
        self.runtime_config.send_replace(Arc::new(next));
        if judges_change {
            self.dream_run.judge_failures.forget();
        }
        // After the settings count: a dream that ends now under the old ones
        // either sees the new ones or has its record judged by them here.
        self.settle_stall();
    }

    /// Ends a stall that the running settings answer.
    pub(crate) fn settle_stall(&self) {
        self.dream_run
            .stall
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .settings_changed(&self.runtime_config().dream);
    }

    /// Whether the dream settings are still those that `cfg` was taken from.
    pub(crate) fn dreams_by(&self, cfg: &crate::config::DreamConfig) -> bool {
        Arc::ptr_eq(&self.runtime_config().dream.revision, &cfg.revision)
    }

    /// Install the handles the background dream work needs (once, at
    /// startup, after the board exists). Weak, so neither keeps the other.
    pub fn install(self: &Arc<Self>, board: &Arc<crate::board::Board>) {
        let _ = self.handle.set(Arc::downgrade(self));
        let _ = self.board.set(Arc::downgrade(board));
    }

    /// The dream's process state (`/health` reads the stall tracker here,
    /// without the service lock).
    pub fn dream_run(&self) -> &Arc<crate::dream::run::RunState> {
        &self.dream_run
    }

    /// The owned service, once installed.
    pub fn handle(&self) -> Option<Arc<Service>> {
        self.handle.get().and_then(std::sync::Weak::upgrade)
    }

    /// The board, once installed.
    pub fn board(&self) -> Option<Arc<crate::board::Board>> {
        self.board.get().and_then(std::sync::Weak::upgrade)
    }

    /// `_fire_and_forget_dream` for a closed session (the reaper's idle
    /// close here; the SessionEnd hook's close calls the same): one
    /// automatic dream in the background.
    pub fn fire_session_dream(&self) {
        if self.config.read_only {
            return;
        }
        match self.handle() {
            Some(me) => {
                eprintln!("session-end dream trigger: fired");
                crate::dream::ticks::fire_and_forget(&me);
            }
            None => self.session_dream.fire(),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snap.read().expect("snapshot lock").clone()
    }

    fn update(&self, f: impl FnOnce(&mut Snapshot)) {
        f(&mut self.snap.write().expect("snapshot lock"));
    }

    pub(crate) fn publish_board_bank_identity(&self, observed: &Arc<Storage>, id: &str) {
        observed.remember_bank_id(id);
        self.update(|s| {
            if let Some(current) = &s.storage {
                if Arc::ptr_eq(observed, current) {
                    s.bank_identity_error = None;
                } else {
                    // A late reply cannot seed the replacement's cache.
                    current.retry_bank_id_lookup();
                }
            }
        });
        self.bank_identity_wake.notify_one();
    }

    /// Identity setup retries independently of memory warmup and the writer.
    pub(crate) async fn bootstrap_bank_identity(
        &self,
        mut stop: tokio::sync::watch::Receiver<bool>,
    ) {
        use crate::board::error::BoardError;

        let mut delay = Duration::from_secs(5);
        while !*stop.borrow() {
            if let Some(storage) = self
                .snapshot()
                .storage
                .filter(|s| !s.read_only() && !s.knows_bank_id())
            {
                let attempt = crate::board::store::initialize_bank_identity(&self.dsn);
                let (code, reason) =
                    match tokio::time::timeout(Duration::from_secs(15), attempt).await {
                        Ok(Ok(id)) => {
                            self.publish_board_bank_identity(&storage, &id);
                            delay = Duration::from_secs(5);
                            continue;
                        }
                        Ok(Err(error)) => {
                            // A database error message or connection error can contain
                            // credentials, SQL parameters, or server-provided text.
                            let reason = match &error {
                                BoardError::Database(error) => error.code().map_or_else(
                                    || {
                                        if error.is_closed() {
                                            "PostgreSQL connection closed".into()
                                        } else {
                                            "PostgreSQL transport or protocol error".into()
                                        }
                                    },
                                    |state| format!("PostgreSQL SQLSTATE {}", state.code()),
                                ),
                                BoardError::Refused(refusal) => refusal.code.clone(),
                                _ => "could not open the PostgreSQL identity session".into(),
                            };
                            (error.public().code, reason)
                        }
                        Err(_) => (
                            "coordination_unavailable".into(),
                            "PostgreSQL identity attempt timed out".into(),
                        ),
                    };
                eprintln!("bank identity initialization failed: {reason}");
                self.update(|s| {
                    if s.storage
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(&storage, current))
                        && !storage.knows_bank_id()
                    {
                        s.bank_identity_error = Some(code);
                    }
                });
                let storage_changed = async {
                    loop {
                        self.bank_identity_wake.notified().await;
                        // A queued notice for this same publication must
                        // not bypass backoff on a persistently failing bank.
                        if storage.knows_bank_id()
                            || self
                                .snapshot()
                                .storage
                                .is_none_or(|current| !Arc::ptr_eq(&storage, &current))
                        {
                            break;
                        }
                    }
                };
                tokio::select! {
                    _ = stop.changed() => return,
                    _ = tokio::time::sleep(delay) => delay = (delay * 2).min(Duration::from_secs(60)),
                    _ = storage_changed => delay = Duration::from_secs(5),
                }
            } else {
                delay = Duration::from_secs(5);
                tokio::select! {
                    _ = stop.changed() => return,
                    _ = self.bank_identity_wake.notified() => {}
                }
            }
        }
    }

    /// `_arm_retry_backoff`.
    fn arm_backoff(inner: &mut Inner) {
        if crate::mutants::active("no-backoff") {
            return;
        }
        inner.failures += 1;
        let exp = (inner.failures - 1).min(16);
        inner.backoff_s = RETRY_MAX_S.min(RETRY_BASE_S * 2f64.powi(exp as i32));
        inner.retry_at = Some(Instant::now() + Duration::from_secs_f64(inner.backoff_s));
    }

    /// `_refuse_while_backing_off`.
    fn refuse_while_backing_off(&self, inner: &Inner) -> Result<(), String> {
        let Some(at) = inner.retry_at else {
            return Ok(());
        };
        let now = Instant::now();
        if at <= now {
            return Ok(());
        }
        let snap = self.snapshot();
        let reason = snap
            .not_ready
            .or(snap.init_refusal)
            .unwrap_or_else(|| "None".into());
        let wait = (at - now).as_secs_f64();
        Err(format!(
            "memory bank not ready: {reason} (next retry in {wait:.0}s)"
        ))
    }

    /// `_ensure_postgres_storage`.
    async fn ensure_storage(&self, inner: &mut Inner) -> Result<Arc<Storage>, String> {
        if let Some(s) = &inner.storage {
            return Ok(s.clone());
        }
        self.refuse_while_backing_off(inner)?;
        let opened = if self.config.read_only {
            Storage::open_read_only(&self.dsn).await
        } else {
            Storage::open(&self.dsn).await
        };
        let storage = match opened {
            Ok(s) => s,
            Err(OpenError::LeaseHeld(msg)) => {
                // Retryable: the holder may leave.
                self.update(|s| {
                    s.not_ready = Some(msg.clone());
                });
                Self::arm_backoff(inner);
                return Err(msg);
            }
            Err(OpenError::Refused(msg)) => {
                // The embedding-dimension refusal: recorded, no backoff.
                self.update(|s| {
                    s.init_refusal = Some(msg.clone());
                });
                return Err(msg);
            }
            // A connection failure records nothing (spec L3).
            Err(OpenError::Failed(msg)) => return Err(msg),
        };
        // A failed search_path check closes the session and records nothing.
        if let Err(message) = storage.check_search_path().await {
            self.update(|s| {
                s.init_refusal = None;
                s.not_ready = None;
            });
            return Err(message);
        }
        let storage = Arc::new(storage);
        inner.storage = Some(storage.clone());
        self.update(|s| {
            s.storage = Some(storage.clone());
            s.init_refusal = None;
            s.not_ready = None;
            s.bank_identity_error = None;
        });
        self.bank_identity_wake.notify_one();
        Ok(storage)
    }

    /// `_ensure_tier(full=False)` for the board, without embedding or hydration.
    pub async fn storage_tier(&self) -> Result<Arc<Storage>, String> {
        // Embedding and hydration keep inner locked after storage is usable.
        // Heartbeats and mailbox calls must not wait for that unrelated tier.
        if let Some(storage) = self.snapshot().storage {
            return Ok(storage);
        }
        let mut inner = self.inner.lock().await;
        self.ensure_storage(&mut inner).await
    }

    /// `_ensure_init`, run in its own task: a request whose client goes
    /// away mid-init drops only its wait, never the init itself (which
    /// writes to the shared writer session).
    /// The initialized service state, without initializing it (Python's
    /// `self._cms is None` check under the service lock).
    pub async fn ready_if_initialized(&self) -> Option<Arc<Ready>> {
        // Awareness normally observes existing state without initializing.
        // A shadow has no local writer to maintain that resident snapshot.
        if self.config.read_only {
            return self.ensure_init_inner().await.ok();
        }
        self.inner.lock().await.ready.clone()
    }

    /// Test seam: hold the service mutex, as an initialization, the reaper
    /// or a sweep does, until the guard is dropped.
    #[cfg(test)]
    pub(crate) async fn hold_service_lock(&self) -> impl Sized + '_ {
        self.inner.lock().await
    }

    /// Test seam: the embedder the next initialization uses, as tests in
    /// other modules load the offline fixture model.
    #[cfg(test)]
    pub(crate) async fn use_embedder(&self, embedder: Arc<Embedder>) {
        self.inner.lock().await.embedder = Some(embedder);
    }

    /// Test seam: end this service's session, and with it the writer lease,
    /// so that a test can open the same bank again.
    #[cfg(test)]
    pub(crate) async fn release_bank(&self) {
        let storage = {
            let mut inner = self.inner.lock().await;
            inner.ready = None;
            inner.storage.take().expect("an open session")
        };
        self.update(|s| {
            s.storage = None;
            s.ready = None;
            s.startup = None;
        });
        let Ok(storage) = Arc::try_unwrap(storage) else {
            panic!("something still holds the session");
        };
        storage.close().await;
    }

    pub async fn ensure_init(self: &Arc<Self>) -> Result<Arc<Ready>, String> {
        let me = self.clone();
        tokio::spawn(async move { me.init(false).await })
            .await
            .map_err(|e| format!("initialization task failed: {e}"))?
    }

    /// The board's clock retry (`coordination.dispatch`, its
    /// `CoordinationClockChanged` arm): an epoch mismatch proves the cached
    /// session check stale, so reprobe the writer session even inside its
    /// probe interval (`_session_ok_at = 0.0`) and run `_ensure_init`, both
    /// under the service lock, before the caller's one fresh attempt.
    pub async fn refresh_writer_session(self: &Arc<Self>) -> Result<Arc<Ready>, String> {
        let me = self.clone();
        tokio::spawn(async move { me.init(true).await })
            .await
            .map_err(|e| format!("initialization task failed: {e}"))?
    }

    /// `_ensure_init`, cold and fast paths.
    ///
    /// A read-only shadow's initialization runs in its own task, whoever
    /// calls: its incremental refresh patches the shared bank on a blocking
    /// thread and then publishes, all under the service lock, so a caller
    /// dropped at an await (a client gone from `/api/agents`) must not
    /// release the lock while that patch still runs, or a second refresh
    /// could plan and patch over it. Writer mode keeps its inline path.
    pub(crate) async fn ensure_init_inner(&self) -> Result<Arc<Ready>, String> {
        if self.config.read_only
            && let Some(me) = self.handle()
        {
            return tokio::spawn(async move { me.init(false).await })
                .await
                .map_err(|e| format!("initialization task failed: {e}"))?;
        }
        self.init(false).await
    }

    async fn init(&self, reprobe: bool) -> Result<Arc<Ready>, String> {
        let mut inner = self.inner.lock().await;
        if reprobe && let Some(storage) = &inner.storage {
            storage.forget_probe();
        }
        self.verify_writer_session(&mut inner).await?;
        #[cfg(test)]
        {
            let gate = self.verify_gate.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.await;
            }
        }
        self.rehydrate_if_bank_changed_hands(&mut inner);
        if !self.config.read_only {
            self.reread_after_commit_unknown(&inner).await?;
        }
        // Probe tuple versions, not embeddings. The service lock coalesces
        // concurrent refreshes: waiters reuse the first published snapshot.
        // Keep the pre-hydration marker so a commit during hydration causes
        // the next request to refresh instead of blessing a mixed snapshot.
        // A changed marker first tries the incremental refresh, which reloads
        // only the stores whose tables changed (`shadow.rs`); anything it
        // cannot do exactly rebuilds every store below, as a cold start does.
        let shadow_marker = if self.config.read_only
            && (reprobe
                || inner.ready.is_none()
                || inner
                    .shadow_probed_at
                    .is_none_or(|at| at.elapsed() >= SHADOW_PROBE_REUSE))
        {
            let storage = self.ensure_storage(&mut inner).await?;
            let marker = storage.shadow_marker().await?;
            inner.shadow_probed_at = Some(Instant::now());
            eprintln!("read-only shadow: resident state probed");
            if inner.shadow.as_ref().map(|s| &s.marker) != Some(&marker) {
                let refreshed = match inner.ready.clone() {
                    Some(ready) if inner.shadow.is_some() => {
                        match self.shadow_refresh(&mut inner, &ready, &marker).await {
                            Ok(refreshed) => refreshed,
                            Err(error) => {
                                eprintln!(
                                    "read-only shadow: incremental refresh failed ({error}); \
                                     rebuilding every store"
                                );
                                false
                            }
                        }
                    }
                    _ => false,
                };
                if !refreshed {
                    inner.ready = None;
                }
            }
            Some(marker)
        } else {
            inner.shadow.as_ref().map(|s| s.marker.clone())
        };
        if let Some(r) = &inner.ready {
            if crate::mutants::active("startup-clock-reloads")
                && r.startup.clock_state().hlc_reseed_pending
            {
                inner.ready = None;
                self.update(|s| s.startup = None);
            } else {
                if r.startup.clock_state().hlc_reseed_pending {
                    r.startup
                        .reseed(r.storage.client())
                        .await
                        .map_err(|error| format!("{error:#}"))?;
                    let startup = r.startup.clone();
                    let published = r.clone();
                    self.update(|s| {
                        s.startup = Some(startup);
                        s.ready = Some(published);
                    });
                }
                return Ok(r.clone());
            }
        }
        self.refuse_while_backing_off(&inner)?;
        // The recorded state describes the resident stores this replaces.
        inner.shadow = None;
        let storage = self.ensure_storage(&mut inner).await?;
        // This build reads the bank, so an earlier COMMIT of unknown outcome
        // needs no second read at the next call.
        crate::txn::take_commit_outcome_unknown();
        crate::migrate_flat_config::require_config_finalized(
            storage.client(),
            &self.data_dir,
            &self.config.memory.band_specs,
        )
        .await?;
        // Read-only: the row versions and meta the next incremental refresh
        // compares against, read before the stores they describe, and the
        // startup metadata taken from that same read of meta (two reads
        // could straddle a commit and record newer meta than was loaded).
        let (metadata, shadow_inputs) = if self.config.read_only {
            match crate::shadow::preread_with_metadata(storage.client()).await {
                Ok((inputs, metadata)) => (metadata, Some(inputs)),
                // Retryable like a failed hydration: recorded as not_ready,
                // with the backoff warmup retries on.
                Err(e) => {
                    let reason =
                        format!("read-only shadow: version and meta pre-read failed: {e:#}");
                    return Err(self.abandon_partial_init(&mut inner, reason));
                }
            }
        } else {
            let metadata = crate::startup::metadata(storage.client())
                .await
                .map_err(|e| format!("startup metadata failed: {e}"))?;
            (metadata, None)
        };
        #[cfg(test)]
        {
            let gate = self.preread_gate.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.await;
            }
        }
        if inner.embedder.is_none() {
            // Built once and kept across failed attempts; a failure here
            // records nothing, as in Python (it is outside the abandon path).
            let dir = self.model_dir.clone();
            let threads = self.ort_threads;
            let config = self.config.embedding.clone();
            let embedder = tokio::task::spawn_blocking(move || {
                Embedder::load_config(&config, dir.as_deref(), threads)
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
            let embedder = Arc::new(embedder);
            inner.embedder = Some(embedder.clone());
            self.update(|s| {
                s.embedder = Some(json!({"backend": "onnx", "device": "cpu", "dtype": null}))
            });
        }
        let embedder = inner.embedder.clone().expect("embedder built above");
        let candidate = async {
            let (bank, startup) = crate::startup::candidate(
                storage.client(),
                &self.config.memory,
                metadata,
                embedder.embedding_dim(),
            )
            .await?;
            let write = crate::episodes::from_startup(&startup)?;
            let mut cortex =
                crate::stores::cortex::hydrate(storage.client(), embedder.embedding_dim()).await?;
            cortex.configure(&self.config.memory.cortex, &startup.metadata);
            let world = crate::stores::world::hydrate(storage.client()).await?;
            let lessons = crate::stores::lessons::hydrate(storage.client()).await?;
            // `_load_counters`: a failed read fails the build, since serving
            // on and autosaving fresh counters would overwrite the real ones.
            let counters = crate::counters::get(storage.client())
                .await
                .map_err(|e| anyhow::anyhow!("counters row read failed: {e}"))?;
            let mut write = write;
            self.load_counters(&mut write, counters.as_ref());
            Ok::<_, anyhow::Error>((bank, startup, write, cortex, world, lessons, shadow_inputs))
        }
        .await;
        match candidate {
            Ok((bank, startup, write, cortex, world, lessons, shadow_inputs)) => {
                inner.failures = 0;
                inner.backoff_s = 0.0;
                inner.retry_at = None;
                self.update(|s| {
                    s.init_refusal = None;
                    s.not_ready = None;
                });
                let shadow = shadow_marker
                    .zip(shadow_inputs)
                    .map(|(marker, inputs)| crate::shadow::ShadowState::new(marker, inputs, &bank));
                let ready = Arc::new(Ready {
                    storage,
                    embedder,
                    bank: Arc::new(std::sync::RwLock::new(bank)),
                    write: Arc::new(tokio::sync::Mutex::new(write)),
                    writes: self.writes.clone(),
                    startup: Arc::new(startup),
                    cortex: Arc::new(crate::stores::cortex::SharedCortex::new(cortex)),
                    world: Arc::new(crate::stores::world::SharedWorld::new(world)),
                    lessons: Arc::new(crate::stores::lessons::SharedLessons::new(lessons)),
                    hlc: self.hlc.clone(),
                    dream: Arc::new(tokio::sync::Mutex::new(Default::default())),
                    dream_run: self.dream_run.clone(),
                });
                inner.ready = Some(ready.clone());
                // Python publishes every loaded store before the late reseed.
                // Failure here keeps them and retries only the clock next time.
                ready
                    .startup
                    .reseed(ready.storage.client())
                    .await
                    .map_err(|error| format!("{error:#}"))?;
                // Published only now, as Python's flag stays pending until
                // the reseed: `ready` never leads the clock.
                let startup = ready.startup.clone();
                let published = ready.clone();
                self.update(|s| {
                    s.startup = Some(startup);
                    s.ready = Some(published);
                });
                inner.shadow = shadow;
                if self.config.read_only {
                    eprintln!("read-only shadow: resident state refreshed");
                }
                Ok(ready)
            }
            Err(e) => {
                if let Some(stale) = e.downcast_ref::<crate::bank::StaleDims>() {
                    let msg = self.stale_dims_message(stale, embedder.embedding_dim());
                    self.update(|s| s.init_refusal = Some(msg.clone()));
                    let mut inner2 = inner;
                    self.update(|s| s.not_ready = None);
                    Self::arm_backoff(&mut inner2);
                    return Err(msg);
                }
                // `hydrate_cms` failures are re-raised as this RuntimeError (service.py:1543).
                Err(self.abandon_partial_init(&mut inner, format!("{e:#}")))
            }
        }
    }

    /// `_abandon_partial_init`: record a retryable failure as `not_ready`
    /// (unless it is the refusal already recorded) and arm the backoff.
    fn abandon_partial_init(&self, inner: &mut Inner, reason: String) -> String {
        let refusal = self.snapshot().init_refusal;
        self.update(|s| {
            s.not_ready = if refusal.as_deref() == Some(reason.as_str()) {
                None
            } else {
                Some(reason.clone())
            }
        });
        Self::arm_backoff(inner);
        reason
    }

    /// The read-only shadow's incremental refresh (`shadow.rs`), installed
    /// as a successor of `ready`: the stores whose tables did not change are
    /// shared with it, the bank is patched in place unless it had to be
    /// rebuilt, and each changed store is replaced. `Ok(false)` asks for the
    /// full rebuild.
    ///
    /// A replaced store's old copy lives on only while the published
    /// snapshot and requests already in flight hold the previous `Ready`, so
    /// the peak is that store's old and new copy, not every store's.
    async fn shadow_refresh(
        &self,
        inner: &mut Inner,
        ready: &Arc<Ready>,
        marker: &crate::shadow::Marker,
    ) -> Result<bool, String> {
        let Some(state) = inner.shadow.as_ref() else {
            return Ok(false);
        };
        let outcome = crate::shadow::refresh(
            ready.storage.client(),
            &self.config.memory,
            ready.embedder.embedding_dim(),
            &self.data_dir,
            state,
            marker,
            &ready.bank,
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
        let mut refresh = match outcome {
            crate::shadow::Outcome::Full(reason) => {
                eprintln!("read-only shadow: rebuilding every store ({reason})");
                return Ok(false);
            }
            crate::shadow::Outcome::Partial(refresh) => *refresh,
        };
        let summary = refresh.summary();
        let old = &ready.startup;
        let startup = if refresh.startup_changed() {
            let (episodes, current_episode) = match refresh.episodes.take() {
                Some((rows, current)) => (Arc::new(rows), current),
                None => (old.episodes.clone(), old.current_episode.clone()),
            };
            // A store that was not reloaded keeps its newest stamp.
            let mut stamps = old.stamps;
            if let Some((_, newest)) = &refresh.cortex {
                stamps.cortex = *newest;
            }
            if let Some((_, newest)) = &refresh.world {
                stamps.world = *newest;
            }
            if let Some((_, newest)) = &refresh.lessons {
                stamps.lessons = *newest;
            }
            let metadata = refresh
                .metadata
                .take()
                .map_or_else(|| old.metadata.clone(), Arc::new);
            // Pending: the clock is reseeded before this state is published.
            Arc::new(StartupState::from_parts(
                episodes,
                current_episode,
                stamps,
                metadata,
            ))
        } else {
            old.clone()
        };
        // The fallible steps (the write state, the bank patch) precede the
        // in-place cortex reconfigure; a failure falls back to the full
        // rebuild, which re-derives every store (the bank patch itself only
        // ever writes the bank's current rows).
        let write = match refresh.counters.take() {
            Some(row) => {
                let mut write =
                    crate::episodes::from_startup(&startup).map_err(|e| format!("{e:#}"))?;
                self.load_counters(&mut write, row.as_ref());
                Arc::new(tokio::sync::Mutex::new(write))
            }
            None => ready.write.clone(),
        };
        let reloaded_cortex = refresh.cortex.take().map(|(mut store, _)| {
            store.configure(&self.config.memory.cortex, &startup.metadata);
            Arc::new(crate::stores::cortex::SharedCortex::new(store))
        });
        let world = match refresh.world.take() {
            Some((store, _)) => Arc::new(crate::stores::world::SharedWorld::new(store)),
            None => ready.world.clone(),
        };
        let lessons = match refresh.lessons.take() {
            Some((store, _)) => Arc::new(crate::stores::lessons::SharedLessons::new(store)),
            None => ready.lessons.clone(),
        };
        let bank = match refresh.bank.take() {
            Some(bank) => Arc::new(std::sync::RwLock::new(bank)),
            None => {
                // The bank's write lock waits for in-flight searches, so it
                // is taken on a blocking thread, not this async worker.
                let delta = refresh.take_bank_delta();
                if !delta.is_empty() {
                    let bank = ready.bank.clone();
                    #[cfg(test)]
                    let gate = self.patch_gate.lock().unwrap().take();
                    tokio::task::spawn_blocking(move || {
                        #[cfg(test)]
                        if let Some((reached, release)) = gate {
                            let _ = reached.send(());
                            let _ = release.blocking_recv();
                        }
                        delta.apply(&bank)
                    })
                    .await
                    .map_err(|e| format!("bank patch failed: {e}"))?;
                }
                ready.bank.clone()
            }
        };
        let cortex = match reloaded_cortex {
            Some(cortex) => cortex,
            None => {
                if refresh.cortex_meta {
                    ready
                        .cortex
                        .write(|c| c.configure(&self.config.memory.cortex, &startup.metadata));
                }
                ready.cortex.clone()
            }
        };
        let fresh = Arc::new(Ready {
            storage: ready.storage.clone(),
            embedder: ready.embedder.clone(),
            bank,
            write,
            writes: self.writes.clone(),
            startup: startup.clone(),
            cortex,
            world,
            lessons,
            hlc: self.hlc.clone(),
            // As a rebuild does: the dream's acknowledgement state is read
            // again when first needed.
            dream: Arc::new(tokio::sync::Mutex::new(Default::default())),
            dream_run: self.dream_run.clone(),
        });
        inner.failures = 0;
        inner.backoff_s = 0.0;
        inner.retry_at = None;
        self.update(|s| {
            s.init_refusal = None;
            s.not_ready = None;
        });
        inner.shadow = Some(refresh.state);
        inner.ready = Some(fresh.clone());
        // A changed startup state is published by the ready path once its
        // clock is reseeded, as a cold start's is: `ready` never leads it.
        if !startup.clock_state().hlc_reseed_pending {
            self.update(|s| {
                s.startup = Some(startup);
                s.ready = Some(fresh);
            });
        }
        eprintln!("read-only shadow: resident state refreshed ({summary})");
        Ok(true)
    }

    /// `_ensure_init`'s first step, `storage.verify_writer_session()`: a
    /// replaced session is published everywhere the old one was (the
    /// service, `/health`'s snapshot and, with the same resident state, the
    /// ready service). Only a lease another writer holds, or an error
    /// Python does not catch there, fails the call.
    async fn verify_writer_session(&self, inner: &mut Inner) -> Result<(), String> {
        let Some(storage) = inner.storage.clone() else {
            return Ok(());
        };
        let Some(fresh) = storage.verify_writer_session().await? else {
            return Ok(());
        };
        let fresh = Arc::new(fresh);
        crate::episodes::writer_session_replaced();
        crate::txn::writer_session_replaced();
        inner.storage = Some(fresh.clone());
        let republished = inner
            .ready
            .take()
            .map(|ready| Arc::new(ready.over(fresh.clone())));
        inner.ready = republished.clone();
        self.update(|s| {
            s.storage = Some(fresh);
            s.bank_identity_error = None;
            // Only a ready service `/health` already sees is republished.
            if s.ready.is_some() {
                s.ready = republished;
            }
        });
        self.bank_identity_wake.notify_one();
        Ok(())
    }

    /// After a writer transaction's COMMIT outcome is unknown
    /// ([`crate::txn::commit_outcome_unknown`]), the bank may hold a write
    /// the resident stores never published: re-read them before serving
    /// again (maintainer decision 2026-11-07, in place of Python's per-call
    /// recovery barriers). In place, under the copy's writer mutex, so a
    /// write already in flight finishes and publishes first, and one waiting
    /// for the mutex lands on the re-read copy: none publishes into stores the
    /// re-read then replaces. The doubt ends only when the stores are
    /// published (a COMMIT failing meanwhile raises its own), so the next
    /// call tries again after a failed re-read rather than serve the stale
    /// copy.
    ///
    /// What a cold start rebuilds from the bank is re-read: the bank, the
    /// cortex, world and lesson stores, the episode log and active session
    /// (`episodes::from_startup`), and the dream's acknowledgement state.
    /// Process-local state a cold start would reset is kept: the counters
    /// row's in-memory values, and each surviving entry's access count where
    /// the resident one is ahead (searches accrue them in memory until an
    /// autosave syncs them; the next autosave now does). A canonical-store
    /// change whose save failed, and that no later save persisted, is
    /// dropped as a restart drops it: its call answered the save error.
    async fn reread_after_commit_unknown(&self, inner: &Inner) -> Result<(), String> {
        if !crate::txn::commit_outcome_unknown() {
            return Ok(());
        }
        let Some(ready) = inner.ready.clone() else {
            // No resident copy: the build that follows reads the bank.
            return Ok(());
        };
        let Ok(mut ws) = tokio::time::timeout(COMMIT_UNKNOWN_WRITER_WAIT, ready.write.lock()).await
        else {
            return Err(
                "a write was still running after a write whose commit outcome is unknown; \
                 the bank is re-read before the next call is served"
                    .into(),
            );
        };
        self.reread_locked(&ready, &mut ws).await
    }

    /// The write lock for a call that chooses from memory and then saves over
    /// what the bank holds. The save it waited behind may have been cut off
    /// after its COMMIT landed and before memory showed it, so memory is then
    /// read from the bank first (#2778, #2730). When that fails nothing is
    /// chosen and nothing changes. What the caller read from memory before
    /// this is out of date by then.
    pub(crate) async fn write_lock<'a>(
        &self,
        ready: &'a Ready,
    ) -> Result<
        tokio::sync::MutexGuard<'a, crate::episodes::WriteState>,
        crate::mcp::dispatch::ToolError,
    > {
        let mut ws = ready.write.lock().await;
        self.reread_locked(ready, &mut ws).await.map_err(|e| {
            eprintln!("call refused, nothing changed: {e}");
            crate::mcp::dispatch::ToolError::refused(
                "earlier_save_unconfirmed",
                Some(
                    "Nothing was changed, because the database has not confirmed an earlier \
                     save and could not be read to see what it holds. Make the same call again: \
                     the daemon first reads what was saved.",
                ),
            )
        })?;
        Ok(ws)
    }

    /// The re-read itself, for a caller that holds the copy's writer mutex
    /// (`ws`), when a COMMIT outcome is unknown; otherwise it does nothing.
    /// A call that took the mutex after its own init ran needs it before it
    /// decides anything from memory: the write it waited behind may have
    /// landed without being published (#2778). It does not hold the service
    /// lock, so until the stores are published a new call's init still sees
    /// the doubt and waits for the mutex. When a later init replaced `ready`,
    /// its session is lost: the re-read then fails and the doubt stays.
    pub(crate) async fn reread_locked(
        &self,
        ready: &Ready,
        ws: &mut crate::episodes::WriteState,
    ) -> Result<(), String> {
        if !crate::txn::commit_outcome_unknown() {
            return Ok(());
        }
        let client = ready.storage.client();
        let Some(recovery) = crate::txn::begin_reread(client)
            .await
            .map_err(|e| format!("settling the writer before re-reading the bank failed: {e}"))?
        else {
            return Ok(());
        };
        eprintln!("a write's COMMIT outcome is unknown: re-reading the bank before serving");
        let dim = ready.embedder.embedding_dim();
        let read = async {
            let metadata = crate::startup::metadata(client)
                .await
                .map_err(|e| anyhow::anyhow!("startup metadata failed: {e}"))?;
            let (bank, startup) =
                crate::startup::candidate(client, &self.config.memory, metadata, dim).await?;
            let mut cortex = crate::stores::cortex::hydrate(client, dim).await?;
            cortex.configure(&self.config.memory.cortex, &startup.metadata);
            let world = crate::stores::world::hydrate(client).await?;
            let lessons = crate::stores::lessons::hydrate(client).await?;
            let episodes = crate::episodes::from_startup(&startup)?;
            #[cfg(test)]
            if self
                .reread_fails
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                anyhow::bail!("injected re-read failure");
            }
            Ok::<_, anyhow::Error>((bank, cortex, world, lessons, episodes))
        }
        .await;
        #[cfg(test)]
        {
            let gate = self.reread_gate.lock().unwrap().take();
            if let Some((reached, release)) = gate {
                let _ = reached.send(());
                let _ = release.await;
            }
        }
        match read {
            Ok((bank, cortex, world, lessons, episodes)) => {
                use std::sync::atomic::Ordering::Relaxed;
                {
                    let mut resident = ready.bank.write().expect("bank lock");
                    let counts: std::collections::HashMap<i64, i64> = resident
                        .entries
                        .iter()
                        .map(|e| (e.id, e.access_count.load(Relaxed)))
                        .collect();
                    for entry in &bank.entries {
                        if let Some(&count) = counts.get(&entry.id)
                            && count > entry.access_count.load(Relaxed)
                        {
                            entry.access_count.store(count, Relaxed);
                        }
                    }
                    *resident = bank;
                }
                self.counters_pending
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                ready.cortex.write(|c| *c = cortex);
                ready.world.write(|w| *w = world);
                ready.lessons.write(|l| *l = lessons);
                ws.log = episodes.log;
                ws.active_session = episodes.active_session;
                ws.entity_kinds = None;
                *ready.dream.lock().await = Default::default();
                recovery.published();
                Ok(())
            }
            Err(e) => Err(format!(
                "re-reading the bank after a write whose commit outcome is unknown failed: {e:#}"
            )),
        }
    }

    /// `_rehydrate_if_bank_changed_hands` (service.py:1381-1438): another
    /// writer held the bank while this process was disconnected, so its
    /// resident stores may predate that writer's changes. Drop them (the
    /// ready service holds the bank, the canonical stores, the episode write
    /// state with the active-session pointer, tombstones, deferred roots and
    /// entity-kind cache, and the dream's acknowledgement tracking) so the
    /// rest of `_ensure_init` hydrates afresh, reset the dream's batch
    /// failures, then lift the storage's refusal. The process clock and the
    /// rest of the dream's process state stay, as in Python. A reconnect
    /// with no other writer flags nothing.
    fn rehydrate_if_bank_changed_hands(&self, inner: &mut Inner) {
        let Some(storage) = inner.storage.clone() else {
            return;
        };
        let Some(reason) = storage.resident_invalidated() else {
            return;
        };
        eprintln!("{reason}: dropping the resident stores and re-reading the bank before serving");
        inner.ready = None;
        self.dream_run.forget_batch_failures();
        self.update(|s| {
            s.startup = None;
            s.ready = None;
        });
        storage.acknowledge_rehydration();
    }

    async fn prepare_compaction<T>(
        &self,
        config: &Config,
        initialize: impl std::future::Future<Output = Result<T, String>>,
    ) -> Result<Option<(T, i64, f64)>, String> {
        if !config.memory.compaction_enabled {
            return Ok(None);
        }
        // Keep the enable flag and retention limits from one snapshot even if
        // a Console patch arrives while initialization yields.
        let ready = initialize.await?;
        Ok(Some((
            ready,
            config.memory.compaction_keep_per_slot,
            config.memory.compaction_min_age_days,
        )))
    }

    /// `compact_superseded` (service.py:5832-5866), on the sweep tick: purge
    /// old superseded and retired versions from the three canonical stores
    /// (per slot the newest `memory.compaction.keep_per_slot` non-live
    /// records stay, the rest go once older than `min_age_days`), then save
    /// each store that changed through its per-slot sync, which deletes the
    /// purged rows. Under the write lock, as every canonical write is, so no
    /// write sees the records shift under it. A failed save is logged and
    /// counted (`persist_errors`); the slots stay dirty for the next save.
    pub(crate) async fn compact_superseded(&self, ready: &Ready, keep: i64, min_age: f64) {
        if crate::mutants::active("compaction-off") {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        // Each store saves when this tick purged from it, or when an earlier
        // save left slots dirty, as the autosave (`save_dirty_canonical`)
        // also retries them: a purge whose save failed would otherwise come
        // back at restart.
        let _write = ready.write.lock().await;
        // The commit-unknown barrier `save_dirty_canonical` honours: the
        // sweep released the service lock after its init, so a write may
        // have lost its COMMIT reply since, leaving resident slots the bank
        // has moved past (an undone legacy restore that committed). No store
        // is compacted or saved while it is: checked here and again before
        // each later store, since a store's save below can lose its own reply,
        // and a store compacted but not saved would show readers a purge the
        // bank never got until the next call's re-read.
        let barrier = crate::txn::commit_outcome_unknown;
        if barrier() {
            return;
        }
        // The history a dream rollback can still restore from is kept;
        // unread, the cortex is left alone this tick rather than purge it.
        let facts = match crate::dream::rollback::replayable_windows(ready).await {
            Ok(replayable) => {
                let unread =
                    crate::dream::service::oldest_unread(ready, &self.runtime_config().dream);
                ready
                    .cortex
                    .write(|s| s.compact(keep, min_age, now, &replayable, unread))
            }
            Err(e) => {
                eprintln!("compaction: cortex skipped, dream runs unread: {e}");
                0
            }
        };
        if (facts > 0 || !ready.cortex.snapshot().dirty_slots.is_empty())
            && let Err(e) = crate::fact_set::save_cortex(self, ready).await
        {
            eprintln!("compaction: cortex save failed: {e:?}");
        }
        let world_facts = if barrier() {
            0
        } else {
            let purged = ready.world.write(|s| s.compact(keep, min_age, now));
            if (purged > 0 || !ready.world.snapshot().dirty_slots.is_empty())
                && let Err(e) = crate::world_tools::save_world(self, ready).await
            {
                eprintln!("compaction: world cortex save failed: {e:?}");
            }
            purged
        };
        let lessons = if barrier() {
            0
        } else {
            let purged = ready.lessons.write(|s| s.compact(keep, min_age, now));
            if (purged > 0 || !ready.lessons.snapshot().dirty_slots.is_empty())
                && let Err(e) = crate::forget_tools::save_lessons(self, ready).await
            {
                eprintln!("compaction: lesson store save failed: {e:?}");
            }
            purged
        };
        let total = facts + world_facts + lessons;
        if total > 0 {
            eprintln!(
                "compaction purged {{'facts': {facts}, 'world_facts': {world_facts}, 'lessons': {lessons}, 'total': {total}}}"
            );
        }
    }

    /// `_load_counters` (service.py:1487-1545) for a bank this daemon reads:
    /// the row's counters merged over the fresh ones. A pre-v57 `weights.pt`
    /// beside a bank with no row is reported (logged once, and `/health`
    /// names the import step) and never read: the Python daemon imports it.
    fn load_counters(
        &self,
        ws: &mut crate::episodes::WriteState,
        row: Option<&crate::counters::Row>,
    ) {
        *self.last_saved.lock().expect("last saved lock") = None;
        let mut carry = crate::counters::Carry::default();
        if row.is_none() {
            // A freshly built CMS's `reset_counters`: the tier counters are
            // process statics, so a re-read of a row-less bank zeroes them.
            crate::read::stats::restore_tier(0, Vec::new());
        }
        if let Some(row) = row {
            let applied = crate::counters::apply(row, std::mem::take(&mut ws.surprise_history));
            ws.interaction_count = applied.interaction_count;
            ws.surprise_history = applied.surprise_history;
            crate::read::stats::restore_tier(applied.tier_queries, applied.tier_hits);
            carry = applied.carry;
        }
        *self.counters_carry.lock().expect("counters carry lock") = carry;
        let pending =
            crate::counters::pending_import(&self.data_dir.join("memory_state"), row.is_some());
        let mut reported = self.counters_import.lock().expect("counters import lock");
        if pending.is_some() && *reported != pending {
            eprintln!("{}", pending.as_deref().unwrap_or_default());
        }
        *reported = pending;
    }

    /// `autosave_if_changed` (service.py:3687-3700) with `_persist_all`'s
    /// storage arm, from the autosave loop and at a clean exit: the counters
    /// row and access counts (`save_counters`), then each canonical store
    /// holding unsaved changes (`save_dirty_canonical`), under the writer
    /// lock. Entries write through at each call, and so do the canonical
    /// stores, except a change whose own save failed (the call answered the
    /// error and kept the value) and the forget cascade's retirements
    /// (`retire_records`), which only this save persists. An idle or
    /// read-only run writes nothing.
    async fn autosave_if_changed(&self) -> Result<(), String> {
        if self.config.read_only {
            return Ok(());
        }
        let mut inner = self.inner.lock().await;
        if inner.ready.is_none() {
            return Ok(());
        }
        // Python's save heals a dead writer session inside its storage call
        // (`PostgresStorage.conn`); here the save verifies it first. A lease
        // another writer holds, or a bank that changed hands (whose stores
        // the re-read drops), leaves nothing this process may save.
        if let Err(e) = self.verify_writer_session(&mut inner).await {
            self.counters_pending
                .store(true, std::sync::atomic::Ordering::SeqCst);
            eprintln!("counters save failed: {e}");
            return Ok(());
        }
        self.rehydrate_if_bank_changed_hands(&mut inner);
        let Some(ready) = inner.ready.clone() else {
            return Ok(());
        };
        let ws = ready.write.lock().await;
        self.save_counters(&ready, &ws).await;
        let saved = self.save_dirty_canonical(&ready).await;
        drop(ws);
        drop(inner);
        saved
    }

    /// `_persist_all`'s counters arm: only when the bank or cortex changed
    /// since the last save, or the last counters write failed. Searches
    /// accrue access counts in memory, so a save synchronizes those counts
    /// along with the counters row. A failed counters write is logged and
    /// retried by the next autosave, as in Python. The caller holds the
    /// writer lock (`ws`).
    async fn save_counters(&self, ready: &Ready, ws: &crate::episodes::WriteState) {
        if crate::mutants::active("counters-save-off") {
            return;
        }
        // A `weights.pt` awaiting the Python import: a fresh row would be
        // newer than the file, and `_load_counters` keeps the newer row and
        // sets the file aside, so writing one here would lose the counters
        // the import exists to recover.
        if self
            .counters_import
            .lock()
            .expect("counters import lock")
            .is_some()
        {
            return;
        }
        let fp = crate::counters::fingerprint(ready);
        let pending = self
            .counters_pending
            .load(std::sync::atomic::Ordering::SeqCst);
        if !pending && *self.last_saved.lock().expect("last saved lock") == Some(fp) {
            return;
        }
        let row = {
            let bands: Vec<String> = self
                .config
                .memory
                .band_specs
                .iter()
                .map(|b| b.name.clone())
                .collect();
            crate::counters::state(
                &self.config.memory.preset,
                &bands,
                ws.interaction_count,
                &ws.surprise_history,
                crate::read::stats::tier_state(),
                &self.counters_carry.lock().expect("counters carry lock"),
            )
        };
        match crate::counters::put(ready.storage.client(), &row).await {
            Ok(()) => self
                .counters_pending
                .store(false, std::sync::atomic::Ordering::SeqCst),
            Err(e) => {
                self.counters_pending
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                eprintln!("counters save failed: {}", crate::storage::error_text(&e));
            }
        }
        // Python's _persist_all also synchronizes lazy retrieval counts.
        // Keep the write lock through both snapshots and writes so a get's
        // durable increment cannot be overwritten by an older snapshot.
        let (ids, counts): (Vec<i64>, Vec<i64>) = ready
            .bank
            .read()
            .expect("bank lock")
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.id,
                    entry
                        .access_count
                        .load(std::sync::atomic::Ordering::Relaxed),
                )
            })
            .unzip();
        if let Err(error) = crate::txn::run(ready.storage.client(), |db| async move {
            db.execute(
                "UPDATE entries e SET access_count = v.ac::integer \
                 FROM (SELECT unnest($1::bigint[]) AS id, unnest($2::bigint[]) AS ac) v \
                 WHERE e.id = v.id AND e.access_count <> v.ac",
                &[&ids, &counts],
            )
            .await
            .map(|_| ())
        })
        .await
        {
            // Retried by the next autosave even when nothing else changed:
            // the fingerprint leaves access counts out, so recording it here
            // would skip the sync until some other write.
            self.counters_pending
                .store(true, std::sync::atomic::Ordering::SeqCst);
            eprintln!("access-count sync failed: {error}");
            return;
        }
        *self.last_saved.lock().expect("last saved lock") = Some(fp);
    }

    /// `_persist_all`'s canonical arms (`_save_cortex`, `_save_world`,
    /// `_save_lessons`): each store with dirty slots (or, for the cortex, an
    /// unsaved supersession log or dream cursor) saves through its per-slot
    /// sync. A failed save is logged and counted (`persist_errors`) by the
    /// save itself and leaves its slots dirty, so the next autosave retries
    /// it, as Python's unrecorded fingerprint does; the other stores still
    /// save. Nothing dirty writes nothing. The caller holds the writer lock.
    ///
    /// Nothing is flushed while a COMMIT outcome is unknown
    /// ([`crate::txn::commit_outcome_unknown`]): the bank may then hold a
    /// write the resident stores do not (a legacy restore whose transaction
    /// committed with its reply lost is undone in memory, its slot still
    /// dirty when it was before), so a flush could write stale slots over
    /// it. The next call's re-read (`reread_after_commit_unknown`) replaces
    /// the stores and their dirty marks first, dropping what a restart
    /// would drop. Checked before each store, since a save earlier in the
    /// same tick can lose its own COMMIT reply.
    async fn save_dirty_canonical(&self, ready: &Ready) -> Result<(), String> {
        let barrier = crate::txn::commit_outcome_unknown;
        let mut failed = Vec::new();
        let cortex = {
            let snap = ready.cortex.snapshot();
            !snap.dirty_slots.is_empty() || snap.meta_dirty
        };
        if cortex && !barrier() && crate::fact_set::save_cortex(self, ready).await.is_err() {
            failed.push("cortex");
        }
        if !ready.world.snapshot().dirty_slots.is_empty()
            && !barrier()
            && crate::world_tools::save_world(self, ready).await.is_err()
        {
            failed.push("world cortex");
        }
        if !ready.lessons.snapshot().dirty_slots.is_empty()
            && !barrier()
            && crate::forget_tools::save_lessons(self, ready)
                .await
                .is_err()
        {
            failed.push("lesson store");
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "{} save failed; its changes stay unsaved until the next autosave",
                failed.join(", ")
            ))
        }
    }

    /// `_refuse_on_stale_hydrated_dims`'s message.
    fn stale_dims_message(&self, s: &crate::bank::StaleDims, dim: usize) -> String {
        stale_dims_text(s, &self.data_dir, &self.config.embedding.model_name, dim)
    }

    /// `MemoryService.warmup`: retry only a retryable failure whose window
    /// is still below the cap; anything else waits for the next caller.
    pub async fn warmup(&self, mut stop: tokio::sync::watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                return;
            }
            match self.ensure_init_inner().await {
                Ok(ready) => {
                    // `_last_saved_fingerprint` right after init (service.py
                    // 6359-6361): an idle start never writes the counters.
                    *self.last_saved.lock().expect("last saved lock") =
                        Some(crate::counters::fingerprint(&ready));
                    crate::read::search_route::warmup_probe(self, &ready).await;
                    return;
                }
                Err(e) => {
                    if *stop.borrow() {
                        return;
                    }
                    eprintln!("warmup init failed: {e}");
                    let (wait, backoff) = {
                        let inner = self.inner.lock().await;
                        let wait = inner
                            .retry_at
                            .map(|at| at.saturating_duration_since(Instant::now()))
                            .unwrap_or_default();
                        (wait, inner.backoff_s)
                    };
                    if self.snapshot().not_ready.is_none()
                        || wait.is_zero()
                        || backoff >= RETRY_MAX_S
                    {
                        return;
                    }
                    tokio::select! {
                        _ = stop.changed() => return,
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
    }
}

impl crate::background::Duties for Service {
    fn sweep(&self, stop: tokio::sync::watch::Receiver<bool>) -> crate::background::Duty<'_> {
        Box::pin(async move {
            if self.config.read_only {
                return Ok(());
            }
            let config = self.runtime_config();
            if let Some((ready, keep, min_age)) = self
                .prepare_compaction(&config, self.ensure_init_inner())
                .await?
            {
                self.compact_superseded(&ready, keep, min_age).await;
            }
            // The prunes' statements run through `txn` like every other
            // writer statement, so once the service is initialized `inner`
            // is released first: holding it would make every tool call's
            // init wait out a large first prune. Before that, initialization
            // still reads the same session outside `txn`, so it keeps waiting.
            let inner = self.inner.lock().await;
            let Some(storage) = inner.storage.clone() else {
                return Ok(());
            };
            let init_fence = inner.ready.is_none().then_some(inner);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_secs_f64();
            let runs =
                crate::maintenance::prune_runs(storage.client(), config.dream.runs_keep, now)
                    .await?;
            let retrieval = crate::maintenance::prune_retrieval(
                storage.client(),
                now - config.memory.retrieval_retention_days * 86400.0,
            )
            .await?;
            drop((init_fence, storage));
            if runs > 0 || retrieval > 0 {
                eprintln!("sweep maintenance: runs_pruned={runs} retrieval_pruned={retrieval}");
            }
            // `run_sweep_once` (`memory/dream.py:2398-2547`): the steps after
            // the reapers run only while dreaming is enabled: the analyzer
            // and deep ticks, the merge judge, `dream_status`, the stall tick
            // and the automatic dream (`dream/ticks.rs`), including all
            // review-queue judges.
            if !config.dream.enabled {
                return Ok(());
            }
            let ready = self.ensure_init_inner().await?;
            crate::dream::ticks::sweep(self, &ready, &stop).await
        })
    }
    /// `autosave_if_changed` (service.py:3687-3700), from the autosave loop
    /// and at a clean exit (`mcp_server._flush_on_exit`): only what changed
    /// since the last save, so an idle or read-only run writes nothing.
    fn autosave(&self) -> crate::background::Duty<'_> {
        Box::pin(self.autosave_if_changed())
    }

    fn warmup(&self, stop: tokio::sync::watch::Receiver<bool>) -> crate::background::Duty<'_> {
        Box::pin(async {
            Service::warmup(self, stop).await;
            if let Some(board) = self.board() {
                board.drain_lease_grants().await;
            }
            Ok(())
        })
    }

    fn reap(&self, idle_seconds: f64) -> crate::background::Duty<'_> {
        Box::pin(async move {
            if self.config.read_only {
                return Ok(());
            }
            self.ensure_init_inner().await?;
            // All session mutation is serialized with service operations.
            let _service_lock = self.inner.lock().await;
            // The ready service current under the lock: a rehydrate between
            // the two locks replaced the one init returned.
            let Some(ready) = _service_lock.ready.clone() else {
                return Ok(());
            };
            let mut write = ready.write.lock().await;
            let sessions = &mut write.log;
            let entries: Vec<_> = ready
                .bank
                .read()
                .unwrap()
                .entries
                .iter()
                .filter_map(|e| {
                    e.episode_id
                        .as_ref()
                        .map(|id| (id.clone(), e.ts, e.source.clone()))
                })
                .collect();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_secs_f64();
            let result = sessions.reap_with_settings(
                idle_seconds,
                now,
                &entries,
                || {
                    let resume = crate::background::seconds(
                        std::env::var("PSEUDOLIFE_SESSION_RESUME_SECONDS").ok().as_deref(),
                        21600.0,
                    )?;
                    let handles = crate::background::seconds(
                        std::env::var("PSEUDOLIFE_HANDLE_RESUME_SECONDS").ok().as_deref(),
                        2592000.0,
                    ).unwrap_or_else(|_| {
                        eprintln!("PSEUDOLIFE_HANDLE_RESUME_SECONDS is not a number; using the 30-day default");
                        2592000.0
                    });
                    Ok((resume, handles))
                },
                || {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|t| t.as_secs_f64())
                        .unwrap_or(now)
                },
            );
            // Python titles nonempty roots before persisting their close, even
            // when a malformed resume setting later aborts the sweep. Reuse
            // explicit close's band-order ties and resident/durable stamps.
            let band_order: Vec<String> = self
                .config
                .memory
                .band_specs
                .iter()
                .map(|b| b.name.clone())
                .collect();
            let counts = crate::session_close::entry_counts(&ready);
            for (_, id, _) in &result.ended_sessions {
                let Some(root) = write.log.index(id) else {
                    continue;
                };
                let subtree: std::collections::HashSet<String> = (0..write.log.episodes.len())
                    .filter(|&i| write.log.descends_from(i, id))
                    .map(|i| write.log.episodes[i].id.clone())
                    .chain(std::iter::once(id.clone()))
                    .collect();
                if subtree
                    .iter()
                    .any(|id| counts.get(id).is_some_and(|&n| n > 0))
                {
                    crate::session_close::auto_title(
                        &ready,
                        &mut write,
                        root,
                        &subtree,
                        &band_order,
                    )
                    .await;
                }
            }
            write
                .log
                .persist_reap(ready.storage.client(), &result)
                .await;
            drop(write);
            drop(_service_lock);
            if let Some(error) = result.failure {
                return Err(error);
            }
            if result.fire_dream {
                self.fire_session_dream();
            }
            if !result.session_keys.is_empty() || result.swept > 0 {
                eprintln!("session reaper: idle sessions closed or swept");
            }
            Ok(())
        })
    }
}

/// The stale-dimensions refusal: the cause, the wrong-bank fix, and the
/// setting that serves a bank whose rows share one dimension (the ONNX
/// directory override replaces it when set). No native step re-embeds a
/// mixed bank (#1938).
fn stale_dims_text(
    s: &crate::bank::StaleDims,
    data_dir: &Path,
    model_name: &str,
    dim: usize,
) -> String {
    let dims: Vec<String> = s.dims.iter().map(|d| d.to_string()).collect();
    format!(
        "Refusing to serve: {} hydrated row(s) in the bank at {} are embedded at {} dims, but the live \
         embedder ({}) produces {}-d vectors, so every search and store would fail. If this daemon \
         was started against the wrong bank, stop it and point the client at the intended daemon. \
         Otherwise, if every row in the bank is at one dimension, set embedding.model_name to the \
         model that produced them (its ONNX artifact must be in the local model or Hub cache; \
         PSEUDOLIFE_DAEMON_ONNX_DIR, when set, overrides that setting) and restart the daemon; this \
         release has no step that re-embeds them (#1938).",
        s.count,
        data_dir.display(),
        dims.join(", "),
        model_name,
        dim,
    )
}

#[cfg(test)]
#[path = "service_shadow_tests.rs"]
pub(crate) mod shadow_refresh_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stale_dims_refusal_names_the_model_setting_not_a_python_migration() {
        let stale = crate::bank::StaleDims {
            count: 3,
            dims: vec![384],
        };
        let message = stale_dims_text(
            &stale,
            Path::new("/bank"),
            "Qwen/Qwen3-Embedding-0.6B",
            1024,
        );
        assert_eq!(
            message,
            "Refusing to serve: 3 hydrated row(s) in the bank at /bank are embedded at 384 dims, \
             but the live embedder (Qwen/Qwen3-Embedding-0.6B) produces 1024-d vectors, so every \
             search and store would fail. If this daemon was started against the wrong bank, stop \
             it and point the client at the intended daemon. Otherwise, if every row in the bank is \
             at one dimension, set embedding.model_name to the model that produced them (its ONNX \
             artifact must be in the local model or Hub cache; PSEUDOLIFE_DAEMON_ONNX_DIR, when set, \
             overrides that setting) and restart the daemon; this release has no step that \
             re-embeds them (#1938)."
        );
        for gone in [
            "python",
            ".py",
            "pseudolife-mcp[lite]",
            "file-mode",
            "torch",
        ] {
            assert!(!message.contains(gone), "{gone}: {message}");
        }
    }

    /// Another process holds the bank until the warmup gives up, which it
    /// does once a failed try arms the longest wait. After that wait the
    /// session reaper brings the bank up with nobody calling. The waits are
    /// not sat out: the first four tries are counted as failed, and the last
    /// wait is set to end at once.
    #[tokio::test]
    #[ignore = "run by startup_ci.py with PostgreSQL and the offline embedder"]
    async fn the_reaper_brings_the_bank_up_once_its_lease_is_free() {
        let dsn = identity_test_dsn();
        let model =
            PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
        let mut config = Config::default();
        config.embedding.model_name = "pseudolife-test/reaper-fixture".into();
        let service = Arc::new(Service::new(
            config,
            DaemonEnv::from_env(&|_| None).unwrap(),
            model.parent().unwrap().to_owned(),
            dsn.clone(),
            false,
        ));
        let embedder = Embedder::load_config(&service.config.embedding, Some(&model), 1).unwrap();
        service.use_embedder(Arc::new(embedder)).await;
        let config = crate::storage::parse_dsn(&dsn).unwrap();
        let (holder, _task) = crate::storage::connect(&config, Duration::from_secs(10))
            .await
            .unwrap();
        let lease = "hashtextextended('pseudolife-bank-writer', 0)";
        let lock = |call: &str| format!("SELECT {call}({lease})");
        holder
            .batch_execute(&lock("pg_advisory_lock"))
            .await
            .unwrap();

        service.inner.lock().await.failures = 4;
        let (_stop, stopped) = tokio::sync::watch::channel(false);
        tokio::time::timeout(Duration::from_secs(20), service.warmup(stopped))
            .await
            .expect("the warmup gives up while the bank is held");
        let refusal = service.snapshot().not_ready.unwrap();
        assert!(
            refusal.contains("another process holds the writer lease"),
            "{refusal}"
        );
        assert_eq!(service.inner.lock().await.backoff_s, RETRY_MAX_S);

        let background = crate::background::Background::default();
        assert!(background.start_session_reaper(service.clone(), 0.01, 3600.0));
        holder
            .batch_execute(&lock("pg_advisory_unlock"))
            .await
            .unwrap();
        assert!(service.snapshot().ready.is_none());
        service.inner.lock().await.retry_at = Some(Instant::now());
        let ready = async {
            while service.snapshot().ready.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), ready)
            .await
            .expect("the reaper brings the bank up");
        background.shutdown(service.as_ref()).await;
    }

    /// An access-count sync the bank refuses is retried by the next
    /// autosave even when nothing else changed: the fingerprint leaves
    /// access counts out, so recording it after the failure skipped the
    /// retry until some other write.
    #[tokio::test]
    #[ignore = "run by startup_ci.py with PostgreSQL and the offline embedder"]
    async fn a_refused_access_count_sync_is_retried_by_the_next_autosave() {
        use crate::mcp::dispatch::{CallIdentity, ToolCall, registry};

        let dsn = identity_test_dsn();
        let model =
            PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
        let mut config = Config::default();
        config.embedding.model_name = "pseudolife-test/access-count-fixture".into();
        let service = Arc::new(Service::new(
            config,
            DaemonEnv::from_env(&|_| None).unwrap(),
            model.parent().unwrap().to_owned(),
            dsn.clone(),
            false,
        ));
        service.inner.lock().await.embedder = Some(Arc::new(
            Embedder::load_config(&service.config.embedding, Some(&model), 1).unwrap(),
        ));
        let principals = Arc::new(crate::auth::PrincipalStore::new());
        let board = Arc::new(crate::board::Board::new(
            service.config.coordination.clone(),
            dsn.clone(),
            service.clone(),
            principals.clone(),
        ));
        service.install(&board);
        let app = crate::http::App::new(
            service.clone(),
            crate::auth::EnvTokens::from_lookup(&|_| None),
            principals,
            None,
            board,
        );
        let ident = CallIdentity {
            principal: "default".into(),
            writer: "fixture".into(),
            header_session: None,
            transport_session: None,
            headers: Default::default(),
        };
        let text = "The access count fixture remembers one entry.";
        for (tool, args) in [
            ("memory_store", json!({"text": text})),
            ("memory_search", json!({"query": text, "top_k": 5})),
        ] {
            registry()[tool](
                &app,
                ToolCall {
                    args: args.as_object().unwrap(),
                    ident: &ident,
                },
            )
            .await
            .unwrap();
        }
        let ready = service.ensure_init().await.unwrap();
        let resident = ready
            .bank
            .read()
            .unwrap()
            .entries
            .iter()
            .find(|e| e.text == text)
            .map(|e| {
                (
                    e.id,
                    e.access_count.load(std::sync::atomic::Ordering::Relaxed),
                )
            })
            .unwrap();
        assert!(resident.1 > 0, "the search accrued no access count");
        let mut side = crate::board::db::Conn::new(dsn);
        let side = side.client().await.unwrap();
        side.batch_execute(
            "CREATE FUNCTION refuse_access_counts() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN RAISE EXCEPTION 'fixture refuses access counts'; END $$;
            CREATE TRIGGER refuse_access_counts BEFORE UPDATE OF access_count ON public.entries
            FOR EACH ROW EXECUTE FUNCTION refuse_access_counts()",
        )
        .await
        .unwrap();
        service.autosave_if_changed().await.unwrap();
        side.batch_execute("DROP TRIGGER refuse_access_counts ON public.entries")
            .await
            .unwrap();
        // Nothing changed since: only the refused sync is left to save.
        service.autosave_if_changed().await.unwrap();
        let stored: i32 = side
            .query_one(
                "SELECT access_count FROM public.entries WHERE id = $1",
                &[&resident.0],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(
            i64::from(stored),
            resident.1,
            "the refused access-count sync was never retried"
        );
    }

    /// Issue #1515 end to end: the project the session-start hook sends
    /// reaches the briefing and picks that project's lessons, over newer
    /// ones from another project; without it the newest lessons show. Each
    /// project's lessons carry the fixture embedder's own vector for its
    /// name, and the floor sits midway between the two names' similarity
    /// and an exact fit, so only the named project's lessons fit it.
    #[tokio::test]
    #[ignore = "run by startup_ci.py with PostgreSQL and the offline embedder"]
    async fn the_hook_route_chooses_the_sent_projects_lessons() {
        let dsn = identity_test_dsn();
        let model =
            PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
        let mut config = Config::default();
        config.embedding.model_name = "pseudolife-test/briefing-fit-fixture".into();
        // The default query prefix is unknown words to the fixture, which
        // would swamp the names' own tokens and embed them alike.
        config.embedding.query_prefix = String::new();
        let embedder = Arc::new(Embedder::load_config(&config.embedding, Some(&model), 1).unwrap());
        // Names of fixture-vocabulary words with opposite token parities, so
        // the fixture embeds them in different directions.
        let (alpha, beta) = ("memory cache", "cursor query");
        let later = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let alpha_vec: Arc<[f32]> = embedder.embed_query_before(alpha, later).unwrap().into();
        let beta_vec: Arc<[f32]> = embedder.embed_query_before(beta, later).unwrap().into();
        let similarity: f64 = alpha_vec
            .iter()
            .zip(beta_vec.iter())
            .map(|(a, b)| f64::from(*a) * f64::from(*b))
            .sum();
        assert!(
            similarity < 0.9,
            "the fixture names embed alike: {similarity}"
        );
        config.memory.lessons_briefing_min_score = (1.0 + similarity) / 2.0;
        let service = Arc::new(Service::new(
            config,
            DaemonEnv::from_env(&|_| None).unwrap(),
            model.parent().unwrap().to_owned(),
            dsn.clone(),
            false,
        ));
        service.inner.lock().await.embedder = Some(embedder);
        let principals = Arc::new(crate::auth::PrincipalStore::new());
        let board = Arc::new(crate::board::Board::new(
            service.config.coordination.clone(),
            dsn.clone(),
            service.clone(),
            principals.clone(),
        ));
        service.install(&board);
        let app = Arc::new(crate::http::App::new(
            service.clone(),
            crate::auth::EnvTokens {
                single: Some("fixture-token".into()),
                map: vec![],
            },
            principals,
            None,
            board,
        ));
        let ready = service.ensure_init().await.unwrap();
        // Two older alpha lessons, three newer beta ones: recency alone
        // shows only beta's.
        let now = crate::episodes::now();
        let lessons = [
            ("alpha-one", "alpha lesson one", &alpha_vec, now - 1000.0),
            ("alpha-two", "alpha lesson two", &alpha_vec, now - 900.0),
            ("beta-one", "beta lesson one", &beta_vec, now - 500.0),
            ("beta-two", "beta lesson two", &beta_vec, now - 400.0),
            ("beta-three", "beta lesson three", &beta_vec, now - 300.0),
        ];
        ready.lessons.write(|store| {
            for (task, value, vector, at) in &lessons {
                let write = crate::stores::lessons::LessonWrite {
                    about: None,
                    outcome: "success",
                    polarity: "+",
                    confidence: 0.6,
                    origin: Some("agent"),
                    provenance: &[],
                    support: &[],
                    now: *at,
                    hlc: Some((*at as i64 * 1000, 0)),
                    valid_time: None,
                    writer_id: None,
                    session_id: None,
                };
                store.write_fact(task, "approach", value, Some(Arc::clone(vector)), &write);
            }
        });
        let shown = |body: &str| -> Vec<&'static str> {
            lessons
                .iter()
                .map(|(_, value, _, _)| *value)
                .filter(|value| body.contains(&format!("- prefer: {value}")))
                .collect()
        };
        let hook = |query: &'static str| {
            let app = app.clone();
            async move {
                let response = crate::http::handle(
                    axum::extract::State(app),
                    crate::http::tests::authed_request(
                        "GET",
                        &format!("/api/hook/session-start{query}"),
                        None,
                    ),
                )
                .await;
                assert_eq!(response.status().as_u16(), 200);
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                String::from_utf8(body.to_vec()).unwrap()
            }
        };
        let body = hook("?project=memory%20cache").await;
        assert_eq!(
            shown(&body),
            ["alpha lesson one", "alpha lesson two"],
            "{body}"
        );
        let body = hook("?project=cursor%20query").await;
        assert_eq!(
            shown(&body),
            ["beta lesson one", "beta lesson two", "beta lesson three"],
            "{body}"
        );
        // No project, or one that is a path: the newest lessons, by recency.
        for query in ["", "?project=", "?project=%2Fhome%2Fmemory%20cache"] {
            let body = hook(query).await;
            assert_eq!(
                shown(&body),
                ["beta lesson one", "beta lesson two", "beta lesson three"],
                "{query}: {body}"
            );
        }
    }

    /// The bank the briefing-fit tests share: a disposable bank and the
    /// offline fixture embedder through a whole Service, two project names
    /// that embed apart ("memory cache" and "cursor query"), the floor
    /// between them, and a unit vector orthogonal to both names, so no
    /// lesson reaches the floor by its text.
    struct FitBank {
        dsn: String,
        service: Arc<Service>,
        app: Arc<crate::http::App>,
        ready: Arc<Ready>,
        alpha_vec: Vec<f32>,
        floor: f64,
        unrelated: Arc<[f32]>,
    }

    async fn fit_bank(tune: impl FnOnce(&mut Config)) -> FitBank {
        let dsn = identity_test_dsn();
        let model =
            PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
        let mut config = Config::default();
        config.embedding.model_name = "pseudolife-test/briefing-fit-fixture".into();
        // The default query prefix is unknown words to the fixture, which
        // would swamp the names' own tokens and embed them alike.
        config.embedding.query_prefix = String::new();
        let embedder = Arc::new(Embedder::load_config(&config.embedding, Some(&model), 1).unwrap());
        let (alpha, beta) = ("memory cache", "cursor query");
        let later = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let alpha_vec = embedder.embed_query_before(alpha, later).unwrap();
        let beta_vec = embedder.embed_query_before(beta, later).unwrap();
        let dot = |a: &[f32], b: &[f32]| -> f64 {
            a.iter()
                .zip(b)
                .map(|(x, y)| f64::from(*x) * f64::from(*y))
                .sum()
        };
        let similarity = dot(&alpha_vec, &beta_vec);
        assert!(
            similarity < 0.9,
            "the fixture names embed alike: {similarity}"
        );
        config.memory.lessons_briefing_min_score = (1.0 + similarity) / 2.0;
        let floor = config.memory.lessons_briefing_min_score;
        // Every lesson's vector is orthogonal to both names (Gram-Schmidt
        // from a basis vector), so no lesson reaches the floor by its text.
        let unit = |v: Vec<f64>| -> Vec<f64> {
            let n = v.iter().map(|x| x * x).sum::<f64>().sqrt();
            v.into_iter().map(|x| x / n).collect()
        };
        let a: Vec<f64> = unit(alpha_vec.iter().map(|x| f64::from(*x)).collect());
        let b0: Vec<f64> = beta_vec.iter().map(|x| f64::from(*x)).collect();
        let ab: f64 = a.iter().zip(&b0).map(|(x, y)| x * y).sum();
        let b = unit(b0.iter().zip(&a).map(|(y, x)| y - ab * x).collect());
        let unrelated: Arc<[f32]> = (0..a.len())
            .find_map(|k| {
                let mut e = vec![0.0f64; a.len()];
                e[k] = 1.0;
                let (ea, eb) = (a[k], b[k]);
                let v: Vec<f64> = e
                    .iter()
                    .zip(a.iter().zip(&b))
                    .map(|(e, (x, y))| e - ea * x - eb * y)
                    .collect();
                let n = v.iter().map(|x| x * x).sum::<f64>().sqrt();
                (n > 0.5).then(|| v.into_iter().map(|x| (x / n) as f32).collect())
            })
            .expect("a basis vector off both names");
        for name in [&alpha_vec, &beta_vec] {
            let score = dot(name, &unrelated);
            assert!(score.abs() < 1e-3 && score < floor, "{score}");
        }
        tune(&mut config);
        let service = Arc::new(Service::new(
            config,
            DaemonEnv::from_env(&|_| None).unwrap(),
            model.parent().unwrap().to_owned(),
            dsn.clone(),
            false,
        ));
        service.inner.lock().await.embedder = Some(embedder);
        let principals = Arc::new(crate::auth::PrincipalStore::new());
        let board = Arc::new(crate::board::Board::new(
            service.config.coordination.clone(),
            dsn.clone(),
            service.clone(),
            principals.clone(),
        ));
        service.install(&board);
        let app = Arc::new(crate::http::App::new(
            service.clone(),
            crate::auth::EnvTokens {
                single: Some("fixture-token".into()),
                map: vec![],
            },
            principals,
            None,
            board,
        ));
        let ready = service.ensure_init().await.unwrap();
        FitBank {
            dsn,
            service,
            app,
            ready,
            alpha_vec,
            floor,
            unrelated,
        }
    }

    /// The SessionStart hook's reply body for `query`.
    async fn session_start(app: &Arc<crate::http::App>, query: &str) -> String {
        let response = crate::http::handle(
            axum::extract::State(app.clone()),
            crate::http::tests::authed_request(
                "GET",
                &format!("/api/hook/session-start{query}"),
                None,
            ),
        )
        .await;
        assert_eq!(response.status().as_u16(), 200);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    }

    /// Issue #2269 end to end: a lesson whose `episode:` provenance reaches
    /// a session the hook recorded with a project is shown in that
    /// project's later sessions even though its text fits neither project
    /// name, and never in the other project's. Near misses: a lesson with no
    /// provenance, a lesson from a session that recorded no project, and an
    /// older client that sends no project (nothing is recorded for it, and
    /// its briefing ranks by recency as before). Another project's lesson
    /// that fits this project's name is still shown by its score (the
    /// conductor's ruling B1, not B2).
    #[tokio::test]
    #[ignore = "run by startup_ci.py with PostgreSQL and the offline embedder"]
    async fn lessons_follow_the_project_their_session_recorded() {
        let FitBank {
            dsn,
            app,
            ready,
            alpha_vec,
            unrelated,
            ..
        } = fit_bank(|_| {}).await;
        let hook = |query: String| {
            let app = app.clone();
            async move { session_start(&app, &query).await }
        };
        // The sessions the lessons were learned in: one per project, and
        // one whose client sent no project.
        hook("?session_id=learn-alpha&source=startup&project=memory%20cache".into()).await;
        hook("?session_id=learn-beta&source=startup&project=cursor%20query".into()).await;
        hook("?session_id=learn-none&source=startup".into()).await;
        let root = |key: &'static str| {
            let ready = ready.clone();
            async move {
                let roots = crate::session_register::registered_roots(&ready, key).await;
                format!("episode:{}", roots.first().expect("a registered root"))
            }
        };
        let (alpha_root, beta_root, none_root) = (
            root("learn-alpha").await,
            root("learn-beta").await,
            root("learn-none").await,
        );
        // Oldest first: alpha's, then beta's, then the near misses, newest,
        // so a recency order shows the near misses first.
        let now = crate::episodes::now();
        let lessons: [(&str, &str, Vec<String>, f64); 7] = [
            (
                "beta-names-alpha",
                "beta lesson naming alpha",
                vec![beta_root.clone()],
                now - 1100.0,
            ),
            (
                "alpha-one",
                "alpha lesson one",
                vec![alpha_root.clone()],
                now - 1000.0,
            ),
            (
                "alpha-two",
                "alpha lesson two",
                vec![alpha_root],
                now - 900.0,
            ),
            (
                "beta-one",
                "beta lesson one",
                vec![beta_root.clone()],
                now - 800.0,
            ),
            ("beta-two", "beta lesson two", vec![beta_root], now - 700.0),
            ("unattributed", "no provenance lesson", vec![], now - 200.0),
            (
                "no-project",
                "no project session lesson",
                vec![none_root],
                now - 100.0,
            ),
        ];
        let alpha_unit: Arc<[f32]> = alpha_vec.clone().into();
        ready.lessons.write(|store| {
            for (task, value, provenance, at) in &lessons {
                // Only the B1 case's text fits a project name (alpha's).
                let vector = if *task == "beta-names-alpha" {
                    Arc::clone(&alpha_unit)
                } else {
                    Arc::clone(&unrelated)
                };
                let write = crate::stores::lessons::LessonWrite {
                    about: None,
                    outcome: "success",
                    polarity: "+",
                    confidence: 0.6,
                    origin: Some("agent"),
                    provenance,
                    support: &[],
                    now: *at,
                    hlc: Some((*at as i64 * 1000, 0)),
                    valid_time: None,
                    writer_id: None,
                    session_id: None,
                };
                store.write_fact(task, "approach", value, Some(vector), &write);
            }
        });
        let shown = |body: &str| -> Vec<&'static str> {
            lessons
                .iter()
                .map(|(_, value, _, _)| *value)
                .filter(|value| body.contains(&format!("- prefer: {value}")))
                .collect()
        };
        // A later session of each project sees its own lessons, whatever
        // their text, and not the other project's or the near misses.
        let body =
            hook("?session_id=later-alpha&source=startup&project=memory%20cache".into()).await;
        assert_eq!(
            shown(&body),
            [
                "beta lesson naming alpha",
                "alpha lesson one",
                "alpha lesson two"
            ],
            "{body}"
        );
        // The name's case does not split a project. (The name is embedded
        // as sent, and the fixture embedder tells the cases apart, so only
        // the own lessons are pinned here.)
        let body =
            hook("?session_id=later-alpha-cased&source=startup&project=Memory%20Cache".into())
                .await;
        let cased = shown(&body);
        assert!(
            cased.contains(&"alpha lesson one")
                && cased.contains(&"alpha lesson two")
                && !cased.contains(&"beta lesson one")
                && !cased.contains(&"beta lesson two"),
            "{body}"
        );
        let body =
            hook("?session_id=later-beta&source=startup&project=cursor%20query".into()).await;
        assert_eq!(
            shown(&body),
            [
                "beta lesson naming alpha",
                "beta lesson one",
                "beta lesson two"
            ],
            "{body}"
        );
        // An older client sends no project: the newest lessons, as before.
        let body = hook("?session_id=older-client&source=startup".into()).await;
        assert_eq!(
            shown(&body),
            [
                "beta lesson two",
                "no provenance lesson",
                "no project session lesson"
            ],
            "{body}"
        );
        // A registration again under the same key keeps the first name a
        // session recorded (another name, or none, changes nothing), and
        // fills it in for a session that recorded none before.
        hook("?session_id=learn-alpha&source=resume&project=cursor%20query".into()).await;
        hook("?session_id=learn-alpha&source=resume".into()).await;
        hook("?session_id=learn-none&source=resume&project=cursor%20query".into()).await;
        // What was recorded: the case-folded name for a session that sent
        // one, nothing for one that never did.
        let mut side = crate::board::db::Conn::new(dsn.clone());
        let side = side.client().await.unwrap();
        for (key, want) in [
            ("learn-alpha", Some("memory cache")),
            ("learn-beta", Some("cursor query")),
            ("later-alpha", Some("memory cache")),
            ("later-alpha-cased", Some("memory cache")),
            ("learn-none", Some("cursor query")),
            ("older-client", None),
        ] {
            let got: Option<String> = side
                .query_one(
                    "SELECT project FROM client_sessions WHERE session_key = $1",
                    &[&key],
                )
                .await
                .unwrap()
                .get(0);
            assert_eq!(got.as_deref(), want, "{key}");
        }
    }

    /// A chat-completions stand-in on loopback that answers every request
    /// with `content` as its one choice's message; returns its base URL.
    pub(super) fn serve_completions(content: String) -> String {
        use std::io::{Read, Write};
        let body = json!({"choices": [{"message": {"content": content}}]}).to_string();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { return };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .map_or(0, |v| v.trim().parse().unwrap_or(0));
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(reply.as_bytes());
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    /// Issue #2269 through the dream: lessons synthesized from three
    /// batches of outcomes that all name alpha's session, except that in
    /// two of them one outcome names no episode (NULL) or an empty one.
    /// Only the batch whose every outcome came from alpha is alpha's own
    /// in its later briefing; the others have an outcome of unknown project
    /// and, below the floor, are not shown. No lesson's text reaches the
    /// floor, which the test checks first.
    #[tokio::test]
    #[ignore = "run by startup_ci.py with PostgreSQL and the offline embedder"]
    async fn a_dream_batch_with_an_outcome_of_unknown_project_is_not_the_projects_own() {
        // Each batch is its own lesson, never folded into an earlier one.
        let bank = fit_bank(|c| c.memory.lessons_synthesis_dedup_min_similarity = 0.0).await;
        session_start(
            &bank.app,
            "?session_id=learn-alpha&source=startup&project=memory%20cache",
        )
        .await;
        let root = crate::session_register::registered_roots(&bank.ready, "learn-alpha")
            .await
            .first()
            .cloned()
            .expect("a registered root");
        let mut side = crate::board::db::Conn::new(bank.dsn.clone());
        let side = side.client().await.unwrap();
        // (lesson task, lesson text, the episode each outcome names)
        let batches: [(&str, &str, [Option<&str>; 2]); 3] = [
            (
                "whole-batch",
                "whole batch lesson",
                [Some(root.as_str()), Some(root.as_str())],
            ),
            (
                "null-episode",
                "null episode batch lesson",
                [Some(root.as_str()), None],
            ),
            (
                "empty-episode",
                "empty episode batch lesson",
                [Some(root.as_str()), Some("")],
            ),
        ];
        for (task, lesson, episodes) in &batches {
            for (n, episode) in episodes.iter().enumerate() {
                side.execute(
                    "INSERT INTO outcome_signals (task, outcome, about, detail, polarity, \
                     origin, episode_id, created_at) \
                     VALUES ($1, 'success', NULL, $2, '+', 'action', $3, $4)",
                    &[
                        task,
                        &format!("outcome {n}"),
                        episode,
                        &crate::episodes::now(),
                    ],
                )
                .await
                .unwrap();
            }
            let content = json!({"lessons": [
                {"task": task, "aspect": "approach", "lesson": lesson}
            ]})
            .to_string();
            let extractor = crate::dream::extractor::Extractor::Compat(Box::new(
                crate::dream::extractor::Compat::new(
                    &serve_completions(content),
                    "fixture-model",
                    None,
                    1024,
                    30.0,
                    None,
                ),
            ));
            let out = crate::dream::lessons::synthesize_lessons(
                &bank.service,
                &bank.service.config.memory,
                &bank.ready,
                &crate::episodes::Caller::default(),
                "fixture-writer",
                &extractor,
            )
            .await
            .unwrap();
            assert_eq!(out["lessons"], json!(1), "{task}: {out}");
        }
        let body = session_start(
            &bank.app,
            "?session_id=later-alpha&source=startup&project=memory%20cache",
        )
        .await;
        let snap = bank.ready.lessons.snapshot();
        for (task, _, _) in &batches {
            let r = snap
                .records
                .iter()
                .find(|r| r.entity == *task && r.status == "current")
                .unwrap_or_else(|| panic!("{task} was not written"));
            assert!(
                r.provenance.iter().any(|t| t == "lineage:batch")
                    && r.provenance.contains(&format!("episode:{root}")),
                "{task}: {:?}",
                r.provenance
            );
            let unit = r.unit.as_deref().expect("a stored vector");
            let score: f64 = unit
                .iter()
                .zip(&bank.alpha_vec)
                .map(|(x, y)| f64::from(*x) * f64::from(*y))
                .sum();
            assert!(score < bank.floor, "{task} fits alpha's name: {score}");
        }
        let shown: Vec<&str> = batches
            .iter()
            .map(|(_, lesson, _)| *lesson)
            .filter(|lesson| body.contains(&format!("- prefer: {lesson}")))
            .collect();
        assert_eq!(shown, ["whole batch lesson"], "{body}");
    }

    fn identity_test_dsn() -> String {
        let dsn = crate::bank_for_tests::SERVICE.dsn();
        let parsed = crate::storage::parse_dsn(&dsn).expect("parse fixture DSN");
        assert!(
            matches!(parsed.get_hosts(), [tokio_postgres::config::Host::Tcp(host)] if host == "127.0.0.1")
        );
        assert!(
            parsed
                .get_dbname()
                .is_some_and(|name| name.starts_with("pl_cf_pairing_context_")
                    || name.starts_with("pl_cf_pgs_identity_"))
        );
        dsn
    }

    #[tokio::test]
    #[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
    async fn board_contexts_publish_one_identity_to_health() {
        use sha2::Digest;

        let dsn = identity_test_dsn();

        let service = Arc::new(Service::new(
            Config::default(),
            DaemonEnv::from_env(&|_| None).unwrap(),
            PathBuf::from("unused"),
            dsn.clone(),
            true,
        ));
        // Stage an already-running writer whose bank has no identity, as
        // when a pre-identity bank is restored during a writer handover.
        let storage = Arc::new(Storage::open(&dsn).await.unwrap());
        service.inner.lock().await.storage = Some(storage.clone());
        service.update(|snapshot| snapshot.storage = Some(storage.clone()));
        let principals = Arc::new(crate::auth::PrincipalStore::new());
        let health = crate::health::payload(&service, &principals, false).await;
        assert_eq!(health["db"], "ok");
        assert!(health["bank"].is_null());

        let first = crate::board::Board::new(
            service.config.coordination.clone(),
            dsn.clone(),
            service.clone(),
            principals.clone(),
        );
        let second = crate::board::Board::new(
            service.config.coordination.clone(),
            dsn.clone(),
            service.clone(),
            principals.clone(),
        );
        let headers = std::collections::HashMap::new();
        let (first, second) = tokio::join!(
            first.dispatch("context", Default::default(), &headers, "default"),
            second.dispatch("context", Default::default(), &headers, "default"),
        );
        let first = first.unwrap();
        assert_eq!(first["bank_id"], second.unwrap()["bank_id"]);
        let rows = storage
            .client()
            .query(
                "SELECT payload::jsonb FROM coordination_events WHERE event='bank_identity'",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get::<_, Value>(0),
            json!({"bank_id": first["bank_id"]})
        );
        let health = crate::health::payload(&service, &principals, false).await;
        let digest = sha2::Sha256::digest(first["bank_id"].as_str().unwrap().as_bytes());
        assert_eq!(health["bank"], hex::encode(digest)[..16]);

        // The previous board connection can finish delivering its result
        // after the writer session has been replaced and the bank restored.
        let pid: i32 = storage
            .client()
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        let mut side = crate::board::db::Conn::new(dsn.clone());
        let side = side.client().await.unwrap();
        assert!(
            side.query_one("SELECT pg_terminate_backend($1, 5000)", &[&pid])
                .await
                .unwrap()
                .get::<_, bool>(0)
        );
        side.execute("DELETE FROM meta WHERE key = 'coordination_bank_id'", &[])
            .await
            .unwrap();
        let current = Arc::new(Storage::open(&dsn).await.unwrap());
        assert_eq!(current.cached_bank_id().await, None);
        let replacement = "11111111-1111-4111-8111-111111111111";
        side.execute(
            "INSERT INTO meta (key, value) VALUES ('coordination_bank_id', $1)",
            &[&json!(replacement)],
        )
        .await
        .unwrap();
        service.update(|snapshot| snapshot.storage = Some(current));
        service.publish_board_bank_identity(&storage, first["bank_id"].as_str().unwrap());
        let health = crate::health::payload(&service, &principals, false).await;
        let digest = sha2::Sha256::digest(replacement.as_bytes());
        assert_eq!(health["bank"], hex::encode(digest)[..16]);
    }

    #[tokio::test]
    #[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
    async fn bank_identity_retry_wakes_on_storage_republish() {
        let dsn = identity_test_dsn();
        let service = Service::new(
            Config::default(),
            DaemonEnv::from_env(&|_| None).unwrap(),
            PathBuf::from("unused"),
            dsn.clone(),
            true,
        );
        let storage = service.storage_tier().await.unwrap();
        let principals = crate::auth::PrincipalStore::new();
        // Take the first health sample before starting the worker, so an
        // identity that initializes quickly cannot race the assertion.
        let health = crate::health::payload(&service, &principals, false).await;
        assert_eq!(
            health["pending"],
            json!(["init", "principals", "bank_identity"])
        );
        assert_eq!(health["ready"], false);
        assert_eq!(health["bank_identity_failed"], false);

        let mut side = crate::board::db::Conn::new(dsn);
        let side = side.client().await.unwrap();
        side.execute(
            "INSERT INTO public.meta (key, value) VALUES ('coordination_bank_id', 'false'::jsonb)",
            &[],
        )
        .await
        .unwrap();
        let pid: i32 = storage
            .client()
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        let (stop, rx) = tokio::sync::watch::channel(false);
        let recover = async {
            while service.snapshot().bank_identity_error.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            side.execute(
                "DELETE FROM public.meta WHERE key = 'coordination_bank_id'",
                &[],
            )
            .await
            .unwrap();
            assert!(
                side.query_one("SELECT pg_terminate_backend($1, 5000)", &[&pid])
                    .await
                    .unwrap()
                    .get::<_, bool>(0)
            );
            // The backend has exited, but the client sees its connection
            // close a moment later, and inside the session probe interval
            // verify_writer_session trusts a client that still looks open
            // (#2338).
            tokio::time::timeout(Duration::from_secs(2), async {
                while !storage.client().is_closed() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the writer client never saw its session end");
            let mut inner = service.inner.lock().await;
            service.verify_writer_session(&mut inner).await.unwrap();
            drop(inner);
            let replacement = service.snapshot().storage.unwrap();
            assert!(!Arc::ptr_eq(&storage, &replacement));
            while !replacement.knows_bank_id() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        // The whole recovery must fit inside the first backoff interval.
        let (result, ()) = tokio::join!(
            async {
                let result = tokio::time::timeout(Duration::from_secs(4), recover).await;
                stop.send_replace(true);
                result
            },
            service.bootstrap_bank_identity(rx),
        );
        result.expect("storage republish must wake the bank identity retry before its backoff");
        let health = crate::health::payload(&service, &principals, false).await;
        assert_eq!(health["pending"], json!(["init", "principals"]));
        assert!(health["bank"].is_string());
    }

    #[tokio::test]
    #[ignore = "run by startup_ci.py with PostgreSQL and the offline embedder"]
    async fn memory_tools_work_while_bank_identity_is_blocked() {
        use crate::mcp::dispatch::{CallIdentity, ToolCall, registry};

        let dsn = identity_test_dsn();
        Storage::open(&dsn).await.unwrap().close().await;
        let mut side = crate::board::db::Conn::new(dsn.clone());
        let side = side.client().await.unwrap();
        side.batch_execute(
            "CREATE FUNCTION block_identity() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN IF NEW.key = 'coordination_bank_id' THEN RAISE lock_not_available; END IF;
            RETURN NEW; END $$;
            CREATE TRIGGER block_identity BEFORE INSERT ON public.meta
            FOR EACH ROW EXECUTE FUNCTION block_identity()",
        )
        .await
        .unwrap();

        let model =
            PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
        let mut config = Config::default();
        config.embedding.model_name = "pseudolife-test/bank-identity-fixture".into();
        let service = Arc::new(Service::new(
            config,
            DaemonEnv::from_env(&|_| None).unwrap(),
            model.parent().unwrap().to_owned(),
            dsn.clone(),
            false,
        ));
        service.inner.lock().await.embedder = Some(Arc::new(
            Embedder::load_config(&service.config.embedding, Some(&model), 1).unwrap(),
        ));
        let principals = Arc::new(crate::auth::PrincipalStore::new());
        let board = Arc::new(crate::board::Board::new(
            service.config.coordination.clone(),
            dsn,
            service.clone(),
            principals.clone(),
        ));
        service.install(&board);
        let app = crate::http::App::new(
            service.clone(),
            crate::auth::EnvTokens::from_lookup(&|_| None),
            principals.clone(),
            None,
            board,
        );
        let (stop, rx) = tokio::sync::watch::channel(false);
        let svc = service.clone();
        let identity = tokio::spawn(async move { svc.bootstrap_bank_identity(rx).await });
        service.storage_tier().await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while service.snapshot().bank_identity_error.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("identity write must report the blocked insert");
        let health = crate::health::payload(&service, &principals, false).await;
        assert_eq!(health["status"], "ok");
        assert_eq!(health["bank_identity_error"], "coordination_unavailable");
        assert!(health["bank"].is_null());

        let ident = CallIdentity {
            principal: "default".into(),
            writer: "fixture".into(),
            header_session: None,
            transport_session: None,
            headers: Default::default(),
        };
        let text = "The fixture remembers a test fact during bank identity failure.";
        let args = json!({"text": text});
        let stored = registry()["memory_store"](
            &app,
            ToolCall {
                args: args.as_object().unwrap(),
                ident: &ident,
            },
        )
        .await
        .unwrap();
        assert_eq!(stored["stored"], true);
        let args = json!({"query": text, "top_k": 5});
        let found = registry()["memory_search"](
            &app,
            ToolCall {
                args: args.as_object().unwrap(),
                ident: &ident,
            },
        )
        .await
        .unwrap();
        assert!(
            found["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["text"] == text)
        );
        stop.send_replace(true);
        identity.await.unwrap();
    }

    /// A store (with its auto-promoted slot), a fact write, a set add, a
    /// world fact, a supersede and a consolidation embed their text before
    /// taking the write lock: with the lock held elsewhere, all eight forward
    /// passes (the fact write embeds the claim and the slot) still run, and
    /// the writes finish once it is released.
    #[tokio::test]
    #[ignore = "run by startup_ci.py with PostgreSQL and the offline embedder"]
    async fn writes_embed_before_taking_the_write_lock() {
        use crate::mcp::dispatch::{CallIdentity, ToolCall, registry};

        let dsn = identity_test_dsn();
        let model =
            PathBuf::from(std::env::var_os("PL_SHADOW_EMBED_FIXTURE").expect("offline embedder"));
        let mut config = Config::default();
        config.embedding.model_name = "pseudolife-test/write-lock-fixture".into();
        // The store's derived slot is promoted too (one more pass).
        config.memory.cortex_auto_promote = true;
        let service = Arc::new(Service::new(
            config,
            DaemonEnv::from_env(&|_| None).unwrap(),
            model.parent().unwrap().to_owned(),
            dsn.clone(),
            false,
        ));
        service.inner.lock().await.embedder = Some(Arc::new(
            Embedder::load_config(&service.config.embedding, Some(&model), 1).unwrap(),
        ));
        let principals = Arc::new(crate::auth::PrincipalStore::new());
        let board = Arc::new(crate::board::Board::new(
            service.config.coordination.clone(),
            dsn,
            service.clone(),
            principals.clone(),
        ));
        service.install(&board);
        let app = Arc::new(crate::http::App::new(
            service.clone(),
            crate::auth::EnvTokens::from_lookup(&|_| None),
            principals,
            None,
            board,
        ));
        let ready = service.ensure_init().await.unwrap();
        let held = ready.write.lock().await;
        let before = ready.embedder.forwards().unwrap();
        let call = |tool: &'static str, args: Value| {
            let app = app.clone();
            tokio::spawn(async move {
                let ident = CallIdentity {
                    principal: "default".into(),
                    writer: "fixture".into(),
                    header_session: None,
                    transport_session: None,
                    headers: Default::default(),
                };
                registry()[tool](
                    &app,
                    ToolCall {
                        args: args.as_object().unwrap(),
                        ident: &ident,
                    },
                )
                .await
            })
        };
        // A correction's argument error answers before its embedding, so
        // without a forward pass and without waiting for the lock.
        let refused = tokio::time::timeout(
            Duration::from_secs(10),
            call(
                "memory_supersede",
                json!({"new_text": "A replacement nobody selected."}),
            ),
        )
        .await
        .expect("a correction with no selector waited for the write lock")
        .unwrap()
        .unwrap();
        assert_eq!(refused["reason"], "invalid_selector");
        assert_eq!(ready.embedder.forwards().unwrap(), before);
        let writes = [
            call("memory_store", json!({"text": "I have a cat named Jacque"})),
            call(
                "memory_fact_set",
                json!({"entity": "Lock Fixture", "attribute": "owner", "value": "nobody"}),
            ),
            call(
                "memory_set_add",
                json!({"entity": "Lock Fixture", "attribute": "members", "member": "first"}),
            ),
            call(
                "memory_world_set",
                json!({"entity": "Lock Fixture", "attribute": "site", "value": "example",
                       "source_url": "https://example.com/fixture", "source_quote": "example"}),
            ),
            // The replacement is embedded before its targets are looked up,
            // so a missing target still costs its pass.
            call(
                "memory_supersede",
                json!({"old_text": "No entry has this text.", "new_text": "A replacement."}),
            ),
            call(
                "memory_consolidate",
                json!({"replaces": ["No entry has this text either."],
                       "new_text": "A consolidation."}),
            ),
        ];
        // store 2 (entry, promoted slot), fact_set 2, set_add, world_set,
        // supersede and consolidate 1 each.
        let embedded = tokio::time::timeout(Duration::from_secs(20), async {
            while ready.embedder.forwards().unwrap() < before + 8 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        drop(held);
        for write in writes {
            write.await.unwrap().unwrap();
        }
        embedded.expect("a write waited for the write lock before embedding its text");
        // A lock holder's embedding never queues on the write embedding gate.
        let _gate = crate::fact_set::admit_write_embed().await;
        tokio::time::timeout(
            Duration::from_secs(10),
            crate::fact_set::embed_held(&ready, "A lock holder's text.".into()),
        )
        .await
        .expect("embed_held waited for the write embedding gate")
        .unwrap();
    }

    #[tokio::test]
    async fn compaction_keeps_one_policy_when_a_patch_arrives_during_initialization() {
        let dir = std::env::temp_dir().join(format!("pl-sweep-config-{}", std::process::id()));
        let service = Service::new(
            Config::default(),
            DaemonEnv::from_env(&|_| None).unwrap(),
            dir.clone(),
            String::new(),
            false,
        );
        let config = service.runtime_config();
        let (release, waiting) = tokio::sync::oneshot::channel();
        let mut prepared = Box::pin(service.prepare_compaction(&config, async {
            waiting.await.unwrap();
            Ok(())
        }));
        std::future::poll_fn(|cx| {
            use std::future::Future;
            assert!(prepared.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        crate::config_io::write_config(
            &service,
            &|_| None,
            &json!({
                "memory.compaction.enabled": false,
                "memory.compaction.keep_per_slot": 0,
                "memory.compaction.min_age_days": 0,
            }),
        )
        .unwrap();
        release.send(()).unwrap();
        let (_, keep, min_age) = prepared.await.unwrap().unwrap();
        // Neither the old enabled policy nor the new disabled policy may
        // purge this version. Mixing the old enable bit with new limits does.
        let records = [crate::maintenance::CompactRecord {
            entity_norm: "fixture",
            attribute_norm: "version",
            status: "superseded",
            superseded_at: Some(1.0),
            asserted_at: 1.0,
        }];
        assert!(crate::maintenance::compaction_victims(&records, keep, min_age, 1000.0).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn shadow_duties_and_health_do_not_initialize_or_write() {
        use crate::background::Duties;
        let env =
            DaemonEnv::from_env(&|k| (k == "PSEUDOLIFE_READ_ONLY").then(|| "1".into())).unwrap();
        let mut config = Config::default();
        for key in [
            "memory.retrieval_log.enabled",
            "memory.dream.enabled",
            "memory.cortex.read_tracking",
        ] {
            config.user_leaves.insert(key.into(), json!(true));
        }
        let service = Service::new(config, env, PathBuf::from("unused"), String::new(), false);
        assert!(!service.config.memory.retrieval_log_enabled);
        assert!(!service.config.memory.cortex.read_tracking);
        assert!(!service.runtime_config().dream.enabled);
        for key in ["memory.retrieval_log.enabled", "memory.dream.enabled"] {
            assert_eq!(
                crate::config_io::running(
                    &service.runtime_config(),
                    crate::config_io::knob(key).unwrap()
                ),
                json!(false)
            );
        }
        service.autosave().await.unwrap();
        service.reap(0.0).await.unwrap();
        service
            .sweep(tokio::sync::watch::channel(false).1)
            .await
            .unwrap();
        service.fire_session_dream();
        assert!(service.snapshot().storage.is_none());
        let health =
            crate::health::payload(&service, &crate::auth::PrincipalStore::new(), false).await;
        assert_eq!(health["read_only"], true);
    }
    #[tokio::test]
    async fn shutdown_interrupts_warmup_retry_wait_without_another_init() {
        let service = Arc::new(Service::new(
            Config::default(),
            DaemonEnv::from_env(&|_| None).unwrap(),
            PathBuf::new(),
            "postgresql://nobody@127.0.0.1:9/pl_cf_w3i_unused".into(),
            false,
        ));
        {
            let mut inner = service.inner.lock().await;
            inner.retry_at = Some(Instant::now() + Duration::from_secs(3600));
            inner.failures = 1;
            inner.backoff_s = 5.0;
        }
        service.update(|s| s.not_ready = Some("controlled retry refusal".into()));
        let background = crate::background::Background::default();
        background.start_background_durability(service.clone(), 3600.0);
        tokio::task::yield_now().await;
        tokio::time::timeout(
            Duration::from_millis(500),
            background.shutdown(service.as_ref()),
        )
        .await
        .expect("stop must interrupt the retry wait");
        let inner = service.inner.lock().await;
        assert_eq!(inner.failures, 1);
        assert!(inner.storage.is_none());
    }

    #[tokio::test]
    #[ignore = "requires a disposable board database through board.boundary"]
    async fn board_heartbeat_during_paused_initialization() {
        let dsn = crate::board::fixture_dsn::board_dsn();
        let service = Arc::new(Service::new(
            Config::default(),
            DaemonEnv::from_env(&|_| None).unwrap(),
            PathBuf::new(),
            dsn.clone(),
            true,
        ));
        let board = crate::board::Board::new(
            service.config.coordination.clone(),
            dsn,
            service.clone(),
            Arc::new(crate::auth::PrincipalStore::new()),
        );
        let params = |v: Value| v.as_object().unwrap().clone();
        let mut headers = std::collections::HashMap::new();
        let registered = board
            .dispatch(
                "register",
                params(json!({"label": "codex"})),
                &headers,
                "default",
            )
            .await
            .unwrap();
        headers.insert(
            "x-pl-agent".into(),
            registered["agent_id"].as_str().unwrap().into(),
        );
        headers.insert(
            "x-pl-agent-key".into(),
            registered["credential"].as_str().unwrap().into(),
        );
        let attached = board
            .dispatch(
                "attach",
                params(json!({"attachment_id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"})),
                &headers,
                "default",
            )
            .await
            .unwrap();
        // Initialization owns this same mutex throughout embedding and hydration,
        // after ensure_storage has published the usable storage snapshot.
        let initializing = service.inner.lock().await;
        // A send waits for the full service (its stamp is the service clock's),
        // outside the board's lock, so it holds up no other board call.
        let heartbeat = {
            let send = board.dispatch(
                "send",
                params(
                    json!({"to": registered["agent_id"], "text": "waits for init",
                    "request_id": "paused-init"}),
                ),
                &headers,
                "default",
            );
            tokio::pin!(send);
            assert!(
                tokio::time::timeout(Duration::from_millis(300), &mut send)
                    .await
                    .is_err(),
                "a send must wait for the full service"
            );
            tokio::time::timeout(
                Duration::from_secs(2),
                board.dispatch(
                    "heartbeat",
                    params(json!({"attachment_id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "generation": attached["generation"], "active": true})),
                    &headers,
                    "default",
                ),
            )
            .await
        };
        drop(initializing);
        let result = heartbeat
            .expect("heartbeat waited behind full service initialization")
            .unwrap();
        assert_eq!(result["agent_id"], registered["agent_id"]);
        assert!(
            result["lease_until"].as_f64().unwrap() >= attached["lease_until"].as_f64().unwrap()
        );
        drop(board);
        // The dropped send's initialization task still runs once the mutex is
        // free; a later call queues behind it (tokio's mutex is fair), so it
        // has finished, and whatever it published is dropped, before cleanup.
        let _ = service.ensure_init().await;
        let storage = {
            let mut inner = service.inner.lock().await;
            inner.ready = None;
            inner.storage.take().unwrap()
        };
        service.update(|s| {
            s.storage = None;
            s.startup = None;
        });
        Arc::try_unwrap(storage)
            .ok()
            .expect("storage released")
            .close()
            .await;
    }

    /// #2478: attach and heartbeat answer from the storage tier, flag
    /// included, while full initialization runs and maintainer mail waits at
    /// an earlier address of the session's T3 thread. The mail is written by
    /// SQL, because a send needs the full service; the takeover is real.
    #[tokio::test]
    #[ignore = "requires a disposable board database through board.boundary"]
    async fn board_earlier_mail_flag_during_paused_initialization() {
        let dsn = crate::board::fixture_dsn::board_dsn();
        let service = Arc::new(Service::new(
            Config::default(),
            DaemonEnv::from_env(&|_| None).unwrap(),
            PathBuf::new(),
            dsn.clone(),
            true,
        ));
        let board = crate::board::Board::new(
            service.config.coordination.clone(),
            dsn,
            service.clone(),
            Arc::new(crate::auth::PrincipalStore::new()),
        );
        let params = |v: Value| v.as_object().unwrap().clone();
        let host = json!({"kind": "t3", "thread_id": "mcp:00000000-0000-4000-8000-000000000301",
                          "env": "00000000-0000-4000-8000-0000000000e1"});
        let mut rows = Vec::new();
        for label in ["earlier session", "later session"] {
            let r = board
                .dispatch(
                    "register",
                    params(
                        json!({"label": label, "capabilities": {"pull": true, "resumable": true}}),
                    ),
                    &std::collections::HashMap::new(),
                    "default",
                )
                .await
                .unwrap();
            let id = r["agent_id"].as_str().unwrap().to_string();
            let mut headers = std::collections::HashMap::new();
            headers.insert("x-pl-agent".to_string(), id.clone());
            headers.insert(
                "x-pl-agent-key".to_string(),
                r["credential"].as_str().unwrap().to_string(),
            );
            rows.push((id, headers));
        }
        let (earlier, eh) = rows[0].clone();
        let (_, lh) = rows[1].clone();
        let first = board
            .dispatch(
                "attach",
                params(json!({"attachment_id": "a".repeat(32), "host": host})),
                &eh,
                "default",
            )
            .await
            .unwrap();
        assert_eq!(first["host"]["generation"], json!(1), "{first}");
        board
            .dispatch(
                "detach",
                params(json!({"attachment_id": "a".repeat(32), "generation": first["generation"]})),
                &eh,
                "default",
            )
            .await
            .unwrap();
        let storage = service.snapshot().storage.unwrap();
        storage
            .client()
            .execute(
                "INSERT INTO coordination_messages (message_id,sender_agent_id,recipient_agent_id,\
                 sender_principal,text,request_id,fingerprint,recipient_sequence,created_at,\
                 expires_at,origin) VALUES (repeat('e',32),$1,$1,'maintainer','signed','signed',\
                 'fixture',1,extract(epoch FROM now()),extract(epoch FROM now())+3600,'maintainer')",
                &[&earlier],
            )
            .await
            .unwrap();
        drop(storage);
        let initializing = service.inner.lock().await;
        let limit = Duration::from_secs(2);
        let attached = tokio::time::timeout(
            limit,
            board.dispatch(
                "attach",
                params(json!({"attachment_id": "b".repeat(32), "host": host})),
                &lh,
                "default",
            ),
        )
        .await
        .map(|r| r.unwrap());
        let beat = match &attached {
            Ok(attached) => tokio::time::timeout(
                limit,
                board.dispatch(
                    "heartbeat",
                    params(json!({"attachment_id": "b".repeat(32),
                                  "generation": attached["generation"]})),
                    &lh,
                    "default",
                ),
            )
            .await
            .map(|r| r.unwrap()),
            Err(_) => Ok(Value::Null),
        };
        drop(initializing);
        let attached = attached.expect("attach waited behind full service initialization");
        let beat = beat.expect("heartbeat waited behind full service initialization");
        for reply in [&attached, &beat] {
            assert_eq!(reply["earlier_address_mail"][0]["agent_id"], json!(earlier));
            assert_eq!(
                reply["earlier_address_mail"][0]["maintainer_pending"],
                json!(1)
            );
            assert_eq!(reply["pending_count"], json!(0), "{reply}");
        }
        drop(board);
        let storage = {
            let mut inner = service.inner.lock().await;
            inner.ready = None;
            inner.storage.take().unwrap()
        };
        service.update(|s| {
            s.storage = None;
            s.startup = None;
        });
        Arc::try_unwrap(storage)
            .ok()
            .expect("storage released")
            .close()
            .await;
    }

    #[tokio::test]
    #[ignore = "requires a disposable board database through board.boundary"]
    async fn board_json_capabilities_roundtrip() {
        let dsn = crate::board::fixture_dsn::board_dsn();
        let service = Arc::new(Service::new(
            Config::default(),
            DaemonEnv::from_env(&|_| None).unwrap(),
            PathBuf::new(),
            dsn.clone(),
            true,
        ));
        let board = crate::board::Board::new(
            service.config.coordination.clone(),
            dsn,
            service.clone(),
            Arc::new(crate::auth::PrincipalStore::new()),
        );
        let params = |v: Value| v.as_object().unwrap().clone();
        let mut headers = std::collections::HashMap::new();
        let capabilities = json!({"$serde_json::private::Number": true});
        let registered = board
            .dispatch(
                "register",
                params(json!({"label":"json fixture", "capabilities": capabilities})),
                &headers,
                "default",
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_vec(&registered["capabilities"]).unwrap(),
            serde_json::to_vec(&capabilities).unwrap()
        );
        headers.insert(
            "x-pl-agent".into(),
            registered["agent_id"].as_str().unwrap().into(),
        );
        headers.insert(
            "x-pl-agent-key".into(),
            registered["credential"].as_str().unwrap().into(),
        );
        let changed = capabilities.clone();
        let updated = board
            .dispatch(
                "update",
                params(json!({"status": "updated"})),
                &headers,
                "default",
            )
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_vec(&updated["capabilities"]).unwrap(),
            serde_json::to_vec(&changed).unwrap()
        );
        // The roster excludes its caller, so read from a separate observer.
        let observer = board
            .dispatch(
                "register",
                params(json!({"label": "observer"})),
                &std::collections::HashMap::new(),
                "default",
            )
            .await
            .unwrap();
        let observer_headers = std::collections::HashMap::from([
            (
                "x-pl-agent".into(),
                observer["agent_id"].as_str().unwrap().into(),
            ),
            (
                "x-pl-agent-key".into(),
                observer["credential"].as_str().unwrap().into(),
            ),
        ]);
        let roster = board
            .dispatch("agents", params(json!({})), &observer_headers, "default")
            .await
            .unwrap();
        let console = board
            .console("default", &std::collections::HashMap::new())
            .await
            .unwrap();
        for result in [roster, console] {
            let row = result["agents"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["agent_id"] == registered["agent_id"])
                .unwrap();
            assert_eq!(
                serde_json::to_vec(&row["capabilities"]).unwrap(),
                serde_json::to_vec(&changed).unwrap()
            );
        }
        drop(board);
        let storage = service.inner.lock().await.storage.take().unwrap();
        service.update(|s| s.storage = None);
        Arc::try_unwrap(storage)
            .ok()
            .expect("storage released")
            .close()
            .await;
    }

    #[test]
    fn backoff_ladder_matches_python() {
        let mut inner = Inner::default();
        let mut seen = Vec::new();
        for _ in 0..7 {
            Service::arm_backoff(&mut inner);
            seen.push(inner.backoff_s);
        }
        assert_eq!(seen, vec![5.0, 10.0, 20.0, 40.0, 60.0, 60.0, 60.0]);
    }

    // A real Service with the existing tiny CPU ONNX fixture exercises the
    // clock-only fast path without loading or encoding a real model.
    #[tokio::test]
    #[ignore = "run by clock_retry_cases.py with a disposable PostgreSQL bank"]
    async fn db_clock_reseed_retry() {
        let dsn = crate::bank_for_tests::CLOCK_RETRY.dsn();
        let parsed = crate::storage::parse_dsn(&dsn).unwrap();
        assert!(
            parsed
                .get_dbname()
                .is_some_and(|name| name.starts_with("pl_cf_pgs_"))
        );
        let config_path = PathBuf::from(std::env::var("PL_PGS_CLOCK_CONFIG").unwrap());
        let config = crate::config::load(&config_path).unwrap();
        let env = DaemonEnv::from_env(&|_| None).unwrap();
        let service = Arc::new(Service::new(
            config,
            env,
            config_path.parent().unwrap().to_path_buf(),
            dsn,
            false,
        ));
        fn dump_db(phase: &str) {
            let result = std::process::Command::new(std::env::var("PL_PGS_CLOCK_PYTHON").unwrap())
                .args([
                    std::env::var("PL_PGS_CLOCK_DB_DUMP_SCRIPT").unwrap(),
                    "--dump-db".into(),
                    phase.into(),
                ])
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "DB snapshot helper failed: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        async fn retained(ready: &Ready) -> Value {
            json!({"startup": ready.startup.dump(ready.storage.client()).await.unwrap(), "entries": ready.bank.read().expect("bank lock").entries_dump()})
        }
        let first = service.ensure_init().await;
        let first_ready = service.inner.lock().await.ready.clone();
        let first_retained = match first_ready.as_deref() {
            Some(ready) => Some(retained(ready).await),
            None => None,
        };
        let mut attempts = vec![json!({
            "ok": first.is_ok(), "error": first.err(),
            "retained": first_retained, "same_as_first": null,
        })];
        let storage = service
            .snapshot()
            .storage
            .expect("storage opened before clock reseed");
        let actual =
            crate::storage::schema::simple_value(storage.client(), "SELECT current_database()")
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        assert!(actual.starts_with("pl_cf_pgs_"));
        dump_db("initial");
        storage
            .client()
            .execute(
                "UPDATE meta SET value = $1 WHERE key = 'coordination_hlc_highwater'",
                &[&json!([20000, 2])],
            )
            .await
            .unwrap();
        dump_db("clock-corrected");
        // Losing this required column makes a second loader pass observable.
        storage
            .client()
            .batch_execute("ALTER TABLE entries DROP COLUMN text")
            .await
            .unwrap();
        dump_db("column-dropped");
        for (index, phase) in [(1, "retry"), (2, "healthy")] {
            if index == 2 {
                storage
                    .client()
                    .execute(
                        "UPDATE meta SET value = $1 WHERE key = 'coordination_hlc_highwater'",
                        &[&json!("malformed")],
                    )
                    .await
                    .unwrap();
                dump_db("healthy-clock-broken");
            }
            let result = service.ensure_init().await;
            attempts.push(match result {
                Ok(ready) => {
                    let same = first_ready.as_ref().map(|original| {
                        json!({
                            "bank": Arc::ptr_eq(&original.bank, &ready.bank),
                            "startup": Arc::ptr_eq(&original.startup, &ready.startup),
                            "storage": Arc::ptr_eq(&original.storage, &ready.storage),
                            "embedder": Arc::ptr_eq(&original.embedder, &ready.embedder),
                        })
                    });
                    json!({"ok": true,
                           "startup": ready.startup.dump(ready.storage.client()).await.unwrap(),
                           "entries": ready.bank.read().expect("bank lock").entries_dump(), "same_as_first": same})
                }
                Err(error) => {
                    let ready = service.inner.lock().await.ready.clone();
                    let retained = match ready.as_deref() {
                        Some(ready) => Some(retained(ready).await),
                        None => None,
                    };
                    json!({"ok": false, "error": error, "retained": retained, "same_as_first": null})
                }
            });
            dump_db(phase);
        }
        std::fs::write(
            std::env::var("PL_PGS_CLOCK_OUT").unwrap(),
            serde_json::to_vec(&json!({"attempts": attempts})).unwrap(),
        )
        .unwrap();
        drop(first_ready);
        {
            let mut inner = service.inner.lock().await;
            inner.ready = None;
            inner.storage = None;
        }
        service.update(|snapshot| {
            snapshot.storage = None;
            snapshot.startup = None;
        });
        drop(service);
        Arc::try_unwrap(storage)
            .ok()
            .expect("fixture owns the writer session")
            .close()
            .await;
    }

    /// The Rust arm of `harness/writer_session_cases.py`: the writer
    /// session dies, is replaced, changes hands and is refused, through the
    /// real service's `_ensure_init` path. The harness supplies the bank,
    /// the second writer (`--other-writer`, `--hold-lease`) and the
    /// per-phase database dumps, identically for the Python arm.
    #[tokio::test]
    #[ignore = "run by database_tests.py with a disposable PostgreSQL bank"]
    async fn db_writer_session_phases() {
        let dsn = crate::bank_for_tests::WRITER_SESSION.dsn();
        let parsed = crate::storage::parse_dsn(&dsn).unwrap();
        assert!(
            parsed
                .get_dbname()
                .is_some_and(|name| name.starts_with("pl_cf_pgs_"))
        );
        let config_path = PathBuf::from(std::env::var("PL_PGS_WRITER_CONFIG").unwrap());
        let config = crate::config::load(&config_path).unwrap();
        let env = DaemonEnv::from_env(&|_| None).unwrap();
        let service = Arc::new(Service::new(
            config,
            env,
            config_path.parent().unwrap().to_path_buf(),
            dsn.clone(),
            false,
        ));
        let board = Arc::new(crate::board::Board::new(
            service.config.coordination.clone(),
            dsn.clone(),
            service.clone(),
            Arc::new(crate::auth::PrincipalStore::new()),
        ));
        service.install(&board);
        let helper = |args: &[&str]| {
            let mut command =
                std::process::Command::new(std::env::var("PL_PGS_WRITER_PYTHON").unwrap());
            command.arg(std::env::var("PL_PGS_WRITER_SCRIPT").unwrap());
            command.args(args);
            command
        };
        let run_helper = |args: &[&str]| {
            let out = helper(args).output().unwrap();
            assert!(
                out.status.success(),
                "writer helper {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        // `None` once the session is dead: a call served over it.
        async fn backend_pid(storage: &Storage) -> Option<i32> {
            storage
                .client()
                .query_one("SELECT pg_backend_pid()", &[])
                .await
                .ok()
                .map(|row| row.get(0))
        }
        // Ends the writer's backend and waits until it has gone, lease and
        // all, so a second writer never waits on a dying session.
        async fn kill(storage: &Storage, dsn: &str) {
            let pid = backend_pid(storage).await.expect("a live session to kill");
            let (side, task) = crate::storage::connect(
                &crate::storage::parse_dsn(dsn).unwrap(),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
            side.execute("SELECT pg_terminate_backend($1)", &[&pid])
                .await
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let alive: i64 = side
                    .query_one(
                        "SELECT count(*) FROM pg_stat_activity WHERE pid = $1",
                        &[&pid],
                    )
                    .await
                    .unwrap()
                    .get(0);
                if alive == 0 && storage.client().is_closed() {
                    break;
                }
                assert!(Instant::now() < deadline, "the killed session never ended");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            drop(side);
            let _ = task.await;
        }
        // Past `_SESSION_PROBE_INTERVAL`, so Python's arm probes too.
        let past_probe = || tokio::time::sleep(Duration::from_millis(1100));
        // One phase's answer, compared with the resident stores the previous
        // successful phase served.
        let observe =
            |result: Result<Arc<Ready>, String>, pid_before: Option<i32>, before: Arc<Ready>| {
                let service = service.clone();
                async move {
                    let storage = service.snapshot().storage.expect("storage");
                    let ping = match storage.ping().await {
                        Ok(()) => "ok".to_string(),
                        Err(e) => format!("error: {e}"),
                    };
                    let (ok, error, same, replaced, served) = match result {
                        Ok(ready) => {
                            let pid = backend_pid(&ready.storage).await;
                            let same = json!({
                                "bank": Arc::ptr_eq(&before.bank, &ready.bank),
                                "world": Arc::ptr_eq(&before.world, &ready.world),
                                "cortex": Arc::ptr_eq(&before.cortex, &ready.cortex),
                            });
                            // The process clock and the dream's process state
                            // outlive every rehydrate, as Python's service
                            // attributes do.
                            assert!(Arc::ptr_eq(&before.hlc, &ready.hlc));
                            assert!(Arc::ptr_eq(&before.dream_run, &ready.dream_run));
                            let replaced = json!(pid.is_some() && pid != pid_before);
                            (true, Value::Null, same, replaced, ready)
                        }
                        Err(e) => (false, json!(e), Value::Null, Value::Null, before),
                    };
                    let observed = json!({
                        "ok": ok, "error": error, "same_as_before": same,
                        "session_replaced": replaced,
                        "epoch": storage.lease_epoch(), "health_db": ping,
                        "resident_invalidated": storage.resident_invalidated(),
                    });
                    (observed, served)
                }
            };
        let first = service.ensure_init().await.expect("initial init");
        let pid = backend_pid(&first.storage).await;
        let (observed, mut current) = observe(Ok(first.clone()), pid, first.clone()).await;
        drop(first);
        let mut phases = vec![json!({"phase": "initial", "observed": observed})];
        run_helper(&["--dump-db", "initial"]);

        // Death with no other writer: the next call reconnects and keeps
        // the resident copy.
        let pid = backend_pid(&current.storage).await;
        kill(&current.storage, &dsn).await;
        past_probe().await;
        let result = service.ensure_init().await;
        let (observed, next) = observe(result, pid, current).await;
        current = next;
        phases.push(json!({"phase": "death", "observed": observed}));
        run_helper(&["--dump-db", "death"]);

        // Another writer held the bank in the gap: the reconnect flags the
        // handover and the service re-reads the bank, reseeding the clock the
        // board's sends tick, before serving.
        let pid = backend_pid(&current.storage).await;
        kill(&current.storage, &dsn).await;
        run_helper(&["--other-writer"]);
        past_probe().await;
        let result = service.ensure_init().await;
        let (observed, next) = observe(result, pid, current).await;
        current = next;
        // The other writer left a board clock mark in 2100 (the helper's
        // OTHER_WRITER_HLC); only the reseed can put the next tick past it.
        assert!(!current.startup.clock_state().hlc_reseed_pending);
        assert!(current.tick_hlc() > (4_102_444_800_000, 3));
        phases.push(json!({"phase": "handover", "observed": observed}));
        run_helper(&["--dump-db", "handover"]);

        // Another writer still holds the lease: refused, and /health says so
        // while it is there; once it leaves and the retry window passes the
        // next call reconnects and re-reads the bank.
        let pid = backend_pid(&current.storage).await;
        kill(&current.storage, &dsn).await;
        let gate = PathBuf::from(std::env::var("PL_PGS_WRITER_GATE").unwrap());
        let ready_file = gate.with_extension("ready");
        std::fs::write(&gate, b"hold").unwrap();
        let mut holder = helper(&["--hold-lease"]).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !ready_file.exists() {
            assert!(
                holder.try_wait().unwrap().is_none(),
                "the lease holder exited before taking the lease"
            );
            assert!(
                Instant::now() < deadline,
                "the lease holder never took the lease"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        past_probe().await;
        let result = service.ensure_init().await;
        let (observed, next) = observe(result, pid, current).await;
        current = next;
        phases.push(json!({"phase": "held", "observed": observed}));
        std::fs::remove_file(&gate).unwrap();
        assert!(holder.wait().unwrap().success(), "lease holder failed");
        run_helper(&["--dump-db", "held"]);
        tokio::time::sleep(Duration::from_millis(5100)).await;
        let result = service.ensure_init().await;
        let (observed, next) = observe(result, pid, current).await;
        current = next;
        phases.push(json!({"phase": "released", "observed": observed}));
        run_helper(&["--dump-db", "released"]);

        std::fs::write(
            std::env::var("PL_PGS_WRITER_OUT").unwrap(),
            serde_json::to_vec(&json!({"phases": phases})).unwrap(),
        )
        .unwrap();
        drop(current);
        drop(board);
        let storage = {
            let mut inner = service.inner.lock().await;
            inner.ready = None;
            inner.storage.take().unwrap()
        };
        service.update(|snapshot| {
            snapshot.storage = None;
            snapshot.startup = None;
        });
        drop(service);
        Arc::try_unwrap(storage)
            .ok()
            .expect("fixture owns the writer session")
            .close()
            .await;
    }
}
