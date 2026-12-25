use super::*;

#[test]
fn writer_session_detects_a_half_open_connection() {
    // Matched to the lease connection's server-side keepalive (60 s idle,
    // every 10 s, three tries), so the client never gives up first.
    let config = session_config(&parse_dsn("host=127.0.0.1 port=9 user=fixture").unwrap());
    assert!(config.get_keepalives(), "writer keepalives are off");
    assert_eq!(config.get_keepalives_idle(), Duration::from_secs(60));
    assert_eq!(
        config.get_keepalives_interval(),
        Some(Duration::from_secs(10))
    );
    assert_eq!(config.get_keepalives_retries(), Some(3));
    assert_eq!(
        config.get_tcp_user_timeout(),
        Some(&Duration::from_secs(90))
    );
    assert!(config.get_application_name().is_some());
    assert_eq!(LEASE_KEEPALIVE[0], ("tcp_keepalives_idle", 60));
    assert_eq!(LEASE_KEEPALIVE[1], ("tcp_keepalives_interval", 10));
    assert_eq!(LEASE_KEEPALIVE[2], ("tcp_keepalives_count", 3));
}

#[test]
fn repr_matches_python() {
    assert_eq!(py_repr("pl_bank"), "'pl_bank'");
    assert_eq!(py_repr(""), "''");
    assert_eq!(py_repr("it's"), "\"it's\"");
    assert_eq!(py_repr("both ' and \""), "'both \\' and \"'");
    assert_eq!(
        py_repr("a\\b\tc\nd\re\x01\x7f"),
        "'a\\\\b\\tc\\nd\\re\\x01\\x7f'"
    );
    assert_eq!(
        py_repr("caf\u{e9}\u{a0}\u{2028}"),
        "'caf\u{e9}\\xa0\\u2028'"
    );
    // Python 3.11 escapes unassigned (U+0378, U+1FFFF) and private-use
    // (U+E000) code points, and keeps a Unicode 14 addition (U+1FAE8 is
    // unassigned there, U+1F979 is assigned).
    assert_eq!(
        py_repr("\u{378}\u{e000}\u{1ffff}\u{1f979}\u{1fae8}"),
        "'\\u0378\\ue000\\U0001ffff\u{1f979}\\U0001fae8'"
    );
}

#[test]
fn printable_table_matches_cpython() {
    use sha2::{Digest, Sha256};
    let mut bits = Vec::with_capacity(0x110000);
    for n in 0u32..0x110000 {
        let nonprintable = match char::from_u32(n) {
            Some(c) => !py_printable(c),
            None => true, // the surrogates: category Cs
        };
        bits.push(u8::from(nonprintable));
    }
    assert_eq!(
        hex::encode(Sha256::digest(&bits)),
        crate::py_repr_unicode14::NONPRINTABLE_SHA256
    );
}

/// The old copy against the library, before it goes: every character alone,
/// between letters, and with each choice of quotes.
#[test]
fn old_repr_and_library_agree_on_every_character() {
    use pseudolife_shared::py_repr::{printable, repr};
    let mut count = 0usize;
    for c in '\0'..=char::MAX {
        assert_eq!(py_printable(c), printable(c), "{c:?}");
        for text in [
            format!("{c}"),
            format!("a{c}b"),
            format!("{c}'"),
            format!("{c}\""),
            format!("'{c}\""),
        ] {
            assert_eq!(py_repr(&text), repr(&text), "{text:?}");
            count += 1;
        }
    }
    println!("COMPARED {count} texts");
    assert_eq!(count, (0x110000 - 0x800) * 5);
}

#[test]
fn lease_message_matches_python() {
    // The text postgres.py:_describe_lease_holder builds for these inputs.
    let tail = ". A bank has exactly one writer, because two would each save slots \
from their own resident copy and erase each other's history. Stop that process first \
(for the Docker daemon: `docker compose -f ops/docker-compose.yml stop pseudolife-daemon`), \
or point this one at a different database.";
    assert_eq!(
        lease_holder_message("pl_x", &[]),
        format!(
            "another process holds the writer lease on bank 'pl_x': a session that \
released it a moment ago (retry){tail}"
        )
    );
    assert_eq!(
        lease_holder_message(
            "pl_x",
            &[(41, Some("pseudolife-mcp pid=7 serve".into())), (42, None)]
        ),
        format!(
            "another process holds the writer lease on bank 'pl_x': backend pid 41 \
(application_name 'pseudolife-mcp pid=7 serve'), backend pid 42 (application_name ''){tail}"
        )
    );
}

