//! The extractor shim autostart step of the client ladder.
//!
//! An install with the `claude-*` or `openai-*` extractor modes registered a
//! shim autostart: a systemd user unit on Linux, a scheduled task on Windows
//! (no other platform has one).
//!
//! A native registration runs the stable launcher, which starts the newest
//! runtime, but the shim it already started keeps the runtime it started on
//! until something restarts it. So after the shim step this step restarts
//! each registered native shim that runs an older runtime than the launcher
//! now starts, through the registration's own service manager or task, and
//! checks that it answers (`crate::extractor_shim::restart`). That restart
//! is the only change it makes to a registration on the launcher: it writes
//! no settings, registers nothing, enables nothing and starts nothing that
//! was not running.
//!
//! The one registration edit it makes is to a native registration that
//! runs a numbered runtime directly (a hand `install-autostart` before
//! #2217 registered the runtime it ran from), which never follows an update
//! and stops starting once the prune removes its runtime (the prune keeps
//! it until then). It is moved onto the launcher: the same name,
//! arguments, settings file, trigger, principal and enabled state, only
//! the program changed (`restart::repoint`), then restarted like any other
//! when its shim runs. Nothing else changes, and one this shell may not
//! change (a task an elevated shell registered) keeps its note and command.
//!
//! A Python-client install registered one that runs `ops/shim_autostart.py
//! run <kind>` under Python, which an update that moves the machine to the
//! native client leaves in place. For that runner this step names the one
//! native command that moves it (`extractor-shim install-autostart`, which
//! stops the Python shim, registers the native one under the same name with
//! the settings both runners read from `<checkout>/ops/.env`, checks that it
//! serves and puts everything back when it does not). Moving it inside the
//! update is left out on purpose: an update without a person never changes
//! the engine (maintainer ruling, 20 November 2026), a handed-off update
//! cannot tell which it is, and the move has effects nobody chose (it enables
//! a disabled unit, replaces the pre-rename Sonnet task).
use super::{Output, registration_text, result};
use crate::extractor_shim::restart::{
    self, NativeRegistration, Outcome, Plan, quoted_command, systemd_words,
};
use crate::runtime::Layout;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The default registration names, as `extractor-shim install-autostart`
/// and the Python-era installers write them.
const REGISTRATIONS: [(&str, &str, &str); 2] = [
    (
        "claude",
        "Pseudolife Claude Shim",
        "pseudolife-sonnet-shim.service",
    ),
    (
        "codex",
        "Pseudolife Codex Shim",
        "pseudolife-codex-shim.service",
    ),
];

/// What a registration's definition says it runs.
#[derive(Debug, PartialEq)]
pub enum Registered {
    Disabled,
    /// Exactly the Python-era runner, `<python> <repo>/ops/shim_autostart.py
    /// run <kind>`: its settings live in `<repo>/ops/.env`.
    PythonRunner {
        repo: PathBuf,
    },
    /// Another Python-era form (the runner in a shape not recognised
    /// exactly, or a shim script with its values on its command line).
    PythonOther,
    /// The registration `install-autostart` writes, recognised exactly.
    Native(NativeRegistration),
    ModelFlags,
    Other,
}

/// Classifies a `systemctl --user cat` unit or a `schtasks /XML` task.
pub fn classify(text: &str, kind: &str) -> Registered {
    if text
        .to_ascii_lowercase()
        .contains("<enabled>false</enabled>")
    {
        return Registered::Disabled;
    }
    if let Some(repo) = unit_runner_repo(text, kind).or_else(|| task_runner_repo(text, kind)) {
        return Registered::PythonRunner { repo };
    }
    let action = action_text(text);
    if action.contains("shim_autostart.py")
        || ["claude", "codex", "sonnet"]
            .iter()
            .any(|k| action.contains(&format!("{k}_shim.py")))
    {
        return Registered::PythonOther;
    }
    if let Some(native) = restart::native_registration(text, kind) {
        return Registered::Native(native);
    }
    if action.contains("--model") || action.contains("-Model") {
        return Registered::ModelFlags;
    }
    Registered::Other
}

