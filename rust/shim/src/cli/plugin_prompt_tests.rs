use super::*;
use crate::setup::codex::connection_bytes;
use std::path::PathBuf;

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("plugin-prompt-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&path).unwrap();
        Self(path)
    }
    fn private(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        crate::board::state::atomic_create(&path, bytes).unwrap();
        path
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn only_the_hosts_own_session_id_counts() {
    let cases: [(&str, Option<&str>); 10] = [
        (r#"{"session_id":"a.B_9-"}"#, Some("a.B_9-")),
        (
            r#"{"prompt":"{\"session_id\":\"evil\"}","session_id":"own"}"#,
            Some("own"),
        ),
        // A nested object's key is not the host's.
        (
            r#"{"x":{"session_id":"evil"},"session_id":"own"}"#,
            Some("own"),
        ),
        // Half a surrogate pair in the prompt: no JSON text, still a prompt.
        (
            r#"{"prompt":"cut \ud83d {\"session_id\":\"evil\"}","session_id": "own"}"#,
            Some("own"),
        ),
        (r#"{"prompt":"\ud83d","session_id":"bad id"}"#, None),
        (r#"{"prompt":"\ud83d session_id","x":1}"#, None),
        (r#"{"session_id":"a/b"}"#, None),
        (r#"{"session_id":""}"#, None),
        (r#"{"session_id":7}"#, None),
        ("", None),
    ];
    for (input, expected) in cases {
        assert_eq!(session(input.as_bytes()).as_deref(), expected, "{input}");
    }
    let long = |n| format!(r#"{{"session_id":"{}"}}"#, "x".repeat(n));
    assert!(session(long(128).as_bytes()).is_some());
    assert!(session(long(129).as_bytes()).is_none());
}

#[test]
fn a_name_lookup_that_hangs_does_not_hold_the_prompt() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let started = std::time::Instant::now();
    // What `lookup_host` does with the system's resolver.
    let answer = finish(runtime, async {
        let lookup = tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(10)));
        tokio::time::timeout(Duration::from_millis(50), lookup).await
    });
    assert!(answer.is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn an_address_ends_at_its_port() {
    for (given, used) in [
        ("http://127.0.0.1:8765", Some("http://127.0.0.1:8765")),
        (
            "https://bank.example.com/",
            Some("https://bank.example.com"),
        ),
        ("http://bank//", None),
        ("http://bank/x", None),
        ("http://bank?", None),
        ("http://bank#", None),
        ("http://user@bank", None),
        ("HTTP://bank", None),
        ("bank:8765", None),
        ("http://", None),
    ] {
        assert_eq!(address(given).as_deref(), used, "{given}");
    }
}

#[test]
fn the_login_goes_where_the_scripts_send_it() {
    const URL: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
    const FILE: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
    const TOKEN: &str = "PSEUDOLIFE_MCP_TOKEN";
    const BANK: &str = "http://127.0.0.1:1234";
    let folder = Folder::new();
    let text = |path: PathBuf| path.to_str().unwrap().to_owned();
    let mine = text(folder.private("mine", b"mine-token\r\n"));
    let other = text(folder.private("other", b"other-token\n"));
    let bad = text(folder.private("bad", b"two words\n"));
    let gone = text(folder.0.join("gone"));
    let run = |codex, variables: &[(&str, &str)], saved: Option<Saved>| {
        login_from(
            codex,
            |name| {
                let found = variables.iter().find(|(known, _)| *known == name);
                found.map(|(_, value)| value.into())
            },
            || saved,
        )
    };
    let sent = |url: &str, token: Option<&str>| Some((url.to_owned(), token.map(str::to_owned)));
    let saved = |url: &str, file: &str| Some(Some((url.to_owned(), file.to_owned())));
    let default = crate::daemon_url::DEFAULT_URL;

    // Claude Code never looks at Codex's connection.
    let never = || saved("http://codex.example.com:1", &other);
    assert_eq!(run(false, &[], never()), sent(default, None));
    assert_eq!(
        run(false, &[(TOKEN, "t")], never()),
        sent(default, Some("t"))
    );
    assert_eq!(
        run(
            false,
            &[(URL, "http://127.0.0.1:1234/"), (FILE, &mine), (TOKEN, "t")],
            never()
        ),
        sent(BANK, Some("mine-token"))
    );
    // A named file that gives no token sends nothing, whatever else is set.
    for file in [&bad, &gone, "~/token"] {
        assert_eq!(
            run(false, &[(FILE, file), (TOKEN, "t")], never()),
            None,
            "{file}"
        );
    }

    // Codex without a saved connection: the variables.
    assert_eq!(
        run(true, &[(TOKEN, "t")], Some(None)),
        sent(default, Some("t"))
    );
    // One that cannot be used sends nothing.
    assert_eq!(run(true, &[(TOKEN, "t")], None), None);
    // Without a token file it is an open bank, and no variable counts.
    let open = || saved(BANK, "");
    assert_eq!(
        run(
            true,
            &[(URL, "http://x:1"), (FILE, &mine), (TOKEN, "t")],
            open()
        ),
        sent(BANK, None)
    );
    // Saved as a whole, it counts before the variables.
    let whole = || saved(BANK, &mine);
    assert_eq!(run(true, &[], whole()), sent(BANK, Some("mine-token")));
    assert_eq!(
        run(true, &[(URL, "http://x:1"), (FILE, &other)], whole()),
        sent(BANK, Some("mine-token"))
    );
    // Its token file is unusable: the variables may only repeat its address.
    let half = || saved(BANK, &gone);
    assert_eq!(run(true, &[(TOKEN, "t")], half()), None);
    assert_eq!(
        run(true, &[(URL, "http://x:1"), (FILE, &other)], half()),
        None
    );
    assert_eq!(run(true, &[(FILE, &other)], half()), None);
    assert_eq!(
        run(
            true,
            &[(URL, "http://127.0.0.1:1234/"), (FILE, &other)],
            half()
        ),
        sent(BANK, Some("other-token"))
    );
}

#[test]
fn a_saved_connection_counts_only_as_it_was_written() {
    let folder = Folder::new();
    assert_eq!(saved_connection(&folder.0.join("none")), Some(None));
    let good = connection_bytes("http://127.0.0.1:1234", "/x/token");
    let text = String::from_utf8(good.clone()).unwrap();
    let pair = Some(Some((
        "http://127.0.0.1:1234".to_owned(),
        "/x/token".to_owned(),
    )));
    for (name, bytes, expected) in [
        ("good", good.clone(), pair.clone()),
        ("crlf", text.replace('\n', "\r\n").into_bytes(), pair),
        ("one-line", text.replace('\n', "").into_bytes(), None),
        (
            "another-version",
            text.replace(": 1,", ": 2,").into_bytes(),
            None,
        ),
        ("cut", good[..good.len() - 5].to_vec(), None),
        ("no-address", connection_bytes("", "/x/token"), None),
    ] {
        assert_eq!(
            saved_connection(&folder.private(name, &bytes)),
            expected,
            "{name}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let open = folder.private("open", &good);
        fs::set_permissions(&open, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(saved_connection(&open), None);
    }
}

#[test]
fn the_turn_counter_only_rises_and_starts_again_at_one() {
    let folder = Folder::new();
    let path = folder.0.join("k.turn-seq");
    for (stored, next) in [
        (None, 1),
        (Some("7\n"), 8),
        (Some("08\r\n"), 9),
        (Some("x\n"), 1),
        (Some("999999999999\n"), 1),
        (Some("1234567890123\n"), 1),
    ] {
        if let Some(text) = stored {
            fs::write(&path, text).unwrap();
        }
        assert_eq!(next_turn(&path), next, "{stored:?}");
    }
}

#[test]
fn a_long_ledger_keeps_its_last_lines() {
    let folder = Folder::new();
    let path = folder.0.join("ledger.log");
    let line = "x".repeat(599);
    fs::write(&path, format!("{line}\n").repeat(2500)).unwrap();
    ledger(&path, "last\n");
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), LEDGER_LINES + 1);
    assert!(text.ends_with("x\nlast\n"));
}
