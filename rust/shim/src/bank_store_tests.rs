use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

const HERE: &str = "http://127.0.0.1:8765";
const THERE: &str = "https://bank.example.com:443";

pub(crate) struct Home(pub(crate) PathBuf);
impl Home {
    pub(crate) fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "pseudolife-bank-store-{}",
            uuid::Uuid::new_v4().simple()
        ));
        state::private_dir(&path).unwrap();
        Self(path)
    }
    fn store(&self) -> BankStore {
        BankStore::at(self.0.join("banks"))
    }
    /// A token file in a folder of its own, with `beside` in the file that
    /// names its address.
    fn token(&self, folder: &str, beside: Option<&[u8]>) -> PathBuf {
        let folder = self.0.join(folder);
        state::private_dir(&folder).unwrap();
        let file = folder.join("claude-code.token");
        write(&file, b"fixture-token");
        if let Some(beside) = beside {
            write(&folder.join(ADDRESS_FILE), beside);
        }
        file
    }
    fn files(&self) -> Vec<String> {
        fn walk(root: &Path, folder: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                    out.push(name.replace('\\', "/"));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.0, &self.0, &mut out);
        out.retain(|name| !name.ends_with(".lock"));
        out.sort();
        out
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, bytes: &[u8]) {
    let _ = fs::remove_file(path);
    files::publish_waiting(path, bytes, false).unwrap();
}
fn address(value: &str) -> Address {
    Address::parse(value).unwrap()
}
fn text(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}
fn link(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success()
    );
}

// -- the check ----------------------------------------------------------------

#[test]
fn a_token_file_with_nothing_beside_it_is_used_as_before() {
    let home = Home::new();
    let file = home.token("plain", None);
    // A file of the user's own that is called something else is never read.
    write(&file.with_file_name("address"), b"12 Example Street\n");
    for url in [HERE, THERE, "http://[fe80::1%eth0]:8765", "nonsense"] {
        assert_eq!(check(&file, url), Ok(()));
    }
    assert_eq!(check(&home.0.join("no-folder/token"), HERE), Ok(()));
}

#[test]
fn a_token_goes_to_its_address_in_every_spelling_and_nowhere_else() {
    let home = Home::new();
    let file = home.token("stored", Some(b"http://localhost:8765\n"));
    link(file.parent().unwrap(), &home.0.join("linked"));
    let linked = home.0.join("linked/claude-code.token");
    for file in [&file, &linked] {
        for same in [
            "http://localhost:8765",
            "HTTP://LOCALHOST:8765/",
            "http://localhost:08765",
        ] {
            assert_eq!(check(file, same), Ok(()), "{same}");
        }
        for other in [
            HERE,
            "http://[::1]:8765",
            "https://localhost:8765",
            "http://localhost:876",
            "http://localhost.:8765",
            "http://localhost",
        ] {
            let refusal = check(file, other).unwrap_err();
            assert_eq!(refusal.stored, Some(address("http://localhost:8765")));
            assert_eq!(refusal.code(), STORED_FOR_ANOTHER);
            let line = refusal.to_string();
            let wanted = address(other);
            assert!(line.contains("stored for http://localhost:8765,"), "{line}");
            assert!(
                line.contains(&format!("address in use is {wanted},")),
                "{line}"
            );
            assert!(line.contains("pseudolife-mcp connect "), "{line}");
            assert!(!line.contains("fixture-token"));
        }
    }
}

