//! The entries that live in a JSON file: Claude Code's, Claude Desktop's,
//! Gemini CLI's and Google Antigravity's.
//!
//! The apps save these files themselves, some of them while they run
//! (`~/.claude.json` holds all of Claude Code's state). So a change compares
//! and exchanges the whole file: what the app saved in the meantime is never
//! lost, and the entry is only changed while it is the expected one.
use super::{
    DESKTOP_SERVER, Entry, FILE_KEY, Found, Kind, Pair, Replaced, SERVER, Setting, TOKEN_KEY,
    URL_KEY, Whole,
};
use crate::bank_store::App;
use crate::cli::connect::Refusal;
use crate::cli::connect::files::{self, Fail, Read};
use crate::cli::connect::paths;
use crate::cli::connect::pyjson::{self, Dict, J};
use crate::runtime::registrations::{self, Left, Stopped, held_open};
use std::path::{Path, PathBuf};

/// Which of an app's places it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) enum Part {
    /// The app's own registration of the server.
    Registration,
    /// The environment in Claude Code's settings.
    Settings,
    /// Claude Code's registration for one project folder.
    Project(String),
    /// An entry a project shares with everybody who works on it, in its own
    /// `.mcp.json`: read, and never changed.
    Shared(String),
}

/// One entry in one JSON file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::cli) struct Place {
    pub app: App,
    pub part: Part,
    pub path: PathBuf,
    /// The names that lead from the top of the file to the entry.
    pub way: Vec<String>,
}

fn way(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Claude Code's user registration.
pub(in crate::cli) fn claude_registration() -> Result<Place, Refusal> {
    Ok(claude_registration_in(paths::claude_config()?))
}

/// [`claude_registration`] in the file an installer names.
pub(in crate::cli) fn claude_registration_in(path: PathBuf) -> Place {
    Place {
        app: App::ClaudeCode,
        part: Part::Registration,
        path,
        way: way(&["mcpServers", SERVER]),
    }
}

/// The settings Claude Code's hooks use.
pub(in crate::cli) fn claude_settings() -> Result<Place, Refusal> {
    Ok(claude_settings_in(paths::claude_settings()?))
}

/// [`claude_settings`] in the file an installer names.
pub(in crate::cli) fn claude_settings_in(path: PathBuf) -> Place {
    Place {
        app: App::ClaudeCode,
        part: Part::Settings,
        path,
        way: way(&["env"]),
    }
}

/// The registrations of single projects in Claude Code's own file, `data`.
pub(in crate::cli) fn claude_projects(path: &Path, data: &Dict) -> Vec<Place> {
    projects_in(path, data)
        .filter(|place| place.names(data))
        .collect()
}

/// The place of our entry in every project of `data`, there or not.
fn projects_in<'a>(path: &'a Path, data: &'a Dict) -> impl Iterator<Item = Place> + 'a {
    let projects = pyjson::get(data, "projects").and_then(J::as_dict);
    projects.into_iter().flatten().map(|(folder, _)| Place {
        app: App::ClaudeCode,
        part: Part::Project(folder.clone()),
        path: path.to_path_buf(),
        way: way(&["projects", folder, "mcpServers", SERVER]),
    })
}

/// Claude Desktop's registration in each of its files, under its own name
/// and then under the name earlier releases gave it.
pub(in crate::cli) fn claude_desktop() -> Result<Vec<[Place; 2]>, Refusal> {
    let place = |path: &Path, server: &str| Place {
        app: App::ClaudeDesktop,
        part: Part::Registration,
        path: path.to_path_buf(),
        way: way(&["mcpServers", server]),
    };
    Ok(paths::desktop_configs()?
        .iter()
        .map(|path| [place(path, DESKTOP_SERVER), place(path, SERVER)])
        .collect())
}

pub(in crate::cli) fn gemini() -> Result<Place, Refusal> {
    Ok(Place {
        app: App::Gemini,
        part: Part::Registration,
        path: paths::gemini_settings()?,
        way: way(&["mcpServers", SERVER]),
    })
}

pub(in crate::cli) fn antigravity() -> Result<Place, Refusal> {
    Ok(Place {
        app: App::Antigravity,
        part: Part::Registration,
        path: paths::home()?.join(".gemini/config/mcp_config.json"),
        way: way(&["mcpServers", SERVER]),
    })
}

/// The value at `way`, null included; `None` where the way ends early.
pub(super) fn at<'a>(data: &'a Dict, way: &[String]) -> Option<&'a J> {
    let (last, parents) = way.split_last()?;
    let node = parents
        .iter()
        .try_fold(data, |node, name| pyjson::get(node, name)?.as_dict())?;
    node.iter().find(|(name, _)| name == last).map(|(_, v)| v)
}

