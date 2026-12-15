use super::*;
use crate::setup::codex::reapproval;
use crate::setup::codex_hook_consent::{self as consent, Consent, Recorded};
use crate::setup::codex_launchers::{LAUNCHERS, launcher_previous};
use plugin::{MARKETPLACE, PLUGIN, normalized_file};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) const SCRIPTS: &[&str] = &[
    "lifecycle.ps1",
    "session-start.sh",
    "user-prompt-submit.sh",
    "coordination-start.sh",
    "coordination-prompt.sh",
    "session-end.sh",
    "stop-wake.sh",
    "subagent-board-guard.sh",
    "subagent-board.sh",
];
const MANUAL: &[&str] = &[
    "lifecycle.ps1",
    "session-start.sh",
    "user-prompt-submit.sh",
    "coordination-start.sh",
    "coordination-prompt.sh",
    "session-end.sh",
];
pub(super) fn digest(directory: &Path, names: &[&str]) -> Option<String> {
    let mut digest = Sha256::new();
    for name in names {
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update(normalized_file(&directory.join(name)).ok()?);
        digest.update([0]);
    }
    Some(format!("{:x}", digest.finalize()))
}

/// Events in the plugin's hooks.json that Codex does not run: StopFailure is
/// Claude Code's re-arm after a failed turn, which Codex skips without an
/// error or a trust change. It is no consent change, no approval to ask for
/// and no handler Codex must load (the Python updater's
/// CODEX_SKIPPED_HOOK_EVENTS; the shared consent cases pin both).
pub(super) const CODEX_SKIPPED_HOOK_EVENTS: &[&str] = &["StopFailure"];

/// How the user retries a marketplace pin that failed: the clients' update,
/// because a plain release update stops at "nothing to do" once the daemon
/// runs the release, which it does right after the run that failed, and so
/// never reaches the Codex step again.
const RERUN: &str = "rerun pseudolife-mcp update --clients-only";

/// Whether valid JSON text holds a NaN or Infinity literal: outside strings
/// those are the only tokens with an `N` or an `I`.
fn has_constant_literal(bytes: &[u8]) -> bool {
    let (mut quoted, mut escaped) = (false, false);
    for &byte in bytes {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else if byte == b'"' {
            quoted = true;
        } else if matches!(byte, b'N' | b'I') {
            return true;
        }
    }
    false
}

/// Typed, duplicate-free, conservative consent comparison. This is deliberately
/// not Codex's trust hash; it never writes a trusted_hash or enables a handler.
pub(super) fn manifest(bytes: &[u8]) -> Option<Value> {
    fn normalize_numbers(value: &mut Value) -> Option<()> {
        match value {
            Value::Number(number) => {
                let token = number.to_string();
                let float = token.parse::<f64>().ok()?;
                if !float.is_finite() {
                    return None;
                }
                if token == "-0" || token.contains(['.', 'e', 'E']) {
                    *number = serde_json::Number::from_f64(float)?;
                }
            }
            Value::Array(items) => {
                for item in items {
                    normalize_numbers(item)?;
                }
            }
            Value::Object(items) => {
                for item in items.values_mut() {
                    normalize_numbers(item)?;
                }
            }
            _ => {}
        }
        Some(())
    }
    use crate::cli::pyjson::{J, PAIR_DEPTH, dumps, loads_unique};
    // The oracle parses the whole document first (a duplicate key, also an
    // escaped one, or a NaN/Infinity literal anywhere refuses), then drops
    // the events Codex skips, then validates what is left. serde's arbitrary
    // precision path collapses the integer token -0 to i64 zero, whereas the
    // oracle reads it as a float (and rejects it in u64 fields), so that one
    // numeric spelling outside JSON strings becomes -0.0 before either parse.
    let widened = preserve_negative_zero(std::str::from_utf8(bytes).ok()?.as_bytes());
    let mut parsed = loads_unique(std::str::from_utf8(&widened).ok()?, PAIR_DEPTH).ok()?;
    if has_constant_literal(&widened) {
        return None;
    }
    if let J::Dict(top) = &mut parsed
        && let Some((_, J::Dict(hooks))) = top.iter_mut().find(|(k, _)| k.as_str() == Some("hooks"))
    {
        hooks.retain(|(event, _)| {
            !event
                .as_str()
                .is_some_and(|event| CODEX_SKIPPED_HOOK_EVENTS.contains(&event))
        });
    }
    // What is left, re-spelled: nesting past the oracle's limit, a lone
    // surrogate (serde refuses it) and any non-finite number now refuse only
    // when they sit outside a skipped event.
    let text = dumps(&parsed, false);
    loads_unique(&text, 127).ok()?;
    let mut value: Value = serde_json::from_str(&text).ok()?;
    normalize_numbers(&mut value)?;
    let top = value.as_object_mut()?;
    if top.keys().any(|k| k != "description" && k != "hooks")
        || top
            .get("description")
            .is_some_and(|v| !v.is_null() && !v.is_string())
    {
        return None;
    }
    for (event, groups) in top.get_mut("hooks")?.as_object_mut()? {
        for group in groups.as_array_mut()? {
            if group
                .get("matcher")
                .is_some_and(|v| !v.is_null() && !v.is_string())
            {
                return None;
            }
            for handler in group.get_mut("hooks")?.as_array_mut()? {
                let handler = handler.as_object_mut()?;
                if handler.get("type")?.as_str() != Some("command")
                    || handler.get("command")?.as_str()?.trim().is_empty()
                {
                    return None;
                }
                for field in ["commandWindows", "command_windows", "statusMessage"] {
                    if handler
                        .get(field)
                        .is_some_and(|v| !v.is_null() && !v.is_string())
                    {
                        return None;
                    }
                }
                if handler.contains_key("commandWindows") && handler.contains_key("command_windows")
                {
                    return None;
                }
                if handler.get("async").is_some_and(|v| !v.is_boolean()) {
                    return None;
                }
                for field in ["timeout", "additionalContextLimit"] {
                    if handler.get(field).is_some_and(|v| {
                        !v.is_null() && (v.as_u64().is_none() || v.to_string().starts_with('-'))
                    }) {
                        return None;
                    }
                }
                if event == "SessionEnd" || event == "Interrupt" {
                    let timeout = handler
                        .get("timeout")
                        .and_then(Value::as_u64)
                        .unwrap_or(1)
                        .clamp(1, 3);
                    handler.insert("timeout".into(), json!(timeout));
                }
            }
        }
    }
    Some(value)
}

