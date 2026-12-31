//! Restarting a registered native extractor shim onto the runtime its
//! stable launcher now starts.
//!
//! A client update installs a new numbered runtime behind the stable
//! launcher, but an extractor shim that its autostart started keeps running
//! the runtime it started on until something restarts it. This module
//! recognises the registration `install-autostart` wrote (a systemd user
//! unit on Linux, a scheduled task on Windows), decides whether its running
//! shim is older than the launcher's current runtime, and restarts it
//! through that same service manager or task, then checks that the
//! restarted shim answers. It never writes settings, registers, enables or
//! starts anything that was not running: a registration that is stopped or
//! disabled already starts the new runtime at its next start.
pub(crate) use super::config::{RerunLine, move_rerun_line};
use super::{autostart, config};
use crate::runtime::{self, Layout};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// The registration name `install-autostart` uses when none is given.
pub(crate) fn default_name(kind: &str) -> &'static str {
    match (cfg!(windows), kind) {
        (true, "claude") => "Pseudolife Claude Shim",
        (true, _) => "Pseudolife Codex Shim",
        (false, "claude") => "pseudolife-sonnet-shim.service",
        (false, _) => "pseudolife-codex-shim.service",
    }
}

/// The health-wait budget `install-autostart` uses by default.
pub(crate) const DEFAULT_TIMEOUT: u32 = 90;

/// What a native registration runs: the launcher and the shim's own
/// arguments, `[kind, "--env-file", <file>, ("--repo", <dir>)?,
/// ("--receipt-dir", <dir>)?]`, exactly as `install-autostart` writes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeRegistration {
    pub launcher: PathBuf,
    pub serve: Vec<String>,
    /// A task's `S4U` principal, which a re-registration must keep.
    pub logon: Option<String>,
}

impl NativeRegistration {
    pub(crate) fn env_file(&self) -> PathBuf {
        PathBuf::from(&self.serve[2])
    }

    fn value(&self, flag: &str) -> Option<&str> {
        self.serve
            .windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
    }
}

/// The native registration in a `systemctl --user cat` unit or a
/// `schtasks /Query /XML` task, recognised positively: anything but the
/// exact shape `install-autostart` writes is not one.
pub(crate) fn native_registration(text: &str, kind: &str) -> Option<NativeRegistration> {
    if text.contains("<Task") {
        task_registration(text, kind)
    } else {
        unit_registration(text, kind)
    }
}

/// `extractor-shim <kind> --env-file <file> [--repo <dir>] [--receipt-dir
/// <dir>]`, the serve arguments `install-autostart` registers, in its order.
pub(crate) fn serve_words(words: &[String], kind: &str) -> Option<Vec<String>> {
    let [shim, provider, env_flag, env_file, rest @ ..] = words else {
        return None;
    };
    if shim != "extractor-shim" || provider != kind || env_flag != "--env-file" {
        return None;
    }
    let mut rest = rest;
    let mut serve = vec![provider.clone(), env_flag.clone(), env_file.clone()];
    for flag in ["--repo", "--receipt-dir"] {
        if let [given, value, tail @ ..] = rest
            && given == flag
        {
            serve.extend([given.clone(), value.clone()]);
            rest = tail;
        }
    }
    (rest.is_empty() && serve.iter().all(|w| !w.is_empty())).then_some(serve)
}

fn absolute_text(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with("\\\\")
        || (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":\\")
}

/// The unit `autostart.sh` writes: one `ExecStart=` of quoted words.
fn unit_registration(text: &str, kind: &str) -> Option<NativeRegistration> {
    let starts: Vec<_> = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("ExecStart="))
        .collect();
    let [start] = starts.as_slice() else {
        return None;
    };
    // `autostart.sh` doubles `%` and `$`, which systemd would expand.
    let words: Vec<String> = systemd_words(start)?
        .into_iter()
        .map(|w| w.replace("%%", "%").replace("$$", "$"))
        .collect();
    let (launcher, rest) = words.split_first()?;
    if !absolute_text(launcher) {
        return None;
    }
    Some(NativeRegistration {
        launcher: PathBuf::from(launcher),
        serve: serve_words(rest, kind)?,
        logon: None,
    })
}

/// systemd's word splitting for the forms the installers wrote: words
/// separated by spaces, each optionally double-quoted with backslash
/// escapes. Anything else (an unterminated quote) is not split.
pub(crate) fn systemd_words(line: &str) -> Option<Vec<String>> {
    let mut words = vec![];
    let mut chars = line.trim().chars().peekable();
    while let Some(&c) = chars.peek() {
        if c == ' ' || c == '\t' {
            chars.next();
            continue;
        }
        let mut word = String::new();
        if c == '"' {
            chars.next();
            loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => word.push(chars.next()?),
                    other => word.push(other),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ' ' || c == '\t' {
                    break;
                }
                word.push(c);
                chars.next();
            }
        }
        words.push(word);
    }
    Some(words)
}