#[test]
fn search_path_rule() {
    assert_eq!(search_path_refusal("public"), None);
    assert_eq!(search_path_refusal("public, \"$user\""), None);
    assert_eq!(search_path_refusal(" \"public\" "), None);
    let shadow = search_path_refusal("\"$user\", public").unwrap();
    assert_eq!(
        shadow,
        "search_path resolves $user (role 'pseudolife', which is also a schema name) \
ahead of public (got '\"$user\", public') — this shadows the real bank. \
Pin search_path to public first."
    );
    let missing = search_path_refusal("pseudolife").unwrap();
    assert_eq!(
        missing,
        "search_path must include 'public' (got 'pseudolife'); the real bank lives in \
public — refusing to run against a shadow schema."
    );
    assert_eq!(py_strip("\u{1c} public\u{a0}"), "public");
}

#[test]
fn application_name_is_bounded() {
    let name = application_name();
    assert!(name.starts_with("pseudolife-mcp pid="));
    assert!(name.len() <= 63);
    assert_eq!(truncate_bytes(&"\u{e9}".repeat(40), 63).len(), 62);
}

#[test]
fn dsn_forms_parse() {
    let url = parse_dsn("postgresql://u:p@127.0.0.1:5433/pl_cf_w1a_x").unwrap();
    assert_eq!(url.get_dbname(), Some("pl_cf_w1a_x"));
    assert_eq!(url.get_application_name(), None);
    let kv = parse_dsn("host=127.0.0.1 port=5433 dbname=pl_cf_w1a_x application_name=me").unwrap();
    assert_eq!(kv.get_application_name(), Some("me"));
    assert!(parse_dsn("postgresql://u@h/db?bogus_option=1").is_err());
}

// ---- database tests: a disposable bank named by PL_W1A_TEST_DSN ----------

/// One test at a time on the shared disposable bank: they take its lease.
static DB: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn test_dsn() -> String {
    std::env::var("PL_W1A_TEST_DSN")
        .ok()
        .filter(|d| !d.is_empty())
        .expect("PL_W1A_TEST_DSN must name a disposable bank")
}

async fn side_client(dsn: &str) -> (Client, JoinHandle<()>) {
    connect(&parse_dsn(dsn).unwrap(), Duration::from_secs(10))
        .await
        .unwrap()
}

struct TemporaryRole {
    config: Config,
    name: Option<String>,
    grants: bool,
}

impl TemporaryRole {
    async fn create(dsn: &str, client: &Client, suffix: &str) -> Self {
        let row = client
            .query_one(
                "SELECT rolcreaterole OR rolsuper, rolsuper FROM pg_roles WHERE rolname = current_user",
                &[],
            )
            .await
            .unwrap();
        assert!(
            row.get::<_, bool>(0),
            "the test login needs CREATEROLE for the temporary-role database tests"
        );
        let pid: i32 = client
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        let name = format!("s3_shadow_{suffix}_{pid}");
        let config = parse_dsn(dsn).unwrap();
        // Activate cleanup only after CREATE succeeds: a name collision must
        // never give the guard ownership of somebody else's role.
        client
            .batch_execute(&format!("CREATE ROLE {name} NOLOGIN"))
            .await
            .unwrap();
        let mut guard = Self {
            config,
            name: Some(name.clone()),
            grants: false,
        };
        let can_set = row.get::<_, bool>(1)
            || client
                .query_one(
                    "SELECT pg_has_role(current_user, $1::name, CASE WHEN \
                     current_setting('server_version_num')::int >= 160000 \
                     THEN 'SET' ELSE 'MEMBER' END)",
                    &[&name],
                )
                .await
                .unwrap()
                .get::<_, bool>(0);
        if !can_set {
            guard.cleanup().expect("remove unusable temporary role");
            panic!(
                "the test login cannot SET the role it created: it needs createrole_self_grant = 'set'"
            );
        }
        guard
    }

    fn name(&self) -> &str {
        self.name.as_deref().unwrap()
    }

