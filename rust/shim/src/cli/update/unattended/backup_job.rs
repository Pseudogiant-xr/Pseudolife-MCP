//! The daily backup's entry in this computer's scheduler: a systemd user
//! timer, a Windows scheduled task or a macOS LaunchAgent. It wakes every
//! hour and runs `pseudolife-mcp backup --due`, which returns at once while
//! the last good backup is less than a day old. So a run missed because the
//! computer was off, or Docker was not up yet, is made up the same way
//! everywhere.
use super::*;

const UNIT: &str = "pseudolife-backup";
/// How PowerShell's arguments hold a script, for the tests of `uninstall`.
#[cfg(test)]
pub(crate) fn encoded(script: &str) -> String {
    wrapper_arguments(script)
}
pub(crate) const TASK: &str = "Pseudolife Backup";
const AGENT: &str = "org.pseudolife.backup";
/// Said by the timer and by the Windows task, and so by none that somebody
/// else made under the same name.
const SAID: &str = "Pseudolife-MCP daily backup";
/// In the job's command, and in none from before there was a job.
const DUE: &str = "--due";

/// What the job needs from the shell that sets it up, beside [`LAYOUT`]: a
/// scheduler starts it with a bare environment, in which Docker can be on no
/// PATH or behind another socket.
pub(super) const DOCKER: &[&str] = &[
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CONFIG",
    "DOCKER_CERT_PATH",
    "DOCKER_TLS_VERIFY",
];
/// How the Windows task starts its program without a window.
pub(super) const HEADLESS: &str = "--headless ";

/// The job in the scheduler, as it is now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    /// It is there, enabled, and runs the installed client.
    Active,
    /// It is there and somebody disabled it.
    Disabled,
    /// It is there but does not run, or runs a client that has moved.
    Stale,
    /// It is there, and this login cannot ask whether it runs.
    Unseen,
    Absent,
    /// Somebody else's entry has its name.
    Foreign,
}

/// What `install` did.
pub(crate) struct Installed {
    /// Where the job is, for one line to the user.
    pub place: String,
    /// The job starts later or less often than it should: why, and the fix.
    pub caveat: Option<String>,
    /// This run let the user's jobs go on after logout (Linux).
    pub linger_enabled: bool,
}

fn run(args: &[&str]) -> (i32, String) {
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    seams::run_cli(&args, None, 30, false)
}

fn launcher() -> Result<String> {
    let binary = crate::lifecycle::native_update_binary().map_err(|_| {
        UpdateError::usage(
            "the installed pseudolife-mcp client could not be found, so nothing was scheduled; install it with the installer, or set PSEUDOLIFE_SHIM_LAUNCHER to its launcher",
        )
    })?;
    let binary = binary.to_str().ok_or_else(|| {
        UpdateError::usage("the client's path must be UTF-8; nothing was scheduled")
    })?;
    checked(binary).map(str::to_owned)
}

/// An update that leaves the clients alone can meet an older one, which would
/// answer every hourly run with a usage error.
fn runs_the_job(launcher: &str) -> Result<()> {
    let (code, said) = run(&[launcher, "backup", "--help"]);
    if code == 0 && said.contains("--due") {
        return Ok(());
    }
    Err(UpdateError::usage(if code == 0 {
        "the installed pseudolife-mcp client is older than this step and cannot run it; update the client first: pseudolife-mcp update --clients-only (it also sets this job up)".to_owned()
    } else {
        let said = said.trim().lines().last().unwrap_or("it said nothing");
        format!("the installed client {launcher} does not run ({said})")
    }))
}

pub(super) fn job(launcher: &str) -> Vec<String> {
    [launcher, "backup", DUE].map(str::to_owned).into()
}

