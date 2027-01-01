//! Native client update ladder; user approvals remain user-owned.
mod autostart;
#[cfg(test)]
mod autostart_restart_tests;
#[cfg(test)]
mod autostart_tests;
mod codex;
mod command;
pub(crate) mod handoff;
pub(in crate::cli) mod logins;
mod plugin;
#[cfg(test)]
mod tests;

use crate::extractor_shim::restart;
use crate::runtime::{self, registrations};
pub(crate) use codex::stale_hook_approval_notice;
pub(crate) use command::{NativeRunner, Output, Runner, WindowlessRunner};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub use codex::{
    check_codex_hooks, codex_hooks_doctor_fallback, codex_reapproval_text, runtime_hook_line,
    runtime_hook_status,
};
#[allow(
    unused_imports,
    reason = "the native installer (W3's installer pull request) calls it"
)]
pub use plugin::migrate_marketplace;
use plugin::update_plugin;

/// Sees the shim step's result; a returned report replaces the rest of the ladder.
pub type AfterShim<'a> = dyn FnMut(&Value) -> Option<Value> + 'a;

/// The client-side ladder. `after_shim` sees the shim step's result; when it
/// returns a report, that report is the ladder's and no later step runs here
/// (the release updater handed them to the runtime just installed).
pub fn run_steps(
    steps: &[&str],
    repo: Option<&Path>,
    source: &str,
    daemon_digest: Option<&str>,
    options: &super::Options,
    after_shim: Option<&mut AfterShim>,
) -> Value {
    let mut report = json!({});
    if steps.contains(&"shim") {
        // Only a native launcher: a Python one is never replaced here.
        let autostart = |layout: &runtime::Layout| -> Result<bool, String> {
            // A missing launcher still asks: an autostart on its path is a
            // reason to install the runtime that puts it back.
            if launcher_overridden(repo) || runtime::launcher_is_foreign(layout) {
                return Ok(false);
            }
            restart::runs_launcher(layout, &|name| match query_registration(name) {
                autostart::Query::Found(output) => Ok(Some(registration_text(&output.bytes))),
                autostart::Query::Absent => Ok(None),
                autostart::Query::Unreadable(cause) => Err(cause),
            })
        };
        // The runtimes an extractor autostart runs directly, which the
        // prune keeps until the autostart step moves it onto the launcher.
        let autostart_runtimes = |layout: &runtime::Layout| -> Result<BTreeSet<PathBuf>, String> {
            if launcher_overridden(repo) {
                return Ok(BTreeSet::new());
            }
            restart::pinned_runtimes(layout, &autostart_definition)
        };
        report["shim"] = runtime::update_shim(
            source,
            repo,
            options.reinstall,
            &autostart,
            &autostart_runtimes,
        );
        if let Some(after_shim) = after_shim
            && let Some(taken) = after_shim(&report["shim"])
        {
            return taken;
        }
    }
    if steps.contains(&"plugin") {
        report["plugin"] = update_plugin(repo);
    }
    if steps.contains(&"codex") {
        // The release the shim step installed is the one Codex's
        // marketplace is pinned to, never the daemon's or the newest (#2290).
        let shim = report["shim"].clone();
        report["codex"] = codex::codex_step(repo, daemon_digest, &shim, options);
    }
    if let Some(step) = autostart_step(repo) {
        report["autostart"] = step;
    }
    // The tunnel command was retired: a store it left is one pointer at its
    // cleanup (state `retired`, never a failure), from the listing alone.
    if let Some(tunnel) = retired_tunnel(&runtime::home()) {
        report["tunnel"] = tunnel;
    }
    if let Some(line) = runtime::registrations::antigravity_unconnected(&runtime::home()) {
        report["antigravity"] = result("not-connected", line);
    }
    report["ok"] = json!(ladder_ok(&report));
    report
}

/// The pointer at the retired tunnel command's cleanup for a store it left
/// under `home`, if any.
fn retired_tunnel(home: &Path) -> Option<Value> {
    crate::cli::tunnel::leftover(&crate::cli::tunnel::default_store(home))
}

/// The ladder passes unless a step failed; `stale`, `skipped` and the
/// other states are reported, not failures.
fn ladder_ok(report: &Value) -> bool {
    report
        .as_object()
        .unwrap()
        .values()
        .all(|r| r["state"] != "failed")
}

