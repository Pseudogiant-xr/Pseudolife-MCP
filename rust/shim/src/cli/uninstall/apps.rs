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
use crate::setup::codex::marketplace;
use std::path::{Path, PathBuf};

const PLUGIN: &str = "pseudolife-memory@pseudolife-mcp";
const MARKETPLACE: &str = "pseudolife-mcp";
/// The variables that the installers and `connect` write into an app's entry.
/// The program reads more of them, and those are the user's own settings.
const VARIABLES: [&str; 5] = [
    URL_KEY,
    FILE_KEY,
    TOKEN_KEY,
    "PSEUDOLIFE_WRITER_ID",
    "PSEUDOLIFE_MCP_NO_SPAWN",
];

/// Whether setup wrote the variable `name` with this value into an entry. The
/// installers keep a state folder that the user chose, so only theirs counts.
pub(super) fn written_by_setup(machine: &Machine, name: &str, value: Option<&str>) -> bool {
    let folders = [machine.own(), machine.data.clone()].map(|data| data.join("claude-code-agents"));
    let codex = registrations::codex_home()
        .join("pseudolife")
        .join("agents");
    VARIABLES.contains(&name)
        || (name == "PSEUDOLIFE_AGENT_STATE_DIR"
            && value.is_some_and(|value| {
                folders
                    .iter()
                    .chain([&codex])
                    .any(|folder| crate::runtime::same_path(folder, Path::new(value)))
            }))
}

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
pub(super) fn whose(machine: &Machine, entry: &J) -> Whose {
    let Some(entry) = entry.as_dict() else {
        return Whose::Other("it is not a settings block".into());
    };
    let text = |key| pyjson::get(entry, key).and_then(J::as_str);
    let known: &[&str] = match text("command") {
        Some(command) if machine.runs_us(command) => &["type", "command", "args", "env"],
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
        Some(J::Dict(env)) => match env
            .iter()
            .find(|(name, value)| !written_by_setup(machine, name, value.as_str()))
        {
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
        // The copy of this change goes at once, so no earlier one goes for it.
        match json::exchange_keeping(app, path, &before, &after, registrations::Copies::All) {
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
            cut::value(data, way).is_some_and(|entry| whose(machine, entry) == Whose::Ours)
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
            let why = match whose(machine, entry) {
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
        let what = match ours(machine, &data, &mine).len() {
            0 => continue,
            1 => format!("its entry in {shown}"),
            more => format!("its {more} entries in {shown}"),
        };
        let app = mine[0].app;
        plan.step(group, what, move || {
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
/// `path`, and removes the lock's file.
///
/// Two programs never hold it at once because of that. Whoever opened the
/// file before it went gets the lock only once this one lets go, looks for
/// the file then, and gives up. Windows removes no file that somebody has
/// open, so there it goes afterwards, and only if nobody waits for it.
pub(super) fn locked(
    path: &Path,
    client: &str,
    change: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    use crate::setup::files::{LOCK_NAME, TransactionLock};
    let lock = TransactionLock::acquire_for(path, client).map_err(|why| why.to_string())?;
    let done = change();
    let file = path.with_file_name(LOCK_NAME);
    if cfg!(windows) {
        drop(lock);
        let _ = std::fs::remove_file(file);
    } else {
        let _ = std::fs::remove_file(file);
        drop(lock);
    }
    done
}

/// Whether an earlier run kept a settings file under `name`, or left one
/// there when it was stopped.
pub(super) fn is_copy(name: &str) -> bool {
    name.contains(".bak-pseudolife-")
        || name.contains(".bak-20")
        || name.starts_with(".client-native-backup-")
        || name.starts_with(".client-native-pending-")
}

/// Every file of the user's that this command changes.
fn changed_files(machine: &Machine) -> Vec<PathBuf> {
    let claude = registrations::claude_config_dir();
    let mut files = vec![
        claude.join("settings.json"),
        claude.join("plugins").join("installed_plugins.json"),
        claude.join("plugins").join("known_marketplaces.json"),
        registrations::codex_home().join("config.toml"),
        registrations::codex_home().join("hooks.json"),
        machine.home.join(".gemini").join("settings.json"),
    ];
    let desktop = json::claude_desktop().unwrap_or_default();
    files.extend(desktop.into_iter().flatten().map(|place| place.path));
    files.extend(json::antigravity().ok().map(|place| place.path));
    files.extend(json::claude_registration().ok().map(|place| place.path));
    files.extend(instruction_files(machine).map(|(path, _)| path));
    files
}

/// The folders in which a change of one of `files` leaves its copy: the
/// file's own, and that of the file behind it where it is a link.
fn copy_folders(files: &[PathBuf]) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = Vec::new();
    for file in files {
        let behind = std::fs::read_link(file).ok().map(|target| {
            std::fs::canonicalize(file)
                .map(crate::cli::connect::paths::strip_verbatim)
                .unwrap_or_else(|_| file.with_file_name(target))
        });
        for folder in [Some(file), behind.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|file| file.parent())
        {
            if !folders
                .iter()
                .any(|known| crate::runtime::same_path(known, folder))
            {
                folders.push(folder.to_owned());
            }
        }
    }
    folders.sort();
    folders
}

/// Windows replaces a file with two renames. A run that was stopped between
/// them left the file without its name: what it held is in the copy alone,
/// and the new file still waits. The copy does not say which file it was.
fn halfway(folder: &Path, copy: &str) -> Option<String> {
    let run = copy.strip_prefix(".client-native-backup-")?;
    let held = folder.join(copy).join("previous");
    let waits = [
        folder.join(format!(".client-native-pending-{run}")),
        folder.join(copy).join("pending"),
    ]
    .into_iter()
    .find(|path| path.symlink_metadata().is_ok())?;
    held.symlink_metadata().ok()?;
    Some(format!(
        "a change to one of the files in {} was stopped half-way. {} is that file as it was before. If it is missing from that folder, move it back there under its name. Then delete {} and run this again",
        folder.display(),
        held.display(),
        waits.display()
    ))
}

/// The copies that earlier runs of the installer and of `connect` kept of
/// the user's settings. They hold the user's own lines, so they stay.
fn copies(machine: &Machine, plan: &mut Plan) {
    let mut files = changed_files(machine);
    // Setup keeps copies of its own files there as well.
    files.push(
        registrations::codex_home()
            .join("pseudolife")
            .join("connection.json"),
    );
    let mut places = Vec::new();
    for folder in copy_folders(&files) {
        let copies: Vec<String> = std::fs::read_dir(&folder)
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
            .filter(|name| is_copy(name))
            .collect();
        for why in copies.iter().filter_map(|copy| halfway(&folder, copy)) {
            plan.refuse(why);
        }
        if !copies.is_empty() {
            let shown = if folder == machine.home {
                "your home folder".to_owned()
            } else {
                machine.shown(&folder)
            };
            places.push(format!("{shown} ({})", copies.len()));
        }
    }
    if !places.is_empty() {
        plan.stays(
            "Copies",
            format!(
                "earlier copies of your settings in {}. They are named *.bak-* and .client-native-*. They can hold old logins, so delete them once you do not need them",
                places.join(", ")
            ),
        );
    }
}

/// The hooks that a release of ours wrote into an app's settings: each
/// command, and the time limits that it was written with.
pub(super) struct Shipped<'a> {
    machine: &'a Machine,
    commands: Vec<(String, Vec<Option<u64>>)>,
}

/// What the hooks of the installers run, after the program's name.
const HOOK_MODES: [(&str, u64); 5] = [
    ("briefing --hook-json", 15),
    ("briefing --hook-json --coordination", 5),
    ("prompt-hook", 5),
    ("episode-start", 5),
    ("episode-end", 5),
];

impl<'a> Shipped<'a> {
    /// The hooks that installers wrote themselves, before the plugin did
    /// that. Only the hooks for Codex were written with a time limit.
    pub(super) fn new(machine: &'a Machine, codex: bool) -> Self {
        const SCRIPT: &str = include_str!("../../../../../ops/install-hook.sh");
        let line = |name: &str| {
            let start = format!("{name}=\"");
            SCRIPT
                .lines()
                .find_map(|line| line.trim_start().strip_prefix(start.as_str()))
                .and_then(|rest| rest.rfind('"').map(|end| rest[..end].to_owned()))
                .unwrap_or_default()
        };
        let mut found = Self {
            machine,
            commands: Vec::new(),
        };
        let with = |limit| {
            let mut limits = vec![None];
            limits.extend(codex.then_some(Some(limit)));
            limits
        };
        for (mode, limit) in HOOK_MODES {
            let docker = if mode == "prompt-hook" {
                "docker exec -i pseudolife-mcp-daemon "
            } else {
                "docker exec pseudolife-mcp-daemon "
            };
            let limits = with(limit);
            found.add(format!("pseudolife-mcp {mode}"), &limits);
            if !mode.starts_with("episode") {
                found.add(format!("{docker}pseudolife-mcp {mode}"), &limits);
            }
        }
        let discipline = line("DISCIPLINE_LINE");
        let earlier = discipline
            .strip_suffix(" with used_ids.")
            .map(|start| format!("{start}."));
        for text in [Some(discipline), earlier, Some(line("COORDINATION_LINE"))]
            .into_iter()
            .flatten()
            .filter(|text| !text.is_empty())
        {
            for command in ["echo", "Write-Output"] {
                found.add(format!("{command} '{text}'"), &with(5));
            }
        }
        found
    }

    pub(super) fn add(&mut self, command: String, limits: &[Option<u64>]) {
        self.commands.push((command, limits.to_vec()));
    }

    /// The time limits that `command` was written with, when it is ours.
    fn limits(&self, command: &str) -> Option<&[Option<u64>]> {
        let known = |command: &str| {
            self.commands
                .iter()
                .find(|(ours, _)| ours == command)
                .map(|(_, limits)| limits.as_slice())
        };
        const NO_LIMIT: &[Option<u64>] = &[None];
        known(command).or_else(|| {
            // Claude Code without the plugin got the program by its path,
            // with forward slashes, without `.exe` and without a time limit.
            let (program, mode) = command.split_once(' ')?;
            let path = Path::new(program);
            let ours = path.is_absolute()
                && (self.machine.runs_us(program)
                    || self
                        .machine
                        .runs_us(&format!("{program}{}", std::env::consts::EXE_SUFFIX)));
            known(&format!("pseudolife-mcp {mode}"))
                .filter(|_| ours)
                .map(|_| NO_LIMIT)
        })
    }

    /// Whether the hook is one that we wrote, with nothing changed in it.
    fn wrote(&self, hook: &Dict) -> bool {
        const KEYS: [&str; 4] = ["type", "command", "commandWindows", "timeout"];
        let text = |key| pyjson::get(hook, key).map(J::as_str);
        let Some(Some(limits)) = text("command").map(|command| self.limits(command?)) else {
            return false;
        };
        hook.iter().all(|(key, _)| KEYS.contains(&key.as_str()))
            && text("type") == Some(Some("command"))
            && text("commandWindows")
                .is_none_or(|command| command.is_some_and(|c| self.limits(c).is_some()))
            && limits
                .iter()
                .any(|limit| match (limit, pyjson::get(hook, "timeout")) {
                    (None, None) => true,
                    (Some(limit), Some(J::Int(set))) => *set == limit.to_string(),
                    _ => false,
                })
    }

    /// Whether the hook has to do with us, whoever wrote it.
    fn concerns(&self, hook: &Dict) -> bool {
        pyjson::get(hook, "command")
            .and_then(J::as_str)
            .is_some_and(|command| self.limits(command).is_some() || mentions_us(command))
    }
}

/// The hooks in `data` that are ours, as ways to cut: a whole group where
/// nothing else is in it, and the whole event where nothing else is in that.
/// With them the place (event, group, handler) of each one, and of every
/// foreign hook that comes after one in its event.
pub(super) struct Hooks {
    pub ways: Vec<Vec<At>>,
    pub places: Vec<(String, usize, usize)>,
    pub moved: Vec<(String, usize, usize)>,
    /// How many name us and are not as we wrote them.
    pub changed: usize,
}

pub(super) fn hooks(data: &J, shipped: &Shipped) -> Hooks {
    let mut found = Hooks {
        ways: Vec::new(),
        places: Vec::new(),
        moved: Vec::new(),
        changed: 0,
    };
    let none = Dict::new();
    let events = data
        .as_dict()
        .and_then(|data| pyjson::get(data, "hooks"))
        .and_then(J::as_dict)
        .unwrap_or(&none);
    for (event, groups) in events {
        let J::List(groups) = groups else { continue };
        let mut ways = Vec::new();
        let mut whole_groups = 0;
        for (g, group) in groups.iter().enumerate() {
            let group = group.as_dict().unwrap_or(&none);
            let handlers = match pyjson::get(group, "hooks") {
                Some(J::List(handlers)) => handlers.as_slice(),
                _ => &[],
            };
            // Our groups hold their hooks alone; a condition is the user's.
            let plain = group.iter().all(|(key, _)| key == "hooks");
            let is =
                |h: usize, test: &dyn Fn(&Dict) -> bool| handlers[h].as_dict().is_some_and(test);
            let mine: Vec<usize> = (0..handlers.len())
                .filter(|h| plain && is(*h, &|hook| shipped.wrote(hook)))
                .collect();
            found.changed += (0..handlers.len())
                .filter(|h| !mine.contains(h) && is(*h, &|hook| shipped.concerns(hook)))
                .count();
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

/// How the plan names hooks that stay because the user changed them.
pub(super) fn changed_hooks(count: usize, shown: &str) -> String {
    format!(
        "{count} hook(s) in {shown} that name Pseudolife (you wrote or changed them). Without Pseudolife they cannot work, so delete them"
    )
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
            let changed = hooks(&data, &Shipped::new(machine, false)).changed;
            if changed > 0 {
                plan.stays(GROUP, changed_hooks(changed, &shown));
            }
            if let Some(why) = chosen(&data, &way(&["extraKnownMarketplaces", MARKETPLACE])) {
                plan.stays(GROUP, chosen_market(&why, &shown));
            }
            if !settings_ways(machine, &data).is_empty() {
                plan.step(GROUP, format!("its settings in {shown}"), move || {
                    rewrite(App::ClaudeCode, &settings, |text| {
                        cut::json_without(text, &settings_ways(machine, &cut::json(text)?))
                    })
                });
            }
        }
        Ok(None) => {}
        Err(why) => plan.stays(GROUP, format!("{shown}, which could not be read: {why}")),
    }
    plugin(machine, plan, GROUP);
    profiles(machine, plan, GROUP);
}

/// The folders in the user's home whose name starts with `start`.
pub(super) fn siblings(machine: &Machine, start: &str) -> Vec<PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(&machine.home)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(start))
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    found.sort();
    found
}

/// The other Claude Code profiles that use us, by name only: this run changes
/// the one that `CLAUDE_CONFIG_DIR` names, or the default one.
fn profiles(machine: &Machine, plan: &mut Plan, group: &'static str) {
    let current = registrations::claude_config_dir();
    for folder in siblings(machine, ".claude") {
        if crate::runtime::same_path(&folder, &current) {
            continue;
        }
        let registration = if folder == machine.home.join(".claude") {
            machine.home.join(".claude.json")
        } else {
            folder.join(".claude.json")
        };
        let held = |path: &Path| read(path).ok().flatten().unwrap_or(J::Null);
        let entry = cut::value(&held(&registration), &way(&["mcpServers", SERVER]))
            .is_some_and(|entry| !matches!(whose(machine, entry), Whose::Other(_)));
        let settings = held(&folder.join("settings.json"));
        let hooks = hooks(&settings, &Shipped::new(machine, false));
        if entry || hooks.changed > 0 || !settings_ways(machine, &settings).is_empty() {
            plan.stays(
                group,
                format!(
                    "your other profile {}, which uses Pseudolife, too. The guide says how to disconnect it: {}",
                    machine.shown(&folder),
                    super::GUIDE
                ),
            );
        }
    }
}

/// What the user chose for our marketplace, which Claude Code records at `way`
/// of `data`: anything but this repository, from its default branch or from a
/// release. The installers write no more than the address.
fn chosen(data: &J, way: &[At]) -> Option<String> {
    let entry = cut::value(data, way)?;
    let Some(source) = entry
        .as_dict()
        .and_then(|entry| pyjson::get(entry, "source"))
        .and_then(J::as_dict)
    else {
        return Some("it names no source".into());
    };
    let text = |key| pyjson::get(source, key).and_then(J::as_str);
    let address = match text("source") {
        Some("github") => "repo",
        Some("git") => "url",
        _ => return Some("it has a source that you chose".into()),
    };
    if !text(address).is_some_and(marketplace::is_ours) {
        return Some("it names another source than this repository".into());
    }
    if let Some((name, _)) = source
        .iter()
        .find(|(name, _)| !["source", address, "ref"].contains(&name.as_str()))
    {
        return Some(format!("its source has a \"{name}\" setting"));
    }
    match pyjson::get(source, "ref")?.as_str() {
        Some(reference) if marketplace::is_release_ref(reference) => None,
        Some(reference) => Some(format!("it follows {reference}, which you chose")),
        None => Some("its \"ref\" is not text".into()),
    }
}

/// How a marketplace of the user's choice is named.
fn chosen_market(why: &str, shown: &str) -> String {
    format!("the marketplace {MARKETPLACE} in {shown} ({why})")
}

/// What is ours in Claude Code's `settings.json`: the connection its hooks
/// use, the hooks of earlier installers, and the plugin's two entries.
fn settings_ways(machine: &Machine, data: &J) -> Vec<Vec<At>> {
    let mut ways: Vec<_> = [URL_KEY, FILE_KEY, TOKEN_KEY]
        .iter()
        .map(|key| way(&["env", key]))
        .collect();
    ways.push(way(&["enabledPlugins", PLUGIN]));
    let market = way(&["extraKnownMarketplaces", MARKETPLACE]);
    if chosen(data, &market).is_none() {
        ways.push(market);
    }
    ways.retain(|way| cut::value(data, way).is_some());
    ways.extend(hooks(data, &Shipped::new(machine, false)).ways);
    ways
}

/// Whether our marketplace stays because of what the user chose for it, in
/// either of the files in which Claude Code records it.
fn market_stays() -> bool {
    let known = registrations::claude_config_dir()
        .join("plugins")
        .join("known_marketplaces.json");
    let settings = crate::cli::connect::paths::claude_settings().ok();
    let chose = |path: &Path, way: &[At]| {
        read(path)
            .ok()
            .flatten()
            .is_some_and(|data| chosen(&data, way).is_some())
    };
    chose(&known, &way(&[MARKETPLACE]))
        || settings.is_some_and(|settings| {
            chose(&settings, &way(&["extraKnownMarketplaces", MARKETPLACE]))
        })
}

/// The plugin as Claude Code installed it: two records, and its folders. A
/// marketplace that stays keeps every file that came from it.
fn plugin<'a>(machine: &'a Machine, plan: &mut Plan<'a>, group: &'static str) {
    let home = registrations::claude_config_dir();
    let root = home.join("plugins");
    let mut records = vec![(
        root.join("installed_plugins.json"),
        way(&["plugins", PLUGIN]),
    )];
    let mut folders = vec![root.join("data").join("pseudolife-memory-pseudolife-mcp")];
    let known = root.join("known_marketplaces.json");
    let market = way(&[MARKETPLACE]);
    let came = vec![
        root.join("cache").join(MARKETPLACE),
        root.join("marketplaces").join(MARKETPLACE),
    ];
    let why = read(&known)
        .ok()
        .flatten()
        .and_then(|data| chosen(&data, &market));
    if let Some(why) = why {
        plan.stays(group, chosen_market(&why, &machine.shown(&known)));
    }
    let stays = market_stays();
    if stays {
        its_files(machine, plan, group, &came);
    } else {
        records.push((known, market));
        folders.extend(came);
    }
    let folders = removable(machine, plan, group, &home, folders);
    let recorded = records.iter().any(|(path, way)| {
        read(path)
            .ok()
            .flatten()
            .is_some_and(|data| cut::value(&data, way).is_some())
    });
    if !recorded && folders.is_empty() {
        return;
    }
    plan.step(
        group,
        format!("its plugin in {}", machine.shown(&root)),
        move || {
            if market_stays() != stays {
                return Err(format!("the marketplace {MARKETPLACE} changed meanwhile"));
            }
            for (path, way) in &records {
                rewrite(App::ClaudeCode, path, |text| {
                    cut::json_without(text, std::slice::from_ref(way))
                })?;
            }
            folders
                .iter()
                .try_for_each(|folder| remove_folder(&home, folder))
        },
    );
}

/// Names the files of a marketplace that stays.
pub(super) fn its_files(
    machine: &Machine,
    plan: &mut Plan,
    group: &'static str,
    folders: &[PathBuf],
) {
    let shown: Vec<_> = folders
        .iter()
        .filter(|folder| folder.symlink_metadata().is_ok())
        .map(|folder| machine.shown(folder))
        .collect();
    if !shown.is_empty() {
        plan.stays(
            group,
            format!(
                "what came from the marketplace {MARKETPLACE}, which stays: {}",
                shown.join(", ")
            ),
        );
    }
}

/// The first link on the way from the folder `within` to `path`, `path`
/// itself included. Whoever made it can have led it to a folder of their own,
/// where a name proves nothing.
pub(super) fn link_to(within: &Path, path: &Path) -> Option<PathBuf> {
    let mut at = within.to_owned();
    path.strip_prefix(within)
        .ok()?
        .components()
        .find_map(|part| {
            at.push(part);
            std::fs::symlink_metadata(&at)
                .is_ok_and(|meta| crate::runtime::redirect(&meta))
                .then(|| at.clone())
        })
}

/// A path without the links in it, also where its last parts are not there
/// yet, and on Windows in one case.
fn resolved(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let real = path.ancestors().find_map(|at| {
        let real = std::fs::canonicalize(at).ok()?;
        // Joining nothing would end the path with a separator.
        match path.strip_prefix(at).ok()? {
            rest if rest.as_os_str().is_empty() => Some(real),
            rest => Some(real.join(rest)),
        }
    });
    let real = real.unwrap_or(path);
    if cfg!(windows) {
        real.to_string_lossy().to_lowercase().into()
    } else {
        real
    }
}

/// The folder that `PSEUDOLIFE_MCP_DATA_DIR` names, where that is another one
/// than our own. Backups go there, also the last one that this run makes, so
/// it counts before it is there, too.
fn users_data() -> Option<PathBuf> {
    std::env::var_os("PSEUDOLIFE_MCP_DATA_DIR").filter(|named| !named.is_empty())?;
    let data = resolved(&crate::cli::update::data_dir());
    (data != resolved(&crate::runtime::home().join(".pseudolife-mcp"))).then_some(data)
}

/// Whether the user's data folder is `folder` or lies in it. Such a folder is
/// never removed.
pub(super) fn holds_data(folder: &Path) -> bool {
    users_data().is_some_and(|data| data.starts_with(resolved(folder)))
}

/// The same, or `folder` lies in the user's data folder. Only the program and
/// its notes are removed there.
pub(super) fn near_data(folder: &Path) -> bool {
    users_data().is_some_and(|data| {
        let folder = resolved(folder);
        data.starts_with(&folder) || folder.starts_with(&data)
    })
}

/// Why a folder stays for that.
pub(super) const NEAR_DATA: &str =
    "it holds the folder that PSEUDOLIFE_MCP_DATA_DIR names, or lies in it";

/// Those of `paths` that are there and ours to remove: no link leads to them,
/// and the user's data folder is not near. The others stay, and are named.
pub(super) fn removable(
    machine: &Machine,
    plan: &mut Plan,
    group: &'static str,
    within: &Path,
    paths: Vec<PathBuf>,
) -> Vec<PathBuf> {
    let (near, ours): (Vec<_>, Vec<_>) = not_through_links(machine, plan, group, within, paths)
        .into_iter()
        .partition(|path| near_data(path));
    for path in near {
        plan.stays(group, format!("{} ({NEAR_DATA})", machine.shown(&path)));
    }
    ours
}

/// Those of `paths` that are there and that no link below the folder `within`
/// leads to. The others stay, and are named.
pub(super) fn not_through_links(
    machine: &Machine,
    plan: &mut Plan,
    group: &'static str,
    within: &Path,
    paths: Vec<PathBuf>,
) -> Vec<PathBuf> {
    let (linked, mine): (Vec<_>, Vec<_>) = paths
        .into_iter()
        .filter(|path| path.symlink_metadata().is_ok())
        .partition(|path| link_to(within, path).is_some());
    let mut links: Vec<_> = linked
        .iter()
        .filter_map(|path| link_to(within, path))
        .collect();
    links.sort();
    links.dedup();
    for link in links {
        plan.stays(
            group,
            format!(
                "{}, and what it leads to (it is a link of yours to another place)",
                machine.shown(&link)
            ),
        );
    }
    mine
}

/// Removes a folder or a file that is ours as a whole and lies below the
/// folder `within`, never through a link, and never near the user's data.
pub(super) fn remove_folder(within: &Path, folder: &Path) -> Result<(), String> {
    if near_data(folder) {
        return Err(format!("{} stays: {NEAR_DATA}", folder.display()));
    }
    remove_program_folder(within, folder)
}

/// The same for a folder of the program, which can lie in the user's data
/// folder, but not hold it.
pub(super) fn remove_program_folder(within: &Path, folder: &Path) -> Result<(), String> {
    if holds_data(folder) {
        return Err(format!("{} stays: {NEAR_DATA}", folder.display()));
    }
    let gone = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    if !folder.starts_with(within) || folder == within {
        return Err(format!(
            "{} is not in {}",
            folder.display(),
            within.display()
        ));
    }
    if let Some(link) = link_to(within, folder) {
        return Err(format!(
            "{} became a link to another place meanwhile",
            link.display()
        ));
    }
    let removed = match std::fs::symlink_metadata(folder) {
        Err(error) if gone(&error) => return Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(folder),
        Ok(_) => std::fs::remove_file(folder),
    };
    match removed {
        Err(error) if !gone(&error) => Err(format!("{}: {error}", folder.display())),
        _ => Ok(()),
    }
}

/// Removes a folder below `within` when nothing is left in it. A link stays:
/// on Windows that call takes a junction, whatever is in the folder behind it.
pub(super) fn remove_empty(within: &Path, folder: &Path) {
    if folder != within
        && folder.starts_with(within)
        && link_to(within, folder).is_none()
        && !holds_data(folder)
    {
        let _ = std::fs::remove_dir(folder);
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

/// Removes the file `path` while it still holds `expected`. It gets a name of
/// its own first, so what an app saves in that moment is not lost. A link is
/// the user's, and stays.
pub(super) fn remove_unchanged(path: &Path, expected: &[u8]) -> Result<(), String> {
    let named = |why: &dyn std::fmt::Display| format!("{}: {why}", path.display());
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(named(&error)),
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let aside = path.with_file_name(format!(
        "{name}.bak-pseudolife-{}",
        uuid::Uuid::new_v4().simple()
    ));
    crate::runtime::rename_retry(path, &aside).map_err(|error| named(&error))?;
    crate::fault::point();
    if registrations::read_optional(&aside)?.as_deref() == Some(expected) {
        return remove_file(&aside);
    }
    // Back to its name, unless the app has made a new file there meanwhile.
    match std::fs::hard_link(&aside, path) {
        Ok(()) => {
            remove_file(&aside)?;
            Err(named(&"it changed meanwhile"))
        }
        Err(_) => Err(named(&format!(
            "it changed meanwhile; what it held is in {}",
            aside.display()
        ))),
    }
}

/// The files that agents read at every start, and whether setup puts an empty
/// line before its block there, as only Codex's step does.
fn instruction_files(machine: &Machine) -> [(PathBuf, bool); 5] {
    let codex = registrations::codex_home();
    [
        (registrations::claude_config_dir().join("CLAUDE.md"), false),
        (codex.join("AGENTS.md"), true),
        (codex.join("AGENTS.override.md"), true),
        (machine.home.join(".gemini").join("GEMINI.md"), false),
        (machine.home.join("AGENTS.md"), false),
    ]
}

/// The memory block in the files that agents read at every start.
fn instructions<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    for (path, separated) in instruction_files(machine) {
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
                // A file that held nothing but the block was made for it.
                match std::fs::metadata(&path) {
                    Ok(meta) if meta.len() == 0 => remove_unchanged(&path, b""),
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
