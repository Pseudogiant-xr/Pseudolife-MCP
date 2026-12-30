//! Installer-only helpers (`pseudolife-mcp installer ...`), called by
//! `ops/install.sh` and `ops/install.ps1` after they installed the native
//! client. Not listed in `--help`: people run the installers, not these.
//! Nothing here starts an interpreter, pip or pipx.
mod claude_desktop;
mod codex_config;
mod codex_hooks;
mod codex_token_copy;
pub(in crate::cli) mod credentials;
mod engine;
#[cfg(test)]
pub(crate) mod fake_codex;
mod helpers;
mod hook_settings;
mod postgres;
mod preflight;
pub(in crate::cli) mod state;
mod volumes;

use crate::bank_address::Address;
use crate::daemon_url::DEFAULT_URL;
use crate::runtime::{
    self, Layout,
    registrations::{self, Registration},
};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: pseudolife-mcp installer migrate-registrations [--client claude-code|claude-desktop|codex|gemini]... [--installer sh|ps1] [--daemon-url U] [--token-file T] [--json]\n       pseudolife-mcp installer expose [--json]\n       pseudolife-mcp installer --capability\n       pseudolife-mcp installer credentials STEP ... (installer credentials --help)\n       pseudolife-mcp installer state ACTION ... | volume-names --repo R --env-file F | engine detect|prepare|accept|choose|foreign ...\n       pseudolife-mcp installer postgres --plan start|build --repo R --env-file F --override O [--overlay X]...\n       pseudolife-mcp installer json-field FIELD | json-string | connect-report valid|error|plan|manual|handled|current|codex-only (JSON on stdin)\n       pseudolife-mcp installer is-loopback URL | pairing-code-valid (code on stdin) | codex-fields credentials|hooks|runtime-defaults (JSON on stdin)\n       pseudolife-mcp installer plugin-marketplace | preflight-check --repo R --env-file F | hook-settings install|remove-legacy\n       pseudolife-mcp installer codex-credentials [--installer-daemon-url URL] [--installer-token-stdin]\n       pseudolife-mcp installer codex-runtime-defaults [--approve-memory-message]\n       pseudolife-mcp installer codex-token-copy --daemon-url URL --token-file PATH\n       pseudolife-mcp installer app-logins | published-address\n       pseudolife-mcp installer codex-hooks --checkout DIR [--source S] [--trust T] [--instructions I] [--non-interactive]\n       pseudolife-mcp installer claude-desktop --command ABSOLUTE_PATH [options; see --help]";
/// The installer steps this binary carries, as a level the installers probe
/// before running any of them (`installer --capability`;
/// ops/install-native.sh `NATIVE_INSTALLER_PROTOCOL`). Raise it when a step the
/// installers call is added or changes meaning, and raise the installers'
/// required level with it. A level no release has shipped yet may still gain
/// a step whose absence the installers treat as today's behaviour:
/// `codex-token-copy` and `connect-report codex-only` joined level 5 before any
/// release answered 5, and an installer that gets no answer from them applies
/// connect's plan as before; so did `engine foreign`, whose usage error (exit 2)
/// the native installers read as no answer, leaving the refusal to `prepare`.
/// Level 6 added `postgres`, stage 7's whole stack start (issue #2363).
/// Level 7 adds Antigravity registration and repair.
/// Level 8 adds `codex-credentials --installer-token-from`.
/// Level 9 adds `credentials bank-login`, `credentials antigravity --keep`
/// and `app-logins`.
/// Level 10: `credentials gemini-guard` finds the settings file itself and
/// tells what Gemini CLI's entry is, and `migrate-registrations` names an
/// entry whose own launcher is gone and takes what its advice needs.
/// `published-address` has no level of its own: an installer that gets no
/// answer from it looks at 127.0.0.1:8765 as before.
pub const INSTALLER_PROTOCOL: u32 = 10;
const CLIENTS: [&str; 4] = ["claude-code", "claude-desktop", "codex", "gemini"];