    fn cleanup(&mut self) -> Result<(), String> {
        let Some(name) = self.name.clone() else {
            return Ok(());
        };
        let config = self.config.clone();
        let revoke = if self.grants {
            format!(
                "REVOKE ALL ON ALL TABLES IN SCHEMA public FROM {name}; REVOKE ALL ON SCHEMA public FROM {name};"
            )
        } else {
            String::new()
        };
        // Drop also runs during unwinding and runtime shutdown, so cleanup
        // must not depend on the test's Tokio executor making progress.
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| "create temporary-role cleanup runtime".to_string())?
                .block_on(async move {
                    let (client, task) = connect(&config, Duration::from_secs(10))
                        .await
                        .map_err(|_| "connect for temporary-role cleanup".to_string())?;
                    let result = client
                        .batch_execute(&format!(
                            "SET lock_timeout = '5s'; SET statement_timeout = '10s'; \
                             {revoke} DROP ROLE {name}"
                        ))
                        .await
                        .map_err(|error| error.to_string());
                    drop(client);
                    let _ = task.await;
                    result
                })
        })
        .join()
        .map_err(|_| "temporary-role cleanup thread panicked".to_string())??;
        self.name = None;
        Ok(())
    }
}

impl Drop for TemporaryRole {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            if std::thread::panicking() {
                eprintln!("temporary-role cleanup failed during panic: {error}");
            } else {
                panic!("temporary-role cleanup failed: {error}");
            }
        }
    }
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_temporary_role_is_removed_after_panic() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    let (client, task) = side_client(&dsn).await;
    let mut role = TemporaryRole::create(&dsn, &client, "panic").await;
    let name = role.name().to_string();
    let writer = Storage::open(&dsn).await.unwrap();
    role.grants = true;
    client
        .batch_execute(&format!(
            "GRANT USAGE ON SCHEMA public TO {name}; \
             GRANT SELECT ON ALL TABLES IN SCHEMA public TO {name}"
        ))
        .await
        .unwrap();
    assert!(
        client
            .query_one(
                "SELECT has_table_privilege($1::name, 'public.episodes', 'SELECT')",
                &[&name],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _role = role;
        panic!("exercise temporary-role cleanup during panic");
    }));
    assert!(panic.is_err());
    assert!(
        client
            .query_opt("SELECT 1 FROM pg_roles WHERE rolname = $1", &[&name])
            .await
            .unwrap()
            .is_none()
    );
    writer.close().await;
    drop(client);
    let _ = task.await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_second_writer_is_refused_and_epoch_counts() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    let first = Storage::open(&dsn).await.expect("first open");
    let e1 = first.lease_epoch();
    assert!(e1 >= 1);
    let dbname = parse_dsn(&dsn).unwrap().get_dbname().unwrap().to_string();
    match Storage::open(&dsn).await {
        Err(OpenError::LeaseHeld(msg)) => {
            let head =
                format!("another process holds the writer lease on bank '{dbname}': backend pid ");
            assert!(msg.starts_with(&head), "{msg}");
            assert!(
                msg.contains("(application_name 'pseudolife-mcp pid="),
                "{msg}"
            );
        }
        Err(e) => panic!("expected LeaseHeld, got {e:?}"),
        Ok(_) => panic!("a second writer opened the bank"),
    }
    first.check_search_path().await.expect("search_path");
    first.ping().await.expect("ping");
    first.close().await;
    let second = Storage::open(&dsn).await.expect("reopen after close");
    assert_eq!(second.lease_epoch(), e1 + 1);
    second.close().await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_shadow_never_takes_the_lease_even_after_reconnect() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    let (client, task) = side_client(&dsn).await;
    let mut role_guard = TemporaryRole::create(&dsn, &client, "reader").await;
    drop(client);
    let _ = task.await;
    let role = role_guard.name().to_string();
    let writer = Storage::open(&dsn).await.unwrap();
    let epoch = writer.lease_epoch();
    let refused = Storage::open_read_only(&dsn)
        .await
        .err()
        .expect("writer credentials must be refused");
    assert!(format!("{refused:?}").contains("pseudolife_shadow DSN"));
    role_guard.grants = true;
    writer.client().batch_execute(&format!("GRANT USAGE ON SCHEMA public TO {role}; GRANT SELECT ON ALL TABLES IN SCHEMA public TO {role}")).await.unwrap();
    let mut reader_config = parse_dsn(&dsn).unwrap();
    let options = format!(
        "{} -c role={role}",
        reader_config.get_options().unwrap_or("")
    );
    reader_config.options(&options);
    for table in [
        "entries",
        "facts",
        "world_facts",
        "lessons",
        "episodes",
        "cms_counters",
        "meta",
    ] {
        for privilege in ["INSERT", "UPDATE", "DELETE", "TRUNCATE"] {
            writer
                .client()
                .batch_execute(&format!("GRANT {privilege} ON {table} TO {role}"))
                .await
                .unwrap();
            let refused = Storage::read_only_session(reader_config.clone())
                .await
                .err()
                .expect("hydrated-table write privilege must refuse startup");
            assert!(format!("{refused:?}").contains("pseudolife_shadow DSN"));
            writer
                .client()
                .batch_execute(&format!("REVOKE {privilege} ON {table} FROM {role}"))
                .await
                .unwrap();
        }
    }
    let shadow = Storage::read_only_session(reader_config).await.unwrap();
    assert!(shadow.read_only());
    let marker = shadow.shadow_marker().await.unwrap();
    assert_eq!(shadow.shadow_marker().await.unwrap(), marker);
    writer
        .client()
        .execute(
            "INSERT INTO episodes(id,title,started_at) VALUES ('shadow-marker','before',1)",
            &[],
        )
        .await
        .unwrap();
    let inserted = shadow.shadow_marker().await.unwrap();
    assert_ne!(inserted, marker);
    writer
        .client()
        .execute(
            "UPDATE episodes SET title='after' WHERE id='shadow-marker'",
            &[],
        )
        .await
        .unwrap();
    assert_ne!(shadow.shadow_marker().await.unwrap(), inserted);
    writer
        .client()
        .execute("DELETE FROM episodes WHERE id='shadow-marker'", &[])
        .await
        .unwrap();
    assert_eq!(shadow.shadow_marker().await.unwrap(), marker);
    let mut board = crate::board::db::Conn::new(dsn.clone()).with_read_only(true);
    let board_client = board.client().await.unwrap();
    assert!(
        board_client
            .query_one(
                "SELECT current_setting('default_transaction_read_only')='on'",
                &[]
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
    );
    assert!(
        board_client
            .execute(
                "INSERT INTO meta VALUES ('shadow_board_forbidden','true')",
                &[]
            )
            .await
            .is_err()
    );
    drop(board);
    shadow.ping().await.unwrap();
    assert_eq!(
        read_lease_epoch(shadow.client()).await.unwrap(),
        Some(epoch)
    );
    assert!(
        shadow
            .client()
            .execute("INSERT INTO meta VALUES ('shadow_forbidden', 'true')", &[])
            .await
            .is_err()
    );
    let replacement = shadow.reopen().await.unwrap();
    assert!(replacement.read_only());
    assert_eq!(
        read_lease_epoch(replacement.client()).await.unwrap(),
        Some(epoch)
    );
    writer.close().await;
    // Reconnecting after the real writer exits must not take its place.
    let replacement2 = replacement.reopen().await.unwrap();
    let next_writer = Storage::open(&dsn).await.unwrap();
    assert_eq!(next_writer.lease_epoch(), epoch + 1);
    replacement2.close().await;
    replacement.close().await;
    shadow.close().await;
    role_guard.cleanup().expect("remove shadow reader role");
    assert!(
        next_writer
            .client()
            .query_opt("SELECT 1 FROM pg_roles WHERE rolname = $1", &[&role])
            .await
            .unwrap()
            .is_none()
    );
    next_writer.close().await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_non_number_epoch_restarts_at_one() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    let s = Storage::open(&dsn).await.expect("open");
    s.client()
        .batch_execute("UPDATE meta SET value = '\"x\"'::jsonb WHERE key = 'writer_lease_epoch'")
        .await
        .unwrap();
    s.close().await;
    let s = Storage::open(&dsn).await.expect("reopen");
    assert_eq!(s.lease_epoch(), 1);
    s.close().await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_dimension_mismatch_is_refused() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    Storage::open(&dsn).await.expect("open").close().await;
    let (c, t) = side_client(&dsn).await;
    c.batch_execute("ALTER TABLE public.entries ALTER COLUMN embedding TYPE vector(384)")
        .await
        .unwrap();
    let refused = Storage::open(&dsn).await;
    c.batch_execute("ALTER TABLE public.entries ALTER COLUMN embedding TYPE vector(1024)")
        .await
        .unwrap();
    drop(c);
    let _ = t.await;
    match refused {
        Err(OpenError::Refused(msg)) => assert_eq!(msg, schema::dim_mismatch_message(384)),
        Err(e) => panic!("expected Refused, got {e:?}"),
        Ok(_) => panic!("opened a 384-d bank"),
    }
    // The refusal released the lease: the next open succeeds at once.
    Storage::open(&dsn)
        .await
        .expect("open after refusal")
        .close()
        .await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_bank_id_retry_gate_and_cache() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    let (c, t) = side_client(&dsn).await;
    let s = Storage::open(&dsn).await.expect("open");
    c.batch_execute("DELETE FROM meta WHERE key = 'coordination_bank_id'")
        .await
        .unwrap();
    assert_eq!(s.cached_bank_id().await, None);
    c.batch_execute(
        "INSERT INTO meta (key, value) VALUES ('coordination_bank_id', '\"bank-1\"'::jsonb)",
    )
    .await
    .unwrap();
    // Inside the 60 s window armed by the first attempt: not read again.
    assert_eq!(s.cached_bank_id().await, None);
    s.close().await;
    let s = Storage::open(&dsn).await.expect("reopen");
    assert_eq!(s.cached_bank_id().await.as_deref(), Some("bank-1"));
    c.batch_execute("DELETE FROM meta WHERE key = 'coordination_bank_id'")
        .await
        .unwrap();
    // Found once, never read again.
    assert_eq!(s.cached_bank_id().await.as_deref(), Some("bank-1"));
    s.close().await;
    drop(c);
    let _ = t.await;
}

