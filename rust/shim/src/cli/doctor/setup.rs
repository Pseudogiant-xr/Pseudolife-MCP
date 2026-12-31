//! What an install set up and does not have: an extractor that no dream can
//! reach, and hooks that were installed or allowed and are gone. Each makes
//! the report not ok, with its fix. A machine whose user chose to go without
//! one is fine. Where hooks are missing and nothing says that they were
//! wanted, the line names both ways on and the report stays ok, because the
//! installers did not always record a skip. A file that cannot be read is no
//! finding (its own line in the report names it).
use super::clients::{self, CodexHooks};
use super::pyenv::{self, Env, Res, join, json_loads, toml_loads};
use serde_json::{Map, Value, json};

/// One agent's Pseudolife hooks.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Hooks {
    /// The agent is not connected here, or its files could not be read.
    NotApplicable,
    Present,
    /// None run, and the user chose that; the text says how it is known.
    Chosen(&'static str),
    /// None run, and nothing says whether the user wanted them.
    Unrecorded,
    /// They were installed or allowed, and are not there.
    Missing,
}

const CLAUDE_UNRECORDED: &str = "not installed: Claude Code is connected, but it has neither the Pseudolife plugin nor Pseudolife's session hooks, so its sessions start without a memory briefing. To have them, run `claude plugin marketplace add https://github.com/Pseudogiant-xr/Pseudolife-MCP.git`, then `claude plugin install pseudolife-memory@pseudolife-mcp`, and restart Claude Code. If you want none, nothing needs doing.";
const CLAUDE_MISSING: &str = "missing: Claude Code lists the Pseudolife plugin, but the plugin's files are gone, so its sessions start without a memory briefing. Run `claude plugin uninstall pseudolife-memory@pseudolife-mcp`, then `claude plugin install pseudolife-memory@pseudolife-mcp`, and restart Claude Code.";
const CODEX_UNRECORDED: &str = "not installed, and no choice is recorded: Codex is connected, but it runs none of Pseudolife's hooks, so its sessions start without a memory briefing. The user decides which: rerun the installer with --codex-hook-trust yes (-CodexHookTrust yes on Windows), which lets Pseudolife's hooks run outside Codex's sandbox, now and after each update, and lets Codex handle agent-board mail without asking; or with --codex-hooks skip (-CodexHooks skip), which records that Codex goes without them.";
const CODEX_MISSING: &str = "missing: Pseudolife's hooks were allowed for Codex, but Codex has none of them, so its sessions start without a memory briefing. Rerun the installer with --codex-hook-trust yes (-CodexHookTrust yes on Windows) to install them, or with --codex-hooks skip --codex-hook-trust no (-CodexHooks skip -CodexHookTrust no) to go without them.";

/// Whether a standing-instructions file speaks of Pseudolife: its user chose
/// written instructions, whether the installer's block or their own.
fn instructed(path: &str) -> bool {
    std::fs::read(path).is_ok_and(|bytes| mentions(&String::from_utf8_lossy(&bytes)))
}

fn mentions(text: &str) -> bool {
    text.to_ascii_lowercase().contains("pseudolife")
}

/// Claude Code's hooks: the plugin's, or those the installers write to its
/// settings.
pub(super) fn claude_hooks(env: &Env) -> Hooks {
    read_claude(env).unwrap_or(Hooks::NotApplicable)
}

