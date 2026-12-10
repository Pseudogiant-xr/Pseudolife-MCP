//! The disposable board bank `board.boundary` hands the `#[ignore]` board
//! tests that need a real PostgreSQL (`rust/daemon/harness/board/boundary.py`).
//!
//! `board.boundary` decides which server it may use: the Linux dev boxes'
//! test server at 127.0.0.1:5434, or, under `--ci-fixture`, the loopback
//! server a GitHub Actions job started for itself on a port of its own. It
//! passes the port it admitted as `PL_W2F_BOARD_PORT`; without it (a test
//! run by hand) the port must be 5434, as before. Every test still checks
//! the DSN names a `pl_cf_w2f_` database on 127.0.0.1 at that port, so a
//! DSN for any other server or database fails before a connection opens.

/// The port `board.boundary` admitted: `PL_W2F_BOARD_PORT`, or 5434 when it
/// is unset.
pub(crate) fn admitted_port() -> u16 {
    match std::env::var("PL_W2F_BOARD_PORT") {
        Ok(port) => port
            .parse()
            .ok()
            .filter(|port| *port > 0)
            .unwrap_or_else(|| panic!("PL_W2F_BOARD_PORT={port:?} is not a TCP port")),
        Err(std::env::VarError::NotPresent) => 5434,
        Err(err) => panic!("PL_W2F_BOARD_PORT: {err}"),
    }
}

/// `PL_W2F_BOARD_DSN`, checked: a `pl_cf_w2f_` database on 127.0.0.1 at
/// [`admitted_port`].
pub(crate) fn board_dsn() -> String {
    let dsn =
        std::env::var("PL_W2F_BOARD_DSN").expect("board.boundary supplies the disposable DSN");
    let parsed = crate::storage::parse_dsn(&dsn).unwrap();
    assert!(
        parsed
            .get_dbname()
            .is_some_and(|n| n.starts_with("pl_cf_w2f_")),
        "the board fixture DSN must name a pl_cf_w2f_ database"
    );
    assert_eq!(
        parsed.get_ports(),
        &[admitted_port()],
        "the board fixture DSN must use the port board.boundary admitted"
    );
    assert!(
        matches!(parsed.get_hosts(), [tokio_postgres::config::Host::Tcp(h)] if h == "127.0.0.1"),
        "the board fixture DSN must name 127.0.0.1"
    );
    dsn
}
