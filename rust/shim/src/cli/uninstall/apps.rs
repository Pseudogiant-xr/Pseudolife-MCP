//! The apps that keep their settings in JSON files (Claude Code, Claude
//! Desktop, Gemini CLI, Google Antigravity), Claude Code's plugin and hooks,
//! and the memory instructions in the files that agents read.
use super::cut::{self, At, Block, way};
use super::{Machine, Plan};
use crate::bank_store::App;
use crate::cli::connect::pyjson::{self, Dict, J};
use crate::cli::entries::json::{self, Part, Place};
use crate::cli::entries::{DESKTOP_SERVER, FILE_KEY, SERVER, TOKEN_KEY, URL_KEY};
use crate::runtime::registrations;
use std::path::{Path, PathBuf};

const PLUGIN: &str = "pseudolife-memory@pseudolife-mcp";
const MARKETPLACE: &str = "pseudolife-mcp";
/// The start of every variable that this program reads.
const VARIABLE: &str = "PSEUDOLIFE_";

/// Whose an entry is.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Whose {
    Ours,
    /// It uses our program, and the user put something of their own into it.
    Changed(String),
    /// It has our name and runs something else.
    Other(String),
}

/// Whose the entry of our server in an app's settings is: ours when it runs
/// this program, or names a bank by its address, and holds nothing but what
/// the installer, `connect` and the app's own `mcp add` write.
pub(super) fn whose(entry: &J, runs_us: impl Fn(&str) -> bool) -> Whose {
    let Some(entry) = entry.as_dict() else {
        return Whose::Other("it is not a settings block".into());
    };
    let text = |key| pyjson::get(entry, key).and_then(J::as_str);
    let known: &[&str] = match text("command") {
        Some(command) if runs_us(command) => &["type", "command", "args", "env"],
        Some(_) => return Whose::Other("it starts another program".into()),
        // The connection without our program; the app adds nothing to it.
        None if text("url").or(text("httpUrl")).is_some() => &["type", "url", "httpUrl"],
        None => return Whose::Other("it names no program".into()),
    };
    if let Some((name, _)) = entry
        .iter()
        .find(|(name, _)| !known.contains(&name.as_str()))
    {
        return Whose::Changed(format!("it has a \"{name}\" setting"));
    }
    match pyjson::get(entry, "args") {
        None => {}
        Some(J::List(args)) if args.is_empty() || args[..] == [J::Str("shim".into())] => {}
        Some(_) => return Whose::Changed("it has arguments".into()),
    }
    match pyjson::get(entry, "env") {
        None => Whose::Ours,
        Some(J::Dict(env)) => match env.iter().find(|(name, _)| !name.starts_with(VARIABLE)) {
            None => Whose::Ours,
            Some((name, _)) => Whose::Changed(format!("it sets the variable {name}")),
        },
        Some(_) => Whose::Changed("its \"env\" is not a settings block".into()),
    }
}

/// Reads `path`, lets `cut` take our part out, and saves the file while
/// nobody else has saved it. Nothing to take out leaves the file alone.
pub(super) fn rewrite(
    app: App,
    path: &Path,
    cut: impl Fn(&str) -> Result<Option<String>, String>,
) -> Result<(), String> {
    rewrite_bytes(app, path, |bytes| {
        let text = std::str::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_owned())?;
        Ok(cut(text)?.map(String::into_bytes))
    })
}

fn rewrite_bytes(
    app: App,
    path: &Path,
    cut: impl Fn(&[u8]) -> Result<Option<Vec<u8>>, String>,
) -> Result<(), String> {
    // An app that is running saves its settings now and then. Each try reads
    // the file again, so only one that saves without a pause exhausts these.
    const TRIES: u32 = 8;
    let named = |why: String| format!("{}: {why}", path.display());
    let mut refused = String::new();
    for attempt in 0..TRIES {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let Some(before) = registrations::read_optional(path).map_err(named)? else {
            return Ok(());
        };
        let Some(after) = cut(&before).map_err(named)? else {
            return Ok(());
        };
        match json::exchange(app, path, &before, &after) {
            Ok(kept) => {
                crate::fault::point();
                discard(&kept, &before);
                return Ok(());
            }
            Err(stopped) if stopped.settled() => refused = stopped.why,
            Err(stopped) => return Err(named(stopped.why)),
        }
    }
    Err(named(refused))
}