fn preserve_negative_zero(bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(bytes.len());
    let mut quoted = false;
    let mut escaped = false;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if quoted {
            result.push(byte);
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            quoted = true;
        }
        if bytes[index..].starts_with(b"-0")
            && bytes
                .get(index + 2)
                .is_none_or(|b| matches!(*b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n'))
        {
            result.extend_from_slice(b"-0.0");
            index += 2;
        } else {
            result.push(byte);
            index += 1;
        }
    }
    result
}
fn definitions_match(a: &Path, b: &Path) -> bool {
    normalized_file(&a.join("hooks.json"))
        .ok()
        .and_then(|v| manifest(&v))
        .is_some_and(|left| {
            normalized_file(&b.join("hooks.json"))
                .ok()
                .and_then(|v| manifest(&v))
                == Some(left)
        })
}
fn changed_files(a: &Path, b: &Path) -> Vec<String> {
    SCRIPTS
        .iter()
        .copied()
        .chain(["hooks.json"])
        .filter(|name| normalized_file(&a.join(name)).ok() != normalized_file(&b.join(name)).ok())
        .map(str::to_owned)
        .collect()
}
fn plugin_hooks(home: &Path) -> PathBuf {
    let installed = home
        .join("plugins/cache")
        .join(MARKETPLACE)
        .join("pseudolife-memory/local/hooks");
    if installed.is_dir() {
        installed
    } else {
        home.join(".tmp/marketplaces")
            .join(MARKETPLACE)
            .join("plugin/hooks")
    }
}
fn reference(repo: Option<&Path>, daemon_digest: Option<&str>, plugins: &Path) -> Option<PathBuf> {
    if let Some(repo) = repo {
        return Some(repo.join("plugin/hooks"));
    }
    let record = plugin::plugin_record(plugins).ok()??;
    let path = PathBuf::from(record["installPath"].as_str()?).join("hooks");
    (digest(&path, SCRIPTS).as_deref() == daemon_digest && daemon_digest.is_some()).then_some(path)
}
fn handler_keys(manifest: &Value) -> Option<Vec<String>> {
    let mut keys = Vec::new();
    for (event, groups) in manifest.get("hooks")?.as_object()? {
        let event = event
            .chars()
            .enumerate()
            .fold(String::new(), |mut s, (i, c)| {
                if i > 0 && c.is_ascii_uppercase() {
                    s.push('_');
                }
                s.extend(c.to_lowercase());
                s
            });
        for (g, group) in groups.as_array()?.iter().enumerate() {
            for (h, _) in group["hooks"].as_array()?.iter().enumerate() {
                let key = format!("{PLUGIN}:hooks/hooks.json:{event}:{g}:{h}");
                keys.push(key);
            }
        }
    }
    Some(keys)
}

/// The installed plugin root Codex fingerprints for hook approval, when the
/// hooks in use are its cache copy (not the marketplace clone fallback).
fn cached_plugin_root(home: &Path) -> Option<PathBuf> {
    let root = home
        .join("plugins/cache")
        .join(MARKETPLACE)
        .join("pseudolife-memory/local");
    root.join("hooks").is_dir().then_some(root)
}

/// Codex's approval of the plugin's handlers, judged from its configuration
/// without asking Codex: a handler with no approval is unapproved, and one
/// approved for another plugin bundle is stale (Codex 0.164.0 and later
/// refuse it before it runs). `None` when the manifest names no handlers.
fn approval(
    manifest: &Value,
    config: &toml::Value,
    home: &Path,
) -> Option<crate::setup::codex_hook_trust::Assessment> {
    let keys = handler_keys(manifest)?;
    // The marketplace clone fallback is not what Codex fingerprints: there
    // only handlers without any approval count, as before content binding.
    let root = cached_plugin_root(home);
    Some(crate::setup::codex_hook_trust::assess(
        config,
        &crate::setup::codex_hook_trust::trust_config_file(home),
        PLUGIN,
        root.as_deref(),
        &keys,
    ))
}

/// The served-instructions line for a Codex session whose PseudoLife hook
/// approval Codex will refuse, or `None`. It speaks only on a positively
/// recognised stale approval: an enabled plugin, hooks not switched off, a
/// readable manifest, and at least one handler approved for another plugin
/// bundle with nothing unreadable. Anything else (no Codex home or config,
/// an unknown hash form, missing keys, a fingerprint that cannot be
/// computed) is silent, because a false "hooks are not running" notice is
/// worse than none. It reads Codex's files only and never asks Codex.
///
/// Cost at shim start: it reads `config.toml` and hashes the installed
/// plugin copy once, every file except Python caches. Measured 11 December
/// 2026: a Windows host's installed 0.29.x plugin is 16 files, 217 KB, and
/// this code hashed the checkout's plugin (15 files, 213 KB) in 15-22 ms
/// over six runs of an unoptimised test build on the Windows dev VM's
/// spinning disk; only a Codex-started shim pays it.
pub(crate) fn stale_hook_approval_notice(home: &Path) -> Option<String> {
    let text = fs::read_to_string(home.join("config.toml")).ok()?;
    let config: toml::Value = toml::from_str(&text).ok()?;
    let enabled = config
        .get("plugins")
        .and_then(|v| v.get(PLUGIN))
        .and_then(|v| v.get("enabled"))
        .and_then(toml::Value::as_bool);
    let hooks_off = config
        .get("features")
        .and_then(|v| v.get("hooks"))
        .and_then(toml::Value::as_bool)
        == Some(false);
    if enabled != Some(true) || hooks_off {
        return None;
    }
    let root = cached_plugin_root(home)?;
    let definition = normalized_file(&root.join("hooks/hooks.json"))
        .ok()
        .and_then(|v| manifest(&v))?;
    let assessment = crate::setup::codex_hook_trust::assess(
        &config,
        &crate::setup::codex_hook_trust::trust_config_file(home),
        PLUGIN,
        Some(&root),
        &handler_keys(&definition)?,
    );
    (!assessment.stale.is_empty() && !assessment.unknown).then(|| {
        let events = crate::setup::codex_hook_trust::events(&assessment.stale);
        let consequence = if events.iter().any(|e| e == "SessionStart") {
            ", so this session likely has no briefing or episode handle"
        } else {
            ""
        };
        format!(
            "Pseudolife-MCP: by the plugin's files, Codex approved the PseudoLife {} hooks for an earlier copy of the plugin and is likely not running them{consequence}; `pseudolife-mcp doctor` asks Codex and confirms. If it does, ask the user to approve the PseudoLife handlers in /hooks (Codex CLI) or Settings > Hooks (Codex app) and start a new session.",
            events.join(", ")
        )
    })
}

/// The verdict for handlers approved for another copy of the plugin,
/// naming their hook events.
fn stale_approval(events: &[String]) -> Value {
    json!({"state":"needs-approval","source":"plugin","changed_files":[],"cause":"plugin-contents","stale_events":events,
        "detail":format!("by the plugin's files, Codex approved the PseudoLife {} hooks for an earlier copy of the plugin and refuses to run them until they are approved again (pseudolife-mcp doctor asks Codex and confirms when Codex can be reached): open /hooks in the Codex CLI or Settings > Hooks in the Codex app, approve the PseudoLife handlers, then start a new session", events.join(", "))})
}

fn runtime_status(result: &Value, expected: &[String]) -> &'static str {
    let Some(entries) = result["data"].as_array() else {
        return "unknown";
    };
    if entries.len() != 1
        || entries[0]["errors"]
            .as_array()
            .is_none_or(|v| !v.is_empty())
    {
        return "unknown";
    }
    let Some(hooks) = entries[0]["hooks"].as_array() else {
        return "unknown";
    };
    let mut own = BTreeMap::new();
    let prefix = format!("{PLUGIN}:");
    for hook in hooks {
        let Some(key) = hook["key"].as_str().filter(|key| !key.is_empty()) else {
            return "unknown";
        };
        if !key.starts_with(&prefix) {
            continue;
        }
        if !expected.iter().any(|expected| expected == key) || own.insert(key, hook).is_some() {
            return "unknown";
        }
    }
    if expected.is_empty() || own.len() != expected.len() {
        return "not-loaded";
    }
    if own.values().any(|h| {
        h["enabled"] == true && matches!(h["trustStatus"].as_str(), Some("modified" | "untrusted"))
    }) {
        return "needs-approval";
    }
    if own.values().any(|h| h["enabled"] == false) {
        return "disabled";
    }
    if own
        .values()
        .all(|h| h["enabled"] == true && h["trustStatus"] == "trusted")
    {
        "current"
    } else {
        "unknown"
    }
}

/// What doctor prints for Codex's hooks when Codex itself cannot be asked,
/// or `None` when the file verdict stands without asking (its detail names
/// the next step). Codex's `hooks/list` decides approval whenever it can be
/// asked: the file verdict judges content approvals by a port of Codex's
/// fingerprint, so a stale (`plugin-contents`) or unreadable
/// (`approval-unreadable`) approval is checked with Codex, and its own
/// detail is printed only when Codex cannot answer. Other states, an
/// `unknown` without that cause included, are not approval verdicts.
pub fn codex_hooks_doctor_fallback(checked: &Value) -> Option<String> {
    let state = checked["state"].as_str().unwrap_or("unknown");
    let described = match checked["detail"].as_str().filter(|d| !d.is_empty()) {
        Some(detail) => format!("{state}: {detail}"),
        None => state.to_owned(),
    };
    match (state, checked["cause"].as_str()) {
        ("current" | "needs-approval", None) => Some(state.to_owned()),
        ("needs-approval", Some("plugin-contents")) | ("unknown", Some("approval-unreadable")) => {
            Some(described)
        }
        _ => None,
    }
}

pub fn runtime_hook_line(trust: &str, file_state: &str) -> String {
    let recovery = match trust {
        "current" => return "current".into(),
        "needs-approval" => {
            "Open /hooks in the Codex CLI or Settings > Hooks in the Codex app. Review and trust the Pseudolife handlers, then start a new session."
        }
        "disabled" => {
            "If you want these hooks enabled, enable the Pseudolife handlers in Codex /hooks, then start a new session."
        }
        "not-loaded" => {
            "Check that the Pseudolife plugin is installed and enabled in Codex's plugin manager, then start a new session."
        }
        _ => return file_state.into(),
    };
    format!("{trust}: {recovery}")
}

pub async fn runtime_hook_status() -> &'static str {
    use crate::setup::codex::{Client, Rpc};
    let home = registrations::codex_home();
    let Some(executable) = codex_executable(&home) else {
        return "unknown";
    };
    let Some(expected) = normalized_file(&plugin_hooks(&home).join("hooks.json"))
        .ok()
        .and_then(|v| manifest(&v))
        .and_then(|v| handler_keys(&v))
    else {
        return "unknown";
    };
    let Ok(cwd) = std::env::current_dir() else {
        return "unknown";
    };
    let Ok(mut client) = Client::open(&executable, &home, &cwd).await else {
        return "unknown";
    };
    let result = client.rpc("hooks/list", json!({"cwds":[cwd]})).await;
    client.close().await;
    result
        .map(|v| runtime_status(&v, &expected))
        .unwrap_or("unknown")
}

/// The release this run's shim step installed or found
/// (`installed:<version>` or `current:<version>`), or `None`.
pub(super) fn shim_release(shim: &Value) -> Option<String> {
    let state = shim["state"].as_str()?;
    let version = state
        .strip_prefix("installed:")
        .or_else(|| state.strip_prefix("current:"))?;
    Some(version.strip_prefix('v').unwrap_or(version).to_owned())
}

/// The update's Codex step. A release update first pins Codex's PseudoLife
/// marketplace to `release`, the version the shim step reported (#2290;
/// `setup::codex::marketplace`), approving the hooks again around that pin
/// when the user said yes (`setup::codex::reapproval`), then checks the
/// hooks against what Codex installed. Checkout mode never moves the ref.
pub fn codex_step(
    repo: Option<&Path>,
    daemon_digest: Option<&str>,
    shim: &Value,
    options: &super::super::Options,
) -> Value {
    let home = match super::super::update_home(std::env::var_os("CODEX_HOME").as_deref()) {
        Ok(home) => home,
        Err(reason) => return json!({"state":"failed", "detail":reason}),
    };
    if let Some(report) = profile_refusal_or_skip(&home) {
        return report;
    }
    let mut result = step_around(
        &home,
        repo,
        daemon_digest,
        shim,
        &plugins_root(),
        &NativeRunner,
        &pin_in_codex,
        &|home, version, settled, pin| {
            reapprove_around_pin(home, version, settled, pin, &|| {
                if options.check {
                    return None;
                }
                ask_consent(home, version, !options.unattended && !options.as_json)
                    .unwrap_or_else(|reason| Some(Choice::Unavailable(reason)))
            })
        },
    );
    if result["state"] == "deferred" {
        finish_retry(
            &mut result["reapproval"],
            shim,
            &options.daemon_url,
            options.allow_downgrade,
        );
    }
    result
}