/// The characters PowerShell accepts as a single-quote delimiter.
pub(crate) fn powershell_quote_char(c: char) -> bool {
    matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}')
}

/// `ConvertTo-QuotedLiteralBody`: each quote character doubled.
fn quoted_body(value: &str) -> String {
    let mut body = String::new();
    for c in value.chars() {
        if powershell_quote_char(c) {
            body.push(c);
        }
        body.push(c);
    }
    body
}

/// The inverse of [`quoted_body`], refusing a lone quote character (the
/// literal would have ended there).
fn unquoted_body(body: &str) -> Option<String> {
    let mut value = String::new();
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if powershell_quote_char(c) && chars.next_if_eq(&c).is_none() {
            return None;
        }
        value.push(c);
    }
    Some(value)
}

/// `Get-NativeTaskCode` in `autostart.ps1`, with LF line ends.
fn native_task_code(executable: &str, arguments: &str, runtime_exe: Option<&str>) -> String {
    let metadata = runtime_exe
        .map(|r| format!("$runtimeExe = '{}'\n", quoted_body(r)))
        .unwrap_or_default();
    format!(
        "{metadata}$psi = New-Object System.Diagnostics.ProcessStartInfo\n$psi.FileName = '{}'\n$psi.Arguments = '{}'\n$psi.UseShellExecute = $false\n$psi.CreateNoWindow = $true\n$process = [System.Diagnostics.Process]::Start($psi)\n$process.WaitForExit()\nexit $process.ExitCode",
        quoted_body(executable),
        quoted_body(arguments)
    )
}

/// The value of `<name>` in a task's XML, when it occurs exactly once.
fn xml_element<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    if text.matches(&open).count() != 1 {
        return None;
    }
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&close)?;
    Some(&text[start..end])
}

/// The task `autostart.ps1` registers: PowerShell running the generated
/// wrapper as an encoded command, byte for byte `Get-NativeTaskCode`'s
/// output for the launcher and the quoted serve arguments.
fn task_registration(text: &str, kind: &str) -> Option<NativeRegistration> {
    let command = xml_element(text, "Command")?.trim();
    let program = command.rsplit(['\\', '/']).next()?.to_ascii_lowercase();
    if !["powershell.exe", "pwsh.exe"].contains(&program.as_str()) {
        return None;
    }
    // Exactly the arguments `autostart.ps1` registers.
    let encoded = xml_element(text, "Arguments")?
        .trim()
        .strip_prefix("-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand ")?;
    if encoded.is_empty()
        || !encoded
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
    {
        return None;
    }
    let bytes = base64_bytes(encoded)?;
    if bytes.len() % 2 != 0 {
        return None;
    }
    let code = String::from_utf16(
        &bytes
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect::<Vec<_>>(),
    )
    .ok()?
    .replace("\r\n", "\n");
    let code = code.trim_end();
    let mut lines = code.lines();
    let mut first = lines.next()?;
    let runtime_exe = match first.strip_prefix("$runtimeExe = '") {
        Some(rest) => {
            let value = unquoted_body(rest.strip_suffix('\'')?)?;
            first = lines.next()?;
            Some(value)
        }
        None => None,
    };
    if first != "$psi = New-Object System.Diagnostics.ProcessStartInfo" {
        return None;
    }
    let literal = |line: Option<&str>, prefix: &str| -> Option<String> {
        unquoted_body(line?.strip_prefix(prefix)?.strip_suffix('\'')?)
    };
    let executable = literal(lines.next(), "$psi.FileName = '")?;
    let serve = literal(lines.next(), "$psi.Arguments = '")?;
    if code != native_task_code(&executable, &serve, runtime_exe.as_deref()) {
        return None;
    }
    if !absolute_text(&executable) {
        return None;
    }
    let logon = xml_element(text, "LogonType")
        .map(str::trim)
        .filter(|logon| *logon == "S4U")
        .map(str::to_owned);
    Some(NativeRegistration {
        launcher: PathBuf::from(executable),
        serve: serve_words(&windows_args(&serve)?, kind)?,
        logon,
    })
}

