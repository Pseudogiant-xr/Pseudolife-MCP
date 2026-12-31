//! Codex: our server and plugin in `config.toml`, our hooks in `hooks.json`,
//! and the folder that holds their connection and scripts.
//!
//! `config.toml` is read and cut as text, so this works without Codex, and
//! everything else in the file stays byte for byte.
//!
//! Codex opens no session while a server marked `required` cannot start
//! (#2739). So an entry that the user changed loses that one setting, which
//! the installer wrote, and keeps the rest. And a project that has settings
//! of its own for our server makes Codex refuse to start in its folder once
//! the user's entry is gone ("invalid transport", Codex 0.180.0,
//! 30 December 2026): the file is the user's, so nothing is changed until
//! those lines are gone.
use super::apps::{self, NAMES, Shipped, remove_folder, rewrite};
use super::cut::{self, toml_value};
use super::{GUIDE, Machine, Plan};
use crate::bank_store::App;
use crate::cli::connect::starts::Starts;
use crate::cli::entries::codex_projects::folders;
use crate::cli::installer::codex_hooks::{definitions, manual};
use crate::runtime::{self, registrations};
use crate::setup::codex::marketplace;
use crate::setup::files::LOCK_NAME;
use std::path::Path;

const GROUP: &str = "Codex";
const PLUGIN: &str = "pseudolife-memory@pseudolife-mcp";
const MARKETPLACE: &str = "pseudolife-mcp";

fn way(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn server() -> Vec<String> {
    way(&["mcp_servers", NAMES[0]])
}

fn market() -> Vec<String> {
    way(&["marketplaces", MARKETPLACE])
}

/// What the user chose for our marketplace, when the updater would leave it
/// alone for that.
fn chosen(data: &toml::Value) -> Option<String> {
    toml_value(data, &market()).and_then(marketplace::chosen)
}

/// Whose the entry in `config.toml` is.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Ours,
    Changed(String),
    Other,
}

fn entry(machine: &Machine, server: &toml::Value) -> Entry {
    let Some(table) = server.as_table() else {
        return Entry::Other;
    };
    let mut known = vec![
        "required",
        "startup_timeout_sec",
        "tool_timeout_sec",
        "enabled",
    ];
    // What setup writes there, in any spelling of the number.
    let number = |value: &toml::Value| {
        value
            .as_float()
            .or_else(|| value.as_integer().map(|number| number as f64))
    };
    let chosen = table.iter().find(|(name, value)| match name.as_str() {
        "required" | "enabled" => value.as_bool() != Some(true),
        "startup_timeout_sec" | "tool_timeout_sec" => number(value) != Some(240.0),
        _ => false,
    });
    match table.get("command").and_then(toml::Value::as_str) {
        Some(command) if machine.runs_us(command) => {
            known.extend(["command", "args", "env", "tools"])
        }
        Some(_) => return Entry::Other,
        None if table.contains_key("url") => known.extend(["url", "tools"]),
        None => return Entry::Other,
    }
    if let Some(name) = table.keys().find(|name| !known.contains(&name.as_str())) {
        return Entry::Changed(format!("it has a \"{name}\" setting"));
    }
    if let Some((name, _)) = chosen {
        return Entry::Changed(format!("its \"{name}\" is not what setup wrote"));
    }
    if let Some(args) = table.get("args").and_then(toml::Value::as_array)
        && !(args.is_empty() || (args.len() == 1 && args[0].as_str() == Some("shim")))
    {
        return Entry::Changed("it has arguments".into());
    }
    let env = table.get("env").and_then(toml::Value::as_table);
    if let Some((name, _)) = env
        .into_iter()
        .flat_map(toml::Table::iter)
        .find(|(name, value)| !apps::written_by_setup(machine, name, value.as_str()))
    {
        return Entry::Changed(format!("it sets the variable {name}"));
    }
    // Codex writes an approval here when the user allows one of our tools
    // for good. Without our server it is about nothing.
    let tools = table.get("tools").and_then(toml::Value::as_table);
    let approvals = tools.into_iter().flat_map(toml::Table::values).all(|tool| {
        tool.as_table()
            .is_some_and(|tool| tool.keys().all(|key| key == "approval_mode"))
    });
    if !approvals {
        return Entry::Changed("it has settings for single tools".into());
    }
    Entry::Ours
}

