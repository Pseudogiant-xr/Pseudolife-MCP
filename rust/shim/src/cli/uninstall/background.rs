//! What runs by itself: the extractors' autostarts, under their own names or
//! any other, the scheduled update, and any other job that starts this
//! program for the user.
//!
//! One rule on every system: a job goes if it starts exactly what our tools
//! wrote, whatever its name and whenever it runs. It could only fail without
//! the program. One that starts anything else is the user's; it stays and is
//! named.
use super::{Machine, Plan};
use crate::extractor_shim::restart::{serve_words, systemd_words};
use std::path::{Path, PathBuf};

const GROUP: &str = "Background";

/// Whether a job runs what `extractor-shim install-autostart` or
/// `update --schedule` writes, word for word.
fn our_job(machine: &Machine, words: &[String]) -> bool {
    let Some((program, rest)) = words.split_first() else {
        return false;
    };
    let plain: Vec<&str> = rest.iter().map(String::as_str).collect();
    machine.runs_us(program)
        && (["claude", "codex"]
            .iter()
            .any(|kind| serve_words(rest, kind).is_some())
            // The Python client left the default address out.
            || matches!(plain[..], ["update", "--unattended"]
                | ["update", "--unattended", "--daemon-url", _]))
}

/// The same for the tunnel, which is retired.
fn our_tunnel(machine: &Machine, words: &[String]) -> bool {
    let plain: Vec<&str> = words.iter().skip(1).map(String::as_str).collect();
    words
        .first()
        .is_some_and(|program| machine.runs_us(program))
        && matches!(
            plain[..],
            ["tunnel", "run", "--profile", _]
                | ["tunnel", "run", "--profile", _, "--profile-dir", _]
        )
}

/// Whether a command names this program anywhere, also inside a script.
fn uses_us(machine: &Machine, command: &str) -> bool {
    let any_case = command.to_lowercase();
    let launcher = machine.layout.launcher.to_string_lossy().to_lowercase();
    any_case.contains(&launcher)
        // As PowerShell writes a path with an apostrophe.
        || any_case.contains(&launcher.replace('\'', "''"))
        || command
            .split(|c: char| c.is_whitespace() || "\"'`;&|()<>=".contains(c))
            .filter(|word| word.to_lowercase().contains("pseudolife-mcp"))
            .any(|word| machine.runs_us(word))
}

pub(super) fn add<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    if cfg!(windows) {
        tasks(machine, plan);
    } else if cfg!(target_os = "macos") {
        agents(machine, plan);
    } else {
        units(machine, plan);
    }
}

/// Whose a job is.
#[derive(Debug, PartialEq, Eq)]
enum Job {
    /// It starts exactly what our tools wrote.
    Ours,
    /// It uses this program in another way.
    More,
    Other,
    Unreadable,
}

fn unit_folder(machine: &Machine) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|folder| !folder.is_empty())
        .map_or_else(|| machine.home.join(".config"), PathBuf::from)
        .join("systemd")
        .join("user")
}

/// What a systemd service starts, by its own file and the user's additions
/// to it.
fn unit(machine: &Machine, texts: &[String]) -> Job {
    let starts: Vec<(&str, &str)> = texts
        .iter()
        .flat_map(|text| text.lines())
        .map(str::trim)
        .filter(|line| line.starts_with("Exec"))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value))
        .collect();
    let words = |value: &str| -> Vec<String> {
        systemd_words(value)
            // Unreadable to us, it can still name this program.
            .unwrap_or_else(|| vec![value.to_owned()])
            .into_iter()
            // The installers double what systemd would expand.
            .map(|word| word.replace("%%", "%").replace("$$", "$"))
            .collect()
    };
    match starts.as_slice() {
        [("ExecStart", value)]
            if our_job(machine, &words(value)) || our_tunnel(machine, &words(value)) =>
        {
            Job::Ours
        }
        all if all
            .iter()
            .any(|(_, value)| uses_us(machine, &words(value).join(" "))) =>
        {
            Job::More
        }
        _ => Job::Other,
    }
}

/// Whose the service `name` is. Its file can be gone, and only its timer
/// left, after a run that stopped in the middle.
fn service(machine: &Machine, folder: &Path, name: &str) -> Job {
    let mut texts = match std::fs::read_to_string(folder.join(format!("{name}.service"))) {
        Ok(text) => vec![text],
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Job::Ours,
        Err(_) => return Job::Unreadable,
    };
    texts.extend(
        std::fs::read_dir(folder.join(format!("{name}.service.d")))
            .into_iter()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path()).ok()),
    );
    unit(machine, &texts)
}