impl Place {
    /// The name of the server or of the block, as a report shows it.
    pub(in crate::cli) fn key(&self) -> &str {
        self.way.last().map_or("", String::as_str)
    }

    /// The entry in a file that was read; `None` for a null one too.
    pub(in crate::cli) fn within<'a>(&self, data: &'a Dict) -> Option<&'a J> {
        at(data, &self.way).filter(|entry| **entry != J::Null)
    }

    /// Whether the file has the entry's name, a null value included.
    fn names(&self, data: &Dict) -> bool {
        at(data, &self.way).is_some()
    }

    /// The way to the block of variables that holds the pair.
    pub(in crate::cli) fn env_way(&self) -> Vec<String> {
        let mut way = self.way.clone();
        if self.part != Part::Settings {
            way.push("env".into());
        }
        way
    }

    /// The registrations of single projects in the same file, and those the
    /// projects share; none when it cannot be read, which [`Self::read`] says.
    pub(in crate::cli) fn projects(&self) -> Vec<Place> {
        self.projects_where(|place, data| place.names(data))
    }

    /// [`Self::projects`], those of this file as `there` says.
    pub(super) fn projects_where(&self, there: impl Fn(&Place, &Dict) -> bool) -> Vec<Place> {
        let Ok(Read::Ok(data)) = files::read_json(&self.path) else {
            return Vec::new();
        };
        let mut found: Vec<_> = projects_in(&self.path, &data)
            .filter(|place| there(place, &data))
            .collect();
        let folders = pyjson::get(&data, "projects").and_then(J::as_dict);
        for (folder, _) in folders.into_iter().flatten() {
            let path = Path::new(folder).join(".mcp.json");
            if path.is_absolute() && path.is_file() {
                found.push(Place {
                    app: App::ClaudeCode,
                    part: Part::Shared(folder.clone()),
                    path,
                    way: way(&["mcpServers", SERVER]),
                });
            }
        }
        found
    }

    pub(in crate::cli) fn read(&self) -> Found {
        match files::read_json(&self.path) {
            Err(why) => Found::Unreadable(why.to_string()),
            Ok(Read::Error(why)) => Found::Unreadable(why),
            Ok(Read::Missing) => Found::Nothing,
            Ok(Read::Ok(data)) => match self.within(&data) {
                None => Found::Nothing,
                Some(entry) => Found::Entry(self.entry(entry)),
            },
        }
    }

    /// The entry that `whole` is, read from this place.
    pub(in crate::cli) fn entry(&self, whole: &J) -> Entry {
        self.entry_on(whole, cfg!(windows))
    }

    pub(super) fn entry_on(&self, whole: &J, windows: bool) -> Entry {
        let other = Entry {
            kind: Kind::Other,
            url: Setting::Unset,
            file: Setting::Unset,
            literal: false,
            whole: Whole::Json(whole.clone()),
        };
        let Some(dict) = whole.as_dict() else {
            return other;
        };
        if self.part != Part::Settings {
            if let Some(url) = ["url", "httpUrl"]
                .iter()
                .find_map(|key| pyjson::get(dict, key))
                .filter(|_| !pyjson::has(dict, "command"))
            {
                return Entry {
                    kind: Kind::Http,
                    url: setting(Some(url)),
                    literal: has_header(dict),
                    ..other
                };
            }
            if !is_program(whole) {
                return other;
            }
        }
        let empty = Vec::new();
        let env = if self.part == Part::Settings {
            dict
        } else {
            match dict.iter().find(|(name, _)| name == "env") {
                None | Some((_, J::Null)) => &empty,
                Some((_, J::Dict(env))) => env,
                Some(_) => return other,
            }
        };
        let names = || env.iter().map(|(name, _)| name.as_str());
        let named = |key| {
            let values = env.iter().filter(|(_, value)| *value != J::Null);
            let values = values.map(|(name, value)| (name.as_str(), value));
            super::spelled(values, key, windows, |value| setting(Some(value)))
        };
        Entry {
            // It is not changed then, but who works with it still counts.
            kind: if super::other_spelling(names(), windows) {
                Kind::Other
            } else if self.part == Part::Settings {
                Kind::Settings
            } else {
                Kind::Program
            },
            url: named(URL_KEY),
            file: named(FILE_KEY),
            literal: pyjson::get(env, TOKEN_KEY).is_some_and(J::truthy),
            ..other
        }
    }

    /// Put `new` in place of `expected`, in one write of the whole file.
    pub(in crate::cli) fn replace(&self, expected: &Entry, new: &Pair) -> Result<Replaced, String> {
        self.replace_under(crate::runtime::default_layout, expected, new)
    }

    /// Clear what a stopped change of Antigravity's file left behind, where it
    /// proves that nothing was displaced. Anything else stays for the message
    /// that [`Self::replace`] gives.
    pub(super) fn finish(&self) {
        if self.app == App::Antigravity
            && registrations::check_antigravity_recovery(&self.path).is_err()
            && let Ok(_owner) =
                crate::setup::files::TransactionLock::existing_antigravity(&self.path)
        {
            let _ = registrations::clear_finished_antigravity(&self.path);
        }
    }

    /// [`Self::replace`] with the client's runtime folder as a parameter, so
    /// a test never locks the real one.
    pub(super) fn replace_under(
        &self,
        layout: impl FnOnce() -> Result<crate::runtime::Layout, String>,
        expected: &Entry,
        new: &Pair,
    ) -> Result<Replaced, String> {
        expected.changeable()?;
        self.edit_under(layout, expected, &new.edits())
    }

    /// Set the variables of `expected` that `edits` names, and take out those
    /// it gives no value, in one write of the whole file: [`Self::replace`]
    /// for a change of more than the pair. Whoever calls it has decided about
    /// a token that the entry holds itself.
    #[allow(dead_code, reason = "connect changes its entries with it next")]
    pub(in crate::cli) fn edit(
        &self,
        expected: &Entry,
        edits: &[(String, Option<String>)],
    ) -> Result<Replaced, String> {
        self.edit_under(crate::runtime::default_layout, expected, edits)
    }

    fn edit_under(
        &self,
        layout: impl FnOnce() -> Result<crate::runtime::Layout, String>,
        expected: &Entry,
        edits: &[(String, Option<String>)],
    ) -> Result<Replaced, String> {
        // Antigravity's setup step and `update`'s runtime clean-up read this
        // file under the same two locks.
        let _locks = (self.app == App::Antigravity)
            .then(|| -> Result<_, String> {
                let own =
                    crate::setup::files::TransactionLock::acquire_for(&self.path, "Antigravity")
                        .map_err(|error| error.to_string())?;
                let runtimes = crate::runtime::UpdateLock::acquire(&layout()?)?;
                // An earlier write that did not settle is a person's matter,
                // also when the entry already looks as it should.
                registrations::clear_finished_antigravity(&self.path)?;
                registrations::check_antigravity_recovery(&self.path)?;
                Ok((own, runtimes))
            })
            .transpose()?;
        self.edit_with(expected, edits, |path, before, after| {
            exchange(self.app, path, before, after)
        })
    }

    /// [`Self::replace`] with the write as a parameter, so a test can save
    /// the file at the moment that matters.
    #[cfg(test)]
    pub(super) fn replace_with(
        &self,
        expected: &Entry,
        new: &Pair,
        write: impl FnMut(&Path, &[u8], &[u8]) -> Result<PathBuf, Stopped>,
    ) -> Result<Replaced, String> {
        expected.changeable()?;
        self.edit_with(expected, &new.edits(), write)
    }

    pub(super) fn edit_with(
        &self,
        expected: &Entry,
        edits: &[(String, Option<String>)],
        mut write: impl FnMut(&Path, &[u8], &[u8]) -> Result<PathBuf, Stopped>,
    ) -> Result<Replaced, String> {
        expected.plain()?;
        // Not measured. A save by the app takes a few milliseconds, and each
        // try reads the file again, so only an app that saves without a
        // pause exhausts this.
        const TRIES: u32 = 8;
        let wanted = self.with(expected, edits);
        let mut backup = None;
        let mut refused = String::new();
        for attempt in 0..TRIES {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            let before = match registrations::read_optional(&self.path) {
                Ok(Some(before)) => before,
                Ok(None) => return Ok(Replaced::Changed),
                Err(why) if attempt == 0 => return Err(why),
                // It says that nothing was changed, which no longer holds.
                Err(_) => return Err(refused),
            };
            let Some(mut data) = parse(&before) else {
                refused = format!("{} is not a JSON object", self.path.display());
                continue;
            };
            let Some(entry) = self.within(&data).map(|entry| self.entry(entry)) else {
                return Ok(Replaced::Changed);
            };
            // The first look, or a save by the app that kept our change.
            if wanted.as_ref() == Some(&entry.whole) {
                return Ok(Replaced::Done { backup });
            }
            if entry != *expected {
                return Ok(Replaced::Changed);
            }
            let Some(Whole::Json(changed)) = wanted.clone() else {
                return Err(format!(
                    "the entry in {} has no settings to change",
                    self.path.display()
                ));
            };
            *at_mut(&mut data, &self.way).expect("the entry was found here") = changed;
            let mut after = pyjson::dumps(&J::Dict(data), false).into_bytes();
            after.push(b'\n');
            match write(&self.path, &before, &after) {
                // The next look confirms it, unless it finds no answer.
                Ok(kept) => {
                    refused = format!(
                        "the change was written to {} but could not be confirmed. The settings from before it are kept as {}",
                        self.path.display(),
                        registrations::display_path(&kept)
                    );
                    backup = Some(kept);
                }
                // The next look says whether the app saved the file, and what.
                // After an uncertain end only the message knows.
                Err(stopped)
                    if stopped.settled()
                        && registrations::read_optional(&self.path)
                            .is_ok_and(|live| live.as_ref() != Some(&before)) =>
                {
                    refused = stopped.why;
                }
                Err(stopped) => return Err(stopped.why),
            }
        }
        Err(refused)
    }

    /// `expected` with `edits` made, everything else as it is.
    fn with(&self, expected: &Entry, edits: &[(String, Option<String>)]) -> Option<Whole> {
        let Whole::Json(J::Dict(entry)) = &expected.whole else {
            return None;
        };
        let mut entry = entry.clone();
        let set = |env: &mut Dict| {
            for (name, value) in edits {
                match value {
                    Some(value) => pyjson::set(env, name, J::Str(value.clone())),
                    None => pyjson::remove(env, name),
                }
            }
        };
        match expected.kind {
            Kind::Settings => set(&mut entry),
            Kind::Program => {
                let mut env = match entry.iter().find(|(name, _)| name == "env") {
                    Some((_, J::Dict(env))) => env.clone(),
                    _ => Vec::new(),
                };
                set(&mut env);
                pyjson::set(&mut entry, "env", J::Dict(env));
            }
            Kind::Http | Kind::Other => return None,
        }
        Some(Whole::Json(J::Dict(entry)))
    }
}

