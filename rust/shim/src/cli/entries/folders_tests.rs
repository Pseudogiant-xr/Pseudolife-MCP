//! One entry at a time against banks that write down every token they see.
//! Each test has its home in a temporary folder of its own.
use super::super::codex_projects::{Project, Projects};
use super::super::own_bank::{Local, OwnBank};
use super::super::{FILE_KEY, SERVER, TOKEN_KEY, URL_KEY};
use super::*;
use crate::cli::connect::pair::held_up_in;
use serde_json::{Value, json};
use std::collections::HashMap;

const OWN: &str = "http://127.0.0.1:8765";
const FAR: &str = "https://bank.example.com:8765";
const PRINT: &str = "00112233445566aa";

/// The banks by address: their tokens with the names they know them under.
#[derive(Default)]
struct Banks {
    banks: HashMap<String, (Health, HashMap<String, Option<String>>)>,
    seen: RefCell<Vec<(String, String)>>,
    /// The addresses whose `/health` was read.
    looked: RefCell<Vec<String>>,
    /// They answer `/health`, and do not say whether they accept a token.
    unclear: bool,
}
impl Banks {
    fn with(mut self, url: &str, bank: Option<&str>, tokens: &[(&str, Option<&str>)]) -> Self {
        let health = Health {
            auth: !tokens.is_empty(),
            bank: bank.map(str::to_owned),
        };
        let tokens = tokens
            .iter()
            .map(|(token, name)| ((*token).to_owned(), name.map(str::to_owned)))
            .collect();
        self.banks.insert(url.into(), (health, tokens));
        self
    }
    fn at(&self, pair: &TokenFor) -> Option<&HashMap<String, Option<String>>> {
        let seen = (pair.url().to_owned(), pair.token().to_owned());
        self.seen.borrow_mut().push(seen);
        let address = Address::parse(pair.url()).unwrap();
        self.banks
            .iter()
            .find(|(url, _)| Address::parse(url).unwrap() == address)
            .map(|(_, (_, tokens))| tokens)
    }
    /// The tokens that reached the bank at `url`.
    fn saw(&self, url: &str) -> Vec<String> {
        let mut tokens: Vec<String> = self
            .seen
            .borrow()
            .iter()
            .filter(|(to, _)| Address::parse(to) == Address::parse(url))
            .map(|(_, token)| token.clone())
            .collect();
        tokens.sort();
        tokens.dedup();
        tokens
    }
}
impl Bank for Banks {
    async fn health(&self, url: &str) -> Option<Health> {
        self.looked.borrow_mut().push(url.to_owned());
        let address = Address::parse(url).unwrap();
        self.banks
            .iter()
            .find(|(url, _)| Address::parse(url).unwrap() == address)
            .map(|(_, (health, _))| health.clone())
    }
    async fn accepts(&self, pair: &TokenFor) -> Answer {
        match self.at(pair) {
            _ if self.unclear => Answer::Unclear,
            None => Answer::Unclear,
            Some(tokens) if tokens.contains_key(pair.token()) => Answer::Accepted,
            Some(_) => Answer::Refused,
        }
    }
    async fn principal(&self, pair: &TokenFor) -> Option<String> {
        self.at(pair)?.get(pair.token())?.clone()
    }
}

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        // Resolved: macOS keeps its temporary folder behind a link.
        let temp = crate::setup::codex::resolved_path(&std::env::temp_dir()).unwrap();
        let path = temp.join(format!("bank-folders-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&path.join(".pseudolife-mcp")).unwrap();
        crate::board::state::private_dir(&path.join(".codex/pseudolife")).unwrap();
        Self(path)
    }
    fn earlier(&self, name: &str) -> PathBuf {
        self.0.join(".pseudolife-mcp").join(name)
    }
    fn token(&self, path: &Path, token: &str) {
        let _ = std::fs::remove_file(path);
        crate::board::state::private_dir(path.parent().unwrap()).unwrap();
        crate::board::state::atomic_create(path, token.as_bytes()).unwrap();
    }
    /// A kept copy of `name`, `age` seconds old.
    fn copy(&self, name: &str, token: &str, age: u64) {
        let path = self.earlier(&format!(
            "{name}.bak-pseudolife-{}",
            uuid::Uuid::new_v4().simple()
        ));
        self.token(&path, token);
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(then)
            .unwrap();
    }
    fn place(&self, app: App, part: json::Part) -> Place {
        let settings = part == json::Part::Settings;
        Place::Json(json::Place {
            app,
            path: self.0.join(format!("{}-{settings}.json", app_name(app))),
            part,
            way: if settings {
                vec!["env".into()]
            } else {
                vec!["mcpServers".into(), SERVER.into()]
            },
        })
    }
    fn save(&self, place: &Place, env: Value) {
        let Place::Json(place) = place else { panic!() };
        let data = if place.part == json::Part::Settings {
            json!({"env": env})
        } else {
            json!({"mcpServers": {SERVER: {"command": "pseudolife-mcp", "env": env}}})
        };
        std::fs::write(&place.path, data.to_string()).unwrap();
    }
    fn claude(&self, url: &str, file: &Path) -> Place {
        let place = self.place(App::ClaudeCode, json::Part::Registration);
        self.save(&place, json!({URL_KEY: url, FILE_KEY: file}));
        place
    }
    fn store(&self) -> BankStore {
        BankStore::at(self.earlier("banks"))
    }
    fn folders<'a>(&self, banks: &'a Banks, local: Local) -> Folders<'a, Banks> {
        Folders {
            store: self.store(),
            earlier: self.0.join(".pseudolife-mcp"),
            codex: self.0.join(".codex/pseudolife"),
            local: local.into(),
            find: &|| panic!("Docker was asked"),
            held_up: &|_, _| None,
            codex_says: &|_, _| panic!("Codex was asked"),
            bank: banks,
            asked: RefCell::default(),
            settled: RefCell::default(),
        }
    }
    fn run(&self, banks: &Banks, local: Local, places: &[Place]) -> Report {
        // Beside the places given, nobody works with the settings. Here each
        // place has a file of its own, so they are put where Claude Code reads.
        let (own, work) = (self.0.join("claude.json"), self.0.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        let mut data = json!({"mcpServers": {}, "projects": {work.to_str().unwrap(): {}}});
        for place in places {
            let Place::Json(place) = place else { continue };
            if place.app != App::ClaudeCode || place.part == json::Part::Settings {
                continue;
            }
            let text = std::fs::read_to_string(&place.path).unwrap();
            let servers: Value = serde_json::from_str(&text).unwrap();
            match &place.part {
                json::Part::Project(_) => data["projects"][work.to_str().unwrap()] = servers,
                json::Part::Shared(_) => std::fs::write(work.join(".mcp.json"), text).unwrap(),
                _ => data["mcpServers"] = servers["mcpServers"].clone(),
            }
        }
        std::fs::write(&own, data.to_string()).unwrap();
        let settings = self.0.join("settings.json");
        let held_up = |before: &Named, after: &Named| held_up_in(&own, &settings, before, after);
        let folders = Folders {
            held_up: &held_up,
            ..self.folders(banks, local)
        };
        reported(&folders, places)
    }
    /// Codex's registration with these two settings, under this home.
    fn codex(&self, url: Option<&str>, file: &Path) -> Place {
        let folder = self.0.join(".codex");
        let url = url.map_or(String::new(), |url| format!("{URL_KEY} = {url:?}\n"));
        let text = format!(
            "[mcp_servers.pseudolife-memory]\ncommand = \"pseudolife-mcp\"\n[mcp_servers.pseudolife-memory.env]\n{url}{FILE_KEY} = {file:?}\n"
        );
        std::fs::write(folder.join("config.toml"), text).unwrap();
        Place::CodexRegistration(folder)
    }
    /// Codex's answer when nothing but that file and these projects count.
    fn effective(&self, projects: Vec<Project>) -> Result<Told, String> {
        let text = std::fs::read_to_string(self.0.join(".codex/config.toml")).unwrap();
        let user = serde_json::to_value(toml::from_str::<toml::Value>(&text).unwrap()).unwrap();
        let server = user["mcp_servers"]["pseudolife-memory"].clone();
        let projects = Projects {
            found: projects,
            unread: Vec::new(),
        };
        Ok(Told::fixture(server, projects))
    }
    fn told(&self, banks: &Banks, places: &[Place], told: &Result<Told, String>) -> Report {
        let says = |_: &Path, _| -> Asked { Box::pin(std::future::ready(told.clone())) };
        let folders = Folders {
            codex_says: &says,
            ..self.folders(banks, own())
        };
        reported(&folders, places)
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn block<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn reported(folders: &Folders<'_, Banks>, places: &[Place]) -> Report {
    let report = Mutex::default();
    block(folders.run(places, &report));
    report.into_inner().unwrap()
}

fn own() -> Local {
    Local::Own(OwnBank::fixture(
        8765,
        PRINT,
        Some("t-claude:claude-code"),
        Some("t-own"),
    ))
}

fn entry(place: &Place) -> Entry {
    match block(place.read()) {
        Found::Entry(entry) => entry,
        other => panic!("{other:?}"),
    }
}

fn held(place: &Place) -> String {
    std::fs::read_to_string(entry(place).file.text().unwrap()).unwrap()
}

/// The entry names a file in the folder of its own address.
fn in_its_folder(home: &Home, place: &Place) -> bool {
    let entry = entry(place);
    let folder = home
        .store()
        .folder(&Address::parse(entry.url.text().unwrap()).unwrap());
    Path::new(entry.file.text().unwrap()).starts_with(folder)
}

#[test]
fn a_working_login_moves_and_the_earlier_file_stays() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-far");
    // The address keeps the spelling the entry has.
    let place = home.claude("HTTPS://Bank.example.com:8765/", &file);
    let banks = Banks::default().with(FAR, Some("ff"), &[("t-far", Some("laptop"))]);
    let report = home.run(&banks, own(), std::slice::from_ref(&place));
    assert_eq!(
        report.changed,
        [
            "Claude Code: its login for https://bank.example.com:8765 is now in the folder of that bank"
        ]
    );
    assert!(report.left.is_empty() && report.later.is_empty());
    assert!(in_its_folder(&home, &place));
    assert_eq!(held(&place), "t-far");
    assert_eq!(
        entry(&place).url.text(),
        Some("HTTPS://Bank.example.com:8765/")
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "t-far");
    // The next run has nothing to do, and asks nobody.
    let again = Banks::default();
    assert!(home.run(&again, own(), &[place]).is_empty());
    assert!(again.seen.borrow().is_empty());
}

#[test]
fn each_place_of_an_app_moves_and_the_app_gets_one_line() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-claude");
    let places = [
        home.claude(OWN, &file),
        home.place(App::ClaudeCode, json::Part::Settings),
    ];
    home.save(&places[1], json!({URL_KEY: OWN, FILE_KEY: file}));
    let banks = Banks::default().with(OWN, Some(PRINT), &[("t-claude", Some("claude-code"))]);
    let report = home.run(&banks, own(), &places);
    assert_eq!(report.lines().count(), 1, "{report:?}");
    assert_eq!(entry(&places[0]).pair(), entry(&places[1]).pair());
    assert!(places.iter().all(|place| in_its_folder(&home, place)));
}

