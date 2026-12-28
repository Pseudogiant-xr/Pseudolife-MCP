//! Who else reads Claude Code's own settings. Their `env` lies under what a
//! project and an entry name themselves, value by value, for the servers that
//! Claude Code starts and for its hooks (seen with Claude Code 2.1.358 on
//! 26 December 2026):
//!
//! process < user's settings < project's settings < its local settings
//!         < the local settings of the repository's main folder < entry
//!
//! The project is the folder that a session starts in, and none above it.
//!
//! An entry that `connect` writes names both an address and a token file, so
//! nothing below it counts. One that names a single half takes the rest from
//! the settings. So before the settings change, every folder that a session
//! is known to start in (`starts.rs`) is looked at: who names nothing follows
//! them as a whole, and who names only a part holds them up, and is named.
//!
//! In the same way a trusted project's `.codex/config.toml` lies over the
//! user's entry of the server in Codex (seen with Codex 0.180.0 on that day).
//! Which layers count there, Codex says itself (`codex.rs`).
use super::pyjson::{self, Dict, J};
use super::starts::Starts;
use super::{FILE_KEY, SERVER, TOKEN_KEY, URL_KEY, files, paths};
use crate::bank_address::Address;
use crate::bank_store::App;
use crate::cli::entries::folders::{HeldUp, Named, pair_again};
use crate::cli::entries::json;
use crate::daemon_url::DEFAULT_URL;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const KEYS: [&str; 3] = [URL_KEY, FILE_KEY, TOKEN_KEY];

/// The address, the token file and the token that a layer names, each `None`
/// when it does not name it at all.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Layer(Named);

impl Layer {
    pub(super) fn of(env: &Dict) -> Self {
        Self(KEYS.map(|key| match pyjson::get(env, key) {
            None | Some(J::Null) => None,
            Some(J::Str(text)) => Some(text.clone()),
            Some(other) => Some(other.py_str().unwrap_or_default()),
        }))
    }

    /// The same as the app itself has it. On Windows a variable is the same in
    /// every spelling; two that differ name one that cannot be told.
    pub(super) fn over(env: &Dict, windows: bool) -> Self {
        let spelled = |key: &str| {
            let names = env.iter().filter(|(name, value)| {
                *value != J::Null && (name == key || (windows && name.eq_ignore_ascii_case(key)))
            });
            let mut named = names.filter_map(|(_, value)| {
                let one = vec![(key.to_owned(), value.clone())];
                Self::of(&one).0.into_iter().flatten().next()
            });
            let first = named.next()?;
            let same = named.all(|other| other == first);
            Some(if same {
                first
            } else {
                "<named twice>".to_owned()
            })
        };
        Self(KEYS.map(spelled))
    }

    pub(super) fn named(named: Named) -> Self {
        Self(named)
    }

    /// The address, the token file and the token.
    pub(super) fn values(&self) -> [Option<&str>; 3] {
        self.0.each_ref().map(Option::as_deref)
    }

    /// The upper layer wins, value by value.
    pub(super) fn under(&self, above: &Self) -> Self {
        let [url, file, token] = &above.0;
        let or = |own: &Option<String>, below: usize| own.clone().or_else(|| self.0[below].clone());
        Self([or(url, 0), or(file, 1), or(token, 2)])
    }

    pub(super) fn address(&self) -> Option<Address> {
        Address::parse(self.0[0].as_deref()?).ok()
    }

    pub(super) fn has_login(&self) -> bool {
        let named = |value: &Option<String>| value.as_ref().is_some_and(|text| !text.is_empty());
        named(&self.0[1]) || named(&self.0[2])
    }

    /// The same with a login that is not known yet.
    pub(super) fn with_another_login(mut self) -> Self {
        self.0[1] = Some("<the login there>".to_owned());
        self
    }

    fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }
}

/// How an entry names one of our variables with `${NAME}`: Claude Code then
/// fills in the value of the user's settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ByName {
    #[default]
    No,
    /// As that variable itself: it has the value as if it named none.
    Itself,
    /// The same with `${NAME:-default}`: where the variable is not set, it has
    /// the default.
    OrDefault,
    /// In another place, such as a header or an address with a path.
    Elsewhere,
}

/// Where it is written, for what a person does about it.
#[derive(Clone, PartialEq, Eq)]
enum At {
    /// The user's own servers.
    User,
    /// The servers that this user has in the project of this folder.
    Local(PathBuf),
    /// The `.mcp.json` in this folder.
    Shared(PathBuf),
    /// A project's settings, or its layer in Codex.
    Project,
}

/// Something that lies over the settings, and what it names.
#[derive(Clone, PartialEq, Eq)]
struct Own {
    who: String,
    /// The name of the server, where it is one.
    server: String,
    at: At,
    named: Layer,
    by_name: [ByName; 3],
}

