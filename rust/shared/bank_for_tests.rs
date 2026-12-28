//! The disposable databases that tests run on, by the variable that names each.
//!
//! A script creates the database, names it in the variable and runs the test,
//! which is `#[ignore]` so that an ordinary run reports it as ignored. Asked
//! for without its database a test panics here, naming the variable. It
//! cannot look for the variable itself and carry on without one: no other
//! Rust file holds such a name as a string
//! (`rust/daemon/harness/test_quiet_tests.py` searches for them).
//! Take the database before anything else a test needs: the CI step that
//! runs these tests without one accepts no other reason to fail.
//!
//! A test changes the database it is given, so one whose name is not a
//! test's is refused here too, before anything connects. Every script names
//! its throwaway databases `pl_cf_...` (`fixture_database_pattern` in
//! `rust/harness_support/database_guard.py`).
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
    /// The database's address. Panics when no script supplied one, or when
    /// it names a database that is not a test's.
    pub(crate) fn dsn(&self) -> String {
        self.checked(std::env::var(self.0).ok())
            .unwrap_or_else(|why| panic!("{why}"))
    }

    fn checked(&self, value: Option<String>) -> Result<String, String> {
        let Some(dsn) = value.filter(|dsn| !dsn.is_empty()) else {
            return Err(format!(
                "{} names no test database: run this test through the script that creates one",
                self.0
            ));
        };
        let config = dsn.parse::<tokio_postgres::Config>().ok();
        let name = config.as_ref().and_then(|config| config.get_dbname());
        let ours = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
        if name
            .and_then(|name| name.strip_prefix("pl_cf_"))
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(ours))
        {
            return Ok(dsn);
        }
        // The name alone, and only a plain one: an address can carry a
        // password, also one given by mistake as the database's name.
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        let shown = match name {
            None => "(none, or an address that cannot be read)",
            Some(name) if name.bytes().all(plain) => name,
            Some(_) => "(not a plain name)",
        };
        Err(format!(
            "{} names the database {shown:?}, which is not a test's: this test changes its \
             database, so the name must be pl_cf_ and lower-case letters, digits or _, as the \
             test scripts name theirs",
            self.0
        ))
    }
}

#[test]
fn a_missing_database_is_refused_and_its_variable_named() {
    for value in [None, Some(String::new())] {
        let why = CURRENT.checked(value).unwrap_err();
        assert!(
            why.starts_with("PL_W1A_TEST_DSN names no test database"),
            "{why}"
        );
    }
}

#[test]
fn a_database_that_is_not_a_tests_is_refused() {
    let refused = |dsn: &str, named: &str| {
        let why = CURRENT.checked(Some(dsn.into())).unwrap_err();
        assert!(
            why.starts_with("PL_W1A_TEST_DSN names the database") && why.contains(named),
            "{why}"
        );
        assert!(!why.contains("secret"), "{why}");
    };
    for name in [
        "pseudolife_memory",
        "my_pl_cf_w1a_1",
        "PL_CF_w1a_1",
        "pl_cf_",
        "pl_cf_w1a-1",
    ] {
        refused(
            &format!("postgresql://u:secret@h/{name}"),
            &format!("{name:?}"),
        );
    }
    for dsn in ["postgresql://u:secret@h", "password=secret", "secret"] {
        refused(dsn, "(none");
    }
    // An address given as the database's name is not repeated either.
    refused(
        "host=h dbname=postgresql://u:secret@h/x",
        "(not a plain name)",
    );
}

#[test]
fn a_tests_database_is_handed_on() {
    for dsn in [
        "postgresql://u:p@127.0.0.1:5433/pl_cf_w1a_1766500000_ab12",
        "postgresql://u:p@127.0.0.1:5433/pl_cf_pgs_identity_17665_ab",
        "host=127.0.0.1 port=5433 user=u dbname=pl_cf_w1a_roles",
    ] {
        assert_eq!(CURRENT.checked(Some(dsn.into())).as_deref(), Ok(dsn));
    }
}
