//! Temporary signal ownership while updater commands own process groups.
//! Nested commands defer re-raising until the enclosing cleanup scope finishes.
#![allow(unsafe_code)]
use std::{
    cell::Cell,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

static COMMAND: Mutex<()> = Mutex::new(());
static RECEIVED: AtomicI32 = AtomicI32::new(0);
static LATEST: AtomicI32 = AtomicI32::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);
/// A cancelling signal arrived during this process's run, never reset: a
/// caller that keeps going after a command returns (`connect`) checks it.
static CANCELLED: AtomicBool = AtomicBool::new(false);
static SUSPEND: AtomicBool = AtomicBool::new(false);
static STOPPED_NANOS: AtomicU64 = AtomicU64::new(0);
/// The latest cancelling signal came from a process (`kill`), not from the
/// kernel on the terminal's behalf (Ctrl-C, Ctrl-\, a hang-up), which
/// reaches the whole foreground process group by itself.
static FROM_PROCESS: AtomicBool = AtomicBool::new(false);
thread_local! { static DEPTH: Cell<usize> = const { Cell::new(0) }; }

extern "C" fn receive(signal: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    if signal == libc::SIGTSTP {
        SUSPEND.store(true, Ordering::Relaxed);
    } else {
        // SAFETY: the kernel passes a valid siginfo with SA_SIGINFO; reading
        // the sender's pid is async-signal-safe.
        let sender = if info.is_null() {
            0
        } else {
            unsafe { (*info).si_pid() }
        };
        FROM_PROCESS.store(sender != 0, Ordering::Relaxed);
        CANCELLED.store(true, Ordering::Relaxed);
        record(signal);
    }
}

/// Leaves a cancelling signal for the command that owns the scope. Apart
/// from `CANCELLED`, which is never reset: a test that records an interrupt
/// here cannot cancel another test of its process (#1608, #1928).
fn record(signal: libc::c_int) {
    let _ = RECEIVED.compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed);
    LATEST.store(signal, Ordering::Relaxed);
    COUNT.fetch_add(1, Ordering::Release);
}

pub(super) struct Guard {
    previous: Vec<(i32, libc::sigaction)>,
    _command: Option<MutexGuard<'static, ()>>,
}

impl Guard {
    pub(super) fn new() -> std::io::Result<Self> {
        if DEPTH.get() != 0 {
            DEPTH.set(DEPTH.get() + 1);
            return Ok(Self {
                previous: Vec::new(),
                _command: None,
            });
        }
        let command = COMMAND.lock().unwrap_or_else(|e| e.into_inner());
        RECEIVED.store(0, Ordering::Relaxed);
        LATEST.store(0, Ordering::Relaxed);
        COUNT.store(0, Ordering::Relaxed);
        SUSPEND.store(false, Ordering::Relaxed);
        STOPPED_NANOS.store(0, Ordering::Relaxed);
        DEPTH.set(1);
        let mut guard = Self {
            previous: Vec::new(),
            _command: Some(command),
        };
        for signal in [
            libc::SIGINT,
            libc::SIGTERM,
            libc::SIGHUP,
            libc::SIGQUIT,
            libc::SIGTSTP,
        ] {
            // SAFETY: initialized buffers, a static atomic-only handler, and
            // process-wide serialization of updater signal ownership.
            unsafe {
                let mut previous: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut previous) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Background shells may deliberately ignore interrupts.
                if previous.sa_sigaction == libc::SIG_IGN {
                    continue;
                }
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = receive as *const () as libc::sighandler_t;
                action.sa_flags = libc::SA_SIGINFO;
                libc::sigemptyset(&mut action.sa_mask);
                if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                guard.previous.push((signal, previous));
            }
        }
        Ok(guard)
    }
}

/// Runs `f` as inside an owned signal scope, for a test that sets a pending
/// interrupt: nested guards install no handler and re-raise nothing.
#[cfg(test)]
pub(super) fn in_test_scope<T>(f: impl FnOnce() -> T) -> T {
    let _command = COMMAND.lock().unwrap_or_else(|e| e.into_inner());
    RECEIVED.store(0, Ordering::Relaxed);
    DEPTH.set(DEPTH.get() + 1);
    let result = f();
    DEPTH.set(DEPTH.get() - 1);
    RECEIVED.store(0, Ordering::Relaxed);
    result
}

/// A pending interrupt, as the handler records one (tests only).
#[cfg(test)]
pub(super) fn set_pending_for_test(signal: i32) {
    RECEIVED.store(signal, Ordering::Relaxed);
}

pub(super) fn cancelled() -> bool {
    CANCELLED.load(Ordering::Relaxed)
}

pub(super) fn received() -> i32 {
    RECEIVED.load(Ordering::Relaxed)
}

/// Clears the pending cancelling signal and returns it, with whether a
/// process sent the latest one: a caller that let a child it waits for
/// handle the signal does not re-raise it at the end of its scope.
pub(super) fn take() -> (i32, bool) {
    (
        RECEIVED.swap(0, Ordering::Relaxed),
        FROM_PROCESS.load(Ordering::Relaxed),
    )
}

pub(super) fn owns_scope() -> bool {
    DEPTH.get() != 0
}

