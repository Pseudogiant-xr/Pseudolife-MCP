//! The pairs of `connect`: after every single write, each program that reads
//! our variables still has an address and a login that belong together.
//!
//! What a program gets is a table here, written down from runs of the real
//! apps on 26 December 2026 (Claude Code 2.1.358, Codex 0.180.0, Gemini CLI
//! 0.74.1, Claude Desktop 20.3155.1, Google Antigravity 2.43.1), and not
//! `connect`'s own idea of it. The client's own code then says which login it
//! sends. Many cases share a process, and a look after each write takes the
//! place of a stop.
use super::kill_tests::{
    Bank, Kept, MACHINE, SCHEDULE_FILE, TRUSTED, VARIABLES, bank, config_toml, desktop, hash,
    in_parts,
};
use super::*;
use crate::bank_store::{App, BankStore, Reason};
use crate::setup::codex as setup;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

const OLD_ID: &str = "00112233445566aa";
const KEYS: [&str; 3] = [URL_KEY, FILE_KEY, TOKEN_KEY];
const APPS: [(&str, App); 5] = [
    ("claude-code", App::ClaudeCode),
    ("codex", App::Codex),
    ("claude-desktop", App::ClaudeDesktop),
    ("gemini", App::Gemini),
    ("antigravity", App::Antigravity),
];

/// What a place names, a letter for each: `u` the address, `f` a token file,
/// `t` a token, `d` one that no bank knows, `e` an empty name of a token file. `n` first: of the bank at
/// the typed address. `w`: Codex's entry also names all three in `env_vars`,
/// and `v`: the token file alone, as a table.
const ENTRIES: [&str; 15] = [
    "uf", "u", "t", "ut", "f", "", "uft", "uet", "nuf", "nut", "wu", "wut", "wuf", "w", "vuf",
];
/// The user's settings of Claude Code; `-` is a file without any.
const SETTINGS: [&str; 6] = ["-", "uf", "ut", "u", "f", "nuf"];
/// The Windows variables: of the user, and of the whole computer.
const VARS: [(&str, &str); 10] = [
    ("", ""),
    ("uf", ""),
    ("u", ""),
    ("f", ""),
    ("t", ""),
    ("ut", ""),
    ("", "uf"),
    ("", "f"),
    ("u", "f"),
    ("nu", "f"),
];
/// One folder that Claude Code lists. `l..` an entry of its own in Claude
/// Code's file, `s..` one in its `.mcp.json`, `r..` there with the variables
/// by name, `P..` and `L..` its two settings files, `c..` a server of the user
/// under another name, `x..` its settings for Codex, which trusts it, `gone` a
/// folder that is not there any more.
///
/// The folder is a repository for the rest: `W..` the local settings of a
/// linked worktree, `D..` those of a subfolder, `M..` its own local ones beside
/// others that name both, `m..` an `.mcp.json` beside such, `y..` settings for
/// Codex in a subfolder and `Y..` in the worktree, `z..` such that also name all
/// three in `env_vars`, `V..` an `.mcp.json` in a folder above a worktree that
/// lies elsewhere. No repository again: `H..` the folder of a session that
/// nobody attended, `B..` a folder below one with settings that name an address.
const PROJECTS: [&str; 39] = [
    "", "lt", "lf", "lu", "luf", "l", "st", "su", "ruft", "rt", "Pu", "Lt", "lud", "Luf", "ct",
    "cu", "cud", "xu", "xf", "xt", "xud", "xuf", "gone", "Wu", "Wf", "Wuf", "Du", "Df", "Mu", "mu",
    "yu", "yf", "Yu", "z", "zuf", "Vu", "Vf", "Hf", "Bf",
];
const STORED: [&str; 3] = ["nothing", "a login", "an old login"];
const TARGETS: [&str; 4] = [
    "a new address",
    "another bank",
    "a code",
    "a bank without logins",
];

#[derive(Clone, Copy, Debug)]
struct Case {
    entry: &'static str,
    settings: &'static str,
    vars: (&'static str, &'static str),
    project: &'static str,
    stored: &'static str,
    target: &'static str,
}

