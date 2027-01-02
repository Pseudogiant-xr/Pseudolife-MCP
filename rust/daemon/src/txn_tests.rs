use super::*;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_postgres::NoTls;

// OPEN belongs to the process's one leased writer. Keep isolated peers from
// deliberately exercising that marker concurrently with each other.
pub(crate) static TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn background_recovers_before_write(
    operation: impl for<'a> FnOnce(&'a Client) -> std::pin::Pin<Box<dyn Future<Output = ()> + 'a>>,
) {
    let _test = TESTS.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        startup(&mut stream).await;
        // Refuse recovery: no background statement may be sent after it.
        assert_eq!(query(&mut stream).await, "ROLLBACK");
        terminal_error(&mut stream, "57014").await;
    });
    let dsn = format!(
        "host=127.0.0.1 port={} user=fixture dbname=fixture sslmode=disable",
        address.port()
    );
    let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
    let connection_task = tokio::spawn(connection);
    // Same marker left by a cancelled BEGIN or a failed transaction exit.
    OPEN.store(true, Ordering::SeqCst);
    operation(&client).await;
    let observed = server.await;
    drop(client);
    connection_task.abort();
    OPEN.store(false, Ordering::SeqCst); // isolated peer is gone
    observed.unwrap();
}

async fn nested_writer_adapter_case(outer_run: bool, inner_run: bool) {
    let _test = TESTS.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        startup(&mut stream).await;
        if outer_run {
            assert_eq!(query(&mut stream).await, "BEGIN");
            completion(&mut stream, b"BEGIN\0", b'T').await;
            assert_eq!(query(&mut stream).await, "ROLLBACK");
            completion(&mut stream, b"ROLLBACK\0", b'I').await;
        }
        assert_eq!(query(&mut stream).await, "AFTER NESTED CALL");
        completion(&mut stream, b"SELECT 0\0", b'I').await;
    });
    let dsn = format!(
        "host=127.0.0.1 port={} user=fixture dbname=fixture sslmode=disable",
        address.port()
    );
    let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
    let connection_task = tokio::spawn(connection);
    let client = Arc::new(client);
    let writer = client.clone();
    let mut task = tokio::spawn(async move {
        let body = |c| async move {
            if inner_run {
                run(c, |_| async { Ok::<_, tokio_postgres::Error>(()) }).await
            } else {
                with_client(c, |_| async { Ok::<_, tokio_postgres::Error>(()) }).await
            }
        };
        if outer_run {
            run(&writer, body).await
        } else {
            with_client(&writer, body).await
        }
    });
    let completed = tokio::time::timeout(std::time::Duration::from_secs(1), &mut task).await;
    let rejected = match completed {
        Ok(Err(error)) if error.is_panic() => {
            let payload = error.into_panic();
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
            message
                == Some("writer adapters must not be nested; use the borrowed client inside a body")
        }
        Err(_) => {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            false
        }
        _ => false,
    };
    with_client(&client, |c| async move {
        c.batch_execute("AFTER NESTED CALL").await
    })
    .await
    .unwrap();
    server.await.unwrap();
    assert!(!OPEN.load(Ordering::SeqCst));
    drop(client);
    connection_task.abort();
    assert!(
        rejected,
        "nested writer adapter waited on its own lock instead of panicking with the expected message"
    );
}

#[tokio::test]
async fn nested_run_in_run_fails_fast_and_recovers() {
    nested_writer_adapter_case(true, true).await;
}

#[tokio::test]
async fn nested_with_client_in_run_fails_fast_and_recovers() {
    nested_writer_adapter_case(true, false).await;
}

#[tokio::test]
async fn nested_run_in_with_client_fails_fast_and_recovers() {
    nested_writer_adapter_case(false, true).await;
}

#[tokio::test]
async fn nested_with_client_in_with_client_fails_fast_and_recovers() {
    nested_writer_adapter_case(false, false).await;
}