/// `CommandLineToArgvW`'s splitting, for the arguments `Quote-Argument`
/// writes. An unterminated quote is refused.
fn windows_args(line: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = line.chars().collect();
    let mut args = vec![];
    let mut at = 0;
    loop {
        while at < chars.len() && matches!(chars[at], ' ' | '\t') {
            at += 1;
        }
        if at >= chars.len() {
            return Some(args);
        }
        let mut arg = String::new();
        let mut quoted = false;
        while at < chars.len() {
            match chars[at] {
                '\\' => {
                    let run = chars[at..].iter().take_while(|&&c| c == '\\').count();
                    if chars.get(at + run) == Some(&'"') {
                        arg.extend(std::iter::repeat_n('\\', run / 2));
                        if run % 2 == 1 {
                            arg.push('"');
                            at += run + 1;
                        } else {
                            at += run;
                        }
                    } else {
                        arg.extend(std::iter::repeat_n('\\', run));
                        at += run;
                    }
                }
                '"' => {
                    quoted = !quoted;
                    at += 1;
                }
                ' ' | '\t' if !quoted => break,
                c => {
                    arg.push(c);
                    at += 1;
                }
            }
        }
        if quoted {
            return None;
        }
        args.push(arg);
    }
}

/// Standard base64 without line breaks, as `-EncodedCommand` carries it.
pub(crate) fn base64_bytes(text: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32;
    let mut count = 0;
    let mut bytes = Vec::new();
    for byte in text.bytes() {
        if byte == b'=' {
            break;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
        }
    }
    Some(bytes)
}

/// `words` as one command the platform's shell runs as typed.
pub(crate) fn quoted_command(words: &[String]) -> String {
    let quote = |w: &String| {
        if cfg!(windows) {
            format!("'{}'", quoted_body(w))
        } else if w
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-+=:@%".contains(&b))
        {
            w.clone()
        } else {
            format!("'{}'", w.replace('\'', "'\\''"))
        }
    };
    let program = quote(&words[0]);
    let rest: Vec<_> = words[1..].iter().map(quote).collect();
    let line = format!("{program} {}", rest.join(" "));
    // PowerShell runs a quoted path only after its call operator.
    if cfg!(windows) {
        format!("& {line}")
    } else {
        line
    }
}

/// What to do with a running registration.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// It runs the stable launcher: restart it if it runs an older runtime
    /// than `expected`, the image the launcher now starts.
    Restart { expected: PathBuf, version: String },
    /// It runs a numbered runtime directly, so a restart reruns the same
    /// code; the command registers the launcher in its place.
    Pinned { runtime: PathBuf, command: String },
    /// It runs a launcher this client did not install (a checkout build, a
    /// custom waiting launcher): update cannot tell what it starts.
    Foreign,
    /// The stable launcher has no complete runtime to start.
    NoRuntime,
}

/// The command that registers `registration`'s settings to run `launcher`.
fn register_launcher_command(
    registration: &NativeRegistration,
    kind: &str,
    name: &str,
    launcher: &Path,
) -> String {
    if cfg!(windows) {
        // The command the settings file's own rerun line holds, with this
        // task's principal, so the two cannot drift.
        let repo = registration.value("--repo").map(PathBuf::from);
        let receipt_dir = registration.value("--receipt-dir").map(PathBuf::from);
        let env_file = registration.env_file();
        return config::rerun_command(&config::Rerun {
            native: launcher,
            kind,
            repo: repo.as_deref(),
            env_file: &env_file,
            name: (name != default_name(kind)).then_some(name),
            logon: registration.logon.as_deref(),
            startup_timeout: None,
            receipt_dir: receipt_dir.as_deref(),
        });
    }
    let mut words: Vec<String> = vec![
        launcher.display().to_string(),
        "extractor-shim".into(),
        "install-autostart".into(),
        kind.into(),
    ];
    for flag in ["--env-file", "--repo", "--receipt-dir"] {
        if let Some(value) = registration.value(flag) {
            words.extend([flag.into(), value.into()]);
        }
    }
    if name != default_name(kind) {
        words.extend(["--name".into(), name.into()]);
    }
    words.extend(["--native-exe".into(), launcher.display().to_string()]);
    quoted_command(&words)
}

pub(crate) fn plan(
    registration: &NativeRegistration,
    kind: &str,
    name: &str,
    layout: &Layout,
) -> Plan {
    if runtime::same_path(&registration.launcher, &layout.launcher) {
        return match runtime::current_runtime(layout) {
            Some(current) => Plan::Restart {
                expected: current.executable(),
                version: current.version,
            },
            None => Plan::NoRuntime,
        };
    }
    let in_runtimes = registration
        .launcher
        .parent()
        .and_then(Path::parent)
        .is_some_and(|root| runtime::same_path(root, &layout.root));
    if in_runtimes {
        return Plan::Pinned {
            runtime: registration.launcher.clone(),
            command: register_launcher_command(registration, kind, name, &layout.launcher),
        };
    }
    Plan::Foreign
}