/// The settings file has a second name, which a replacement would leave with
/// the earlier content: the line gives the writer's own reason.
#[test]
fn an_entry_that_the_writer_refuses_is_named_with_its_reason() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-far");
    let place = home.claude(FAR, &file);
    let before = entry(&place);
    let Place::Json(json) = &place else { panic!() };
    std::fs::hard_link(&json.path, home.0.join("other-name.json")).unwrap();
    let banks = Banks::default().with(FAR, None, &[("t-far", None)]);
    let report = home.run(&banks, own(), std::slice::from_ref(&place));
    assert!(report.changed.is_empty() && report.later.is_empty());
    let [line] = &report.left[..] else {
        panic!("{report:?}")
    };
    assert!(
        line.starts_with("Claude Code: its settings were not changed as planned: ")
            && line.contains("hard link"),
        "{line}"
    );
    assert_eq!(entry(&place), before);
}

/// An app of a far bank that lost its login; its file holds a token that bank
/// does not know. The far bank shows the same fingerprint as this computer's: a
/// restored copy.
#[test]
fn an_app_that_lost_its_login_gets_the_newest_kept_one_back() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-claude");
    home.copy("claude-code.token", "t-own", 5);
    home.copy("claude-code.token", "t-newer", 10);
    home.copy("claude-code.token", "t-older", 20);
    let place = home.claude(FAR, &file);
    let banks = Banks::default()
        .with(OWN, Some(PRINT), &[("t-claude", Some("claude-code"))])
        .with(
            FAR,
            Some(PRINT),
            &[
                ("t-newer", Some("claude-code")),
                ("t-older", Some("claude-code")),
            ],
        );
    let report = home.run(&banks, own(), std::slice::from_ref(&place));
    assert_eq!(
        report.changed,
        [
            "Claude Code: it has its earlier login for https://bank.example.com:8765 back, as \"claude-code\". Restart it"
        ]
    );
    assert_eq!(held(&place), "t-newer");
    assert!(in_its_folder(&home, &place));
    assert_eq!(banks.saw(FAR), ["t-newer"]);
    assert!(banks.saw(OWN).is_empty());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "t-claude");
}

#[test]
fn a_kept_copy_goes_back_only_under_a_name_that_can_be_the_apps() {
    for (name, back) in [
        (Some("claude-code"), true),
        (Some("laptop"), false),
        (Some("default"), true),
        (Some("codex"), false),
        (Some("unattended-update"), false),
        (None, false),
    ] {
        let home = Home::new();
        let file = home.earlier("claude-code.token");
        home.token(&file, "t-dead");
        home.copy("claude-code.token", "t-kept", 5);
        let place = home.claude(FAR, &file);
        let banks = Banks::default().with(FAR, None, &[("t-kept", name)]);
        let report = home.run(&banks, Local::None, std::slice::from_ref(&place));
        assert_eq!(
            report.changed.len(),
            usize::from(back),
            "{name:?} {report:?}"
        );
        assert_eq!(report.left.len(), usize::from(!back), "{name:?} {report:?}");
        assert_eq!(in_its_folder(&home, &place), back, "{name:?}");
        if !back {
            // A name that is no app's: the line says why it stays away.
            let earlier = if name == Some("laptop") {
                "An earlier one, \"laptop\", still works there. It is not put back by itself, because another app may have that name by now. "
            } else {
                ""
            };
            assert_eq!(
                report.left,
                [format!(
                    "Claude Code: the bank at https://bank.example.com:8765 does not accept its login. {earlier}On the bank's computer run `pseudolife-mcp invite <name>`, then here: pseudolife-mcp connect https://bank.example.com:8765 --read-code --client claude-code"
                )]
            );
        }
    }
}

/// Two apps under one name would share one mailbox. `default` is everybody's
/// name at a bank with a single token.
#[test]
fn a_name_that_another_app_works_under_is_not_given_back() {
    for (name, back) in [("claude-code", false), ("default", true)] {
        let home = Home::new();
        let file = home.earlier("claude-code.token");
        home.token(&file, "t-dead");
        home.copy("claude-code.token", "t-kept", 5);
        let gemini = home.place(App::Gemini, json::Part::Registration);
        let theirs = home.earlier("gemini.token");
        home.token(&theirs, "t-kept");
        home.save(&gemini, json!({URL_KEY: FAR, FILE_KEY: theirs}));
        let places = [home.claude(FAR, &file), gemini];
        let banks = Banks::default().with(FAR, None, &[("t-kept", Some(name))]);
        let report = home.run(&banks, Local::None, &places);
        assert_eq!(in_its_folder(&home, &places[0]), back, "{name} {report:?}");
        // The app that works moves in either case.
        assert!(in_its_folder(&home, &places[1]));
    }
}

/// Every form the entry of another app can take beside Gemini CLI, which lost
/// its login. A kept one under Gemini's own name goes back, unless the other
/// entry holds the very same token. That is compared here: whatever the entry
/// says, no bank is asked about it.
#[test]
fn a_kept_login_goes_back_unless_another_app_holds_the_same_one() {
    type Others = fn(&Home, &Path, &str) -> Vec<Place>;
    const THIRD: &str = "https://third.example.com:8765";
    fn settings(home: &Home, env: Value) -> Place {
        let place = home.place(App::ClaudeCode, json::Part::Settings);
        home.save(&place, env);
        place
    }
    fn project(home: &Home, env: Value) -> Place {
        let place = home.place(App::ClaudeCode, json::Part::Shared("/work".into()));
        home.save(&place, env);
        place
    }
    fn raw(home: &Home, entry: Value) -> Place {
        let place = home.place(App::ClaudeCode, json::Part::Registration);
        let Place::Json(file) = &place else { panic!() };
        std::fs::write(
            &file.path,
            json!({"mcpServers": {SERVER: entry}}).to_string(),
        )
        .unwrap();
        place
    }
    // The other place, given a file with a token and the token itself, and
    // whether the token it holds is seen.
    let rows: [(&str, Others, bool); 24] = [
        ("both", |home, file, _| vec![home.claude(FAR, file)], true),
        (
            "both, another bank",
            |home, file, _| vec![home.claude(THIRD, file)],
            true,
        ),
        (
            "both, no such file",
            |home, _, _| vec![home.claude(FAR, &home.0.join("mine/none.token"))],
            false,
        ),
        (
            "both, a file for another address",
            |home, _, token| {
                let third = Address::parse(THIRD).unwrap();
                let file = home
                    .store()
                    .put(&third, App::ClaudeCode, token, Reason::Given);
                vec![home.claude(FAR, &file.unwrap())]
            },
            true,
        ),
        (
            "no address",
            |home, file, _| vec![home_claude(home, json!({FILE_KEY: file}))],
            true,
        ),
        (
            "no token file",
            |home, _, _| vec![home_claude(home, json!({URL_KEY: FAR}))],
            false,
        ),
        (
            "neither",
            |home, _, _| vec![home_claude(home, json!({}))],
            false,
        ),
        (
            "the address from the settings",
            |home, file, _| {
                vec![
                    home_claude(home, json!({FILE_KEY: file})),
                    settings(home, json!({URL_KEY: FAR})),
                ]
            },
            true,
        ),
        (
            "the token file from the settings",
            |home, file, _| {
                vec![
                    home_claude(home, json!({URL_KEY: FAR})),
                    settings(home, json!({FILE_KEY: file})),
                ]
            },
            true,
        ),
        (
            "the settings alone",
            |home, file, _| vec![settings(home, json!({URL_KEY: THIRD, FILE_KEY: file}))],
            true,
        ),
        (
            "settings with nothing of ours",
            |home, _, _| vec![settings(home, json!({"EDITOR": "vi"}))],
            false,
        ),
        (
            "a variable for the address",
            |home, file, _| {
                vec![home_claude(
                    home,
                    json!({URL_KEY: "https://${BANK}:8765", FILE_KEY: file}),
                )]
            },
            true,
        ),
        (
            "a variable in a whole path, and a file of that very name",
            |home, _, token| {
                let file = home.0.join("mine/${WHO}/other.token");
                home.token(&file, token);
                vec![home.claude(FAR, &file)]
            },
            false,
        ),
        (
            "a path that is not whole",
            |home, _, _| {
                vec![home_claude(
                    home,
                    json!({URL_KEY: FAR, FILE_KEY: "x.token"}),
                )]
            },
            false,
        ),
        (
            "a token in the entry",
            |home, _, token| vec![home_claude(home, json!({URL_KEY: FAR, TOKEN_KEY: token}))],
            true,
        ),
        (
            "a token in the settings",
            |home, _, token| vec![settings(home, json!({TOKEN_KEY: token}))],
            true,
        ),
        (
            "a variable for the token",
            |home, _, _| {
                vec![home_claude(
                    home,
                    json!({URL_KEY: FAR, TOKEN_KEY: "${TOKEN}"}),
                )]
            },
            false,
        ),
        (
            "http",
            |home, _, token| {
                vec![raw(
                    home,
                    json!({"type": "http", "url": format!("{FAR}/mcp"),
                "headers": {"authorization": format!("Bearer {token}")}}),
                )]
            },
            true,
        ),
        (
            "http without a header",
            |home, _, _| {
                vec![raw(
                    home,
                    json!({"type": "http", "url": format!("{FAR}/mcp")}),
                )]
            },
            false,
        ),
        (
            "another form",
            |home, _, _| vec![raw(home, json!(["x"]))],
            false,
        ),
        // A path in a repository can lead anywhere, also off this computer.
        (
            "a project's token file",
            |home, file, _| vec![project(home, json!({URL_KEY: FAR, FILE_KEY: file}))],
            false,
        ),
        (
            "a project's token",
            |home, _, token| vec![project(home, json!({URL_KEY: FAR, TOKEN_KEY: token}))],
            true,
        ),
        (
            "not readable",
            |home, _, _| {
                let place = home.place(App::ClaudeDesktop, json::Part::Registration);
                let Place::Json(file) = &place else { panic!() };
                std::fs::write(&file.path, "{").unwrap();
                vec![place]
            },
            false,
        ),
        ("no other app", |_, _, _| vec![], false),
    ];
    for (row, others, seen) in rows {
        for (token, name) in [
            ("t-kept", "gemini"),
            ("t-other", "gemini"),
            ("t-other", "laptop"),
        ] {
            let home = Home::new();
            let mut places = vec![gemini_without_a_login(&home, FAR)];
            // The user's own file, so that nothing happens to that app itself.
            let theirs = home.0.join("mine/other.token");
            home.token(&theirs, token);
            places.extend(others(&home, &theirs, token));
            let names = [("t-kept", Some(name)), ("t-other", Some("desk"))];
            let banks = Banks::default()
                .with(FAR, None, &names)
                .with(THIRD, None, &names);
            // Gemini alone: what it causes, without what the others do.
            let folders = home.folders(&banks, own());
            let outcome = block(folders.one(&places[0], &places));
            let back = name == "gemini" && !(seen && token == "t-kept");
            let case = format!("{row}, {token}, {name}: {outcome:?}");
            assert_eq!(in_its_folder(&home, &places[0]), back, "{case}");
            assert_eq!(banks.saw(FAR), ["t-dead", "t-kept"], "{case}");
            assert!(banks.saw(THIRD).is_empty(), "{case}");
            if back {
                continue;
            }
            let Outcome::Left(line) = outcome else {
                panic!("{case}")
            };
            assert!(
                !line.contains("t-kept") && line.contains("--client gemini"),
                "{case}"
            );
            if name == "gemini" {
                let other = if row.starts_with("a project") {
                    "Claude Code (project /work)"
                } else {
                    "Claude Code"
                };
                assert!(line.contains(&format!("but {other} uses it now")), "{case}");
            }
        }
    }
}