fn read_claude(env: &Env) -> Res<Hooks> {
    let json = |path: &str, label: &str| -> Res<Value> {
        Ok(match clients::read_optional(path, label)? {
            Some(text) => json_loads(&text)?.unwrap_or(Value::Null),
            None => Value::Null,
        })
    };
    let registration = json(&clients::claude_registration_path(env)?, "Claude Code")?;
    if registration["mcpServers"].get(clients::SERVER).is_none() {
        return Ok(Hooks::NotApplicable);
    }
    let config = clients::claude_config_dir(env)?;
    let installed = json(
        &join(&join(&config, "plugins"), "installed_plugins.json"),
        "Claude Code installed_plugins.json",
    )?;
    let settings = json(&join(&config, "settings.json"), "Claude Code settings.json")?;
    let switch = settings["enabledPlugins"].get(clients::PLUGIN_ID);
    if switch == Some(&Value::Bool(false)) {
        return Ok(Hooks::Chosen("the plugin is turned off in Claude Code"));
    }
    if settings["disableAllHooks"] == true {
        return Ok(Hooks::Chosen("disableAllHooks is set in Claude Code"));
    }
    if plugin_files_gone(&installed) {
        return Ok(Hooks::Missing);
    }
    // The switch alone counts too: the plugins folder can be moved with
    // CLAUDE_CODE_PLUGIN_CACHE_DIR, which this shell need not know.
    if clients::plugin_listed(&installed)
        || switch.is_some()
        || mentions(&settings["hooks"].to_string())
    {
        return Ok(Hooks::Present);
    }
    if instructed(&join(&config, "CLAUDE.md")) {
        return Ok(Hooks::Chosen("CLAUDE.md holds memory instructions"));
    }
    Ok(Hooks::Unrecorded)
}

/// Whether Claude Code lists the plugin and none of the folders it names is
/// there. An entry without an absolute folder of this system says nothing.
fn plugin_files_gone(installed: &Value) -> bool {
    let plugins = installed.get("plugins").unwrap_or(installed);
    let Some(entries) = plugins.get(clients::PLUGIN_ID).and_then(Value::as_array) else {
        return false;
    };
    !entries.is_empty()
        && entries.iter().all(|entry| {
            entry["installPath"].as_str().is_some_and(|path| {
                std::path::Path::new(path).is_absolute() && matches!(pyenv::is_dir(path), Ok(false))
            })
        })
}

/// Codex's hooks, from what [`clients::codex_hooks`] found.
pub(super) fn codex_hooks(env: &Env, found: &CodexHooks) -> Hooks {
    if !matches!(found, CodexHooks::Line(line) if line == clients::NOT_CONFIGURED) {
        return Hooks::Present;
    }
    read_codex(env).unwrap_or(Hooks::NotApplicable)
}

fn read_codex(env: &Env) -> Res<Hooks> {
    use crate::setup::codex_hook_consent::{self as consent, Consent, Recorded};
    let config = clients::codex_config_path(env)?;
    let home = pyenv::parent(&config);
    let Some(text) = clients::read_optional(&config, "Codex config.toml")? else {
        return Ok(Hooks::NotApplicable);
    };
    let data = toml_loads(&text)?.unwrap_or_default();
    let flag = |table: Option<&toml::Value>, key: &str| {
        table
            .and_then(|t| t.get(key))
            .and_then(toml::Value::as_bool)
    };
    let server = data.get("mcp_servers").and_then(|s| s.get(clients::SERVER));
    if server.is_none() || flag(server, "enabled") == Some(false) {
        return Ok(Hooks::NotApplicable);
    }
    // Hooks written by hand or by an older installer.
    let own = clients::read_optional(&join(&home, "hooks.json"), "Codex hooks.json")?;
    if own.is_some_and(|text| mentions(&text))
        || data
            .get("hooks")
            .is_some_and(|h| mentions(&json!(h).to_string()))
    {
        return Ok(Hooks::Present);
    }
    if ["hooks", "codex_hooks"]
        .iter()
        .any(|key| flag(data.get("features"), key) == Some(false))
    {
        return Ok(Hooks::Chosen("hooks are turned off in Codex's config.toml"));
    }
    match consent::read(std::path::Path::new(&home)) {
        Recorded::Answer(Consent::No) => {
            return Ok(Hooks::Chosen("you chose to go without them"));
        }
        Recorded::Answer(Consent::Yes) => return Ok(Hooks::Missing),
        _ => {}
    }
    if ["AGENTS.override.md", "AGENTS.md"]
        .iter()
        .any(|name| instructed(&join(&home, name)))
    {
        return Ok(Hooks::Chosen("AGENTS.md holds memory instructions"));
    }
    Ok(Hooks::Unrecorded)
}

