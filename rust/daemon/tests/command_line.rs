//! `main` settles the daemon's arguments before it starts anything. The
//! parser's own tests are in `src/command_line.rs`.
//!
//! No case opens a listener or reaches a database: the port is one the
//! listener step refuses, as in `security_startup.rs`, so a start is exit 1
//! with the port message. Unix only, because `main` treats its arguments the
//! same on every system.
#![cfg(unix)]

use std::process::Command;

#[test]
fn only_no_argument_or_serve_starts_the_daemon() {
    let home = std::env::temp_dir().join(format!("pl-command-line-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    for (args, code, text) in [
        (&[][..], 1, ":70000: port out of range"),
        (&["serve"], 1, ":70000: port out of range"),
        (&["--help"], 0, "usage: pseudolife-daemon"),
        (&["check-config", "-h"], 0, "usage: pseudolife-daemon"),
        (&["board-audit", "--help"], 2, "nothing was started"),
        (&["check-confg"], 2, "nothing was started"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pseudolife-daemon"))
            .args(args)
            .env_clear()
            .env("HOME", &home)
            .env("PSEUDOLIFE_MCP_DATA_DIR", home.join("data"))
            .env("PSEUDOLIFE_MCP_DATABASE_URL", "postgresql://127.0.0.1:9/x")
            .env("PSEUDOLIFE_MCP_PORT", "70000")
            .current_dir(&home)
            .output()
            .unwrap();
        let (out, err) = (&output.stdout, &output.stderr);
        // Help is the only answer on standard output.
        let (said, silent) = if code == 0 { (out, err) } else { (err, out) };
        let said = String::from_utf8_lossy(said);
        assert_eq!(output.status.code(), Some(code), "{args:?}: {said}");
        assert!(said.contains(text), "{args:?}: {said}");
        assert!(silent.is_empty(), "{args:?}");
    }
    std::fs::remove_dir_all(&home).unwrap();
}