/// The autostart step: reports the default registrations and restarts a
/// native one whose shim runs an older runtime than the launcher now starts
/// (`autostart.rs` says why it changes nothing else). A release update (no
/// checkout) runs it unless the stable launcher is overridden, as tests and
/// contributor layouts do, and shows it only when it found one.
/// A release update run with `PSEUDOLIFE_SHIM_LAUNCHER` set manages no
/// extractor autostart (the override is a test or contributor launcher).
fn launcher_overridden(repo: Option<&Path>) -> bool {
    repo.is_none() && std::env::var_os("PSEUDOLIFE_SHIM_LAUNCHER").is_some_and(|v| !v.is_empty())
}

/// This user's registration named `name` (a scheduled task on Windows, a
/// systemd user unit elsewhere), bounded so an unattended update never hangs.
fn query_registration(name: &str) -> autostart::Query {
    let Some((binary, args)) = restart::query_command(name) else {
        return autostart::Query::Absent;
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = NativeRunner.run(&binary, &args, None, Duration::from_secs(30), &[]);
    // `restart::queried` decides: a timeout or failed spawn is never "none".
    match restart::queried(
        name,
        Some(output.code),
        &output.bytes,
        &output.text(),
        &|| restart::task_absent(name),
    ) {
        restart::Queried::Found(_) => autostart::Query::Found(output),
        restart::Queried::Absent => autostart::Query::Absent,
        restart::Queried::Unreadable(cause) => autostart::Query::Unreadable(cause),
    }
}

/// The definition of this user's registration `name`, for the prune's
/// evidence: on Linux a unit file `install-autostart` wrote is read
/// directly when `systemctl --user` cannot answer (an update run outside
/// the login session), since the file is the registration.
fn autostart_definition(name: &str) -> Result<Option<String>, String> {
    match query_registration(name) {
        autostart::Query::Found(output) => Ok(Some(registration_text(&output.bytes))),
        autostart::Query::Absent => Ok(None),
        autostart::Query::Unreadable(cause) => restart::unit_file(name)
            .and_then(|file| fs::read_to_string(file).ok())
            .map(Some)
            .ok_or(cause),
    }
}

fn autostart_step(repo: Option<&Path>) -> Option<Value> {
    if launcher_overridden(repo) {
        return None;
    }
    let layout = runtime::default_layout().ok();
    let native = layout
        .as_ref()
        .filter(|layout| runtime::launcher_is_native(layout))
        .map(|layout| layout.launcher.clone());
    let launcher_path = layout
        .as_ref()
        .map(|layout| layout.launcher.clone())
        .unwrap_or_else(|| PathBuf::from("pseudolife-mcp"));
    let query = |_kind: &str, task: &str, unit: &str| -> autostart::Query {
        query_registration(if cfg!(windows) { task } else { unit })
    };
    let restart = |request: &restart::Request| restart::restart(request);
    let repoint = |request: &restart::RepointRequest| restart::repoint(request);
    let address = |registration: &restart::NativeRegistration| restart::address(registration).ok();
    let restarts = native
        .as_ref()
        .and(layout.as_ref())
        .map(|layout| autostart::Restarts {
            layout,
            restart: &restart,
            repoint: &repoint,
            address: &address,
            settings_line: &autostart::settings_line,
        });
    let report =
        autostart::check_autostart(&query, native.as_deref(), &launcher_path, restarts.as_ref());
    (repo.is_some() || report["state"] != "none").then_some(report)
}
fn registration_text(bytes: &[u8]) -> String {
    // schtasks output may be UTF-16 even when the surrounding console uses a
    // legacy locale. File and command bytes never pass through that locale.
    let mut text = if bytes.starts_with(&[0xff, 0xfe]) {
        String::from_utf16_lossy(
            &bytes[2..]
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect::<Vec<_>>(),
        )
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    let original = text.clone();
    for word in original.split_whitespace().collect::<Vec<_>>().windows(2) {
        if word[0].eq_ignore_ascii_case("-EncodedCommand")
            && let Some(bytes) = restart::base64_bytes(word[1].split('<').next().unwrap_or(""))
        {
            text.push_str(&String::from_utf16_lossy(
                &bytes
                    .chunks_exact(2)
                    .map(|b| u16::from_le_bytes([b[0], b[1]]))
                    .collect::<Vec<_>>(),
            ));
        }
    }
    text
}
pub(crate) fn plugins_root() -> PathBuf {
    std::env::var_os("CLAUDE_CODE_PLUGIN_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| registrations::claude_config_dir().join("plugins"))
}
pub(crate) fn read_json(path: &Path) -> Result<Value, String> {
    registrations::read_optional(path)?
        .map(|b| registrations::json_bytes(&b))
        .transpose()
        .map(|v| v.unwrap_or_else(|| json!({})))
}
pub(crate) fn result(state: &str, detail: impl Into<String>) -> Value {
    json!({"state":state,"detail":detail.into()})
}