/// Gemini CLI at `url`: its login is refused, and a copy of it was kept.
fn gemini_without_a_login(home: &Home, url: &str) -> Place {
    let dead = home.earlier("gemini.token");
    home.token(&dead, "t-dead");
    home.copy("gemini.token", "t-kept", 5);
    let gemini = home.place(App::Gemini, json::Part::Registration);
    home.save(&gemini, json!({URL_KEY: url, FILE_KEY: dead}));
    gemini
}

/// Beside Claude Code as the installers and `connect` of 0.32.0 wrote it, with
/// both values in the registration and in the hooks' settings, an app gets a
/// kept login of its own name back by itself.
#[test]
fn a_kept_login_goes_back_beside_the_entries_of_the_last_release() {
    for (at, token) in [(FAR, "t-desk"), (OWN, "t-claude"), (FAR, "t-former")] {
        let home = Home::new();
        let file = home.earlier("claude-code.token");
        home.token(&file, token);
        let registration = home_claude(
            &home,
            json!({"PSEUDOLIFE_WRITER_ID": "claude-code", "PSEUDOLIFE_MCP_NO_SPAWN": "1",
                   FILE_KEY: file, URL_KEY: at,
                   "PSEUDOLIFE_AGENT_STATE_DIR": home.earlier("agent-state")}),
        );
        let settings = home.place(App::ClaudeCode, json::Part::Settings);
        home.save(
            &settings,
            json!({"EDITOR": "vi", FILE_KEY: file, URL_KEY: at}),
        );
        let gemini = gemini_without_a_login(&home, FAR);
        let places = [registration, settings, gemini];
        let banks = Banks::default()
            .with(OWN, Some(PRINT), &[("t-claude", Some("claude-code"))])
            .with(
                FAR,
                Some("ff"),
                &[("t-desk", Some("desk")), ("t-kept", Some("gemini"))],
            );
        let report = reported(&home.folders(&banks, own()), &places);
        assert_eq!(held(&places[2]), "t-kept", "{at} {report:?}");
    }
}

/// The settings name one bank and its token file, the registration another
/// bank and no file: that token stays with its bank.
#[test]
fn a_token_file_of_the_settings_stays_with_their_bank() {
    const THIRD: &str = "https://third.example.com:8765";
    let home = Home::new();
    let theirs = home.0.join("mine/far.token");
    home.token(&theirs, "t-far");
    let settings = home.place(App::ClaudeCode, json::Part::Settings);
    home.save(&settings, json!({URL_KEY: FAR, FILE_KEY: theirs}));
    let places = [
        gemini_without_a_login(&home, THIRD),
        home_claude(&home, json!({URL_KEY: THIRD})),
        settings,
    ];
    let banks = Banks::default()
        .with(THIRD, None, &[("t-kept", Some("gemini"))])
        .with(FAR, None, &[("t-far", Some("claude-code"))]);
    home.run(&banks, Local::None, &places);
    assert_eq!(banks.saw(THIRD), ["t-dead", "t-kept"]);
    assert_eq!(held(&places[0]), "t-kept");
}

/// The login in the bank's folder is another app's too, or has a name that is
/// no app's. It is not shared, and it is not replaced: at this computer's own
/// bank the app gets the present token in a file beside it.
#[test]
fn a_login_in_the_folder_is_not_shared_between_apps() {
    for (url, name, same, then) in [
        (FAR, "laptop", true, "t-dead"),
        (FAR, "laptop", false, "t-dead"),
        (FAR, "gemini", true, "t-dead"),
        (FAR, "gemini", false, "t-folder"),
        (OWN, "laptop", false, "t-own"),
        (OWN, "gemini", true, "t-own"),
        (OWN, "gemini", false, "t-folder"),
        // With a single token every app is `default`.
        (OWN, "default", true, "t-folder"),
    ] {
        let home = Home::new();
        let address = Address::parse(url).unwrap();
        let folder = home
            .store()
            .put(&address, App::Gemini, "t-folder", Reason::Given)
            .unwrap();
        let dead = home.earlier("gemini.token");
        home.token(&dead, "t-dead");
        let gemini = home.place(App::Gemini, json::Part::Registration);
        home.save(&gemini, json!({URL_KEY: url, FILE_KEY: dead}));
        let file = home.0.join("mine/claude.token");
        home.token(&file, if same { "t-folder" } else { "t-theirs" });
        let places = [gemini, home.claude(url, &file)];
        let print = if url == OWN { PRINT } else { "ff" };
        let banks = Banks::default().with(
            url,
            Some(print),
            &[
                ("t-folder", Some(name)),
                ("t-theirs", Some("desk")),
                ("t-own", Some("default")),
            ],
        );
        let report = home.run(&banks, own(), &places);
        let case = format!("{url} {name} {same} {report:?}");
        assert_eq!(held(&places[0]), then, "{case}");
        assert_eq!(std::fs::read_to_string(&folder).unwrap(), "t-folder");
        if then == "t-dead" {
            assert!(report.left[0].contains("--client gemini"), "{case}");
            assert_eq!(
                report.left[0].contains("\"laptop\""),
                name == "laptop",
                "{case}"
            );
        } else {
            assert!(in_its_folder(&home, &places[0]), "{case}");
            assert!(home.run(&banks, own(), &places).is_empty(), "{case}");
        }
    }
}

fn home_claude(home: &Home, env: Value) -> Place {
    let place = home.place(App::ClaudeCode, json::Part::Registration);
    home.save(&place, env);
    place
}

/// One place of an app works with the login in the bank's folder, another
/// one has a login the bank refuses: they are together again, and the login
/// that works stays what it is.
#[test]
fn a_login_that_works_is_not_replaced_for_another_place_of_the_app() {
    for (url, local, works) in [
        (OWN, own(), true),
        (OWN, own(), false),
        (FAR, own(), true),
        (FAR, Local::None, true),
    ] {
        let home = Home::new();
        let address = Address::parse(url).unwrap();
        let theirs = home
            .store()
            .put(&address, App::ClaudeCode, "t-laptop", Reason::Given)
            .unwrap();
        let file = home.earlier("claude-code.token");
        home.token(&file, "t-former");
        let settings = home.place(App::ClaudeCode, json::Part::Settings);
        home.save(&settings, json!({URL_KEY: url, FILE_KEY: theirs}));
        let places = [home.claude(url, &file), settings];
        let print = if url == OWN { PRINT } else { "ff" };
        let mut tokens = vec![("t-claude", Some("claude-code"))];
        if works {
            tokens.push(("t-laptop", Some("laptop")));
        }
        let banks = Banks::default().with(url, Some(print), &tokens);
        let report = home.run(&banks, local, &places);
        let token = if works { "t-laptop" } else { "t-claude" };
        for place in &places {
            assert_eq!(held(place), token, "{url} {report:?}");
            assert_eq!(entry(place).file.text(), theirs.to_str());
        }
        assert_eq!(report.changed.len(), 1, "{url} {report:?}");
        let files = std::fs::read_dir(theirs.parent().unwrap()).unwrap();
        let copies = files
            .flatten()
            .filter(|file| {
                file.file_name()
                    .to_string_lossy()
                    .contains(".bak-pseudolife-")
            })
            .count();
        assert_eq!(copies, usize::from(!works), "{url} {report:?}");
    }
}

#[test]
fn this_computers_bank_gives_an_app_its_present_token() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-former");
    let place = home.claude(OWN, &file);
    let banks = Banks::default().with(OWN, Some(PRINT), &[("t-claude", Some("claude-code"))]);
    let report = home.run(&banks, own(), std::slice::from_ref(&place));
    assert_eq!(
        report.changed,
        [
            "Claude Code: it has the present login of this computer's bank at http://127.0.0.1:8765. Restart it"
        ]
    );
    assert_eq!(held(&place), "t-claude");
    let inside = entry(&place).file.clone();
    // A later change of the token reaches the same file.
    let later = Local::Own(OwnBank::fixture(8765, PRINT, None, Some("t-next")));
    let banks = Banks::default().with(OWN, Some(PRINT), &[("t-next", None)]);
    let report = home.run(&banks, later, std::slice::from_ref(&place));
    assert_eq!(report.changed.len(), 1, "{report:?}");
    assert_eq!(entry(&place).file, inside);
    assert_eq!(held(&place), "t-next");
}

/// An editor put a byte order mark before the token: no header can carry it,
/// so the file is as good as an empty one and is not offered.
#[test]
fn a_token_with_a_byte_order_mark_is_replaced_without_being_offered() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "\u{feff}t-claude");
    let place = home.claude(OWN, &file);
    let banks = Banks::default().with(OWN, Some(PRINT), &[("t-claude", Some("claude-code"))]);
    let report = home.run(&banks, own(), std::slice::from_ref(&place));
    assert_eq!(report.changed.len(), 1, "{report:?}");
    assert_eq!(held(&place), "t-claude");
    assert_eq!(banks.saw(OWN), ["t-claude"]);
}