/// Arguments follow `installer`. Exit 0 when every selected registration
/// runs the native launcher or was left alone on purpose, 1 when the native
/// client is missing or a move failed, 2 for a usage error (nothing read).
pub fn run(arguments: Vec<OsString>) -> u8 {
    let arguments: Option<Vec<String>> = arguments
        .into_iter()
        .map(|a| a.into_string().ok())
        .collect();
    let Some(arguments) = arguments else {
        return usage("arguments must be valid Unicode");
    };
    match arguments.first().map(String::as_str) {
        Some("migrate-registrations") => match parse_migrate(&arguments[1..]) {
            Ok(Some(options)) => migrate_registrations(&options),
            Ok(None) => emit(USAGE),
            Err(message) => usage(&message),
        },
        Some("expose") => match &arguments[1..] {
            [] => expose(false),
            [flag] if flag == "--json" => expose(true),
            [flag] if flag == "--help" || flag == "-h" => emit(USAGE),
            _ => usage("expose takes only --json"),
        },
        Some("credentials") => credentials::run(&arguments[1..]),
        Some("app-logins") => match &arguments[1..] {
            [] => crate::cli::update::app_logins(),
            _ => usage("app-logins takes no arguments"),
        },
        // Where this computer's Docker publishes the daemon; exit 1 if it does
        // not say.
        Some("published-address") => match &arguments[1..] {
            [] => crate::cli::update::published_address().map_or(1, |url| emit(&url)),
            _ => usage("published-address takes no arguments"),
        },
        Some("state") => state::run(&arguments[1..]),
        Some("volume-names") => volumes::run(&arguments[1..]),
        Some("engine") => engine::run(&arguments[1..]),
        Some("postgres") => postgres::run(&arguments[1..]),
        Some("json-field") => match &arguments[1..] {
            [field] => helpers::json_field(field),
            _ => usage("json-field takes one field name"),
        },
        Some("json-string") if arguments.len() == 1 => helpers::json_string(),
        Some("connect-report") => match &arguments[1..] {
            [mode]
                if [
                    "valid",
                    "error",
                    "plan",
                    "manual",
                    "handled",
                    "current",
                    "codex-only",
                ]
                .contains(&mode.as_str()) =>
            {
                helpers::connect_report(mode)
            }
            _ => usage(
                "connect-report takes valid, error, plan, manual, handled, current or codex-only",
            ),
        },
        Some("is-loopback") => match &arguments[1..] {
            [url] => helpers::is_loopback(url),
            _ => usage("is-loopback takes one URL"),
        },
        Some("pairing-code-valid") if arguments.len() == 1 => helpers::pairing_code_valid(),
        Some("codex-fields") => match &arguments[1..] {
            [kind] if ["credentials", "hooks", "runtime-defaults"].contains(&kind.as_str()) => {
                helpers::codex_fields(kind)
            }
            _ => usage("codex-fields takes credentials, hooks or runtime-defaults"),
        },
        Some("codex-credentials") => codex_config::run_credentials(&arguments[1..]),
        Some("codex-runtime-defaults") => codex_config::run_runtime_defaults(&arguments[1..]),
        Some("codex-hooks") => codex_hooks::run(&arguments[1..]),
        Some("codex-token-copy") => codex_token_copy::run(&arguments[1..]),
        Some("claude-desktop") => claude_desktop::run(&arguments[1..]),
        Some("preflight-check") => preflight::run(&arguments[1..]),
        Some("hook-settings") => hook_settings::run(&arguments[1..]),
        Some("plugin-marketplace") if arguments.len() == 1 => {
            helpers::plugin_marketplace(&crate::cli::update::clients::migrate_marketplace())
        }
        Some("--capability") => match &arguments[1..] {
            [] => emit(&format!(
                "pseudolife-mcp installer-protocol {INSTALLER_PROTOCOL}"
            )),
            _ => usage("--capability takes no arguments"),
        },
        Some("--help" | "-h") => emit(USAGE),
        _ => usage(
            "expected an installer step: migrate-registrations, expose, credentials, state, volume-names, engine, postgres, json-field, json-string, connect-report, is-loopback, pairing-code-valid, codex-fields, preflight-check, hook-settings, plugin-marketplace, codex-credentials, codex-runtime-defaults, codex-hooks, codex-token-copy or claude-desktop",
        ),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct MigrateOptions {
    clients: Vec<String>,
    json: bool,
    /// The installer that the advice names, `sh` or `ps1`.
    installer: Option<String>,
    /// The bank of the installer's run.
    daemon_url: Option<String>,
    /// Its token file, when that bank is on another computer.
    token_file: Option<String>,
}

fn parse_migrate(arguments: &[String]) -> Result<Option<MigrateOptions>, String> {
    let mut options = MigrateOptions::default();
    let mut items = arguments.iter();
    while let Some(item) = items.next() {
        match item.as_str() {
            "--help" | "-h" => return Ok(None),
            "--json" if !options.json => options.json = true,
            "--client" => {
                let client = items.next().ok_or("--client needs a client name")?;
                if !CLIENTS.contains(&client.as_str()) {
                    return Err(format!(
                        "unknown client {client:?}; use one of {}",
                        CLIENTS.join(", ")
                    ));
                }
                if !options.clients.contains(client) {
                    options.clients.push(client.clone());
                }
            }
            option @ ("--installer" | "--daemon-url" | "--token-file") => {
                let value = items.next().ok_or(format!("{option} needs a value"))?;
                let slot = match option {
                    "--installer" if !["sh", "ps1"].contains(&value.as_str()) => {
                        return Err("--installer takes sh or ps1".into());
                    }
                    "--installer" => &mut options.installer,
                    "--daemon-url" => &mut options.daemon_url,
                    _ => &mut options.token_file,
                };
                if slot.replace(value.clone()).is_some() {
                    return Err(format!("unknown or repeated option {option:?}"));
                }
            }
            other => return Err(format!("unknown or repeated option {other:?}")),
        }
    }
    Ok(Some(options))
}

/// What happens to a registration of each kind (`Registration::install_kind`):
/// `managed` (already names the launcher or a numbered runtime) and `legacy`
/// (a pipx, `pip --user` or Python venv install this repository made) move to
/// the native launcher with a private backup; `editable` (a contributor's
/// checkout), `spawning` (a client that starts its own daemon) and
/// `unknown`/`unmanaged` are left as they are, because the installer cannot
/// tell they belong to it. One of those whose `pseudolife-mcp` is no longer
/// on disk (`Registration::launcher_gone`) is left too, as `gone`, with what
/// to do about it (`connect_again`).
fn migrate_registrations(options: &MigrateOptions) -> u8 {
    let report = (|| -> Result<Value, String> {
        let layout = runtime::default_layout()?;
        // The stable launcher must be the selected native binary itself: a
        // Python updater may have rewritten it while the runtime stayed.
        let native = runtime::current_runtime(&layout).is_some_and(|current| {
            runtime::hash_file(&layout.launcher).ok().as_deref()
                == Some(current.marker.binary_sha256.as_str())
        });
        if !native {
            return Err(format!(
                "the native client is not installed at {}; run the installer again so it installs the native client first; nothing was changed",
                layout.launcher.display()
            ));
        }
        let _lock = runtime::UpdateLock::acquire(&layout)?;
        let selected = |client: &str| {
            options.clients.is_empty() || options.clients.iter().any(|c| c == client)
        };
        let found = registrations::find_selected_registrations(selected)
            .map_err(|detail| unreadable(&detail, &selected))?;
        let mut moved = Vec::new();
        let mut left = Vec::new();
        for registration in &found {
            let kind = registration.install_kind(&layout, None);
            if matches!(kind, "managed" | "legacy") {
                let mut row = registrations::migrate(registration, &layout);
                row["previous"] = json!(registration.command);
                moved.push(row);
            } else {
                let gone = connect_again(registration, options, &layout.launcher);
                left.push(json!({
                    "client": registration.client,
                    "file": registration.file,
                    "state": if gone.is_some() { "gone" } else { kind },
                    "command": registration.command,
                    "detail": gone.unwrap_or_else(|| left_detail(kind).to_owned()),
                }));
            }
        }
        let failed = moved.iter().any(|row| row["state"] == "failed");
        let mut old: Vec<PathBuf> = moved
            .iter()
            .filter(|row| row["state"] == "migrated")
            .filter_map(|row| row["previous"].as_str().map(PathBuf::from))
            .filter(|path| !runtime::same_path(path, &layout.launcher))
            .map(|path| venv_root(&path).unwrap_or(path))
            .collect();
        old.extend(python_runtimes(&layout));
        old.sort();
        old.dedup();
        // An old install is unregistered only when no client still runs it:
        // another client, an unselected one or a failed move may.
        let (unregistered, in_use, unconfirmed) = match registrations::find_registrations() {
            Ok(remaining) => {
                let (in_use, unregistered): (Vec<_>, Vec<_>) = old.into_iter().partition(|place| {
                    remaining.iter().any(|r| uses(Path::new(&r.command), place))
                });
                (unregistered, in_use, false)
            }
            Err(_) => (Vec::new(), old, true),
        };
        Ok(json!({
            "state": if failed { "failed" } else { "ok" },
            "launcher": layout.launcher,
            "registrations": moved,
            "left": left,
            "old_unregistered": unregistered,
            "old_in_use": in_use,
            "old_unconfirmed": unconfirmed,
        }))
    })();
    let report = report.unwrap_or_else(|detail| json!({"state": "failed", "detail": detail}));
    let code = u8::from(report["state"] != "ok");
    if options.json {
        if emit(&report.to_string()) != 0 {
            return 1;
        }
    } else if emit(&report_lines(&report)) != 0 {
        return 1;
    }
    code
}

/// Put the stable launcher where a terminal finds it as `pseudolife-mcp`
/// (a user-bin link on POSIX); exit 1 only when that link could not be made.
/// An entry this package's old pipx or `pip --user` install left there is
/// moved aside (`pseudolife-mcp.python-<stamp>`, never deleted); anything
/// else there is left alone and named.
fn expose(json: bool) -> u8 {
    let report = match runtime::default_layout() {
        Ok(layout) => {
            let mut report = expose_layout(&layout);
            report["launcher"] = json!(layout.launcher);
            report["user_bin"] = json!(layout.user_bin);
            if let Some(hint) = path_hint(&layout) {
                report["hint"] = json!(hint);
            }
            report
        }
        Err(detail) => json!({"state": "failed", "detail": detail}),
    };
    let text = if json {
        report.to_string()
    } else {
        let mut line = format!(
            "pseudolife-mcp on PATH: {}",
            report["detail"].as_str().unwrap_or("unknown")
        );
        if let Some(hint) = report["hint"].as_str() {
            line.push_str(&format!("; {hint}"));
        }
        line
    };
    if emit(&text) != 0 {
        return 1;
    }
    u8::from(report["state"] == "failed")
}

fn expose_layout(layout: &Layout) -> Value {
    #[cfg(unix)]
    if let Some(bin) = &layout.user_bin {
        let link = bin.join(runtime::BINARY);
        if old_python_entry(&link) {
            // Cooperating installers and updaters serialise on this lock.
            let _lock = match runtime::UpdateLock::acquire(layout) {
                Ok(lock) => lock,
                Err(detail) => {
                    return json!({"state": "failed", "detail": format!("{detail}; {} was left as it is", link.display())});
                }
            };
            if let Some(reason) = entry_still_needed(&link, layout) {
                return json!({"state": "left", "detail": format!("{} is the old Python client's entry, left as it is because {reason}; run the launcher by its full path", link.display())});
            }
            let stamp = chrono_stamp();
            let mut aside = bin.join(format!("{}.python-{stamp}", runtime::BINARY));
            let mut counter = 0;
            while std::fs::symlink_metadata(&aside).is_ok() {
                counter += 1;
                aside = bin.join(format!("{}.python-{stamp}-{counter}", runtime::BINARY));
            }
            if std::fs::rename(&link, &aside).is_err() {
                return json!({"state": "failed", "detail": format!("could not move the old Python client's {} aside; run the launcher by its full path", link.display())});
            }
            let mut report = registrations::expose_launcher(layout);
            if report["state"] == "linked" {
                report["state"] = json!("replaced");
                report["detail"] = json!(format!(
                    "linked {} to the native launcher; the old Python client's entry is kept as {}",
                    link.display(),
                    aside.display()
                ));
            } else if std::fs::symlink_metadata(&link).is_err() {
                // Nothing took the name meanwhile: put the old entry back.
                let _ = std::fs::rename(&aside, &link);
            } else {
                // Another writer made a new entry: keep it and the backup.
                report["detail"] = json!(format!(
                    "{} was replaced by another program while this step ran; the old Python client's entry is kept as {}",
                    link.display(),
                    aside.display()
                ));
            }
            return report;
        }
    }
    registrations::expose_launcher(layout)
}

/// Why a registration still needs the old entry at `link`, if one does: a
/// registration the installer leaves alone (editable, self-spawning or
/// unrecognised) that runs it, or configurations that cannot be read.
#[cfg(unix)]
fn entry_still_needed(link: &Path, layout: &Layout) -> Option<String> {
    let found = match registrations::find_registrations() {
        Ok(found) => found,
        Err(detail) => {
            return Some(format!(
                "the client configurations cannot be read ({detail})"
            ));
        }
    };
    let target = std::fs::canonicalize(link).ok();
    found
        .iter()
        .filter(|r| !matches!(r.install_kind(layout, None), "managed" | "legacy"))
        .find(|r| {
            let named = Path::new(&r.command);
            // A bare command is what PATH finds, not a file in this run's
            // working directory; one PATH here cannot find is assumed to be
            // the entry when it has the entry's name, since the client's own
            // PATH may still reach it.
            let resolved = if named.components().count() == 1 {
                match crate::cli::program_lookup::find_program_path(&r.command) {
                    Some(found) => found,
                    None => return link.file_name() == named.file_name(),
                }
            } else {
                named.to_path_buf()
            };
            runtime::same_path(&resolved, link)
                || target.as_deref().is_some_and(|target| {
                    std::fs::canonicalize(&resolved).is_ok_and(|c| runtime::same_path(&c, target))
                })
        })
        .map(|r| format!("the {} registration still runs it", r.client))
}

/// This package's own console script (pipx or `pip --user`), directly or
/// through a symlink, as opposed to the launcher or another tool's file.
#[cfg(unix)]
fn old_python_entry(link: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(link) else {
        return false;
    };
    let target = if meta.file_type().is_symlink() {
        match std::fs::canonicalize(link) {
            Ok(target) => target,
            Err(_) => return false,
        }
    } else {
        link.to_path_buf()
    };
    target.is_file() && registrations::owned_console(&target)
}

#[cfg(unix)]
fn chrono_stamp() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    seconds.to_string()
}

/// One line when a new terminal would not find the launcher by name.
fn path_hint(layout: &Layout) -> Option<String> {
    let bin = layout.user_bin.as_ref()?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    if std::env::split_paths(&path).any(|entry| runtime::same_path(&entry, bin)) {
        return None;
    }
    Some(format!(
        "{} is not on PATH: add it to PATH in your shell profile (~/.profile, ~/.bashrc or ~/.zshrc), then open a new terminal",
        bin.display()
    ))
}

fn left_detail(kind: &str) -> &'static str {
    match kind {
        "editable" => "an editable checkout install; left as it is (a contributor's own choice)",
        "spawning" => "a registration that starts its own daemon; left as it is",
        "unknown" => "could not verify which install this is; left as it is",
        _ => "not a Pseudolife install this installer made; left as it is",
    }
}

