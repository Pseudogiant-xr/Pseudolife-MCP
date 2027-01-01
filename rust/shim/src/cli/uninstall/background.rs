//! What runs by itself: the extractors' autostarts, under their own names or
//! any other, the scheduled update, and any other job that starts this
//! program for the user.
//!
//! One rule on every system: a job goes if it starts exactly what our tools
//! wrote, whatever its name and whenever it runs. It could only fail without
//! the program. One that starts anything else is the user's; it stays and is
//! named, and so does the whole of one that the user built something on: a
//! link, an addition, another service or timer that needs it.
use super::{Machine, Plan};
use crate::extractor_shim::restart::{serve_words, systemd_words};
use crate::runtime;
use std::path::{Path, PathBuf};

const GROUP: &str = "Background";

/// Whether a job runs what `backup --schedule` writes, word for word.
fn our_backup(machine: &Machine, words: &[String]) -> bool {
    matches!(words, [program, backup, due]
        if backup == "backup" && due == "--due" && machine.runs_us(program))
}

/// Whether a job runs what `extractor-shim install-autostart`,
/// `update --schedule` or `backup --schedule` writes, word for word.
fn our_job(machine: &Machine, words: &[String]) -> bool {
    let Some((program, rest)) = words.split_first() else {
        return false;
    };
    if our_backup(machine, words) {
        return true;
    }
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

/// Returns the scheduled tasks that work on the bank itself, for
/// [`scripts`].
pub(super) fn add<'a>(machine: &'a Machine, plan: &mut Plan<'a>) -> Vec<String> {
    if cfg!(windows) {
        return tasks(machine, plan);
    }
    if cfg!(target_os = "macos") {
        agents(machine, plan);
    } else {
        units(machine, plan);
    }
    Vec::new()
}

/// The tasks `names` run a script of a checkout for the bank, one of them its
/// backup. They go when this command removes the bank's programs, and
/// otherwise go on.
pub(super) fn scripts<'a>(
    machine: &'a Machine,
    plan: &mut Plan<'a>,
    names: Vec<String>,
    bank_goes: bool,
) {
    for name in names {
        if bank_goes {
            add_task(machine, plan, name, Task::Script);
        } else {
            plan.stays(
                GROUP,
                format!("the scheduled task '{name}' (it works on a memory bank, which this command does not remove here). To remove it: schtasks /Delete /TN \"{name}\""),
            );
        }
    }
}