/// A restored copy of the bank, or a tunnel, at another port of this
/// computer: the same fingerprint, and not the container.
/// `localhost` can reach the container now and a tunnel to another bank the
/// next time. A login that works there moves; a new one is never put in.
#[test]
fn an_entry_for_localhost_keeps_to_the_login_it_has() {
    const NAME: &str = "http://localhost:8765";
    let theirs: &[(&str, Option<&str>)] = &[("t-claude", Some("claude-code")), ("t-own", None)];
    for (token, print, moved, saw) in [
        ("t-claude", PRINT, true, &["t-claude"][..]),
        ("t-former", PRINT, false, &["t-former"]),
        // Another bank answers: this computer's token is not for it.
        ("t-claude", "ff", false, &[]),
    ] {
        let home = Home::new();
        let file = home.earlier("claude-code.token");
        home.token(&file, token);
        let place = home.claude(NAME, &file);
        let banks = Banks::default().with(NAME, Some(print), theirs);
        let report = home.run(&banks, own(), std::slice::from_ref(&place));
        assert_eq!(banks.saw(NAME), saw, "{token} {print}");
        assert_eq!(report.changed.len(), usize::from(moved), "{report:?}");
        assert_eq!(report.left.len(), usize::from(!moved), "{report:?}");
        assert_eq!(held(&place), token);
        assert_eq!(in_its_folder(&home, &place), moved);
        // Refused later, inside the folder: named, with the command.
        if moved {
            let next = Local::Own(OwnBank::fixture(8765, PRINT, None, Some("t-next")));
            let banks = Banks::default().with(NAME, Some(PRINT), &[("t-next", None)]);
            let report = home.run(&banks, next, std::slice::from_ref(&place));
            assert_eq!(banks.saw(NAME), ["t-claude"]);
            assert!(
                report.left[0].contains("connect http://localhost:8765 --read-code"),
                "{report:?}"
            );
        }
    }
}

#[test]
fn a_bank_with_the_same_fingerprint_elsewhere_never_gets_this_computers_token() {
    for url in ["http://127.0.0.1:9999", FAR, "http://10.0.0.5:8765"] {
        let home = Home::new();
        let file = home.earlier("claude-code.token");
        home.token(&file, "t-former");
        let place = home.claude(url, &file);
        let banks = Banks::default().with(url, Some(PRINT), &[("t-claude", None), ("t-own", None)]);
        let report = home.run(&banks, own(), std::slice::from_ref(&place));
        assert_eq!(banks.saw(url), ["t-former"]);
        assert_eq!(report.left.len(), 1, "{report:?}");
        assert_eq!(entry(&place).file.text(), file.to_str());
    }
}

/// An entry with a token file and no address gets the address from outside, a
/// shell for example, and a run that does not see that shell cannot tell which
/// bank it is: nobody is asked with the token, and nothing changes.
#[test]
fn an_entry_without_an_address_is_left_alone() {
    let codex = |file: &Path, more: &str| {
        format!(
            "[mcp_servers.pseudolife-memory]\ncommand = \"pseudolife-mcp\"\n{more}[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_MCP_TOKEN_FILE = {file:?}\n"
        )
    };
    // This computer's own login, and one of a bank that this run cannot know.
    for token in ["t-claude", "t-far"] {
        let home = Home::new();
        let file = home.earlier("claude-code.token");
        home.token(&file, token);
        home.copy("claude-code.token", "t-claude", 5);
        // A login that would be taken, if this were that bank's app.
        let address = Address::parse(OWN).unwrap();
        for app in [App::ClaudeCode, App::Gemini, App::Codex] {
            let store = home.store();
            store.put(&address, app, "t-claude", Reason::Given).unwrap();
        }
        let mut places = Vec::new();
        for (app, part) in [
            (App::ClaudeCode, json::Part::Registration),
            (App::ClaudeCode, json::Part::Settings),
            (App::Gemini, json::Part::Registration),
        ] {
            let place = home.place(app, part);
            home.save(&place, json!({FILE_KEY: file}));
            places.push(place);
        }
        let read = |places: &[Place]| -> Vec<Vec<u8>> {
            let files = places.iter().map(json_path);
            files.map(|path| std::fs::read(path).unwrap()).collect()
        };
        let before = read(&places);
        let banks = Banks::default()
            .with(OWN, Some(PRINT), &[("t-claude", Some("claude-code"))])
            .with(FAR, None, &[("t-far", Some("claude-code"))]);
        let report = home.run(&banks, own(), &places);
        assert!(report.is_empty(), "{token}: {report:?}");
        assert_eq!(read(&places), before, "{token}");
        // Codex says which of the shell's variables its server gets.
        for more in [
            "env_vars = [\"PSEUDOLIFE_MCP_DAEMON_URL\"]\n",
            "env_vars = [{ name = \"PSEUDOLIFE_MCP_DAEMON_URL\" }]\n",
        ] {
            let folder = home.0.join(".codex");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("config.toml"), codex(&file, more)).unwrap();
            let place = Place::CodexRegistration(folder.clone());
            let report = home.run(&banks, own(), &[place]);
            assert!(report.is_empty(), "{token} {more}: {report:?}");
            let now = std::fs::read_to_string(folder.join("config.toml")).unwrap();
            assert_eq!(now, codex(&file, more), "{token}");
        }
        assert!(banks.seen.borrow().is_empty() && banks.looked.borrow().is_empty());
        // Without that the address is known, and its login is asked about.
        let folder = home.0.join(".codex");
        std::fs::write(folder.join("config.toml"), codex(&file, "")).unwrap();
        let mut unclear = Banks::default().with(OWN, Some(PRINT), &[(token, None)]);
        unclear.unclear = true;
        let told = home.effective(Vec::new());
        let report = home.told(&unclear, &[Place::CodexRegistration(folder)], &told);
        assert_eq!(report.later.len(), 1, "{token}: {report:?}");
        assert_eq!(unclear.saw(OWN), [token]);
    }
}

fn project(named: [Option<&str>; 3], passes_on: [bool; 3]) -> Project {
    Project {
        folder: "/work".into(),
        named: named.map(|named| named.map(str::to_owned)),
        passes_on,
    }
}

/// An entry of Codex without an address is for the default one only while
/// nothing in Codex says another: else it stays, nobody is asked with its
/// token, and one line says why.
#[test]
fn codexs_entry_without_an_address_is_for_the_default_one_while_nothing_says_another() {
    let home = Home::new();
    let file = home.earlier("codex.token");
    home.token(&file, "t-far");
    let mine = home.0.join("mine.token");
    home.token(&mine, "t-far");
    let answer = |more: Value, projects: Vec<Project>, unread: Vec<String>| {
        let mut server = json!({"command": "pseudolife-mcp", "env": {FILE_KEY: file}});
        for (key, value) in more.as_object().unwrap() {
            server[key] = value.clone();
        }
        let projects = Projects {
            found: projects,
            unread,
        };
        Ok(Told::fixture(server, projects))
    };
    let plain = || answer(json!({}), vec![], vec![]);
    let alone = |found| answer(json!({}), vec![found], vec![]);
    let no = [false; 3];
    let shell = [true, false, false];
    // What Codex says, and a part of the line of an entry that stays.
    let cases = [
        (plain(), None),
        (
            Err("Codex did not start".to_owned()),
            Some("Codex did not start"),
        ),
        (
            answer(
                json!({"env": {FILE_KEY: file, URL_KEY: FAR}}),
                vec![],
                vec![],
            ),
            Some("another configuration of Codex"),
        ),
        (
            answer(json!({"env": {FILE_KEY: "/other.token"}}), vec![], vec![]),
            Some("another configuration of Codex"),
        ),
        (
            answer(json!({"env_vars": [URL_KEY]}), vec![], vec![]),
            Some("another configuration of Codex"),
        ),
        (
            answer(json!({"env_vars": [{"name": URL_KEY}]}), vec![], vec![]),
            Some("another configuration of Codex"),
        ),
        (answer(json!({"env_vars": ["HOME"]}), vec![], vec![]), None),
        (
            alone(project([Some(FAR), None, None], no)),
            Some("the project /work names https://bank.example.com:8765,"),
        ),
        // Not even with a token file of the project's own.
        (
            alone(project([Some(FAR), Some("/own.token"), None], no)),
            Some("the project /work names https://bank.example.com:8765,"),
        ),
        (
            alone(project([Some("bank"), None, None], no)),
            Some("the project /work names an address of its own"),
        ),
        (
            alone(project([None, None, None], shell)),
            Some("the project /work takes the address from the shell"),
        ),
        // What it names wins over the shell.
        (alone(project([Some(OWN), None, None], shell)), None),
        (alone(project([None, Some("/own.token"), None], no)), None),
        (
            answer(json!({}), vec![], vec!["Codex did not say it".to_owned()]),
            Some("Codex did not say it"),
        ),
    ];
    for (told, stays) in cases {
        for (file, moves) in [(&file, true), (&mine, false)] {
            let told = match &told {
                // The answer goes with the file that the entry names.
                Ok(_) if !moves && stays.is_none_or(|why| why.starts_with("another")) => continue,
                Ok(told) if !moves => Ok(told.with_file(file)),
                other => other.clone(),
            };
            let place = home.codex(None, file);
            let before = std::fs::read(home.0.join(".codex/config.toml")).unwrap();
            let mut banks = Banks::default().with(OWN, Some(PRINT), &[("t-far", None)]);
            banks.unclear = true;
            let report = home.told(&banks, std::slice::from_ref(&place), &told);
            match stays {
                None => {
                    assert_eq!(report.later.len(), 1, "{report:?}");
                    assert_eq!(banks.saw(OWN), ["t-far"]);
                }
                Some(why) => {
                    assert!(
                        banks.seen.borrow().is_empty() && banks.looked.borrow().is_empty(),
                        "{why}"
                    );
                    let [line] = &report.left[..] else {
                        panic!("{why}: {report:?}")
                    };
                    assert!(line.starts_with("Codex: ") && line.contains(why), "{line}");
                    assert_eq!(report.lines().count(), 1, "{report:?}");
                }
            }
            let now = std::fs::read(home.0.join(".codex/config.toml")).unwrap();
            assert_eq!(now, before);
        }
    }
}

/// Codex is asked again right before the login is stored: what it says then
/// counts.
#[test]
fn what_codex_says_right_before_the_change_counts() {
    let home = Home::new();
    let file = home.earlier("codex.token");
    home.token(&file, "t-codex");
    let place = home.codex(None, &file);
    let before = home.effective(vec![]);
    let project = |named| home.effective(vec![project(named, [false; 3])]);
    let env = json!({FILE_KEY: file, URL_KEY: FAR});
    let layer = Told::fixture(json!({"command": "x", "env": env}), Projects::default());
    let banks = Banks::default().with(OWN, Some(PRINT), &[("t-codex", Some("codex"))]);
    for (now, why) in [
        (project([Some(FAR), None, None]), "the project /work names"),
        (
            project([Some(FAR), Some("/own"), None]),
            "the project /work names",
        ),
        (Ok(layer), "another configuration of Codex"),
        (Err("Codex stopped".to_owned()), "Codex stopped"),
    ] {
        let asked = std::cell::Cell::new(0);
        let says = |_: &Path, _| -> Asked {
            asked.set(asked.get() + 1);
            let told = if asked.get() == 1 { &before } else { &now };
            Box::pin(std::future::ready(told.clone()))
        };
        let folders = Folders {
            codex_says: &says,
            ..home.folders(&banks, own())
        };
        let report = reported(&folders, std::slice::from_ref(&place));
        assert_eq!(asked.get(), 2);
        assert!(report.left[0].contains(why), "{report:?}");
        assert!(!home.store().folder(&Address::parse(OWN).unwrap()).exists());
    }
}