/// The token an entry holds itself: as a setting, or in a bearer header.
pub(super) fn token(entry: &J) -> Option<String> {
    let entry = entry.as_dict()?;
    let env = match pyjson::get(entry, "env") {
        Some(J::Dict(env)) => env,
        _ => entry,
    };
    if let Some(token) = pyjson::get(env, TOKEN_KEY).and_then(J::as_str) {
        return Some(token.to_owned());
    }
    ["headers", "http_headers"]
        .iter()
        .filter_map(|key| pyjson::get(entry, key)?.as_dict())
        .flatten()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, header)| super::bearer(header.as_str()?))
}

fn setting(value: Option<&J>) -> Setting {
    match value {
        None => Setting::Unset,
        Some(J::Str(text)) => Setting::Text(text.clone()),
        Some(_) => Setting::Other,
    }
}

fn has_header(entry: &Dict) -> bool {
    ["headers", "http_headers"]
        .iter()
        .filter_map(|key| pyjson::get(entry, key)?.as_dict())
        .flatten()
        .any(|(name, value)| name.eq_ignore_ascii_case("authorization") && value.truthy())
}

/// Whether an entry starts a program over stdio, the only kind this client
/// is registered as.
pub(in crate::cli) fn is_program(entry: &J) -> bool {
    entry.as_dict().is_some_and(|entry| {
        pyjson::get(entry, "command").and_then(J::as_str).is_some()
            && pyjson::get(entry, "type").is_none_or(|kind| kind.as_str() == Some("stdio"))
    })
}