/// Use the launcher this update installed. PATH may still select a standalone
/// older updater whose client-only handoff closes stdin on every retry.
pub(super) fn finish_retry(report: &mut Value, shim: &Value, url: &str, downgrade: bool) {
    let reason = report["reason"].as_str().unwrap_or_default();
    let Some(launcher) = shim["launcher"]
        .as_str()
        .filter(|path| Path::new(path).is_absolute() && !path.contains(char::is_control))
    else {
        report["detail"] = json!(format!(
            "Codex plugin refresh deferred ({reason}). The updated launcher path is unavailable. Run native client setup again before retrying."
        ));
        return;
    };
    // A deferred pin always follows a successful shim release step.
    let Some(version) = shim_release(shim) else {
        return;
    };
    let endpoint = reqwest::Url::parse(url).ok().filter(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && u.path() == "/"
    });
    let mut words = vec![
        launcher.into(),
        "update".into(),
        "--clients-only".into(),
        "--tag".into(),
        version,
        "--daemon-url".into(),
        endpoint
            .as_ref()
            .map(|u| u.as_str().trim_end_matches('/'))
            .unwrap_or("<your-daemon-url>")
            .into(),
    ];
    if downgrade {
        words.push("--allow-downgrade".into());
    }
    let retry = restart::quoted_command(&words);
    let shell = if cfg!(windows) {
        "PowerShell"
    } else {
        "a terminal"
    };
    let replace = if endpoint.is_none() {
        " Replace <your-daemon-url> with the original daemon URL."
    } else {
        ""
    };
    report["detail"] = json!(format!(
        "Codex plugin refresh deferred ({reason}).{replace} To set or change your choice, append --codex-hook-trust yes or --codex-hook-trust no. Keep the same working directory and CODEX_HOME. To finish, run in {shell}:\n{retry}"
    ));
    report["retry"] = json!(retry);
}

/// What runs in place of the pin: given the Codex home, the release, what
/// `marketplace::settled` decided from the files and the pin itself, it
/// returns the pin's report and the re-approval's, if one ran.
pub(super) type Around<'a> = dyn Fn(&Path, &str, Option<Value>, &dyn Fn(&Path, &str) -> Value) -> (Value, Option<Value>)
    + 'a;

/// The pin alone, with no re-approval around it.
pub(super) fn pin_only(
    home: &Path,
    version: &str,
    settled: Option<Value>,
    pin: &dyn Fn(&Path, &str) -> Value,
) -> (Value, Option<Value>) {
    (settled.unwrap_or_else(|| pin(home, version)), None)
}

/// [`step_around`] with the pin alone, no re-approval around it.
#[cfg(test)]
pub(super) fn step_with(
    home: &Path,
    repo: Option<&Path>,
    daemon_digest: Option<&str>,
    shim: &Value,
    plugins: &Path,
    runner: &impl Runner,
    pin: &dyn Fn(&Path, &str) -> Value,
) -> Value {
    step_around(
        home,
        repo,
        daemon_digest,
        shim,
        plugins,
        runner,
        pin,
        &pin_only,
    )
}

/// [`codex_step`] over the Codex home `home` and Claude Code's plugin root
/// `plugins`, with `pin` standing in for the pin in a Codex app-server.
///
/// The pin runs only in release mode, when no manual hook copies are in use
/// and the user's configuration names the PseudoLife plugin and
/// marketplace, to the release the shim step reported (`shim`); without one
/// it says so and pins nothing. Codex is not started when the files decide
/// it. After a pin that moved or verified the copy, or that failed and put
/// the old ref back, the check does not refresh through `codex plugin
/// marketplace upgrade`: the copy is already at the release, and after a
/// failure that upgrade would follow the old ref, the default branch
/// included. A marketplace the pin left as the user set it (a branch, a
/// fork) keeps the guarded upgrade, which refuses a changed hook definition.
///
/// `around` runs in place of the pin, so the re-approval's checks come
/// before it and its write after; its report is the step's `reapproval`.
/// It runs exactly where the pin does.
#[allow(clippy::too_many_arguments)]
pub(super) fn step_around(
    home: &Path,
    repo: Option<&Path>,
    daemon_digest: Option<&str>,
    shim: &Value,
    plugins: &Path,
    runner: &impl Runner,
    pin: &dyn Fn(&Path, &str) -> Value,
    around: &Around<'_>,
) -> Value {
    use crate::setup::codex::marketplace;
    let applies =
        repo.is_none() && !home.join("pseudolife/hooks").is_dir() && marketplace::wanted(home);
    let mut reapproval = None;
    let pinned = applies.then(|| match shim_release(shim) {
        Some(version) => {
            let (pinned, again) =
                around(home, &version, marketplace::settled(home, &version), pin);
            reapproval = again;
            pinned
        }
        None => marketplace::report(
            marketplace::LEFT,
            format!(
                "Codex's PseudoLife marketplace was not pinned: the shim step reported no installed release ({}), and the pin follows only that release",
                shim["state"].as_str().unwrap_or("no shim step")
            ),
        ),
    });
    // Neither the pin nor the fallback marketplace upgrade may move a
    // working copy before the user can answer. Skip the stale-copy advice too.
    if let Some(deferred) = pinned.as_ref().filter(|p| p["state"] == "deferred") {
        return deferred.clone();
    }
    let at_release = pinned.as_ref().is_some_and(|p| {
        matches!(
            p["state"].as_str(),
            Some(marketplace::PINNED | marketplace::CURRENT)
        )
    });
    let mut report = check_in(
        home,
        repo,
        daemon_digest,
        refreshes_after(pinned.as_ref()),
        runner,
        plugins,
    );
    if at_release && matches!(report["state"].as_str(), Some("behind" | "stale")) {
        let reference = pinned.as_ref().unwrap()["ref"]
            .as_str()
            .unwrap_or("this release");
        report["detail"] = json!(format!(
            "Codex's plugin copy is release {reference}, which its marketplace now follows, but the daemon serves other hooks; update the daemon and the clients to one release (pseudolife-mcp update), then review Codex /hooks"
        ));
    }
    let failed = pinned
        .as_ref()
        .is_some_and(|p| p["state"] == marketplace::FAILED);
    if failed && report["source"] == "plugin" {
        // The advice of the check would refresh through the marketplace,
        // which after a failed pin follows its previous ref (the default
        // branch included): the next step is the pin again.
        let detail = match report["state"].as_str() {
            Some("plugin-managed") => Some(
                "Codex runs the plugin's hooks but its copy is missing, and its marketplace was not pinned to the release (the line above says why); rerun the clients' update (pseudolife-mcp update --clients-only), and if the copy is still missing, reinstall it with Codex closed (codex plugin add pseudolife-memory@pseudolife-mcp), then inspect /hooks",
            ),
            Some("behind") => Some(
                "Codex's plugin scripts are behind, and its marketplace was not pinned to the release (the line above says why); rerun the clients' update (pseudolife-mcp update --clients-only), which pins the marketplace and refreshes the copy",
            ),
            Some("stale") => Some(
                "Codex's hook definition changed or could not be verified, and its marketplace was not pinned to the release (the line above says why); rerun the clients' update (pseudolife-mcp update --clients-only), which pins the marketplace and refreshes the copy, then review /hooks before approving",
            ),
            _ => None,
        };
        if let Some(detail) = detail {
            report["detail"] = json!(detail);
        }
    }
    if let Some(pinned) = pinned {
        report["marketplace"] = pinned;
    }
    if let Some(reapproval) = reapproval {
        report["reapproval"] = reapproval;
    }
    report
}

/// The two Codex sessions of the hook re-approval: [`RealCodex`] starts
/// the user's Codex for each; tests stand in for it.
pub(super) trait ReapprovalCodex {
    /// Whether there is a Codex CLI to start.
    fn found(&self) -> bool;
    /// [`reapproval::prepare`] in a Codex with plugins off, before the pin
    /// (one with plugins on would start Codex's own marketplace refresh).
    fn before(
        &self,
        home: &Path,
        scratch: &Path,
        version: &str,
        settled: bool,
    ) -> reapproval::Before;
    /// [`reapproval::finish`] in a Codex with plugins on, which lists the
    /// plugin's hooks, after the pin.
    fn after(
        &self,
        home: &Path,
        scratch: &Path,
        prepared: reapproval::Prepared,
        pinned: &Value,
    ) -> Value;
}

/// The user's Codex CLI, when one is installed.
struct RealCodex(Option<PathBuf>);

impl ReapprovalCodex for RealCodex {
    fn found(&self) -> bool {
        self.0.is_some()
    }

    fn before(
        &self,
        home: &Path,
        scratch: &Path,
        version: &str,
        settled: bool,
    ) -> reapproval::Before {
        use crate::setup::codex::{Client, marketplace};
        let Some(executable) = &self.0 else {
            return reapproval::Before::Done(not_found());
        };
        let fetch =
            |source: &str, tag: &str, dest: &Path| fetch_release(&NativeRunner, source, tag, dest);
        super::super::seams::block_on(async {
            match Client::open_with_overrides(executable, home, scratch, &marketplace::overrides())
                .await
            {
                Ok(mut client) => {
                    let agent = client.user_agent().map(str::to_owned);
                    let before = reapproval::prepare(
                        &mut client,
                        home,
                        scratch,
                        version,
                        agent.as_deref(),
                        scratch,
                        &fetch,
                        settled,
                    )
                    .await;
                    client.close().await;
                    before
                }
                // Before the retry entry: a rerun would find nothing to carry.
                Err(error) => reapproval::Before::Done(reapproval::refused(
                    format!("Codex could not be started ({error})"),
                    reapproval::APPROVE_ONCE,
                )),
            }
        })
    }

    fn after(
        &self,
        home: &Path,
        scratch: &Path,
        prepared: reapproval::Prepared,
        pinned: &Value,
    ) -> Value {
        use crate::setup::codex::Client;
        let Some(executable) = &self.0 else {
            return not_found();
        };
        let retry = reapproval::rerun(prepared.release());
        super::super::seams::block_on(async {
            match Client::open(executable, home, scratch).await {
                Ok(mut client) => {
                    let again =
                        reapproval::finish(&mut client, home, scratch, prepared, pinned).await;
                    client.close().await;
                    again
                }
                // The retry entry exists: a rerun finishes from it.
                Err(error) => {
                    reapproval::refused(format!("Codex could not be started ({error})"), &retry)
                }
            }
        })
    }
}