/// The variables the job carries, with the full path of the docker program
/// where the scheduler's PATH may not have it.
fn carried(docker: Option<&Path>) -> Vec<(&'static str, String)> {
    let mut found: Vec<(&'static str, String)> = LAYOUT
        .iter()
        .chain(DOCKER)
        .filter_map(|key| {
            let value = std::env::var(key).ok().filter(|value| !value.is_empty())?;
            Some((*key, value))
        })
        .collect();
    let named = std::env::var("PSEUDOLIFE_DOCKER")
        .ok()
        .filter(|value| !value.is_empty());
    let resolved = docker
        .filter(|_| cfg!(unix) || named.is_some())
        .and_then(Path::to_str)
        .map(str::to_owned);
    if let Some(program) = resolved.or(named) {
        found.push(("PSEUDOLIFE_DOCKER", program));
    }
    found
}

fn backup_service(argv: &[String], environment: &[(&str, String)]) -> Result<String> {
    let mut body = String::from(
        "[Unit]\nDescription=Pseudolife-MCP daily backup\n\n[Service]\nType=oneshot\n",
    );
    for (key, value) in environment {
        body.push_str(&format!(
            "Environment={}\n",
            unit_quote(&format!("{key}={value}"), false)?
        ));
    }
    body.push_str(&format!("ExecStart={}\n", exec_line(argv)?));
    Ok(body)
}

const BACKUP_TIMER: &str = "[Unit]\nDescription=Pseudolife-MCP daily backup (checks every hour whether one is due)\n\n[Timer]\nOnCalendar=hourly\nPersistent=true\nRandomizedDelaySec=300\n\n[Install]\nWantedBy=timers.target\n";

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn agent_body(argv: &[String], environment: &[(&str, String)], log: &str) -> Result<String> {
    let mut body = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n",
    );
    body.push_str(&format!(
        "  <key>Label</key>\n  <string>{AGENT}</string>\n  <key>ProgramArguments</key>\n  <array>\n"
    ));
    for argument in argv {
        body.push_str(&format!(
            "    <string>{}</string>\n",
            xml(checked(argument)?)
        ));
    }
    body.push_str("  </array>\n");
    if !environment.is_empty() {
        body.push_str("  <key>EnvironmentVariables</key>\n  <dict>\n");
        for (key, value) in environment {
            body.push_str(&format!(
                "    <key>{key}</key>\n    <string>{}</string>\n",
                xml(checked(value)?)
            ));
        }
        body.push_str("  </dict>\n");
    }
    let log = xml(checked(log)?);
    body.push_str(&format!(
        "  <key>RunAtLoad</key>\n  <true/>\n  <key>StartInterval</key>\n  <integer>3600</integer>\n  <key>ProcessType</key>\n  <string>Background</string>\n  <key>StandardOutPath</key>\n  <string>{log}</string>\n  <key>StandardErrorPath</key>\n  <string>{log}</string>\n</dict>\n</plist>\n"
    ));
    Ok(body)
}

fn agent_path() -> PathBuf {
    seams::home()
        .join("Library/LaunchAgents")
        .join(format!("{AGENT}.plist"))
}

/// launchd's name for this user's login session.
fn agent_domain() -> Result<String> {
    let (code, uid) = run(&["id", "-u"]);
    let uid = uid.trim();
    if code != 0 || uid.is_empty() || !uid.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UpdateError::usage(
            "could not read this user's id (`id -u`); nothing was scheduled",
        ));
    }
    Ok(format!("gui/{uid}"))
}

/// The action of the Windows task. `conhost --headless` gives the hourly run
/// a console without a window, which would otherwise flash on the desktop.
fn backup_action(argv: &[String], environment: &[(&str, String)]) -> Result<(String, String)> {
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let host = format!(r"{system}\System32\conhost.exe");
    let inner = if environment.is_empty() {
        format!("{} {}", windows_quote(&argv[0])?, windows_arguments(argv)?)
    } else {
        format!(
            "{} {}",
            windows_quote(&windows_powershell()?)?,
            wrapper_arguments(&windows_wrapper(environment, argv)?)
        )
    };
    Ok((host, format!("{HEADLESS}{inner}")))
}

fn backup_registration(executable: &str, arguments: &str) -> Result<String> {
    let name = powershell_literal(TASK)?;
    Ok(format!(
        "{}$ErrorActionPreference='Stop';{}if($lock){{[Console]::Out.WriteLine((Format-TaskLock $lock));exit {TASK_LOCKED}}};$there=Get-ScheduledTask -TaskPath '\\' -TaskName {name} -ErrorAction SilentlyContinue;if($there -and \"$($there.Description)\" -notlike '{SAID}*'){{exit {TASK_FOREIGN}}};$action=New-ScheduledTaskAction -Execute {} -Argument {};$trigger=New-ScheduledTaskTrigger -Once -At (Get-Date).Date -RepetitionInterval (New-TimeSpan -Hours 1);$settings=New-ScheduledTaskSettingsSet -StartWhenAvailable -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew -ExecutionTimeLimit (New-TimeSpan -Hours 6);$principal=New-ScheduledTaskPrincipal -UserId ([System.Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Limited;Register-ScheduledTask -TaskName {name} -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Description '{SAID}' -Force | Out-Null",
        task_lock_functions(),
        lock_read(TASK)?,
        powershell_literal(executable)?,
        powershell_literal(arguments)?,
    ))
}