fn parse(bytes: &[u8]) -> Option<Dict> {
    let text = std::str::from_utf8(bytes).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    match pyjson::loads(text).ok()?? {
        J::Dict(data) => Some(data),
        _ => None,
    }
}

fn at_mut<'a>(data: &'a mut Dict, way: &[String]) -> Option<&'a mut J> {
    let (last, parents) = way.split_last()?;
    let mut node = data;
    for name in parents {
        match pyjson::get_mut(node, name)? {
            J::Dict(child) => node = child,
            _ => return None,
        }
    }
    pyjson::get_mut(node, last)
}

/// The block of variables at `way`, empty where it is missing or null. The
/// failures carry the names `connect` reports.
pub(in crate::cli) fn env_at(data: &mut Dict, way: &[String]) -> Result<Dict, Fail> {
    let (node, last) = parent_of(data, way)?;
    match node.iter().find(|(name, _)| name == last).map(|(_, v)| v) {
        None | Some(J::Null) => Ok(Vec::new()),
        Some(J::Dict(env)) => Ok(env.clone()),
        Some(_) => Err(Fail::Helper(format!(
            "{} is not a JSON object",
            way.join(".")
        ))),
    }
}

fn parent_of<'a, 'b>(
    data: &'a mut Dict,
    way: &'b [String],
) -> Result<(&'a mut Dict, &'b str), Fail> {
    let (last, parents) = way.split_last().expect("a way to the settings");
    let mut node = data;
    for name in parents {
        node = match pyjson::get_mut(node, name) {
            Some(J::Dict(child)) => child,
            Some(_) => return Err(Fail::Name("TypeError")),
            None => return Err(Fail::Name("KeyError")),
        };
    }
    Ok((node, last))
}