impl Own {
    /// Whether it still has its own connection, or all of the settings', once
    /// they are `after` and not `before`.
    fn goes_on(&self, before: &Layer, after: &Layer) -> bool {
        let spoiled = |key: usize| match self.by_name[key] {
            ByName::No => false,
            // Where the variable is not set, its name stays in that place.
            ByName::Itself => before.0[key].is_some() && after.0[key].is_none(),
            // Its default is not looked at.
            ByName::OrDefault => before.0[key].is_none() || after.0[key].is_none(),
            ByName::Elsewhere => before.0[key] != after.0[key],
        };
        if (0..3).any(spoiled) {
            return false;
        }
        let (then, now) = (before.under(&self.named), after.under(&self.named));
        let same = |key: usize| then.0[key] == now.0[key];
        let same_address = same(0) || (then.address().is_some() && then.address() == now.address());
        // A token counts only where no token file is named.
        let same_login = same(1) && (now.0[1].is_some() || same(2));
        // One that a token file hid until now is not known to work, except where
        // the settings go to its own address: without a file they name no login,
        // because the bank there asks for none.
        let goes_there = self.named.address().is_some() && self.named.address() == after.address();
        let own_token = (then.0[1].is_none() || goes_there) && now.0[1].is_none();
        if same_address && same_login {
            return true;
        }
        // All of it is its own.
        let own_login = self.named.0[1].is_some() || (self.named.0[2].is_some() && own_token);
        if self.named.0[0].is_some() && own_login {
            return true;
        }
        let follows_the_address = self.named.0[0].is_none() || goes_there;
        let a_file_counts = before.0[1].is_some() && after.0[1].is_some();
        let follows_the_login =
            self.named.0[1].is_none() && (self.named.0[2].is_none() || a_file_counts);
        follows_the_address && follows_the_login
    }

    /// What a person does so that the settings can change, the command first.
    /// `url` is the address they get.
    fn way_out(&self, url: &str) -> String {
        let of_its_own = match self.named.values() {
            [None, ..] => format!("{URL_KEY} and {FILE_KEY}"),
            _ => FILE_KEY.to_owned(),
        };
        let (folder, scope) = match &self.at {
            At::User if self.server == SERVER => return pair_again(App::ClaudeCode, url),
            At::Local(folder) if self.server == SERVER => (folder, "local"),
            At::Shared(folder) if self.server == SERVER => (folder, "project"),
            At::Project => return format!("Give its settings a {of_its_own} of their own"),
            _ => return format!("Give that entry a {of_its_own} of its own"),
        };
        format!(
            "If both are the same bank, run in {}: claude mcp remove {SERVER} --scope {scope}. Otherwise give that entry a {of_its_own} of its own",
            shown(folder)
        )
    }
}

/// A repository chooses the names in it, so whatever could change how a
/// terminal shows the text is written out.
pub(in crate::cli) fn shown(path: &Path) -> String {
    shown_text(&path.display().to_string())
}

fn shown_text(text: &str) -> String {
    let mut out = String::new();
    for letter in text.chars() {
        match letter {
            '\\' | '"' | '\'' => out.push(letter),
            _ => out.extend(letter.escape_debug()),
        }
    }
    out
}

/// Who stands in the way when Claude Code's settings go from `before` to
/// `after`, the user's own entry of our server included, which stays as it is:
/// the question of `update` and of the installers.
pub(in crate::cli) fn settings_held_up(before: &Named, after: &Named) -> Option<HeldUp> {
    // Without a place for these files there is none for the settings either.
    let own = json::claude_registration().ok()?;
    let settings = json::claude_settings().ok()?;
    held_up_in(&own.path, &settings.path, before, after)
}

/// [`settings_held_up`] where Claude Code's own file is `own`.
pub(in crate::cli) fn held_up_in(
    own: &Path,
    settings: &Path,
    before: &Named,
    after: &Named,
) -> Option<HeldUp> {
    if before == after {
        return None;
    }
    let data = match files::read_json(own) {
        Ok(files::Read::Ok(data)) => Ok(data),
        Ok(files::Read::Missing) => Ok(Vec::new()),
        Ok(files::Read::Error(why)) => Err(why),
        Err(why) => Err(why.to_string()),
    };
    match data {
        Ok(data) => Over::look(&data, settings, &Starts::default(), true)
            .held_up(&Layer(before.clone()), &Layer(after.clone())),
        Err(why) => Some(HeldUp::Unread(format!(
            "{} cannot be read ({why})",
            own.display()
        ))),
    }
}

/// Everything over the user's settings, or over Codex's entry, that names one of
/// our variables.
#[derive(Default)]
pub(super) struct Over {
    /// Whose settings they are, and what a message calls them.
    app: &'static str,
    below: &'static str,
    found: Vec<Own>,
    /// Files that cannot be read, and why.
    unread: Vec<String>,
    /// The settings files of projects that name a login.
    logins: Vec<PathBuf>,
}

/// The text of a project's file as Claude Code reads it: without one mark at
/// its start, and with what is no text replaced. Its two settings files can be
/// UTF-16 as well, the way Windows writes it; an `.mcp.json` cannot. (Claude
/// Code 2.1.358 on 28 December 2026.)
fn text_of(path: &Path, bytes: &[u8]) -> String {
    let settings = path.file_name().is_none_or(|name| name != ".mcp.json");
    let text = match bytes.strip_prefix(b"\xff\xfe") {
        Some(wide) if settings => {
            let wide = wide.chunks_exact(2);
            let wide: Vec<u16> = wide
                .map(|two| u16::from_le_bytes([two[0], two[1]]))
                .collect();
            return String::from_utf16_lossy(&wide);
        }
        _ => String::from_utf8_lossy(bytes),
    };
    text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
}

/// One JSON file, or nothing where it does not count: Claude Code goes on
/// without a file that is not there or that is not valid.
struct Files {
    read: BTreeMap<PathBuf, Option<Dict>>,
    unread: Vec<String>,
}

impl Files {
    fn dict(&mut self, path: &Path) -> Option<&Dict> {
        if !self.read.contains_key(path) {
            let found = match std::fs::read(path) {
                Ok(bytes) => match pyjson::loads(&text_of(path, &bytes)) {
                    Ok(Some(J::Dict(data))) => Some(data),
                    _ => None,
                },
                Err(error) => {
                    use std::io::ErrorKind::{NotADirectory, NotFound};
                    if path.is_file() && !matches!(error.kind(), NotFound | NotADirectory) {
                        self.unread.push(format!(
                            "{} cannot be read ({})",
                            shown(path),
                            files::os_error_name(&error)
                        ));
                    }
                    None
                }
            };
            self.read.insert(path.to_owned(), found);
        }
        self.read[path].as_ref()
    }