/// Codex's entry names its bank, and another configuration of Codex sets
/// another one: the token file can be that one's, so nobody is asked.
#[test]
fn codexs_entry_is_not_asked_about_while_another_configuration_wins() {
    let home = Home::new();
    let (file, mine) = (home.earlier("codex.token"), home.0.join("mine.token"));
    for (file, lines) in [(&file, 1), (&mine, 0)] {
        home.token(file, "t-far");
        let place = home.codex(Some(FAR), file);
        let env = json!({URL_KEY: "https://other.example.com", FILE_KEY: file});
        let server = json!({"command": "pseudolife-mcp", "env": env});
        let told = Ok(Told::fixture(server, Projects::default()));
        let banks = Banks::default().with(FAR, None, &[("t-far", None)]);
        let report = home.told(&banks, std::slice::from_ref(&place), &told);
        assert_eq!((report.left.len(), report.lines().count()), (lines, lines));
        assert!(banks.seen.borrow().is_empty() && banks.looked.borrow().is_empty());
        // Codex gives no answer: another configuration can set an address too.
        let report = home.told(&banks, &[place], &Err("no Codex".to_owned()));
        assert_eq!((report.left.len(), report.lines().count()), (lines, lines));
        let said = "Codex: its settings were not changed: no Codex";
        assert!(report.left.iter().all(|line| line == said), "{report:?}");
        assert!(banks.seen.borrow().is_empty() && banks.looked.borrow().is_empty());
    }
}

/// Codex's entry takes the token from the shell. The line says that, and not
/// that another configuration does it.
#[test]
fn codexs_entry_that_takes_our_token_from_the_shell_stays_and_the_line_says_so() {
    let home = Home::new();
    let file = home.earlier("codex.token");
    home.token(&file, "t-far");
    let place = home.codex(Some(FAR), &file);
    let config = home.0.join(".codex/config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    for (list, stays) in [
        (format!("[\"HOME\", {TOKEN_KEY:?}]"), true),
        (format!("[{{ name = {TOKEN_KEY:?} }}]"), true),
        // Named in the entry itself, so the shell's does not count.
        (format!("[{URL_KEY:?}, \"HOME\"]"), false),
    ] {
        let more = format!("command = \"pseudolife-mcp\"\nenv_vars = {list}\n");
        let text = text.replacen("command = \"pseudolife-mcp\"\n", &more, 1);
        std::fs::write(&config, &text).unwrap();
        let mut banks = Banks::default().with(FAR, None, &[("t-far", None)]);
        banks.unclear = true;
        let told = home.effective(vec![]);
        let report = home.told(&banks, std::slice::from_ref(&place), &told);
        if stays {
            assert_eq!(
                report.left,
                [format!(
                    "Codex: its entry takes {TOKEN_KEY} from the shell that Codex starts in, so nothing was changed. Nothing to do if Codex reaches your bank"
                )]
            );
            assert!(banks.seen.borrow().is_empty() && banks.looked.borrow().is_empty());
        } else {
            assert_eq!(report.later.len(), 1, "{report:?}");
        }
        assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
    }
}

/// The task of Windows for the daemon at `url`, with this token file.
fn task(url: &str, file: Option<&Path>) -> Task {
    Task {
        time: Some("03:07".into()),
        url: Some(url.into()),
        file: file.map(|file| file.display().to_string()),
        ..Task::default()
    }
}

/// A file in a folder of its own below `folder`, both removed at the end:
/// every account of a hosted Windows machine can write in the checkout itself.
struct Near(PathBuf);
impl Drop for Near {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}
fn tempfile_in(folder: &Path) -> Near {
    let own = format!("near-{}", uuid::Uuid::new_v4());
    Near(folder.join(own).join("a.token"))
}

/// What the look at the task says, and the command in it.
fn looked(folders: &Folders<'_, Banks>, task: &Task) -> Option<String> {
    match block(folders.task(task)) {
        Outcome::Quiet => None,
        Outcome::Left(line) => Some(line),
        _ => panic!("the task is never changed"),
    }
}

/// Only a task whose bank refuses its login gets a line, with the command that
/// makes it new.
#[test]
fn the_scheduled_task_gets_a_line_only_when_its_bank_refuses_its_login() {
    let home = Home::new();
    let file = home.earlier("mine.token");
    home.token(&file, "t-old");
    let scheduled = || task(FAR, Some(&file));
    let accepts = |token| Banks::default().with(FAR, None, &[(token, None)]);
    let said = |banks: &Banks, task: &Task| looked(&home.folders(banks, own()), task);
    let refused = accepts("t-new");
    let line = said(&refused, &scheduled()).unwrap();
    assert_eq!(
        line,
        format!(
            "The scheduled update: it has no login that the bank at {FAR} accepts, so it installs nothing. Its task was not changed. This makes the task new, and what you changed in it is lost; run it in a new PowerShell window: {}",
            task_again(FAR, "<private token file>", Some("03:07"))
        )
    );
    assert_eq!(refused.saw(FAR), ["t-old"]);
    // The same for a token that is no file, and it is not shown.
    let literal = Task {
        token: Some("t-old".into()),
        ..task(FAR, None)
    };
    assert_eq!(said(&refused, &literal), Some(line));
    // A login that works, and a bank that does not say or asks for none.
    let mut unclear = accepts("t-new");
    unclear.unclear = true;
    let open = Banks::default().with(FAR, None, &[]);
    for banks in [accepts("t-old"), unclear, open, Banks::default()] {
        assert_eq!(said(&banks, &scheduled()), None);
        assert_eq!(banks.looked.borrow().len(), 1);
    }
    // Nobody is asked for one that runs no more, has no login or no address.
    let banks = accepts("t-new");
    for task in [
        Task {
            ended: true,
            ..scheduled()
        },
        task(FAR, None),
        task("bank", Some(&file)),
        Task::default(),
    ] {
        assert_eq!(said(&banks, &task), None);
    }
    // Nor on a computer without a bank, or where Docker does not say: the run
    // needs no login there.
    for local in [Local::None, Local::Unknown] {
        assert_eq!(looked(&home.folders(&banks, local), &scheduled()), None);
    }
    assert!(banks.seen.borrow().is_empty() && banks.looked.borrow().is_empty());
    assert!(!home.store().folder(&Address::parse(FAR).unwrap()).exists());
}

/// A path that is not full starts in another folder for the run than for this
/// look, so no file is opened for it. The file is there in both.
#[test]
fn a_token_file_without_its_full_path_names_no_file() {
    let home = Home::new();
    let here = std::env::current_dir().unwrap();
    let near = tempfile_in(&here);
    home.token(&near.0, "t-another");
    let name = near.0.strip_prefix(&here).unwrap();
    let banks = Banks::default().with(FAR, None, &[("t-new", None)]);
    let folders = home.folders(&banks, own());
    for (file, opened) in [
        (near.0.clone(), true),
        (name.into(), false),
        (Path::new(".").join(name), false),
    ] {
        banks.seen.borrow_mut().clear();
        folders.asked.borrow_mut().clear();
        let line = looked(&folders, &task(FAR, Some(&file)));
        assert_eq!(line.is_some(), opened, "{}", file.display());
        let sent: &[&str] = if opened { &["t-another"] } else { &[] };
        assert_eq!(banks.saw(FAR), sent, "{}", file.display());
    }
}

/// No bank sees a token that is known to be another one's.
#[test]
fn the_scheduled_tasks_login_goes_to_its_own_bank_alone() {
    let home = Home::new();
    let banks = Banks::default().with(FAR, None, &[("t-new", None)]);
    let folders = home.folders(&banks, own());
    // This computer's own token.
    let file = home.earlier("mine.token");
    home.token(&file, "t-own");
    assert_eq!(looked(&folders, &task(FAR, Some(&file))), None);
    // One in the folder of another address: the run does not send it either.
    let there = Address::parse("https://other.example.com").unwrap();
    let store = home.store();
    let file = store.put(&there, App::Update, "t-there", Reason::Given);
    let line = looked(&folders, &task(FAR, Some(&file.unwrap()))).unwrap();
    assert!(line.contains("'<private token file>'"), "{line}");
    assert!(banks.seen.borrow().is_empty());
}

/// The command names a login that the bank accepts, when there is one.
#[test]
fn the_command_for_the_scheduled_task_names_a_login_that_works() {
    let home = Home::new();
    let earlier = home.earlier("claude-code.token");
    home.token(&earlier, "t-old");
    let store = home.store();
    let far = Address::parse(FAR).unwrap();
    // That app's login has moved since, and it was paired again.
    let moved = store.put(&far, App::ClaudeCode, "t-new", Reason::Given);
    let moved = moved.unwrap();
    let banks = Banks::default().with(FAR, None, &[("t-new", None)]).with(
        OWN,
        Some(PRINT),
        &[("t-own", None)],
    );
    let folders = home.folders(&banks, own());
    let line = looked(&folders, &task(FAR, Some(&earlier))).unwrap();
    let command = |url, file: &Path| task_again(url, file.to_str().unwrap(), Some("03:07"));
    assert!(line.ends_with(&command(FAR, &moved)), "{line}");
    // The bank ended that one as well, so the command does not name it.
    let ended = Banks::default().with(FAR, None, &[("t-other", None)]);
    let line = looked(&home.folders(&ended, own()), &task(FAR, Some(&earlier)));
    assert!(line.unwrap().contains("'<private token file>'"));
    assert_eq!(ended.saw(FAR), ["t-new", "t-old"]);
    // This computer's bank has a token for it, which gets a file.
    let line = looked(&folders, &task(OWN, Some(&earlier))).unwrap();
    let file = store.find(&Address::parse(OWN).unwrap(), App::Update);
    let file = file.unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "t-own");
    assert!(line.ends_with(&command(OWN, &file)), "{line}");
    let stored = || std::fs::read_dir(file.parent().unwrap()).unwrap().count();
    let before = stored();
    // The next look says the same, and stores nothing more.
    assert_eq!(looked(&folders, &task(OWN, Some(&earlier))), Some(line));
    assert_eq!(stored(), before);
    // Its earlier file stays as it was.
    assert_eq!(std::fs::read_to_string(&earlier).unwrap(), "t-old");
}

