//! What runs by itself: the extractors' autostarts, under their own names or
//! any other, the scheduled update, and any other job that starts this
//! program for the user.
//!
//! A job is known by what it starts, not by its name. One that does more
//! than start this program is the user's own; it stays and is named.
use super::{Machine, Plan};
use std::path::{Path, PathBuf};

const GROUP: &str = "Background";

/// The commands of this program that a job of ours runs. A job of the user's
/// can run others.
const VERBS: [&str; 3] = ["extractor-shim", "update", "tunnel"];

/// The lines that our releases wrote into a service or its timer, beside the
/// program, the time and the variables.
const WRITTEN: [&str; 18] = [
    "[Unit]",
    "[Service]",
    "[Timer]",
    "[Install]",
    "After=network-online.target",
    "Type=oneshot",
    "Type=simple",
    "Restart=on-failure",
    "RestartSec=5",
    "RestartSec=60",
    "StandardOutput=null",
    "StandardError=journal",
    "SuccessExitStatus=3 4",
    "UMask=0077",
    "Persistent=true",
    "RandomizedDelaySec=300",
    "WantedBy=default.target",
    "WantedBy=timers.target",
];

/// How the lines begin that name a job of ours.
const TITLES: [&str; 5] = [
    "Description=Native claude extractor CLI shim",
    "Description=Native codex extractor CLI shim",
    "Description=Pseudolife-MCP unattended ",
    "Description=Optional Pseudolife MCP tunnel (",
    "# PseudolifeTunnelOwner:",
];

/// Whether a release of ours wrote each line of the service or timer `text`.
/// With any other line in it the user changed it.
fn as_written(text: &str) -> bool {
    let variables = |value: &str| {
        crate::extractor_shim::restart::systemd_words(value).is_some_and(|words| {
            words
                .iter()
                .all(|word| word.starts_with("PSEUDOLIFE_") || word.starts_with("XDG_DATA_HOME="))
        })
    };
    let daily = |time: &str| {
        let digits: Vec<_> = time.split(':').collect();
        digits.len() == 3
            && digits[2] == "00"
            && digits
                .iter()
                .all(|part| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit()))
    };
    text.lines().map(str::trim_end).all(|line| {
        line.is_empty()
            || WRITTEN.contains(&line)
            || line.starts_with("ExecStart=")
            || TITLES.iter().any(|title| line.starts_with(title))
            || line.strip_prefix("Environment=").is_some_and(variables)
            || line.strip_prefix("OnCalendar=*-*-* ").is_some_and(daily)
    })
}

fn runs_a_job(machine: &Machine, words: &[String]) -> bool {
    matches!(words, [program, verb, ..]
        if machine.runs_us(program) && VERBS.contains(&verb.as_str()))
}

/// Whether a job names this program anywhere.
fn uses_us(machine: &Machine, words: &[String]) -> bool {
    words.iter().any(|word| machine.runs_us(word))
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
    /// It is as an installer of ours wrote it.
    Ours,
    /// It uses this program, and the user wrote or changed it.
    More,
    Other,
}

fn unit_folder(machine: &Machine) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|folder| !folder.is_empty())
        .map_or_else(|| machine.home.join(".config"), PathBuf::from)
        .join("systemd")
        .join("user")
}

/// What the systemd service `text` starts.
fn unit(machine: &Machine, text: &str) -> Job {
    let starts: Vec<(&str, Vec<String>)> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("Exec"))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| {
            let words = crate::extractor_shim::restart::systemd_words(value)
                .unwrap_or_default()
                .into_iter()
                // The installers double what systemd would expand.
                .map(|word| word.replace("%%", "%").replace("$$", "$"))
                .collect();
            (key.trim(), words)
        })
        .collect();
    match starts.as_slice() {
        [("ExecStart", words)] if runs_a_job(machine, words) && as_written(text) => Job::Ours,
        all if all.iter().any(|(_, words)| uses_us(machine, words)) => Job::More,
        _ => Job::Other,
    }
}