/// Put `env` at `way` in `data`, which was read from `path`, and save the
/// file the way `connect` and the installers' Claude Code steps do: a private
/// copy of an existing file beside it, named in `backup` as soon as it is
/// there, then the whole file in one step. What the file holds by then is
/// not compared: [`Place::replace`] does that.
pub(in crate::cli) fn save_env(
    path: &Path,
    data: &mut Dict,
    way: &[String],
    env: Dict,
    existed: bool,
    backup: &mut Option<String>,
) -> Result<(), Fail> {
    let (node, last) = parent_of(data, way)?;
    pyjson::set(node, last, J::Dict(env));
    if existed {
        *backup = Some(files::backup(path)?);
    }
    files::write_json(path, data)
}

/// Exchange `before` for `after` in a file that `app` may be saving at the
/// same moment, and return where the earlier file is kept. A file that is not
/// `before` is left as it is. A save between that comparison and the exchange
/// is replaced, and the error names the file that keeps it; Antigravity's is
/// put back. While Windows reports the file in use the exchange is tried
/// again.
pub(in crate::cli) fn exchange(
    app: App,
    path: &Path,
    before: &[u8],
    after: &[u8],
) -> Result<PathBuf, Stopped> {
    retry_while(
        |stopped| again(app, stopped),
        || match app {
            App::Antigravity => {
                // Under the setup lock, which the caller holds.
                registrations::clear_finished_antigravity(path)
                    .and_then(|()| registrations::check_antigravity_recovery(path))
                    .map_err(|why| Stopped {
                        why,
                        left: Left::Uncertain,
                    })?;
                registrations::write_antigravity(path, before, after)
            }
            _ => registrations::write_shared(path, before, after),
        },
    )
}

/// Whether a stopped write may be tried again: only a file in use is waited
/// for, and only when nothing is uncertain. Antigravity's marker turns a
/// second try after an uncertain one into the message that says what to
/// compare.
pub(super) fn again(app: App, stopped: &Stopped) -> bool {
    held_open(&stopped.why) && (stopped.settled() || app == App::Antigravity)
}

/// Run `write` again for up to two seconds while Windows refuses the
/// replacement because another process (the app, a running hook, a scanner)
/// holds the file open. Every other refusal returns at once.
pub(in crate::cli) fn retry_sharing(
    write: impl Fn() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    retry_while(|error: &String| held_open(error), write)
}

fn retry_while<E>(
    again: impl Fn(&E) -> bool,
    write: impl Fn() -> Result<PathBuf, E>,
) -> Result<PathBuf, E> {
    let mut attempts = 0;
    loop {
        match write() {
            Err(error) if attempts < 40 && again(&error) => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            other => return other,
        }
    }
}
