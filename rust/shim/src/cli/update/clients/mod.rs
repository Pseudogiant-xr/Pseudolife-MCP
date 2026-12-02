//! Native client update ladder; user approvals remain user-owned.
mod autostart;
#[cfg(test)]
mod autostart_tests;
mod codex;
mod command;
pub(crate) mod handoff;
mod plugin;
#[cfg(test)]
mod tests;

use crate::runtime::{self, registrations};
pub(crate) use command::{NativeRunner, Output, Runner, WindowlessRunner};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub use codex::{check_codex_hooks, codex_reapproval_text, runtime_hook_line, runtime_hook_status};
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
    reinstall: bool,
    after_shim: Option<&mut AfterShim>,
) -> Value {
    let mut report = json!({});
    if steps.contains(&"shim") {
        report["shim"] = runtime::update_shim(source, repo, reinstall);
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
        report["codex"] = check_codex_hooks(repo, daemon_digest, true);
    }
    if let Some(step) = autostart_step(repo) {
        report["autostart"] = step;
    }
    // The tunnel command was retired: a store it left is one pointer at its
    // cleanup (state `retired`, never a failure), from the listing alone.
    if let Some(tunnel) = retired_tunnel(&runtime::home()) {
        report["tunnel"] = tunnel;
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

/// The autostart step: reports the default registrations and changes none.
/// A release update (no checkout) runs it unless the stable launcher is
/// overridden, as tests and contributor layouts do, and shows it only when
/// it found one.
fn autostart_step(repo: Option<&Path>) -> Option<Value> {
    let overridden = std::env::var_os("PSEUDOLIFE_SHIM_LAUNCHER").is_some_and(|v| !v.is_empty());
    if repo.is_none() && overridden {
        return None;
    }
    let layout = runtime::default_layout().ok();
    let native = layout
        .as_ref()
        .filter(|layout| runtime::launcher_is_native(layout))
        .map(|layout| layout.launcher.clone());
    let launcher_path = layout
        .map(|layout| layout.launcher)
        .unwrap_or_else(|| PathBuf::from("pseudolife-mcp"));
    let query = |_kind: &str, task: &str, unit: &str| -> Option<Output> {
        let (binary, args) = if cfg!(windows) {
            let root = std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
            (
                root.join("System32/schtasks.exe"),
                vec!["/Query", "/TN", task, "/XML"],
            )
        } else {
            (
                registrations::absolute_command("systemctl")?,
                vec!["--user", "cat", unit],
            )
        };
        Some(NativeRunner.run(&binary, &args, None, Duration::from_secs(30), &[]))
    };
    let report = autostart::check_autostart(&query, native.as_deref(), &launcher_path);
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
            && let Some(bytes) = base64_bytes(word[1].split('<').next().unwrap_or(""))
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
fn base64_bytes(text: &str) -> Option<Vec<u8>> {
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