#[tokio::test]
async fn swallowed_body_error_cannot_report_commit_success() {
    let _test = TESTS.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        startup(&mut stream).await;
        assert_eq!(query(&mut stream).await, "BEGIN");
        completion(&mut stream, b"BEGIN\0", b'T').await;
        assert_eq!(query(&mut stream).await, "INSERT INTO fixture VALUES (1)");
        completion(&mut stream, b"INSERT 0 1\0", b'T').await;
        assert_eq!(query(&mut stream).await, "BROKEN BODY STATEMENT");
        terminal_error(&mut stream, "23505").await;
        let command = query(&mut stream).await;
        let guarded = command == "SELECT 1";
        if guarded {
            terminal_error(&mut stream, "25P02").await;
            assert_eq!(query(&mut stream).await, "ROLLBACK");
        } else {
            assert_eq!(command, "COMMIT");
        }
        // PostgreSQL silently turns COMMIT of an aborted transaction into
        // a successful ROLLBACK command, not an ErrorResponse.
        completion(&mut stream, b"ROLLBACK\0", b'I').await;
        guarded
    });
    let dsn = format!(
        "host=127.0.0.1 port={} user=fixture dbname=fixture sslmode=disable",
        address.port()
    );
    let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
    let connection_task = tokio::spawn(connection);
    let result = run(&client, |c| async move {
        c.batch_execute("INSERT INTO fixture VALUES (1)").await?;
        let _ = c.batch_execute("BROKEN BODY STATEMENT").await;
        Ok::<_, tokio_postgres::Error>(())
    })
    .await;
    let guarded = server.await.unwrap();
    drop(client);
    connection_task.abort();
    assert!(
        guarded && matches!(&result, Err(error) if error.code().unwrap().code() == "25P02"),
        "aborted transaction returned a successful commit"
    );
}

#[derive(Debug)]
enum Failure {
    Operational(tokio_postgres::Error),
    Refusal,
}

impl From<tokio_postgres::Error> for Failure {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Operational(error)
    }
}

async fn message(stream: &mut TcpStream, tag: u8, data: &[u8]) {
    stream.write_u8(tag).await.unwrap();
    stream.write_u32((data.len() + 4) as u32).await.unwrap();
    stream.write_all(data).await.unwrap();
}

pub(crate) async fn completion(stream: &mut TcpStream, tag: &[u8], state: u8) {
    message(stream, b'C', tag).await;
    message(stream, b'Z', &[state]).await;
}

pub(crate) async fn startup(stream: &mut TcpStream) {
    let length = stream.read_u32().await.unwrap();
    let mut data = vec![0; (length - 4) as usize];
    stream.read_exact(&mut data).await.unwrap();
    message(stream, b'R', &0_i32.to_be_bytes()).await;
    message(stream, b'S', b"server_version\x0017.0\0").await;
    message(stream, b'Z', b"I").await;
}

pub(crate) async fn query(stream: &mut TcpStream) -> String {
    assert_eq!(stream.read_u8().await.unwrap(), b'Q');
    let length = stream.read_u32().await.unwrap();
    let mut data = vec![0; (length - 4) as usize];
    stream.read_exact(&mut data).await.unwrap();
    String::from_utf8(data[..data.len() - 1].to_vec()).unwrap()
}

pub(crate) async fn terminal_error(stream: &mut TcpStream, code: &str) {
    let data = format!("SERROR\0VERROR\0C{code}\0Mfixture terminal-command refusal\0\0");
    message(stream, b'E', data.as_bytes()).await;
    message(stream, b'Z', b"E").await;
}