/// Whether this user's native extractor autostart of either kind, under its
/// default name, runs `layout`'s stable launcher, so the shim step must
/// install the runtime that launcher starts even on a host with no MCP client
/// registration. `text` returns a registration's definition, `None` when it
/// is absent, or why the service manager could not be asked; an unanswered
/// question is never read as "none" (the autostart step reports it too).
pub(crate) fn runs_launcher(
    layout: &Layout,
    text: &dyn Fn(&str) -> Result<Option<String>, String>,
) -> Result<bool, String> {
    let mut unknown = None;
    for kind in ["claude", "codex"] {
        match text(default_name(kind)) {
            Ok(Some(text)) => {
                if native_registration(&text, kind).is_some_and(|registration| {
                    runtime::same_path(&registration.launcher, &layout.launcher)
                }) {
                    return Ok(true);
                }
            }
            Ok(None) => {}
            Err(cause) => unknown = Some(cause),
        }
    }
    unknown.map_or(Ok(false), Err)
}

/// The numbered runtimes of `layout` that this user's native extractor
/// autostarts of either kind, under their default names, run directly, so
/// the runtime prune keeps them: a stopped registration pinned to a pruned
/// runtime never starts again (#2217). A disabled one counts too, since
/// enabling it starts that runtime. `text` is as for [`runs_launcher`]; an
/// unanswered question is never read as "none", so the prune removes
/// nothing.
pub(crate) fn pinned_runtimes(
    layout: &Layout,
    text: &dyn Fn(&str) -> Result<Option<String>, String>,
) -> Result<std::collections::BTreeSet<PathBuf>, String> {
    let mut pinned = std::collections::BTreeSet::new();
    for kind in ["claude", "codex"] {
        let name = default_name(kind);
        match text(name) {
            Ok(Some(text)) => {
                if let Some(runtime) = native_registration(&text, kind).and_then(|registration| {
                    runtime::registrations::runtime_path(&registration.launcher, layout)
                }) {
                    pinned.insert(runtime);
                }
            }
            Ok(None) => {}
            Err(cause) => {
                return Err(format!(
                    "whether the extractor autostart '{name}' runs an installed runtime is unknown ({cause}); no runtime was removed"
                ));
            }
        }
    }
    Ok(pinned)
}

/// The helper's answer for a registration it was asked to restart.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Not running: its next start already runs the launcher's runtime.
    NotRunning,
    /// Already runs the launcher's current runtime; nothing was stopped.
    Current,
    /// The check pass's answer: it runs an older runtime (never reported).
    Stale,
    /// No shim of its own runs, but one with its settings does (started by
    /// hand, or left running when the registration was stopped), so its
    /// next start would find the port taken; nothing was stopped.
    Unowned { pid: u32 },
    /// Its shim runs an older runtime, but the registration cannot start
    /// again (a disabled task, a masked unit), so nothing was stopped.
    Disabled,
    /// Restarted, and answered `/health` with `status`.
    Restarted { pid: u32, status: u16 },
}

/// A restart that did not happen: why, and whether the shim was already
/// stopped (`down`), so the fix starts it rather than retrying the restart.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub cause: String,
    pub down: bool,
}

impl From<String> for Failure {
    fn from(cause: String) -> Self {
        Self { cause, down: false }
    }
}

impl From<&str> for Failure {
    fn from(cause: &str) -> Self {
        cause.to_owned().into()
    }
}

/// The helper's exit code for a failure after it stopped the shim.
pub(crate) const DOWN_EXIT: i32 = 4;

/// Why a registration pinned to a numbered runtime was not moved onto the
/// launcher; nothing was changed in either case.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RepointFailure {
    /// A task this shell may not change (one an elevated shell registered,
    /// or another account's): its one line.
    Locked(String),
    /// Anything else, with its cause.
    Other(String),
}

/// One pinned registration's repoint request.
pub(crate) struct RepointRequest<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    pub registration: &'a NativeRegistration,
    /// The stable launcher it is to run.
    pub launcher: &'a Path,
}

/// Moves `request`'s registration, which runs a numbered runtime directly,
/// onto the stable launcher through its own service manager or task: the
/// same name, arguments, settings file, trigger, principal and enabled
/// state, only the program changed. It starts, stops and writes nothing
/// else, so a running shim keeps its runtime until a restart moves it.
pub(crate) fn repoint(request: &RepointRequest) -> Result<(), RepointFailure> {
    let output = autostart::run_repoint_helper(&autostart::RepointHelper {
        launcher: request.launcher,
        pinned: &request.registration.launcher,
        kind: request.kind,
        env_file: &request.registration.env_file(),
        name: request.name,
        serve: &request.registration.serve,
    })
    .map_err(RepointFailure::Other)?;
    repoint_outcome(output.code, &output.stdout, &output.stderr)
}