/// The ways to our settings in `config.toml`, but for our hooks' approvals.
fn settings(machine: &Machine, data: &toml::Value) -> Vec<Vec<String>> {
    let mut ways = Vec::new();
    if let Some(found) = toml_value(data, &server()) {
        match entry(machine, found) {
            Entry::Ours => ways.push(server()),
            Entry::Changed(_) => {
                let mut required = server();
                required.push("required".into());
                if toml_value(data, &required).and_then(toml::Value::as_bool) == Some(true) {
                    ways.push(required);
                }
            }
            Entry::Other => {}
        }
    }
    let plugin = way(&["plugins", PLUGIN]);
    if toml_value(data, &plugin).is_some() {
        ways.push(plugin);
    }
    if toml_value(data, &market()).is_some() && chosen(data).is_none() {
        ways.push(market());
    }
    let state = toml_value(data, &way(&["hooks", "state"])).and_then(toml::Value::as_table);
    for key in state.into_iter().flat_map(toml::Table::keys) {
        if key.starts_with(&format!("{PLUGIN}:")) {
            ways.push(way(&["hooks", "state", key]));
        }
    }
    ways
}

/// Every hook that Pseudolife wrote for this Codex home.
fn known_hooks<'a>(machine: &'a Machine, home: &Path) -> Shipped<'a> {
    let mut known = Shipped::new(machine, true);
    let mut add = |definitions: serde_json::Map<String, serde_json::Value>| {
        for definition in definitions.values() {
            for field in ["command", "commandWindows"] {
                if let Some(command) = definition[field].as_str() {
                    known.add(command.to_owned(), &[definition["timeout"].as_u64()]);
                }
            }
        }
    };
    for bundle in manual::bundles(home) {
        for marker in [true, false] {
            add(definitions::manual_definitions(&bundle, marker));
        }
    }
    add(definitions::launcher_definitions(home));
    known
}

/// Codex's name for an event of `hooks.json` in its record of approvals.
fn state_event(event: &str) -> String {
    let mut out = String::new();
    for (index, letter) in event.chars().enumerate() {
        if letter.is_ascii_uppercase() && index > 0 {
            out.push('_');
        }
        out.push(letter.to_ascii_lowercase());
    }
    out
}

/// The approvals of the hooks at `places` in the user's `hooks.json`.
fn approvals(
    data: &toml::Value,
    hooks: &Path,
    places: &[(String, usize, usize)],
) -> Vec<Vec<String>> {
    let state = toml_value(data, &way(&["hooks", "state"])).and_then(toml::Value::as_table);
    state
        .into_iter()
        .flat_map(toml::Table::keys)
        .filter(|key| {
            places.iter().any(|(event, group, handler)| {
                key.strip_suffix(&format!(":{}:{group}:{handler}", state_event(event)))
                    .is_some_and(|file| runtime::same_path(Path::new(file), hooks))
            })
        })
        .map(|key| way(&["hooks", "state", key]))
        .collect()
}

fn text(path: &Path) -> Result<Option<String>, String> {
    registrations::read_optional(path)?
        .map(|bytes| String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_owned()))
        .transpose()
}

