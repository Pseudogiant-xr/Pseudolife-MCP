use super::*;
use crate::setup::codex::connection_bytes;

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        // macOS keeps its temporary folder behind a link.
        let above = std::env::temp_dir();
        let above = if cfg!(windows) {
            above
        } else {
            above.canonicalize().unwrap()
        };
        let path = above.join(format!("plugin-prompt-{}", uuid::Uuid::new_v4()));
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
        (r"http://bank\x", None),
        ("http://b%61nk", None),
    ] {
        assert_eq!(address(given).as_deref(), used, "{given}");
    }
}

const URL: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
const FILE: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
const TOKEN: &str = "PSEUDOLIFE_MCP_TOKEN";
const BANK: &str = "http://127.0.0.1:1234";

fn chosen(saved: Saved, variables: &[(&str, &str)]) -> Option<(String, Option<String>)> {
    login_from(saved, |name| {
        let found = variables.iter().find(|(known, _)| *known == name);
        found.map(|(_, value)| value.into())
    })
}

fn sent(url: &str, token: Option<&str>) -> Option<(String, Option<String>)> {
    Some((url.to_owned(), token.map(str::to_owned)))
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

#[test]
fn a_plain_login_goes_where_the_scripts_send_it() {
    let folder = Folder::new();
    let mine = text(&folder.private("mine", b"mine-token\r\n"));
    let other = text(&folder.private("other", b"other-token\n"));
    let bare = text(&folder.private("bare", b"bare-token"));
    let gone = text(&folder.0.join("gone"));
    let default = crate::daemon_url::DEFAULT_URL;

    // Without a saved connection: the variables, a file before a token.
    assert_eq!(chosen(None, &[]), sent(default, None));
    assert_eq!(chosen(None, &[(TOKEN, "t")]), sent(default, Some("t")));
    assert_eq!(
        chosen(
            None,
            &[(URL, "http://127.0.0.1:1234/"), (FILE, &mine), (TOKEN, "t")]
        ),
        sent(BANK, Some("mine-token"))
    );
    assert_eq!(
        chosen(None, &[(FILE, &bare)]),
        sent(default, Some("bare-token"))
    );

    // A saved connection that can be used whole counts before every variable.
    let saved = |file: &str| Some((BANK.to_owned(), file.to_owned()));
    let inherited = [(URL, "http://x:1"), (FILE, &*other), (TOKEN, "t")];
    for variables in [&[][..], &inherited] {
        assert_eq!(chosen(saved(""), variables), sent(BANK, None));
        assert_eq!(
            chosen(saved(&mine), variables),
            sent(BANK, Some("mine-token"))
        );
        // Of one that cannot, nothing here is weighed against the variables.
        assert_eq!(chosen(saved(&gone), variables), None);
    }
    let repeated = [(URL, BANK), (FILE, &*other)];
    assert_eq!(chosen(saved(&gone), &repeated), None);
}

#[test]
fn every_other_login_is_left_to_the_script() {
    let folder = Folder::new();
    let mine = folder.private("mine", b"mine-token\n");
    let name = text(&mine);
    let above = text(&folder.0);
    crate::board::state::private_dir(&folder.0.join("inner")).unwrap();
    let mut paths = vec![
        "mine".to_owned(),
        "~/mine".to_owned(),
        format!("{name}/"),
        format!("{name}\n"),
        format!("{above}//mine"),
        format!("{above}/./mine"),
        format!("{above}/inner/../mine"),
        text(&folder.0.join("gone")),
        above.clone(),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&folder.0, folder.0.join("link")).unwrap();
        std::os::unix::fs::symlink(&mine, folder.0.join("linked")).unwrap();
        paths.push(format!("{above}/link/mine"));
        paths.push(format!("{above}/linked"));
    }
    #[cfg(windows)]
    paths.extend([
        format!("{name}."),
        format!("{name} "),
        format!("{name}::$DATA"),
        format!(r"\\?\{name}"),
        name[2..].to_owned(),
    ]);
    for (number, content) in [
        &b""[..],
        b"\n",
        b"mine-token\n\n",
        b"mine-token\r",
        b"mine-token \n",
        b"mine\ntoken\n",
        b"\xef\xbb\xbfmine-token\n",
        b"\xff\xfem\0i\0n\0e\0",
        "m\u{ef}ne-token\n".as_bytes(),
        b"mine-token\0\n",
    ]
    .into_iter()
    .enumerate()
    {
        paths.push(text(&folder.private(&format!("content-{number}"), content)));
    }
    assert!(token_in(BANK, &name).is_some());
    for path in &paths {
        assert_eq!(token_in(BANK, path), None, "{path:?}");
        assert_eq!(
            chosen(None, &[(FILE, path), (TOKEN, "t")]),
            None,
            "{path:?}"
        );
        let saved = Some((BANK.to_owned(), path.clone()));
        assert_eq!(chosen(saved, &[(TOKEN, "t")]), None, "{path:?}");
    }
    for token in ["two words", "t\n", "m\u{ef}ne", "/abc", "a:b", "a\"b"] {
        assert_eq!(chosen(None, &[(TOKEN, token)]), None, "{token:?}");
    }
}

#[test]
fn a_saved_connection_counts_only_as_it_was_written() {
    let folder = Folder::new();
    for json in [false, true] {
        assert_eq!(
            saved_connection(&folder.0.join("none"), json),
            Some(None),
            "{json}"
        );
    }
    let good = connection_bytes("http://127.0.0.1:1234", "/x/token");
    let text = String::from_utf8(good.clone()).unwrap();
    let pair = Some(Some((
        "http://127.0.0.1:1234".to_owned(),
        "/x/token".to_owned(),
    )));
    // The bash script refuses Windows line ends, and PowerShell's reads them.
    for (name, bytes, bash, json) in [
        ("good", good.clone(), pair.clone(), pair.clone()),
        ("crlf", text.replace('\n', "\r\n").into_bytes(), None, pair),
        ("more", format!("{text}\n").into_bytes(), None, None),
        ("one-line", text.replace('\n', "").into_bytes(), None, None),
        (
            "another-version",
            text.replace(": 1,", ": 2,").into_bytes(),
            None,
            None,
        ),
        ("cut", good[..good.len() - 5].to_vec(), None, None),
        ("no-address", connection_bytes("", "/x/token"), None, None),
    ] {
        let file = folder.private(name, &bytes);
        assert_eq!(saved_connection(&file, false), bash, "{name}");
        assert_eq!(saved_connection(&file, true), json, "{name}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let open = folder.private("open", &good);
        fs::set_permissions(&open, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(saved_connection(&open, false), None);
    }
}

#[test]
fn codex_s_folder_is_looked_for_only_at_a_plain_path() {
    let folder = Folder::new();
    let file = |home: String| connection_file(true, Some(home.into()));
    let above = text(&folder.0);
    let wanted = folder.0.join("pseudolife").join("connection.json");
    assert_eq!(file(above.clone()), Some(wanted));
    for home in ["~/x".to_owned(), "x".to_owned(), format!("{above}/a/..")] {
        assert_eq!(file(home.clone()), None, "{home}");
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