#[tokio::test]
async fn db_connect_failure_is_failed() {
    // Port 1 on loopback refuses at once; no database is touched.
    match Storage::open("postgresql://nobody@127.0.0.1:1/pl_cf_w1a_none").await {
        Err(OpenError::Failed(_)) => {}
        Err(e) => panic!("expected Failed, got {e:?}"),
        Ok(_) => panic!("opened a closed port"),
    }
}

/// Opens the bank named by PL_W1A_OPEN_DSN once and closes it: the Rust half
/// of the database-state comparison against Python's constructor.
#[tokio::test]
async fn db_open_once_for_state_compare() {
    let Some(dsn) = std::env::var("PL_W1A_OPEN_DSN")
        .ok()
        .filter(|d| !d.is_empty())
    else {
        eprintln!("PL_W1A_OPEN_DSN unset: skipping");
        return;
    };
    // This hook is harness-only: independently verify the connected server
    // before dispatching the constructor which executes DDL.
    let (check, task) = side_client(&dsn).await;
    let name = simple_value(&check, "SELECT current_database()")
        .await
        .unwrap()
        .flatten()
        .unwrap();
    assert!(
        name.starts_with("pl_cf_"),
        "state comparison requires a disposable harness bank"
    );
    assert_eq!(Some(name.as_str()), parse_dsn(&dsn).unwrap().get_dbname());
    drop(check);
    let _ = task.await;
    let result = Storage::open(&dsn).await;
    if let Ok(expected) = std::env::var("PL_SCHEMA_EXPECT_REFUSAL") {
        match result {
            Err(OpenError::Refused(message)) => assert!(message.contains(&expected), "{message}"),
            Err(error) => panic!("expected schema refusal, got {error:?}"),
            Ok(s) => {
                s.close().await;
                panic!("opened a refused schema");
            }
        }
        return;
    }
    let s = result.expect("open");
    s.check_search_path().await.expect("search_path");
    s.close().await;
}