fn name_taken(place: &str) -> UpdateError {
    UpdateError::usage(format!(
        "{place} was not made by Pseudolife, so it stays and nothing was scheduled; give it another name first"
    ))
}

/// Where somebody else's entry of the job's name is, if there is one.
pub(crate) fn foreign() -> Option<String> {
    if cfg!(windows) {
        let code = run_windows_script(&task_read()).ok()?.0;
        return (code == TASK_FOREIGN).then(|| format!("the scheduled task '{TASK}'"));
    }
    let files = if cfg!(target_os = "macos") {
        vec![(agent_path(), DUE)]
    } else {
        let dir = systemd_dir();
        vec![
            (dir.join(format!("{UNIT}.service")), DUE),
            (dir.join(format!("{UNIT}.timer")), SAID),
        ]
    };
    foreign_file(&files)
}

/// The first of these files that is there without its mark. One that cannot
/// be read is not known to be ours.
fn foreign_file(files: &[(PathBuf, &str)]) -> Option<String> {
    files.iter().find_map(|(path, mark)| {
        let ours = match fs::read(path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).contains(mark),
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        };
        (!ours).then(|| path.display().to_string())
    })
}

/// Put the job into this computer's scheduler, replacing an earlier one of
/// its own.
pub(crate) fn install(docker: Option<&Path>) -> Result<Installed> {
    let launcher = launcher()?;
    runs_the_job(&launcher)?;
    let argv = job(&launcher);
    let environment = carried(docker);
    if cfg!(windows) {
        let (executable, arguments) = backup_action(&argv, &environment)?;
        let (code, output) = run_windows_script(&backup_registration(&executable, &arguments)?)?;
        if code == TASK_FOREIGN {
            return Err(name_taken(&format!("the scheduled task '{TASK}'")));
        }
        if code != 0 {
            return Err(registration_failure(code, &output));
        }
        return Ok(Installed {
            place: format!("the scheduled task '{TASK}'"),
            caveat: None,
            linger_enabled: false,
        });
    }
    if let Some(place) = foreign() {
        return Err(name_taken(&place));
    }
    if cfg!(target_os = "macos") {
        return install_agent(&argv, &environment);
    }
    install_units(
        &systemd_dir(),
        UNIT,
        &backup_service(&argv, &environment)?,
        BACKUP_TIMER,
        |args| seams::run_cli(args, None, 30, false),
    )?;
    let (linger_enabled, caveat) = enable_linger();
    Ok(Installed {
        place: format!("the systemd user timer {UNIT}.timer"),
        caveat,
        linger_enabled,
    })
}

fn install_agent(argv: &[String], environment: &[(&str, String)]) -> Result<Installed> {
    let log = seams::data_dir().join("backup-job.log");
    let body = agent_body(argv, environment, &log.to_string_lossy())?;
    let (path, domain) = (agent_path(), agent_domain()?);
    // launchd opens the log itself, and cannot make its folder.
    fs::create_dir_all(seams::data_dir())?;
    atomic_unit(&path, body.as_bytes())?;
    let shown = path.to_string_lossy().into_owned();
    run(&["launchctl", "bootout", &format!("{domain}/{AGENT}")]);
    run(&["launchctl", "enable", &format!("{domain}/{AGENT}")]);
    let loaded = run(&["launchctl", "bootstrap", &domain, &shown]).0 == 0;
    Ok(Installed {
        place: format!("the LaunchAgent {shown}"),
        caveat: (!loaded).then(|| "it starts the next time you log in to this Mac".to_owned()),
        linger_enabled: false,
    })
}

fn user() -> Option<String> {
    let (code, name) = run(&["id", "-un"]);
    let name = name.trim();
    (code == 0 && !name.is_empty()).then(|| name.to_owned())
}

fn lingers(user: &str) -> bool {
    let (code, shown) = run(&["loginctl", "show-user", user, "--property=Linger"]);
    code == 0 && shown.trim() == "Linger=yes"
}

/// Whether this user's jobs run while nobody is logged in.
pub(crate) fn linger_is_on() -> bool {
    cfg!(target_os = "linux") && user().is_some_and(|user| lingers(&user))
}

/// Take that back, unless a unit of ours is still there, whoever changed it.
/// Whether it is off now.
pub(crate) fn end_linger() -> bool {
    if systemd_dir().join(format!("{UNIT}.service")).exists() || others_need_linger() {
        return true;
    }
    run(&["loginctl", "--no-ask-password", "disable-linger"]).0 == 0
}