#[test]
fn a_damaged_name_lets_nothing_out() {
    let home = Home::new();
    let long = format!("{HERE}\n{}", "\n".repeat(2000));
    for beside in [
        &b""[..],
        b"\n",
        b"http://127.0.0.1:8765\n\n",
        b"http://127.0.0.1:08765\n",
        b"http://127.0.0.1\n",
        b"http://127.0",
        b"HTTP://127.0.0.1:8765/\n",
        b" http://127.0.0.1:8765\n",
        b"http://127.0.0.1:8765\nhttp://127.0.0.1:8765\n",
        b"12 Example Street\n",
        b"\xff\xfe",
        long.as_bytes(),
    ] {
        let file = home.token("stored", Some(beside));
        let refusal = check(&file, HERE).unwrap_err();
        assert_eq!(refusal.code(), ADDRESS_DAMAGED);
        assert!(
            refusal.to_string().contains("is missing or damaged"),
            "{refusal}"
        );
    }
    for beside in [format!("{HERE}\r\n"), HERE.to_owned()] {
        let file = home.token("stored", Some(beside.as_bytes()));
        assert_eq!(check(&file, HERE), Ok(()));
    }
    // A folder, and a link, in the place of the file.
    let file = home.token("folder", None);
    fs::create_dir(file.with_file_name(ADDRESS_FILE)).unwrap();
    assert_eq!(check(&file, HERE).unwrap_err().code(), ADDRESS_DAMAGED);
    #[cfg(unix)]
    {
        let file = home.token("link", None);
        write(&home.0.join("elsewhere"), format!("{HERE}\n").as_bytes());
        link(
            &home.0.join("elsewhere"),
            &file.with_file_name(ADDRESS_FILE),
        );
        assert_eq!(check(&file, HERE).unwrap_err().code(), ADDRESS_DAMAGED);
    }
}

/// A token file that is gone leaves the file beside it what it is.
#[test]
fn an_address_that_cannot_be_read_is_not_taken_for_none_when_the_token_is_gone() {
    let home = Home::new();
    let file = home.token("own", None);
    let beside = file.with_file_name(ADDRESS_FILE);
    fs::create_dir(&beside).unwrap();
    assert!(address_file(&file).is_err());
    fs::remove_file(&file).unwrap();
    assert!(address_file(&file).is_err());
    fs::remove_dir(&beside).unwrap();
    assert!(address_file(&file).unwrap().is_none());
}

/// A folder of the store always held the address before the token.
#[test]
fn a_token_in_a_folder_of_the_store_needs_its_address() {
    let home = Home::new();
    let key = address(HERE).key();
    for (folder, needed) in [
        (home.0.join("banks").join(&key), true),
        (home.0.join("banks").join(&key[1..]), false),
        (home.0.join("banks").join(key.to_uppercase()), false),
        (home.0.join("tokens").join(&key), false),
    ] {
        state::private_dir(&folder).unwrap();
        let file = folder.join("codex.token");
        write(&file, b"fixture-token");
        assert_eq!(check(&file, HERE).is_err(), needed, "{file:?}");
        assert_eq!(address_file(&file).is_err(), needed, "{file:?}");
        let sent = open(HERE, &file).is_ok_and(|pair| pair.is_some());
        assert_eq!(sent, !needed, "{file:?}");
        // The credential that a session reads asks by itself, in one folder.
        let read = CredentialProvider::for_address(HERE, None, Some(file.clone()))
            .and_then(|provider| provider.snapshot());
        assert_eq!(read.is_err(), needed, "{file:?}");
        write(&folder.join(ADDRESS_FILE), format!("{HERE}\n").as_bytes());
        assert_eq!(check(&file, HERE), Ok(()), "{file:?}");
        assert!(open(HERE, &file).unwrap().is_some(), "{file:?}");
        fs::remove_dir_all(&folder).unwrap();
    }
}

#[test]
fn an_address_without_a_canonical_spelling_gets_no_stored_token() {
    let home = Home::new();
    let file = home.token("stored", Some(format!("{HERE}\n").as_bytes()));
    let line = check(&file, "http://127.0.0.1:0").unwrap_err().to_string();
    assert!(line.contains("http://127.0.0.1:0"), "{line}");
    assert!(!line.contains("pseudolife-mcp connect"), "{line}");
    let line = check(&file, "http://user:hidden-word@127.0.0.1:8765")
        .unwrap_err()
        .to_string();
    assert!(!line.contains("hidden-word"), "{line}");
}

#[test]
fn a_pair_is_made_only_for_the_address_of_its_file() {
    let home = Home::new();
    let file = home.token("stored", Some(format!("{HERE}\n").as_bytes()));
    // The request goes to the address as it was given.
    let pair = open("HTTP://127.0.0.1:8765", &file).unwrap().unwrap();
    assert_eq!(
        (pair.url(), pair.token()),
        ("HTTP://127.0.0.1:8765", "fixture-token")
    );
    assert!(!format!("{pair:?}").contains("fixture-token"));
    assert!(matches!(open(THERE, &file), Err(OpenError::Elsewhere(_))));
    let missing = home.0.join("missing.token");
    assert!(matches!(open(HERE, &missing), Err(OpenError::Unusable(_))));
}

