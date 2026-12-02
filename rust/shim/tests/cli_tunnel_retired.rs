#![forbid(unsafe_code)]
//! `tunnel` was retired: every form, including help and the vendor
//! client's hidden `tunnel shim` bridge, refuses with exit 2, prints nothing
//! on stdout, changes nothing (a leftover store is neither read into a change
//! nor created), opens no connection, and names this platform's manual
//! cleanup of a setup an earlier release left. Unrelated commands answer as
//! before.
mod common;
use common::cli::cleared_command;
use std::{
    net::TcpListener,
    path::{Path, PathBuf},
    process::Output,
};

const RETIRED: &str = "pseudolife-mcp tunnel was retired";

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tunnel-retired-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn store(&self) -> PathBuf {
        self.0.join(".pseudolife-mcp").join("tunnel")
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A loopback listener named as the daemon; any accepted connection fails.
struct Listener(TcpListener);
impl Listener {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self(listener)
    }
    fn url(&self) -> String {
        format!("http://{}", self.0.local_addr().unwrap())
    }
    fn assert_untouched(&self) {
        assert_eq!(
            self.0.accept().map(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "a retired tunnel form connected to the daemon URL"
        );
    }
}

/// The client with a cleared environment, a disposable home and the
/// listener as its daemon.
fn run(home: &Home, args: &[&str]) -> Output {
    let listener = Listener::new();
    let output = cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")))
        .current_dir(&home.0)
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("APPDATA", home.0.join("roaming"))
        .env("LOCALAPPDATA", home.0.join("local"))
        .env("XDG_CONFIG_HOME", home.0.join("config"))
        .env("CLAUDE_CONFIG_DIR", home.0.join("claude"))
        .env("CODEX_HOME", home.0.join("codex"))
        .env("PSEUDOLIFE_MCP_DAEMON_URL", listener.url())
        .env("BROWSER", "pl-retired-no-browser")
        .env("COLUMNS", "100")
        .args(args)
        .output()
        .unwrap();
    listener.assert_untouched();
    output
}

fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path.clone());
                out.push((path, b"dir".to_vec()));
            } else {
                out.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

/// Every form a person, a script, a service or the vendor client may still
/// type, valid or not under the retired command.
const FORMS: &[&[&str]] = &[
    &["tunnel"],
    &["tunnel", "--help"],
    &["tunnel", "-h"],
    &["tunnel", "status"],
    &["tunnel", "status", "--json"],
    &["tunnel", "run", "--profile", "dot"],
    &["tunnel", "stop", "--profile", "dot"],
    &["tunnel", "update", "--profile-dir", "elsewhere"],
    &["tunnel", "verify"],
    &["tunnel", "doctor"],
    &["tunnel", "setup", "--accept-access", "--read-key"],
    &["tunnel", "service", "remove", "--profile", "dot"],
    &["tunnel", "shim"],
    &["tunnel", "no-such-action", "--bogus"],
];

/// This platform's autostart removal, as the refusal must name it.
fn platform_cleanup() -> &'static [&'static str] {
    if cfg!(windows) {
        &[
            "schtasks /End /TN pseudolife-tunnel-<profile>",
            "schtasks /Delete /TN pseudolife-tunnel-<profile> /F",
            r"%USERPROFILE%\.pseudolife-mcp\tunnel",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "launchctl bootout gui/$(id -u)/pseudolife-tunnel-<profile>",
            "~/Library/LaunchAgents/pseudolife-tunnel-<profile>.plist",
            "~/.pseudolife-mcp/tunnel",
        ]
    } else {
        &[
            "systemctl --user disable --now pseudolife-tunnel-<profile>.service",
            "~/.config/systemd/user/pseudolife-tunnel-<profile>.service",
            "/etc/systemd/system/pseudolife-tunnel-<profile>.service",
            "loginctl disable-linger",
            "~/.pseudolife-mcp/tunnel",
        ]
    }
}

fn assert_retired(home: &Home, args: &[&str]) -> String {
    let before = tree(&home.0);
    let output = run(home, args);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
    assert!(output.stdout.is_empty(), "{args:?} wrote stdout");
    assert!(stderr.starts_with(RETIRED), "{args:?}: {stderr}");
    assert!(
        stderr.contains("Nothing was changed."),
        "{args:?}: {stderr}"
    );
    for url in [
        "https://platform.openai.com/settings/organization/api-keys",
        "https://platform.openai.com/settings/organization/tunnels",
        "https://chatgpt.com/plugins",
    ] {
        assert!(stderr.contains(url), "{args:?} lacks {url}: {stderr}");
    }
    for line in platform_cleanup() {
        assert!(stderr.contains(line), "{args:?} lacks {line}: {stderr}");
    }
    assert!(
        !stderr.contains("is deferred in this candidate"),
        "{args:?}: {stderr}"
    );
    assert!(tree(&home.0) == before, "{args:?} changed the home");
    stderr
}

#[test]
fn every_tunnel_form_refuses_naming_the_cleanup_and_changes_nothing() {
    let home = Home::new();
    let first = assert_retired(&home, FORMS[0]);
    for form in &FORMS[1..] {
        // The text is fixed: no form reads its arguments into it.
        assert_eq!(assert_retired(&home, form), first, "{form:?}");
    }
    assert!(!home.store().exists(), "a retired form created the store");
}

#[test]
fn a_leftover_store_is_left_exactly_as_it_was() {
    let home = Home::new();
    let store = home.store();
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("dot.profile.json"), b"{\"name\": \"dot\"}").unwrap();
    std::fs::write(store.join("dot.key"), b"not-a-real-key").unwrap();
    std::fs::write(store.join("dot.process.json"), b"{\"pid\": 1}").unwrap();
    for form in FORMS {
        assert_retired(&home, form);
    }
}

/// Near miss: commands beside `tunnel` (and ones whose names share its
/// letters or its old neighbours) answer their own help exactly as before.
#[test]
fn unrelated_commands_are_not_refused_as_tunnel() {
    let home = Home::new();
    for args in [
        &["move", "--help"][..],
        &["expose", "--help"],
        &["connect", "--help"],
        &["--help"],
    ] {
        let output = run(&home, args);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
        assert!(!stdout.is_empty(), "{args:?}");
        assert!(!stdout.contains(RETIRED), "{args:?}: {stdout}");
        assert!(!stderr.contains(RETIRED), "{args:?}: {stderr}");
    }
    // A mode that only starts with the same letters is not `tunnel`.
    let output = run(&home, &["tunnels"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains(RETIRED), "{stderr}");
}