/// A project that Codex trusts names another address and no token file, so it
/// works with the entry's. That login stays where it is while it works; one
/// that does not is named with the way out.
#[test]
fn codexs_login_stays_while_a_trusted_project_works_with_it() {
    let home = Home::new();
    let file = home.earlier("codex.token");
    home.token(&file, "t-far");
    let place = home.codex(Some(FAR), &file);
    let there = |named| home.effective(vec![project(named, [false; 3])]);
    let folder = home.store().folder(&Address::parse(FAR).unwrap());
    let banks = Banks::default().with(FAR, None, &[("t-far", Some("codex"))]);
    let told = there([Some(OWN), None, None]);
    let report = home.told(&banks, std::slice::from_ref(&place), &told);
    assert!(report.is_empty() && !folder.exists(), "{report:?}");
    // Nobody can say whether one does.
    let mut unread = home.effective(vec![]);
    if let Ok(told) = &mut unread {
        *told = told.with_unread("Codex did not say it");
    }
    let report = home.told(&banks, std::slice::from_ref(&place), &unread);
    assert!(
        report.left[0].contains("stays where it is, because Codex did not say it"),
        "{report:?}"
    );
    assert!(!folder.exists());
    // The bank ended it, and a copy of an earlier one works.
    home.token(&file, "t-ended");
    home.copy("codex.token", "t-far", 5);
    let report = home.told(&banks, std::slice::from_ref(&place), &told);
    let [line] = &report.left[..] else {
        panic!("{report:?}")
    };
    for part in [
        "the project /work, connected to http://127.0.0.1:8765,",
        ".codex/config.toml",
        FILE_KEY,
        "run the update again",
    ] {
        assert!(line.contains(part), "{part}: {line}");
    }
    assert!(!folder.exists());
    // One with a token file of its own, or at the same bank, needs nothing.
    for named in [
        [Some(OWN), Some("/own.token"), None],
        [Some("https://BANK.example.com:8765/"), None, None],
        [None, Some("/own.token"), None],
    ] {
        let home = Home::new();
        home.token(&home.earlier("codex.token"), "t-far");
        let place = home.codex(Some(FAR), &home.earlier("codex.token"));
        let told = home.effective(vec![project(named, [false; 3])]);
        home.told(&banks, &[place], &told);
        assert!(home.store().folder(&Address::parse(FAR).unwrap()).exists());
    }
}

/// The entry names a token file for another address, and the folder of its own
/// bank holds a login for the app: it was paired again.
#[test]
fn an_entry_with_a_file_for_another_address_gets_the_login_of_its_own_bank() {
    for (name, back) in [("claude-code", true), ("laptop", false)] {
        let home = Home::new();
        let put = |url: &str, token: &str| {
            let address = Address::parse(url).unwrap();
            let store = home.store();
            store
                .put(&address, App::ClaudeCode, token, Reason::Given)
                .unwrap()
        };
        let place = home.claude(FAR, &put(OWN, "t-claude"));
        let new = put(FAR, "t-new");
        let banks = Banks::default().with(FAR, None, &[("t-new", Some(name))]);
        let report = home.run(&banks, own(), std::slice::from_ref(&place));
        assert_eq!(
            entry(&place).file.text() == new.to_str(),
            back,
            "{report:?}"
        );
        assert_eq!(report.left.is_empty(), back, "{report:?}");
        assert_eq!(banks.saw(FAR), ["t-new"]);
    }
}

#[test]
fn a_login_of_its_own_bank_waits_until_the_bank_answers() {
    let home = Home::new();
    let put = |url: &str, token: &str| {
        let address = Address::parse(url).unwrap();
        let store = home.store();
        store
            .put(&address, App::ClaudeCode, token, Reason::Given)
            .unwrap()
    };
    let own_file = put(OWN, "t-claude");
    let place = home.claude(FAR, &own_file);
    let new = put(FAR, "t-new");
    let mut unclear = Banks::default().with(FAR, None, &[("t-new", Some("claude-code"))]);
    unclear.unclear = true;
    for silent in [Banks::default(), unclear] {
        let report = home.run(&silent, own(), std::slice::from_ref(&place));
        assert_eq!(report.later.len(), 1, "{report:?}");
        assert!(report.later[0].ends_with("The next update tries again"));
        assert!(report.left.is_empty() && report.changed.is_empty());
        assert_eq!(entry(&place).file.text(), own_file.to_str());
    }
    let banks = Banks::default().with(FAR, None, &[("t-new", Some("claude-code"))]);
    let report = home.run(&banks, own(), std::slice::from_ref(&place));
    assert_eq!(report.changed.len(), 1, "{report:?}");
    assert_eq!(entry(&place).file.text(), new.to_str());
}

#[test]
fn a_line_names_an_address_that_the_commands_take() {
    for app in [App::Antigravity, App::ClaudeCode, App::Update] {
        let line = pair_again(app, "https://b\u{fc}cher.example");
        assert!(line.contains("https://xn--bcher-kva.example:443"), "{line}");
        assert!(line.is_ascii(), "{line}");
        // One that they take already stays as the entry has it.
        let line = pair_again(app, "https://bank.example.com");
        assert!(line.contains("https://bank.example.com"), "{line}");
        assert!(!line.contains(":443"), "{line}");
    }
}

#[test]
fn a_file_for_another_address_is_never_tried() {
    let home = Home::new();
    let far = Address::parse(FAR).unwrap();
    let file = home
        .store()
        .put(&far, App::ClaudeCode, "t-far", Reason::Given)
        .unwrap();
    let place = home.claude(OWN, &file);
    let banks = Banks::default().with(OWN, Some(PRINT), &[("t-claude", None)]);
    let report = home.run(&banks, own(), std::slice::from_ref(&place));
    assert!(banks.seen.borrow().is_empty());
    assert_eq!(
        report.left,
        [
            "Claude Code: its login is for https://bank.example.com:8765, and it is connected to http://127.0.0.1:8765, so nothing is sent. On the bank's computer run `pseudolife-mcp invite <name>`, then here: pseudolife-mcp connect http://127.0.0.1:8765 --read-code --client claude-code"
        ]
    );
}

#[test]
fn a_users_own_file_stays_and_is_named_only_when_it_is_refused() {
    let home = Home::new();
    let file = home.0.join("secrets/bank.token");
    home.token(&file, "t-mine");
    let place = home.claude(FAR, &file);
    let banks = Banks::default().with(FAR, None, &[("t-mine", None)]);
    assert!(
        home.run(&banks, own(), std::slice::from_ref(&place))
            .is_empty()
    );
    let banks = Banks::default().with(FAR, None, &[("t-new", None)]);
    let report = home.run(&banks, own(), std::slice::from_ref(&place));
    assert_eq!(report.left.len(), 1);
    assert!(
        report.left[0].contains(file.to_str().unwrap()) && report.left[0].contains("your own"),
        "{report:?}"
    );
    assert_eq!(entry(&place).file.text(), file.to_str());
}

#[test]
fn a_bank_that_does_not_answer_changes_nothing_until_the_next_run() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-far");
    let place = home.claude(FAR, &file);
    let report = home.run(&Banks::default(), own(), std::slice::from_ref(&place));
    assert_eq!(report.later.len(), 1, "{report:?}");
    assert!(!home.earlier("banks").exists());
    assert_eq!(entry(&place).file.text(), file.to_str());
}

#[test]
fn an_entry_that_cannot_move_is_left_and_named_once() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-far");
    let banks = || Banks::default().with(FAR, None, &[("t-far", None)]);
    let place = home.place(App::ClaudeCode, json::Part::Registration);
    for (env, part) in [
        (json!({URL_KEY: "${BANK}", FILE_KEY: file}), "a variable"),
        (
            json!({URL_KEY: FAR, FILE_KEY: "$HOME/x.token"}),
            "a variable",
        ),
        (json!({URL_KEY: FAR, FILE_KEY: "x.token"}), "full path"),
        (json!({URL_KEY: 7, FILE_KEY: file}), "not text"),
        (
            json!({URL_KEY: "bank", FILE_KEY: file}),
            "not one of a bank",
        ),
        (
            json!({URL_KEY: FAR, TOKEN_KEY: "t-far"}),
            "written in its own settings",
        ),
        (json!(["x"]), "cannot read"),
    ] {
        home.save(&place, env.clone());
        let before = entry(&place);
        let banks = banks();
        let report = home.run(&banks, own(), &[place.clone(), place.clone()]);
        assert_eq!(report.lines().count(), 1, "{env} {report:?}");
        assert!(report.left[0].contains(part), "{env} {report:?}");
        assert!(!report.left[0].contains("t-far"));
        assert!(banks.seen.borrow().is_empty(), "{env}");
        assert_eq!(entry(&place), before);
    }
    // Nothing to move, and nothing to say.
    for env in [json!({}), json!({URL_KEY: FAR}), json!({FILE_KEY: ""})] {
        home.save(&place, env);
        assert!(
            home.run(&banks(), own(), std::slice::from_ref(&place))
                .is_empty()
        );
    }
    // A bank that asks for no token accepts anything, so nothing is proved.
    home.save(&place, json!({URL_KEY: FAR, FILE_KEY: file}));
    let open = Banks::default().with(FAR, None, &[]);
    let report = home.run(&open, own(), &[place]);
    assert!(report.left[0].contains("asks for no token"), "{report:?}");
    assert!(open.seen.borrow().is_empty());
}

/// A project's `.mcp.json` can come from anybody: what it names is neither
/// asked nor sent, and nothing is concluded from it.
#[test]
fn an_entry_that_comes_with_a_repository_causes_no_request() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-claude");
    let shared = home.place(App::ClaudeCode, json::Part::Shared("/work".into()));
    home.save(&shared, json!({URL_KEY: FAR, FILE_KEY: file}));
    let before = entry(&shared);
    let banks = Banks::default().with(FAR, None, &[("t-claude", Some("laptop"))]);
    let report = home.run(&banks, own(), std::slice::from_ref(&shared));
    assert_eq!(report.lines().count(), 1, "{report:?}");
    assert!(
        report.left[0].starts_with("Claude Code (project /work): ")
            && report.left[0].contains("never changed"),
        "{report:?}"
    );
    assert!(banks.looked.borrow().is_empty() && banks.seen.borrow().is_empty());
    assert_eq!(entry(&shared), before);

    // Another app's kept copy has a name that may be this entry's.
    let dead = home.earlier("gemini.token");
    home.token(&dead, "t-dead");
    home.copy("gemini.token", "t-kept", 5);
    let gemini = home.place(App::Gemini, json::Part::Registration);
    home.save(&gemini, json!({URL_KEY: FAR, FILE_KEY: dead}));
    let banks = Banks::default().with(
        FAR,
        None,
        &[("t-kept", Some("laptop")), ("t-claude", Some("laptop"))],
    );
    let report = home.run(&banks, own(), &[shared, gemini.clone()]);
    assert_eq!(report.changed, [""; 0]);
    assert_eq!(held(&gemini), "t-dead");
    assert_eq!(banks.saw(FAR), ["t-dead", "t-kept"]);
}

#[test]
fn without_dockers_answer_no_kept_copy_is_tried() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-dead");
    home.copy("claude-code.token", "t-kept", 5);
    let place = home.claude(FAR, &file);
    let banks = Banks::default().with(FAR, None, &[("t-kept", Some("laptop"))]);
    let report = home.run(&banks, Local::Unknown, &[place]);
    assert_eq!(banks.saw(FAR), ["t-dead"]);
    assert!(report.left[0].contains("Start Docker"), "{report:?}");
}

// -- stopped after every single write -----------------------------------------

/// The home the child of the kill table works on.
const KILL_HOME: &str = "PSEUDOLIFE_UNIT_TEST_KILL_HOME";