fn not_found() -> Value {
    reapproval::refused("the Codex CLI was not found", reapproval::APPROVE_ONCE)
}

/// Config files alone cannot tell us whether another layer owns the pin.
/// Keep plugins off so the question itself cannot trigger an auto-update.
fn pin_candidate(home: &Path, version: &str) -> Result<Option<String>, &'static str> {
    use crate::setup::codex::{Client, Rpc, marketplace};
    const CLI: &str = "Codex CLI unavailable. Install Codex or check PATH and PSEUDOLIFE_CODEX_BIN";
    const POLICY: &str =
        "could not read Codex hook policy. Check Codex requirements.toml and update the Codex CLI";
    let executable = codex_executable(home).ok_or(CLI)?;
    let target = marketplace::release_ref(version).ok_or("use a published release version")?;
    let scratch = reapproval::Scratch::new(
        super::super::seams::private_scratch("pseudolife-consent").map_err(
            |_| "could not create a private folder. Check temporary folder access and free space",
        )?,
    );
    super::super::seams::block_on(async {
        let mut client = Client::open_with_overrides(
            &executable,
            home,
            scratch.path(),
            &marketplace::overrides(),
        )
        .await
        .map_err(|_| CLI)?;
        let read = client.read_config(scratch.path()).await;
        let policy = client.rpc("configRequirements/read", json!({})).await;
        client.close().await;
        let read = read.map_err(
            |_| "could not read Codex configuration. Check config.toml and requirements.toml",
        )?;
        let Some(candidate) = candidate_version(&read, home, &target) else {
            return Ok(None);
        };
        let managed = managed_only(&policy.map_err(|_| POLICY)?).ok_or(POLICY)?;
        Ok((!managed).then_some(candidate))
    })
}

/// Policy can disable plugin hooks while leaving their hashes in config.toml.
/// An unreadable response cannot establish that the prompt applies.
pub(super) fn managed_only(policy: &Value) -> Option<bool> {
    match policy.get("requirements")? {
        Value::Null => Some(false),
        Value::Object(settings) => match settings.get("allowManagedHooksOnly") {
            None | Some(Value::Null) => Some(false),
            Some(value) => value.as_bool(),
        },
        _ => None,
    }
}

pub(super) fn candidate_version(read: &Value, home: &Path, target: &str) -> Option<String> {
    use crate::setup::codex::{marketplace, user_config};
    let user = user_config(read, home).ok()?;
    // Layers are strongest first. The probe itself disables plugins in
    // sessionFlags, masking the effective setting in the merged config.
    let plugins = read["layers"]
        .as_array()?
        .iter()
        .filter(|layer| {
            layer["name"]["type"] != "sessionFlags" && layer["disabledReason"].is_null()
        })
        .find_map(|layer| layer["config"]["features"]["plugins"].as_bool());
    if plugins == Some(false)
        || read["config"]["plugins"][PLUGIN]["enabled"] == false
        || read["config"]["features"]["hooks"] == false
    {
        return None;
    }
    match marketplace::decide(read, &user, target) {
        marketplace::Decision::Pin { .. } | marketplace::Decision::Current => Some(user.version),
        _ => None,
    }
}

pub(super) enum Choice {
    Ineligible,
    Unavailable(&'static str),
    Answer(Consent),
}

fn ask_consent(home: &Path, version: &str, attended: bool) -> Result<Option<Choice>, &'static str> {
    let Some(before) = pin_candidate(home, version)? else {
        return Ok(Some(Choice::Ineligible));
    };
    if !attended {
        return Ok(None);
    }
    let Some(answer) = super::super::terminal_answer("PseudoLife's Codex hooks run outside the sandbox, and their scripts can change with each release.\nLet this and later updates reapprove your approved hooks for each release they install? Otherwise review them in Codex after each plugin change. [y/N] ").and_then(|line| parse_answer(&line)) else {
        return Ok(None);
    };
    if pin_candidate(home, version)?.as_ref() != Some(&before) {
        return Ok(Some(Choice::Unavailable(
            "Codex settings changed while waiting. Review the current settings before retrying",
        )));
    }
    Ok(Some(Choice::Answer(answer)))
}

pub(super) fn parse_answer(line: &str) -> Option<Consent> {
    if !line.ends_with('\n') {
        return None;
    }
    match line.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Some(Consent::Yes),
        "" | "n" | "no" => Some(Consent::No),
        _ => None,
    }
}

/// Only a release pin that could replace an approved copy needs a decision.
/// A client-only hand-off from an older updater has closed stdin. Never
/// reopen a terminal or interpret its EOF as an answer.
pub(super) fn first_upgrade(home: &Path, ask: &dyn Fn() -> Option<Choice>) -> Option<Value> {
    if consent::read(home) != Recorded::Absent {
        return None;
    }
    let root = cached_plugin_root(home)?;
    let keys = handler_keys(&manifest(
        &normalized_file(&root.join("hooks/hooks.json")).ok()?,
    )?)?;
    if !reapproval::has_current_approval(home, &keys) {
        return None;
    }
    let defer = |reason: &str| {
        json!({
            "state": "deferred", "detail": "kept the installed Codex plugin and its hook approvals",
            "reapproval": {"state": "deferred", "reason": reason}
        })
    };
    let answer = match ask() {
        Some(Choice::Ineligible) => return None,
        Some(Choice::Answer(answer)) => answer,
        Some(Choice::Unavailable(reason)) => return Some(defer(reason)),
        None => return Some(defer("no answer recorded")),
    };
    if !reapproval::has_current_approval(home, &keys) {
        return Some(defer("the approved hooks changed while waiting"));
    }
    match consent::write_first(home, answer) {
        Ok(_) => None,
        Err(error) => Some(defer(&error)),
    }
}

/// The re-approval around the real pin, with the user's Codex.
pub(super) fn reapprove_around_pin(
    home: &Path,
    version: &str,
    settled: Option<Value>,
    pin: &dyn Fn(&Path, &str) -> Value,
    ask: &dyn Fn() -> Option<Choice>,
) -> (Value, Option<Value>) {
    if settled.is_none()
        && let Some(deferred) = first_upgrade(home, ask)
    {
        return (deferred, None);
    }
    reapprove_with(
        home,
        version,
        settled,
        pin,
        &RealCodex(codex_executable(home)),
    )
}

/// The re-approval around the pin: its read-only checks and the release
/// clone before the pin, the pin, then the verification and write. Codex is
/// not started without a recorded yes, nor for a marketplace the pin leaves
/// as the user set it, and no second Codex starts when the pin's outcome
/// leaves nothing to approve. Best effort: every outcome is a report and
/// the scratch folder goes on every path.
pub(super) fn reapprove_with(
    home: &Path,
    version: &str,
    settled: Option<Value>,
    pin: &dyn Fn(&Path, &str) -> Value,
    codex: &impl ReapprovalCodex,
) -> (Value, Option<Value>) {
    use crate::setup::codex::marketplace;
    use reapproval::Before;
    let left = settled
        .as_ref()
        .is_some_and(|s| s["state"] == marketplace::LEFT);
    if left {
        return pin_only(home, version, settled, pin);
    }
    if let Some(done) = reapproval::gate(home) {
        return (pin_only(home, version, settled, pin).0, Some(done));
    }
    // A refusal made before the pin stands only if the pin then followed
    // the release (see `reapproval::unpinned`).
    let refuse_around_pin = |refused: Value| {
        let pinned = pin_only(home, version, settled.clone(), pin).0;
        let done = reapproval::unpinned(home, &pinned).unwrap_or(refused);
        (pinned, Some(done))
    };
    if !codex.found() {
        return refuse_around_pin(not_found());
    }
    let scratch = match super::super::seams::private_scratch("pseudolife-native-codex-hooks") {
        Ok(scratch) => scratch,
        Err(error) => {
            // Before the retry entry: a rerun would find nothing to carry.
            return refuse_around_pin(reapproval::refused(
                format!("no private folder to work in ({error})"),
                reapproval::APPROVE_ONCE,
            ));
        }
    };
    let before = codex.before(home, &scratch, version, settled.is_some());
    let pinned = pin_only(home, version, settled, pin).0;
    let again = match before {
        // A report made before the pin holds only if the pin then followed
        // the release; one that left the marketplace (or found none) makes
        // it quiet.
        Before::Done(report) => reapproval::unpinned(home, &pinned).unwrap_or(report),
        Before::Ready(prepared) => match reapproval::check_pin(home, &prepared, &pinned) {
            Some(done) => done,
            None => codex.after(home, &scratch, prepared, &pinned),
        },
    };
    let _ = fs::remove_dir_all(&scratch);
    (pinned, Some(again))
}

/// Release tag `tag` of the git repository `source`, cloned into `dest`
/// with only `plugin/` checked out, by the system git Codex also clones
/// with, so the user's line-ending settings apply alike. Each git step is
/// bounded to two minutes and never prompts.
pub(super) fn fetch_release(
    runner: &impl Runner,
    source: &str,
    tag: &str,
    dest: &Path,
) -> Result<(), String> {
    let git = registrations::absolute_command("git")
        .ok_or("git was not found on an absolute PATH entry")?;
    let dest_text = dest
        .to_str()
        .ok_or("the temporary folder's path is not Unicode")?;
    let ssh_default = if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        vec![("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")]
    } else {
        vec![]
    };
    let clone = runner.run(
        &git,
        &[
            "clone",
            "--quiet",
            "--depth",
            "1",
            "--branch",
            tag,
            "--filter=blob:none",
            "--sparse",
            "--no-tags",
            "--",
            source,
            dest_text,
        ],
        None,
        Duration::from_secs(120),
        &ssh_default,
    );
    if clone.code != 0 {
        return Err(format!("git clone exited with {}", clone.code));
    }
    let sparse = runner.run(
        &git,
        &["-C", dest_text, "sparse-checkout", "set", "plugin"],
        None,
        Duration::from_secs(120),
        &ssh_default,
    );
    if sparse.code != 0 {
        return Err(format!("git sparse-checkout exited with {}", sparse.code));
    }
    Ok(())
}