/// Every combination with [`ALL`] set, which takes a few minutes. Else each two
/// of the values that decide together meet in some case, and the others take
/// turns. Windows syncs each write to its disk (0.4 s for a case on 26 December
/// 2026), and what decides is the same there, so it gets a sample.
fn cases() -> Vec<Case> {
    let whole = std::env::var_os(ALL).is_some();
    let mut all = Vec::new();
    let mut turn = 0;
    let mut take = |cases: Vec<Case>| {
        if whole {
            all.extend(cases);
        } else {
            all.push(cases[turn % cases.len()]);
            turn += 1;
        }
    };
    for target in TARGETS {
        for entry in ENTRIES {
            for vars in VARS {
                let rest = ["-", "uf"].into_iter().flat_map(|settings| {
                    STORED.map(|stored| Case {
                        entry,
                        settings,
                        vars,
                        project: "",
                        stored,
                        target,
                    })
                });
                take(rest.collect());
            }
        }
        for project in &PROJECTS[1..] {
            for settings in SETTINGS {
                let mut rest = Vec::new();
                for vars in [VARS[0], VARS[1], VARS[2], VARS[7]] {
                    for entry in ["uf", "u"] {
                        for stored in ["nothing", "a login"] {
                            rest.push(Case {
                                entry,
                                settings,
                                vars,
                                project,
                                stored,
                                target,
                            });
                        }
                    }
                }
                take(rest);
            }
        }
    }
    if cfg!(windows) && !whole {
        all = all.into_iter().step_by(9).collect();
    }
    if let Ok(only) = std::env::var(ONLY) {
        all.retain(|case| format!("{case:?}").contains(&only));
    }
    all
}

struct Banks {
    old: Bank,
    third: Bank,
    moved: Bank,
    other: Bank,
    open: Bank,
}

impl Banks {
    fn start() -> Self {
        let at_old: Vec<String> = APPS
            .iter()
            .map(|(app, _)| format!("t-{app}"))
            .chain(["t-update".into(), "t-project".into()])
            .collect();
        let at_old: Vec<&str> = at_old.iter().map(String::as_str).collect();
        let at_new: Vec<String> = APPS
            .iter()
            .map(|(app, _)| format!("n-{app}"))
            .chain(["n-update".into()])
            .collect();
        let at_new: Vec<&str> = at_new.iter().map(String::as_str).collect();
        let open = bank("0f0f0f0f0f0f0f0f", &[]);
        open.shown.lock().unwrap().open = true;
        Self {
            old: bank(OLD_ID, &at_old),
            moved: bank(OLD_ID, &[at_old, at_new.clone()].concat()),
            other: bank("ffeeddccbbaa9988", &at_new),
            third: bank("1234123412341234", &["m-machine"]),
            open,
        }
    }

    fn target(&self, case: Case) -> &Bank {
        match case.target {
            "a new address" => &self.moved,
            "a bank without logins" => &self.open,
            _ => &self.other,
        }
    }
}

/// What a program does with what it gets.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Does {
    /// It sends nothing: it refuses what it was given.
    Refuses,
    Sends {
        url: String,
        token: Option<String>,
    },
}

type Env = BTreeMap<&'static str, String>;

/// The upper layer wins, value by value.
fn over(mut below: Env, above: &Value) -> Env {
    for key in KEYS {
        if let Some(text) = above[key].as_str() {
            below.insert(key, text.to_owned());
        }
    }
    below
}

/// The client's own answer.
fn does(env: &Env) -> Does {
    let url = env
        .get(URL_KEY)
        .map_or(crate::daemon_url::DEFAULT_URL, String::as_str)
        .to_owned();
    if Address::parse(&url).is_err() {
        return Does::Refuses;
    }
    let login = crate::credentials::CredentialProvider::from_lookup(&url, |key| {
        env.get(key).map(OsString::from)
    })
    .and_then(|provider| provider.snapshot());
    match login {
        Ok(login) => Does::Sends {
            url,
            token: login.token().map(str::to_owned),
        },
        Err(_) => Does::Refuses,
    }
}

fn read(path: &Path) -> Value {
    std::fs::read(path).map_or(Value::Null, |data| serde_json::from_slice(&data).unwrap())
}

/// `${NAME}` in a project's `.mcp.json`, as Claude Code fills it in.
fn filled(env: &Value, from: &Env) -> Value {
    let mut env = env.clone();
    for key in KEYS {
        let named = KEYS
            .iter()
            .find(|name| env[key] == json!(format!("${{{name}}}")))
            .and_then(|name| from.get(name));
        if let Some(text) = named {
            env[key] = json!(text);
        }
    }
    env
}