/// Let this user's jobs run while nobody is logged in. Whether this run
/// switched it on, and what to say when it could not.
fn enable_linger() -> (bool, Option<String>) {
    let Some(user) = user() else {
        return (false, None);
    };
    if lingers(&user) {
        return (false, None);
    }
    let switched = run(&["loginctl", "--no-ask-password", "enable-linger", &user]).0 == 0;
    if switched && lingers(&user) {
        return (true, None);
    }
    (
        false,
        Some(format!(
            "it runs only while you are logged in, because this system did not allow background jobs for your user; to change that, run: sudo loginctl enable-linger {user}"
        )),
    )
}

/// Whether another unit of ours (an update timer, an extractor shim) still
/// needs to run while nobody is logged in.
fn others_need_linger() -> bool {
    fs::read_dir(systemd_dir()).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with("pseudolife")
                && !name.starts_with(UNIT)
                && (name.ends_with(".service") || name.ends_with(".timer"))
        })
    })
}

/// Take the job out of the scheduler; whether one was there. `linger`: this
/// job switched it on, so it goes too when nothing else of ours needs it.
pub(crate) fn remove(linger: bool) -> Result<bool> {
    if cfg!(windows) {
        return remove_task();
    }
    if foreign().is_some() {
        return Ok(false);
    }
    if cfg!(target_os = "macos") {
        let path = agent_path();
        let there = path.exists();
        run(&[
            "launchctl",
            "bootout",
            &format!("{}/{AGENT}", agent_domain()?),
        ]);
        remove_file(&path)?;
        return Ok(there);
    }
    let dir = systemd_dir();
    let files = [".timer", ".service"].map(|kind| dir.join(format!("{UNIT}{kind}")));
    if !files.iter().any(|file| file.exists()) {
        return Ok(false);
    }
    if run(&[
        "systemctl",
        "--user",
        "disable",
        "--now",
        &format!("{UNIT}.timer"),
    ])
    .0 != 0
    {
        return Err(UpdateError::usage(
            "systemctl --user could not switch the backup timer off, so it is still there; check your user systemd session and run --unschedule again",
        ));
    }
    for file in &files {
        remove_file(file)?;
    }
    run(&["systemctl", "--user", "daemon-reload"]);
    if linger && !others_need_linger() {
        run(&["loginctl", "--no-ask-password", "disable-linger"]);
    }
    Ok(true)
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// The exit code of [`task_read`] when the task is not registered.
const TASK_ABSENT: i32 = 10;
/// The exit code of [`task_read`] when the task is disabled.
const TASK_OFF: i32 = 11;
/// The exit code of a script that found somebody else's task of this name.
const TASK_FOREIGN: i32 = 12;

fn task_read() -> String {
    format!(
        "$t=Get-ScheduledTask -TaskPath '\\' -TaskName '{TASK}' -ErrorAction SilentlyContinue;if(-not $t){{exit {TASK_ABSENT}}};if(\"$($t.Description)\" -notlike '{SAID}*'){{exit {TASK_FOREIGN}}};if(\"$($t.State)\" -eq 'Disabled'){{exit {TASK_OFF}}};foreach($a in $t.Actions){{[Console]::Out.WriteLine(\"$($a.Execute) $($a.Arguments)\")}};exit 0"
    )
}

fn remove_task() -> Result<bool> {
    let (code, output) = run_windows_script(&task_read())?;
    if code == TASK_ABSENT || code == TASK_FOREIGN {
        return Ok(false);
    }
    if code != 0 && code != TASK_OFF {
        return Err(UpdateError::usage(script_failure(
            code,
            &output,
            "Task Scheduler could not be asked for the backup task; nothing was removed. Run --unschedule again",
        )));
    }
    let (code, output) = run_windows_script(&windows_removal_check(TASK)?)?;
    if code != 0 {
        return Err(UpdateError::usage(script_failure(
            code,
            &output,
            "could not check who owns the backup task; nothing was removed. Run --unschedule again",
        )));
    }
    if run(&["schtasks", "/Delete", "/F", "/TN", TASK]).0 != 0 {
        return Err(UpdateError::usage(format!(
            "Task Scheduler did not remove '{TASK}'; to see its reason, run: schtasks /Delete /TN \"{TASK}\" /F"
        )));
    }
    Ok(true)
}

/// Whether the job is in the scheduler and can run.
pub(crate) fn standing() -> Standing {
    if !cfg!(windows) && foreign().is_some() {
        return Standing::Foreign;
    }
    let Ok(launcher) = launcher() else {
        return Standing::Stale;
    };
    let runs_it = |text: &str| {
        if text.contains(&launcher) || text.contains("-EncodedCommand") {
            Standing::Active
        } else {
            Standing::Stale
        }
    };
    if cfg!(windows) {
        return match run_windows_script(&task_read()) {
            Ok((0, output)) => runs_it(&output),
            Ok((TASK_FOREIGN, _)) => Standing::Foreign,
            Ok((TASK_ABSENT, _)) => Standing::Absent,
            Ok((TASK_OFF, _)) => Standing::Disabled,
            _ => Standing::Stale,
        };
    }
    let (file, loaded, disabled, unseen) = if cfg!(target_os = "macos") {
        let (loaded, disabled) = agent_domain().map_or((false, false), |domain| {
            let loaded = run(&["launchctl", "print", &format!("{domain}/{AGENT}")]).0 == 0;
            let (code, listed) = run(&["launchctl", "print-disabled", &domain]);
            (loaded, code == 0 && agent_disabled(&listed, AGENT))
        });
        (agent_path(), loaded, disabled, false)
    } else {
        let timer = format!("{UNIT}.timer");
        let (code, said) = run(&["systemctl", "--user", "is-enabled", &timer]);
        let disabled = ["disabled", "masked"].contains(&said.trim());
        // After `su` or `sudo`, or in a cron job, the login has no way to the
        // user's systemd, where the timer can run all the same. The link that
        // switching it on makes tells it from a job that was never finished.
        let linked = systemd_dir().join("timers.target.wants").join(&timer);
        let unseen = code != 0
            && !disabled
            && linked.symlink_metadata().is_ok()
            && run(&["systemctl", "--user", "show", "--property=Version"]).0 != 0;
        (
            systemd_dir().join(format!("{UNIT}.service")),
            code == 0,
            disabled,
            unseen,
        )
    };
    match fs::read_to_string(&file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Standing::Absent,
        _ if disabled => Standing::Disabled,
        _ if unseen => Standing::Unseen,
        Ok(body) if loaded => {
            let quoted = unit_quote(&launcher, true).unwrap_or_default();
            if body.contains(&quoted) || body.contains(&xml(&launcher)) {
                Standing::Active
            } else {
                Standing::Stale
            }
        }
        _ => Standing::Stale,
    }
}

/// Whether `launchctl print-disabled` lists the agent `label` as disabled;
/// older systems say `true` for it.
fn agent_disabled(listed: &str, label: &str) -> bool {
    listed.lines().any(|line| {
        line.trim()
            .strip_prefix(&format!("\"{label}\" => "))
            .is_some_and(|state| state == "disabled" || state == "true")
    })
}

/// The label in a property list whose `<string>` tags are taken out.
fn agent_label(text: &str) -> Option<&str> {
    let (_, rest) = text.split_once("<key>Label</key>")?;
    rest.split_whitespace().next()
}

/// Whether a scheduler's `text` runs a backup of ours: the client's own
/// command, or one of the checkout's scripts, which must still be there (a
/// job whose checkout is gone makes no backup).
fn runs_our_backup(text: &str) -> bool {
    use std::sync::LazyLock;
    static COMMAND: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"pseudolife-mcp(?:\.exe)?["']?\s+["']?backup\b(.*)"#).expect("valid")
    });
    static SCRIPT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#""([^"]*backup\.(?:sh|ps1))"|'([^']*backup\.(?:sh|ps1))'|([^\s"'<>=;&|]*backup\.(?:sh|ps1))"#,
        )
        .expect("valid")
    });
    static FOLDER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"\bcd\s+(?:"([^"]+)"|'([^']+)'|([^\s;&|]+))"#).expect("valid")
    });
    if COMMAND.captures(text).is_some_and(|found| {
        let rest = &found[1];
        !rest.contains("--schedule") && !rest.contains("--unschedule")
    }) {
        return true;
    }
    let first = |found: &regex::Captures<'_>| {
        (1..=3).find_map(|group| found.get(group).map(|m| m.as_str().to_owned()))
    };
    let folder = FOLDER.captures(text).and_then(|found| first(&found));
    SCRIPT.captures_iter(text).any(|found| {
        let Some(script) = first(&found) else {
            return false;
        };
        let expand = |path: &str| {
            let home = seams::home();
            match path.strip_prefix("~/").or(path.strip_prefix("$HOME/")) {
                Some(rest) => home.join(rest),
                None => PathBuf::from(path),
            }
        };
        let script = expand(&script);
        // cron starts in the home folder.
        let script = match &folder {
            Some(folder) => expand(folder).join(script),
            None => seams::home().join(script),
        };
        fs::read(script)
            .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains("pseudolife_memory"))
    })
}