/// The step that brings Codex's plugin copy to the hooks to approve, by the
/// pin's outcome in the Codex step's `report["marketplace"]`: none when the
/// copy is the release (pinned or current); the update again after a failed
/// pin, since a marketplace refresh then follows the previous ref; Codex's
/// own refresh for a marketplace the pin left as the user set it (a branch
/// or fork they follow) or never tried (checkout mode, a home without the
/// marketplace in its configuration).
pub(super) fn refresh_step(report: &Value) -> Option<&'static str> {
    use crate::setup::codex::marketplace;
    match report["marketplace"]["state"].as_str() {
        Some(marketplace::PINNED | marketplace::CURRENT) => None,
        Some(marketplace::FAILED) => Some(
            "Rerun the clients' update (pseudolife-mcp update --clients-only), which pins Codex's marketplace to the release and refreshes its copy; the marketplace line above says why this run's pin did not land.",
        ),
        _ => Some(
            "Update the plugin in Codex's plugin manager, or run codex plugin marketplace upgrade pseudolife-mcp.",
        ),
    }
}

/// Whether the hook check may refresh through `codex plugin marketplace
/// upgrade` after the pin's outcome `pinned` ([`step_around`] says why).
pub(super) fn refreshes_after(pinned: Option<&Value>) -> bool {
    use crate::setup::codex::marketplace;
    !pinned.is_some_and(|p| {
        matches!(
            p["state"].as_str(),
            Some(marketplace::PINNED | marketplace::CURRENT | marketplace::FAILED)
        )
    })
}

/// The pin in a Codex app-server of its own, started with plugins off
/// (`marketplace::overrides`) in a private scratch folder.
pub(super) fn pin_in_codex(home: &Path, version: &str) -> Value {
    use crate::setup::codex::{Client, marketplace};
    let failed = |detail: String| marketplace::report(marketplace::FAILED, detail);
    let Some(executable) = codex_executable(home) else {
        return failed(
            "the Codex CLI was not found, so its PseudoLife marketplace was not pinned; nothing changed".into(),
        );
    };
    let scratch = match super::super::seams::private_scratch("pseudolife-native-codex-pin") {
        Ok(scratch) => scratch,
        Err(error) => {
            return failed(format!(
                "no private folder to start Codex in ({error}), so its PseudoLife marketplace was not pinned; nothing changed"
            ));
        }
    };
    let pinned = super::super::seams::block_on(async {
        match Client::open_with_overrides(&executable, home, &scratch, &marketplace::overrides())
            .await
        {
            Ok(mut client) => {
                let pinned = marketplace::pin(&mut client, home, &scratch, version, RERUN).await;
                client.close().await;
                pinned
            }
            Err(error) => failed(format!(
                "Codex could not be started to pin its PseudoLife marketplace ({error}); nothing changed; {RERUN} to retry"
            )),
        }
    });
    let _ = fs::remove_dir_all(&scratch);
    pinned
}

pub fn check_codex_hooks(repo: Option<&Path>, daemon_digest: Option<&str>, refresh: bool) -> Value {
    check_with(
        &registrations::codex_home(),
        repo,
        daemon_digest,
        refresh,
        &NativeRunner,
    )
}
pub(super) fn check_with(
    home: &Path,
    repo: Option<&Path>,
    daemon_digest: Option<&str>,
    refresh: bool,
    runner: &impl Runner,
) -> Value {
    check_in(home, repo, daemon_digest, refresh, runner, &plugins_root())
}

fn not_configured(home: &Path) -> Value {
    // Missing files are normal in a new profile. A missing link target
    // can hide an existing plugin or manual hooks from either probe.
    for path in [home.join("config.toml"), home.join("pseudolife/hooks")] {
        if crate::setup::codex::resolved_path(&path).is_err() {
            return result(
                "failed",
                "The Codex profile, config or hook path is unavailable. Restore the link target or set CODEX_HOME to the intended trusted directory, then retry.",
            );
        }
    }
    result(
        "not-configured",
        "no Codex hook copies or plugin under the Codex home",
    )
}

fn plugin_config(home: &Path) -> Result<Option<toml::Value>, String> {
    let Some(bytes) = registrations::read_optional(&home.join("config.toml"))? else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| "Codex config is not UTF-8; hook approval is unknown")?;
    let config: toml::Value = toml::from_str(text)
        .map_err(|_| "Codex config is not valid TOML; hook approval is unknown")?;
    Ok((config.get("plugins").and_then(|v| v.get(PLUGIN)).is_some()
        || text.contains(&format!("\"{PLUGIN}\"")))
    .then_some(config))
}

/// The client-config policy may establish that there is nothing to update.
/// Only the stricter private-path policy can let the hook step proceed.
fn profile_refusal_or_skip(home: &Path) -> Option<Value> {
    if crate::private_path::check_path(home).is_ok() {
        return None;
    }
    if crate::private_path::check_client_config_ancestors(&home.join("config.toml")).is_ok()
        && matches!(home.join("pseudolife/hooks").try_exists(), Ok(false))
        && matches!(plugin_config(home), Ok(None))
    {
        return Some(not_configured(home));
    }
    Some(result("failed", super::super::INVALID_PROFILE))
}

/// [`check_with`] with Claude Code's plugin root `plugins`, where a release
/// update finds the daemon's scripts to compare with.
fn check_in(
    home: &Path,
    repo: Option<&Path>,
    daemon_digest: Option<&str>,
    refresh: bool,
    runner: &impl Runner,
    plugins: &Path,
) -> Value {
    let outcome = (|| -> Result<Value, String> {
        let manual = home.join("pseudolife/hooks");
        if manual.is_dir() {
            return manual_hooks(home, repo, refresh);
        }
        let Some(config) = plugin_config(home)? else {
            return Ok(not_configured(home));
        };
        let installed = plugin_hooks(home);
        let reference = reference(repo, daemon_digest, plugins);
        let current = repo
            .and_then(|r| digest(&r.join("plugin/hooks"), SCRIPTS))
            .or_else(|| daemon_digest.map(str::to_owned));
        let Some(current) = current else {
            return Ok(result(
                "unknown",
                "Codex runs the plugin's hooks; no checkout or daemon hooks_digest to compare",
            ));
        };
        if !installed.is_dir() {
            return Ok(
                json!({"state":"plugin-managed","source":"plugin","changed_files":null,"detail":"Codex runs the plugin's hooks; refresh its missing copy through Codex's plugin manager, then inspect /hooks"}),
            );
        }
        let changed = reference.as_ref().map(|r| changed_files(&installed, r));
        let definition = normalized_file(&installed.join("hooks.json"))
            .ok()
            .and_then(|v| manifest(&v));
        let definitions = reference
            .as_ref()
            .is_none_or(|r| definitions_match(&installed, r));
        if digest(&installed, SCRIPTS).as_deref() == Some(&current) && definitions {
            if refresh && changed.as_ref().is_some_and(|v| !v.is_empty()) {
                return Ok(upgrade(
                    home,
                    repo,
                    daemon_digest,
                    changed.unwrap(),
                    runner,
                    plugins,
                ));
            }
            let Some(definition) = definition else {
                return Ok(
                    json!({"state":"unknown","source":"plugin","changed_files":[],"detail":"Codex hooks.json could not be verified; handler approval is unknown"}),
                );
            };
            let approval = approval(&definition, &config, home);
            if let Some(a) = approval
                .as_ref()
                .filter(|a| !a.stale.is_empty() && !a.unknown)
            {
                return Ok(stale_approval(&crate::setup::codex_hook_trust::events(
                    &a.stale,
                )));
            }
            if approval.as_ref().is_some_and(|a| a.unapproved > 0) {
                return Ok(
                    json!({"state":"needs-approval","source":"plugin","changed_files":[],"detail":"Codex skips plugin hook handlers without approval; open /hooks in a Codex session and approve the PseudoLife handlers"}),
                );
            }
            if approval.as_ref().is_some_and(|a| a.unknown) {
                return Ok(
                    json!({"state":"unknown","source":"plugin","changed_files":[],"cause":"approval-unreadable","detail":"Codex's approval of the PseudoLife hooks could not be checked against the installed plugin copy; open /hooks in a Codex session to review it"}),
                );
            }
            return Ok(result(
                "current",
                "Codex's plugin hook copy matches the current scripts",
            ));
        }
        if definitions && changed.as_ref().is_some_and(|v| !v.is_empty()) {
            if refresh {
                return Ok(upgrade(
                    home,
                    repo,
                    daemon_digest,
                    changed.unwrap(),
                    runner,
                    plugins,
                ));
            }
            return Ok(
                json!({"state":"behind","source":"plugin","changed_files":changed,"detail":"Codex's plugin scripts are behind; the installed approved definitions are equivalent"}),
            );
        }
        Ok(
            json!({"state":"stale","source":"plugin","changed_files":changed,"detail":"Codex's hook definition changed or could not be verified; update through Codex's plugin manager and review /hooks before approving"}),
        )
    })();
    outcome.unwrap_or_else(|detail| result("failed", detail))
}