    fn env(&mut self, path: &Path) -> Layer {
        self.dict(path)
            .and_then(|data| pyjson::get(data, "env")?.as_dict())
            .map(|env| Layer::over(env, cfg!(windows)))
            .unwrap_or_default()
    }
}

/// The servers of a `mcpServers` block that name one of our variables; `ours`
/// is left out where the caller knows it.
fn servers(block: Option<&J>, ours: bool, at: &At) -> Vec<Own> {
    servers_on(block, ours, at, cfg!(windows))
}

fn servers_on(block: Option<&J>, ours: bool, at: &At, windows: bool) -> Vec<Own> {
    let mut found = Vec::new();
    for (name, entry) in block.and_then(J::as_dict).into_iter().flatten() {
        if !ours && name == SERVER {
            continue;
        }
        let whole = pyjson::dumps(entry, false);
        let env = entry
            .as_dict()
            .and_then(|entry| pyjson::get(entry, "env")?.as_dict());
        let mut named = env.map_or_else(Layer::default, |env| Layer::over(env, windows));
        let mut by_name = [ByName::No; 3];
        for (key, variable) in KEYS.iter().enumerate() {
            let itself = format!("${{{variable}}}");
            let times =
                whole.matches(&itself).count() + whole.matches(&format!("${{{variable}:")).count();
            let or_default = |text: &str| {
                let default = text.strip_prefix(&format!("${{{variable}:-"));
                default.is_some_and(|text| text.find('}') == Some(text.len() - 1))
            };
            let own = match named.0[key].as_deref() {
                Some(text) if text == itself => ByName::Itself,
                Some(text) if or_default(text) => ByName::OrDefault,
                _ => ByName::No,
            };
            if own != ByName::No {
                named.0[key] = None;
            }
            by_name[key] = match times {
                0 => ByName::No,
                1 if own != ByName::No => own,
                _ => ByName::Elsewhere,
            };
        }
        found.push(Own {
            who: format!("the server \"{}\"", shown_text(name)),
            server: name.clone(),
            at: at.clone(),
            named,
            by_name,
        });
    }
    found
}

impl Over {
    /// Who names nothing follows the settings as a whole.
    fn add(&mut self, own: Own) {
        let names_nothing = own.named.is_empty() && own.by_name == [ByName::No; 3];
        if !names_nothing && !self.found.contains(&own) {
            self.found.push(own);
        }
    }

    /// Look at every folder that Claude Code's own file `data` lists, at the
    /// others of the same repository, at those its records name, and at the
    /// current one. `settings` is the user's file. With `ours` the user's own
    /// entry of our server counts as well ([`Self::with`] adds it otherwise).
    pub(super) fn look(data: &Dict, settings: &Path, starts: &Starts, ours: bool) -> Self {
        let mut found = Self {
            app: "claude-code",
            below: "these settings",
            ..Self::default()
        };
        let mut disk = Files {
            read: BTreeMap::new(),
            unread: Vec::new(),
        };
        let anywhere = servers(pyjson::get(data, "mcpServers"), ours, &At::User);
        for own in &anywhere {
            found.add(own.clone());
        }
        let mut look = |start: &Path, main: Option<&Path>, own: Option<(&Path, &J)>| {
            let entries = own.map_or_else(Vec::new, |(folder, own)| {
                servers(Some(own), true, &At::Local(folder.to_owned()))
            });
            found.look_at(&mut disk, settings, start, main, &anywhere, entries);
        };
        let projects = pyjson::get(data, "projects").and_then(J::as_dict);
        for (folder, own) in projects.into_iter().flatten() {
            let folder = Path::new(folder);
            // A folder that is not there any more names nothing.
            if !folder.is_absolute() || !folder.is_dir() {
                continue;
            }
            let own = own.as_dict().and_then(|own| pyjson::get(own, "mcpServers"));
            let own = own.map(|own| (folder, own));
            let Some(repository) = starts.repository(folder) else {
                look(folder, None, own);
                continue;
            };
            for start in [folder, &repository.main]
                .into_iter()
                .chain(repository.folders.iter().map(PathBuf::as_path))
            {
                look(start, Starts::main_of(start).as_deref(), own);
            }
        }
        let here = std::env::current_dir().ok();
        let records = settings.with_file_name("projects");
        for start in here.iter().chain(starts.recorded(&records).iter()) {
            if start.is_absolute() && start.is_dir() {
                look(start, Starts::main_of(start).as_deref(), None);
            }
        }
        found.unread = disk.unread;
        found.unread.extend(starts.unread());
        found
    }