/// A crontab's lines that are commands.
fn crontab_runs_ours(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .any(|line| !line.starts_with('#') && runs_our_backup(line))
}

/// A backup of this bank that something else already runs on a schedule, as
/// a person would look for it. Only what this user may read is seen.
pub(crate) fn other() -> Option<String> {
    if cfg!(windows) {
        return other_task();
    }
    let (code, crontab) = run(&["crontab", "-l"]);
    if code == 0 && crontab_runs_ours(&crontab) {
        return Some("a line in your crontab".to_owned());
    }
    if cfg!(target_os = "macos") {
        // One that is switched off keeps its file.
        let listed = agent_domain().map_or_else(
            |_| String::new(),
            |domain| run(&["launchctl", "print-disabled", &domain]).1,
        );
        let runs =
            |_: &str, text: &str| !agent_disabled(&listed, agent_label(text).unwrap_or_default());
        return [
            seams::home().join("Library/LaunchAgents"),
            PathBuf::from("/Library/LaunchAgents"),
            PathBuf::from("/Library/LaunchDaemons"),
        ]
        .iter()
        .find_map(|dir| scheduled_file(dir, "plist", AGENT, &runs));
    }
    let mut system = vec![PathBuf::from("/etc/crontab")];
    if let Ok(entries) = fs::read_dir("/etc/cron.d") {
        system.extend(entries.flatten().map(|entry| entry.path()));
    }
    for path in system {
        if fs::read_to_string(&path).is_ok_and(|text| crontab_runs_ours(&text)) {
            return Some(path.display().to_string());
        }
    }
    let enabled = |whose: &str, stem: &str| {
        let timer = format!("{stem}.timer");
        run(&["systemctl", whose, "is-enabled", "--quiet", &timer]).0 == 0
    };
    [
        (systemd_dir(), "--user"),
        (PathBuf::from("/etc/systemd/user"), "--user"),
        (PathBuf::from("/etc/systemd/system"), "--system"),
    ]
    .iter()
    .find_map(|(dir, whose)| scheduled_file(dir, "service", UNIT, &|stem, _| enabled(whose, stem)))
}

