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
use super::apps::{self, NAMES, hook_commands, remove_folder, rewrite};
use super::cut::{self, toml_value};
use super::{Machine, Plan};
use crate::bank_store::App;
use crate::cli::connect::starts::Starts;
use crate::cli::entries::codex_projects::folders;
use crate::cli::installer::codex_hooks::{definitions, manual};
use crate::runtime::{self, registrations};
use crate::setup::files::LOCK_NAME;
use std::path::{Path, PathBuf};

const GROUP: &str = "Codex";
const PLUGIN: &str = "pseudolife-memory@pseudolife-mcp";
const MARKETPLACE: &str = "pseudolife-mcp";

fn way(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn server() -> Vec<String> {
    way(&["mcp_servers", NAMES[0]])
}

/// Whose the entry in `config.toml` is.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Ours,
    Changed(String),
    Other,
}

fn entry(server: &toml::Value, runs_us: impl Fn(&str) -> bool) -> Entry {
    let Some(table) = server.as_table() else {
        return Entry::Other;
    };
    let mut known = vec![
        "required",
        "startup_timeout_sec",
        "tool_timeout_sec",
        "enabled",
    ];
    match table.get("command").and_then(toml::Value::as_str) {
        Some(command) if runs_us(command) => known.extend(["command", "args", "env", "tools"]),
        Some(_) => return Entry::Other,
        None if table.contains_key("url") => known.extend(["url", "tools"]),
        None => return Entry::Other,
    }
    if let Some(name) = table.keys().find(|name| !known.contains(&name.as_str())) {
        return Entry::Changed(format!("it has a \"{name}\" setting"));
    }
    if let Some(args) = table.get("args").and_then(toml::Value::as_array)
        && !(args.is_empty() || (args.len() == 1 && args[0].as_str() == Some("shim")))
    {
        return Entry::Changed("it has arguments".into());
    }
    let env = table.get("env").and_then(toml::Value::as_table);
    if let Some(name) = env
        .into_iter()
        .flat_map(toml::Table::keys)
        .find(|name| !name.starts_with("PSEUDOLIFE_"))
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
        match entry(found, |command| machine.runs_us(command)) {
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
    for way in [
        way(&["plugins", PLUGIN]),
        way(&["marketplaces", MARKETPLACE]),
    ] {
        if toml_value(data, &way).is_some() {
            ways.push(way);
        }
    }
    let state = toml_value(data, &way(&["hooks", "state"])).and_then(toml::Value::as_table);
    for key in state.into_iter().flat_map(toml::Table::keys) {
        if key.starts_with(&format!("{PLUGIN}:")) {
            ways.push(way(&["hooks", "state", key]));
        }
    }
    ways
}

/// Every hook command that Pseudolife wrote for this Codex home.
fn known_hooks(home: &Path) -> Vec<String> {
    let mut known = hook_commands();
    let mut add = |definitions: serde_json::Map<String, serde_json::Value>| {
        for definition in definitions.values() {
            for field in ["command", "commandWindows"] {
                known.extend(definition[field].as_str().map(str::to_owned));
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

/// The lines of `text`, a project's settings, that name our server.
fn lines(text: &str) -> Vec<usize> {
    let mut inside = false;
    let mut found = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let plain = line.trim();
        if plain.starts_with('[') {
            let name: String = plain.chars().filter(|c| !"\"' \t".contains(*c)).collect();
            let table = format!("[mcp_servers.{}", NAMES[0]);
            inside = name
                .strip_prefix(&table)
                .is_some_and(|rest| rest.starts_with([']', '.']));
        }
        if (inside && !plain.is_empty()) || (!inside && plain.contains(NAMES[0])) {
            found.push(index + 1);
        }
    }
    found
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

/// The settings for our server in the projects that Codex trusts. The files
/// are the user's: nothing of ours writes there. Where Codex would not start
/// any more they stand in the way (`Err`); the others stay and are named.
fn projects(
    machine: &Machine,
    data: &toml::Value,
    entry_goes: bool,
) -> Vec<Result<String, String>> {
    let config = serde_json::to_value(data).unwrap_or_default();
    let found = folders(&config, &Starts::default(), &|| false).unwrap_or_default();
    found
        .iter()
        .filter_map(|folder| {
            let path = folder.join(".codex").join("config.toml");
            let text = text(&path).ok()??;
            let project = cut::toml(&text).ok()?;
            let ours = toml_value(&project, &server())?.as_table()?;
            let why = if let Some(command) = ours.get("command") {
                // It stands alone, and fails only where it must not.
                if !command.as_str().is_some_and(|c| machine.runs_us(c)) {
                    return None;
                }
                if ours.get("required").and_then(toml::Value::as_bool) != Some(true) {
                    return Some(Ok(format!(
                        "the project's own entry in {}, line(s) {} (Codex says in that folder that it cannot start; delete them to stop that)",
                        machine.shown(&path),
                        ranges(&lines(&text))
                    )));
                }
                "requires Pseudolife's program"
            } else if ours.contains_key("url") || !entry_goes {
                return None;
            } else {
                "has settings for Pseudolife that only work together with its entry in your own settings"
            };
            Some(Err(format!(
                "Codex would no longer start in {}: {} {why}. Delete line(s) {} of that file, then run this again",
                folder.display(),
                path.display(),
                ranges(&lines(&text))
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
    if !home.is_dir() {
        return;
    }
    let hooks = home.join("hooks.json");
    let found_hooks = hooks_plan(machine, plan, &home, &hooks);
    config_plan(machine, plan, &home, &hooks, found_hooks);
    folder_plan(machine, plan, &home);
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
    let known = known_hooks(home);
    let found = apps::hooks(&data, &known);
    let changed = apps::changed_hooks(&data, &found);
    if changed > 0 {
        plan.stays(
            GROUP,
            format!("{changed} hook(s) in {shown} that name Pseudolife (you changed them)"),
        );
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
        match toml_value(data, &server()).map(|found| entry(found, |c| machine.runs_us(c))) {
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
        // A changed entry stays, and with it what a project adds to it.
        let entry_goes = ways.contains(&server());
        for found in projects(machine, data, entry_goes) {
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
                    .map(|data| apps::hooks(&data, &known_hooks(&home)).places)
                    .unwrap_or_default();
                apps::locked(&config, "Codex", || {
                    rewrite(App::Codex, &config, |text| {
                        let data = cut::toml(text)?;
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
                    let known = known_hooks(&home);
                    cut::json_without(text, &apps::hooks(&cut::json(text)?, &known).ways)
                };
                // Setup made the file where Codex had none.
                let left = text(&hooks)?.map(|text| cut(&text)).transpose()?.flatten();
                if left.is_some_and(|left| no_hooks(&left)) {
                    return apps::remove_file(&hooks);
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
fn written_by_setup(name: &str) -> bool {
    let first = name.split(".bak-pseudolife-").next().unwrap_or_default();
    matches!(
        first,
        "hooks"
            | "agents"
            | "token"
            | "connection.json"
            | "hook-trust.json"
            | "hook-reapproval-pending.json"
            | LOCK_NAME
    )
}

/// `<Codex home>/pseudolife` and the plugin's copies.
fn folder_plan<'a>(machine: &'a Machine, plan: &mut Plan<'a>, home: &Path) {
    let own = home.join("pseudolife");
    let names: Vec<String> = std::fs::read_dir(&own)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
        .collect();
    let (mine, others): (Vec<_>, Vec<_>) = names.iter().partition(|name| written_by_setup(name));
    if !others.is_empty() {
        plan.stays(
            GROUP,
            format!("{} other file(s) in {}", others.len(), machine.shown(&own)),
        );
    }
    let mut paths: Vec<PathBuf> = [
        home.join("plugins").join("cache").join(MARKETPLACE),
        home.join("plugins")
            .join("data")
            .join("pseudolife-memory-pseudolife-mcp"),
        home.join(".tmp").join("marketplaces").join(MARKETPLACE),
        home.join(LOCK_NAME),
    ]
    .into_iter()
    .filter(|path| path.symlink_metadata().is_ok())
    .collect();
    let mut shown: Vec<String> = paths.iter().map(|path| machine.shown(path)).collect();
    if others.is_empty() && own.symlink_metadata().is_ok() || !mine.is_empty() {
        shown.insert(0, machine.shown(&own));
    }
    if shown.is_empty() {
        return;
    }
    paths.extend(mine.iter().map(|name| own.join(name)));
    plan.step(
        GROUP,
        format!("its files in {}", shown.join(", ")),
        move || {
            for path in &paths {
                remove_folder(path)?;
                crate::fault::point();
            }
            // It stays while anything else is in it.
            let _ = std::fs::remove_dir(&own);
            Ok(())
        },
    );
}

#[cfg(test)]
#[path = "codex_tests.rs"]
mod tests;
