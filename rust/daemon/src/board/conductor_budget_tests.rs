use super::*;
use std::pin::Pin;
use std::task::Poll;
use tokio::sync::oneshot;

// 500 ms wait limit set during the 2026-10-14 review of #757 (commit de96b9f04,
// merged in batch #770 commit b13642b8f, Python `DELEGATE_LOOKUP_BUDGET` /
// `CONDUCTOR_LOOKUP_BUDGET = 0.5`, against the hooks' 2 s curl budget), ported to
// Rust in #1159 (`38653d881`) and recorded in `docs/atlas/atlas.json` ("a cache
// miss waits at most 0.5 s"). Kept as a literal rather than `super::BUDGET` so
// any change to `BUDGET` turns these tests red.
const EXPECTED_BUDGET: Duration = Duration::from_millis(500);
const MARGIN: Duration = Duration::from_millis(1);

fn key(n: usize) -> Key {
    ("fixture".into(), format!("{n:032x}"))
}

async fn poll_once<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
    std::future::poll_fn(|cx| Poll::Ready(Pin::new(&mut *future).poll(cx))).await
}

// `lookup_clock` uses two separate clocks: tokio's timer drives the `BUDGET`
// timeout, while the injected `now` closure (`std::time::Instant`) proves lease
// expiry. Pinning `now` to a fixed `epoch` holds expiry constant (30 s > 0) so
// only tokio's paused virtual clock decides delivery versus timeout, and wall
// time cannot expire the lease on a slow machine.

#[tokio::test(start_paused = true)]
async fn answer_published_just_before_budget_is_delivered() {
    let cache = Arc::new(Cache::default());
    let epoch = Instant::now();
    let start = tokio::time::Instant::now();
    let (release_tx, release_rx) = oneshot::channel();
    let mut waiting = Box::pin(cache.lookup_clock(
        key(0),
        async move {
            release_rx.await.unwrap();
            Ok(Some(30.0))
        },
        move || epoch,
    ));

    // t = 0: lookup is started and waiting (fails immediately if wait is skipped).
    assert_eq!(poll_once(&mut waiting).await, Poll::Pending);
    let mut published = cache.lock().inflight[&key(0)].clone();

    // t = 499 ms (1 ms before the 500 ms limit): still waiting; a shorter limit
    // (e.g. 1 ms or 499 ms) has already timed out here.
    let before_limit = EXPECTED_BUDGET - MARGIN;
    tokio::time::advance(before_limit).await;
    assert!(published.borrow().is_none());
    assert_eq!(poll_once(&mut waiting).await, Poll::Pending);

    // Publish "conductor" at t = 499 ms; the waiter receives it immediately
    // without advancing virtual time further.
    release_tx.send(()).unwrap();
    let answer = (*published.wait_for(Option::is_some).await.unwrap()).unwrap();
    assert_eq!(answer, (epoch + Duration::from_secs(30), true));
    assert_eq!(poll_once(&mut waiting).await, Poll::Ready(true));
    assert_eq!(start.elapsed(), before_limit);
}