// -- the credential every running program reads -------------------------------

#[test]
fn a_credential_gives_no_snapshot_for_another_address() {
    let home = Home::new();
    let file = home.token("stored", Some(format!("{HERE}\n").as_bytes()));
    let provider = |url| CredentialProvider::for_address(url, None, Some(file.clone())).unwrap();
    assert_eq!(
        provider("http://127.0.0.1:8765/")
            .snapshot()
            .unwrap()
            .token(),
        Some("fixture-token")
    );
    assert!(provider(HERE).address_refusal().is_none());
    let other = provider(THERE);
    assert_eq!(other.snapshot().unwrap_err(), STORED_FOR_ANOTHER);
    assert!(other.address_refusal().is_some());
    // The environment's file, and a literal token, which names no address.
    let environment = |url, key: &'static str, value: std::ffi::OsString| {
        CredentialProvider::from_lookup(url, move |asked| (asked == key).then(|| value.clone()))
            .unwrap()
            .snapshot()
    };
    let named = || file.clone().into_os_string();
    assert!(environment(HERE, "PSEUDOLIFE_MCP_TOKEN_FILE", named()).is_ok());
    assert!(environment(THERE, "PSEUDOLIFE_MCP_TOKEN_FILE", named()).is_err());
    assert!(environment(THERE, "PSEUDOLIFE_MCP_TOKEN", "literal".into()).is_ok());
    // A credential that is only read is compared with nothing.
    assert!(
        CredentialProvider::new(None, Some(file))
            .unwrap()
            .snapshot()
            .is_ok()
    );
}

#[test]
fn a_running_session_stops_when_its_folder_becomes_another_one() {
    let home = Home::new();
    let here = home.token("here", Some(format!("{HERE}\n").as_bytes()));
    let there = home.token("there", Some(format!("{THERE}\n").as_bytes()));
    let current = home.0.join("current");
    link(here.parent().unwrap(), &current);
    let provider =
        CredentialProvider::for_address(HERE, None, Some(current.join("claude-code.token")))
            .unwrap();
    let snapshot = provider.snapshot().unwrap();
    provider.require_current(&snapshot).unwrap();
    #[cfg(unix)]
    fs::remove_file(&current).unwrap();
    #[cfg(windows)]
    fs::remove_dir(&current).unwrap();
    link(there.parent().unwrap(), &current);
    assert_eq!(
        provider.require_current(&snapshot).unwrap_err(),
        STORED_FOR_ANOTHER
    );
}