/// `1-3, 7`.
fn ranges(numbers: &[usize]) -> String {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for number in numbers {
        match out.last_mut() {
            Some((_, last)) if *last + 1 == *number => *last = *number,
            _ => out.push((*number, *number)),
        }
    }
    out.iter()
        .map(|(first, last)| {
            if first == last {
                first.to_string()
            } else {
                format!("{first}-{last}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// What the user deletes from `text`, a project's settings: the lines that
/// set our server, and never one that only speaks of it.
fn theirs(text: &str) -> String {
    let lines = cut::toml_lines(text, &server());
    if lines.is_empty() {
        format!("the setting {}", server().join("."))
    } else {
        format!("line(s) {}", ranges(&lines))
    }
}

/// What becomes of the user's own entry, over which a project's lies.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Left {
    Nothing,
    /// The user's, and it starts this program.
    WithUs,
    /// It works without this program, or there is none already.
    Apart,
}

fn left(machine: &Machine, data: &toml::Value) -> Left {
    let Some(server) = toml_value(data, &server()) else {
        return Left::Apart;
    };
    match entry(machine, server) {
        Entry::Ours => Left::Nothing,
        Entry::Changed(_) if server.get("command").is_some() => Left::WithUs,
        Entry::Changed(_) | Entry::Other => Left::Apart,
    }
}

/// The settings for our server in the projects that Codex trusts. The files
/// are the user's: nothing of ours writes there. Where Codex would not start
/// any more they stand in the way (`Err`); the others stay and are named.
/// `config` is the user's own `config.toml`, which holds `data`.
fn projects(machine: &Machine, config: &Path, data: &toml::Value) -> Vec<Result<String, String>> {
    let user = left(machine, data);
    let own = config;
    let config = serde_json::to_value(data).unwrap_or_default();
    let found = folders(&config, &Starts::default(), &|| false).unwrap_or_default();
    found
        .iter()
        .filter_map(|folder| {
            let path = folder.join(".codex").join("config.toml");
            // Who trusts the home folder has the user's own settings there.
            if runtime::same_path(&path, own) {
                return None;
            }
            let text = text(&path).ok()??;
            let project = cut::toml(&text).ok()?;
            let ours = toml_value(&project, &server())?.as_table()?;
            let required = ours.get("required").and_then(toml::Value::as_bool) == Some(true);
            let why = if let Some(command) = ours.get("command") {
                // It stands alone, and fails only where it must not.
                if !command.as_str().is_some_and(|c| machine.runs_us(c)) {
                    return None;
                }
                if !required {
                    return Some(Ok(format!(
                        "the project's own entry in {}, {} (Codex says in that folder that it cannot start; delete that to stop it)",
                        machine.shown(&path),
                        theirs(&text)
                    )));
                }
                "requires Pseudolife's program"
            } else if ours.contains_key("url") {
                return None;
            } else if user == Left::WithUs && required {
                "requires Pseudolife's program"
            } else if user != Left::Nothing {
                return None;
            } else {
                "has settings for Pseudolife that only work together with its entry in your own settings"
            };
            Some(Err(format!(
                "Codex would no longer start in {}: {} {why}. Delete {} of that file, then run this again",
                folder.display(),
                path.display(),
                theirs(&text)
            )))
        })
        .collect()
}

pub(super) fn add<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    let home = match crate::setup::codex::expanded_home(std::env::var_os("CODEX_HOME").as_deref())
        .and_then(|home| crate::setup::codex::resolved_path(&home))
    {
        Ok(home) => home,
        Err(why) => return plan.stays(GROUP, why.to_string()),
    };
    homes(machine, plan, &home);
    if !home.is_dir() {
        return;
    }
    let hooks = home.join("hooks.json");
    let found_hooks = hooks_plan(machine, plan, &home, &hooks);
    config_plan(machine, plan, &home, &hooks, found_hooks);
    folder_plan(machine, plan, &home);
}

/// Why Codex needs the program now, when it does: another window can have set
/// it up since its settings were cleaned.
pub(super) fn needs_program(machine: &Machine) -> Option<String> {
    let home = crate::setup::codex::expanded_home(std::env::var_os("CODEX_HOME").as_deref())
        .and_then(|home| crate::setup::codex::resolved_path(&home))
        .ok()?;
    let mut others = Plan::default();
    homes(machine, &mut others, &home);
    if let Some(why) = others.refused.pop() {
        return Some(why);
    }
    let config = home.join("config.toml");
    let data = match text(&config).and_then(|text| text.map(|text| cut::toml(&text)).transpose()) {
        Ok(data) => data?,
        Err(why) => return Some(format!("{} could not be read ({why})", config.display())),
    };
    let required = toml_value(&data, &server()).is_some_and(|entry| {
        let command = entry.get("command").and_then(toml::Value::as_str);
        command.is_some_and(|command| machine.runs_us(command))
            && entry.get("required").and_then(toml::Value::as_bool) == Some(true)
    });
    if required {
        return Some(format!(
            "{} requires Pseudolife's program again, and Codex would open no session without it",
            config.display()
        ));
    }
    projects(machine, &config, &data)
        .into_iter()
        .find_map(Result::err)
}

/// The other Codex homes that use us, by name only: this run changes the one
/// that `CODEX_HOME` names, or the default one. Codex would open no session in
/// a home whose entry requires a program that is gone, so that one refuses.
fn homes(machine: &Machine, plan: &mut Plan, current: &Path) {
    for folder in apps::siblings(machine, ".codex") {
        if runtime::same_path(&folder, current) {
            continue;
        }
        let entry = text(&folder.join("config.toml"))
            .ok()
            .flatten()
            .and_then(|text| cut::toml(&text).ok())
            .and_then(|data| toml_value(&data, &server()).cloned())
            .filter(|entry| {
                let command = entry.get("command").and_then(toml::Value::as_str);
                command.is_some_and(|command| machine.runs_us(command))
            });
        let hooks = text(&folder.join("hooks.json"))
            .ok()
            .flatten()
            .and_then(|text| cut::json(&text).ok())
            .map(|data| apps::hooks(&data, &known_hooks(machine, &folder)))
            .is_some_and(|hooks| hooks.changed > 0 || !hooks.places.is_empty());
        let required = |entry: &toml::Value| {
            entry.get("required").and_then(toml::Value::as_bool) == Some(true)
        };
        if entry.as_ref().is_some_and(required) {
            plan.refuse(format!(
                "your other Codex home {} requires Pseudolife's program, and Codex would open no session there without it. Disconnect that home first, as the guide says, then run this again: {GUIDE}",
                folder.display()
            ));
        } else if entry.is_some() || hooks || folder.join("pseudolife").is_dir() {
            plan.stays(
                GROUP,
                format!(
                    "your other Codex home {}, which uses Pseudolife, too. The guide says how to disconnect it: {GUIDE}",
                    machine.shown(&folder)
                ),
            );
        }
    }
}

/// `hooks.json`. Returns the places of our hooks, whose approvals go too.
///
/// The approvals go first, while the places can still be told; without one
/// Codex only leaves a hook out.
fn hooks_plan<'a>(
    machine: &'a Machine,
    plan: &mut Plan<'a>,
    home: &Path,
    hooks: &Path,
) -> Vec<(String, usize, usize)> {
    let shown = machine.shown(hooks);
    let data = match text(hooks).and_then(|text| text.map(|text| cut::json(&text)).transpose()) {
        Ok(Some(data)) => data,
        Ok(None) => return Vec::new(),
        Err(why) => {
            plan.stays(GROUP, format!("{shown}, which could not be read: {why}"));
            return Vec::new();
        }
    };
    let found = apps::hooks(&data, &known_hooks(machine, home));
    if found.changed > 0 {
        plan.stays(GROUP, apps::changed_hooks(found.changed, &shown));
    }
    if !found.moved.is_empty() {
        plan.notes.push(format!(
            "Codex will ask once more to approve {} other hook(s) in {shown}, because Codex remembers a hook by its place in the list.",
            found.moved.len()
        ));
    }
    found.places
}

fn config_plan<'a>(
    machine: &'a Machine,
    plan: &mut Plan<'a>,
    home: &Path,
    hooks: &Path,
    places: Vec<(String, usize, usize)>,
) {
    let config = home.join("config.toml");
    let shown = machine.shown(&config);
    let data = match text(&config).and_then(|text| text.map(|text| cut::toml(&text)).transpose()) {
        Ok(data) => data,
        Err(why) => {
            // Our entry can be in it, and with it Codex would not start.
            plan.refuse(format!(
                "{} could not be read ({why}), and Codex may need Pseudolife's program because of it. Repair that file, then run this again",
                config.display()
            ));
            None
        }
    };
    if let Some(data) = &data {
        let mut ways = settings(machine, data);
        match toml_value(data, &server()).map(|found| entry(machine, found)) {
            Some(Entry::Changed(why)) => {
                let required = if ways
                    .iter()
                    .any(|way| way.len() == 3 && way[2] == "required")
                {
                    "; only its \"required\" setting goes, because Codex would not start with it"
                } else {
                    ""
                };
                plan.stays(
                    GROUP,
                    format!("its entry in {shown} (you changed it: {why}{required})"),
                );
            }
            Some(Entry::Other) => {
                plan.stays(
                    GROUP,
                    format!("the entry pseudolife-memory in {shown} (it starts another program)"),
                );
            }
            Some(Entry::Ours) | None => {}
        }
        if let Some(why) = chosen(data) {
            plan.stays(
                GROUP,
                format!("the marketplace {MARKETPLACE} in {shown} ({why})"),
            );
        }
        for found in projects(machine, &config, data) {
            match found {
                Ok(what) => plan.stays(GROUP, what),
                Err(why) => plan.refuse(why),
            }
        }
        ways.extend(approvals(data, hooks, &places));
        if !ways.is_empty() {
            let trial = text(&config)
                .and_then(|text| cut::toml_without(&text.unwrap_or_default(), &ways).map(|_| ()));
            if let Err(why) = trial {
                plan.refuse(format!(
                    "Pseudolife's part of {} could not be taken out: {why}. Run codex mcp remove pseudolife-memory, then run this again",
                    config.display()
                ));
            }
            let (config, hooks) = (config.clone(), hooks.to_owned());
            let home = home.to_owned();
            plan.step(GROUP, format!("its settings in {shown}"), move || {
                let places = text(&hooks)
                    .ok()
                    .flatten()
                    .and_then(|text| cut::json(&text).ok())
                    .map(|data| apps::hooks(&data, &known_hooks(machine, &home)).places)
                    .unwrap_or_default();
                apps::locked(&config, "Codex", || {
                    rewrite(App::Codex, &config, |text| {
                        let data = cut::toml(text)?;
                        // A project can have got its settings since the plan.
                        if let Some(why) = projects(machine, &config, &data)
                            .into_iter()
                            .find_map(Result::err)
                        {
                            return Err(why);
                        }
                        let mut ways = settings(machine, &data);
                        ways.extend(approvals(&data, &hooks, &places));
                        cut::toml_without(text, &ways)
                    })
                })
            });
        }
    }
    if !places.is_empty() {
        let home = home.to_owned();
        let hooks = hooks.to_owned();
        plan.step(
            GROUP,
            format!("its hooks in {}", machine.shown(&hooks)),
            move || {
                let cut = |text: &str| {
                    let known = known_hooks(machine, &home);
                    cut::json_without(text, &apps::hooks(&cut::json(text)?, &known).ways)
                };
                // Setup made the file where Codex had none.
                if let Some(before) = text(&hooks)?
                    && cut(&before)?.is_some_and(|left| no_hooks(&left))
                    && hooks.symlink_metadata().is_ok_and(|meta| meta.is_file())
                {
                    return apps::remove_unchanged(&hooks, before.as_bytes());
                }
                rewrite(App::Codex, &hooks, cut)
            },
        );
    }
}

/// Whether a `hooks.json` holds an empty list of hooks and nothing else.
fn no_hooks(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .is_ok_and(|data| data == serde_json::json!({"hooks": {}}))
}

/// Whether setup writes a file or folder of this name into
/// `<Codex home>/pseudolife`.
fn setup_file(name: &str) -> bool {
    matches!(
        name,
        "hooks"
            | "agents"
            | "token"
            | "connection.json"
            | "hook-trust.json"
            | "hook-reapproval-pending.json"
    )
}

/// `<Codex home>/pseudolife` and the plugin's copies.
fn folder_plan<'a>(machine: &'a Machine, plan: &mut Plan<'a>, home: &Path) {
    let own = home.join("pseudolife");
    let names: Vec<String> = std::fs::read_dir(&own)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
        // The copies are named with all others.
        .filter(|name| name != LOCK_NAME && !apps::is_copy(name))
        .collect();
    let (mine, others): (Vec<_>, Vec<_>) = names.iter().partition(|name| setup_file(name));
    if !others.is_empty() {
        plan.stays(
            GROUP,
            format!("{} other file(s) in {}", others.len(), machine.shown(&own)),
        );
    }
    let cache = home.join("plugins").join("cache").join(MARKETPLACE);
    let clone = home.join(".tmp").join("marketplaces").join(MARKETPLACE);
    // A marketplace that stays keeps its copy, and what else came from it.
    let stays = text(&home.join("config.toml"))
        .ok()
        .flatten()
        .and_then(|text| cut::toml(&text).ok())
        .is_some_and(|data| chosen(&data).is_some());
    let mut paths = if stays {
        vec![cache.join("pseudolife-memory")]
    } else {
        vec![cache, clone]
    };
    paths.push(
        home.join("plugins")
            .join("data")
            .join("pseudolife-memory-pseudolife-mcp"),
    );
    paths.retain(|path| path.symlink_metadata().is_ok());
    let mut shown: Vec<String> = paths.iter().map(|path| machine.shown(path)).collect();
    let empty = std::fs::read_dir(&own).is_ok_and(|mut names| names.next().is_none());
    if !mine.is_empty() || empty || own.join(LOCK_NAME).exists() {
        shown.insert(0, machine.shown(&own));
    }
    let lock = home.join(LOCK_NAME);
    if lock.exists() {
        shown.push(machine.shown(&lock));
    }
    if shown.is_empty() {
        return;
    }
    paths.extend(mine.iter().map(|name| own.join(name)));
    plan.step(
        GROUP,
        format!("its files in {}", shown.join(", ")),
        move || {
            let remove = || {
                paths.iter().try_for_each(|path| {
                    remove_folder(path)?;
                    crate::fault::point();
                    Ok(())
                })
            };
            // Setup writes that folder under a lock in it.
            if own.is_dir() {
                apps::locked(&own.join("connection.json"), "Codex", remove)?;
            } else {
                remove()?;
            }
            // It stays while anything else is in it.
            let _ = std::fs::remove_dir(&own);
            if lock.exists() {
                apps::locked(&lock, "Codex", || Ok(()))?;
            }
            Ok(())
        },
    );
}

#[cfg(test)]
#[path = "codex_tests.rs"]
mod tests;
