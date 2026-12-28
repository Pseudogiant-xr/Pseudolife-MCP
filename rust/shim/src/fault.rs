//! For the tests that stop a run after every single write: the process ends at
//! the point the environment names, with nothing cleaned up, as a kill ends
//! it. Outside the unit tests a point does nothing.

/// A write just happened.
#[inline(always)]
pub(crate) fn point() {
    #[cfg(test)]
    counted();
}

/// The point to end at, counted from 1.
#[cfg(test)]
pub(crate) const STOP_AT: &str = "PSEUDOLIFE_UNIT_TEST_STOP_AT";
/// How a stopped process ends.
#[cfg(test)]
pub(crate) const STOPPED: i32 = 97;

#[cfg(test)]
fn counted() {
    use std::sync::{
        LazyLock,
        atomic::{AtomicU32, Ordering},
    };
    static STOP: LazyLock<Option<u32>> =
        LazyLock::new(|| std::env::var(STOP_AT).ok()?.parse().ok());
    static PASSED: AtomicU32 = AtomicU32::new(0);
    if let Some(stop) = *STOP
        && PASSED.fetch_add(1, Ordering::SeqCst) + 1 == stop
    {
        // No destructor runs, so no half-written state is tidied away.
        std::process::exit(STOPPED);
    }
}
