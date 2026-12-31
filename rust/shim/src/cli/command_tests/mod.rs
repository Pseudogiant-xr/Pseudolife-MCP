//! The Linux database step gives each command test a fresh bank. Child
//! processes see only that bank and a new home, never the operator's setup.

use crate::{bank_for_tests, pg};
use serde_json::Value;
use std::fs::{self, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Command, Output};

mod pairing;
mod recovery;
mod transfer;

struct Bank {
    home: PathBuf,
    dsn: String,
    session: pg::Session,
}

impl Bank {
    async fn new(bank: bank_for_tests::Bank) -> Self {
        let dsn = bank.dsn();
        let home = std::env::temp_dir().join(format!("client-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let session = pg::Session::open_in(
            &pg::Dsn::parse(&dsn).unwrap(),
            &pg::TlsEnvironment::default(),
        )
        .await
        .unwrap();
        Self { home, dsn, session }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(std::env::var_os("PL_CLIENT_UNDER_TEST").unwrap());
        cmd.env_clear()
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env("PATH", &self.home)
            .env("PSEUDOLIFE_MCP_DATABASE_URL", &self.dsn)
            .args(args);
        cmd
    }

    fn run(&self, args: &[&str], expected: i32) -> Output {
        let out = self.command(args).output().unwrap();
        assert_eq!(out.status.code(), Some(expected), "{}", args[0]);
        out
    }

    async fn sql(&self, sql: &str) {
        self.session.client().batch_execute(sql).await.unwrap();
    }

    async fn check(&self, sql: &str) {
        let rows = self.session.client().query(sql, &[]).await.unwrap();
        assert_eq!(rows.len(), 1, "{sql}");
        assert_eq!(rows[0].get::<_, Option<bool>>(0), Some(true), "{sql}");
    }
}

impl Drop for Bank {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

/// reset-ends-every-passkey-sign-in, revoke-ends-the-keys-sign-ins,
/// revoke-already-revoked-ends-nothing. A link sign-in survives both operations.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn passkey_changes_end_only_the_affected_sign_ins() {
    let bank = Bank::new(bank_for_tests::CURRENT).await;
    bank.sql(
        "INSERT INTO maintainer_passkeys
         (credential_id, public_key, alg, label, enrolled_by, state, created_at)
         SELECT id, 'x', -7, id, 'host', 'active', 1 FROM (VALUES ('desktop1'), ('tablet22')) k(id);
         INSERT INTO console_sessions
         (session_id, token_hash, principal, source, issuer, method, created_at, expires_at)
         SELECT id, id, 'owner', 'host', issuer, method, 1, 4000000000 FROM (VALUES
            ('one', 'desktop1', 'passkey'), ('two', 'desktop1', 'passkey'),
            ('three', 'tablet22', 'passkey'), ('four', 'desktop1', 'link')) s(id, issuer, method)",
    )
    .await;
    let revoke = ["maintainer", "revoke", "desktop"];
    bank.run(&revoke, 0);
    bank.check(
        "SELECT count(*) = 4 AND bool_and((revoked_at IS NOT NULL) =
                (session_id IN ('one', 'two'))) FROM console_sessions",
    )
    .await;
    // Model a bank restored from before sign-ins were ended by revocation.
    bank.sql("UPDATE console_sessions SET revoked_at = NULL WHERE session_id = 'one'")
        .await;
    bank.run(&revoke, 0);
    bank.check(
        "SELECT count(*) = 4 AND bool_and((revoked_at IS NOT NULL) =
                (session_id = 'two')) FROM console_sessions",
    )
    .await;
    bank.run(&["maintainer", "reset", "--yes"], 0);
    bank.check(
        "SELECT count(*) = 4 AND bool_and((revoked_at IS NOT NULL) =
                (method = 'passkey')) FROM console_sessions",
    )
    .await;
}

/// check-suite-reserved-in-locks, check-suite-reserved-in-suite. The suite's
/// own lock is free, but a reservation in either directory still counts.
#[tokio::test]
#[ignore = "Linux command checks in database_tests.py"]
async fn suite_reservations_count_in_both_folders() {
    let bank = Bank::new(bank_for_tests::CURRENT).await;
    let leases = bank.home.join("locks");
    let suite = bank.home.join("suite");
    fs::create_dir(&leases).unwrap();
    fs::create_dir(&suite).unwrap();
    File::create(suite.join("full-suite.lock")).unwrap();
    let check = |held: bool| {
        let result = bank
            .command(&["lease", "check", "full-suite", "--json"])
            .env("PSEUDOLIFE_LEASE_LOCK_DIR", &leases)
            .env("PSEUDOLIFE_SUITE_LOCK_DIR", &suite)
            .env("PSEUDOLIFE_SUITE_LEASE", "full-suite")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(i32::from(held)));
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["held"], held);
    };
    for dir in [&leases, &suite] {
        let lock = File::create(dir.join("lease-full-suite.lock")).unwrap();
        lock.try_lock().unwrap();
        check(true);
        drop(lock);
        check(false);
    }
}