/// The exchange keeps the earlier file in a folder of its own. It differs
/// from the new one by our entry alone, which the cut has proved, so the
/// copy says nothing that the plan did not say.
fn discard(kept: &Path, before: &[u8]) {
    let same = registrations::read_optional(kept).is_ok_and(|held| held.as_deref() == Some(before));
    let folder = kept.parent().filter(|folder| {
        folder
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(".client-native-backup-"))
    });
    if same && let Some(folder) = folder {
        let _ = std::fs::remove_dir_all(folder);
    }
}

fn read(path: &Path) -> Result<Option<J>, String> {
    let Some(bytes) = registrations::read_optional(path)? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text")?;
    cut::json(&text).map(Some)
}

fn names(place: &Place) -> Vec<At> {
    place.way.iter().cloned().map(At::Key).collect()
}

/// The entries at `places`, all in one file, that are ours now.
fn ours(machine: &Machine, data: &J, places: &[Place]) -> Vec<Vec<At>> {
    places
        .iter()
        .map(names)
        .filter(|way| {
            cut::value(data, way)
                .is_some_and(|entry| whose(entry, |c| machine.runs_us(c)) == Whose::Ours)
        })
        .collect()
}

/// Whether an app names a bank at this computer's own address.
pub(super) fn local_bank() -> bool {
    use crate::cli::entries::{Entry, Found, places};
    let local = |entry: &Entry| {
        let url = entry
            .url
            .text()
            .unwrap_or(crate::daemon_url::DEFAULT_URL)
            .to_owned();
        reqwest::Url::parse(&url).ok().is_some_and(|url| {
            matches!(
                url.host_str(),
                Some("localhost" | "127.0.0.1" | "[::1]" | "::1")
            )
        })
    };
    let (places, _) = places(false);
    crate::cli::update::seams::block_on(async move {
        for place in places {
            // Claude Code's settings hold much else and name no bank then.
            let settings = matches!(&place, crate::cli::entries::Place::Json(place)
                if place.part == Part::Settings);
            if let Found::Entry(entry) = place.read().await
                && !(settings && entry.url.text().is_none())
                && local(&entry)
            {
                return true;
            }
        }
        false
    })
}

pub(super) fn add<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    claude_code(machine, plan);
    entries(
        machine,
        plan,
        "Claude Desktop",
        json::claude_desktop().map(|files| files.into_iter().flatten().collect()),
    );
    entries(machine, plan, "Gemini CLI", json::gemini());
    entries(
        machine,
        plan,
        "Antigravity",
        json::antigravity().map(|place| vec![place]),
    );
    instructions(machine, plan);
    copies(machine, plan);
}