/// A unit or agent file other than the job's own that runs a backup and is `enabled`.
fn scheduled_file(
    dir: &Path,
    extension: &str,
    own: &str,
    enabled: &dyn Fn(&str, &str) -> bool,
) -> Option<String> {
    fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        let stem = path.file_stem()?.to_str()?.to_owned();
        if path.extension()?.to_str()? != extension {
            return None;
        }
        // A property list has each argument in an element of its own.
        let text = fs::read_to_string(&path)
            .ok()?
            .replace("</string>", " ")
            .replace("<string>", " ");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        // The name alone does not make it ours.
        if stem == own && text.contains(DUE) {
            return None;
        }
        (runs_our_backup(&text) && enabled(&stem, &text)).then(|| path.display().to_string())
    })
}

/// Every enabled task whose action, decoded, names a backup of ours; one
/// line each: the task's name, a tab, the action.
const TASKS_READ: &str = "foreach($t in Get-ScheduledTask){if(\"$($t.State)\" -eq 'Disabled' -or ($t.TaskName -eq 'Pseudolife Backup' -and \"$($t.Description)\" -like 'Pseudolife-MCP daily backup*')){continue};foreach($a in $t.Actions){$x=\"$($a.Execute) $($a.Arguments)\";if($x -match '-e[a-z]*\\s+([A-Za-z0-9+/=]{40,})'){try{$x+=' '+[Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($Matches[1]))}catch{}};if($x -match 'backup\\.(ps1|sh)|pseudolife-mcp'){[Console]::Out.WriteLine($t.TaskName+\"`t\"+($x -replace '\\s+',' '))}}};exit 0";

fn other_task() -> Option<String> {
    let (code, output) = run_windows_script(TASKS_READ).ok()?;
    if code != 0 {
        return None;
    }
    output.lines().find_map(|line| {
        let (name, action) = line.split_once('\t')?;
        runs_our_backup(action).then(|| format!("the scheduled task '{name}'"))
    })
}

#[cfg(test)]
#[path = "backup_job_tests.rs"]
mod tests;
