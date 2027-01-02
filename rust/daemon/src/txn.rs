//! One transaction at a time on the shared writer session.
//!
//! Python runs every write under the service lock on one connection
//! (`storage/postgres.py` `_txn`), so two transactions never interleave.
//! The Rust daemon's handlers run concurrently on one `tokio_postgres`
//! client, whose pipelining would interleave two `BEGIN`..`COMMIT` blocks;
//! every multi-statement write goes through [`run`] instead.

#![allow(dead_code)] // Shared API; dream adopts it in a following increment.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use tokio_postgres::Client;

static TX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
tokio::task_local! { static INSIDE_WRITER: (); }

fn reject_reentrant_call() {
    assert!(
        INSIDE_WRITER.try_with(|_| ()).is_err(),
        "writer adapters must not be nested; use the borrowed client inside a body"
    );
}
/// Set before sending `BEGIN`, until its `COMMIT`/`ROLLBACK`. Still set when the next
/// transaction starts means the last one's future was dropped mid-way; that
/// transaction is rolled back first so its writes never ride on another
/// caller's `COMMIT`. Tool bodies run in spawned tasks (`store.rs`), so a
/// disconnecting client does not drop them; this guard covers the rest.
static OPEN: AtomicBool = AtomicBool::new(false);

/// Set while a writer transaction's `COMMIT` is on the wire, until its answer
/// arrives. Still set when the next transaction starts means that future
/// was dropped mid-`COMMIT`: whether it committed is unknown.
static COMMIT_SENT: AtomicBool = AtomicBool::new(false);

/// A writer transaction's `COMMIT` failed (any error, a lost reply or a
/// server refusal alike) or was abandoned unanswered, so the bank may hold
/// what the caller never published: [`UNKNOWN`]. `Service::init` re-reads
/// the bank before serving again, and the doubt ends only once a re-read is
/// published (maintainer decision 2026-11-07: rehydrate after a
/// commit-unknown error instead of Python's per-call recovery barriers).
/// While that read runs it is [`REREADING`], which is still a doubt: a new
/// call's init waits for the write lock the reader holds instead of handing
/// out the old copy (#2778). One value, so that no check falls between the
/// two.
static COMMIT_OUTCOME: AtomicU8 = AtomicU8::new(KNOWN);
const KNOWN: u8 = 0;
const UNKNOWN: u8 = 1;
const REREADING: u8 = 2;

/// Whether a `COMMIT` outcome is unknown and no re-read since is published.
pub fn commit_outcome_unknown() -> bool {
    COMMIT_OUTCOME.load(Ordering::SeqCst) != KNOWN
}

/// The bank is about to be read from scratch, with no copy to serve
/// meanwhile. True when a `COMMIT` outcome was unknown.
pub fn take_commit_outcome_unknown() -> bool {
    COMMIT_OUTCOME.swap(KNOWN, Ordering::SeqCst) != KNOWN
}

#[cfg(test)]
pub(crate) fn set_commit_outcome_unknown_for_test(unknown: bool) {
    COMMIT_OUTCOME.store(if unknown { UNKNOWN } else { KNOWN }, Ordering::SeqCst);
}

fn note_commit_outcome_unknown() {
    COMMIT_OUTCOME.store(UNKNOWN, Ordering::SeqCst);
}

/// The writer session was replaced. A `COMMIT` still without its answer on
/// the lost one may have landed, and its caller may not have heard yet that
/// the session is gone: whoever got the new session first must read the bank
/// again, not serve or save what the resident copy held before.
pub(crate) fn writer_session_replaced() {
    if COMMIT_SENT.load(Ordering::SeqCst) {
        note_commit_outcome_unknown();
    }
}

/// A re-read of the bank under way, which takes over both indications of an
/// abandoned COMMIT. Until the reloaded stores are published, a failed or
/// cancelled read puts them back.
pub(crate) struct Reread {
    abandoned: bool,
}

impl Reread {
    /// The stores hold what the bank holds. A `COMMIT` that failed during the
    /// read raised a doubt of its own, which stays.
    pub(crate) fn published(self) {
        let _ =
            COMMIT_OUTCOME.compare_exchange(REREADING, KNOWN, Ordering::SeqCst, Ordering::SeqCst);
        std::mem::forget(self);
    }
}

impl Drop for Reread {
    fn drop(&mut self) {
        if self.abandoned {
            COMMIT_SENT.store(true, Ordering::SeqCst);
        }
        note_commit_outcome_unknown();
    }
}