fn systemctl(arguments: &[&str]) -> Result<(), String> {
    let mut argv = vec!["systemctl".to_owned(), "--user".to_owned()];
    argv.extend(arguments.iter().map(|word| (*word).to_owned()));
    // A shell without a login session of its own (`su`, some SSH set-ups)
    // does not name the folder through which systemd is reached.
    let mut environment: std::collections::BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    if let Some(folder) = manager()
        && !environment.contains_key("XDG_RUNTIME_DIR")
    {
        environment.insert("XDG_RUNTIME_DIR".into(), folder.display().to_string());
    }
    let (code, said) = crate::cli::update::run_cli(&argv, Some(&environment), 120, false);
    if code == 0 {
        return Ok(());
    }
    Err(said.lines().last().unwrap_or_default().trim().to_owned())
}

/// The folder of the user's own service manager while one runs.
fn manager() -> Option<PathBuf> {
    let folder = match std::env::var_os("XDG_RUNTIME_DIR").filter(|folder| !folder.is_empty()) {
        Some(folder) => PathBuf::from(folder),
        None => {
            #[cfg(unix)]
            let user = rustix::process::geteuid().as_raw();
            #[cfg(not(unix))]
            let user = 0;
            PathBuf::from("/run/user").join(user.to_string())
        }
    };
    folder
        .join("systemd")
        .join("private")
        .exists()
        .then_some(folder)
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The timer that starts the service `stem`, when it starts no other.
fn timer(folder: &Path, stem: &str) -> Option<PathBuf> {
    let path = folder.join(format!("{stem}.timer"));
    let text = std::fs::read_to_string(&path).ok()?;
    let service = format!("{stem}.service");
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("Unit="))
        .all(|unit| unit.trim() == service)
        .then_some(path)
}

fn units<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    let folder = unit_folder(machine);
    let mut services: Vec<PathBuf> = std::fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|kind| kind == "service"))
        .collect();
    // A run that stopped in the middle can leave only the timer.
    let names = crate::cli::update::schedules::NAMES;
    for name in [names.unit, names.client_unit] {
        let service = folder.join(format!("{name}.service"));
        if !service.exists() && timer(&folder, name).is_some() {
            services.push(service);
        }
    }
    services.sort();
    for service in services {
        let shown = machine.shown(&service);
        let name = stem(&service);
        match self::service(machine, &folder, &name) {
            Job::Ours => {}
            Job::More => {
                let clock = match timer(&folder, &name) {
                    Some(_) => format!("{name}.timer "),
                    None => String::new(),
                };
                plan.stays(
                    GROUP,
                    format!(
                        "the service {shown} (it starts something else than Pseudolife's setup wrote, so it is yours). It cannot start Pseudolife any more; to switch it off: systemctl --user disable --now {clock}{name}.service"
                    ),
                );
                continue;
            }
            Job::Other if name.starts_with("pseudolife-") => {
                plan.stays(
                    GROUP,
                    format!("the service {shown} (it does not start this program)"),
                );
                continue;
            }
            Job::Unreadable => {
                plan.stays(
                    GROUP,
                    format!("the service {shown}, which could not be read"),
                );
                continue;
            }
            Job::Other => continue,
        }
        let clock = folder.join(format!("{name}.timer"));
        if clock.exists() && timer(&folder, &name).is_none() {
            plan.stays(
                GROUP,
                format!(
                    "the timer {} (it starts another service)",
                    machine.shown(&clock)
                ),
            );
        }
        for kind in ["service", "timer"] {
            let extra = folder.join(format!("{name}.{kind}.d"));
            if extra.is_dir() {
                plan.stays(
                    GROUP,
                    format!("your additions in {}", machine.shown(&extra)),
                );
            }
        }
        let folder = folder.clone();
        plan.step(GROUP, format!("the service {name}"), move || {
            remove_unit(machine, &folder, &name)
        });
    }
}

/// Stops the service and its timer and removes them, the service's own file
/// last: while it is there, another run knows what else belongs to it.
fn remove_unit(machine: &Machine, folder: &Path, name: &str) -> Result<(), String> {
    if self::service(machine, folder, name) != Job::Ours {
        return Err(format!("the service {name} changed meanwhile"));
    }
    let service = folder.join(format!("{name}.service"));
    let timer = timer(folder, name);
    if timer.is_none() && !service.exists() {
        return Ok(());
    }
    let unit = format!("{name}.service");
    let clock = format!("{name}.timer");
    let mut words = vec!["disable", "--now"];
    if timer.is_some() {
        words.push(&clock);
    }
    if service.exists() {
        words.push(&unit);
    }
    if let Err(why) = systemctl(&words)
        && manager().is_some()
    {
        return Err(format!(
            "the service {name} could not be stopped ({why}). Run systemctl --user {} yourself to see why",
            words.join(" ")
        ));
    }
    crate::fault::point();
    // Without a service manager nothing runs, but its links are still there.
    for link in links(folder, &[&unit, &clock]) {
        super::apps::remove_file(&link)?;
    }
    if let Some(timer) = timer {
        super::apps::remove_file(&timer)?;
        crate::fault::point();
    }
    super::apps::remove_file(&service)?;
    let _ = systemctl(&["daemon-reload"]);
    let _ = systemctl(&["reset-failed", &unit]);
    Ok(())
}