/// What to do about an entry whose `pseudolife-mcp` is no longer on disk.
/// `None` for every other one, and for Claude Desktop, which has no command
/// that removes an entry.
///
/// The two commands that replace the entry come only when it names no bank or
/// the one of this run, and the second command would not be refused: it runs
/// the checks that this run has just passed, and for this computer's bank also
/// the one of the address, which is asked here because an installer goes on to
/// the entries that are there when it fails. Of any other bank that is not
/// known: once the first command has removed the entry, a refusal of the
/// second would lose it.
fn connect_again(
    registration: &Registration,
    options: &MigrateOptions,
    launcher: &Path,
) -> Option<String> {
    let (app, name, remove) = match registration.client.as_str() {
        "claude-code" => (
            "Claude Code",
            "claude",
            "claude mcp remove --scope user pseudolife-memory",
        ),
        "codex" => ("Codex", "codex", "codex mcp remove pseudolife-memory"),
        "gemini" => (
            "Gemini CLI",
            "gemini",
            "gemini mcp remove -s user pseudolife-memory",
        ),
        _ => return None,
    };
    if !registration.launcher_gone() {
        return None;
    }
    let gone = format!(
        "{app} cannot start Pseudolife: {} is no longer on disk. Its pseudolife-memory entry in {} was left as it is.",
        registration.command,
        registrations::display_path(&registration.file),
    );
    let own = Address::parse(options.daemon_url.as_deref().unwrap_or(DEFAULT_URL)).ok();
    // Without `--token-file` the rerun is one for this computer's bank, and
    // goes to the default address.
    let reached = options.token_file.is_some() || own == Address::parse(DEFAULT_URL).ok();
    let named = registration.env["PSEUDOLIFE_MCP_DAEMON_URL"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .map(Address::parse);
    let this_run = match &named {
        None => true,
        Some(Ok(url)) => reached && own.as_ref() == Some(url),
        Some(Err(_)) => false,
    };
    let accepted = || {
        let url = options.daemon_url.as_deref().unwrap_or(DEFAULT_URL);
        options.token_file.is_some() || crate::cli::update::own_address(url, None).is_ok()
    };
    if !this_run || !accepted() {
        let bank = match named {
            None => "It names no bank.".to_owned(),
            Some(Ok(url)) => format!("It names the bank at {url}."),
            Some(Err(_)) => "The address of its bank cannot be read.".to_owned(),
        };
        // An address that was refused may have to change as well.
        let rest = if this_run { "" } else { "; the rest can stay" };
        // A JSON string is a TOML one, so it fits each of the files.
        return Some(format!(
            "{gone} {bank} To start Pseudolife from it again, set `command` in that entry to {}. If its `cwd` or its login file (`PSEUDOLIFE_MCP_TOKEN_FILE`) is gone too, correct that as well{rest}.",
            json!(launcher)
        ));
    }
    let bank = match named {
        Some(Ok(url)) => format!(
            "The entry names the bank at {url}, and the second command connects to the same one."
        ),
        _ => "The entry names no bank, and the second command connects to the one of this run."
            .to_owned(),
    };
    let windows = options
        .installer
        .as_deref()
        .map_or(cfg!(windows), |installer| installer == "ps1");
    let mut again = if windows {
        format!(r"ops\install.ps1 -Client {name}")
    } else {
        format!("ops/install.sh --client {name}")
    };
    if let (Some(file), Some(url)) = (&options.token_file, &own) {
        // zsh takes the brackets of an IPv6 address for a pattern.
        let (file, url) = (typed(file, windows), typed(&url.to_string(), windows));
        again.push_str(&if windows {
            format!(" -ClientOnly -DaemonUrl {url} -TokenFile {file}")
        } else {
            format!(" --client-only --daemon-url {url} --token-file {file}")
        });
    }
    Some(format!(
        "{gone} To connect it again, run `{remove}`, then `{again}`. The first command also removes your own settings in that entry, so note the ones you want to keep. {bank}"
    ))
}

/// `value` as a person types it in that installer's shell.
fn typed(value: &str, windows: bool) -> String {
    let plain =
        |c: char| c.is_ascii_alphanumeric() || "_=:./-".contains(c) || (windows && c == '\\');
    if value.chars().all(plain) {
        return value.to_owned();
    }
    let quote = if windows { "''" } else { r"'\''" };
    format!("'{}'", value.replace('\'', quote))
}

/// The discovery error, naming the client whose configuration failed.
fn unreadable(detail: &str, selected: &dyn Fn(&str) -> bool) -> String {
    let culprit = CLIENTS
        .iter()
        .copied()
        .filter(|c| selected(c))
        .find(|client| registrations::find_selected_registrations(|c| c == *client).is_err());
    match culprit {
        Some(client) => format!(
            "the {client} configuration cannot be read ({detail}); nothing was changed: fix or remove that file (or rerun with only the other clients), then rerun"
        ),
        None => format!("client configurations cannot be read ({detail}); nothing was changed"),
    }
}

/// The venv a console script or interpreter belongs to, when it is one.
fn venv_root(command: &Path) -> Option<PathBuf> {
    let root = command.parent()?.parent()?;
    root.join("pyvenv.cfg")
        .is_file()
        .then(|| root.to_path_buf())
}

/// Whether a registered `command` runs the old install at `place`: the same
/// file, a file inside that directory, or a script of the same venv.
fn uses(command: &Path, place: &Path) -> bool {
    if runtime::same_path(command, place) || command.starts_with(place) {
        return true;
    }
    let root = |path: &Path| path.parent().and_then(Path::parent).map(Path::to_path_buf);
    match (root(command), root(place)) {
        (Some(a), Some(b)) => a.join("pyvenv.cfg").is_file() && runtime::same_path(&a, &b),
        _ => false,
    }
}

/// Numbered runtime directories holding a Python virtual environment: the
/// old Python client, kept on disk (unregistered) for rollback.
fn python_runtimes(layout: &Layout) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(&layout.root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_str().and_then(runtime::sequence).is_some())
        .map(|e| e.path())
        .filter(|p| p.join("pyvenv.cfg").is_file())
        .collect();
    found.sort();
    found
}