/// Wait under TX for the writer to settle, including the ROLLBACK after
/// a dropped future. The original session processes that after COMMIT.
/// A replacement writer must first win the same session advisory lock
/// (`Storage::open`), which the old backend holds through transaction exit.
/// Taking the backstop here avoids raising the same doubt on the first
/// write after a successful reload. A later COMMIT can still set both.
pub(crate) async fn begin_reread(client: &Client) -> Result<Option<Reread>, tokio_postgres::Error> {
    with_client(client, |_| async {
        let unknown = COMMIT_OUTCOME.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |now| {
            (now != KNOWN).then_some(REREADING)
        });
        Ok(unknown.is_ok().then(|| Reread {
            abandoned: COMMIT_SENT.swap(false, Ordering::SeqCst),
        }))
    })
    .await
}

/// Held across a `COMMIT` and forgotten once its answer arrives: dropped
/// only when the transaction's future is (a cancelled or panicking
/// caller), when the outcome is unknown.
struct CommitInFlight;

impl Drop for CommitInFlight {
    fn drop(&mut self) {
        note_commit_outcome_unknown();
    }
}

/// Caller holds TX. An error or dropped future keeps the recovery marker;
/// only a confirmed transaction-exit command makes the writer reusable.
async fn finish(client: &Client, command: &str) -> Result<(), tokio_postgres::Error> {
    client.batch_execute(command).await?;
    OPEN.store(false, Ordering::SeqCst);
    Ok(())
}

/// A test's lost answer: a COMMIT that took effect is reported as failed, or
/// the session ends around it.
#[cfg(test)]
pub(crate) mod lost_answer {
    use super::{Client, Ordering};
    use std::sync::atomic::{AtomicU8, AtomicU32};

    static LEFT: AtomicU32 = AtomicU32::new(0);
    static CUT: AtomicU8 = AtomicU8::new(NOWHERE);
    const NOWHERE: u8 = 0;
    pub(super) const BEFORE: u8 = 1;
    const AFTER: u8 = 2;

    /// The answer of the `nth` COMMIT from now is lost.
    pub(crate) fn arm(nth: u32) {
        LEFT.store(nth, Ordering::SeqCst);
    }

    /// The session ends at the next COMMIT: after it took effect when it
    /// `arrives`, else before it is sent. No answer comes either way.
    pub(crate) fn cut(arrives: bool) {
        CUT.store(if arrives { AFTER } else { BEFORE }, Ordering::SeqCst);
    }

    pub(super) async fn end_session(client: &Client, at: u8) -> Result<(), tokio_postgres::Error> {
        let armed = CUT.compare_exchange(at, NOWHERE, Ordering::SeqCst, Ordering::SeqCst);
        if armed.is_err() {
            return Ok(());
        }
        let sql = "SELECT pg_terminate_backend(pg_backend_pid())";
        client.batch_execute(sql).await
    }

    pub(super) async fn apply(
        client: &Client,
        committed: Result<(), tokio_postgres::Error>,
    ) -> Result<(), tokio_postgres::Error> {
        committed?;
        end_session(client, AFTER).await?;
        let left = LEFT.load(Ordering::SeqCst);
        if left == 0 {
            return Ok(());
        }
        LEFT.store(left - 1, Ordering::SeqCst);
        match left {
            1 => client.batch_execute("SELECT 1/0").await,
            _ => Ok(()),
        }
    }
}

/// A test's caller that has not heard yet that its COMMIT failed.
#[cfg(test)]
pub(crate) mod unheard {
    use tokio::sync::oneshot;

    static GATE: std::sync::Mutex<Option<oneshot::Receiver<()>>> = std::sync::Mutex::new(None);

    /// The next failed COMMIT is heard of when the sender is used or dropped.
    pub(crate) fn arm() -> oneshot::Sender<()> {
        let (heard, gate) = oneshot::channel();
        *GATE.lock().unwrap() = Some(gate);
        heard
    }

    pub(super) async fn wait() {
        let gate = GATE.lock().unwrap().take();
        if let Some(gate) = gate {
            let _ = gate.await;
        }
    }
}