/// Every program that reads our variables, and what it does.
fn programs(home: &Path, project: &str) -> Vec<(String, Does)> {
    let mut found = Vec::new();
    let set = |layer: Value| {
        let set = layer.as_object().cloned().unwrap_or_default();
        Value::Object(set.into_iter().filter(|(_, text)| *text != "").collect())
    };
    let mut add = |name: &str, does: Does| found.push((name.to_owned(), does));
    let process = over(
        over(Env::new(), &set(read(&home.join(MACHINE)))),
        &set(read(&home.join(VARIABLES))),
    );
    add("a shell", does(&process));
    let claude = read(&home.join(".claude.json"));
    let settings = over(
        process.clone(),
        &read(&home.join(".claude/settings.json"))["env"],
    );
    let entry = &claude["mcpServers"][SERVER]["env"];
    add("claude-code", does(&over(settings.clone(), entry)));
    add("claude-code's hooks", does(&settings));
    if project.starts_with('c') {
        let custom = &claude["mcpServers"]["memory-too"]["env"];
        add(
            "claude-code's other server",
            does(&over(settings.clone(), custom)),
        );
    }
    // Where sessions start, each with the main folder of its repository.
    let folder = home.join("ws");
    let main = folder.join(".git").is_dir().then_some(&folder);
    let mut sessions = vec![(folder.clone(), main)];
    for start in [folder.join("sub"), home.join("fix"), home.join("far/fix")] {
        sessions.extend(main.map(|_| (start, main)));
    }
    sessions.push((folder.join("in"), None));
    sessions.push((home.join("alone"), None));
    sessions.retain(|(start, _)| start.is_dir());
    for (start, main) in &sessions {
        let part =
            |folder: &Path, part: &str| read(&folder.join(".claude").join(part))["env"].take();
        let mut ours = over(settings.clone(), &part(start, "settings.json"));
        ours = over(ours, &part(start, "settings.local.json"));
        if let Some(main) = main {
            ours = over(ours, &part(main, "settings.local.json"));
        }
        let place = start.strip_prefix(home).unwrap().display();
        add(&format!("claude-code's hooks in {place}"), does(&ours));
        let shared = start
            .ancestors()
            .map(|dir| read(&dir.join(".mcp.json"))["mcpServers"][SERVER]["env"].take())
            .find(Value::is_object);
        let listed = main.unwrap_or(start).to_str().unwrap();
        let own = &claude["projects"][listed]["mcpServers"][SERVER]["env"];
        let entry = match (own, shared) {
            (Value::Object(_), _) => own.clone(),
            (_, Some(shared)) => filled(&shared, &settings),
            _ => entry.clone(),
        };
        add(
            &format!("claude-code in {place}"),
            does(&over(ours, &entry)),
        );
    }
    let codex: toml::Value =
        toml::from_str(&std::fs::read_to_string(home.join(".codex/config.toml")).unwrap()).unwrap();
    let codex = serde_json::to_value(codex).unwrap()["mcp_servers"][SERVER].take();
    let with_forwards = |codex: &Value| {
        let mut forwarded = Env::new();
        for name in codex["env_vars"].as_array().into_iter().flatten() {
            for key in KEYS {
                if name.get("name").unwrap_or(name) == key
                    && let Some(text) = process.get(key)
                {
                    forwarded.insert(key, text.clone());
                }
            }
        }
        does(&over(forwarded, &codex["env"]))
    };
    add("codex", with_forwards(&codex));
    // Over the user's: what the repository's folders name, down to the session's.
    for (start, main) in &sessions {
        let mut own = codex.clone();
        let mut has_its_own = false;
        let mut folders: Vec<&Path> = start.ancestors().collect();
        let top = folders
            .iter()
            .position(|dir| dir.join(".git").exists())
            .filter(|_| main.is_some());
        folders.truncate(top.unwrap_or(0) + 1);
        for dir in folders.iter().rev() {
            let Ok(text) = std::fs::read_to_string(dir.join(".codex/config.toml")) else {
                continue;
            };
            let text: toml::Value = toml::from_str(&text).unwrap();
            let layer = serde_json::to_value(text).unwrap()["mcp_servers"][SERVER].take();
            for (key, value) in layer["env"].as_object().into_iter().flatten() {
                own["env"][key] = value.clone();
            }
            own["env_vars"] = layer["env_vars"].clone();
            has_its_own = true;
        }
        if has_its_own {
            let place = start.strip_prefix(home).unwrap().display();
            add(&format!("codex in {place}"), with_forwards(&own));
        }
    }
    let saved = setup::read_connection(&setup::connection_path(&home.join(".codex"))).unwrap();
    add("codex's hooks", codex_hooks(saved, &process));
    let entry = read(&desktop(home));
    let entry = &entry["mcpServers"][DESKTOP_SERVER]["env"];
    add("claude-desktop", does(&over(Env::new(), entry)));
    for (app, file) in [
        ("gemini", ".gemini/settings.json"),
        ("antigravity", ".gemini/config/mcp_config.json"),
    ] {
        let entry = &read(&home.join(file))["mcpServers"][SERVER]["env"];
        add(app, does(&over(process.clone(), entry)));
    }
    let schedule = read(&home.join(SCHEDULE_FILE));
    add("the scheduled update", does(&over(process, &schedule)));
    found
}