/// Whose the service `name` is, with the timer that starts it. One of the
/// two can be gone after a run that stopped in the middle.
fn unit_and_timer(machine: &Machine, folder: &Path, name: &str) -> Job {
    let service = folder.join(format!("{name}.service"));
    let whose = match std::fs::read_to_string(&service) {
        Ok(text) => unit(machine, &text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Job::Ours,
        Err(_) => Job::Other,
    };
    let clock = timer(folder, name).and_then(|path| std::fs::read_to_string(path).ok());
    match whose {
        Job::Ours if clock.is_some_and(|text| !as_written(&text)) => Job::More,
        whose => whose,
    }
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
        match unit_and_timer(machine, &folder, &name) {
            Job::Ours => {}
            Job::More => {
                let clock = match timer(&folder, &name) {
                    Some(_) => format!("{name}.timer "),
                    None => String::new(),
                };
                plan.stays(
                    GROUP,
                    format!(
                        "the service {shown} (you wrote or changed it). It cannot start Pseudolife any more; to switch it off: systemctl --user disable --now {clock}{name}.service"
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
            Job::Other => continue,
        }
        let extra = folder.join(format!("{name}.service.d"));
        if extra.is_dir() {
            plan.stays(
                GROUP,
                format!("your additions in {}", machine.shown(&extra)),
            );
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
    let service = folder.join(format!("{name}.service"));
    if unit_and_timer(machine, folder, name) != Job::Ours {
        return Err(format!("{} changed meanwhile", service.display()));
    }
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
/// ours wrote started the tunnel, which is retired.
fn mac_job(machine: &Machine, text: &str) -> Option<(String, Job)> {
    const KEYS: [&str; 7] = [
        "Label",
        "PseudolifeTunnelOwner",
        "ProgramArguments",
        "RunAtLoad",
        "KeepAlive",
        "SuccessfulExit",
        "ProcessType",
    ];
    let (label, words) = agent(text)?;
    let mut keys = text
        .split("<key>")
        .skip(1)
        .filter_map(|rest| rest.split("</key>").next());
    let job = if runs_a_job(machine, &words)
        && text.contains("<key>PseudolifeTunnelOwner</key>")
        && keys.all(|key| KEYS.contains(&key))
    {
        Job::Ours
    } else if uses_us(machine, &words) {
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
        let (label, job) = whose(&path).unwrap_or_else(|| (String::new(), Job::Other));
        if job == Job::More {
            plan.stays(
                GROUP,
                format!(
                    "the job {} (you wrote or changed it). It cannot start Pseudolife any more; to switch it off: launchctl bootout gui/{user}/{label}",
                    machine.shown(&path)
                ),
            );
            continue;
        }
        if job == Job::Other {
            if stem(&path).contains("pseudolife") {
                plan.stays(
                    GROUP,
                    format!(
                        "the job {} (it does not start this program)",
                        machine.shown(&path)
                    ),
                );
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
    /// It names this program in a way that no installer writes.
    More,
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
    let runs = task_text(xml).to_lowercase();
    let launcher = machine.layout.launcher.to_string_lossy().to_lowercase();
    if runs.contains(&launcher)
        || runs.contains(&launcher.replace('\'', "''"))
        || named_like_us(name)
    {
        Task::More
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

fn tasks<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    use crate::cli::update::schedules::{windows_removal_refused, windows_tasks};
    let all = match windows_tasks() {
        Ok(all) => all,
        Err(why) => {
            return plan.refuse(format!(
                "{why}, so nobody can tell what starts Pseudolife by itself here. Run Get-ScheduledTask in PowerShell to see why, then run this again"
            ));
        }
    };
    for (name, xml) in all {
        let Some(xml) = xml else {
            if named_like_us(&name) {
                plan.refuse(format!(
                    "the scheduled task '{name}' could not be read, so nobody can tell what it starts. {}, then run this again",
                    look_at(&name)
                ));
            } else {
                plan.stays(
                    GROUP,
                    format!(
                        "the scheduled task '{name}', which could not be read. If it starts Pseudolife, remove it: schtasks /Delete /TN \"{name}\""
                    ),
                );
            }
            continue;
        };
        match task(machine, &name, &xml) {
            Task::Other => {}
            Task::More => plan.stays(
                GROUP,
                format!("the scheduled task '{name}' (it does not only start this program). To remove it: schtasks /Delete /TN \"{name}\""),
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
    let now = crate::cli::update::schedules::windows_tasks()?
        .into_iter()
        .find(|(other, _)| other == name);
    match now.map(|(_, xml)| xml.map(|xml| task(machine, name, &xml))) {
        None => return Ok(()),
        Some(None) => {
            return Err(format!(
                "the scheduled task '{name}' could not be read. {}",
                look_at(name)
            ));
        }
        Some(Some(now)) if now == *planned => {}
        Some(_) => return Err(format!("the scheduled task '{name}' changed meanwhile")),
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