/// The links by which systemd starts `units`.
fn links(folder: &Path, units: &[&str]) -> Vec<PathBuf> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|kind| kind == "wants" || kind == "requires")
        })
        .flat_map(|wants| units.iter().map(move |unit| wants.join(unit)))
        .filter(|path| {
            path.symlink_metadata()
                .is_ok_and(|meta| meta.file_type().is_symlink())
        })
        .collect()
}

/// The words of `ProgramArguments`, and the label, of a LaunchAgent in XML.
fn agent(text: &str) -> Option<(String, Vec<String>)> {
    let plain = |text: &str| {
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    };
    let (_, label) = text.split_once("<key>Label</key>")?;
    let label = label.trim_start().strip_prefix("<string>")?;
    let label = plain(label.split_once("</string>")?.0);
    let (_, words) = text.split_once("<key>ProgramArguments</key>")?;
    let words = words.trim_start().strip_prefix("<array>")?;
    let words = words.split_once("</array>")?.0;
    let words = words
        .split("<string>")
        .skip(1)
        .map(|word| word.split_once("</string>").map(|(word, _)| plain(word)))
        .collect::<Option<_>>()?;
    Some((label, words))
}

/// Whose a LaunchAgent is, with its label. The only ones that a release of
/// ours wrote started the tunnel. `Program` would start something else than
/// the words say.
fn mac_job(machine: &Machine, text: &str) -> Option<(String, Job)> {
    let (label, words) = agent(text)?;
    let program = text
        .split_once("<key>Program</key>")
        .and_then(|(_, rest)| rest.split_once("</string>"))
        .map(|(program, _)| program);
    let job = if our_tunnel(machine, &words) && program.is_none() {
        Job::Ours
    } else if uses_us(
        machine,
        &format!("{} {}", program.unwrap_or_default(), words.join(" ")),
    ) {
        Job::More
    } else {
        Job::Other
    };
    Some((label, job))
}

fn agents<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    let folder = machine.home.join("Library").join("LaunchAgents");
    let whose = move |path: &Path| mac_job(machine, &std::fs::read_to_string(path).ok()?);
    #[cfg(unix)]
    let user = rustix::process::geteuid().as_raw();
    #[cfg(not(unix))]
    let user = 0;
    let mut files: Vec<PathBuf> = std::fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|kind| kind == "plist"))
        .collect();
    files.sort();
    for path in files {
        let (label, job) = whose(&path).unwrap_or_else(|| (String::new(), Job::Unreadable));
        if job == Job::More {
            plan.stays(
                GROUP,
                format!(
                    "the job {} (it starts something else than Pseudolife's setup wrote, so it is yours). It cannot start Pseudolife any more; to switch it off: launchctl bootout gui/{user}/{label}",
                    machine.shown(&path)
                ),
            );
            continue;
        }
        if job != Job::Ours {
            if stem(&path).contains("pseudolife") {
                let why = if job == Job::Other {
                    "it does not start this program"
                } else {
                    "it could not be read"
                };
                plan.stays(GROUP, format!("the job {} ({why})", machine.shown(&path)));
            }
            continue;
        }
        plan.step(GROUP, format!("the job {label}"), move || {
            if whose(&path) != Some((label.clone(), Job::Ours)) {
                return Ok(());
            }
            let job = format!("gui/{user}/{label}");
            let run = |verb: &str| {
                let argv = ["launchctl", verb, &job].map(str::to_owned);
                crate::cli::update::run_cli(&argv, None, 60, false)
            };
            // A job that is not loaded cannot be stopped, and need not be.
            let (stopped, said) = run("bootout");
            if stopped != 0 && run("print").0 == 0 {
                let why = said.lines().last().unwrap_or_default().trim();
                return Err(format!(
                    "the job {label} could not be stopped ({why}). Run launchctl bootout {job} yourself to see why"
                ));
            }
            crate::fault::point();
            super::apps::remove_file(&path)
        });
    }
}

/// How a scheduled task of ours is taken away.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Task {
    Extractor(&'static str),
    Update,
    /// It uses this program in another way.
    More,
    /// It has our name and does not start this program.
    Named,
    Other,
}