fn codex_executable(home: &Path) -> Option<PathBuf> {
    let explicit = std::env::var("PSEUDOLIFE_CODEX_BIN")
        .ok()
        .is_some_and(|v| !v.trim().is_empty());
    if let Some(path) = crate::board::doorbell::resolve_command(|k| std::env::var(k).ok()) {
        return Some(path);
    }
    if explicit {
        return None;
    }
    let path = home
        .join("packages/standalone/current/bin")
        .join(if cfg!(windows) { "codex.exe" } else { "codex" });
    path.is_file().then_some(path)
}
fn offered_manifest(home: &Path, runner: &impl Runner) -> Result<Value, String> {
    let git = registrations::absolute_command("git")
        .ok_or("git was not found on an absolute PATH entry")?;
    let config = registrations::read_optional(&home.join("config.toml"))?
        .ok_or("Codex configuration is missing")?;
    let config: toml::Value =
        toml::from_str(std::str::from_utf8(&config).map_err(|_| "Codex config is not UTF-8")?)
            .map_err(|_| "Codex config is not valid TOML")?;
    let table = config
        .get("marketplaces")
        .and_then(|v| v.get(MARKETPLACE))
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| "invalid marketplace table")?;
    let table = if table
        .as_ref()
        .and_then(|v| v.get("source"))
        .and_then(Value::as_str)
        .is_some()
    {
        table.unwrap()
    } else {
        read_json(
            &home
                .join(".tmp/marketplaces")
                .join(MARKETPLACE)
                .join(".codex-marketplace-install.json"),
        )?
    };
    if table
        .get("source_type")
        .and_then(Value::as_str)
        .unwrap_or("git")
        != "git"
    {
        return Err("marketplace is not a git source".into());
    }
    let source = table["source"]
        .as_str()
        .ok_or("marketplace names no git source")?;
    let reference = table
        .get("ref")
        .or_else(|| table.get("ref_name"))
        .and_then(Value::as_str);
    let scratch = super::super::seams::private_scratch("pseudolife-native-codex")?;
    let outcome = (|| {
        let clone = scratch.join("m");
        let clone_text = clone.to_str().ok_or("temporary directory is not Unicode")?;
        let mut args = vec![
            "clone",
            "--quiet",
            "--depth",
            "1",
            "--filter=blob:none",
            "--no-checkout",
        ];
        if let Some(reference) = reference {
            args.extend(["--branch", reference]);
        }
        args.extend(["--", source, clone_text]);
        let ssh_default = if std::env::var_os("GIT_SSH_COMMAND").is_none() {
            vec![("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")]
        } else {
            vec![]
        };
        if runner
            .run(&git, &args, None, Duration::from_secs(120), &ssh_default)
            .code
            != 0
        {
            return Err("could not fetch marketplace definition; existing copy retained".into());
        }
        let output = runner.run(
            &git,
            &["-C", clone_text, "show", "HEAD:plugin/hooks/hooks.json"],
            None,
            Duration::from_secs(120),
            &[],
        );
        if output.code != 0 {
            return Err("could not read marketplace definition; existing copy retained".into());
        }
        manifest(&output.bytes).ok_or_else(|| {
            "marketplace definition is invalid or unsupported; existing copy retained".into()
        })
    })();
    let _ = fs::remove_dir_all(&scratch);
    outcome
}
fn upgrade(
    home: &Path,
    repo: Option<&Path>,
    daemon_digest: Option<&str>,
    changed: Vec<String>,
    runner: &impl Runner,
    plugins: &Path,
) -> Value {
    let stays = |detail: &str| json!({"state":"behind","source":"plugin","changed_files":changed,"detail":detail});
    let Some(codex) = codex_executable(home) else {
        return stays(
            "Codex CLI was not found or its configured path is invalid; installed hooks retained; update in Codex's plugin manager",
        );
    };
    let offered = match offered_manifest(home, runner) {
        Ok(value) => value,
        Err(detail) => return stays(&detail),
    };
    let installed = normalized_file(&plugin_hooks(home).join("hooks.json"))
        .ok()
        .and_then(|v| manifest(&v));
    if installed.as_ref() != Some(&offered) {
        return stays(
            "the marketplace changes the approved hook definition; automatic refresh skipped; update in Codex's plugin manager, then review and approve /hooks",
        );
    }
    let output = runner.run(
        &codex,
        &["plugin", "marketplace", "upgrade", MARKETPLACE, "--json"],
        None,
        Duration::from_secs(300),
        &[("CODEX_HOME", home.to_str().unwrap_or(""))],
    );
    let report = output.json();
    if output.code != 0
        || report.as_ref().is_none_or(|r| {
            r.get("errors")
                .and_then(Value::as_array)
                .is_some_and(|e| !e.is_empty())
        })
    {
        return stays(
            "Codex marketplace upgrade did not verify; installed hooks were not marked current; rerun codex plugin marketplace upgrade pseudolife-mcp",
        );
    }
    let after = check_in(home, repo, daemon_digest, false, runner, plugins);
    if after["state"] == "current"
        && report
            .as_ref()
            .and_then(|r| r.get("upgradedRoots"))
            .and_then(Value::as_array)
            .is_some_and(|v| !v.is_empty())
    {
        return json!({"state":"refreshed","source":"plugin","changed_files":changed,"detail":"Codex's plugin copy refreshed through its marketplace manager; normalized hook definitions stayed equivalent and the existing approvals still match the refreshed copy"});
    }
    if after["state"] == "current" || after["state"] == "behind" {
        return stays(
            "Codex's marketplace copy still differs from the target scripts or had nothing newer; existing approvals were preserved",
        );
    }
    after
}

fn shell_quote(path: &str) -> String {
    if !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    {
        path.into()
    } else {
        format!("'{}'", path.replace('\'', "'\"'\"'"))
    }
}
/// The most a launcher file is read before it is judged: every launcher a
/// release shipped is about 1 KiB, so a larger file is modified, not loaded.
const LAUNCHER_READ_LIMIT: u64 = 64 * 1024;

fn read_launcher(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(LAUNCHER_READ_LIMIT + 1)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() as u64 <= LAUNCHER_READ_LIMIT).then_some(data)
}

type Earlier = Vec<(PathBuf, Vec<u8>, &'static [u8])>;

/// The launchers this release writes, or ones an earlier release shipped:
/// Codex approves the command naming a launcher, not its bytes, so a refresh
/// replaces an earlier one without a new approval. Any other bytes fail
/// closed; refreshing scripts does not silently approve modified commands.
fn earlier_launchers(root: &Path) -> Result<Earlier, String> {
    let mut earlier = Vec::new();
    for (name, current) in LAUNCHERS {
        let path = root.join(name);
        match read_launcher(&path) {
            Some(data) if data == current => {}
            Some(data) if launcher_previous(name, &data) => earlier.push((path, data, current)),
            _ => return Err("a manual hook launcher is missing or modified; rerun native setup with consent to repair it".into()),
        }
    }
    Ok(earlier)
}

type LauncherWrite = fn(&Path, &[u8], &[u8]) -> Result<PathBuf, String>;

fn replace_launchers(earlier: &Earlier) -> Result<(), String> {
    replace_launchers_with(earlier, registrations::write_config)
}

fn replace_launchers_with(earlier: &Earlier, write: LauncherWrite) -> Result<(), String> {
    for (path, before, after) in earlier {
        write(path, before, after)?;
    }
    Ok(())
}

const BUNDLE_PRESENT: &str = "manual hook copies present; current scripts need a checkout; rerun native client setup and inspect Codex /hooks";

/// Release mode: no checkout to refresh scripts from, but a refresh still
/// replaces an earlier release's launchers from the bytes this binary
/// carries. Other launcher bytes are left for setup to report, and a refused
/// write (a launcher held open, a permission) is reported, never a failed
/// step: before launchers moved, release mode always reported the bundle.
fn release_manual_hooks(root: &Path, refresh: bool, write: LauncherWrite) -> Value {
    if refresh
        && let Ok(earlier) = earlier_launchers(root)
        && let Err(error) = replace_launchers_with(&earlier, write)
    {
        return result(
            "bundle-present",
            format!(
                "{BUNDLE_PRESENT}; an earlier release's hook launcher in {} could not be replaced ({error}): fix that cause (often a Codex session holding the file), then rerun pseudolife-mcp update --clients-only",
                root.display()
            ),
        );
    }
    result("bundle-present", BUNDLE_PRESENT)
}

fn manual_hooks(home: &Path, repo: Option<&Path>, refresh: bool) -> Result<Value, String> {
    let root = home.join("pseudolife/hooks");
    let Some(repo) = repo else {
        return Ok(release_manual_hooks(
            &root,
            refresh,
            registrations::write_config,
        ));
    };
    let definitions = read_json(&home.join("hooks.json"))?;
    let handlers: Vec<&Value> = definitions
        .get("hooks")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|g| g.get("hooks"))
        .filter_map(Value::as_array)
        .flatten()
        .collect();
    let base = format!(
        "env PSEUDOLIFE_CODEX_HOOK=1 bash {}",
        shell_quote(&root.join("run.sh").to_string_lossy())
    );
    let scripts = [
        "session-start.sh",
        "session-start.sh memory-policy",
        "user-prompt-submit.sh",
        "coordination-start.sh",
        "coordination-prompt.sh",
        "session-end.sh",
    ];
    if !scripts.iter().all(|s| {
        handlers
            .iter()
            .any(|h| h["command"].as_str() == Some(&format!("{base} {s}")))
    }) {
        return Ok(
            json!({"state":"stale","source":"manual","detail":"manual hooks still name a script bundle or a custom command; rerun native setup and review Codex /hooks to move them to a stable launcher"}),
        );
    }
    let earlier = earlier_launchers(&root)?;
    let pointer = fs::read_to_string(root.join("current"))
        .map_err(|_| "manual hook bundle pointer is missing")?;
    let previous = pointer.trim();
    if previous.len() != 20
        || !previous
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || digest(&root.join(previous), MANUAL).is_none_or(|d| !d.starts_with(previous))
    {
        return Err("manual hook bundle was modified or its pointer is invalid; review it before native setup".into());
    }
    if !earlier.is_empty() && !refresh {
        return Ok(
            json!({"state":"behind","source":"manual","detail":"manual hook launchers are an earlier release's; update replaces them without changing approved commands"}),
        );
    }
    let scripts = repo.join("plugin/hooks");
    let target = digest(&scripts, MANUAL)
        .ok_or("checkout manual hook scripts could not be read")?[..20]
        .to_owned();
    if target == previous {
        // Everything is verified: only an earlier launcher is left to move.
        replace_launchers(&earlier)?;
        return Ok(
            json!({"state":"current","source":"manual","detail":"manual hooks run the checkout's verified scripts through the stable launcher"}),
        );
    }
    if !refresh {
        return Ok(
            json!({"state":"behind","source":"manual","detail":"manual hook scripts are behind; update refreshes the bundle without changing approved commands"}),
        );
    }
    let directory = root.join(&target);
    crate::board::state::private_dir(&directory).map_err(str::to_owned)?;
    let mut files = BTreeMap::new();
    for name in MANUAL {
        files.insert(*name, normalized_file(&scripts.join(name))?);
    }
    for (name, bytes) in files {
        let path = directory.join(name);
        if path.exists() {
            if fs::read(&path).map_err(|_| "manual bundle file could not be read")? != bytes {
                return Err("existing manual bundle was modified; pointer unchanged".into());
            }
        } else {
            crate::board::state::atomic_create(&path, &bytes).map_err(str::to_owned)?;
        }
    }
    if digest(&directory, MANUAL).is_none_or(|d| !d.starts_with(&target)) {
        return Err("new manual bundle did not verify; pointer unchanged".into());
    }
    replace_launchers(&earlier)?;
    registrations::write_config(
        &root.join("current"),
        pointer.as_bytes(),
        format!("{target}\n").as_bytes(),
    )?;
    Ok(
        json!({"state":"current","source":"manual","detail":"manual hook scripts refreshed through the stable launcher; approved commands and old bundles retained"}),
    )
}