    /// What counts for a session that starts in `start`: the two settings files
    /// there, and over them the local one of `main`, the repository's main
    /// folder. `anywhere` and `own` are the servers of Claude Code's own file;
    /// those of an `.mcp.json` count in all folders below it.
    fn look_at(
        &mut self,
        disk: &mut Files,
        settings: &Path,
        start: &Path,
        main: Option<&Path>,
        anywhere: &[Own],
        own: Vec<Own>,
    ) {
        let mut settings_of = |folder: &Path, part: &str| {
            let path = folder.join(".claude").join(part);
            if path == settings || (path.is_file() && paths::same_path(&path, settings)) {
                return Layer::default();
            }
            let names = disk.env(&path);
            if names.has_login() && !self.logins.contains(&path) {
                self.logins.push(path);
            }
            names
        };
        let local = "settings.local.json";
        let above = main.map_or_else(Layer::default, |main| settings_of(main, local));
        let layer = settings_of(start, "settings.json")
            .under(&settings_of(start, local))
            .under(&above);
        let mut entries = own;
        for dir in start.ancestors() {
            if let Some(data) = disk.dict(&dir.join(".mcp.json")) {
                let at = At::Shared(dir.to_owned());
                entries.extend(servers(pyjson::get(data, "mcpServers"), true, &at));
            }
        }
        let mut one = |layer: &Layer, who: String, place: &Path| {
            let mut entries = entries.clone();
            if !layer.is_empty() {
                self.add(Own {
                    who,
                    server: String::new(),
                    at: At::Project,
                    named: layer.clone(),
                    by_name: [ByName::No; 3],
                });
                entries.extend(anywhere.iter().cloned());
            }
            for own in entries {
                let mut named = layer.under(&own.named);
                for (key, by_name) in own.by_name.iter().enumerate() {
                    // The value of the user's settings, not of the project's.
                    if matches!(by_name, ByName::Itself | ByName::OrDefault) {
                        named.0[key] = None;
                    }
                }
                self.add(Own {
                    who: format!("{} in {}", own.who, shown(place)),
                    named,
                    ..own
                });
            }
        };
        let project = shown(start);
        one(&layer, format!("the project {project}"), start);
        // In a subfolder without settings of its own only the main ones count.
        if let Some(main) = main {
            let file = main.join(".claude").join(local);
            one(&above, shown(&file), start);
        }
    }

    /// What each of these projects puts over Codex's entry.
    /// `unread` is what could not be looked at.
    pub(super) fn of_codex(projects: Vec<(String, Layer)>, unread: Vec<String>) -> Self {
        let mut found = Self {
            app: "codex",
            below: "this entry",
            unread,
            ..Self::default()
        };
        for (folder, named) in projects {
            found.add(Own {
                who: format!("the project {folder}"),
                server: String::new(),
                at: At::Project,
                named,
                by_name: [ByName::No; 3],
            });
        }
        found
    }

    /// The user's own entry of the server as it is now: it lies over the
    /// settings like every other one.
    pub(super) fn with(mut self, entry: &Dict) -> Self {
        self.add(Own {
            who: format!("the server \"{SERVER}\""),
            server: SERVER.to_owned(),
            at: At::User,
            named: Layer::over(entry, cfg!(windows)),
            by_name: [ByName::No; 3],
        });
        self
    }

    /// Why the user's settings stay `before`, when they were to be `after`.
    pub(super) fn holds(&self, before: &Layer, after: &Layer) -> Option<String> {
        if let Some(why) = self.unread.first() {
            return Some(format!("{why}. Solve that, then run connect again"));
        }
        let half = self.half(before, after)?;
        Some(format!(
            "{} names only a part of its connection itself and takes the rest from {}. Give it an address and a token file of its own, then run connect again",
            half.who, self.below
        ))
    }

    /// The first one that could not go on.
    fn half(&self, before: &Layer, after: &Layer) -> Option<&Own> {
        self.found.iter().find(|own| !own.goes_on(before, after))
    }

    /// [`Self::holds`] in the words of `update` and the installers.
    fn held_up(&self, before: &Layer, after: &Layer) -> Option<HeldUp> {
        let Some(half) = self.half(before, after) else {
            return self.unread.first().cloned().map(HeldUp::Unread);
        };
        let who = match half.named.address() {
            Some(address) => format!("{}, connected to {address},", half.who),
            None => half.who.clone(),
        };
        let url = after.0[0].as_deref().unwrap_or(DEFAULT_URL);
        let way_out = half.way_out(url);
        Some(HeldUp::By { who, way_out })
    }

    /// The settings of a project that would give their login to a server whose
    /// entry names none.
    pub(super) fn login(&self) -> Option<&Path> {
        self.logins.first().map(PathBuf::as_path)
    }