fn task(machine: &Machine, name: &str, xml: &str) -> Task {
    use crate::cli::update::schedules::{one_action, own_launcher, task_text};
    use crate::extractor_shim::restart::native_registration;
    let ours = |program: &Path| machine.runs_us(&program.to_string_lossy());
    for kind in ["claude", "codex"] {
        if one_action(xml)
            && native_registration(xml, kind).is_some_and(|found| ours(&found.launcher))
        {
            return Task::Extractor(kind);
        }
    }
    if own_launcher(xml).is_some_and(|program| ours(&program)) {
        return Task::Update;
    }
    if uses_us(machine, &task_text(xml)) {
        Task::More
    } else if named_like_us(name) {
        Task::Named
    } else {
        Task::Other
    }
}

fn named_like_us(name: &str) -> bool {
    name.to_lowercase().starts_with("pseudolife")
}

/// The step that shows why a task cannot be read.
fn look_at(name: &str) -> String {
    format!(
        "Run Export-ScheduledTask -TaskName '{}' in PowerShell to see why",
        name.replace('\'', "''")
    )
}

/// The names under which our tools register their tasks.
fn task_names() -> [&'static str; 5] {
    let names = crate::cli::update::schedules::NAMES;
    [
        "Pseudolife Claude Shim",
        "Pseudolife Codex Shim",
        "Pseudolife Sonnet Shim",
        names.task,
        names.client_task,
    ]
}

fn tasks<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    use crate::cli::update::schedules::{Definition, windows_removal_refused, windows_tasks};
    let all = match windows_tasks(&task_names()) {
        Ok(all) => all,
        Err(why) => {
            return plan.refuse(format!(
                "{why}, so nobody can tell what starts Pseudolife by itself here. Run Get-ScheduledTask in PowerShell to see why, then run this again"
            ));
        }
    };
    for (name, definition) in all {
        let remove = format!("remove it: schtasks /Delete /TN \"{name}\"");
        let xml = match definition {
            Definition::Xml(xml) => xml,
            // Windows gives every account its own right to look, and names a
            // task once for the whole computer.
            Definition::Hidden => {
                plan.stays(
                    GROUP,
                    format!(
                        "the scheduled task '{name}', which Windows does not show to this account. It belongs to another account of this computer, or was set up as administrator. If it is yours, open PowerShell with Run as administrator and {remove}"
                    ),
                );
                continue;
            }
            Definition::Unreadable if named_like_us(&name) => {
                plan.refuse(format!(
                    "the scheduled task '{name}' could not be read, so nobody can tell what it starts. {}, then run this again",
                    look_at(&name)
                ));
                continue;
            }
            Definition::Unreadable => {
                plan.stays(
                    GROUP,
                    format!(
                        "the scheduled task '{name}', which could not be read. If it starts Pseudolife, {remove}"
                    ),
                );
                continue;
            }
        };
        match task(machine, &name, &xml) {
            Task::Other => {}
            Task::More => plan.stays(
                GROUP,
                format!(
                    "the scheduled task '{name}' (it starts something else than Pseudolife's setup wrote, so it is yours). It cannot start Pseudolife any more; to {remove}"
                ),
            ),
            Task::Named => plan.stays(
                GROUP,
                format!(
                    "the scheduled task '{name}' (it does not start this program). If you do not need it, {remove}"
                ),
            ),
            found => {
                // Before anything goes: a task set up from an elevated shell
                // can only be removed from one.
                if let Some(why) = windows_removal_refused(&name) {
                    plan.refuse(why);
                }
                plan.step(GROUP, format!("the scheduled task '{name}'"), move || {
                    remove_task(machine, &name, &found)
                });
            }
        }
    }
}

fn remove_task(machine: &Machine, name: &str, planned: &Task) -> Result<(), String> {
    use crate::cli::update::schedules::{Definition, windows_tasks};
    let now = windows_tasks(&[name])?
        .into_iter()
        .find(|(other, _)| other == name);
    match now {
        None => return Ok(()),
        Some((_, Definition::Xml(xml))) => {
            if task(machine, name, &xml) != *planned {
                return Err(format!("the scheduled task '{name}' changed meanwhile"));
            }
        }
        Some(_) => {
            return Err(format!(
                "the scheduled task '{name}' could not be read. {}",
                look_at(name)
            ));
        }
    }
    if let Task::Extractor(kind) = planned {
        // It also stops the program that the task started.
        return crate::extractor_shim::remove_autostart(kind, name);
    }
    let argv = ["schtasks", "/Delete", "/F", "/TN", name].map(str::to_owned);
    match crate::cli::update::run_cli(&argv, None, 30, false) {
        (0, _) => Ok(()),
        _ => Err(format!(
            "the scheduled task '{name}' could not be removed. Run schtasks /Delete /TN \"{name}\" /F yourself to see why"
        )),
    }
}

#[cfg(test)]
#[path = "background_tests.rs"]
pub(super) mod tests;
