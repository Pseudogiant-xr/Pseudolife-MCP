//! The JSON places, with every kind of entry an app can hold. Each test has
//! its files in a temporary folder of its own.
use super::json::{self, Part, Place};
use super::*;
use crate::bank_store::App;
use crate::cli::connect::pyjson::J;
use crate::runtime::registrations::{Left, Stopped};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const BANK: &str = "https://bank.example.com:8765";

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        // Resolved: macOS keeps its temporary folder behind a link.
        let path = crate::setup::codex::resolved_path(&std::env::temp_dir())
            .unwrap()
            .join(format!("app-entries-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    /// Everything in the folder, without the kept copies' own folders.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn place(folder: &Folder, app: App, part: Part, way: &[&str]) -> Place {
    Place {
        app,
        part,
        path: folder.0.join("settings.json"),
        way: way.iter().map(|name| (*name).to_owned()).collect(),
    }
}

/// Every JSON place of every app.
fn places(folder: &Folder) -> Vec<Place> {
    let registration =
        |app, server| place(folder, app, Part::Registration, &["mcpServers", server]);
    vec![
        registration(App::ClaudeCode, SERVER),
        place(folder, App::ClaudeCode, Part::Settings, &["env"]),
        place(
            folder,
            App::ClaudeCode,
            Part::Project("/work/a.b".into()),
            &["projects", "/work/a.b", "mcpServers", SERVER],
        ),
        registration(App::ClaudeDesktop, DESKTOP_SERVER),
        registration(App::ClaudeDesktop, SERVER),
        registration(App::Gemini, SERVER),
        registration(App::Antigravity, SERVER),
    ]
}

/// A file with `entry` at the place and other content around it, saved the
/// way an app saves its own file.
fn save(place: &Place, entry: Value) -> Value {
    let mut data = json!({
        "numStartups": 41, "ratio": 0.1, "theme": "dunkel ü", "last": null,
        "mcpServers": {"other": {"command": "other", "env": {URL_KEY: "http://other.example:1"}}},
        "projects": {"/work/b": {"mcpServers": {}, "history": ["x"]}},
        "env": {"EDITOR": "vi"}
    });
    let mut node = &mut data;
    for name in &place.way {
        if !node.is_object() {
            *node = json!({});
        }
        node = &mut node[name.as_str()];
    }
    *node = entry;
    std::fs::write(&place.path, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
    data
}

fn on_disk(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn old_pair(folder: &Folder) -> Value {
    json!({
        "PSEUDOLIFE_WRITER_ID": "app", URL_KEY: BANK,
        FILE_KEY: folder.0.join("old.token"), "PSEUDOLIFE_MCP_NO_SPAWN": "1", "MINE": "kept"
    })
}

/// The entry form of the place, with this environment.
fn entry_with(place: &Place, env: Value) -> Value {
    if place.part == Part::Settings {
        env
    } else {
        json!({"type": "stdio", "command": "/opt/pseudolife-mcp", "args": ["shim"], "env": env, "timeout": 9})
    }
}

fn new_pair(folder: &Folder) -> Pair {
    Pair {
        url: BANK.into(),
        file: folder.0.join("banks/new.token").to_str().unwrap().into(),
    }
}

fn read(place: &Place) -> Entry {
    match place.read() {
        Found::Entry(entry) => entry,
        other => panic!("{place:?}: {other:?}"),
    }
}

#[test]
fn a_new_pair_changes_only_the_two_settings_and_keeps_the_earlier_file() {
    let folder = Folder::new();
    let new = new_pair(&folder);
    for place in places(&folder) {
        let mut wanted = save(&place, entry_with(&place, old_pair(&folder)));
        let before = std::fs::read(&place.path).unwrap();
        let entry = read(&place);
        assert_eq!(entry.pair().unwrap().url, BANK, "{place:?}");
        let done = place.replace_with(&entry, &new, |path, before, after| {
            json::exchange(place.app, path, before, after)
        });
        let Ok(Replaced::Done { backup: Some(kept) }) = done else {
            panic!("{place:?}: {done:?}");
        };
        assert_eq!(std::fs::read(kept).unwrap(), before, "{place:?}");
        let mut node = &mut wanted;
        for name in place.env_way() {
            node = &mut node[name.as_str()];
        }
        node[FILE_KEY] = json!(new.file);
        assert_eq!(on_disk(&place.path), wanted, "{place:?}");
        assert_eq!(read(&place).pair(), Some(new.clone()), "{place:?}");
        // A second run has nothing to write.
        let again = place.replace_with(&entry, &new, |_, _, _| panic!("written twice"));
        assert_eq!(again, Ok(Replaced::Done { backup: None }), "{place:?}");
    }
}

#[test]
fn an_entry_without_an_address_gets_both_halves_in_one_write() {
    let folder = Folder::new();
    let new = new_pair(&folder);
    for place in places(&folder) {
        for env in [json!({FILE_KEY: "/old.token"}), json!({})] {
            save(&place, entry_with(&place, env));
            let mut writes = Vec::new();
            let done = place.replace_with(&read(&place), &new, |path, before, after| {
                writes.push(serde_json::from_slice::<Value>(after).unwrap());
                json::exchange(place.app, path, before, after)
            });
            assert!(
                matches!(done, Ok(Replaced::Done { .. })),
                "{place:?}: {done:?}"
            );
            assert_eq!(writes.len(), 1, "{place:?}");
            let env = place
                .env_way()
                .iter()
                .fold(&writes[0], |node, name| &node[name.as_str()]);
            assert_eq!(
                (env[URL_KEY].as_str(), env[FILE_KEY].as_str()),
                (Some(new.url.as_str()), Some(new.file.as_str())),
                "{place:?}"
            );
        }
    }
}

#[test]
fn an_entry_that_is_not_the_expected_one_any_more_stays_as_it_is() {
    let folder = Folder::new();
    for place in places(&folder) {
        save(&place, entry_with(&place, old_pair(&folder)));
        let entry = read(&place);
        let mut other = old_pair(&folder);
        other[URL_KEY] = json!("https://other.example.com:8765");
        for changed in [Some(entry_with(&place, other)), Some(json!("x")), None] {
            save(&place, changed.unwrap_or(Value::Null));
            let (before, names) = (std::fs::read(&place.path).unwrap(), folder.names());
            let done = place.replace_with(&entry, &new_pair(&folder), |_, _, _| panic!("written"));
            assert_eq!(done, Ok(Replaced::Changed), "{place:?}");
            assert_eq!(std::fs::read(&place.path).unwrap(), before);
            assert_eq!(folder.names(), names);
        }
        std::fs::remove_file(&place.path).unwrap();
        let done = place.replace_with(&entry, &new_pair(&folder), |_, _, _| panic!("written"));
        assert_eq!(done, Ok(Replaced::Changed), "{place:?}");
        assert!(!place.path.exists());
    }
}

/// The app saves its file between our look and our write, as Claude Code does
/// while it runs: its save is kept, and ours still lands.
#[test]
fn a_save_by_the_app_in_the_meantime_is_kept() {
    let folder = Folder::new();
    let new = new_pair(&folder);
    for place in places(&folder) {
        save(&place, entry_with(&place, old_pair(&folder)));
        let entry = read(&place);
        let mut saves = 0;
        let done = place.replace_with(&entry, &new, |path, before, after| {
            if saves < 3 {
                saves += 1;
                let mut data = on_disk(path);
                data["numStartups"] = json!(100 + saves);
                std::fs::write(path, data.to_string()).unwrap();
            }
            json::exchange(place.app, path, before, after)
        });
        assert!(
            matches!(done, Ok(Replaced::Done { .. })),
            "{place:?}: {done:?}"
        );
        assert_eq!(on_disk(&place.path)["numStartups"], 103, "{place:?}");
        assert_eq!(read(&place).pair(), Some(new.clone()), "{place:?}");
    }
}

#[test]
fn a_save_that_changes_the_entry_itself_wins() {
    let folder = Folder::new();
    for place in places(&folder) {
        save(&place, entry_with(&place, old_pair(&folder)));
        let entry = read(&place);
        let mut theirs = old_pair(&folder);
        theirs[FILE_KEY] = json!("/chosen/by/hand.token");
        let done = place.replace_with(&entry, &new_pair(&folder), |path, before, after| {
            save(&place, entry_with(&place, theirs.clone()));
            json::exchange(place.app, path, before, after)
        });
        assert_eq!(done, Ok(Replaced::Changed), "{place:?}");
        assert_eq!(
            read(&place).file.text(),
            Some("/chosen/by/hand.token"),
            "{place:?}"
        );
    }
}

#[test]
fn a_refused_write_leaves_the_file_and_nothing_beside_it() {
    let folder = Folder::new();
    let place = &places(&folder)[0];
    save(place, entry_with(place, old_pair(&folder)));
    let entry = read(place);
    let before = std::fs::read(&place.path).unwrap();
    let error = place
        .replace_with(&entry, &new_pair(&folder), |_, _, _| Err("no space".into()))
        .unwrap_err();
    assert_eq!(error, "no space");
    // The writer itself, against a file that is not what it was told.
    let error = json::exchange(place.app, &place.path, b"other", b"new").unwrap_err();
    assert!(error.settled() && error.why.contains("newer content was preserved"));
    assert!(!error.why.contains("recovery files"), "{error:?}");
    assert_eq!(std::fs::read(&place.path).unwrap(), before);
    assert_eq!(folder.names(), ["settings.json"]);
}

/// A write that ended without being settled is an error, whatever the file
/// holds by then: only its message knows what was kept.
#[test]
fn an_unsettled_write_is_never_taken_for_done() {
    let folder = Folder::new();
    let new = new_pair(&folder);
    for place in places(&folder) {
        save(&place, entry_with(&place, old_pair(&folder)));
        let done = place.replace_with(&read(&place), &new, |path, _, after| {
            std::fs::write(path, after).unwrap();
            Err(Stopped {
                why: "recovery files: here".into(),
                left: Left::Uncertain,
            })
        });
        assert_eq!(done, Err("recovery files: here".into()), "{place:?}");
    }
}

/// A write went through, and then the file cannot be read, or the app keeps
/// writing the earlier entry: the error says so, and names what was kept.
#[test]
fn a_write_that_cannot_be_confirmed_says_what_was_kept() {
    let folder = Folder::new();
    let new = new_pair(&folder);
    let kept = folder.0.join("kept");
    for place in places(&folder) {
        for unreadable in [true, false] {
            save(&place, entry_with(&place, old_pair(&folder)));
            let done = place.replace_with(&read(&place), &new, |path, before, _| {
                std::fs::remove_file(path).unwrap();
                if unreadable {
                    std::fs::create_dir(path).unwrap();
                } else {
                    std::fs::write(path, before).unwrap();
                }
                Ok(kept.clone())
            });
            let error = done.unwrap_err();
            assert!(error.contains("could not be confirmed"), "{error:?}");
            assert!(error.contains(kept.to_str().unwrap()), "{error:?}");
            if unreadable {
                std::fs::remove_dir(&place.path).unwrap();
            }
        }
    }
}

/// Only a file in use is waited for, and never after an uncertain write,
/// except where Antigravity's marker answers the second try.
#[test]
fn an_uncertain_write_is_not_tried_again() {
    for (left, desktop, antigravity) in [
        (Left::Untouched, true, true),
        (Left::Theirs, true, true),
        (Left::Uncertain, false, true),
    ] {
        for (why, held) in [("x (os error 32)", cfg!(windows)), ("no space", false)] {
            let stopped = Stopped {
                why: why.into(),
                left,
            };
            assert_eq!(json::again(App::ClaudeDesktop, &stopped), held && desktop);
            assert_eq!(json::again(App::Antigravity, &stopped), held && antigravity);
        }
    }
}

/// Antigravity's file is written under the two locks that its setup step and
/// `update` hold.
#[test]
fn antigravitys_entry_waits_for_a_running_update() {
    let folder = Folder::new();
    let place = places(&folder).pop().unwrap();
    assert_eq!(place.app, App::Antigravity);
    let layout = crate::runtime::Layout {
        root: folder.0.join("runtimes"),
        launcher: folder.0.join("launcher"),
        user_bin: None,
        user_path: false,
    };
    save(&place, entry_with(&place, old_pair(&folder)));
    let (entry, new) = (read(&place), new_pair(&folder));
    let before = std::fs::read(&place.path).unwrap();
    let running = crate::runtime::UpdateLock::acquire(&layout).unwrap();
    let error = place
        .replace_under(|| Ok(layout.clone()), &entry, &new)
        .unwrap_err();
    assert!(error.contains("another native runtime update"), "{error}");
    assert_eq!(std::fs::read(&place.path).unwrap(), before);
    drop(running);
    let done = place.replace_under(|| Ok(layout.clone()), &entry, &new);
    assert!(matches!(done, Ok(Replaced::Done { .. })), "{done:?}");
    assert_eq!(read(&place).pair(), Some(new.clone()));
    // The marker of a write that did not settle stops the next call too,
    // although the entry already looks as it should.
    let recovery = folder.0.join(".client-native-backup-1");
    crate::board::state::private_dir(&recovery).unwrap();
    std::fs::write(recovery.join("antigravity.intent"), "1").unwrap();
    let error = place
        .replace_under(|| Ok(layout.clone()), &entry, &new)
        .unwrap_err();
    assert!(
        error.contains("Interrupted Antigravity recovery"),
        "{error}"
    );
}

/// A new address beside a token of the entry's own, or in place of a
/// reference, would be another arrangement than the one that is there.
#[test]
fn an_entry_that_is_not_a_plain_pair_is_never_changed() {
    let folder = Folder::new();
    for place in places(&folder) {
        for env in [
            json!({URL_KEY: BANK, TOKEN_KEY: "fixture-bearer"}),
            json!({URL_KEY: "${BANK}", FILE_KEY: "/old.token"}),
            json!({URL_KEY: BANK, FILE_KEY: "$HOME/old.token"}),
            json!({URL_KEY: 7, FILE_KEY: "/old.token"}),
        ] {
            save(&place, entry_with(&place, env.clone()));
            let done = place.replace_with(&read(&place), &new_pair(&folder), |_, _, _| {
                panic!("written")
            });
            assert!(done.unwrap_err().starts_with("the entry was not changed"));
        }
    }
}

#[test]
fn an_address_is_shown_without_what_could_be_a_secret() {
    for (held, shown) in [
        (
            "https://bank.example.com:8765",
            "https://bank.example.com:8765",
        ),
        (
            "https://bank.example.com/mcp?key=fixture-bearer",
            "https://bank.example.com/..",
        ),
        ("https://me:fixture-bearer@bank.example.com", ".."),
        ("https://me:fixture/bearer@bank.example.com", ".."),
        ("https:bank.example.com/mcp?key=fixture-bearer", ".."),
        ("fixture-bearer", ".."),
        ("/home/user/old.token", "/home/user/old.token"),
        ("~/old.token", "~/old.token"),
        ("C:\\tokens\\old.token", "C:\\tokens\\old.token"),
    ] {
        let pair = Pair {
            url: held.into(),
            file: "/x".into(),
        };
        assert_eq!(format!("{pair:?}"), format!("Pair({shown:?}, \"/x\")"));
        let setting = Setting::Text(held.into());
        assert_eq!(format!("{setting:?}"), format!("Text({shown:?})"));
    }
}

#[test]
fn every_form_of_an_entry_is_told_apart() {
    let folder = Folder::new();
    let registration = &places(&folder)[0];
    let settings = &places(&folder)[1];
    let program = |env: Value| json!({"command": "pseudolife-mcp", "env": env});
    let text = |text: &str| Setting::Text(text.into());
    let cases = [
        (
            program(json!({URL_KEY: BANK, FILE_KEY: "/a"})),
            (Kind::Program, text(BANK), text("/a"), false),
        ),
        (
            program(json!({FILE_KEY: "/a", TOKEN_KEY: "literal"})),
            (Kind::Program, Setting::Unset, text("/a"), true),
        ),
        (
            program(json!({URL_KEY: "${BANK}", TOKEN_KEY: ""})),
            (Kind::Program, text("${BANK}"), Setting::Unset, false),
        ),
        (
            program(json!({URL_KEY: 7, FILE_KEY: null})),
            (Kind::Program, Setting::Other, Setting::Unset, false),
        ),
        (
            program(Value::Null),
            (Kind::Program, Setting::Unset, Setting::Unset, false),
        ),
        (
            program(json!(["x"])),
            (Kind::Other, Setting::Unset, Setting::Unset, false),
        ),
        (
            json!({"type": "http", "url": "https://bank.example.com/mcp",
                   "headers": {"authorization": "Bearer x"}}),
            (
                Kind::Http,
                text("https://bank.example.com/mcp"),
                Setting::Unset,
                true,
            ),
        ),
        (
            json!({"httpUrl": "http://127.0.0.1:8765/mcp"}),
            (
                Kind::Http,
                text("http://127.0.0.1:8765/mcp"),
                Setting::Unset,
                false,
            ),
        ),
        (
            json!({"type": "sse", "command": "x"}),
            (Kind::Other, Setting::Unset, Setting::Unset, false),
        ),
        (
            json!("x"),
            (Kind::Other, Setting::Unset, Setting::Unset, false),
        ),
    ];
    for (entry, wanted) in cases {
        save(registration, entry.clone());
        let found = read(registration);
        assert_eq!(
            (
                found.kind,
                found.url.clone(),
                found.file.clone(),
                found.literal
            ),
            wanted,
            "{entry}"
        );
        assert_eq!(
            found.pair().is_some(),
            wanted == (Kind::Program, text(BANK), text("/a"), false)
        );
    }
    save(settings, json!({URL_KEY: BANK, FILE_KEY: "/a"}));
    assert_eq!(read(settings).kind, Kind::Settings);
    save(settings, json!([]));
    assert_eq!(read(settings).kind, Kind::Other);
    // An entry that cannot take a pair is refused before anything is written.
    save(registration, json!({"url": "https://bank.example.com/mcp"}));
    let refused = registration.replace_with(&read(registration), &new_pair(&folder), |_, _, _| {
        panic!("written")
    });
    assert!(refused.is_err(), "{refused:?}");
}

#[test]
fn a_token_in_an_entry_is_never_printed() {
    let folder = Folder::new();
    let place = &places(&folder)[0];
    save(
        place,
        entry_with(place, json!({URL_KEY: BANK, TOKEN_KEY: "fixture-bearer"})),
    );
    let entry = read(place);
    assert!(entry.literal);
    assert!(!format!("{entry:?}").contains("fixture-bearer"));
}

#[test]
fn a_place_without_an_entry_or_a_readable_file_says_so() {
    let folder = Folder::new();
    let place = &places(&folder)[0];
    assert_eq!(place.read(), Found::Nothing);
    save(place, Value::Null);
    assert_eq!(place.read(), Found::Nothing);
    for text in ["", "{}", r#"{"mcpServers": []}"#] {
        std::fs::write(&place.path, text).unwrap();
        assert_eq!(place.read(), Found::Nothing, "{text}");
    }
    for text in ["{", "[]"] {
        std::fs::write(&place.path, text).unwrap();
        assert!(matches!(place.read(), Found::Unreadable(_)), "{text}");
    }
}

#[test]
fn the_projects_in_claude_codes_file_are_places_of_their_own() {
    let folder = Folder::new();
    let project = &places(&folder)[2];
    save(project, entry_with(project, old_pair(&folder)));
    let text = std::fs::read_to_string(&project.path).unwrap();
    let data = crate::cli::connect::pyjson::loads(&text).unwrap().unwrap();
    let J::Dict(data) = data else { panic!() };
    assert_eq!(
        json::claude_projects(&project.path, &data),
        std::slice::from_ref(project)
    );
}

/// `Place::edit`: further variables in the same write as the pair,
/// and some of them taken out.
#[test]
fn variables_are_set_and_taken_out_in_one_write() {
    let folder = Folder::new();
    const SPAWN: &str = "PSEUDOLIFE_MCP_NO_SPAWN";
    let set = |name: &str, value: &str| (name.to_owned(), Some(value.to_owned()));
    let out = |name: &str| (name.to_owned(), None);
    for place in places(&folder) {
        let mut env = old_pair(&folder);
        env[TOKEN_KEY] = json!("literal");
        env[SPAWN] = json!("0");
        let mut wanted = save(&place, entry_with(&place, env));
        // `edit` itself takes Antigravity's locks, which lie in the user's
        // home, so the write is passed in here as well.
        let entry = read(&place);
        let edits = [
            set(URL_KEY, "https://new.example.com:8765"),
            set(SPAWN, "1"),
            out(FILE_KEY),
            out(TOKEN_KEY),
            out("NOT_THERE"),
        ];
        let mut writes = 0;
        let done = place.edit_with(&entry, &edits, |path, before, after| {
            writes += 1;
            if writes == 1 {
                // The app saves something else at this moment.
                let mut data = on_disk(path);
                data["numStartups"] = json!(100);
                std::fs::write(path, data.to_string()).unwrap();
            }
            json::exchange(place.app, path, before, after)
        });
        assert!(
            matches!(done, Ok(Replaced::Done { backup: Some(_) })),
            "{place:?}: {done:?}"
        );
        wanted["numStartups"] = json!(100);
        let env = place
            .env_way()
            .iter()
            .fold(&mut wanted, |node, name| &mut node[name.as_str()]);
        env[URL_KEY] = json!("https://new.example.com:8765");
        env[SPAWN] = json!("1");
        let env = env.as_object_mut().unwrap();
        env.remove(FILE_KEY);
        env.remove(TOKEN_KEY);
        assert_eq!(on_disk(&place.path), wanted, "{place:?}");
        // The second run has nothing to write, and the entry that was read
        // before is not the expected one for another change any more.
        let again = place.edit_with(&entry, &edits, |_, _, _| panic!("written twice"));
        assert_eq!(again, Ok(Replaced::Done { backup: None }), "{place:?}");
        let other = [set(URL_KEY, BANK), set(SPAWN, "0")];
        let changed = place.edit_with(&entry, &other, |_, _, _| panic!("written"));
        assert_eq!(changed, Ok(Replaced::Changed), "{place:?}");
    }
}