/// The daemon's answer about the extractor a dream would use now
/// (`GET /api/dream/status?extractor=check`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Extractor {
    pub(super) state: String,
    pub(super) line: Option<String>,
}

/// The `dreams` line, and the reason when no dream can run. An open stall
/// comes first: it saw dreams fail. A fallback that serves is a warning, as
/// it is on `/health`.
pub(super) fn dreams(
    health: &Map<String, Value>,
    stall_line: Value,
    check: Option<&Extractor>,
) -> (Value, Option<String>) {
    let said = health.get("extractor").and_then(Value::as_str);
    match said {
        Some("disabled") => return (json!("off - dreaming is turned off"), None),
        Some("none") => return (json!("off - no extractor is set up"), None),
        _ => {}
    }
    let recovery = |line: &str| {
        Some(format!(
            "Dreams cannot run, so notes are kept but no facts are drawn from them. {line} If the installer set this extractor up, rerun it on the bank's computer: it starts the extractor or says why it cannot. To run without dreams, set memory.dream.enabled to false in the daemon's config.yaml."
        ))
    };
    if health.get("stall").is_some_and(Value::is_object) {
        let broken = (said == Some("stalled"))
            .then(|| recovery(stall_line.as_str().unwrap_or_default()))
            .flatten();
        return (stall_line, broken);
    }
    let Some(check) = check else {
        return (stall_line, None);
    };
    let line = sentence(check.line.as_deref().unwrap_or("the daemon gave no cause"));
    match check.state.as_str() {
        "unreachable" => (
            json!(format!("no extractor can be reached: {line}")),
            recovery(&capitalised(&line)),
        ),
        "fallback" => (json!(format!("running on the fallback: {line}")), None),
        "unclear" => (
            json!(format!(
                "no stall reported, but the extractor's health check failed: {line}"
            )),
            None,
        ),
        _ => (stall_line, None),
    }
}

fn sentence(text: &str) -> String {
    format!("{}.", text.trim_end_matches('.'))
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// The `claude_code_hooks` line; none where Claude Code is not connected.
pub(super) fn claude_line(hooks: &Hooks) -> Option<Value> {
    match hooks {
        Hooks::NotApplicable => None,
        Hooks::Present => Some(json!("installed")),
        Hooks::Chosen(why) => Some(json!(format!("none, by choice ({why})"))),
        Hooks::Unrecorded => Some(json!(CLAUDE_UNRECORDED)),
        Hooks::Missing => Some(json!(CLAUDE_MISSING)),
    }
}

/// The `codex_hooks` line, or `line` where nothing more is known.
pub(super) fn codex_line(hooks: &Hooks, line: String) -> String {
    match hooks {
        Hooks::Chosen(why) => format!("{}: none, by choice ({why})", clients::NOT_CONFIGURED),
        Hooks::Unrecorded => CODEX_UNRECORDED.to_owned(),
        Hooks::Missing => CODEX_MISSING.to_owned(),
        _ => line,
    }
}

/// Missing parts fail the report; an earlier error or recovery stays.
pub(super) fn finalize(
    report: &mut Map<String, Value>,
    dreams: Option<String>,
    claude: &Hooks,
    codex: &Hooks,
) {
    let mut steps: Vec<String> = dreams.into_iter().collect();
    for (hooks, name, line) in [
        (claude, "Claude Code", CLAUDE_MISSING),
        (codex, "Codex", CODEX_MISSING),
    ] {
        if *hooks == Hooks::Missing {
            steps.push(format!("{name}'s hooks are {line}"));
        }
    }
    if steps.is_empty() {
        return;
    }
    report.insert("ok".into(), json!(false));
    if !report.contains_key("error") && !report.contains_key("recovery") {
        report.insert("error".into(), json!("SetupIncomplete"));
        report.insert("recovery".into(), json!(steps.join(" ")));
    }
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;