/// What the hooks do in Codex (`tests/test_codex_hook_connection.py` runs the
/// scripts themselves on the same rows): the saved connection when it holds
/// both and both can be read, else what they did before.
fn codex_hooks(saved: Option<(String, String)>, process: &Env) -> Does {
    let Some((url, file)) = saved else {
        return does(process);
    };
    let mut own = Env::from([(URL_KEY, url.clone())]);
    if file.is_empty() {
        return does(&own);
    }
    own.insert(FILE_KEY, file);
    let closed = does(&own);
    if closed != Does::Refuses {
        return closed;
    }
    let same = process.get(URL_KEY).is_none_or(|named| *named == url);
    if !same || (process.contains_key(FILE_KEY) && !process.contains_key(URL_KEY)) {
        return Does::Refuses;
    }
    own.extend(process.clone());
    does(&own)
}

// -- one case ---------------------------------------------------------------------

/// Which logins belong to which bank, the word of the run included.
#[derive(Clone)]
struct Judge {
    banks: [(String, Vec<String>, bool); 4],
    target: String,
    moved: bool,
    paired: Option<String>,
}

impl Judge {
    fn new(banks: &Banks, case: Case) -> Self {
        let target = banks.target(case);
        let of = |bank: &Bank| {
            let shown = bank.shown.lock().unwrap();
            let tokens = shown.tokens.iter().cloned().collect();
            (bank.url.clone(), tokens, shown.open)
        };
        Self {
            banks: [
                of(&banks.old),
                of(&banks.third),
                of(target),
                of(&banks.open),
            ],
            target: target.url.clone(),
            moved: case.target == "a new address",
            paired: target.shown.lock().unwrap().paired.clone(),
        }
    }

    fn accepts(&self, url: &str, token: &str) -> bool {
        let known = self.banks.iter().find(|(at, ..)| at == url);
        known.is_some_and(|(_, tokens, _)| tokens.iter().any(|known| known == token))
            || (url == self.target && self.paired.as_ref() == Some(&hash(token)))
    }

    fn works(&self, does: &Does) -> bool {
        match does {
            Does::Refuses => false,
            Does::Sends { url, token } => {
                let open = self.banks.iter().any(|(at, _, open)| at == url && *open);
                token.as_ref().map_or(open, |token| {
                    self.belongs(url, token) && (open || self.accepts(url, token))
                })
            }
        }
    }

    /// Whether the login is one for the bank at `url`.
    fn belongs(&self, url: &str, token: &str) -> bool {
        let kind = token.split('-').next().unwrap_or_default();
        self.accepts(url, token)
            || (url == self.target && (kind == "n" || kind == "d" || (kind == "t" && self.moved)))
    }

    fn sends_astray(&self, does: &Does) -> bool {
        matches!(does, Does::Sends { url, token: Some(token) } if !self.belongs(url, token))
    }
}

fn private(path: &Path, text: &str) -> String {
    let _ = std::fs::remove_file(path);
    crate::board::state::atomic_create(path, text.as_bytes()).unwrap();
    path.to_str().unwrap().to_owned()
}