/// `BEGIN`, the body, then `COMMIT`; `ROLLBACK` when the body or commit probe fails.
///
/// # Panics
/// Panics when either writer adapter is nested in the same task. Use the
/// borrowed client directly inside an adapter body.
pub async fn run<'c, T, E, F, Fut>(client: &'c Client, body: F) -> Result<T, E>
where
    E: From<tokio_postgres::Error>,
    F: FnOnce(&'c Client) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    reject_reentrant_call();
    INSIDE_WRITER
        .scope((), async move {
            let _guard = TX.lock().await;
            if COMMIT_SENT.swap(false, Ordering::SeqCst) {
                note_commit_outcome_unknown();
            }
            if OPEN.load(Ordering::SeqCst) {
                finish(client, "ROLLBACK").await?;
            }
            OPEN.store(true, Ordering::SeqCst);
            client.batch_execute("BEGIN").await?;
            match body(client).await {
                Ok(v) => {
                    // A swallowed statement error leaves PostgreSQL aborted; COMMIT
                    // then succeeds with a ROLLBACK tag the driver does not expose.
                    // Reject that state before reporting a committed result.
                    if let Err(error) = client.batch_execute("SELECT 1").await {
                        let _ = finish(client, "ROLLBACK").await;
                        return Err(E::from(error));
                    }
                    COMMIT_SENT.store(true, Ordering::SeqCst);
                    // A future dropped while its COMMIT is on the wire sets
                    // the flag as it drops, so no read is served from the
                    // resident copy before the next transaction notices.
                    let abandoned = CommitInFlight;
                    #[cfg(test)]
                    let _ = lost_answer::end_session(client, lost_answer::BEFORE).await;
                    let committed = finish(client, "COMMIT").await;
                    #[cfg(test)]
                    let committed = lost_answer::apply(client, committed).await;
                    #[cfg(test)]
                    if committed.is_err() {
                        unheard::wait().await;
                    }
                    #[cfg(test)]
                    crate::dream::rollback::gap::pause("commit-reply").await;
                    std::mem::forget(abandoned);
                    // Noted before `COMMIT_SENT` clears, so a session
                    // replaced meanwhile sees one of the two.
                    if committed.is_err() {
                        note_commit_outcome_unknown();
                    }
                    COMMIT_SENT.store(false, Ordering::SeqCst);
                    match committed {
                        Ok(()) => Ok(v),
                        Err(error) => {
                            let _ = finish(client, "ROLLBACK").await;
                            Err(E::from(error))
                        }
                    }
                }
                Err(e) => {
                    let _ = finish(client, "ROLLBACK").await;
                    Err(e)
                }
            }
        })
        .await
}

/// `PostgresStorage._pinned()` for the writer-session probe: `None` while a
/// transaction or statement group holds the writer, else a guard that keeps
/// one from starting until the probe (or its reconnect) has finished, so the
/// probe never lands inside another caller's transaction on the shared,
/// pipelined client.
pub fn try_hold() -> Option<tokio::sync::MutexGuard<'static, ()>> {
    TX.try_lock().ok()
}

/// A dropped transaction is still open on the writer session: the next
/// [`run`] rolls it back first. A probe then would run inside it.
pub fn recovery_pending() -> bool {
    OPEN.load(Ordering::SeqCst)
}

/// `set_meta` (`storage/postgres.py:2722`): one upsert of a JSON value.
pub async fn set_meta(
    client: &Client,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), tokio_postgres::Error> {
    run(client, |c| write_meta(c, key, value)).await
}

/// [`set_meta`] inside the caller's transaction.
pub async fn write_meta(
    client: &Client,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), tokio_postgres::Error> {
    client
        .execute(
            "INSERT INTO meta (key, value) VALUES ($1, $2) \
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
            &[&key, value],
        )
        .await
        .map(|_| ())
}

/// Serialize a statement or read group on the same leased writer client.
/// Recover a dropped transaction before allowing even an autocommit statement.
/// Code already inside `run` uses its borrowed client directly, without nesting.
///
/// # Panics
/// Panics when either writer adapter is nested in the same task.
pub async fn with_client<'c, T, E, F, Fut>(client: &'c Client, body: F) -> Result<T, E>
where
    E: From<tokio_postgres::Error>,
    F: FnOnce(&'c Client) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    reject_reentrant_call();
    INSIDE_WRITER
        .scope((), async move {
            let _guard = TX.lock().await;
            if OPEN.load(Ordering::SeqCst) {
                finish(client, "ROLLBACK").await?;
            }
            body(client).await
        })
        .await
}

#[cfg(test)]
#[path = "txn_tests.rs"]
pub(crate) mod tests;