fn report_lines(report: &Value) -> String {
    if report["state"] == "failed" && report.get("detail").is_some() {
        return format!(
            "native client registrations: {}",
            report["detail"].as_str().unwrap_or("failed")
        );
    }
    let rows = report["registrations"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let names = |state: &str| -> Vec<String> {
        rows.iter()
            .filter(|r| r["state"] == state)
            .filter_map(|r| r["client"].as_str().map(str::to_owned))
            .collect()
    };
    let paths = |key: &str| -> Vec<String> {
        report[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    };
    let migrated = names("migrated");
    let current = names("current");
    let failed: Vec<&Value> = rows.iter().filter(|r| r["state"] == "failed").collect();
    // First, one line each: the installers take it for that client's failure.
    let mut lines: Vec<String> = report["left"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["state"] == "gone")
        .map(|row| {
            format!(
                "{} needs a new entry: {}",
                row["client"].as_str().unwrap_or("?"),
                row["detail"].as_str().unwrap_or("left as it is")
            )
        })
        .collect();
    let left: Vec<String> = report["left"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["state"] != "gone")
        .map(|row| {
            format!(
                "{} still runs {}: {}",
                row["client"].as_str().unwrap_or("?"),
                row["command"].as_str().unwrap_or("?"),
                row["detail"].as_str().unwrap_or("left as it is")
            )
        })
        .collect();
    let unregistered = paths("old_unregistered");
    if migrated.is_empty() && failed.is_empty() {
        if !lines.is_empty() && current.is_empty() && left.is_empty() && unregistered.is_empty() {
            return lines.join("\n");
        }
        // Nothing changed: one line, whatever else it has to mention.
        let mut line = if !current.is_empty() {
            let verb = if current.len() == 1 {
                "already runs"
            } else {
                "already run"
            };
            format!(
                "{} {verb} the native client; nothing changed",
                current.join(", ")
            )
        } else if left.is_empty() && lines.is_empty() {
            "no Pseudolife registration found; nothing changed".to_owned()
        } else {
            "no registration moved; nothing changed".to_owned()
        };
        let mut notes = left;
        if !unregistered.is_empty() {
            notes.push(format!(
                "the old Python client is still on disk, unregistered: {}",
                unregistered.join(", ")
            ));
        }
        if !notes.is_empty() {
            line.push_str(&format!(" ({})", notes.join("; ")));
        }
        lines.push(line);
        return lines.join("\n");
    }
    if !migrated.is_empty() {
        lines.push(format!(
            "moved {} to the native client at {} (each changed file has a private backup)",
            migrated.join(", "),
            report["launcher"].as_str().unwrap_or("")
        ));
    }
    for row in failed {
        lines.push(format!(
            "WARNING: {} was not moved: {}",
            row["client"].as_str().unwrap_or("?"),
            row["detail"].as_str().unwrap_or("failed")
        ));
    }
    lines.extend(left);
    if !unregistered.is_empty() {
        lines.push(format!(
            "the old Python client stays on disk, unregistered: {} (remove it with the tool that installed it, such as `pipx uninstall pseudolife-mcp`, or delete the directory, once you no longer need it)",
            unregistered.join(", ")
        ));
    }
    let in_use = paths("old_in_use");
    if !in_use.is_empty() {
        lines.push(format!(
            "the old Python client at {} stays installed: {}",
            in_use.join(", "),
            if report["old_unconfirmed"] == true {
                "the client configurations could not be reread to confirm nothing else runs it"
            } else {
                "a registration that was not moved still runs it"
            }
        ));
    }
    lines.join("\n")
}

fn usage(message: &str) -> u8 {
    let _ = writeln!(io::stderr().lock(), "installer: {message}\n{USAGE}");
    2
}

fn emit(text: &str) -> u8 {
    if text.is_empty() {
        return 0;
    }
    u8::from(writeln!(io::stdout().lock(), "{text}").is_err())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn migrate_options_parse_clients_once_and_refuse_unknown_names() {
        assert_eq!(
            parse_migrate(&strings(&[
                "--client", "codex", "--client", "codex", "--json"
            ])),
            Ok(Some(MigrateOptions {
                clients: strings(&["codex"]),
                json: true,
                ..Default::default()
            }))
        );
        assert!(
            parse_migrate(&strings(&["--client", "claude"]))
                .unwrap_err()
                .contains("unknown client")
        );
        assert!(parse_migrate(&strings(&["--client"])).is_err());
        assert!(parse_migrate(&strings(&["--json", "--json"])).is_err());
        assert!(parse_migrate(&strings(&["--installer", "bat"])).is_err());
        assert!(parse_migrate(&strings(&["--daemon-url"])).is_err());
        assert_eq!(parse_migrate(&strings(&["--help"])), Ok(None));
    }

    #[test]
    fn report_names_moved_clients_and_the_python_client_left_on_disk() {
        let report = json!({
            "state": "ok", "launcher": "/home/u/bin/pseudolife-mcp",
            "registrations": [
                {"client": "codex", "state": "migrated", "previous": "/home/u/.local/bin/pseudolife-mcp"},
                {"client": "gemini", "state": "current", "previous": "/home/u/bin/pseudolife-mcp"},
            ],
            "left": [{"client": "claude-code", "command": "/src/.venv/bin/pseudolife-mcp", "state": "editable", "detail": "an editable checkout install; left as it is (a contributor's own choice)"}],
            "old_unregistered": ["/home/u/.local/bin/pseudolife-mcp", "/home/u/runtimes/000001"],
            "old_in_use": [], "old_unconfirmed": false,
        });
        let text = report_lines(&report);
        assert!(
            text.contains("moved codex to the native client at /home/u/bin/pseudolife-mcp"),
            "{text}"
        );
        assert!(!text.contains("already run"), "{text}");
        assert!(
            text.contains("claude-code still runs /src/.venv/bin/pseudolife-mcp"),
            "{text}"
        );
        assert!(
            text.contains("/home/u/.local/bin/pseudolife-mcp, /home/u/runtimes/000001"),
            "{text}"
        );
    }

    #[test]
    fn report_says_one_line_when_nothing_changes() {
        let report = json!({
            "state": "ok", "launcher": "/l",
            "registrations": [{"client": "codex", "state": "current", "previous": "/l"}],
            "left": [], "old_unregistered": ["/old"], "old_in_use": [], "old_unconfirmed": false,
        });
        assert_eq!(
            report_lines(&report),
            "codex already runs the native client; nothing changed (the old Python client is still on disk, unregistered: /old)"
        );
    }

    #[test]
    fn report_starts_with_the_line_of_an_entry_whose_launcher_is_gone() {
        let mut report = json!({
            "state": "ok", "launcher": "/l", "registrations": [],
            "left": [{"client": "codex", "command": "/x", "state": "gone", "detail": "run this"}],
            "old_unregistered": [], "old_in_use": [], "old_unconfirmed": false,
        });
        let line = "codex needs a new entry: run this";
        assert_eq!(report_lines(&report), line);
        report["old_unregistered"] = json!(["/old"]);
        assert_eq!(
            report_lines(&report),
            format!(
                "{line}\nno registration moved; nothing changed (the old Python client is still on disk, unregistered: /old)"
            )
        );
    }
}