/// A place of every app that has a file of its own.
fn kill_places(home: &Home) -> Vec<Place> {
    let mut antigravity = home.place(App::Antigravity, json::Part::Registration);
    if let Place::Json(place) = &mut antigravity {
        place.path = home.0.join(".gemini/config/mcp_config.json");
    }
    vec![
        home.place(App::ClaudeCode, json::Part::Registration),
        home.place(App::ClaudeCode, json::Part::Settings),
        home.place(App::ClaudeDesktop, json::Part::Registration),
        home.place(App::Gemini, json::Part::Registration),
        antigravity,
        Place::CodexConnection(home.0.join(".codex")),
    ]
}

fn kill_banks() -> Banks {
    Banks::default()
        .with(
            OWN,
            Some(PRINT),
            &[
                ("t-claude", Some("claude-code")),
                ("t-own", Some("default")),
            ],
        )
        .with(
            FAR,
            Some("ff"),
            &[
                ("t-far-desktop", Some("claude-desktop")),
                ("t-far-antigravity", Some("antigravity")),
                ("t-far-codex", Some("laptop")),
            ],
        )
}

/// The home before the update. Claude Code (this bank, both places) and
/// Claude Desktop, Codex (a far bank) work; Gemini has a former token of this
/// bank; Antigravity lost its login for the far bank, and a copy was kept.
fn kill_home(home: &Home) {
    std::fs::create_dir_all(home.0.join(".gemini/config")).unwrap();
    let places = kill_places(home);
    for (index, (name, token, url)) in [
        ("claude-code.token", "t-claude", OWN),
        ("claude-code.token", "t-claude", OWN),
        ("claude-desktop.token", "t-far-desktop", FAR),
        ("gemini.token", "t-former", OWN),
        ("antigravity-local.1.token", "t-own", FAR),
    ]
    .into_iter()
    .enumerate()
    {
        let file = home.earlier(name);
        home.token(&file, token);
        home.save(&places[index], json!({URL_KEY: url, FILE_KEY: file}));
    }
    home.copy("antigravity-local.1.token", "t-far-antigravity", 5);
    let copy = home.0.join(".codex/pseudolife/token");
    home.token(&copy, "t-far-codex");
    crate::board::state::atomic_create(
        &home.0.join(".codex/pseudolife/connection.json"),
        &crate::setup::codex::connection_bytes(FAR, copy.to_str().unwrap()),
    )
    .unwrap();
}

/// Not a test of its own: one run in a process that the table below stops.
#[test]
fn a_run_that_the_kill_table_stops() {
    let Some(home) = std::env::var_os(KILL_HOME) else {
        return;
    };
    let home = std::mem::ManuallyDrop::new(Home(home.into()));
    let banks = kill_banks();
    let report = home.run(&banks, own(), &kill_places(&home));
    // What the banks saw, for the parent.
    let seen: Vec<_> = banks.seen.borrow().clone();
    let line = json!({"seen": seen, "lines": report.lines().collect::<Vec<_>>()});
    std::fs::write(home.0.join("report.json"), line.to_string()).unwrap();
}

/// One run in a process of its own, with every home folder inside `home`.
fn run_apart(home: &Home, stop: Option<u32>) -> i32 {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            "cli::entries::folders::tests::a_run_that_the_kill_table_stops",
        ])
        .env(KILL_HOME, &home.0)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    for name in [
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "XDG_DATA_HOME",
        "XDG_CONFIG_HOME",
    ] {
        child.env(name, &home.0);
    }
    child.env_remove(crate::fault::STOP_AT);
    if let Some(stop) = stop {
        child.env(crate::fault::STOP_AT, stop.to_string());
    }
    child.status().unwrap().code().unwrap()
}

/// Whether a session with this address and file reaches its bank.
fn works(banks: &Banks, url: &str, file: &str) -> bool {
    bank_store::open(url, Path::new(file))
        .ok()
        .flatten()
        .is_some_and(|pair| block(banks.accepts(&pair)) == Answer::Accepted)
}

/// One row of the table: a run that ends after its write number `stop`, and
/// the two after it. False when there is no such write any more.
fn stopped_at(stop: u32) -> bool {
    // Which of the places work before the update, by the order above.
    const WORKED: [bool; 6] = [true, true, true, false, false, true];
    let home = Home::new();
    kill_home(&home);
    let places = kill_places(&home);
    let banks = kill_banks();
    let before: Vec<Pair> = places.iter().map(|p| entry(p).pair().unwrap()).collect();
    for (pair, worked) in before.iter().zip(WORKED) {
        assert_eq!(works(&banks, &pair.url, &pair.file), worked, "{pair:?}");
    }
    let code = run_apart(&home, Some(stop));
    if code == 0 {
        return false;
    }
    assert_eq!(code, crate::fault::STOPPED, "stop {stop}");
    for (index, place) in places.iter().enumerate() {
        let now = entry(place).pair().unwrap();
        // An open session keeps the pair it started with; a new one takes
        // what the entry says now.
        if WORKED[index] {
            assert!(
                works(&banks, &before[index].url, &before[index].file)
                    && works(&banks, &now.url, &now.file),
                "stop {stop}, {place:?}: {now:?}"
            );
        }
        assert_eq!(now.url, before[index].url, "stop {stop}, {place:?}");
    }
    // The next run finishes, for the two that did not work as well.
    assert_eq!(run_apart(&home, None), 0, "stop {stop}");
    for place in &places {
        let now = entry(place).pair().unwrap();
        assert!(works(&banks, &now.url, &now.file), "stop {stop}, {now:?}");
        assert!(in_its_folder(&home, place), "stop {stop}, {now:?}");
        // No marker of the stopped run asks anybody to compare files.
        if let Place::Json(place) = place
            && place.app == App::Antigravity
        {
            let left = crate::runtime::registrations::check_antigravity_recovery(&place.path);
            assert_eq!(left, Ok(()), "stop {stop}");
        }
    }
    let report: Value =
        serde_json::from_slice(&std::fs::read(home.0.join("report.json")).unwrap()).unwrap();
    for seen in report["seen"].as_array().unwrap() {
        let (url, token) = (seen[0].as_str().unwrap(), seen[1].as_str().unwrap());
        assert_eq!(
            url == FAR,
            token.starts_with("t-far"),
            "stop {stop}: {seen}"
        );
    }
    // And the one after that has nothing left to do.
    assert_eq!(run_apart(&home, None), 0);
    let report: Value =
        serde_json::from_slice(&std::fs::read(home.0.join("report.json")).unwrap()).unwrap();
    assert_eq!(report["lines"], json!([]), "stop {stop}");
    true
}

/// Every second row of the table, from `first`; the two halves are tests of
/// their own, because all rows took 55 s on a busy Windows machine (27 December
/// 2026) and a test has 120 s.
fn every_second_stop(first: u32) {
    // Each row starts three processes in a home of its own.
    const AT_ONCE: usize = 8;
    let mut writes = (first..).step_by(2);
    let mut stops = 0;
    loop {
        let rows: Vec<bool> = std::thread::scope(|scope| {
            let rows: Vec<_> = writes
                .by_ref()
                .take(AT_ONCE)
                .map(|stop| scope.spawn(move || stopped_at(stop)))
                .collect();
            rows.into_iter().map(|row| row.join().unwrap()).collect()
        });
        stops += rows.iter().filter(|stopped| **stopped).count();
        if rows.contains(&false) {
            break;
        }
    }
    // Each app's token file, its folder's name and its entry.
    assert!(stops > 20, "only {stops} writes were stopped");
}

#[test]
fn a_run_that_is_stopped_after_any_write_leaves_every_app_working() {
    every_second_stop(1);
}

#[test]
fn a_run_that_is_stopped_after_any_other_write_leaves_every_app_working() {
    every_second_stop(2);
}

// -- the scheduled update, stopped after every write ---------------------------

/// The kill table for the unit, with a user manager that runs what it loaded
/// last. (Task Scheduler takes a whole task in one call.)
#[cfg(target_os = "linux")]
mod schedule {
    use super::*;
    use crate::cli::update::schedules;
    use std::process::{Command, Stdio};

    const STEP: &str = "PSEUDOLIFE_UNIT_TEST_SCHEDULE_STEP";
    const UNIT: &str = "pseudolife-update.service";

    /// Not a test of its own: a step in a process that the table stops.
    #[test]
    fn a_step_that_the_schedules_table_stops() {
        let (Some(home), Ok(step)) = (std::env::var_os(KILL_HOME), std::env::var(STEP)) else {
            return;
        };
        let home = std::mem::ManuallyDrop::new(Home(home.into()));
        if step == "write" {
            let file = home.earlier("unattended-update.token");
            home.token(&file, "t-own");
            let file = file.to_str().unwrap();
            schedules::retoken(&schedules::NAMES, "03:07", OWN, file, &|| Ok(())).unwrap();
            return;
        }
        let banks = kill_banks();
        let report = home.run(&banks, own(), &[Place::Schedule]);
        assert!(
            report.left.is_empty() && report.later.is_empty(),
            "{report:?}"
        );
    }

    fn step(home: &Home, step: &str, stop: Option<u32>) -> i32 {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "cli::entries::folders::tests::schedule::a_step_that_the_schedules_table_stops",
            ])
            .env(KILL_HOME, &home.0)
            .env(STEP, step)
            .env("PSEUDOLIFE_SHIM_LAUNCHER", std::env::current_exe().unwrap())
            .env("PSEUDOLIFE_SHIM_RUNTIMES", home.0.join("runtimes"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", home.0.join("bin").display()),
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for name in ["HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME"] {
            child.env(name, &home.0);
        }
        child.env_remove(crate::fault::STOP_AT);
        if let Some(stop) = stop {
            child.env(crate::fault::STOP_AT, stop.to_string());
        }
        child.status().unwrap().code().unwrap()
    }

    /// `systemctl --user`, as far as the client asks it.
    fn manager(home: &Home) {
        let bin = home.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(home.0.join("loaded")).unwrap();
        let text = r#"#!/bin/sh
units="$HOME/systemd/user" loaded="$HOME/loaded"
case " $* " in
*" daemon-reload "*) cp "$units"/pseudolife-* "$loaded"/ ;;
*" show "*)
    for unit; do :; done
    if cmp -s "$units/$unit" "$loaded/$unit"; then stale=no; else stale=yes; fi
    printf 'NeedDaemonReload=%s\nFragmentPath=%s\nDropInPaths=\n' "$stale" "$units/$unit" ;;