#[tokio::test(start_paused = true)]
async fn wait_ends_at_budget_and_late_answer_reaches_cache() {
    let cache = Arc::new(Cache::default());
    let epoch = Instant::now();
    let start = tokio::time::Instant::now();
    let (release_tx, release_rx) = oneshot::channel();
    let mut waiting = Box::pin(cache.lookup_clock(
        key(0),
        async move {
            release_rx.await.unwrap();
            Ok(Some(30.0))
        },
        move || epoch,
    ));

    // t = 0: lookup is started and waiting (fails immediately if wait is skipped).
    assert_eq!(poll_once(&mut waiting).await, Poll::Pending);
    let mut published = cache.lock().inflight[&key(0)].clone();

    // t = 499 ms: wait has not ended early (catches limits shorter than 500 ms).
    tokio::time::advance(EXPECTED_BUDGET - MARGIN).await;
    assert_eq!(poll_once(&mut waiting).await, Poll::Pending);

    // t = 500 ms: wait ends now with `false`, neither sooner nor later. A longer
    // limit (501 ms, 5 s) or a removed timeout returns `Pending` here and fails
    // immediately instead of hanging.
    tokio::time::advance(MARGIN).await;
    assert_eq!(poll_once(&mut waiting).await, Poll::Ready(false));
    assert_eq!(start.elapsed(), EXPECTED_BUDGET);
    drop(waiting);

    // The detached lookup is still in flight and has not populated the cache yet.
    assert!(cache.lock().inflight.contains_key(&key(0)));
    assert!(!cache.lock().hits.contains_key(&key(0)));

    // t = 501 ms (1 ms after the limit): the late answer finishes on the detached
    // task, clears `inflight`, and populates `hits`.
    tokio::time::advance(MARGIN).await;
    release_tx.send(()).unwrap();
    let answer = (*published.wait_for(Option::is_some).await.unwrap()).unwrap();
    assert_eq!(answer, (epoch + Duration::from_secs(30), true));
    assert_eq!(start.elapsed(), EXPECTED_BUDGET + MARGIN);
    assert!(cache.lock().inflight.is_empty());
    assert_eq!(
        cache.lock().hits.get(&key(0)),
        Some(&(epoch + Duration::from_secs(30), true))
    );

    // Next request reads the cached answer synchronously without a second lookup.
    let mut next = Box::pin(cache.lookup_clock(
        key(0),
        async { panic!("late answer was not cached") },
        move || epoch,
    ));
    assert_eq!(poll_once(&mut next).await, Poll::Ready(true));
    assert_eq!(start.elapsed(), EXPECTED_BUDGET + MARGIN);

    // Pin exact sub-millisecond duration as well: tokio's paused timer wheel
    // rounds deadlines up to 1 ms ticks, so a sub-ms shift (e.g. 499.5 ms)
    // still lands on the 500 ms tick above while shifting live expiry a tick
    // earlier whenever a request starts mid-millisecond.
    assert_eq!(BUDGET, EXPECTED_BUDGET);
}

const AGENT: &str = "00000000000000000000000000000001";

fn grant() -> Result<Grants> {
    Ok(vec![("conductor:sample".into(), 60.0)])
}

#[tokio::test(start_paused = true)]
async fn dropped_start_cancels_pending_connection_wait() {
    let connection = Arc::new(tokio::sync::Mutex::new(()));
    let held = connection.lock().await;
    let queued = connection.clone();
    let deadline = Deadline::now() + EXPECTED_BUDGET;
    let (entered, pending) = oneshot::channel();
    let (submit, mut submitted) = oneshot::channel();
    let (done, finished) = oneshot::channel();
    let mut start = Box::pin(brief_with(
        AGENT,
        || 0.0,
        move |wait| async move {
            let result = read_before(
                wait,
                async {
                    let mut lock = Box::pin(queued.lock());
                    assert!(poll_once(&mut lock).await.is_pending());
                    entered.send(()).unwrap();
                    Ok(lock.await)
                },
                |_| async {
                    submit.send(()).unwrap();
                    grant()
                },
            )
            .await;
            done.send(()).unwrap();
            result
        },
    ));
    assert_eq!(poll_once(&mut start).await, Poll::Pending);
    pending.await.unwrap();
    assert!(connection.try_lock().is_err());
    assert_eq!(
        submitted.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    );
    assert_eq!(poll_once(&mut start).await, Poll::Pending);
    drop(start);
    finished.await.unwrap();
    assert!(Deadline::now() < deadline, "waiter survived until timeout");
    assert_eq!(
        submitted.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    );
    drop(held);
    let fresh = brief_with(
        AGENT,
        || 0.0,
        move |wait| async move {
            read_before(wait, async { Ok(connection.lock().await) }, |_| async {
                grant()
            })
            .await
        },
    )
    .await;
    assert!(fresh.contains("conductor for sample."));
}