fn save(path: PathBuf, data: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec_pretty(data).unwrap()).unwrap();
}

/// The variables that the letters of `what` name.
fn named(what: &str, url: &str, file: &str, token: &str) -> Value {
    let mut env = Map::new();
    for letter in what.chars() {
        let (key, text) = match letter {
            'u' => (URL_KEY, url),
            'f' => (FILE_KEY, file),
            'e' => (FILE_KEY, ""),
            't' => (TOKEN_KEY, token),
            'd' => (TOKEN_KEY, "x-dead"),
            _ => continue,
        };
        env.insert(key.to_owned(), json!(text));
    }
    Value::Object(env)
}

fn lay_out(home: &Path, case: Case, banks: &Banks) {
    let _ = std::fs::remove_dir_all(home);
    crate::board::state::private_dir(home).unwrap();
    let logins = home.join(".pseudolife-mcp");
    crate::board::state::private_dir(&logins).unwrap();
    let target = &banks.target(case).url;
    let old = &banks.old.url;
    // The login of `who` at the old bank, or at the one that is typed.
    let of = |what: &str, who: &str| {
        let new = what.starts_with('n');
        let kind = if new { "n" } else { "t" };
        let token = format!("{kind}-{who}");
        let file = private(&logins.join(format!("{kind}-{who}.token")), &token);
        named(what, if new { target } else { old }, &file, &token)
    };
    if case.stored != "nothing" {
        let store = BankStore::for_user().unwrap();
        let address = Address::parse(target).unwrap();
        for (name, app) in APPS {
            let kind = if case.stored == "a login" { "n" } else { "d" };
            store
                .put(&address, app, &format!("{kind}-{name}"), Reason::Given)
                .unwrap();
        }
    }
    let server = |env: Value| json!({"command": "pseudolife-mcp", "env": env});
    let folder = home.join("ws");
    let (kind, what) = case.project.split_at(case.project.len().min(1));
    let own = |what: &str| of(what, "project");
    let mut claude = json!({
        "mcpServers": {SERVER: server(of(case.entry, "claude-code"))},
        "projects": {folder.to_str().unwrap(): {}},
    });
    if !matches!(kind, "" | "g" | "c") {
        std::fs::create_dir_all(&folder).unwrap();
    }
    let worktree = home.join(if kind == "V" { "far/fix" } else { "fix" });
    if matches!(kind, "W" | "D" | "M" | "m" | "y" | "Y" | "z" | "V") {
        super::kill_tests::repository(&folder, &worktree);
        std::fs::create_dir_all(folder.join("sub")).unwrap();
    }
    let trust = |at: &Path, forwards: Value| {
        std::fs::create_dir_all(at.join(".codex")).unwrap();
        let text = config_toml(&own(what), &forwards);
        std::fs::write(at.join(".codex/config.toml"), text).unwrap();
        let trusted = json!({folder.to_str().unwrap(): {"trust_level": "trusted"}});
        save(home.join(".codex").join(TRUSTED), &trusted);
    };
    let local = |at: &Path, env: Value| {
        save(at.join(".claude/settings.local.json"), &json!({"env": env}));
    };
    match kind {
        "l" => {
            claude["projects"][folder.to_str().unwrap()]["mcpServers"] =
                json!({SERVER: server(own(what))});
        }
        "s" | "V" => save(
            if kind == "s" {
                &folder
            } else {
                worktree.parent().unwrap()
            }
            .join(".mcp.json"),
            &json!({"mcpServers": {SERVER: server(own(what))}}),
        ),
        "r" => {
            let by_name: Vec<String> = KEYS.iter().map(|key| format!("${{{key}}}")).collect();
            let mut env = named(what, &by_name[0], &by_name[1], &by_name[2]);
            if !what.contains('u') {
                env[URL_KEY] = json!(old);
            }
            save(
                folder.join(".mcp.json"),
                &json!({"mcpServers": {SERVER: server(env)}}),
            );
        }
        "P" => save(
            folder.join(".claude/settings.json"),
            &json!({"env": own(what)}),
        ),
        "L" => save(
            folder.join(".claude/settings.local.json"),
            &json!({"env": own(what)}),
        ),
        "c" => claude["mcpServers"]["memory-too"] = server(own(what)),
        "x" => trust(&folder, json!([])),
        "y" => trust(&folder.join("sub"), json!([])),
        "Y" => trust(&worktree, json!([])),
        "z" => trust(&folder.join("sub"), json!(KEYS)),
        "W" => local(&worktree, own(what)),
        "D" => local(&folder.join("sub"), own(what)),
        "M" => {
            local(&folder, own(what));
            save(
                folder.join(".claude/settings.json"),
                &json!({"env": own("uf")}),
            );
        }
        "m" => {
            save(
                folder.join(".mcp.json"),
                &json!({"mcpServers": {SERVER: server(own(what))}}),
            );
            save(
                folder.join(".claude/settings.json"),
                &json!({"env": own("uf")}),
            );
        }
        "H" => {
            let alone = home.join("alone");
            local(&alone, own(what));
            // Its record has one line for each step.
            let record = home.join(".claude/projects/-alone");
            std::fs::create_dir_all(&record).unwrap();
            let line = json!({"cwd": alone}).to_string();
            std::fs::write(record.join("1.jsonl"), line).unwrap();
        }
        "B" => {
            local(&folder, own("u"));
            local(&folder.join("in"), own(what));
            // Only the lower one is listed.
            claude["projects"] = json!({folder.join("in").to_str().unwrap(): {}});
        }
        _ => {}
    }
    save(home.join(".claude.json"), &claude);
    let settings = match case.settings {
        "-" => json!({}),
        what => json!({"env": of(what, "claude-code")}),
    };
    save(home.join(".claude/settings.json"), &settings);
    let env = of(case.entry, "codex");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    let forwards = match case.entry.chars().next() {
        Some('w') => json!(KEYS),
        Some('v') => json!([{"name": FILE_KEY}]),
        _ => json!([]),
    };
    std::fs::write(
        home.join(".codex/config.toml"),
        config_toml(&env, &forwards),
    )
    .unwrap();
    let connection = setup::connection_path(&home.join(".codex"));
    crate::board::state::private_dir(connection.parent().unwrap()).unwrap();
    let whole = of(
        if case.entry.starts_with('n') {
            "nuf"
        } else {
            "uf"
        },
        "codex",
    );
    crate::board::state::atomic_create(
        &connection,
        &setup::connection_bytes(
            whole[URL_KEY].as_str().unwrap(),
            whole[FILE_KEY].as_str().unwrap(),
        ),
    )
    .unwrap();
    save(
        desktop(home),
        &json!({"mcpServers": {DESKTOP_SERVER: server(of(case.entry, "claude-desktop"))}}),
    );
    for (app, file) in [
        ("gemini", ".gemini/settings.json"),
        ("antigravity", ".gemini/config/mcp_config.json"),
    ] {
        save(
            home.join(file),
            &json!({"mcpServers": {SERVER: server(of(case.entry, app))}}),
        );
    }
    let (user, machine) = case.vars;
    save(home.join(VARIABLES), &of(user, "update"));
    let file = private(&logins.join("m.token"), "m-machine");
    save(
        home.join(MACHINE),
        &named(machine, &banks.third.url, &file, "m-machine"),
    );
    // The guide tells people of a scheduled update to set its login there.
    let leans = user.contains(['f', 't']);
    save(
        home.join(SCHEDULE_FILE),
        &of(if leans { "u" } else { "uf" }, "update"),
    );
}