/// Schema-only fixture initialization, without relation seeds or writer epoch.
#[tokio::test]
async fn db_ensure_schema_once_for_state_compare() {
    let Ok(dsn) = std::env::var("PL_W1A_OPEN_DSN") else {
        eprintln!("PL_W1A_OPEN_DSN unset: skipping");
        return;
    };
    let (client, task) = side_client(&dsn).await;
    let name = simple_value(&client, "SELECT current_database()")
        .await
        .unwrap()
        .flatten()
        .unwrap();
    assert!(
        name.starts_with("pl_cf_"),
        "requires a disposable harness bank"
    );
    assert_eq!(Some(name.as_str()), parse_dsn(&dsn).unwrap().get_dbname());
    client
        .batch_execute("SET search_path TO public")
        .await
        .unwrap();
    ensure_schema(&client)
        .await
        .expect("schema-only initialization");
    drop(client);
    let _ = task.await;
    println!("schema-only initialized");
}

// ---- writer-session probe and reconnect (postgres.py `conn`, verify) ----

/// Ends `s`'s writer session from a side connection, as a PostgreSQL restart
/// or an idle-session kill would, and waits until the client has seen it.
async fn kill_writer(s: &Storage, dsn: &str) {
    let pid: i32 = s
        .client()
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);
    let (c, t) = side_client(dsn).await;
    c.execute("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap();
    // Until the backend has gone, lease and all, and the client knows.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let alive: i64 = c
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE pid = $1",
                &[&pid],
            )
            .await
            .unwrap()
            .get(0);
        if alive == 0 && s.client().is_closed() {
            break;
        }
        assert!(Instant::now() < deadline, "the killed session never ended");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(c);
    let _ = t.await;
}