/// The registrations of one app.
fn entries<'a>(
    machine: &'a Machine,
    plan: &mut Plan<'a>,
    group: &'static str,
    places: Result<Vec<Place>, crate::cli::connect::Refusal>,
) {
    let places = match places {
        Ok(places) => places,
        Err(why) => return plan.stays(group, why.to_string()),
    };
    let mut files: Vec<PathBuf> = Vec::new();
    for place in &places {
        if !files.contains(&place.path) {
            files.push(place.path.clone());
        }
    }
    for path in files {
        let shown = machine.shown(&path);
        let data = match read(&path) {
            Ok(Some(data)) => data,
            Ok(None) => continue,
            Err(why) => {
                // It can hold our entry, and nobody can tell.
                plan.stays(group, format!("{shown}, which could not be read: {why}"));
                continue;
            }
        };
        let here: Vec<Place> = places.iter().filter(|p| p.path == path).cloned().collect();
        for place in &here {
            let Some(entry) = cut::value(&data, &names(place)) else {
                continue;
            };
            let part = match &place.part {
                Part::Project(folder) | Part::Shared(folder) => {
                    format!("the entry for the project {folder}")
                }
                _ => "its entry".to_owned(),
            };
            let why = match whose(entry, |command| machine.runs_us(command)) {
                Whose::Ours if matches!(place.part, Part::Shared(_)) => {
                    "the project shares it with everybody who works on it".to_owned()
                }
                Whose::Ours => continue,
                Whose::Changed(why) => format!("you changed it: {why}"),
                Whose::Other(why) => why,
            };
            plan.stays(group, format!("{part} in {shown} ({why})"));
        }
        let mine: Vec<Place> = here
            .into_iter()
            .filter(|place| !matches!(place.part, Part::Shared(_)))
            .collect();
        if ours(machine, &data, &mine).is_empty() {
            continue;
        }
        let app = mine[0].app;
        plan.step(group, format!("its entry in {shown}"), move || {
            let run = || {
                rewrite(app, &path, |text| {
                    cut::json_without(text, &ours(machine, &cut::json(text)?, &mine))
                })
            };
            if app == App::Antigravity {
                locked(&path, "Antigravity", run)
            } else {
                run()
            }
        });
    }
}

/// Runs `change` under the lock that setup takes beside the settings file
/// `path`, and removes the lock's file afterwards.
pub(super) fn locked(
    path: &Path,
    client: &str,
    change: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    use crate::setup::files::{LOCK_NAME, TransactionLock};
    let lock = TransactionLock::acquire_for(path, client).map_err(|why| why.to_string())?;
    let done = change();
    drop(lock);
    let _ = std::fs::remove_file(path.with_file_name(LOCK_NAME));
    done
}

/// The copies that earlier runs of the installer and of `connect` kept of
/// the user's settings. They hold the user's own lines, so they stay.
fn copies(machine: &Machine, plan: &mut Plan) {
    let mut folders = vec![
        machine.home.clone(),
        registrations::claude_config_dir(),
        registrations::claude_config_dir().join("plugins"),
        registrations::codex_home(),
        machine.home.join(".gemini"),
    ];
    let desktop = json::claude_desktop().unwrap_or_default();
    let places = desktop.iter().flatten().map(|place| &place.path);
    let antigravity = json::antigravity().ok().map(|place| place.path);
    folders.extend(
        places
            .chain(&antigravity)
            .filter_map(|path| path.parent().map(Path::to_owned)),
    );
    folders.sort();
    folders.dedup();
    let mut places = Vec::new();
    for folder in folders {
        let copies = std::fs::read_dir(&folder)
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
            .filter(|name| {
                name.contains(".bak-pseudolife-")
                    || name.contains(".bak-20")
                    || name.starts_with(".client-native-backup-")
            })
            .count();
        if copies > 0 {
            let shown = if folder == machine.home {
                "your home folder".to_owned()
            } else {
                machine.shown(&folder)
            };
            places.push(format!("{shown} ({copies})"));
        }
    }
    if !places.is_empty() {
        plan.stays(
            "Copies",
            format!(
                "earlier copies of your settings in {}. They are named *.bak-* and .client-native-backup-*. They can hold old logins, so delete them once you do not need them",
                places.join(", ")
            ),
        );
    }
}