async fn failed_exit_case(mode: &'static str) {
    let _test = TESTS.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        startup(&mut stream).await;
        let mut trace = vec![query(&mut stream).await];
        assert_eq!(trace[0], "BEGIN");
        completion(&mut stream, b"BEGIN\0", b'T').await;
        if mode != "recovery" {
            trace.push(query(&mut stream).await);
            assert_eq!(trace.last().unwrap(), "INSERT INTO fixture VALUES (1)");
            completion(&mut stream, b"INSERT 0 1\0", b'T').await;
        }
        if mode.starts_with("commit") {
            trace.push(query(&mut stream).await);
            assert_eq!(trace.last().unwrap(), "SELECT 1");
            completion(&mut stream, b"SELECT 1\0", b'T').await;
        }
        trace.push(query(&mut stream).await);
        assert_eq!(
            trace.last().unwrap(),
            if mode.starts_with("commit") {
                "COMMIT"
            } else {
                "ROLLBACK"
            }
        );
        terminal_error(&mut stream, "57014").await;
        trace.push(query(&mut stream).await);
        let mut recovered = trace.last().unwrap() == "ROLLBACK";
        if recovered && mode == "commit-cleanup" {
            terminal_error(&mut stream, "57014").await;
            trace.push(query(&mut stream).await);
            recovered = trace.last().unwrap() == "ROLLBACK";
        }
        if recovered {
            completion(&mut stream, b"ROLLBACK\0", b'I').await;
            trace.push(query(&mut stream).await);
        }
        assert_eq!(trace.last().unwrap(), "INSERT INTO fixture VALUES (2)");
        if recovered {
            completion(&mut stream, b"INSERT 0 1\0", b'I').await;
        } else {
            terminal_error(&mut stream, "25P02").await;
        }
        (recovered, trace)
    });
    let dsn = format!(
        "host=127.0.0.1 port={} user=fixture dbname=fixture sslmode=disable",
        address.port()
    );
    let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
    let connection_task = tokio::spawn(connection);
    let client = Arc::new(client);
    let first = if mode == "recovery" {
        let (body_tx, body_rx) = oneshot::channel();
        let writer = client.clone();
        let task = tokio::spawn(async move {
            run(&writer, |_| async move {
                body_tx.send(()).unwrap();
                std::future::pending::<Result<(), tokio_postgres::Error>>().await
            })
            .await
        });
        body_rx.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        with_client(
            &client,
            |c| async move { c.batch_execute("NEVER RUN").await },
        )
        .await
        .map_err(Failure::from)
    } else {
        run(&client, |c| async move {
            c.batch_execute("INSERT INTO fixture VALUES (1)").await?;
            if mode == "body" {
                Err(Failure::Refusal)
            } else {
                Ok(())
            }
        })
        .await
    };
    if mode == "body" {
        assert!(matches!(first, Err(Failure::Refusal)));
    } else {
        assert!(
            matches!(&first, Err(Failure::Operational(error)) if error.code().unwrap().code() == "57014")
        );
    }
    let next = with_client(&client, |c| async move {
        c.batch_execute("INSERT INTO fixture VALUES (2)").await
    })
    .await;
    let (recovered, trace) = server.await.unwrap();
    drop(client);
    connection_task.abort();
    assert!(
        recovered && next.is_ok(),
        "{mode}: next statement received an unrecovered transaction; trace={trace:?}"
    );
}

#[tokio::test]
async fn failed_recovery_rollback_remains_open() {
    failed_exit_case("recovery").await;
}

#[tokio::test]
async fn failed_body_rollback_remains_open() {
    failed_exit_case("body").await;
}

#[tokio::test]
async fn failed_commit_is_cleaned_up() {
    failed_exit_case("commit").await;
}

#[tokio::test]
async fn failed_commit_cleanup_remains_open() {
    failed_exit_case("commit-cleanup").await;
}

#[tokio::test]
async fn cancelled_begin_is_recovered_before_single_statement() {
    let _test = TESTS.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (seen_tx, seen_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        startup(&mut stream).await;
        assert_eq!(query(&mut stream).await, "BEGIN");
        seen_tx.send(()).unwrap();
        release_rx.await.unwrap();
        completion(&mut stream, b"BEGIN\0", b'T').await;
        let mut in_transaction = true;
        let mut trace = vec!["BEGIN".to_string()];
        loop {
            let command = query(&mut stream).await;
            trace.push(command.clone());
            if command == "ROLLBACK" {
                in_transaction = false;
                completion(&mut stream, b"ROLLBACK\0", b'I').await;
            } else {
                assert_eq!(command, "INSERT INTO fixture VALUES (1)");
                completion(
                    &mut stream,
                    b"INSERT 0 1\0",
                    if in_transaction { b'T' } else { b'I' },
                )
                .await;
                return (!in_transaction, trace);
            }
        }
    });
    let dsn = format!(
        "host=127.0.0.1 port={} user=fixture dbname=fixture sslmode=disable",
        address.port()
    );
    let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
    let connection_task = tokio::spawn(connection);
    let client = Arc::new(client);
    let body_ran = Arc::new(AtomicBool::new(false));
    let writer = client.clone();
    let observed = body_ran.clone();
    let task = tokio::spawn(async move {
        run(&writer, |_c| async move {
            observed.store(true, Ordering::SeqCst);
            Ok::<_, tokio_postgres::Error>(())
        })
        .await
    });
    seen_rx.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(!body_ran.load(Ordering::SeqCst));
    release_tx.send(()).unwrap();
    with_client(&client, |c| async move {
        c.batch_execute("INSERT INTO fixture VALUES (1)").await
    })
    .await
    .unwrap();
    let (committed, trace) = server.await.unwrap();
    drop(client);
    connection_task.abort();
    assert!(
        committed,
        "single statement inherited the abandoned transaction"
    );
    assert_eq!(
        trace,
        ["BEGIN", "ROLLBACK", "INSERT INTO fixture VALUES (1)"]
    );
}