    /// What was found, to compare two looks with; it can hold a token.
    pub(super) fn seen(&self) -> Vec<(String, String)> {
        let own = self.found.iter().map(|own| {
            let text = format!("{:?} {:?}", own.named.0, own.by_name);
            (format!("{}: {}", self.app, own.who), text)
        });
        let unread = self.unread.iter().map(|why| (why.clone(), String::new()));
        own.chain(unread).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "http://10.0.0.5:8765";
    const NEW: &str = "http://10.0.0.7:8765";

    fn dict(text: &str) -> Dict {
        let text = text
            .replace("OLD", OLD)
            .replace("NEW", NEW)
            .replace("U=", &format!("\"{URL_KEY}\":"))
            .replace("F=", &format!("\"{FILE_KEY}\":"))
            .replace("T=", &format!("\"{TOKEN_KEY}\":"));
        match pyjson::loads(&text).unwrap() {
            Some(J::Dict(dict)) => dict,
            _ => panic!("{text}"),
        }
    }

    /// Which entries hold up settings that change their address and token file,
    /// and which hold up settings that name no login any more.
    #[test]
    fn an_entry_that_names_a_part_holds_the_settings_up() {
        let server = |env: &str| format!(r#"{{"command": "x", "env": {{{env}}}}}"#);
        let by_name = |key: &str| format!("\"${{{key}}}\"");
        for (entry, moves, open) in [
            (server(""), false, false),
            (server(r#""MINE": "x""#), false, false),
            (server(r#"U="OLD", F="/own""#), false, false),
            (server(r#"U="OLD""#), true, true),
            (server(r#"U="NEW""#), false, false),
            (server(r#"F="/own""#), true, true),
            // The token file of the settings counts before a token.
            (server(r#"T="own""#), false, true),
            // The token was hidden until then, and nobody knows whether it works.
            (server(r#"U="OLD", T="own""#), true, true),
            // At the new address already, with a token of its own.
            (server(r#"U="NEW", T="own""#), false, false),
            (server(&format!("F={}", by_name(FILE_KEY))), false, true),
            (
                server(&format!(r#"U="OLD", F={}"#, by_name(FILE_KEY))),
                true,
                true,
            ),
            (
                format!(r#"{{"type": "http", "url": "${{{URL_KEY}}}/mcp"}}"#),
                true,
                true,
            ),
            (
                r#"{"type": "http", "url": "OLD/mcp"}"#.to_owned(),
                false,
                false,
            ),
        ] {
            let data = dict(&format!(r#"{{"mcpServers": {{"mine": {entry}}}}}"#));
            let over = Over::look(
                &data,
                Path::new("/none/settings.json"),
                &Starts::default(),
                false,
            );
            let layer = |env: &str| Layer::of(&dict(&format!("{{{env}}}")));
            let before = layer(r#"U="OLD", F="/old""#);
            for (after, holds) in [(r#"U="NEW", F="/new""#, moves), (r#"U="NEW""#, open)] {
                let why = over.holds(&before, &layer(after));
                assert_eq!(why.is_some(), holds, "{entry} {after}: {why:?}");
                assert!(why.is_none_or(|why| why.contains("the server \"mine\"")));
            }
        }
    }

    const THERE: &str = "https://bank.example.com";

    /// Whether a server with this entry stands in the way when the settings
    /// go from `file` to a file in the folder of the bank at `OLD`, for `update`
    /// and the installers.
    #[test]
    fn who_works_with_the_settings_login_stands_in_the_way_of_an_update() {
        let there = format!("U=\"{THERE}\"");
        let whole = format!("U=\"${{{URL_KEY}:-http://x}}\", F=\"${{{FILE_KEY}:-/x}}\"");
        for (what, env, file, held) in [
            ("a server without a login", &*there, "/loose", true),
            ("no login there yet", &there, "", true),
            (
                "the same bank",
                r#"U="HTTP://10.0.0.5:8765/""#,
                "/loose",
                false,
            ),
            ("another name", r#"U="http://bank:8765""#, "/loose", true),
            (
                "a file of its own",
                &format!("{there}, F=\"/x\""),
                "/loose",
                false,
            ),
            (
                "no file on purpose",
                &format!("{there}, F=\"\""),
                "/loose",
                false,
            ),
            // The file wins over it, in the client as well.
            (
                "a token of its own",
                &format!("{there}, T=\"t\""),
                "/loose",
                true,
            ),
            (
                "the file by its name",
                &format!("{there}, F=\"${{{FILE_KEY}}}\""),
                "/loose",
                true,
            ),
            (
                "the file by its name, or a default",
                &format!("{there}, F=\"${{{FILE_KEY}:-/x}}\""),
                "/loose",
                true,
            ),
            (
                "the address by its name, or a default",
                &format!("U=\"${{{URL_KEY}:-http://x}}\""),
                "/loose",
                false,
            ),
            ("both by their names, or a default", &whole, "/loose", false),
            ("an unknown address", r#"U="${MINE}""#, "/loose", true),
            (
                "a variable whose name only begins the same",
                &format!("U=\"${{{URL_KEY}_REMOTE}}\""),
                "/loose",
                true,
            ),
            ("only a file", r#"F="/x""#, "/loose", false),
            ("no address", r#""OTHER": "1""#, "/loose", false),
            ("nothing changes", &there, "/new", false),
        ] {
            let data = dict(&format!(
                r#"{{"mcpServers": {{"{SERVER}": {{"command": "x", "env": {{{env}}}}}}}}}"#
            ));
            let home = std::env::temp_dir().join(format!("connect-pair-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&home).unwrap();
            let own = home.join("claude.json");
            std::fs::write(&own, pyjson::dumps(&J::Dict(data), false)).unwrap();
            let named = |file: &str| [Some(OLD.to_owned()), Some(file.to_owned()), None];
            let ask = |before: &Named, after: &Named| {
                held_up_in(&own, &home.join("settings.json"), before, after)
            };
            let found = ask(&named(file), &named("/new"));
            assert_eq!(found.is_some(), held, "{what}: {found:?}");
            // Settings without an address get one: a login of its own would go
            // along to that bank.
            if what == "only a file" {
                let found = ask(&[None, Some(file.to_owned()), None], &named("/new"));
                let Some(HeldUp::By { way_out, .. }) = found else {
                    panic!("{found:?}");
                };
                assert!(way_out.contains(&format!("connect {OLD} --read-code")));
            }
            std::fs::remove_dir_all(home).unwrap();
        }
        // A default is no value of the settings, whatever else changes.
        let over = |env: &str| {
            let block = dict(&format!(
                r#"{{"mine": {{"command": "x", "env": {{{env}}}}}}}"#
            ));
            Over {
                found: servers(Some(&J::Dict(block)), true, &At::User),
                ..Over::default()
            }
        };
        let layer = |env: &str| Layer::of(&dict(&format!("{{{env}}}")));
        // What it lacks is what it is to get.
        let found = over(r#"F="/x""#).held_up(&layer(""), &layer(r#"U="NEW""#));
        let Some(HeldUp::By { way_out, .. }) = found else {
            panic!("{found:?}");
        };
        let both = format!("Give that entry a {URL_KEY} and {FILE_KEY} of its own");
        assert_eq!(way_out, both);
        let over = over(&whole);
        assert!(
            over.holds(&layer(r#"U="OLD""#), &layer(r#"U="NEW""#))
                .is_some()
        );
        let (old, new) = (layer(r#"U="OLD", F="/old""#), layer(r#"U="NEW", F="/new""#));
        assert_eq!(over.holds(&old, &new), None);
    }

    /// Windows takes our variables in every spelling, so such a server works
    /// with the settings' login as well.
    #[test]
    fn a_server_with_another_spelling_of_the_address_stands_in_the_way() {
        let (url, file) = (URL_KEY.to_lowercase(), FILE_KEY.to_lowercase());
        let held = |env: &str, windows: bool| {
            let block = J::Dict(dict(&format!(
                r#"{{"mine": {{"command": "x", "env": {{{env}}}}}}}"#
            )));
            let over = Over {
                found: servers_on(Some(&block), true, &At::User, windows),
                ..Over::default()
            };
            let layer = |env: &str| Layer::of(&dict(&format!("{{{env}}}")));
            over.held_up(
                &layer(r#"U="OLD", F="/loose""#),
                &layer(r#"U="OLD", F="/new""#),
            )
        };
        let there = format!("\"{url}\": \"{THERE}\"");
        let connected = Some("the server \"mine\", connected to https://bank.example.com:443,");
        for (env, wanted) in [
            (there.clone(), connected),
            (format!("{there}, U=\"{THERE}\""), connected),
            (format!("{there}, U=\"OLD\""), Some("the server \"mine\"")),
            (format!("\"{url}\": \"OLD\""), None),
            (format!("{there}, \"{file}\": \"/its.token\""), None),
            (format!("\"{file}\": \"/its.token\", U=\"{THERE}\""), None),
            (format!("{there}, U=null"), connected),
            (format!("\"path\": \"{THERE}\""), None),
        ] {
            let found = held(&env, true).map(|found| match found {
                HeldUp::By { who, .. } => who,
                HeldUp::Unread(why) => why,
            });
            assert_eq!(found.as_deref(), wanted, "{env}");
        }
        // Elsewhere it is another variable, so the address is the settings'.
        assert_eq!(held(&there, false), None);
    }

    /// `update` and the installers look where `connect` looks, and say who it
    /// is and what to do. A repository chooses the names in it, so no character
    /// of them acts on the terminal.
    #[test]
    fn an_update_names_who_stands_in_the_way_wherever_it_is() {
        let server = |name: &str| {
            let mut data = Dict::new();
            pyjson::set(
                &mut data,
                name,
                J::Dict(dict(r#"{"command": "x", "env": {U="THERE"}}"#)),
            );
            pyjson::dumps(&J::Dict(data), false).replace("THERE", THERE)
        };
        let ours = server(SERVER);
        let strange = server("b\u{1b}[2J\u{202e}\n");
        let block = |servers: &str| format!(r#"{{"mcpServers": {servers}}}"#);
        let half = format!(r#"{{"env": {{"{URL_KEY}": "{THERE}"}}}}"#);
        let give = format!("Give that entry a {FILE_KEY} of its own");
        let connect = format!("pseudolife-mcp connect {OLD} --read-code --client claude-code");
        for (user, project, file, text, parts) in [
            (
                &*ours,
                "{}",
                "",
                "",
                ["the server \"pseudolife-memory\", connected", &*connect],
            ),
            (
                &strange,
                "{}",
                "",
                "",
                [r#""b\u{1b}[2J\u{202e}\n", connected"#, &give],
            ),
            ("{}", &*ours, "", "", ["app", "--scope local. Otherwise"]),
            (
                "{}",
                &strange,
                "",
                "",
                [r#""b\u{1b}[2J\u{202e}\n" in "#, &give],
            ),
            (
                "{}",
                "{}",
                "app/.mcp.json",
                &block(&ours),
                ["app", "--scope project"],
            ),
            // Below the listed folder, in its worktree, and where a session was.
            (
                "{}",
                "{}",
                "app/a/b/.mcp.json",
                &block(&ours),
                ["b, connected", "b: claude mcp"],
            ),
            (
                "{}",
                "{}",
                "fix/c/.mcp.json",
                &block(&strange),
                [r#"\u{202e}\n" in "#, &give],
            ),
            (
                "{}",
                "{}",
                "ran/.claude/settings.json",
                &half,
                [
                    "ran, connected to https://bank.example.com:443,",
                    "Give its settings a",
                ],
            ),
            #[cfg(unix)]
            (
                "{}",
                "{}",
                "app/x\u{1b}[2J/.mcp.json",
                &block(&ours),
                [r"app/x\u{1b}[2J, connected", r"app/x\u{1b}[2J: claude mcp"],
            ),
        ] {
            let home = std::env::temp_dir().join(format!("connect-pair-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&home).unwrap();
            let home = super::paths::strip_verbatim(std::fs::canonicalize(home).unwrap());
            let text_of =
                |path: PathBuf| pyjson::dumps(&J::Str(path.to_str().unwrap().to_owned()), false);
            super::super::kill_tests::repository(&home.join("app"), &home.join("fix"));
            let put = |file: &str, text: String| {
                let file = home.join(file);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, text).unwrap();
            };
            std::fs::create_dir_all(home.join("ran")).unwrap();
            let listed = text_of(home.join("app"));
            put(
                "claude.json",
                format!(
                    r#"{{"mcpServers": {user}, "projects": {{{listed}: {}}}}}"#,
                    block(project)
                ),
            );
            put(
                ".claude/projects/ran/1.jsonl",
                format!(r#"{{"cwd": {}}}"#, text_of(home.join("ran"))),
            );
            let own = home.join("claude.json");
            let settings = home.join(".claude/settings.json");
            let before = [Some(OLD.to_owned()), Some("/loose".to_owned()), None];
            let after = [Some(OLD.to_owned()), Some("/new".to_owned()), None];
            let ask = || held_up_in(&own, &settings, &before, &after);
            if !file.is_empty() {
                assert_eq!(ask(), None, "{file}");
                put(file, text.to_owned());
            }
            let Some(HeldUp::By { who, way_out }) = ask() else {
                panic!("{user} {project} {file}");
            };
            assert!(who.contains(parts[0]), "{}: {who}", parts[0]);
            assert!(way_out.contains(parts[1]), "{}: {way_out}", parts[1]);
            assert!(!format!("{who}{way_out}").contains(char::is_control));
            // Claude Code goes on without a project's file that is not valid;
            // its own one has to be readable.
            if !file.is_empty() {
                put(file, "{".to_owned());
                assert_eq!(ask(), None, "{file}");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let closed = std::fs::Permissions::from_mode(0o0);
                    std::fs::set_permissions(home.join(file), closed).unwrap();
                    let found = ask();
                    let why = "json cannot be read (PermissionError)";
                    assert!(
                        matches!(&found, Some(HeldUp::Unread(said)) if said.ends_with(why)),
                        "{file}: {found:?}"
                    );
                }
            }
            put("claude.json", "{".to_owned());
            let found = ask();
            assert!(
                matches!(&found, Some(HeldUp::Unread(why)) if why.contains("claude.json cannot be read")),
                "{found:?}"
            );
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    /// What counts for a session is what the folder it starts in names, and the
    /// local settings of the repository's main folder over it; `.mcp.json` counts
    /// in every folder below it.
    #[test]
    fn a_session_gets_what_its_own_folder_names() {
        let new = || {
            let root = std::env::temp_dir().join(format!("connect-pair-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(root.join("a/b")).unwrap();
            super::paths::strip_verbatim(std::fs::canonicalize(root).unwrap())
        };
        let before = Layer::of(&dict(r#"{U="OLD", F="/old"}"#));
        let after = Layer::of(&dict(r#"{U="NEW", F="/new"}"#));
        let put = |file: PathBuf, text: String| {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        let env = |text: &str| {
            let env = pyjson::dumps(&J::Dict(dict(&format!("{{{text}}}"))), false);
            format!(r#"{{"env": {env}}}"#)
        };
        let holds = |root: &Path, listed: &[&str]| {
            let folders: Vec<String> = listed
                .iter()
                .map(|folder| {
                    let folder = J::Str(root.join(folder).to_str().unwrap().to_owned());
                    format!("{}: {{}}", pyjson::dumps(&folder, false))
                })
                .collect();
            let data = dict(&format!(r#"{{"projects": {{{}}}}}"#, folders.join(", ")));
            Over::look(
                &data,
                &root.join(".claude/settings.json"),
                &Starts::default(),
                false,
            )
            .holds(&before, &after)
        };
        let (half, rest, whole) = (r#"U="OLD""#, r#"F="/own""#, r#"U="OLD", F="/own""#);
        let mcp = |env: &str| {
            format!(
                r#"{{"mcpServers": {{"shared": {{"command": "x", {}}}}}"#,
                &env[1..]
            )
        };
        // Outside a repository. The user's own settings are no project's.
        for (files, named) in [
            (vec![], None),
            (vec![(".claude/settings.json", env(half))], None),
            (vec![("a/b/.claude/settings.json", env(half))], Some("a/b")),
            (
                vec![("a/b/.claude/settings.local.json", env(rest))],
                Some("a/b"),
            ),
            (vec![("a/b/.claude/settings.json", env(whole))], None),
            (vec![("a/.claude/settings.json", env(half))], None),
            // What a folder above it names is not there for the session.
            (
                vec![
                    ("a/.claude/settings.json", env(rest)),
                    ("a/b/.claude/settings.json", env(half)),
                ],
                Some("a/b"),
            ),
            (
                vec![
                    ("a/b/.claude/settings.json", env(half)),
                    ("a/b/.claude/settings.local.json", env(rest)),
                ],
                None,
            ),
            (vec![("a/.mcp.json", mcp(&env(half)))], Some("\"shared\"")),
            (vec![("a/.mcp.json", mcp(&env(whole)))], None),
            (vec![("a/.mcp.json", "{ not json".to_owned())], None),
            (
                vec![
                    ("a/.mcp.json", mcp(&env(&format!("U=\"${{{URL_KEY}}}\"")))),
                    ("a/b/.claude/settings.json", env(whole)),
                ],
                Some("\"shared\""),
            ),
        ] {
            let root = new();
            for (file, text) in &files {
                put(root.join(file), text.clone());
            }
            let why = holds(&root, &["a/b", "a/gone"]);
            assert_eq!(why.is_some(), named.is_some(), "{files:?}: {why:?}");
            if let Some(named) = named {
                assert!(why.unwrap().replace('\\', "/").contains(named), "{files:?}");
            }
            // One that is gone names nothing, whatever lies above it.
            assert_eq!(holds(&root, &["a/gone"]), None, "{files:?}");
            std::fs::remove_dir_all(root).unwrap();
        }
        // In a repository with a worktree, listed by its main folder.
        for (files, named) in [
            (vec![], None),
            (
                vec![("app/sub/x/.claude/settings.json", env(half))],
                Some("app/sub/x"),
            ),
            (
                vec![("fix/.claude/settings.local.json", env(rest))],
                Some("fix"),
            ),
            (vec![("fix/sub/.claude/settings.json", env(whole))], None),
            // The main local settings count in the worktree, the others do not.
            (
                vec![
                    ("app/.claude/settings.local.json", env(half)),
                    ("app/.claude/settings.json", env(rest)),
                ],
                Some("app/.claude/settings.local.json"),
            ),
            (
                vec![
                    ("app/.claude/settings.local.json", env(whole)),
                    ("fix/.claude/settings.json", env(half)),
                ],
                None,
            ),
            // A server that only the settings beside it make whole.
            (
                vec![
                    ("app/.claude/settings.json", env(whole)),
                    ("app/.mcp.json", mcp(&env(half))),
                ],
                Some("\"shared\""),
            ),
        ] {
            let root = new();
            super::super::kill_tests::repository(&root.join("app"), &root.join("fix"));
            for (file, text) in &files {
                put(root.join(file), text.clone());
            }
            let why = holds(&root, &["app"]);
            assert_eq!(why.is_some(), named.is_some(), "{files:?}: {why:?}");
            if let Some(named) = named {
                assert!(why.unwrap().replace('\\', "/").contains(named), "{files:?}");
            }
            std::fs::remove_dir_all(root).unwrap();
        }
        // Git's own files lie beside the worktrees, or somewhere else. (Claude
        // Code 2.1.358 on 27 December 2026.)
        for (listed, files, named) in [
            // No local settings but its own count in such a worktree.
            (
                "proj/.bare",
                vec![
                    ("proj/.claude/settings.local.json", env(whole)),
                    ("proj/feat/.claude/settings.json", env(half)),
                ],
                Some("proj/feat"),
            ),
            (
                "proj/.bare",
                vec![
                    ("proj/.bare/.claude/settings.local.json", env(whole)),
                    ("proj/feat/.claude/settings.json", env(rest)),
                ],
                Some("proj/feat"),
            ),
            (
                "proj",
                vec![
                    ("proj/.claude/settings.local.json", env(whole)),
                    ("proj/x/.claude/settings.json", env(half)),
                ],
                None,
            ),
            (
                "work",
                vec![("work/x/.claude/settings.json", env(half))],
                Some("work/x"),
            ),
            (
                "work",
                vec![
                    ("work/.claude/settings.local.json", env(whole)),
                    ("work/x/.claude/settings.json", env(half)),
                ],
                None,
            ),
        ] {
            let root = new();
            let link = |file: &str, to: &str| put(root.join(file), format!("gitdir: {to}\n"));
            super::super::kill_tests::repository(&root.join("m"), &root.join("proj/feat"));
            std::fs::rename(root.join("m/.git"), root.join("proj/.bare")).unwrap();
            link("proj/.git", "./.bare");
            link("proj/feat/.git", "../.bare/worktrees/fix");
            link("work/.git", "../store/.git");
            put(root.join("store/.git/HEAD"), String::new());
            for (file, text) in &files {
                put(root.join(file), text.clone());
            }
            let why = holds(&root, &[listed]);
            assert_eq!(why.is_some(), named.is_some(), "{files:?}: {why:?}");
            if let Some(named) = named {
                assert!(why.unwrap().replace('\\', "/").contains(named), "{files:?}");
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    /// A project's file counts in every form of text that Claude Code reads:
    /// with a UTF-8 mark, with a byte that is no text, and its two settings
    /// files as UTF-16 the way Windows writes it. (Claude Code 2.1.358 on 28
    /// December 2026.)
    #[test]
    fn a_projects_file_counts_in_every_form_that_claude_code_reads() {
        let before = Layer::of(&dict(r#"{U="OLD", F="/old"}"#));
        let after = Layer::of(&dict(r#"{U="NEW", F="/new"}"#));
        let half = format!(r#""env": {{"{URL_KEY}": "{OLD}"}}"#);
        let settings = format!(r#"{{"note": "é", {half}}}"#);
        let mcp = format!(r#"{{"mcpServers": {{"é": {{"command": "x", {half}}}}}}}"#);
        let wide = |text: &str, bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
            text.encode_utf16().flat_map(bytes).collect()
        };
        for (file, text, only_utf8) in [
            (".claude/settings.json", &settings, false),
            (".claude/settings.local.json", &settings, false),
            (".mcp.json", &mcp, true),
        ] {
            let marked = format!("\u{feff}{text}");
            let broken = text.replace('é', "?").into_bytes();
            let broken = broken.iter().map(|byte| match byte {
                b'?' => 0xe9,
                byte => *byte,
            });
            for (form, bytes, counts) in [
                ("plain", text.clone().into_bytes(), true),
                ("a mark", marked.clone().into_bytes(), true),
                ("no text", broken.collect(), true),
                ("UTF-16", wide(&marked, u16::to_le_bytes), !only_utf8),
                ("UTF-16, turned", wide(&marked, u16::to_be_bytes), false),
                ("two marks", format!("\u{feff}{marked}").into_bytes(), false),
                ("a comment", format!("// x\n{text}").into_bytes(), false),
            ] {
                let root =
                    std::env::temp_dir().join(format!("connect-pair-{}", uuid::Uuid::new_v4()));
                let path = root.join("app").join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, bytes).unwrap();
                let listed = J::Str(root.join("app").to_str().unwrap().to_owned());
                let data = dict(&format!(
                    r#"{{"projects": {{{}: {{}}}}}}"#,
                    pyjson::dumps(&listed, false)
                ));
                let user = root.join(".claude/settings.json");
                let over = Over::look(&data, &user, &Starts::default(), false);
                let why = over.holds(&before, &after);
                assert_eq!(why.is_some(), counts, "{file}, {form}: {why:?}");
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }
}