/// The commands that installers wrote into an app's hooks themselves, before
/// the plugin did that, for Claude Code and Codex.
pub(super) fn hook_commands() -> Vec<String> {
    const SCRIPT: &str = include_str!("../../../../../ops/install-hook.sh");
    let line = |name: &str| {
        let start = format!("{name}=\"");
        SCRIPT
            .lines()
            .find_map(|line| line.trim_start().strip_prefix(start.as_str()))
            .and_then(|rest| rest.rfind('"').map(|end| rest[..end].to_owned()))
            .unwrap_or_default()
    };
    let discipline = line("DISCIPLINE_LINE");
    let earlier = discipline
        .strip_suffix(" with used_ids.")
        .map(|start| format!("{start}."));
    let coordination = line("COORDINATION_LINE");
    let mut commands: Vec<String> = [
        "pseudolife-mcp briefing --hook-json",
        "docker exec pseudolife-mcp-daemon pseudolife-mcp briefing --hook-json",
    ]
    .iter()
    .flat_map(|command| [(*command).to_owned(), format!("{command} --coordination")])
    .collect();
    commands.extend(
        [
            "pseudolife-mcp prompt-hook",
            "docker exec -i pseudolife-mcp-daemon pseudolife-mcp prompt-hook",
            "pseudolife-mcp episode-start",
            "pseudolife-mcp episode-end",
        ]
        .map(str::to_owned),
    );
    for text in [Some(discipline), earlier, Some(coordination)]
        .into_iter()
        .flatten()
        .filter(|text| !text.is_empty())
    {
        commands.push(format!("echo '{text}'"));
        commands.push(format!("Write-Output '{text}'"));
    }
    commands
}

/// The hooks in `data` whose commands are all in `known`, as ways to cut: a
/// whole group where nothing else is in it, and the whole event where
/// nothing else is in that. With them the place (event, group, handler) of
/// each one, and of every foreign hook that comes after one in its event.
pub(super) struct Hooks {
    pub ways: Vec<Vec<At>>,
    pub places: Vec<(String, usize, usize)>,
    pub moved: Vec<(String, usize, usize)>,
}

pub(super) fn hooks(data: &J, known: &[String]) -> Hooks {
    let mut found = Hooks {
        ways: Vec::new(),
        places: Vec::new(),
        moved: Vec::new(),
    };
    let none = Dict::new();
    let events = data
        .as_dict()
        .and_then(|data| pyjson::get(data, "hooks"))
        .and_then(J::as_dict)
        .unwrap_or(&none);
    let is_ours = |hook: &J| {
        let Some(hook) = hook.as_dict() else {
            return false;
        };
        let is = |value: Option<&J>| {
            value.is_none_or(|value| {
                value
                    .as_str()
                    .is_some_and(|text| known.iter().any(|k| k == text))
            })
        };
        pyjson::get(hook, "type").and_then(J::as_str) == Some("command")
            && pyjson::get(hook, "command").is_some()
            && is(pyjson::get(hook, "command"))
            && is(pyjson::get(hook, "commandWindows"))
    };
    for (event, groups) in events {
        let J::List(groups) = groups else { continue };
        let mut ways = Vec::new();
        let mut whole_groups = 0;
        for (g, group) in groups.iter().enumerate() {
            let handlers = match group
                .as_dict()
                .and_then(|group| pyjson::get(group, "hooks"))
            {
                Some(J::List(handlers)) => handlers.as_slice(),
                _ => &[],
            };
            let mine: Vec<usize> = (0..handlers.len())
                .filter(|h| is_ours(&handlers[*h]))
                .collect();
            let at = |more: &[At]| {
                let mut way = way(&["hooks", event]);
                way.push(At::Item(g));
                way.extend_from_slice(more);
                way
            };
            let earlier = !ways.is_empty();
            for h in 0..handlers.len() {
                let place = (event.clone(), g, h);
                if mine.contains(&h) {
                    found.places.push(place);
                } else if earlier || mine.first().is_some_and(|first| *first < h) {
                    found.moved.push(place);
                }
            }
            if !mine.is_empty() && mine.len() == handlers.len() {
                whole_groups += 1;
                ways.push(at(&[]));
            } else {
                ways.extend(
                    mine.iter()
                        .map(|h| at(&[At::Key("hooks".into()), At::Item(*h)])),
                );
            }
        }
        if whole_groups == groups.len() && whole_groups > 0 {
            ways = vec![way(&["hooks", event])];
        }
        found.ways.append(&mut ways);
    }
    found
}