#[tokio::test]
async fn recovery_warning_is_not_an_error_when_begin_never_arrived() {
    let _test = TESTS.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        startup(&mut stream).await;
        assert_eq!(query(&mut stream).await, "ROLLBACK");
        message(
            &mut stream,
            b'N',
            b"SWARNING\0VWARNING\0C25P01\0Mthere is no transaction in progress\0\0",
        )
        .await;
        completion(&mut stream, b"ROLLBACK\0", b'I').await;
        assert_eq!(query(&mut stream).await, "INSERT INTO fixture VALUES (1)");
        completion(&mut stream, b"INSERT 0 1\0", b'I').await;
    });
    let dsn = format!(
        "host=127.0.0.1 port={} user=fixture dbname=fixture sslmode=disable",
        address.port()
    );
    let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
    let connection_task = tokio::spawn(connection);
    // The eager marker can remain set even if cancellation occurred before
    // BEGIN was sent. PostgreSQL's idle ROLLBACK is a warning, not failure.
    OPEN.store(true, Ordering::SeqCst);
    with_client(&client, |c| async move {
        c.batch_execute("INSERT INTO fixture VALUES (1)").await
    })
    .await
    .unwrap();
    server.await.unwrap();
    assert!(!OPEN.load(Ordering::SeqCst));
    drop(client);
    connection_task.abort();
}

#[tokio::test]
async fn typed_refusal_rolls_back_prior_write() {
    let _test = TESTS.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        startup(&mut stream).await;
        assert_eq!(query(&mut stream).await, "BEGIN");
        completion(&mut stream, b"BEGIN\0", b'T').await;
        assert_eq!(query(&mut stream).await, "INSERT INTO fixture VALUES (1)");
        completion(&mut stream, b"INSERT 0 1\0", b'T').await;
        assert_eq!(query(&mut stream).await, "ROLLBACK");
        completion(&mut stream, b"ROLLBACK\0", b'I').await;
        assert_eq!(query(&mut stream).await, "INSERT INTO fixture VALUES (2)");
        completion(&mut stream, b"INSERT 0 1\0", b'I').await;
    });
    let dsn = format!(
        "host=127.0.0.1 port={} user=fixture dbname=fixture sslmode=disable",
        address.port()
    );
    let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
    let connection_task = tokio::spawn(connection);
    let result = run(&client, |c| async move {
        c.batch_execute("INSERT INTO fixture VALUES (1)").await?;
        Err::<(), Failure>(Failure::Refusal)
    })
    .await;
    assert!(matches!(result, Err(Failure::Refusal)));
    assert!(!OPEN.load(Ordering::SeqCst));
    with_client(&client, |c| async move {
        c.batch_execute("INSERT INTO fixture VALUES (2)").await
    })
    .await
    .unwrap();
    server.await.unwrap();
    drop(client);
    connection_task.abort();
}

/// One writer transaction against a fixture server whose COMMIT answer is
/// `answer` (`ok`, `error`: a server refusal, `drop`: the connection lost);
/// returns whether the commit-unknown flag was set.
async fn commit_outcome_case(answer: &'static str) -> bool {
    let _test = TESTS.lock().await;
    set_commit_outcome_unknown_for_test(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        startup(&mut stream).await;
        assert_eq!(query(&mut stream).await, "BEGIN");
        completion(&mut stream, b"BEGIN\0", b'T').await;
        assert_eq!(query(&mut stream).await, "INSERT INTO fixture VALUES (1)");
        completion(&mut stream, b"INSERT 0 1\0", b'T').await;
        assert_eq!(query(&mut stream).await, "SELECT 1");
        completion(&mut stream, b"SELECT 1\0", b'T').await;
        assert_eq!(query(&mut stream).await, "COMMIT");
        match answer {
            "ok" => completion(&mut stream, b"COMMIT\0", b'I').await,
            "error" => {
                terminal_error(&mut stream, "40001").await;
                assert_eq!(query(&mut stream).await, "ROLLBACK");
                completion(&mut stream, b"ROLLBACK\0", b'I').await;
            }
            _ => drop(stream),
        }
    });
    let dsn = format!(
        "host=127.0.0.1 port={} user=fixture dbname=fixture sslmode=disable",
        address.port()
    );
    let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
    let connection_task = tokio::spawn(connection);
    let result = run(&client, |c| async move {
        c.batch_execute("INSERT INTO fixture VALUES (1)").await?;
        Ok::<_, tokio_postgres::Error>(())
    })
    .await;
    server.await.unwrap();
    assert_eq!(result.is_ok(), answer == "ok", "{answer}: {result:?}");
    let unknown = commit_outcome_unknown();
    drop(client);
    connection_task.abort();
    // The fixture writer is gone: leave no marker for the next test.
    OPEN.store(false, Ordering::SeqCst);
    COMMIT_SENT.store(false, Ordering::SeqCst);
    set_commit_outcome_unknown_for_test(false);
    unknown
}