/// The repoint helper's answer: `repointed` as its last stdout line, the
/// lock exit with its line, or a failure as one line.
pub(crate) fn repoint_outcome(
    code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<(), RepointFailure> {
    let lines = |bytes: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let out = lines(stdout);
    let err = lines(stderr);
    if code == Some(0) && out.last().is_some_and(|l| l == "repointed") {
        return Ok(());
    }
    let cause = err.into_iter().chain(out).collect::<Vec<_>>().join(" ");
    let cause = if cause.is_empty() {
        "the repoint helper failed without a message".to_owned()
    } else {
        cause
    };
    if cfg!(windows) && code == Some(i32::from(autostart::TASK_LOCKED_EXIT)) {
        Err(RepointFailure::Locked(cause))
    } else if code == Some(0) {
        Err(RepointFailure::Other(format!(
            "the repoint helper answered {cause:?}"
        )))
    } else {
        Err(RepointFailure::Other(cause))
    }
}

/// `registration` as it reads once moved onto `launcher`.
pub(crate) fn on_launcher(
    registration: &NativeRegistration,
    launcher: &Path,
) -> NativeRegistration {
    NativeRegistration {
        launcher: launcher.to_owned(),
        ..registration.clone()
    }
}

/// One registration's restart request.
pub(crate) struct Request<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    pub registration: &'a NativeRegistration,
    pub expected: &'a Path,
    pub timeout: u32,
}

/// The address the shim serves, from the settings its next start reads.
/// A settings file the shim could not start from fails here, before
/// anything is stopped.
pub(crate) fn address(registration: &NativeRegistration) -> Result<(String, u16), String> {
    let args = registration.serve.iter().map(OsString::from).collect();
    let config = config::parse(args)
        .map_err(|e| {
            format!(
                "its settings in {} do not load ({e}), so a restarted shim would not start; nothing was stopped",
                registration.env_file().display()
            )
        })?
        .ok_or("its settings could not be read; nothing was stopped")?;
    Ok((config.host, config.port))
}

/// Restarts `request`'s registration through its own service manager or
/// task, if it runs an older runtime than `request.expected`, and waits for
/// the restarted shim to answer. A check pass decides first, so a stopped
/// or current registration never depends on its settings loading here.
pub(crate) fn restart(request: &Request) -> Result<Outcome, Failure> {
    let run = |check: bool, host: &str, port: u16| -> Result<Outcome, Failure> {
        let output = autostart::run_restart_helper(&autostart::RestartHelper {
            native: &request.registration.launcher,
            kind: request.kind,
            env_file: &request.registration.env_file(),
            name: request.name,
            port,
            host,
            timeout: request.timeout,
            expected: request.expected,
            check,
        })?;
        helper_outcome(output.code, &output.stdout, &output.stderr)
    };
    match run(true, "", 0)? {
        Outcome::Stale => {}
        decided => return Ok(decided),
    }
    let (host, port) = address(request.registration)?;
    match run(false, &host, port)? {
        Outcome::Stale => Err("the restart helper answered \"stale\" to a restart".into()),
        outcome => Ok(outcome),
    }
}

/// The helper's last stdout line, or its failure as one line; exit
/// `DOWN_EXIT` marks a failure after the shim was stopped.
pub(crate) fn helper_outcome(
    code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<Outcome, Failure> {
    let marked = stopping_marked(stdout);
    let stdout = String::from_utf8_lossy(stdout);
    let last = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && *l != "stopping");
    if code != Some(0) {
        let stderr = String::from_utf8_lossy(stderr);
        let cause: Vec<&str> = stderr
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .chain(last)
            .collect();
        return Err(Failure {
            cause: if cause.is_empty() {
                "the restart helper failed without a message".into()
            } else {
                cause.join(" ")
            },
            // A helper killed without an exit code is down only if it had
            // reached its stop.
            down: code == Some(DOWN_EXIT) || (code.is_none() && marked),
        });
    }
    let words: Vec<&str> = last.unwrap_or("").split_whitespace().collect();
    let unexpected = || Failure::from(format!("the restart helper answered {last:?}"));
    match words.as_slice() {
        ["not-running"] => Ok(Outcome::NotRunning),
        ["current"] => Ok(Outcome::Current),
        ["stale"] => Ok(Outcome::Stale),
        ["disabled"] => Ok(Outcome::Disabled),
        ["unowned", pid] => pid
            .parse()
            .map(|pid| Outcome::Unowned { pid })
            .map_err(|_| unexpected()),
        ["restarted", pid, status] => match (pid.parse(), status.parse()) {
            (Ok(pid), Ok(status)) => Ok(Outcome::Restarted { pid, status }),
            _ => Err(unexpected()),
        },
        _ => Err(unexpected()),
    }
}

/// The command that starts `name` through its own service manager, for a
/// shim a failed restart left down.
pub(crate) fn start_command(name: &str) -> String {
    if cfg!(windows) {
        format!(
            "Start-ScheduledTask -TaskPath '\\' -TaskName '{}'",
            quoted_body(name)
        )
    } else {
        quoted_command(&[
            "systemctl".into(),
            "--user".into(),
            "start".into(),
            name.into(),
        ])
    }
}