/// The daily backup can have switched on that the user's jobs run while they
/// are logged out. Comes after the jobs, and before the record that says so.
pub(super) fn linger(plan: &mut Plan<'_>) {
    use crate::cli::{backup::job, update::schedules::backup_job};
    if !job::switched_on_linger() || !backup_job::linger_is_on() {
        return;
    }
    plan.step(
        GROUP,
        "that your background jobs run while you are logged out, which the daily backup switched on (it stays on if a job of Pseudolife's stays)",
        || {
            if backup_job::end_linger() {
                return Ok(());
            }
            Err("loginctl could not switch off that your background jobs run while you are logged out. Run loginctl disable-linger yourself to see why".into())
        },
    );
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

/// What a systemd service starts, by its own file.
fn unit(machine: &Machine, text: &str) -> Job {
    let starts: Vec<(&str, &str)> = text
        .lines()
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

/// Whose the service `name` is. Without a file it starts nothing.
fn service(machine: &Machine, folder: &Path, name: &str) -> Job {
    match std::fs::read_to_string(folder.join(format!("{name}.service"))) {
        Ok(text) => unit(machine, &text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Job::Other,
        Err(_) => Job::Unreadable,
    }
}

/// The two links by which our setup has systemd start a service and its timer.
fn own_links(name: &str) -> [PathBuf; 2] {
    [
        Path::new("default.target.wants").join(format!("{name}.service")),
        Path::new("timers.target.wants").join(format!("{name}.timer")),
    ]
}

/// What the user built on the service `name` or on its timer, when they did.
/// Our setup writes two plain files and the links above. With anything else
/// around them nothing of the job is touched.
fn built_on(folder: &Path, name: &str) -> Option<String> {
    let units = [format!("{name}.service"), format!("{name}.timer")];
    let is_unit = |file: Option<&std::ffi::OsStr>| {
        file.is_some_and(|file| units.iter().any(|unit| file == unit.as_str()))
    };
    let list = |folder: &Path| {
        std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .collect::<Vec<_>>()
    };
    let mut files = list(folder);
    files.sort();
    for inner in files.clone() {
        files.extend(list(&inner));
    }
    for path in files {
        let shown = path.strip_prefix(folder).unwrap_or(&path);
        let file = path.file_name();
        let target = std::fs::read_link(&path).ok();
        let leads = target
            .as_ref()
            .is_some_and(|target| is_unit(target.file_name()));
        let own_link = own_links(name).iter().any(|link| link == shown);
        // Another folder can hold a file of the same name.
        let ours = target.as_ref().is_some_and(|target| {
            let target = path.parent().unwrap_or(folder).join(target);
            target.file_name() == file
                && target
                    .parent()
                    .is_some_and(|parent| runtime::same_path(parent, folder))
        });
        if own_link && ours {
            continue;
        }
        let shown = shown.display();
        if own_link && target.is_none() {
            return Some(format!("{shown} is a file of yours"));
        }
        if target.is_some() && (leads || is_unit(file)) {
            return Some(format!("{shown} is a link of yours"));
        }
        let added = |unit: &String| {
            path.parent().and_then(Path::file_name) == Some(format!("{unit}.d").as_ref())
        };
        if units.iter().any(added) {
            return Some(format!("{shown} is an addition of yours"));
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let own = path.parent() == Some(folder) && is_unit(file);
        let other = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with(['#', ';']))
            .filter_map(|line| line.split_once('='))
            .any(|(key, value)| {
                if own {
                    // The timer of our setup starts the service of its name.
                    key.trim() == "Unit" && value.trim() != units[0]
                } else {
                    value
                        .split_whitespace()
                        .any(|word| units.iter().any(|unit| word == unit))
                }
            });
        if other && own {
            return Some(format!("{shown} starts another service"));
        } else if other {
            return Some(format!("{shown} needs it"));
        }
    }
    None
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

/// How a job that stays is named.
fn kept(what: &str, why: &str, off: &str) -> String {
    format!(
        "{what} ({why}). It cannot start Pseudolife without the program; to switch it off: {off}"
    )
}

const CHANGED: &str = "it starts something else than Pseudolife's setup wrote, so it is yours";

fn units<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    let folder = unit_folder(machine);
    let mut names: Vec<(String, bool)> = std::fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|kind| kind == "service"))
        .map(|path| (stem(&path), true))
        .collect();
    let ours = crate::cli::update::schedules::NAMES;
    for name in [ours.unit, ours.client_unit] {
        if !names.iter().any(|(other, _)| other == name)
            && folder.join(format!("{name}.timer")).is_file()
        {
            names.push((name.to_owned(), false));
        }
    }
    names.sort();
    for (name, there) in names {
        let clock = format!("{name}.timer");
        if !there {
            plan.stays(
                GROUP,
                format!(
                    "the timer {} (the service that it starts is gone). To switch it off: systemctl --user disable --now {clock}",
                    machine.shown(&folder.join(&clock))
                ),
            );
            continue;
        }
        let shown = machine.shown(&folder.join(format!("{name}.service")));
        let why = match service(machine, &folder, &name) {
            Job::Ours => built_on(&folder, &name).map(|why| format!("{why}, so all of it stays")),
            Job::More => Some(CHANGED.to_owned()),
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
        };
        if let Some(why) = why {
            let clock = if folder.join(&clock).exists() {
                format!("{clock} ")
            } else {
                String::new()
            };
            let off = format!("systemctl --user disable --now {clock}{name}.service");
            plan.stays(GROUP, kept(&format!("the service {shown}"), &why, &off));
            continue;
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
    let unit = format!("{name}.service");
    let clock = format!("{name}.timer");
    let [service, timer] = [&unit, &clock].map(|file| folder.join(file));
    if service.symlink_metadata().is_err() {
        return Ok(());
    }
    if self::service(machine, folder, name) != Job::Ours || built_on(folder, name).is_some() {
        return Err(format!("the service {name} changed meanwhile"));
    }
    let mut words = vec!["disable", "--now"];
    if timer.exists() {
        words.push(&clock);
    }
    words.push(&unit);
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
    for link in own_links(name) {
        super::apps::remove_file(&folder.join(link))?;
    }
    super::apps::remove_file(&timer)?;
    crate::fault::point();
    super::apps::remove_file(&service)?;
    let _ = systemctl(&["daemon-reload"]);
    let _ = systemctl(&["reset-failed", &unit]);
    Ok(())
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
    let ours = our_tunnel(machine, &words) || our_backup(machine, &words);
    let job = if ours && program.is_none() {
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
        let why = match job {
            Job::More => Some(CHANGED),
            Job::Ours if path.is_symlink() => Some("it is a link of yours"),
            _ => None,
        };
        if let Some(why) = why {
            let what = format!("the job {}", machine.shown(&path));
            let off = format!("launchctl bootout gui/{user}/{label}");
            plan.stays(GROUP, kept(&what, why, &off));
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

/// What the tasks run that the scripts in `ops/` set up: all of it, in parts
/// that only some releases wrote where a part begins with `?`. In it `@` is
/// text within quotes and `#` a number, which those scripts filled in.
const SCRIPTS: [(&str, &[&str]); 4] = [
    // `ops/install-backup-task.ps1`.
    (
        "Pseudolife-MCP daily backup",
        &[
            r#"$log = '@'
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $log) | Out-Null
"==> $(Get-Date -Format s) scheduled backup" | Out-File -Append -FilePath $log
"#,
            r#"?$checkout = '@'
$head = try { git -C $checkout rev-parse --short HEAD 2>$null } catch { $null }
"backup.ps1 from $checkout, checkout HEAD $(if ($head) { $head } else { 'unknown' })" |
    Out-File -Append -FilePath $log
"#,
            r#"?$deadline = (Get-Date).AddSeconds(#)
$ready = $false
while ((Get-Date) -lt $deadline) {
    $global:LASTEXITCODE = 1
    docker exec pseudolife-mcp-postgres pg_isready -q *> $null
    if ($LASTEXITCODE -eq 0) { $ready = $true; break }
    $left = ($deadline - (Get-Date)).TotalMilliseconds
    Start-Sleep -Milliseconds ([Math]::Max(100, [Math]::Min(10000, $left)))
}
if (-not $ready -and # -gt 0) {
    "Docker/Postgres not ready after #s; trying the backup anyway" |
        Out-File -Append -FilePath $log
}
"#,
            r"try { & '@\ops\backup.ps1'",
            "? -OutDir '@'",
            r#" *>> $log }
catch { "FAILED: $_" | Out-File -Append -FilePath $log; exit 1 }"#,
        ],
    ),
    // `ops/install-cache-retention.ps1`, now and in two earlier forms.
    (
        "Pseudolife-MCP Docker cache retention",
        &[
            r"New-Item -ItemType Directory -Force '@' | Out-Null; if (-not (Test-Path -LiteralPath '@\ops\prune-build-cache.ps1' -PathType Leaf)) { ((Get-Date -Format o) + ' ' + 'FAILED: @') | Out-File -Encoding utf8 '@'; exit 2 }; $code = 0; try { & '@\ops\prune-build-cache.ps1' -MaxAgeHours # -MaxUsedSpaceGB # -PruneDanglingImages *>&1 | Out-File -Encoding utf8 '@' } catch { $code = 1; ((Get-Date -Format o) + ' FAILED: ' + $_) | Out-File -Append -Encoding utf8 '@' }; ((Get-Date -Format o) + ' exit ' + $code) | Out-File -Append -Encoding utf8 '@'; exit $code",
        ],
    ),
    (
        "Pseudolife-MCP Docker cache retention",
        &[
            r"New-Item -ItemType Directory -Force '@' | Out-Null; if (-not (Test-Path -LiteralPath '@\ops\prune-build-cache.ps1' -PathType Leaf)) { ((Get-Date -Format o) + ' ' + 'FAILED: @') | Out-File -Encoding utf8 '@'; exit 2 }; & '@\ops\prune-build-cache.ps1' -MaxAgeHours # -MaxUsedSpaceGB # -PruneDanglingImages *>&1 | Out-File -Encoding utf8 '@'; $code = $LASTEXITCODE; ((Get-Date -Format o) + ' exit ' + $code) | Out-File -Append -Encoding utf8 '@'; exit $code",
        ],
    ),
    (
        "Pseudolife-MCP Docker cache retention",
        &[r"& '@\ops\prune-build-cache.ps1' -MaxAgeHours # -MaxUsedSpaceGB #"],
    ),
];

/// Whether the whole of a task's script is what ours wrote under this name.
fn our_script(name: &str, script: &str) -> bool {
    let script = script.replace("\r\n", "\n");
    SCRIPTS
        .iter()
        .filter(|(task, _)| *task == name)
        .any(|(_, parts)| {
            let mut all = String::from(r"(?i)\A");
            for part in *parts {
                let text = part.strip_prefix('?');
                let words = regex::escape(text.unwrap_or(part))
                    // A quote within the text is doubled, in each of the forms
                    // that PowerShell takes for one.
                    .replace('@', r"(?:[^'\u{2018}-\u{201B}\n]|['\u{2018}-\u{201B}]{2})*")
                    .replace(r"\#", "[0-9]+");
                all.push_str(&format!(
                    "(?:{words}){}",
                    if text.is_some() { "?" } else { "" }
                ));
            }
            all.push_str(r"\n?\z");
            regex::Regex::new(&all).is_ok_and(|all| all.is_match(&script))
        })
}

/// How a scheduled task of ours is taken away.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Task {
    Extractor(&'static str),
    /// `update --schedule` or `backup --schedule` wrote it.
    Scheduled,
    /// `ops/install-backup-task.ps1` or `ops/install-cache-retention.ps1`
    /// set it up.
    Script,
    /// It uses this program in another way.
    More,
    /// It has our name and does not start this program.
    Named,
    Other,
}

fn task(machine: &Machine, name: &str, xml: &str) -> Task {
    use crate::cli::update::schedules::{
        one_action, own_backup, own_launcher, powershell_alone, task_text,
    };
    use crate::extractor_shim::restart::native_registration;
    let ours = |program: &Path| machine.runs_us(&program.to_string_lossy());
    for kind in ["claude", "codex"] {
        if one_action(xml)
            && native_registration(xml, kind).is_some_and(|found| ours(&found.launcher))
        {
            return Task::Extractor(kind);
        }
    }
    if own_launcher(xml)
        .or_else(|| own_backup(xml))
        .is_some_and(|program| ours(&program))
    {
        return Task::Scheduled;
    }
    let runs = task_text(xml);
    if powershell_alone(xml).is_some_and(|script| our_script(name, &script)) {
        return Task::Script;
    }
    if uses_us(machine, &runs) {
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
fn task_names() -> [&'static str; 6] {
    let names = crate::cli::update::schedules::NAMES;
    [
        "Pseudolife Claude Shim",
        "Pseudolife Codex Shim",
        "Pseudolife Sonnet Shim",
        names.task,
        names.client_task,
        crate::cli::update::schedules::backup_job::TASK,
    ]
}

fn tasks<'a>(machine: &'a Machine, plan: &mut Plan<'a>) -> Vec<String> {
    use crate::cli::update::schedules::{Definition, windows_tasks};
    #[cfg(test)]
    if super::whole_tests::windows_is_not_asked() {
        return Vec::new();
    }
    let all = match windows_tasks(&task_names()) {
        Ok(all) => all,
        Err(why) => {
            plan.refuse(format!(
                "{why}, so nobody can tell what starts Pseudolife by itself here. Run Get-ScheduledTask in PowerShell to see why, then run this again"
            ));
            return Vec::new();
        }
    };
    let mut scripts = Vec::new();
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
            Task::Script => scripts.push(name),
            Task::More => plan.stays(
                GROUP,
                format!(
                    "the scheduled task '{name}' ({CHANGED}). It cannot start Pseudolife without the program; to {remove}"
                ),
            ),
            Task::Named => plan.stays(
                GROUP,
                format!(
                    "the scheduled task '{name}' (it does not start this program). If you do not need it, {remove}"
                ),
            ),
            found => add_task(machine, plan, name, found),
        }
    }
    scripts
}

fn add_task<'a>(machine: &'a Machine, plan: &mut Plan<'a>, name: String, found: Task) {
    // Before anything goes: a task set up from an elevated shell can only be
    // removed from one.
    if let Some(why) = crate::cli::update::schedules::windows_removal_refused(&name) {
        plan.refuse(why);
    }
    plan.step(GROUP, format!("the scheduled task '{name}'"), move || {
        remove_task(machine, &name, &found)
    });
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
mod tests;
#[cfg(test)]
pub(super) use tests::machine as test_machine;