fn handover_message(from: i64, to: i64) -> String {
    format!(
        "another writer held this bank while this process was disconnected \
         (lease epoch {from} -> {to}); its resident copy may be stale, so \
         nothing is served or saved until it re-reads the bank"
    )
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_live_writer_session_is_kept() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    let s = Storage::open(&dsn).await.expect("open");
    s.forget_probe();
    assert!(s.verify_writer_session().await.expect("verify").is_none());
    s.close().await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_dead_writer_session_reconnects_without_a_handover() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    let s = Storage::open(&dsn).await.expect("open");
    let e1 = s.lease_epoch();
    kill_writer(&s, &dsn).await;
    let fresh = s
        .verify_writer_session()
        .await
        .expect("verify")
        .expect("a dead session is replaced");
    assert_eq!(fresh.lease_epoch(), e1 + 1, "the reconnect bumps the epoch");
    assert_eq!(fresh.resident_invalidated(), None, "no other writer ran");
    fresh
        .client()
        .batch_execute("SELECT 1")
        .await
        .expect("live");
    fresh.ping().await.expect("ping");
    // The replacement holds the lease: a second writer is still refused.
    assert!(matches!(
        Storage::open(&dsn).await,
        Err(OpenError::LeaseHeld(_))
    ));
    drop(s);
    fresh.close().await;
}