/// The one line that reports `outcome`, and whether it is a failure.
pub(crate) fn describe(
    kind: &str,
    name: &str,
    version: &str,
    address: Option<&(String, u16)>,
    outcome: &Result<Outcome, Failure>,
    fix: &str,
) -> String {
    match outcome {
        Ok(Outcome::NotRunning) => format!(
            "{kind}: extractor shim '{name}' is not running, so it was left alone; its next start runs runtime {version}"
        ),
        Ok(Outcome::Current) => {
            format!("{kind}: extractor shim '{name}' already runs runtime {version}")
        }
        Ok(Outcome::Stale) => format!(
            "{kind}: extractor shim '{name}' runs an older runtime than {version}; run {fix}"
        ),
        Ok(Outcome::Unowned { pid }) => format!(
            "{kind}: '{name}' is not running, but an extractor shim with its settings runs as pid {pid} (started by hand, or left running when '{name}' was stopped), so it was left alone and '{name}' cannot start while it holds the port; stop pid {pid}, then run {}",
            start_command(name)
        ),
        Ok(Outcome::Disabled) => format!(
            "{kind}: extractor shim '{name}' runs an older runtime than {version}, but '{name}' cannot start again ({}), so its shim was left alone; {}, then run {fix}",
            if cfg!(windows) {
                "the task is disabled"
            } else {
                "the unit is masked"
            },
            if cfg!(windows) {
                format!(
                    "enable it with Enable-ScheduledTask -TaskPath '\\' -TaskName '{}'",
                    quoted_body(name)
                )
            } else {
                format!(
                    "unmask it with {}",
                    quoted_command(&[
                        "systemctl".into(),
                        "--user".into(),
                        "unmask".into(),
                        name.into()
                    ])
                )
            }
        ),
        Ok(Outcome::Restarted { pid, status }) => {
            let at = address
                .map(|(host, port)| format!(" on {host}:{port}"))
                .unwrap_or_default();
            let mut line = format!(
                "{kind}: restarted extractor shim '{name}' on runtime {version}; it answers{at} (pid {pid})"
            );
            if *status != 200 {
                line.push_str(&format!(
                    "; its /health answers HTTP {status}, so its provider CLI is not ready: read the reason at http://<host>:<port>/health"
                ));
                if let Some((host, port)) = address {
                    line = line.replace("<host>:<port>", &format!("{host}:{port}"));
                }
            }
            line
        }
        Err(Failure { cause, down: true }) => format!(
            "{kind}: extractor shim '{name}' was stopped for its restart onto runtime {version} but is not serving: {cause}; once that is fixed, start it with {}",
            start_command(name)
        ),
        Err(Failure { cause, down: false }) => format!(
            "{kind}: could not restart extractor shim '{name}' on runtime {version}: {cause}; once that is fixed, run {fix}"
        ),
    }
}

/// The command that retries one registration's restart.
pub(crate) fn retry_command(launcher: &Path, kind: &str, name: &str) -> String {
    let mut words: Vec<String> = vec![
        launcher.display().to_string(),
        "extractor-shim".into(),
        "restart-autostart".into(),
        kind.into(),
    ];
    if name != default_name(kind) {
        words.extend(["--name".into(), name.into()]);
    }
    quoted_command(&words)
}

/// The query that prints `name`'s registration: `systemctl --user cat` or
/// `schtasks /Query /XML`.
pub(crate) fn query_command(name: &str) -> Option<(PathBuf, Vec<String>)> {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        Some((
            root.join("System32/schtasks.exe"),
            vec!["/Query".into(), "/TN".into(), name.into(), "/XML".into()],
        ))
    } else {
        Some((
            runtime::registrations::absolute_command("systemctl")?,
            vec!["--user".into(), "cat".into(), name.into()],
        ))
    }
}

/// The unit file `autostart.sh` writes for `name`, whose presence makes a
/// failed `systemctl --user cat` a failure rather than an absence.
pub(crate) fn unit_file(name: &str) -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))?;
    Some(config.join("systemd/user").join(name))
}

/// What a finished registration query says: the definition, no
/// registration, or why the service manager could not be asked. Only the
/// answer that positively means "none" is absence: `schtasks` exits 1 for a
/// task it cannot find, and `systemctl --user cat` fails for a unit whose
/// file `install-autostart` did not write; a timeout, a failed spawn or any
/// other failure is an unanswered question, never "none".
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Queried {
    Absent,
    Found(String),
    Unreadable(String),
}