/// Runs `connect` here, and gives its exit code and its report.
fn once(runtime: &tokio::runtime::Runtime, home: &Path, arguments: &[&str]) -> (u8, Value) {
    let values: Vec<OsString> = arguments
        .iter()
        .chain(&["--json"])
        .map(OsString::from)
        .collect();
    let args = args::parse(&values).unwrap_or_else(|why| panic!("{why}"));
    let kept = || Rc::new(Kept(home.to_owned()));
    SAID.with(|said| *said.borrow_mut() = Some(Vec::new()));
    let ended = user_env::with_backend(kept(), || {
        schedule::with_backend(kept(), || runtime.block_on(connect(args)))
    });
    let said = SAID.with(|said| said.borrow_mut().take()).unwrap();
    match ended {
        Ok(code) => (code, serde_json::from_slice(&said).unwrap_or(Value::Null)),
        Err(why) => (EXIT_USAGE, json!({"error": why.0})),
    }
}

/// What is wrong with a case, each with its kind first.
fn wrong(runtime: &tokio::runtime::Runtime, home: &Path, case: Case, banks: &Banks) -> Vec<String> {
    let target = banks.target(case);
    {
        let mut shown = target.shown.lock().unwrap();
        shown.code = true;
        shown.paired = None;
        shown.seen.clear();
    }
    lay_out(home, case, banks);
    let project = case.project;
    let before = programs(home, project);
    let variables = (read(&home.join(VARIABLES)), read(&home.join(MACHINE)));
    let judge = Judge::new(banks, case);
    let found = Arc::new(Mutex::new(Vec::<String>::new()));
    let writes = Arc::new(Mutex::new(0_u32));
    let look = {
        let (found, writes, before) = (Arc::clone(&found), Arc::clone(&writes), before.clone());
        let (home, shown) = (home.to_owned(), Arc::clone(&target.shown));
        move || {
            let judge = Judge {
                paired: shown.lock().unwrap().paired.clone(),
                ..judge.clone()
            };
            let mut writes = writes.lock().unwrap();
            *writes += 1;
            for ((name, was), (same, now)) in before.iter().zip(programs(&home, project)) {
                assert_eq!(*name, same);
                if *was == now {
                    continue;
                }
                let kind = if judge.sends_astray(&now) {
                    "ASTRAY"
                } else if judge.works(was) && !judge.works(&now) {
                    "BROKEN"
                } else {
                    continue;
                };
                let mut found = found.lock().unwrap();
                if !found
                    .iter()
                    .any(|said| said.starts_with(&format!("{kind} {name}:")))
                {
                    found.push(format!(
                        "{kind} {name}: {was:?} -> {now:?} (write {writes})"
                    ));
                }
            }
        }
    };
    crate::fault::watch(Some(Box::new(look)));
    let mut arguments = vec![target.url.as_str(), "--yes"];
    match case.target {
        "a new address" => arguments.extend(["--leaving", &banks.old.url]),
        "a code" => arguments.extend(["--code", "ABCD-EFGH-JKMN"]),
        _ => {}
    }
    let (code, report) = once(runtime, home, &arguments);
    crate::fault::watch(None);
    let judge = Judge::new(banks, case);
    let mut found = std::mem::take(&mut *found.lock().unwrap());
    if (read(&home.join(VARIABLES)), read(&home.join(MACHINE))) != variables {
        found.push("VARIABLES changed".into());
    }
    // Nobody else changed anything, so the plan was right for every write.
    if code == EXIT_FAILED {
        found.push(format!("PLAN exit {code}: {report}"));
    }
    // What the run itself sent.
    for token in &target.shown.lock().unwrap().seen {
        if !judge.belongs(&target.url, token) {
            found.push(format!("ASTRAY connect: {token}"));
        }
    }
    // Each app is at the bank with a login that works, or is as it was and
    // the run says so.
    let after = programs(home, project);
    let text = report.to_string();
    for (app, _) in APPS {
        for (name, now) in &after {
            if name != app && *name != format!("{app}'s hooks") {
                continue;
            }
            let at_target = matches!(now, Does::Sends { url, .. } if *url == target.url);
            if at_target && judge.works(now) {
                continue;
            }
            let was = &before.iter().find(|(known, _)| known == name).unwrap().1;
            let rows = report["rows"].as_array().cloned().unwrap_or_default();
            let said = rows
                .iter()
                .any(|row| row["client"] == app && row["state"] == "manual" && row["detail"] != "")
                || report["logins"].to_string().contains(app)
                || report["error"].to_string().contains(app)
                || (code != 0 && report["command"].is_string());
            // The reason is the true one: nobody else changed anything.
            let untrue = rows.iter().any(|row| {
                let detail = row["detail"].as_str().unwrap_or_default();
                ["changed after connect", "changed while connect"]
                    .iter()
                    .any(|text| detail.contains(text))
            });
            if untrue {
                found.push(format!("REASON {name}: exit {code}: {text}"));
            }
            if now != was {
                found.push(format!(
                    "HALF {name}: {was:?} -> {now:?}, exit {code}: {text}"
                ));
            } else if !said {
                found.push(format!("SILENT {name}: {now:?}, exit {code}: {text}"));
            }
        }
    }
    // Another run finds nothing more to do.
    let plain: Vec<&str> = arguments
        .iter()
        .filter(|word| !matches!(**word, "--code" | "ABCD-EFGH-JKMN"))
        .copied()
        .collect();
    let (again, report) = once(runtime, home, &plain);
    if programs(home, project) != after {
        found.push(format!(
            "AGAIN exit {code}, then {again}: {text} THEN {report}"
        ));
    }
    found
}