fn python_interpreter(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or("");
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    // `python`, `pythonw`, `python3`, `python3.13`: autostart.ps1's own rule.
    stem.strip_prefix("python")
        .is_some_and(|rest| rest == "w" || rest.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

/// `<repo>/ops/shim_autostart.py` (or with backslashes, as the Windows
/// installer wrote it) for an absolute `<repo>`, on any host.
fn runner_repo(script: &str) -> Option<PathBuf> {
    let repo = script
        .strip_suffix("/ops/shim_autostart.py")
        .or_else(|| script.strip_suffix("\\ops\\shim_autostart.py"))?;
    let bytes = repo.as_bytes();
    let absolute = repo.starts_with('/')
        || repo.starts_with("\\\\")
        || (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":\\");
    absolute.then(|| PathBuf::from(repo))
}

/// What a registration runs, without its description: a task's XML minus
/// `<Description>`, or a unit's `ExecStart=` lines.
fn action_text(text: &str) -> String {
    if let Some(start) = text.find("<Task") {
        let mut rest = text[start..].to_owned();
        while let (Some(a), Some(b)) = (rest.find("<Description>"), rest.find("</Description>")) {
            if b < a {
                break;
            }
            rest.replace_range(a..b + "</Description>".len(), "");
        }
        format!("{}{rest}", &text[..start])
    } else {
        text.lines()
            .filter(|l| l.trim().starts_with("ExecStart="))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The unit `ops/install-*shim-autostart.sh` wrote:
/// `ExecStart="<python>" "<repo>/ops/shim_autostart.py" run <kind> --foreground`.
fn unit_runner_repo(text: &str, kind: &str) -> Option<PathBuf> {
    let starts: Vec<_> = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("ExecStart="))
        .collect();
    let [start] = starts.as_slice() else {
        return None;
    };
    let words = systemd_words(start)?;
    match words.as_slice() {
        [python, script, run, provider, foreground]
            if python_interpreter(python)
                && run == "run"
                && provider == kind
                && foreground == "--foreground" =>
        {
            runner_repo(script)
        }
        _ => None,
    }
}

/// The task `ops/install-*shim-autostart.ps1` registered: `powershell.exe`
/// running an encoded command whose start info is
/// `FileName = '<python>'` and `Arguments = '"<repo>\ops\shim_autostart.py" run <kind>'`.
/// `registration_text` appends the decoded command to the task XML.
fn task_runner_repo(text: &str, kind: &str) -> Option<PathBuf> {
    let quoted = |prefix: &str| -> Option<String> {
        let found: Vec<_> = text
            .lines()
            .filter_map(|l| l.trim().strip_prefix(prefix))
            .collect();
        let [value] = found.as_slice() else {
            return None;
        };
        let inner = value.strip_prefix('\'')?.strip_suffix('\'')?;
        // PowerShell doubles a single quote inside a single-quoted string.
        if inner.replace("''", "").contains('\'') {
            return None;
        }
        Some(inner.replace("''", "'"))
    };
    let python = quoted("$psi.FileName = ")?;
    let arguments = quoted("$psi.Arguments = ")?;
    if !python_interpreter(&python) || !text.contains("System.Diagnostics.ProcessStartInfo") {
        return None;
    }
    let rest = arguments.strip_prefix('"')?;
    let (script, tail) = rest.split_once('"')?;
    (tail == format!(" run {kind}"))
        .then(|| runner_repo(script))
        .flatten()
}

/// The native extractor setup that moves `kind`'s Python runner registration
/// with the settings in `<repo>/ops/.env`.
pub fn move_command(launcher: &Path, kind: &str, repo: &Path) -> String {
    let mut words: Vec<String> = vec![
        launcher.display().to_string(),
        "extractor-shim".into(),
        "install-autostart".into(),
        kind.into(),
        "--repo".into(),
        repo.display().to_string(),
        "--native-exe".into(),
        launcher.display().to_string(),
    ];
    // Without --log the native setup writes its default log path into the
    // settings and so replaces the one this install chose. The Python runner
    // ran in the checkout, so a relative path is the checkout's.
    if let Some(log) =
        crate::extractor_shim::configured_setting(&repo.join("ops/.env"), kind, "LOG")
    {
        let log = if log.starts_with("~/") || Path::new(&log).is_absolute() {
            log
        } else {
            repo.join(&log).display().to_string()
        };
        words.extend(["--log".into(), log]);
    }
    quoted_command(&words)
}

/// The note for a registration pinned to `runtime` that could not be moved
/// onto the launcher, and so was left as it was.
fn pinned_unmoved(
    kind: &str,
    name: &str,
    runtime: &Path,
    command: &str,
    failure: &restart::RepointFailure,
) -> String {
    let (cause, command) = match failure {
        // A task only an elevated shell may change: the same command run
        // there moves it.
        restart::RepointFailure::Locked(line) => (
            line.as_str(),
            format!(
                "{command} from Windows PowerShell opened with Run as administrator from the Start menu"
            ),
        ),
        restart::RepointFailure::Other(cause) => (cause.as_str(), command.to_owned()),
    };
    if runtime.is_file() {
        format!(
            "{kind}: extractor autostart '{name}' runs the numbered runtime {} directly and could not be moved onto the launcher ({cause}), so an update cannot move its shim to a newer runtime; to make it follow updates, run {command}",
            runtime.display()
        )
    } else {
        format!(
            "{kind}: extractor autostart '{name}' runs the numbered runtime {}, which is no longer installed, and could not be moved onto the launcher ({cause}), so it will not start again until you run {command}",
            runtime.display()
        )
    }
}

/// What the step's query found under one registration name.
pub enum Query {
    /// Nothing is registered under that name.
    Absent,
    /// The unit (`systemctl --user cat`) or task (`schtasks /Query /XML`).
    Found(Output),
    /// A registration exists but the service manager could not be asked
    /// about it (on Linux: its unit file exists, `systemctl --user` failed).
    Unreadable(String),
}

/// How the step restarts a native registration: the client's runtimes and
/// the restart itself (injected, so tests never touch a real registration).
pub struct Restarts<'a> {
    pub layout: &'a Layout,
    pub restart: &'a dyn Fn(&restart::Request) -> Result<Outcome, restart::Failure>,
    /// Moves a registration that runs a numbered runtime directly onto the
    /// launcher (`restart::repoint`).
    pub repoint: &'a dyn Fn(&restart::RepointRequest) -> Result<(), restart::RepointFailure>,
    /// The address a registration's shim serves, for the report.
    pub address: &'a dyn Fn(&NativeRegistration) -> Option<(String, u16)>,
}

/// The step: reports each default registration, and with `restarts`
/// restarts each native one that runs an older runtime than the launcher
/// now starts. `launcher` is the stable launcher when it is the native
/// client's; the command a Python runner note names runs it.
pub fn check_autostart(
    query: &dyn Fn(&str, &str, &str) -> Query,
    launcher: Option<&Path>,
    launcher_path: &Path,
    restarts: Option<&Restarts>,
) -> Value {
    let mut notes = Vec::new();
    let mut failures = Vec::new();
    let mut lines = Vec::new();
    let mut restarted = false;
    let mut registered = 0;
    for (kind, task, unit) in REGISTRATIONS {
        let name = if cfg!(windows) { task } else { unit };
        let output = match query(kind, task, unit) {
            Query::Absent => continue,
            Query::Unreadable(cause) => {
                registered += 1;
                let fix = restarts
                    .map(|r| restart::retry_command(&r.layout.launcher, kind, name))
                    .unwrap_or_else(|| format!("systemctl --user restart {name}"));
                failures.push(format!(
                    "{kind}: the extractor autostart {name} is registered but the service manager could not be asked about it ({cause}), so its shim may still run an older runtime; from your own login session run {fix}"
                ));
                continue;
            }
            Query::Found(output) => output,
        };
        registered += 1;
        let text = registration_text(&output.bytes);
        match classify(&text, kind) {
            Registered::Disabled => notes.push(format!("{kind}: the extractor autostart task is disabled; rerun native extractor setup if it should start at logon")),
            Registered::PythonRunner { repo } => {
                let runner = repo.join("ops/shim_autostart.py");
                notes.push(match launcher {
                    Some(native) => format!(
                        "{kind}: extractor autostart still runs the legacy Python runner ({}); to move it to the native shim with the same settings, run {}",
                        runner.display(),
                        move_command(native, kind, &repo)
                    ),
                    None => format!(
                        "{kind}: extractor autostart still runs the legacy Python runner ({}); once this machine runs the native client (pseudolife-mcp update --clients-only), move it to the native shim with {}",
                        runner.display(),
                        move_command(launcher_path, kind, &repo)
                    ),
                });
            }
            Registered::PythonOther => notes.push(format!("{kind}: extractor autostart still names the legacy Python runner; rerun native extractor setup to migrate it")),
            Registered::ModelFlags => notes.push(format!("{kind}: extractor autostart carries model values on its command line; rerun native extractor setup to read current configuration at logon")),
            Registered::Native(native) => {
                let Some(restarts) = restarts else { continue };
                let mut native = native;
                let mut plan = restart::plan(&native, kind, name, restarts.layout);
                // One that runs a numbered runtime directly is moved onto the
                // launcher first (#2217), when the launcher has a runtime to
                // start; the restart below then moves a running shim.
                if let Plan::Pinned { runtime, command } = &plan {
                    let target = restart::on_launcher(&native, &restarts.layout.launcher);
                    let after = restart::plan(&target, kind, name, restarts.layout);
                    if matches!(after, Plan::Restart { .. }) {
                        let moved = (restarts.repoint)(&restart::RepointRequest {
                            kind,
                            name,
                            registration: &native,
                            launcher: &restarts.layout.launcher,
                        });
                        match moved {
                            Ok(()) => {
                                lines.push(format!(
                                    "{kind}: extractor autostart '{name}' ran the numbered runtime {} directly; it now runs the launcher {}, so it follows updates",
                                    runtime.display(),
                                    restarts.layout.launcher.display()
                                ));
                                native = target;
                                plan = after;
                            }
                            Err(failure) => {
                                notes.push(pinned_unmoved(kind, name, runtime, command, &failure));
                                continue;
                            }
                        }
                    }
                }
                match plan {
                    Plan::Restart { expected, version } => {
                        let outcome = (restarts.restart)(&restart::Request {
                            kind,
                            name,
                            registration: &native,
                            expected: &expected,
                            timeout: restart::DEFAULT_TIMEOUT,
                        });
                        let address = (restarts.address)(&native);
                        let fix = restart::retry_command(&restarts.layout.launcher, kind, name);
                        let line = restart::describe(kind, name, &version, address.as_ref(), &outcome, &fix);
                        match outcome {
                            Err(_) => failures.push(line),
                            Ok(Outcome::Restarted { .. }) => {
                                restarted = true;
                                lines.push(line);
                            }
                            // Left alone on an older runtime: stale, with the
                            // reason and the fix, never a failure.
                            Ok(Outcome::Unowned { .. } | Outcome::Disabled | Outcome::Stale) => {
                                notes.push(line)
                            }
                            Ok(Outcome::NotRunning | Outcome::Current) => lines.push(line),
                        }
                    }
                    // Left pinned only when the launcher has no runtime to
                    // start. A runtime no longer on disk (removed while this
                    // shim was stopped) means it cannot start again.
                    Plan::Pinned { runtime, command } if !runtime.is_file() => notes.push(format!(
                        "{kind}: extractor autostart '{name}' runs the numbered runtime {}, which is no longer installed, so it will not start again until you run {command}",
                        runtime.display()
                    )),
                    Plan::Pinned { runtime, command } => notes.push(format!(
                        "{kind}: extractor autostart '{name}' runs the numbered runtime {} directly, so an update cannot move its shim to a newer runtime; to make it follow updates, run {command}",
                        runtime.display()
                    )),
                    Plan::NoRuntime => failures.push(format!(
                        "{kind}: extractor autostart '{name}' runs the launcher {}, which has no complete native runtime to start; run pseudolife-mcp update --clients-only --reinstall",
                        restarts.layout.launcher.display()
                    )),
                    // A launcher this client did not install: what it starts
                    // is not this update's to know or change.
                    Plan::Foreign => {}
                }
            }
            Registered::Other => {}
        }
    }
    let all: Vec<String> = failures
        .iter()
        .chain(&notes)
        .chain(&lines)
        .cloned()
        .collect();
    let state = if !failures.is_empty() {
        "failed"
    } else if !notes.is_empty() {
        "stale"
    } else if restarted {
        "restarted"
    } else if registered > 0 {
        "current"
    } else {
        "none"
    };
    if !all.is_empty() {
        return serde_json::json!({"state":state,"detail":all.join("; "),"notes":all});
    }
    result(
        state,
        if registered > 0 {
            "registered extractor autostart has no legacy runner or baked model override"
        } else {
            "no extractor autostart task or unit was found"
        },
    )
}