#[tokio::test(start_paused = true)]
async fn dropped_start_drains_submitted_read() {
    let (submit, submitted) = oneshot::channel();
    let (release, answer) = oneshot::channel();
    let (done, finished) = oneshot::channel();
    let mut start = Box::pin(brief_with(
        AGENT,
        || 0.0,
        move |wait| async move {
            read_before(wait, async { Ok(()) }, |_| async {
                submit.send(()).unwrap();
                answer.await.unwrap();
                done.send(()).unwrap();
                grant()
            })
            .await
        },
    ));
    assert_eq!(poll_once(&mut start).await, Poll::Pending);
    submitted.await.unwrap();
    assert!(!release.is_closed());
    assert_eq!(poll_once(&mut start).await, Poll::Pending);
    drop(start);
    tokio::task::yield_now().await;
    release.send(()).unwrap();
    finished.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn busy_connection_cannot_submit_after_the_start_deadline() {
    let (release, busy) = oneshot::channel();
    let (submitted, mut observed) = oneshot::channel();
    let (done, finished) = oneshot::channel();
    let mut waiting = Box::pin(brief_with(
        AGENT,
        || 0.0,
        move |wait| async move {
            let result = read_before(
                wait,
                async {
                    busy.await.unwrap();
                    Ok(())
                },
                |_| async {
                    submitted.send(()).unwrap();
                    grant()
                },
            )
            .await;
            done.send(()).unwrap();
            result
        },
    ));
    assert_eq!(poll_once(&mut waiting).await, Poll::Pending);
    tokio::task::yield_now().await;
    tokio::time::advance(EXPECTED_BUDGET - MARGIN).await;
    assert_eq!(poll_once(&mut waiting).await, Poll::Pending);
    tokio::time::advance(MARGIN).await;
    assert_eq!(poll_once(&mut waiting).await, Poll::Ready(String::new()));
    let _ = release.send(());
    finished.await.unwrap();
    assert!(matches!(
        observed.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
    // A ready acquisition can win the timer race, even at the deadline.
    let (caller, _keep_alive) = oneshot::channel();
    let late = read_before(
        StartWait {
            deadline: Deadline::now(),
            caller,
        },
        async { Ok(()) },
        |_| async { panic!("submitted too late") },
    )
    .await
    .unwrap();
    assert!(late.is_empty());
}

#[tokio::test(start_paused = true)]
async fn submitted_read_finishes_after_timeout_and_the_next_start_reads_again() {
    let (sent, submitted) = oneshot::channel();
    let (release, answer) = oneshot::channel();
    let (done, finished) = oneshot::channel();
    let mut waiting = Box::pin(brief_with(
        AGENT,
        || 0.0,
        move |wait| async move {
            read_before(wait, async { Ok(()) }, |_| async {
                sent.send(()).unwrap();
                answer.await.unwrap();
                done.send(()).unwrap();
                grant()
            })
            .await
        },
    ));
    assert_eq!(poll_once(&mut waiting).await, Poll::Pending);
    submitted.await.unwrap();
    tokio::time::advance(EXPECTED_BUDGET).await;
    assert_eq!(poll_once(&mut waiting).await, Poll::Ready(String::new()));
    release.send(()).unwrap();
    finished.await.unwrap();

    assert_eq!(
        brief_with(
            AGENT,
            || 0.0,
            |_| async { Err(super::super::error::BoardError::Internal("offline".into())) }
        )
        .await,
        ""
    );
    let fresh = brief_with(
        AGENT,
        || 0.0,
        |_| async {
            tokio::time::advance(EXPECTED_BUDGET - MARGIN).await;
            Ok(vec![("conductor:fresh".into(), 60.0)])
        },
    )
    .await;
    assert!(fresh.contains("conductor for fresh."));
}

#[tokio::test(start_paused = true)]
async fn brief_excludes_expired_and_nonfinite_grants_at_delivery() {
    // The wall clock has advanced across suspend while the timer has not.
    let body = brief_with(
        AGENT,
        || 120.0,
        |_| async {
            Ok(vec![
                ("conductor:expired".into(), 120.0),
                ("conductor:invalid".into(), f64::NAN),
                ("delegate:unbounded".into(), f64::INFINITY),
                ("conductor:third".into(), 121.0),
                ("delegate:first".into(), 121.0),
                ("conductor:first".into(), 121.0),
                ("conductor:sec\nond".into(), 121.0),
            ])
        },
    )
    .await;
    assert!(body.starts_with("\nYou are the maintainer's conductor for first, second and third."));
}