/// Allow only an explicitly owned recovery action to run after cancellation.
/// A further signal still cancels that action; the first signal remains pending
/// for the outer guard when recovery finishes.
pub(super) struct CleanupSignal(i32);
impl CleanupSignal {
    pub(super) fn new() -> Self {
        Self(RECEIVED.swap(0, Ordering::Relaxed))
    }
}
impl Drop for CleanupSignal {
    fn drop(&mut self) {
        if self.0 != 0 {
            let _ = RECEIVED.compare_exchange(0, self.0, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

fn suspend(group: Option<u32>) {
    if SUSPEND.swap(false, Ordering::Relaxed) {
        let stopped = std::time::Instant::now();
        // SAFETY: group is the owned child's process group, captured at spawn.
        // SIGSTOP stops this process even in an orphaned background group. After
        // the shell continues us, continue the isolated child group as well.
        unsafe {
            if let Some(group) = group {
                libc::kill(-(group as i32), libc::SIGTSTP);
            }
            libc::raise(libc::SIGSTOP);
            if let Some(group) = group {
                libc::kill(-(group as i32), libc::SIGCONT);
            }
        }
        STOPPED_NANOS.fetch_add(
            stopped.elapsed().as_nanos().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
    }
}

/// Preserve the remaining command budget across terminal suspension. The
/// signal future records stopped time before this future is polled on resume.
pub(super) async fn timeout<F: std::future::Future>(
    duration: Duration,
    future: F,
) -> Result<F::Output, tokio::time::error::Elapsed> {
    let mut stopped = STOPPED_NANOS.load(Ordering::Relaxed);
    let mut deadline = tokio::time::Instant::now() + duration;
    tokio::pin!(future);
    loop {
        // Borrow the same pinned future: extending an expired wall-clock timer
        // must not cancel or restart the command and its output readers.
        let result = tokio::time::timeout_at(deadline, &mut future).await;
        let total = STOPPED_NANOS.load(Ordering::Relaxed);
        if result.is_ok() || total == stopped {
            return result;
        }
        deadline += Duration::from_nanos(total.saturating_sub(stopped));
        stopped = total;
    }
}

pub(super) fn checkpoint() -> i32 {
    suspend(None);
    received()
}

/// A health retry delay remains interruptible.
pub(super) fn sleep(duration: Duration) {
    let start = std::time::Instant::now();
    while start.elapsed() < duration && checkpoint() == 0 {
        std::thread::sleep(
            duration
                .saturating_sub(start.elapsed())
                .min(Duration::from_millis(20)),
        );
    }
}

pub(super) async fn wait(group: Option<u32>) -> i32 {
    loop {
        suspend(group);
        let signal = received();
        if signal != 0 {
            return signal;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Forward repeated interrupts without extending the original cleanup deadline.
pub(super) async fn terminate(child: &mut dyn process_wrap::tokio::ChildWrapper, signal: i32) {
    // Recovery may follow earlier interrupted commands. Only signals arriving
    // after this cancellation belong to this child's repeated-interrupt loop.
    let mut seen = COUNT.load(Ordering::Acquire);
    let _ = child.signal(signal);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let group = child.id();
    loop {
        tokio::select! {
            _ = tokio::time::timeout_at(deadline, child.wait()) => break,
            _ = async {
                while COUNT.load(Ordering::Acquire) <= seen {
                    suspend(group);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            } => {
                seen = COUNT.load(Ordering::Acquire);
                let _ = child.signal(LATEST.load(Ordering::Relaxed));
            }
        }
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

impl Drop for Guard {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get() - 1);
        if self._command.is_none() {
            return;
        }
        for (signal, previous) in &self.previous {
            // SAFETY: restore the exact disposition saved by this outer guard.
            unsafe { libc::sigaction(*signal, previous, std::ptr::null_mut()) };
        }
        let signal = received();
        if signal != 0 {
            // SAFETY: owned commands and enclosing recovery actions have now
            // finished. Restore normal signal exit semantics. A returning custom
            // handler must not allow the update to begin another mutation.
            unsafe { libc::raise(signal) };
            std::process::exit(128 + signal);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use process_wrap::tokio::ChildWrapper;
    use std::{future::Future, os::unix::process::ExitStatusExt, pin::Pin, process::ExitStatus};

    // Record forwarding calls directly: ordinary Unix signals can coalesce,
    // hiding duplicate delivery in a real child-process assertion.
    #[derive(Debug, Default)]
    struct RecordingChild(Mutex<Vec<i32>>);
    impl ChildWrapper for RecordingChild {
        fn inner(&self) -> &dyn ChildWrapper {
            self
        }
        fn inner_mut(&mut self) -> &mut dyn ChildWrapper {
            self
        }
        fn into_inner(self: Box<Self>) -> Box<dyn ChildWrapper> {
            self
        }
        fn id(&self) -> Option<u32> {
            None
        }
        fn signal(&self, signal: i32) -> std::io::Result<()> {
            self.0.lock().unwrap().push(signal);
            Ok(())
        }
        fn start_kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn wait(
            &mut self,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<ExitStatus>> + Send + '_>> {
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                Ok(ExitStatus::from_raw(0))
            })
        }
    }

    #[test]
    fn recovery_interrupt_is_forwarded_once() {
        // Serialize with live signal scopes, but do not install handlers or
        // re-raise the synthetic interrupts used by this forwarding oracle.
        let _command = COMMAND.lock().unwrap_or_else(|e| e.into_inner());
        RECEIVED.store(0, Ordering::Relaxed);
        COUNT.store(0, Ordering::Relaxed);
        record(libc::SIGINT); // Interrupt the owned work.
        let recovery = CleanupSignal::new();
        assert_eq!(received(), 0);
        record(libc::SIGINT); // One more Ctrl+C during its cleanup.
        let mut child = RecordingChild::default();
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(terminate(&mut child, received()));
        drop(recovery);
        RECEIVED.store(0, Ordering::Relaxed);
        assert_eq!(*child.0.lock().unwrap(), [libc::SIGINT]);
        assert!(!cancelled(), "cancelled the other tests of this process");
    }
}