/// The marks by which a hook that is not exactly ours still shows that it
/// has to do with us.
fn mentions_us(command: &str) -> bool {
    [
        "pseudolife-mcp briefing",
        "pseudolife-mcp prompt-hook",
        "mid-session discipline",
        "Pseudolife coordination:",
        "pseudolife-mcp episode-start",
        "pseudolife-mcp episode-end",
    ]
    .iter()
    .any(|mark| command.contains(mark))
}

/// Hooks that name us and are not exactly one we wrote.
pub(super) fn changed_hooks(data: &J, ours: &Hooks) -> usize {
    let count = |hook: &J| {
        hook.as_dict()
            .and_then(|hook| pyjson::get(hook, "command")?.as_str())
            .is_some_and(mentions_us)
    };
    let events = data
        .as_dict()
        .and_then(|data| pyjson::get(data, "hooks"))
        .and_then(J::as_dict);
    let all = events
        .into_iter()
        .flatten()
        .filter_map(|(_, groups)| match groups {
            J::List(groups) => Some(groups),
            _ => None,
        })
        .flatten()
        .filter_map(|group| match pyjson::get(group.as_dict()?, "hooks")? {
            J::List(handlers) => Some(handlers),
            _ => None,
        })
        .flatten()
        .filter(|hook| count(hook))
        .count();
    let mine = ours.places.iter().filter(|(event, g, h)| {
        let mut at = way(&["hooks", event]);
        at.extend([At::Item(*g), At::Key("hooks".into()), At::Item(*h)]);
        cut::value(data, &at).is_some_and(count)
    });
    all - mine.count()
}

fn claude_code<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    const GROUP: &str = "Claude Code";
    let registration = json::claude_registration();
    entries(
        machine,
        plan,
        GROUP,
        registration.map(|registration| {
            let mut places = vec![registration.clone()];
            places.extend(registration.projects());
            places
        }),
    );
    let settings = match crate::cli::connect::paths::claude_settings() {
        Ok(settings) => settings,
        Err(why) => return plan.stays(GROUP, why.to_string()),
    };
    let shown = machine.shown(&settings);
    match read(&settings) {
        Ok(Some(data)) => {
            let hooks = hooks(&data, &hook_commands());
            let changed = changed_hooks(&data, &hooks);
            if changed > 0 {
                plan.stays(
                    GROUP,
                    format!("{changed} hook(s) in {shown} that name Pseudolife (you changed them)"),
                );
            }
            if !settings_ways(&data).is_empty() {
                plan.step(GROUP, format!("its settings in {shown}"), move || {
                    rewrite(App::ClaudeCode, &settings, |text| {
                        cut::json_without(text, &settings_ways(&cut::json(text)?))
                    })
                });
            }
        }
        Ok(None) => {}
        Err(why) => plan.stays(GROUP, format!("{shown}, which could not be read: {why}")),
    }
    plugin(machine, plan, GROUP);
}

/// What is ours in Claude Code's `settings.json`: the connection its hooks
/// use, the hooks of earlier installers, and the plugin's two entries.
fn settings_ways(data: &J) -> Vec<Vec<At>> {
    let mut ways: Vec<_> = [URL_KEY, FILE_KEY, TOKEN_KEY]
        .iter()
        .map(|key| way(&["env", key]))
        .collect();
    ways.push(way(&["enabledPlugins", PLUGIN]));
    ways.push(way(&["extraKnownMarketplaces", MARKETPLACE]));
    ways.retain(|way| cut::value(data, way).is_some());
    ways.extend(hooks(data, &hook_commands()).ways);
    ways
}