/// Every COMMIT failure leaves the resident copy unverifiable, a server
/// refusal as much as a lost reply; a clean commit does not.
#[tokio::test]
async fn a_failed_commit_sets_the_commit_unknown_flag() {
    // (refused, reply lost, committed)
    let seen = (
        commit_outcome_case("error").await,
        commit_outcome_case("drop").await,
        commit_outcome_case("ok").await,
    );
    assert_eq!(seen, (true, true, false));
}

/// A re-read ends the doubt only once its stores are published, never by
/// failing, and never a doubt that a COMMIT raised while it ran.
#[tokio::test]
async fn a_reread_ends_only_the_doubt_it_settles() {
    let _test = TESTS.lock().await;
    let started = || {
        COMMIT_OUTCOME.store(REREADING, Ordering::SeqCst);
        Reread { abandoned: false }
    };
    let during = {
        let _reread = started();
        commit_outcome_unknown()
    };
    let failed = commit_outcome_unknown();
    started().published();
    let published = commit_outcome_unknown();
    let reread = started();
    note_commit_outcome_unknown();
    reread.published();
    let raised_meanwhile = commit_outcome_unknown();
    set_commit_outcome_unknown_for_test(false);
    assert_eq!(
        (during, failed, published, raised_meanwhile),
        (true, true, false, true)
    );
}

/// A transaction abandoned after its COMMIT was sent and before the answer:
/// whether it committed is unknown, so dropping it sets the flag at once
/// (no read waits for the next transaction to notice), and the next writer
/// transaction sets it too as it rolls the leftover back.
#[tokio::test]
async fn a_commit_abandoned_unanswered_sets_the_flag() {
    let _test = TESTS.lock().await;
    set_commit_outcome_unknown_for_test(false);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (sent, commit_seen) = oneshot::channel();
    let (go, answer_late) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        startup(&mut stream).await;
        assert_eq!(query(&mut stream).await, "BEGIN");
        completion(&mut stream, b"BEGIN\0", b'T').await;
        assert_eq!(query(&mut stream).await, "SELECT 1");
        completion(&mut stream, b"SELECT 1\0", b'T').await;
        assert_eq!(query(&mut stream).await, "COMMIT");
        let _ = sent.send(());
        answer_late.await.unwrap();
        // The abandoned request's answer arrives late; the client drops it.
        completion(&mut stream, b"COMMIT\0", b'I').await;
        assert_eq!(query(&mut stream).await, "ROLLBACK");
        completion(&mut stream, b"ROLLBACK\0", b'I').await;
        assert_eq!(query(&mut stream).await, "BEGIN");
        completion(&mut stream, b"BEGIN\0", b'T').await;
        assert_eq!(query(&mut stream).await, "SELECT 1");
        completion(&mut stream, b"SELECT 1\0", b'T').await;
        assert_eq!(query(&mut stream).await, "COMMIT");
        completion(&mut stream, b"COMMIT\0", b'I').await;
    });
    let dsn = format!(
        "host=127.0.0.1 port={} user=fixture dbname=fixture sslmode=disable",
        address.port()
    );
    let (client, connection) = tokio_postgres::connect(&dsn, NoTls).await.unwrap();
    let client = Arc::new(client);
    let connection_task = tokio::spawn(connection);
    let first = {
        let client = client.clone();
        tokio::spawn(async move {
            let _ = run(&client, |_| async { Ok::<_, tokio_postgres::Error>(()) }).await;
        })
    };
    commit_seen.await.unwrap();
    first.abort();
    let _ = first.await;
    assert!(
        commit_outcome_unknown(),
        "dropping a transaction mid-COMMIT sets the flag at once"
    );
    // The next transaction is the backstop for a marker the drop missed.
    set_commit_outcome_unknown_for_test(false);
    go.send(()).unwrap();
    run(&client, |_| async { Ok::<_, tokio_postgres::Error>(()) })
        .await
        .unwrap();
    let unknown = commit_outcome_unknown();
    server.await.unwrap();
    drop(client);
    connection_task.abort();
    OPEN.store(false, Ordering::SeqCst);
    COMMIT_SENT.store(false, Ordering::SeqCst);
    set_commit_outcome_unknown_for_test(false);
    assert!(unknown, "an abandoned COMMIT's outcome is unknown");
}