///
/// On Windows `schtasks` exits 1 both for a missing task and for its own
/// failures (an unreachable scheduler, a bad name), so exit 1 is absence
/// only when `absent` confirms it (`task_absent`).
pub(crate) fn queried(
    name: &str,
    code: Option<i32>,
    stdout: &[u8],
    detail: &str,
    absent: &dyn Fn() -> Result<bool, String>,
) -> Queried {
    if code == Some(0) {
        return Queried::Found(query_text(stdout));
    }
    let unreadable = || {
        Queried::Unreadable(format!(
            "{} exited {}: {}",
            if cfg!(windows) {
                "schtasks /Query"
            } else {
                "systemctl --user cat"
            },
            code.map_or("without a code".into(), |c| c.to_string()),
            detail.trim()
        ))
    };
    if cfg!(windows) {
        if code != Some(1) {
            return unreadable();
        }
        return match absent() {
            Ok(true) => Queried::Absent,
            Ok(false) => unreadable(),
            Err(cause) => match unreadable() {
                Queried::Unreadable(text) => Queried::Unreadable(format!("{text}; {cause}")),
                other => other,
            },
        };
    }
    if unit_file(name).is_some_and(|file| file.exists()) {
        unreadable()
    } else {
        Queried::Absent
    }
}

/// Whether Task Scheduler itself says this user has no task `name` in the
/// root folder: `GetTask` fails with file-not-found, or access-denied (a
/// task of another account, which this user's update never manages).
/// `Ok(false)` when it exists; `Err` when the scheduler could not be asked.
pub(crate) fn task_absent(name: &str) -> Result<bool, String> {
    const PROBE: &str = "$ErrorActionPreference = 'Stop'
try { $s = New-Object -ComObject Schedule.Service; $s.Connect(); $null = $s.GetFolder('\\').GetTask($env:PSEUDOLIFE_TASK_NAME); exit 0 }
catch {
    $e = $_.Exception
    while ($e) { if ($e.HResult -in @(-2147024894, -2147024891)) { exit 3 }; $e = $e.InnerException }
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 2
}";
    let argv = crate::windows_powershell::encoded(PROBE)?;
    let mut command = std::process::Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .envs(crate::windows_powershell::environment()?)
        .env("PSEUDOLIFE_TASK_NAME", name);
    match super::autostart::bounded_output(&mut command, std::time::Duration::from_secs(30)) {
        Ok(output) => match output.code {
            Some(3) => Ok(true),
            Some(0) => Ok(false),
            code => Err(format!(
                "Task Scheduler could not be asked whether task '{name}' exists (exit {}): {}",
                code.map_or("without a code".into(), |c| c.to_string()),
                String::from_utf8_lossy(&output.stderr).trim()
            )),
        },
        Err(super::autostart::Bounded::Spawn(e)) => Err(format!(
            "cannot run Windows PowerShell to ask Task Scheduler: {e}"
        )),
        Err(super::autostart::Bounded::Timeout { .. }) => {
            Err("Task Scheduler did not answer within 30 seconds".into())
        }
    }
}

/// Whether the helper reached its stop: it prints `stopping` just before,
/// so a helper that did not finish after that line may have left the shim
/// down, and one that did not reach it stopped nothing.
pub(crate) fn stopping_marked(stdout: &[u8]) -> bool {
    String::from_utf8_lossy(stdout)
        .lines()
        .any(|line| line.trim() == "stopping")
}