esac
exit 0
"#;
        // A shell writes it, so no descriptor of this process names the file
        // when it runs.
        let written = Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"",
                "sh",
            ])
            .arg(bin.join("systemctl"))
            .arg(text)
            .status()
            .unwrap();
        assert!(written.success());
    }

    /// The token file that a run of this unit reads.
    fn token_file(unit: &Path) -> PathBuf {
        let unit = std::fs::read_to_string(unit).unwrap();
        let line = unit
            .lines()
            .find_map(|line| line.strip_prefix("Environment=\"PSEUDOLIFE_MCP_TOKEN_FILE="));
        line.unwrap().trim_end_matches('"').into()
    }

    #[test]
    fn a_schedule_works_whenever_its_move_is_stopped() {
        let mut stops = 0;
        for stop in 1.. {
            let home = Home::new();
            manager(&home);
            assert_eq!(step(&home, "write", None), 0);
            let (disk, loaded) = (
                home.0.join("systemd/user").join(UNIT),
                home.0.join("loaded").join(UNIT),
            );
            let earlier = home.earlier("unattended-update.token");
            assert_eq!(token_file(&loaded), earlier);
            let code = step(&home, "move", Some(stop));
            if code == 0 {
                break;
            }
            assert_eq!(code, crate::fault::STOPPED, "stop {stop}");
            stops += 1;
            // What runs tonight, and what a restarted manager would run.
            for unit in [&loaded, &disk] {
                let file = token_file(unit);
                assert!(
                    works(&kill_banks(), OWN, file.to_str().unwrap()),
                    "stop {stop}: {file:?}"
                );
            }
            assert_eq!(step(&home, "move", None), 0, "stop {stop}");
            let file = token_file(&loaded);
            assert_eq!(file, token_file(&disk), "stop {stop}");
            assert!(
                file.starts_with(home.store().folder(&Address::parse(OWN).unwrap())),
                "stop {stop}: {file:?}"
            );
            assert_eq!(std::fs::read_to_string(&earlier).unwrap(), "t-own");
        }
        // The folder's name, the token, the unit, the timer, both commands.
        assert!(stops >= 6, "only {stops} writes were stopped");
    }

    /// Somebody else changed the unit and has not loaded it: that is theirs.
    #[test]
    fn a_unit_that_another_hand_changed_is_not_loaded() {
        let home = Home::new();
        manager(&home);
        assert_eq!(step(&home, "write", None), 0);
        let (disk, loaded) = (
            home.0.join("systemd/user").join(UNIT),
            home.0.join("loaded").join(UNIT),
        );
        let before = std::fs::read(&loaded).unwrap();
        let mine = home.0.join("mine.token");
        home.token(&mine, "t-own");
        let text = std::fs::read_to_string(&disk).unwrap();
        let earlier = home.earlier("unattended-update.token");
        std::fs::write(
            &disk,
            text.replace(earlier.to_str().unwrap(), mine.to_str().unwrap()),
        )
        .unwrap();
        step(&home, "move", None);
        assert_eq!(std::fs::read(&loaded).unwrap(), before);
        assert_eq!(token_file(&disk), mine);
        // Neither is another time, after a move that was complete.
        let home = Home::new();
        manager(&home);
        assert_eq!(step(&home, "write", None), 0);
        assert_eq!(step(&home, "move", None), 0);
        let timer = "pseudolife-update.timer";
        let (disk, loaded) = (
            home.0.join("systemd/user").join(timer),
            home.0.join("loaded").join(timer),
        );
        let before = std::fs::read_to_string(&loaded).unwrap();
        let mine = before.replace("03:07", "04:08");
        assert_ne!(mine, before);
        std::fs::write(&disk, &mine).unwrap();
        step(&home, "move", None);
        assert_eq!(std::fs::read_to_string(&loaded).unwrap(), before);
        assert_eq!(std::fs::read_to_string(&disk).unwrap(), mine);
        // Nor is another address, which the token file does not belong to.
        std::fs::write(&disk, &before).unwrap();
        let (disk, loaded) = (disk.with_file_name(UNIT), loaded.with_file_name(UNIT));
        let before = std::fs::read_to_string(&loaded).unwrap();
        let mine = before.replace(OWN, FAR);
        assert_ne!(mine, before);
        std::fs::write(&disk, &mine).unwrap();
        step(&home, "move", None);
        assert_eq!(std::fs::read_to_string(&loaded).unwrap(), before);
        assert_eq!(std::fs::read_to_string(&disk).unwrap(), mine);
    }
}

/// What a Claude Code server gets whose entry has an address and no login of
/// its own: Claude Code hands it the token file of its settings.
fn borrowed(settings: &Place, server: &Place) -> Result<String, String> {
    let (hooks, own) = (entry(settings), entry(server));
    let url = own.url.text().unwrap().to_owned();
    let provider = crate::credentials::CredentialProvider::from_lookup(&url, |key| {
        (key == FILE_KEY).then(|| hooks.file.text().unwrap().into())
    })
    .unwrap();
    match provider.address_refusal() {
        Some(refusal) => Err(refusal.to_string()),
        None => Ok(held(settings)),
    }
}

/// Another entry of Claude Code has an address of its own and takes its login
/// from the settings: the settings keep the file both work with. That is a
/// state to stay in, so no run says anything about it.
#[test]
fn a_login_that_another_entry_takes_from_the_settings_stays() {
    const LOCALHOST: &str = "http://localhost:8765";
    const OPEN: &str = "https://open.example.com:8765";
    let part = |part: &str| match part {
        "registration" => json::Part::Registration,
        "project" => json::Part::Project("/work".into()),
        _ => json::Part::Shared("/work".into()),
    };
    for (what, settings, server, moves) in [
        ("one bank, two addresses here", Some(OWN), LOCALHOST, false),
        ("one bank, two names", Some(FAR), "https://bank:8765", false),
        ("a bank that asks for no token", Some(OWN), OPEN, false),
        ("settings without an address", None, FAR, false),
        ("one address", Some(OWN), OWN, true),
        (
            "one address, two spellings",
            Some(FAR),
            "HTTPS://Bank.example.com:8765/",
            true,
        ),
    ] {
        for place in ["registration", "project", "shared"] {
            let case = format!("{what}, {place}");
            // This computer's own token is never one for the far bank.
            let login = if settings == Some(OWN) {
                "t-claude"
            } else {
                "t-far"
            };
            let home = Home::new();
            let file = home.earlier("claude-code.token");
            home.token(&file, login);
            let hooks = home.place(App::ClaudeCode, json::Part::Settings);
            let mut env = json!({FILE_KEY: file});
            if let Some(url) = settings {
                env[URL_KEY] = json!(url);
            }
            home.save(&hooks, env);
            let entry_of = home.place(App::ClaudeCode, part(place));
            home.save(&entry_of, json!({URL_KEY: server}));
            let places = [entry_of, hooks];
            let works_at = |url: &str| settings.map_or(url == FAR, |at| url == at);
            let tokens = |url| if works_at(url) { login } else { "t-other" };
            let banks = || {
                Banks::default()
                    .with(OWN, Some(PRINT), &[(tokens(OWN), Some("claude-code"))])
                    .with(FAR, Some("ff"), &[(tokens(FAR), Some("claude-code"))])
                    .with(OPEN, None, &[])
            };
            let before = std::fs::read(json_path(&places[1])).unwrap();
            assert_eq!(borrowed(&places[1], &places[0]).unwrap(), login, "{case}");
            for run in 1..=2 {
                let banks = banks();
                let report = home.run(&banks, own(), &places);
                let now = borrowed(&places[1], &places[0]);
                assert_eq!(now.as_deref(), Ok(login), "{case}, run {run}: {report:?}");
                if moves {
                    assert!(in_its_folder(&home, &places[1]), "{case}, run {run}");
                    assert_eq!(report.is_empty(), run == 2, "{case}: {report:?}");
                } else {
                    assert!(report.is_empty(), "{case}, run {run}: {report:?}");
                    assert_eq!(
                        std::fs::read(json_path(&places[1])).unwrap(),
                        before,
                        "{case}"
                    );
                    // Without an address in the settings nobody is asked.
                    assert!(
                        settings.is_some() || banks.seen.borrow().is_empty(),
                        "{case}"
                    );
                }
            }
        }
    }
}

/// The settings' own bank ended that login. It still stays, because the other
/// entry can work with it, and the line names both ways out.
#[test]
fn a_dead_login_that_another_entry_takes_is_named_with_the_way_out() {
    const OPEN: &str = "https://open.example.com:8765";
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-ended");
    let hooks = home.place(App::ClaudeCode, json::Part::Settings);
    home.save(&hooks, json!({URL_KEY: OWN, FILE_KEY: file}));
    let project = home.place(App::ClaudeCode, json::Part::Project("/work".into()));
    home.save(&project, json!({URL_KEY: OPEN}));
    let banks = Banks::default()
        .with(OWN, Some(PRINT), &[("t-claude", Some("claude-code"))])
        .with(OPEN, None, &[]);
    let places = [project, hooks];
    let report = home.run(&banks, own(), &places);
    assert_eq!(borrowed(&places[1], &places[0]).as_deref(), Ok("t-ended"));
    assert_eq!(report.left.len(), 1, "{report:?}");
    for part in [
        "Claude Code: the login in its settings does not work at the bank at",
        "claude mcp remove pseudolife-memory --scope local",
        "work",
        OPEN,
        OWN,
        FILE_KEY,
    ] {
        assert!(report.left[0].contains(part), "{part}: {report:?}");
    }
    assert!(
        report.changed.is_empty() && report.later.is_empty(),
        "{report:?}"
    );
    // The way out: the entry has a token file of its own, or none is needed
    // any more. The next run then finishes by itself.
    let own_file = home.0.join("mine/open.token");
    home.token(&own_file, "t-any");
    home.save(&places[0], json!({URL_KEY: OPEN, FILE_KEY: own_file}));
    let report = home.run(&banks, own(), &places);
    assert_eq!(report.changed.len(), 1, "{report:?}");
    assert_eq!(held(&places[1]), "t-claude");
}

fn json_path(place: &Place) -> PathBuf {
    let Place::Json(place) = place else { panic!() };
    place.path.clone()
}

/// A file that could name somebody cannot be read. The settings stay, and the
/// line names the file, else nobody learns why.
#[test]
fn settings_stay_while_a_file_that_could_name_somebody_cannot_be_read() {
    let home = Home::new();
    let file = home.earlier("claude-code.token");
    home.token(&file, "t-claude");
    let hooks = home.place(App::ClaudeCode, json::Part::Settings);
    home.save(&hooks, json!({URL_KEY: OWN, FILE_KEY: file}));
    let banks = Banks::default().with(OWN, Some(PRINT), &[("t-claude", Some("claude-code"))]);
    let held_up =
        |_: &Named, _: &Named| Some(HeldUp::Unread("/a/file cannot be read (why)".into()));
    let folders = Folders {
        held_up: &held_up,
        ..home.folders(&banks, own())
    };
    let report = reported(&folders, std::slice::from_ref(&hooks));
    assert_eq!(
        report.left,
        [
            "Claude Code: the login in its settings stays where it is, because /a/file cannot be read (why)"
        ]
    );
    assert!(report.changed.is_empty(), "{report:?}");
    assert_eq!(entry(&hooks).file.text(), file.to_str());
}