/// The plugin as Claude Code installed it: two records, and its folders.
fn plugin<'a>(machine: &'a Machine, plan: &mut Plan<'a>, group: &'static str) {
    let root = registrations::claude_config_dir().join("plugins");
    let records = [
        (
            root.join("installed_plugins.json"),
            way(&["plugins", PLUGIN]),
        ),
        (root.join("known_marketplaces.json"), way(&[MARKETPLACE])),
    ];
    let folders = [
        root.join("cache").join(MARKETPLACE),
        root.join("marketplaces").join(MARKETPLACE),
        root.join("data").join("pseudolife-memory-pseudolife-mcp"),
    ];
    let recorded = records.iter().any(|(path, way)| {
        read(path)
            .ok()
            .flatten()
            .is_some_and(|data| cut::value(&data, way).is_some())
    });
    if !recorded && !folders.iter().any(|folder| folder.is_dir()) {
        return;
    }
    plan.step(
        group,
        format!("its plugin in {}", machine.shown(&root)),
        move || {
            for (path, way) in &records {
                rewrite(App::ClaudeCode, path, |text| {
                    cut::json_without(text, std::slice::from_ref(way))
                })?;
            }
            folders.iter().try_for_each(|folder| remove_folder(folder))
        },
    );
}

/// Removes a folder that is ours as a whole, never through a link.
pub(super) fn remove_folder(folder: &Path) -> Result<(), String> {
    let gone = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    let removed = match std::fs::symlink_metadata(folder) {
        Err(error) if gone(&error) => return Ok(()),
        Err(error) => Err(error),
        Ok(meta) if crate::runtime::redirect(&meta) => {
            return Err(format!(
                "{} is a link to another place; remove it yourself",
                folder.display()
            ));
        }
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(folder),
        Ok(_) => std::fs::remove_file(folder),
    };
    match removed {
        Err(error) if !gone(&error) => Err(format!("{}: {error}", folder.display())),
        _ => Ok(()),
    }
}

/// Removes one file or link; one that is gone already is no error.
pub(super) fn remove_file(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {error}", path.display()))
        }
        _ => Ok(()),
    }
}

/// The memory block in the files that agents read at every start.
fn instructions<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    let codex = registrations::codex_home();
    // Only Codex's step puts an empty line before the block.
    let files = [
        (registrations::claude_config_dir().join("CLAUDE.md"), false),
        (codex.join("AGENTS.md"), true),
        (codex.join("AGENTS.override.md"), true),
        (machine.home.join(".gemini").join("GEMINI.md"), false),
        (machine.home.join("AGENTS.md"), false),
    ];
    for (path, separated) in files {
        const GROUP: &str = "Instructions";
        let Ok(Some(bytes)) = registrations::read_optional(&path) else {
            continue;
        };
        let shown = machine.shown(&path);
        match cut::block(&bytes, separated) {
            Block::None => {}
            Block::Changed => plan.stays(
                GROUP,
                format!("the memory block in {shown} (it is not as we shipped it)"),
            ),
            Block::Ours(_) => plan.step(GROUP, format!("the memory block in {shown}"), move || {
                rewrite_bytes(App::ClaudeCode, &path, |bytes| {
                    Ok(match cut::block(bytes, separated) {
                        Block::Ours(rest) => Some(rest),
                        Block::None | Block::Changed => None,
                    })
                })?;
                // A file that held nothing but the block was made for it. A
                // link was made by the user.
                match std::fs::symlink_metadata(&path) {
                    Ok(meta) if meta.is_file() && meta.len() == 0 => remove_file(&path),
                    _ => Ok(()),
                }
            }),
        }
    }
}

/// The names under which an app can hold our server.
pub(super) const NAMES: [&str; 2] = [SERVER, DESKTOP_SERVER];

#[cfg(test)]
#[path = "apps_tests.rs"]
mod tests;