/// A registration name `install-autostart` accepts: literal, so the task
/// and unit commands cannot read it as a pattern.
pub(crate) fn valid_name(name: &str) -> bool {
    let wildcard = cfg!(windows) && name.contains(['*', '?', '[', ']', '`']);
    !name.is_empty()
        && !name.chars().any(|c| c.is_control() || "/\\".contains(c))
        && !wildcard
        && (cfg!(windows)
            || (name.ends_with(".service")
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_.@-".contains(c))))
}

/// `schtasks` output may be UTF-16 even when the console uses a legacy
/// locale; file and command bytes never pass through that locale.
pub(crate) fn query_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xff, 0xfe]) {
        String::from_utf16_lossy(
            &bytes[2..]
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect::<Vec<_>>(),
        )
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

const USAGE: &str = "usage: pseudolife-mcp extractor-shim restart-autostart claude|codex [--name NAME] [--startup-timeout SECONDS]\nRestarts the native extractor shim autostart registered for this user (systemd --user on Linux, Task Scheduler on Windows) when it runs an older runtime than its launcher now starts, then checks that the restarted shim answers. It writes no settings and changes no registration; a registration that is not running is left alone. pseudolife-mcp update does this for each registered extractor after it installs a new runtime.\nA shim with its settings that the registration did not start (started by hand, or left running when it was stopped) is reported and never stopped.\nExit codes: 0 restarted, already current, not running or left alone (the line says why); 1 the restart failed before anything was stopped; 2 usage; 3 no native registration this command can restart (the message says why); 4 the shim was stopped but is not serving (the message names the command that starts it).";

/// `extractor-shim restart-autostart`.
pub(super) fn command(args: &[OsString]) -> u8 {
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return if args.is_empty() { 2 } else { 0 };
    }
    let Some(kind) = args[0].to_str().filter(|k| ["claude", "codex"].contains(k)) else {
        eprintln!("extractor-shim: expected claude or codex\n{USAGE}");
        return 2;
    };
    let mut name = default_name(kind).to_owned();
    let mut timeout = DEFAULT_TIMEOUT;
    let mut rest = args[1..].iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().and_then(|v| v.to_str());
        match (flag.to_str(), value) {
            (Some("--name"), Some(v)) if valid_name(v) => name = v.to_owned(),
            (Some("--name"), Some(_)) => {
                eprintln!(
                    "extractor-shim: invalid registration name; use the literal name install-autostart registered (no control characters, slashes or wildcard characters{})",
                    if cfg!(windows) {
                        ""
                    } else {
                        "; a systemd unit name ending in .service"
                    }
                );
                return 2;
            }
            (Some("--startup-timeout"), Some(v)) if v.parse::<u32>().is_ok_and(|n| n > 0) => {
                timeout = v.parse().unwrap_or(DEFAULT_TIMEOUT)
            }
            _ => {
                eprintln!(
                    "extractor-shim: unknown or incomplete option {}\n{USAGE}",
                    flag.to_string_lossy()
                );
                return 2;
            }
        }
    }
    let (code, line) = restart_named(kind, &name, timeout);
    if code == 0 {
        println!("{line}");
    } else {
        eprintln!("extractor-shim: {line}");
    }
    code
}

fn restart_named(kind: &str, name: &str, timeout: u32) -> (u8, String) {
    let layout = match runtime::default_layout() {
        Ok(layout) => layout,
        Err(e) => return (1, format!("cannot find the native client's runtimes ({e})")),
    };
    let Some((program, query)) = query_command(name) else {
        return (
            3,
            "systemctl was not found, so no systemd --user registration can be restarted".into(),
        );
    };
    let mut command = std::process::Command::new(&program);
    command.args(&query);
    let output = match autostart::bounded_output(&mut command, std::time::Duration::from_secs(30)) {
        Ok(output) => output,
        Err(autostart::Bounded::Spawn(e)) => {
            return (1, format!("cannot run {}: {e}", program.display()));
        }
        Err(autostart::Bounded::Timeout { .. }) => {
            return (
                1,
                format!(
                    "{} did not answer within 30 seconds; nothing was stopped",
                    program.display()
                ),
            );
        }
    };
    let text = match queried(
        name,
        output.code,
        &output.stdout,
        &String::from_utf8_lossy(&output.stderr),
        &|| task_absent(name),
    ) {
        Queried::Found(text) => text,
        Queried::Absent => {
            return (
                3,
                format!(
                    "no {kind} extractor autostart named '{name}' is registered for this user; nothing to restart"
                ),
            );
        }
        Queried::Unreadable(cause) => {
            return (
                1,
                format!(
                    "'{name}' may be registered, but the service manager could not be asked about it ({cause}); nothing was stopped; run this from your own login session"
                ),
            );
        }
    };
    let Some(registration) = native_registration(&text, kind) else {
        return (
            3,
            format!(
                "'{name}' is not a native {kind} extractor registration this client wrote; nothing was restarted"
            ),
        );
    };
    match plan(&registration, kind, name, &layout) {
        Plan::Restart { expected, version } => {
            let address = address(&registration).ok();
            let outcome = restart(&Request {
                kind,
                name,
                registration: &registration,
                expected: &expected,
                timeout,
            });
            let fix = retry_command(&layout.launcher, kind, name);
            let line = describe(kind, name, &version, address.as_ref(), &outcome, &fix);
            let code = match &outcome {
                Ok(_) => 0,
                Err(Failure { down: true, .. }) => 4,
                Err(_) => 1,
            };
            (code, line)
        }
        Plan::Pinned { runtime, command } => (
            3,
            format!(
                "'{name}' runs the numbered runtime {} directly, so a restart would run the same code; to make it follow updates, run {command}",
                runtime.display()
            ),
        ),
        Plan::Foreign => (
            3,
            format!(
                "'{name}' runs {}, which this client does not install, so it cannot tell what a restart would run; restart it with its service manager",
                registration.launcher.display()
            ),
        ),
        Plan::NoRuntime => (
            1,
            format!(
                "the launcher {} has no complete native runtime to start; run pseudolife-mcp update --clients-only --reinstall",
                layout.launcher.display()
            ),
        ),
    }
}

#[cfg(test)]
#[path = "restart_tests.rs"]
pub(crate) mod tests;