/// A reconnect that wins the lease and then fails reading its epoch is
/// retried at once, as Python's `verify_writer_session` reaches `self.conn`
/// a second time (postgres.py:555-568): one failure costs nothing; two are
/// tolerated (no session, nothing cached) and the next call reconnects.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_reconnect_failing_after_the_lease_is_retried_once() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    // A panic below must not leave injected failures for the next test.
    struct ResetInjection;
    impl Drop for ResetInjection {
        fn drop(&mut self) {
            INJECT_EPOCH_READ_FAILURES.store(0, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let _reset = ResetInjection;
    let s = Storage::open(&dsn).await.expect("open");
    let e1 = s.lease_epoch();
    kill_writer(&s, &dsn).await;
    INJECT_EPOCH_READ_FAILURES.store(1, std::sync::atomic::Ordering::SeqCst);
    let fresh = s
        .verify_writer_session()
        .await
        .expect("verify")
        .expect("the immediate retry replaces the session");
    assert_eq!(
        INJECT_EPOCH_READ_FAILURES.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(
        fresh.lease_epoch(),
        e1 + 1,
        "the failed attempt bumped nothing"
    );
    fresh.ping().await.expect("ping");
    drop(s);

    // Two failures in a row: tolerated, and the next call reconnects.
    let e2 = fresh.lease_epoch();
    kill_writer(&fresh, &dsn).await;
    INJECT_EPOCH_READ_FAILURES.store(2, std::sync::atomic::Ordering::SeqCst);
    assert!(
        fresh
            .verify_writer_session()
            .await
            .expect("tolerated")
            .is_none()
    );
    assert_eq!(
        INJECT_EPOCH_READ_FAILURES.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let later = fresh
        .verify_writer_session()
        .await
        .expect("verify")
        .expect("the next call reconnects");
    assert_eq!(later.lease_epoch(), e2 + 1);
    drop(fresh);
    later.close().await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_reconnect_after_another_writer_flags_the_handover() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    let s = Storage::open(&dsn).await.expect("open");
    let e1 = s.lease_epoch();
    kill_writer(&s, &dsn).await;
    let other = Storage::open(&dsn)
        .await
        .expect("another writer takes the bank");
    assert_eq!(other.lease_epoch(), e1 + 1);
    other.close().await;
    let fresh = s
        .verify_writer_session()
        .await
        .expect("verify")
        .expect("replaced");
    assert_eq!(fresh.lease_epoch(), e1 + 2);
    let message = handover_message(e1, e1 + 1);
    assert_eq!(
        fresh.resident_invalidated().as_deref(),
        Some(message.as_str())
    );
    // /health reports it until the owner has re-read the bank.
    assert_eq!(fresh.ping().await, Err(message));
    fresh.acknowledge_rehydration();
    assert_eq!(fresh.resident_invalidated(), None);
    fresh.ping().await.expect("ping after the re-read");
    drop(s);
    fresh.close().await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_reconnect_refused_while_another_writer_holds_the_lease() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    let s = Storage::open(&dsn).await.expect("open");
    let e1 = s.lease_epoch();
    kill_writer(&s, &dsn).await;
    let other = Storage::open(&dsn)
        .await
        .expect("another writer takes the bank");
    let refused = s.verify_writer_session().await.err().expect("refused");
    let dbname = parse_dsn(&dsn).unwrap().get_dbname().unwrap().to_string();
    assert!(
        refused.starts_with(&format!(
            "another process holds the writer lease on bank '{dbname}': backend pid "
        )),
        "{refused}"
    );
    // ping reports the lost lease while its holder is there.
    assert_eq!(s.ping().await, Err(refused.clone()));
    // Inside the retry window the cached refusal answers at once, without
    // another lease wait (_LEASE_WAIT is 2 s).
    let started = Instant::now();
    assert_eq!(s.verify_writer_session().await.err(), Some(refused));
    assert!(started.elapsed() < Duration::from_millis(1500));
    other.close().await;
    // The holder left: ping no longer reports the old refusal.
    s.ping().await.expect("ping once the holder is gone");
    tokio::time::sleep(LEASE_RETRY).await;
    let fresh = s
        .verify_writer_session()
        .await
        .expect("verify after the window")
        .expect("replaced");
    assert_eq!(fresh.lease_epoch(), e1 + 2);
    assert_eq!(
        fresh.resident_invalidated(),
        Some(handover_message(e1, e1 + 1))
    );
    drop(s);
    fresh.close().await;
}

async fn meta_text(c: &Client, key: &str) -> Option<String> {
    c.query_opt("SELECT value::text FROM meta WHERE key = $1", &[&key])
        .await
        .unwrap()
        .map(|r| r.get(0))
}

async fn set_stamp(c: &Client, stamp: &str) {
    c.execute(
        "UPDATE meta SET value = $1::text::jsonb WHERE key = 'schema_version'",
        &[&stamp],
    )
    .await
    .unwrap();
}

/// Issue #909, gap 1: a newer build upgrades the bank while this writer
/// is disconnected. The reconnect refuses it with the start refusal,
/// writes nothing (no epoch bump, no stamp change), lets go of the lease,
/// and serves again once the bank is restored to a stamp it can serve.
#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_reconnect_refuses_a_bank_restamped_while_disconnected() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    Storage::open(&dsn)
        .await
        .expect("stamp the bank")
        .close()
        .await;
    let (c, t) = side_client(&dsn).await;
    let current = meta_text(&c, "schema_version").await.expect("stamped");
    for (stamp, refusal) in [
        (
            (schema::SCHEMA_META_VERSION + 1).to_string(),
            "is newer than this build",
        ),
        ("\"57\"".to_string(), "must be a positive integer"),
    ] {
        let mut s = Storage::open(&dsn).await.expect("open");
        let e1 = s.lease_epoch();
        kill_writer(&s, &dsn).await;
        set_stamp(&c, &stamp).await;
        let refused = s.verify_writer_session().await.err().expect("refused");
        assert!(refused.contains(refusal), "{refused}");
        assert!(refused.contains("--state-archive <state.tgz>"), "{refused}");
        assert_eq!(meta_text(&c, "schema_version").await, Some(stamp.clone()));
        assert_eq!(
            meta_text(&c, "writer_lease_epoch").await,
            Some(e1.to_string()),
            "the refused reconnect wrote no epoch"
        );
        // The refused session is closed, so another opener wins the lease
        // (and is then refused by the stamp, not by the lease).
        assert!(matches!(
            Storage::open(&dsn).await,
            Err(OpenError::Refused(m)) if m.contains(refusal)
        ));
        // ping reports it, and inside the window the cached refusal answers.
        assert_eq!(s.ping().await, Err(refused.clone()));
        let started = Instant::now();
        assert_eq!(s.verify_writer_session().await.err(), Some(refused));
        assert!(started.elapsed() < Duration::from_millis(1500));
        // Past the window with the server unreachable, the refusal stands:
        // an outage must not hand the resident copy back to callers.
        tokio::time::sleep(LEASE_RETRY).await;
        let reachable = std::mem::replace(
            &mut s.base,
            parse_dsn("postgresql://nobody@127.0.0.1:1/pl_cf_w1a_none").unwrap(),
        );
        let held = s.verify_writer_session().await.err();
        assert!(
            held.as_deref().is_some_and(|m| m.contains(refusal)),
            "{held:?}"
        );
        assert!(
            held.as_deref()
                .is_some_and(|m| m.ends_with("so this refusal may be out of date.")),
            "{held:?}"
        );
        assert_eq!(
            s.verify_writer_session().await.err(),
            held,
            "inside the reconnect window"
        );
        s.base = reachable;
        // Restored to a stamp this build serves: ping stops reporting it,
        // and the next reconnect takes the bank back but makes the owner
        // re-read it first (a restore may have kept this lease epoch).
        set_stamp(&c, &current).await;
        s.ping().await.expect("ping after the restore");
        tokio::time::sleep(RECONNECT_RETRY).await;
        let fresh = s
            .verify_writer_session()
            .await
            .expect("verify after the window")
            .expect("replaced");
        assert_eq!(fresh.lease_epoch(), e1 + 1);
        let reread = "this bank carried a schema stamp this build refused while this process was disconnected; it opens again, but its resident copy may be stale, so nothing is served or saved until it re-reads the bank";
        assert_eq!(fresh.resident_invalidated().as_deref(), Some(reread));
        assert_eq!(fresh.ping().await, Err(reread.to_string()));
        fresh.acknowledge_rehydration();
        fresh.ping().await.expect("ping after the re-read");
        drop(s);
        fresh.close().await;
    }
    set_stamp(&c, &current).await;
    drop(c);
    let _ = t.await;
}

#[tokio::test]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank"]
async fn db_unreachable_reconnect_is_tolerated_and_retried_after_its_window() {
    let dsn = test_dsn();
    let _guard = DB.lock().await;
    let mut s = Storage::open(&dsn).await.expect("open");
    let e1 = s.lease_epoch();
    kill_writer(&s, &dsn).await;
    // The server is unreachable: port 1 on loopback refuses at once.
    let reachable = std::mem::replace(
        &mut s.base,
        parse_dsn("postgresql://nobody@127.0.0.1:1/pl_cf_w1a_none").unwrap(),
    );
    assert!(
        s.verify_writer_session()
            .await
            .expect("tolerated")
            .is_none()
    );
    let failure = s
        .session
        .lock()
        .unwrap()
        .reconnect_error
        .clone()
        .expect("recorded");
    assert!(failure.starts_with("reconnect failed: "), "{failure}");
    // Reachable again, but inside the window no attempt is made.
    s.base = reachable;
    assert!(
        s.verify_writer_session()
            .await
            .expect("tolerated")
            .is_none()
    );
    tokio::time::sleep(RECONNECT_RETRY).await;
    let fresh = s
        .verify_writer_session()
        .await
        .expect("verify after the window")
        .expect("replaced");
    assert_eq!(fresh.lease_epoch(), e1 + 1);
    assert_eq!(fresh.resident_invalidated(), None);
    drop(s);
    fresh.close().await;
}