thread_local! {
    /// What happens while a credential is between its two reads.
    static MEANWHILE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Called by the credential between its two reads in a folder, and by a wait
/// for a file in use once a try has met it.
pub(crate) fn meanwhile() {
    if let Some(act) = MEANWHILE.take() {
        act();
    }
}

fn unlink(link: &Path) {
    #[cfg(unix)]
    fs::remove_file(link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(link).unwrap();
}

/// Three folders whose token is the folder's name, with the address of the
/// first two beside it.
fn three_folders(home: &Home) -> [PathBuf; 3] {
    [
        ("here", Some(HERE)),
        ("there", Some(THERE)),
        ("plain", None),
    ]
    .map(|(name, address)| {
        let beside = address.map(|address| format!("{address}\n"));
        let file = home.token(name, beside.as_deref().map(str::as_bytes));
        write(&file, name.as_bytes());
        file.parent().unwrap().to_path_buf()
    })
}

fn sent_to_here(file: &Path) -> Result<String, CredentialError> {
    CredentialProvider::for_address(HERE, None, Some(file.to_path_buf()))
        .unwrap()
        .snapshot()
        .map(|snapshot| snapshot.token().unwrap().to_owned())
}

/// What goes to an address is always the token of that address's own folder,
/// or none: also when a link to the folder is turned between the two reads.
#[test]
fn a_link_that_turns_meanwhile_never_mixes_two_folders() {
    let home = Home::new();
    let [here, there, plain] = three_folders(&home);
    for (from, to, expected) in [
        (&here, &there, Ok("here")),
        (&here, &plain, Ok("here")),
        (&plain, &there, Ok("plain")),
        (&plain, &here, Ok("plain")),
        (&there, &here, Err(STORED_FOR_ANOTHER)),
        (&there, &plain, Err(STORED_FOR_ANOTHER)),
    ] {
        let current = home.0.join("current");
        link(from, &current);
        let (turned, target) = (current.clone(), to.clone());
        MEANWHILE.set(Some(Box::new(move || {
            unlink(&turned);
            link(&target, &turned);
        })));
        let answer = sent_to_here(&current.join("claude-code.token"));
        assert_eq!(answer.as_deref().map_err(|error| *error), expected);
        assert!(MEANWHILE.take().is_none(), "the link did not turn");
        unlink(&current);
    }
}

/// The same when another folder takes the name of the token file's folder.
/// Windows does not let go of the folder meanwhile.
#[test]
fn a_folder_that_is_exchanged_meanwhile_never_mixes_two_folders() {
    for (used, other, expected) in [
        (0, 1, Ok("here")),
        (0, 2, Ok("here")),
        (2, 1, Ok("plain")),
        (1, 0, Err(STORED_FOR_ANOTHER)),
        (1, 2, Err(STORED_FOR_ANOTHER)),
    ] {
        let home = Home::new();
        let folders = three_folders(&home);
        let (used, other) = (folders[used].clone(), folders[other].clone());
        let (gone, place) = (home.0.join("gone"), used.clone());
        MEANWHILE.set(Some(Box::new(move || {
            assert_eq!(fs::rename(&place, &gone).is_ok(), cfg!(unix));
            if cfg!(unix) {
                fs::rename(&other, &place).unwrap();
            }
        })));
        let answer = sent_to_here(&used.join("claude-code.token"));
        assert_eq!(answer.as_deref().map_err(|error| *error), expected);
        assert!(MEANWHILE.take().is_none());
    }
}

// -- the folders --------------------------------------------------------------

#[test]
fn a_token_lies_in_the_folder_of_its_address_which_names_it() {
    let home = Home::new();
    let store = home.store();
    let here = address("HTTP://127.0.0.1:8765/");
    assert_eq!(store.find(&here, App::ClaudeCode), Ok(None));
    let file = store
        .put(&here, App::ClaudeCode, "first-token", Reason::Given)
        .unwrap();
    let folder = format!("banks/{}", here.key());
    assert_eq!(
        home.files(),
        [
            format!("{folder}/claude-code.token"),
            format!("{folder}/{ADDRESS_FILE}")
        ]
    );
    assert_eq!(file, home.0.join(&folder).join("claude-code.token"));
    assert_eq!(
        text(&file.with_file_name(ADDRESS_FILE)),
        format!("{HERE}\n")
    );
    assert_eq!(store.find(&here, App::ClaudeCode), Ok(Some(file.clone())));
    assert_eq!(store.find(&here, App::Codex), Ok(None));
    assert_eq!(store.find(&address(THERE), App::ClaudeCode), Ok(None));
    // Private, as every reader of a token file asks.
    for name in ["claude-code.token", ADDRESS_FILE] {
        state::open(&file.with_file_name(name)).unwrap();
    }
    // It goes to its own address, and nowhere else.
    assert!(open(HERE, &file).unwrap().is_some());
    assert!(open(THERE, &file).is_err());
    assert!(!store.root.join("..").join(ADDRESS_FILE).exists());
}

#[test]
fn the_same_token_again_changes_nothing() {
    let home = Home::new();
    let store = home.store();
    let here = address(HERE);
    let file = store
        .put(&here, App::Gemini, "token", Reason::Given)
        .unwrap();
    let before = state::open(&file).unwrap().identity;
    for reason in REASONS {
        assert_eq!(
            store.put(&here, App::Gemini, "token", reason),
            Ok(file.clone())
        );
    }
    assert!(state::open(&file).unwrap().identity == before);
    assert_eq!(home.files().len(), 2);
}

const REASONS: [Reason; 5] = [
    Reason::Given,
    Reason::OwnBank,
    Reason::SamePair,
    Reason::Moved,
    Reason::KeptCopy,
];

#[test]
fn only_a_token_for_this_app_and_run_takes_anothers_place() {
    for reason in REASONS {
        let home = Home::new();
        let store = home.store();
        let here = address(HERE);
        let first = store
            .put(&here, App::Codex, "first", Reason::Given)
            .unwrap();
        let second = store.put(&here, App::Codex, "second", reason).unwrap();
        assert_eq!(text(&second), "second");
        let names = home.files();
        if matches!(reason, Reason::Given | Reason::OwnBank) {
            assert_eq!(second, first);
            // The one it replaced is kept beside it.
            let kept: Vec<_> = names
                .iter()
                .filter(|name| name.contains("codex.token.bak-pseudolife-"))
                .collect();
            assert_eq!(kept.len(), 1, "{names:?}");
            assert_eq!(text(&home.0.join(kept[0])), "first");
        } else {
            assert_eq!(text(&first), "first");
            assert_eq!(second, first.with_file_name("codex-2.token"));
            // The same call again finds its own file.
            assert_eq!(store.put(&here, App::Codex, "second", reason), Ok(second));
            let third = store.put(&here, App::Codex, "third", reason).unwrap();
            assert_eq!(third, first.with_file_name("codex-3.token"));
            assert_eq!(home.files().len(), 4);
        }
        assert_eq!(store.find(&here, App::Codex), Ok(Some(first)));
    }
}

#[test]
fn a_file_that_cannot_be_used_is_replaced_for_its_own_address() {
    let home = Home::new();
    let store = home.store();
    let here = address(HERE);
    let file = store
        .put(&here, App::Codex, "first", Reason::Given)
        .unwrap();
    fs::write(&file, b"two words").unwrap();
    assert_eq!(store.find(&here, App::Codex), Ok(None));
    let beside = store
        .put(&here, App::Codex, "second", Reason::SamePair)
        .unwrap();
    assert_eq!(beside, file.with_file_name("codex-2.token"));
    assert_eq!(text(&file), "two words");
    // What was stored is found, also under its other name.
    assert_eq!(store.find(&here, App::Codex), Ok(Some(beside)));
    assert_eq!(
        store.put(&here, App::Codex, "third", Reason::OwnBank),
        Ok(file.clone())
    );
    assert_eq!(text(&file), "third");
    assert_eq!(store.find(&here, App::Codex), Ok(Some(file.clone())));
    let copies = |name: &str| {
        let kept: Vec<_> = home
            .files()
            .into_iter()
            .filter(|f| f.contains(name))
            .collect();
        assert_eq!(kept.len(), 1, "{kept:?}");
        home.0.join(&kept[0])
    };
    assert_eq!(text(&copies("codex.token.bak-pseudolife-")), "two words");
    // One that cannot even be copied is moved out of the way.
    let folder = store.folder(&here).join("gemini.token");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("inside"), b"kept").unwrap();
    let gemini = store
        .put(&here, App::Gemini, "token", Reason::Given)
        .unwrap();
    assert_eq!(text(&gemini), "token");
    assert_eq!(text(&copies("gemini.token.bak-pseudolife-")), "kept");
}

#[test]
fn a_folder_that_does_not_name_its_address_is_not_used_and_is_named() {
    let here = address(HERE);
    for (beside, other) in [
        (None, false),
        (Some(&b"http://127.0"[..]), false),
        (Some(b"https://bank.example.com:443\n"), true),
    ] {
        let home = Home::new();
        let store = home.store();
        let file = store
            .put(&here, App::Codex, "first", Reason::Given)
            .unwrap();
        let name = file.with_file_name(ADDRESS_FILE);
        fs::remove_file(&name).unwrap();
        if let Some(beside) = beside {
            write(&name, beside);
        }
        let before = home.files();
        for error in [
            store
                .put(&here, App::Gemini, "token", Reason::Given)
                .unwrap_err(),
            store.find(&here, App::Codex).unwrap_err(),
            store.note_bank(&here, "0123456789abcdef").unwrap_err(),
        ] {
            assert_eq!(matches!(error, StoreError::OtherAddress { .. }), other);
            let line = error.to_string();
            let folder = store.folder(&here);
            assert!(line.contains(folder.to_str().unwrap()), "{line}");
            assert!(line.contains(HERE) && line.contains("fix: "), "{line}");
        }
        assert_eq!(home.files(), before);
    }
}

#[test]
fn an_interrupted_first_write_is_finished_by_the_next() {
    // Stopped before the address was published, and before the token was.
    let home = Home::new();
    let store = home.store();
    let here = address(HERE);
    let folder = store.folder(&here);
    state::private_dir(&folder).unwrap();
    write(&folder.join(".pseudolife-publish-left"), b"http://127");
    assert_eq!(store.find(&here, App::Codex), Ok(None));
    let file = store
        .put(&here, App::Codex, "token", Reason::Given)
        .unwrap();
    assert_eq!(
        text(&file.with_file_name(ADDRESS_FILE)),
        format!("{HERE}\n")
    );
    fs::remove_file(&file).unwrap();
    write(&folder.join(".pseudolife-publish-right"), b"tok");
    assert_eq!(store.find(&here, App::Codex), Ok(None));
    assert_eq!(
        store.put(&here, App::Codex, "token", Reason::SamePair),
        Ok(file.clone())
    );
    assert_eq!(text(&file), "token");
}

#[test]
fn nothing_is_stored_behind_a_link() {
    let home = Home::new();
    let store = home.store();
    let here = address(HERE);
    let elsewhere = home.0.join("elsewhere");
    state::private_dir(&elsewhere).unwrap();
    state::private_dir(&home.0.join("banks")).unwrap();
    link(&elsewhere, &store.folder(&here));
    let error = store
        .put(&here, App::Codex, "token", Reason::Given)
        .unwrap_err();
    assert!(matches!(error, StoreError::NotAFolder { .. }), "{error}");
    assert!(store.find(&here, App::Codex).is_err());
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    // A link above the folders is the user's own to make.
    let other = Home::new();
    link(&home.0, &other.0.join("home"));
    let through = BankStore::at(other.0.join("home/more/banks"));
    let file = through
        .put(&here, App::Codex, "token", Reason::Given)
        .unwrap();
    assert_eq!(text(&file), "token");
}

#[test]
fn a_token_that_no_reader_would_take_is_not_stored() {
    let home = Home::new();
    for token in ["", "two words", "line\nline", &"x".repeat(5000)] {
        assert!(matches!(
            home.store()
                .put(&address(HERE), App::Codex, token, Reason::Given),
            Err(StoreError::Token(_))
        ));
    }
    assert!(home.files().is_empty());
}

#[test]
fn the_fingerprint_is_a_hint_that_can_change() {
    let home = Home::new();
    let store = home.store();
    let here = address(HERE);
    assert_eq!(store.bank(&here), None);
    for bank in ["0123456789abcdef", "0123456789abcdef", "fedcba9876543210"] {
        store.note_bank(&here, bank).unwrap();
        assert_eq!(store.bank(&here).as_deref(), Some(bank));
    }
    for bank in ["", "0123", "0123456789ABCDEF", "0123456789abcdef\n"] {
        assert!(store.note_bank(&here, bank).is_err());
    }
    // It names no bank by itself, and it is no token.
    let file = store
        .put(&here, App::Codex, "token", Reason::Given)
        .unwrap();
    fs::write(file.with_file_name(BANK_FILE), b"damaged").unwrap();
    assert_eq!(store.bank(&here), None);
    assert!(open(HERE, &file).unwrap().is_some());
}

#[test]
fn writers_at_once_leave_whole_files_and_lose_none() {
    let home = Home::new();
    let store = home.store();
    let here = address(HERE);
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let folder = store.folder(&here);
            while !done.load(Ordering::Acquire) {
                for number in 1..=4 {
                    let file = folder.join(App::Codex.file(number));
                    if let Held::Token(token) = held(&file).unwrap() {
                        assert!(token.starts_with("token-") && token.ends_with("-whole"));
                    }
                }
            }
        });
        let writers: Vec<_> = (0..4)
            .map(|n| {
                let (store, here) = (&store, &here);
                scope.spawn(move || {
                    let token = format!("token-{n}-whole");
                    (0..5)
                        .map(|_| {
                            store
                                .put(here, App::Codex, &token, Reason::SamePair)
                                .unwrap()
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut names = Vec::new();
        for (n, writer) in writers.into_iter().enumerate() {
            let mut files = writer.join().unwrap();
            files.dedup();
            assert_eq!(files.len(), 1, "one writer keeps one file");
            assert_eq!(text(&files[0]), format!("token-{n}-whole"));
            names.push(files.remove(0));
        }
        done.store(true, Ordering::Release);
        reader.join().unwrap();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 4);
    });
    assert_eq!(home.files().len(), 5);
}

/// A program that has the token file open keeps Windows from replacing it.
/// The write waits for it instead of failing.
#[cfg(windows)]
#[test]
fn a_write_waits_while_a_program_has_the_file_open() {
    use std::os::windows::fs::OpenOptionsExt;
    let home = Home::new();
    let store = home.store();
    let here = address(HERE);
    let file = store
        .put(&here, App::Codex, "first", Reason::Given)
        .unwrap();
    // Read and write sharing, no delete sharing, as the client's own reader.
    let reader = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&file)
        .unwrap();
    assert!(fs::rename(&file, file.with_file_name("moved")).is_err());
    MEANWHILE.set(Some(Box::new(move || drop(reader))));
    assert_eq!(
        store.put(&here, App::Codex, "second", Reason::Given),
        Ok(file.clone())
    );
    assert!(MEANWHILE.take().is_none(), "the file was met in use");
    assert_eq!(text(&file), "second");
}

/// While a program keeps the file from being read, nobody knows what it
/// holds. A write waits, and after that says so and changes nothing.
#[cfg(windows)]
#[test]
fn a_file_that_a_program_keeps_closed_to_others_is_not_called_unusable() {
    use std::os::windows::fs::OpenOptionsExt;
    let home = Home::new();
    let store = home.store();
    let here = address(HERE);
    let file = store
        .put(&here, App::Codex, "first", Reason::Given)
        .unwrap();
    let alone = || {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap()
    };
    let before = home.files();
    let kept = alone();
    let error = store
        .put(&here, App::Codex, "second", Reason::Given)
        .unwrap_err();
    assert!(error.to_string().contains("close it and retry"), "{error}");
    assert!(store.find(&here, App::Codex).is_err());
    drop(kept);
    assert_eq!(home.files(), before);
    assert_eq!(text(&file), "first");
    let kept = alone();
    MEANWHILE.set(Some(Box::new(move || drop(kept))));
    assert_eq!(
        store.put(&here, App::Codex, "second", Reason::Given),
        Ok(file.clone())
    );
    assert!(MEANWHILE.take().is_none(), "the file was met in use");
    assert_eq!(text(&file), "second");
}

/// The same for the file that names the folder's address: a folder in use is
/// not called damaged, so nobody is told to rename it.
#[cfg(windows)]
#[test]
fn an_address_file_that_a_program_keeps_closed_to_others_is_not_called_damaged() {
    use std::os::windows::fs::OpenOptionsExt;
    let home = Home::new();
    let store = home.store();
    let here = address(HERE);
    let file = store
        .put(&here, App::Codex, "first", Reason::Given)
        .unwrap();
    let alone = || {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(file.with_file_name(ADDRESS_FILE))
            .unwrap()
    };
    let kept = alone();
    for error in [
        store.find(&here, App::Codex).unwrap_err(),
        store
            .put(&here, App::Codex, "second", Reason::Given)
            .unwrap_err(),
    ] {
        assert!(error.to_string().contains("close it and retry"), "{error}");
    }
    drop(kept);
    assert_eq!(text(&file), "first");
    let kept = alone();
    MEANWHILE.set(Some(Box::new(move || drop(kept))));
    assert_eq!(store.find(&here, App::Codex), Ok(Some(file.clone())));
    assert!(MEANWHILE.take().is_none(), "the file was met in use");
}

/// A program can lock any part of a file, also one behind its first byte.
#[cfg(windows)]
#[allow(unsafe_code)] // One bounded Win32 call locks one byte of a file this test owns.
#[test]
fn a_partly_locked_file_is_not_called_unusable() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::LockFile;
    let home = Home::new();
    let store = home.store();
    let here = address(HERE);
    let file = store
        .put(&here, App::Codex, "first", Reason::Given)
        .unwrap();
    let before = home.files();
    let program = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&file)
        .unwrap();
    // SAFETY: a live handle of this test, unlocked when it is closed.
    assert_ne!(
        unsafe { LockFile(program.as_raw_handle().cast(), 3, 0, 1, 0) },
        0
    );
    let error = store
        .put(&here, App::Codex, "second", Reason::Given)
        .unwrap_err();
    assert!(error.to_string().contains("close it and retry"), "{error}");
    drop(program);
    assert_eq!(home.files(), before);
    assert_eq!(text(&file), "first");
}
