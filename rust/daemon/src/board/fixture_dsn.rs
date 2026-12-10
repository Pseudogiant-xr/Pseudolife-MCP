//! The disposable board bank `board.boundary` hands the `#[ignore]` board
//! tests that need a real PostgreSQL (`rust/daemon/harness/board/boundary.py`).
//!
//! `board.boundary` decides which server it may use: the Linux dev boxes'
//! test server at 127.0.0.1:5434, or, under `--ci-fixture`, the loopback
//! server a GitHub Actions job started for itself on a port of its own. It
//! passes the port it admitted as `PL_W2F_BOARD_PORT`; without it (a test
//! run by hand) the port must be 5434, as before, and a port other than 5434
//! is accepted only inside a GitHub Actions job, as `board.boundary` admits
//! one. Every test still checks the DSN names a `pl_cf_w2f_` database on
//! 127.0.0.1 at that port, so a DSN for any other server or database fails
//! before a connection opens.

/// The Linux dev boxes' test server port (docs/dev/dev-machines.md).
const DEV_BOX_PORT: u16 = 5434;

/// The port `board.boundary` admitted: `PL_W2F_BOARD_PORT`, or 5434 when it
/// is unset.
pub(crate) fn admitted_port() -> u16 {
    let value = match std::env::var("PL_W2F_BOARD_PORT") {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(err) => panic!("PL_W2F_BOARD_PORT: {err}"),
    };
    let actions = std::env::var("GITHUB_ACTIONS").is_ok_and(|value| value == "true");
    admit_port(value.as_deref(), actions).unwrap_or_else(|why| panic!("{why}"))
}

fn admit_port(value: Option<&str>, actions: bool) -> Result<u16, String> {
    let Some(value) = value else {
        return Ok(DEV_BOX_PORT);
    };
    let port = value
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| format!("PL_W2F_BOARD_PORT={value:?} is not a TCP port"))?;
    if port != DEV_BOX_PORT && !actions {
        return Err(format!(
            "PL_W2F_BOARD_PORT={port}: a port other than {DEV_BOX_PORT} is admitted only in a \
             GitHub Actions job's own server (board.boundary --ci-fixture); outside one, run \
             the test through board.boundary against 127.0.0.1:{DEV_BOX_PORT}"
        ));
    }
    Ok(port)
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
        "the board fixture DSN must use the port board.boundary admitted \
         (PL_W2F_BOARD_PORT, or {DEV_BOX_PORT} when unset)"
    );
    assert!(
        matches!(parsed.get_hosts(), [tokio_postgres::config::Host::Tcp(h)] if h == "127.0.0.1"),
        "the board fixture DSN must name 127.0.0.1"
    );
    dsn
}

#[cfg(test)]
mod tests {
    use super::admit_port;

    #[test]
    fn unset_means_the_dev_box_port() {
        assert_eq!(admit_port(None, false), Ok(5434));
        assert_eq!(admit_port(Some("5434"), false), Ok(5434));
    }

    #[test]
    fn another_port_only_inside_github_actions() {
        assert_eq!(admit_port(Some("5432"), true), Ok(5432));
        let refused = admit_port(Some("5432"), false).unwrap_err();
        assert!(refused.contains("PL_W2F_BOARD_PORT=5432"), "{refused}");
    }

    #[test]
    fn a_value_that_is_not_a_port_is_refused() {
        for value in ["", "0", "65536", "54x4", " 5434"] {
            assert!(admit_port(Some(value), true).is_err(), "{value:?}");
        }
    }
}
