//! The disposable databases that tests run on, by the variable that names each.
//!
//! A script creates the database, names it in the variable and runs the test,
//! which is `#[ignore]` so that an ordinary run reports it as ignored. Asked
//! for without its database a test panics here, naming the variable. It
//! cannot look for the variable itself and carry on without one: the names
//! stand in no other Rust file (`rust/daemon/harness/test_quiet_tests.py`
//! searches for them).
//!
//! A new database test takes its database with `.dsn()`, is `#[ignore]`, and
//! joins a selection that runs it (`run_in_ci` in
//! `rust/daemon/harness/ignored_tests.py` lists them).

// The daemon and the client each include this file and use their own few.
#![allow(dead_code)]

/// One test database. Only this file can name one.
pub(crate) struct Bank(&'static str);

/// A bank at today's schema (`database_tests.py`).
pub(crate) const CURRENT: Bank = Bank("PL_W1A_TEST_DSN");
/// A database without tables (`database_tests.py`).
pub(crate) const EMPTY: Bank = Bank("PL_W1A_EMPTY_DSN");
/// A `pl_cf_w2d_` bank for memory traces (`database_tests.py`).
pub(crate) const TRACES: Bank = Bank("PL_W2D_GUARD_DSN");
/// The bank two writers take in turn (`writer_session_cases.py`).
pub(crate) const WRITER_SESSION: Bank = Bank("PL_PGS_WRITER_DSN");
/// A bank for one test through a whole service (`startup_ci.py`,
/// `BANK_IDENTITY_CHECKS`).
pub(crate) const SERVICE: Bank = Bank("PL_BANK_IDENTITY_TEST_DSN");
/// The read-only shadow's bank (`startup_ci.py`, `shadow_refresh`).
pub(crate) const SHADOW: Bank = Bank("PL_SHADOW_REFRESH_DSN");
/// The bank with an abandoned writer transaction (`startup_ci.py`).
pub(crate) const WRITER_GUARD: Bank = Bank("PL_PGS_WRITER_GUARD_DSN");
/// The bank whose rows are hydrated (`startup_ci.py`).
pub(crate) const HYDRATION: Bank = Bank("PL_PGS_MUTATION_DSN");
/// A seeded startup case (`startup_cases.py`).
pub(crate) const STARTUP: Bank = Bank("PL_PGS_STARTUP_DSN");
/// The clock retry's bank (`clock_retry_cases.py`).
pub(crate) const CLOCK_RETRY: Bank = Bank("PL_PGS_CLOCK_RETRY_DSN");
/// The bank a schema case opens (`schema_cases.py`, `test_schema_executor.py`).
pub(crate) const OPENED: Bank = Bank("PL_W1A_OPEN_DSN");
/// The board's bank (`board/boundary.py`; `board/fixture_dsn.rs` checks it).
pub(crate) const BOARD: Bank = Bank("PL_W2F_BOARD_DSN");

impl Bank {
    /// The database's address. Panics when no script supplied one.
    pub(crate) fn dsn(&self) -> String {
        self.required(std::env::var(self.0).ok())
    }

    fn required(&self, value: Option<String>) -> String {
        value.filter(|dsn| !dsn.is_empty()).unwrap_or_else(|| {
            panic!(
                "{} names no test database: run this test through the script that creates one",
                self.0
            )
        })
    }
}

#[test]
#[should_panic(expected = "PL_W1A_TEST_DSN names no test database")]
fn an_unset_variable_panics_and_is_named() {
    CURRENT.required(None);
}

#[test]
#[should_panic(expected = "PL_W1A_TEST_DSN names no test database")]
fn an_empty_variable_panics_and_is_named() {
    CURRENT.required(Some(String::new()));
}

#[test]
fn a_named_database_is_handed_on() {
    assert_eq!(
        CURRENT.required(Some("postgresql://h/d".into())),
        "postgresql://h/d"
    );
}