/// The notice for Codex hooks that need approval, with the way to let
/// later updates approve them when this update had no answer to act on.
pub fn codex_reapproval_text(report: Option<&Value>) -> String {
    use crate::setup::codex::reapproval::{HOW_TO_SAY_YES, NO_CONSENT};
    if let Some(deferred) = report.filter(|r| r["state"] == "deferred") {
        return deferred["reapproval"]["detail"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
    }
    let text = refused_hooks_text(report);
    if !text.is_empty() && report.is_some_and(|r| r["reapproval"]["state"] == NO_CONSENT) {
        return format!("{text}\n  {HOW_TO_SAY_YES}");
    }
    text
}

fn refused_hooks_text(report: Option<&Value>) -> String {
    let Some(report) = report else {
        return String::new();
    };
    if !matches!(report["state"].as_str(), Some("stale" | "needs-approval")) {
        return String::new();
    }
    if report["source"] == "manual" {
        return "Codex: its manual hook commands need approval to move to a stable launcher.\n  1. Rerun native client setup for Codex and review the requested hook changes.\n  2. In Codex run /hooks and approve the PseudoLife handlers.\n  3. Verify: pseudolife-mcp doctor reports the manual hook bundle present.".into();
    }
    if report["cause"] == "plugin-contents" {
        let events = report["stale_events"]
            .as_array()
            .map(|v| {
                v.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|events| !events.is_empty())
            .map(|events| format!("{events} "))
            .unwrap_or_default();
        return format!(
            "Codex: by the plugin's files, it approved the PseudoLife {events}hooks for an earlier copy of the plugin and refuses to run them until they are approved again (pseudolife-mcp doctor asks Codex and confirms).\n  1. In the Codex CLI run /hooks, or open Settings > Hooks in the Codex app, and approve the PseudoLife handlers.\n  2. Start a new Codex session.\n  3. Verify: pseudolife-mcp doctor reports codex_hooks = current, or disabled if you switched a handler off on purpose."
        );
    }
    let changed = report["changed_files"]
        .as_array()
        .map(|v| {
            v.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "new or changed hook handlers".into());
    let steps: Vec<&str> = refresh_step(report)
        .into_iter()
        .chain([
            "In Codex run /hooks and approve the PseudoLife handlers.",
            "Verify: pseudolife-mcp doctor reports codex_hooks = current.",
        ])
        .collect();
    let steps: String = steps
        .iter()
        .enumerate()
        .map(|(n, step)| format!("\n  {}. {step}", n + 1))
        .collect();
    format!(
        "Codex: its hook copy needs approval ({changed}); until then unapproved memory and coordination handlers do not run.{steps}"
    )
}

#[cfg(test)]
mod runtime_trust_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_config_only_link_can_skip_but_never_authorize_hook_work() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = crate::cli::update::seams::private_scratch("optional-profile").unwrap();
        let holder = root.join("links");
        let home = root.join("profile");
        let link = holder.join("current");
        fs::create_dir(&holder).unwrap();
        fs::create_dir(&home).unwrap();
        symlink(&home, &link).unwrap();
        let config = home.join("config.toml");
        fs::write(&config, "[projects]").unwrap();
        fs::set_permissions(&holder, fs::Permissions::from_mode(0o770)).unwrap();
        // Only hosts with a verified user-private group allow the read.
        let allowed =
            crate::private_path::check_client_config_ancestors(&link.join("config.toml")).is_ok();
        let state = || profile_refusal_or_skip(&link).unwrap()["state"].clone();
        assert_eq!(state(), if allowed { "not-configured" } else { "failed" });
        fs::write(&config, format!("[plugins.\"{PLUGIN}\"]")).unwrap();
        assert_eq!(state(), "failed");
        let parked = root.join("parked");
        fs::rename(&home, &parked).unwrap();
        assert_eq!(state(), "failed");
        fs::rename(&parked, &home).unwrap();
        assert_eq!(state(), "failed");
        fs::write(&config, "[projects]").unwrap();
        fs::create_dir_all(home.join("pseudolife/hooks")).unwrap();
        assert_eq!(state(), "failed");
        fs::set_permissions(&holder, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(profile_refusal_or_skip(&link).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn missing_files_can_skip_but_unavailable_link_targets_cannot() {
        use std::os::unix::fs::symlink;
        let root = crate::cli::update::seams::private_scratch("missing-profile").unwrap();
        let home = root.join("profile");
        let link = root.join("current");
        let check = |path: &Path| check_with(path, None, None, false, &NativeRunner);
        assert_eq!(check(&home)["state"], "not-configured");
        symlink(&home, &link).unwrap();
        assert_eq!(check(&link)["state"], "failed");
        assert_eq!(check(&link.join("nested"))["state"], "failed");
        fs::create_dir(&home).unwrap();
        assert_eq!(check(&link)["state"], "not-configured");
        symlink(home.join("missing"), home.join("config.toml")).unwrap();
        assert_eq!(check(&link)["state"], "failed");
        fs::remove_file(home.join("config.toml")).unwrap();
        symlink(home.join("missing"), home.join("pseudolife")).unwrap();
        assert_eq!(check(&link)["state"], "failed");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runtime_verdict_distinguishes_trust_disabled_and_foreign_handlers() {
        let key = format!("{PLUGIN}:hooks/hooks.json:session_start:0:0");
        let expected = vec![key.clone()];
        for (trust, enabled, answer) in [
            ("modified", true, "needs-approval"),
            ("untrusted", true, "needs-approval"),
            ("trusted", true, "current"),
            ("trusted", false, "disabled"),
            ("future-state", true, "unknown"),
        ] {
            let value = json!({"data":[{"errors":[],"hooks":[{"key":key,"enabled":enabled,"trustStatus":trust},
                {"key":"other-plugin:session_start:0:0","enabled":true,"trustStatus":"modified"}]}]});
            assert_eq!(runtime_status(&value, &expected), answer);
        }
        for added in [
            key.clone(),
            format!("{PLUGIN}:hooks/hooks.json:session_start:99:0"),
        ] {
            let value = json!({"data":[{"errors":[],"hooks":[
                {"key":key,"enabled":true,"trustStatus":"trusted"},
                {"key":added,"enabled":true,"trustStatus":"modified"}]}]});
            assert_eq!(runtime_status(&value, &expected), "unknown");
        }
        assert_eq!(
            runtime_status(&json!({"data":[{"errors":[],"hooks":[]}]}), &expected),
            "not-loaded"
        );
        assert_eq!(
            runtime_status(
                &json!({"data":[{"errors":["fixture"],"hooks":[]}]}),
                &expected
            ),
            "unknown"
        );
    }
    #[test]
    fn runtime_expects_no_handler_for_the_shipped_claude_only_stop_failure() {
        // Read at run time: a compile-time include would name a file the
        // daemon image's builder stage does not copy.
        let shipped = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/hooks/hooks.json"),
        )
        .unwrap();
        let keys = handler_keys(&manifest(&shipped).unwrap()).unwrap();
        assert!(!keys.is_empty());
        assert!(
            keys.iter().all(|key| !key.contains(":stop_failure:")),
            "{keys:?}"
        );
        // Codex lists every handler but StopFailure: that is a full load.
        let hooks: Vec<Value> = keys
            .iter()
            .map(|key| json!({"key":key,"enabled":true,"trustStatus":"trusted"}))
            .collect();
        let listed = json!({"data":[{"errors":[],"hooks":hooks}]});
        assert_eq!(runtime_status(&listed, &keys), "current");
    }
    #[test]
    fn recovery_matches_the_runtime_cause_and_unknown_preserves_file_verdict() {
        assert_eq!(runtime_hook_line("unknown", "current"), "current");
        assert_eq!(
            runtime_hook_line("unknown", "needs-approval"),
            "needs-approval"
        );
        assert_eq!(runtime_hook_line("current", "needs-approval"), "current");
        assert_eq!(
            runtime_hook_line("disabled", "current"),
            "disabled: If you want these hooks enabled, enable the Pseudolife handlers in Codex /hooks, then start a new session."
        );
        assert_eq!(
            runtime_hook_line("not-loaded", "current"),
            "not-loaded: Check that the Pseudolife plugin is installed and enabled in Codex's plugin manager, then start a new session."
        );
        let approval = runtime_hook_line("needs-approval", "current");
        assert_eq!(
            approval,
            "needs-approval: Open /hooks in the Codex CLI or Settings > Hooks in the Codex app. Review and trust the Pseudolife handlers, then start a new session."
        );
        assert!(!approval.contains("setup-codex-hooks.py"));
    }
}

#[cfg(test)]
mod launcher_refresh_tests {
    use super::*;
    use crate::setup::codex_launchers::{LAUNCHERS, RUN_PS1, RUN_SH, earlier_release};

    struct Home(PathBuf);
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn checkout() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// A Codex home with manual hooks at the checkout's scripts and the given
    /// launcher bytes, as setup leaves it.
    fn home_with(launchers: &[(&str, Vec<u8>)]) -> Home {
        let temp = crate::setup::codex::resolved_path(&std::env::temp_dir()).unwrap();
        let path = temp.join(format!("w110-launch-{}", uuid::Uuid::new_v4().simple()));
        crate::board::state::private_dir(&path).unwrap();
        let home = crate::setup::codex::resolved_path(&path).unwrap();
        let root = home.join("pseudolife/hooks");
        fs::create_dir_all(&root).unwrap();
        let scripts = checkout().join("plugin/hooks");
        let target = digest(&scripts, MANUAL).unwrap()[..20].to_owned();
        fs::create_dir_all(root.join(&target)).unwrap();
        for name in MANUAL {
            fs::write(
                root.join(&target).join(name),
                normalized_file(&scripts.join(name)).unwrap(),
            )
            .unwrap();
        }
        fs::write(root.join("current"), format!("{target}\n")).unwrap();
        for (name, bytes) in launchers {
            fs::write(root.join(name), bytes).unwrap();
        }
        let base = format!(
            "env PSEUDOLIFE_CODEX_HOOK=1 bash {}",
            shell_quote(&root.join("run.sh").to_string_lossy())
        );
        let handlers: Vec<Value> = [
            "session-start.sh",
            "session-start.sh memory-policy",
            "user-prompt-submit.sh",
            "coordination-start.sh",
            "coordination-prompt.sh",
            "session-end.sh",
        ]
        .iter()
        .map(|s| json!({"type": "command", "command": format!("{base} {s}")}))
        .collect();
        fs::write(
            home.join("hooks.json"),
            serde_json::to_vec(&json!({"hooks": {"SessionStart": [{"hooks": handlers}]}})).unwrap(),
        )
        .unwrap();
        Home(home)
    }

    fn launcher(home: &Home, name: &str) -> Vec<u8> {
        fs::read(home.0.join("pseudolife/hooks").join(name)).unwrap()
    }

    fn current() -> Vec<(&'static str, Vec<u8>)> {
        LAUNCHERS.iter().map(|(n, b)| (*n, b.to_vec())).collect()
    }

    fn earlier() -> Vec<(&'static str, Vec<u8>)> {
        LAUNCHERS
            .iter()
            .map(|(n, _)| (*n, earlier_release(n)))
            .collect()
    }

    #[test]
    fn current_launchers_are_current() {
        let home = home_with(&current());
        let state = manual_hooks(&home.0, Some(&checkout()), false).unwrap();
        assert_eq!(state["state"], "current", "{state}");
    }

    #[test]
    fn an_earlier_releases_launchers_are_behind_until_update_replaces_them() {
        let home = home_with(&earlier());
        let definitions = fs::read(home.0.join("hooks.json")).unwrap();
        let state = manual_hooks(&home.0, Some(&checkout()), false).unwrap();
        assert_eq!(state["state"], "behind", "{state}");
        assert_eq!(launcher(&home, "run.sh"), earlier_release("run.sh"));
        let state = manual_hooks(&home.0, Some(&checkout()), true).unwrap();
        assert_eq!(state["state"], "current", "{state}");
        for (name, bytes) in LAUNCHERS {
            assert_eq!(launcher(&home, name), bytes, "{name}");
        }
        assert_eq!(
            fs::read(home.0.join("hooks.json")).unwrap(),
            definitions,
            "the approved commands stay byte for byte"
        );
    }

    #[test]
    fn release_mode_update_replaces_an_earlier_releases_launchers() {
        let home = home_with(&earlier());
        let state = manual_hooks(&home.0, None, false).unwrap();
        assert_eq!(state["state"], "bundle-present", "{state}");
        assert_eq!(launcher(&home, "run.sh"), earlier_release("run.sh"));
        let definitions = fs::read(home.0.join("hooks.json")).unwrap();
        let state = manual_hooks(&home.0, None, true).unwrap();
        assert_eq!(state["state"], "bundle-present", "{state}");
        for (name, bytes) in LAUNCHERS {
            assert_eq!(launcher(&home, name), bytes, "{name}");
        }
        assert_eq!(fs::read(home.0.join("hooks.json")).unwrap(), definitions);
    }

    #[test]
    fn release_mode_reports_a_launcher_it_could_not_replace_instead_of_failing() {
        fn held(_: &Path, _: &[u8], _: &[u8]) -> Result<PathBuf, String> {
            Err("Access is denied. (os error 5)".into())
        }
        // A cause no rerun clears on its own: the next step must still be
        // to fix the stated cause first, not a bare rerun.
        fn foreign(path: &Path, _: &[u8], _: &[u8]) -> Result<PathBuf, String> {
            Err(format!("{} is owned by another account", path.display()))
        }
        let home = home_with(&earlier());
        let root = home.0.join("pseudolife/hooks");
        for (write, cause) in [
            (
                held as LauncherWrite,
                "Access is denied. (os error 5)".to_owned(),
            ),
            (
                foreign as LauncherWrite,
                format!(
                    "{} is owned by another account",
                    root.join("run.sh").display()
                ),
            ),
        ] {
            let state = release_manual_hooks(&root, true, write);
            assert_eq!(state["state"], "bundle-present", "{state}");
            let detail = state["detail"].as_str().unwrap();
            assert!(
                detail.contains(&format!("could not be replaced ({cause})")),
                "{detail}"
            );
            assert!(
                detail.contains(
                    ": fix that cause (often a Codex session holding the file), then rerun pseudolife-mcp update --clients-only"
                ),
                "{detail}"
            );
            assert_eq!(launcher(&home, "run.sh"), earlier_release("run.sh"));
        }
        // Without a refresh nothing is written, so nothing can be refused.
        let state = release_manual_hooks(&root, false, held);
        assert_eq!(state["detail"], BUNDLE_PRESENT, "{state}");
    }

    #[test]
    fn release_mode_reports_the_launcher_it_could_not_replace_after_replacing_another() {
        // run.sh is replaced, then run.ps1 is refused: the detail names the
        // refusal, and the launcher already replaced stays this release's.
        fn ps1_refused(path: &Path, before: &[u8], after: &[u8]) -> Result<PathBuf, String> {
            if path.file_name().is_some_and(|name| name == "run.ps1") {
                return Err("The process cannot access the file because it is being used by another process. (os error 32)".into());
            }
            registrations::write_config(path, before, after)
        }
        let home = home_with(&earlier());
        let root = home.0.join("pseudolife/hooks");
        let state = release_manual_hooks(&root, true, ps1_refused);
        assert_eq!(state["state"], "bundle-present", "{state}");
        let detail = state["detail"].as_str().unwrap();
        assert!(
            detail.contains("(os error 32)): fix that cause"),
            "{detail}"
        );
        assert_eq!(launcher(&home, "run.sh"), RUN_SH);
        assert_eq!(launcher(&home, "run.ps1"), earlier_release("run.ps1"));
        // The next refresh replaces the one left behind.
        let state = release_manual_hooks(&root, true, registrations::write_config);
        assert_eq!(state["detail"], BUNDLE_PRESENT, "{state}");
        assert_eq!(launcher(&home, "run.ps1"), RUN_PS1);
    }

    #[test]
    fn release_mode_update_leaves_a_launcher_no_release_shipped() {
        let mut launchers = earlier();
        launchers[0].1 = b"echo changed\n".to_vec();
        let home = home_with(&launchers);
        let state = manual_hooks(&home.0, None, true).unwrap();
        assert_eq!(state["state"], "bundle-present", "{state}");
        assert_eq!(launcher(&home, "run.sh"), b"echo changed\n");
        assert_eq!(launcher(&home, "run.ps1"), earlier_release("run.ps1"));
    }

    #[test]
    fn checkout_update_verifies_the_checkout_before_it_moves_a_launcher() {
        let home = home_with(&earlier());
        let empty = home.0.join("not-a-checkout");
        fs::create_dir_all(&empty).unwrap();
        let error = manual_hooks(&home.0, Some(&empty), true).unwrap_err();
        assert!(error.contains("could not be read"), "{error}");
        for (name, _) in LAUNCHERS {
            assert_eq!(launcher(&home, name), earlier_release(name), "{name}");
        }
    }

    #[test]
    fn an_oversized_launcher_is_refused_without_loading_it() {
        let mut launchers = current();
        launchers[0].1 = vec![b'#'; (LAUNCHER_READ_LIMIT + 1) as usize];
        let home = home_with(&launchers);
        let error = manual_hooks(&home.0, Some(&checkout()), true).unwrap_err();
        assert!(error.contains("missing or modified"), "{error}");
        assert!(read_launcher(&home.0.join("pseudolife/hooks/run.sh")).is_none());
    }

    #[test]
    fn a_launcher_no_release_shipped_is_still_refused() {
        let mut launchers = current();
        launchers[0].1 = b"echo changed\n".to_vec();
        let home = home_with(&launchers);
        let error = manual_hooks(&home.0, Some(&checkout()), true).unwrap_err();
        assert!(error.contains("missing or modified"), "{error}");
        assert_eq!(launcher(&home, "run.sh"), b"echo changed\n");
    }
}