const PART: &str = "PSEUDOLIFE_UNIT_TEST_PAIRS";
const ALL: &str = "PSEUDOLIFE_UNIT_TEST_PAIRS_ALL";
/// Only the cases that show this text.
const ONLY: &str = "PSEUDOLIFE_UNIT_TEST_PAIRS_ONLY";
const LOG: &str = "PSEUDOLIFE_UNIT_TEST_PAIRS_LOG";

/// Not a test of its own: a part of the cases below, in a process whose home
/// folders are all in a temporary one.
#[test]
fn a_part_of_the_pairs() {
    let Ok(part) = std::env::var(PART) else {
        return;
    };
    let (part, of) = part.split_once('/').unwrap();
    let (part, of): (usize, usize) = (part.parse().unwrap(), of.parse().unwrap());
    let home = std::env::current_dir().unwrap();
    let home = home.join("home");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let banks = Banks::start();
    let mut lines = String::new();
    for (number, case) in cases().into_iter().enumerate() {
        if number % of != part {
            continue;
        }
        for line in wrong(&runtime, &home, case, &banks) {
            lines.push_str(&format!("{number} {case:?}: {line}\n"));
        }
    }
    std::fs::write("wrong.txt", lines).unwrap();
    std::process::exit(0);
}

mod every_program_keeps_a_pair_that_works_after_every_write {
    super::in_parts!(every_program_keeps_a_pair_that_works_after_every_write:
    one two three four five six seven eight nine ten eleven twelve);
}
fn every_program_keeps_a_pair_that_works_after_every_write(part: usize, of: usize) {
    // CI runs four tests at once.
    let at_once = std::thread::available_parallelism()
        .map_or(4, usize::from)
        .div_ceil(4)
        .min(4);
    // Each write is synced, which takes no time in memory.
    let memory = Path::new("/dev/shm");
    let temp = if memory.is_dir() {
        memory.to_owned()
    } else {
        std::env::temp_dir()
    };
    let temp = setup::resolved_path(&temp).unwrap();
    let root = temp.join(format!("connect-pairs-{}", uuid::Uuid::new_v4()));
    let children: Vec<_> = (0..at_once)
        .map(|number| {
            let folder = root.join(number.to_string());
            let home = folder.join("home");
            std::fs::create_dir_all(&home).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", "cli::connect::pairs_tests::a_part_of_the_pairs"])
                .env(PART, format!("{}/{}", part + of * number, of * at_once))
                .env("HOME", &home)
                .env("USERPROFILE", &home)
                .env("APPDATA", home.join("AppData/Roaming"))
                .env("LOCALAPPDATA", home.join("AppData/Local"))
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("XDG_DATA_HOME", home.join(".local/share"))
                .env("CODEX_HOME", home.join(".codex"))
                .current_dir(&folder)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            for name in ["CLAUDE_CONFIG_DIR", URL_KEY, FILE_KEY, TOKEN_KEY] {
                child.env_remove(name);
            }
            (folder, child.spawn().unwrap())
        })
        .collect();
    let mut wrong = Vec::new();
    for (folder, child) in children {
        let output = child.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{said}");
        let text = std::fs::read_to_string(folder.join("wrong.txt")).unwrap();
        wrong.extend(text.lines().map(str::to_owned));
    }
    let _ = std::fs::remove_dir_all(&root);
    if let Some(file) = std::env::var_os(LOG) {
        let file = PathBuf::from(file).with_extension(format!("{part}.txt"));
        std::fs::write(file, wrong.join("\n")).unwrap();
    }
    assert!(
        wrong.is_empty(),
        "{} of all {} cases have something wrong:\n{}",
        wrong.len(),
        cases().len(),
        wrong[..wrong.len().min(20)].join("\n")
    );
}
