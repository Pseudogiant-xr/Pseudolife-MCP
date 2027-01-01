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
const CODEX_UNRECORDED: &str = "not installed, and no choice is recorded: Codex is connected, but it runs none of Pseudolife's hooks, so its sessions start without a memory briefing. The user decides which: rerun the installer with --codex-hooks auto --codex-hook-trust yes (-CodexHooks auto -CodexHookTrust yes on Windows), which installs them, lets Pseudolife's hooks run outside Codex's sandbox, now and after each update, and lets Codex handle agent-board mail without asking; or with --codex-hooks skip (-CodexHooks skip), which records that Codex goes without them.";
const CODEX_MISSING: &str = "missing: Pseudolife's hooks were installed or allowed for Codex, but they are not there, so its sessions start without a memory briefing. Rerun the installer with --codex-hooks auto --codex-hook-trust yes (-CodexHooks auto -CodexHookTrust yes on Windows) to install them, or with --codex-hooks skip --codex-hook-trust no (-CodexHooks skip -CodexHookTrust no) to go without them.";

/// Whether a standing-instructions file speaks of Pseudolife: its user chose
/// written instructions, whether the installer's block or their own.
fn instructed(path: &str) -> bool {
    std::fs::read(path).is_ok_and(|bytes| mentions(&String::from_utf8_lossy(&bytes)))
}

fn mentions(text: &str) -> bool {
    text.to_ascii_lowercase().contains("pseudolife")
}

fn slashes(text: &str) -> String {
    text.replace('\\', "/")
}

/// Every text in `value` that speaks of Pseudolife.
fn collect_mentions(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(text) if mentions(text) => found.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|v| collect_mentions(v, found)),
        Value::Object(map) => map.values().for_each(|v| collect_mentions(v, found)),
        _ => {}
    }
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
    if ["hooks", "codex_hooks"]
        .iter()
        .any(|key| flag(data.get("features"), key) == Some(false))
    {
        return Ok(Hooks::Chosen("hooks are turned off in Codex's config.toml"));
    }
    let path = std::path::Path::new(&home);
    // Hooks written by hand, by an older installer, or by this one, whose
    // folder is gone: this runs only where that folder is not there.
    let mut commands = Vec::new();
    if let Some(own) = clients::read_optional(&join(&home, "hooks.json"), "Codex hooks.json")? {
        match json_loads(&own) {
            Ok(own) => collect_mentions(&own.unwrap_or(Value::Null), &mut commands),
            Err(_) if mentions(&own) => return Ok(Hooks::Present),
            Err(_) => {}
        }
    }
    if let Some(hooks) = data.get("hooks") {
        collect_mentions(&json!(hooks), &mut commands);
    }
    let roots = [Some(home.clone()), consent::canonical_home(path)]
        .into_iter()
        .flatten()
        .map(|home| slashes(&join(&join(&home, "pseudolife"), "hooks")) + "/")
        .collect::<Vec<_>>();
    let lost = |command: &String| roots.iter().any(|root| slashes(command).contains(root));
    if !commands.iter().all(lost) {
        return Ok(Hooks::Present);
    }
    match consent::read(path) {
        Recorded::Answer(Consent::No) => {
            return Ok(Hooks::Chosen("you chose to go without them"));
        }
        Recorded::Answer(Consent::Yes) => return Ok(Hooks::Missing),
        _ if consent::skipped(path) => {
            return Ok(Hooks::Chosen("you set Codex up without them"));
        }
        _ if !commands.is_empty() => return Ok(Hooks::Missing),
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

/// The state where the daemon gave no answer within doctor's time.
pub(super) const UNANSWERED: &str = "unanswered";

const UNUSABLE: &str = "the extractor mode allows only an extractor that is not set. Set PSEUDOLIFE_DREAM_EXTRACTOR_MODE to auto in the daemon's environment (ops/.env in a checkout that runs Docker Compose) and recreate the daemon; or, when the settings source in the Console's Extractor panel is config, set the mode to auto there.";

/// The daemon's answer about the extractor a dream would use now
/// (`GET /api/dream/status?extractor=check`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Extractor {
    pub(super) state: String,
    pub(super) line: Option<String>,
}

/// The causes of a stall that an answer from the extractor disproves. A
/// timeout, bad output or a model that is not served can come from an
/// extractor whose health check is fine.
const DISPROVED_BY_AN_ANSWER: [&str; 4] = [
    "connection_refused",
    "unresolved",
    "unreachable",
    "signed_out",
];

/// The `dreams` line, and the reason when no dream can run. An open stall
/// comes first: it saw dreams fail. It stays open until the next dream, so
/// where the extractor answers again the line says that instead. A fallback
/// that serves is a warning, as it is on `/health`.
pub(super) fn dreams(
    health: &Map<String, Value>,
    stall_line: Value,
    check: Option<&Extractor>,
) -> (Value, Option<String>) {
    let said = health.get("extractor").and_then(Value::as_str);
    match said {
        Some("disabled") => return (json!("off - dreaming is turned off"), None),
        Some("none") => {
            return (
                json!(
                    "off - no extractor is set up. To have facts drawn from new notes, set PSEUDOLIFE_DREAM_BASE_URL and PSEUDOLIFE_DREAM_MODEL in the daemon's environment and recreate the daemon, or fill in the Console's Extractor panel with the settings source config"
                ),
                None,
            );
        }
        _ => {}
    }
    let recovery = |line: &str| {
        Some(format!(
            "Dreams cannot run, so notes are kept but no facts are drawn from them. {line} If the installer set this extractor up, rerun it on the bank's computer: it starts the extractor or says why it cannot. Then run doctor again; after a new sign-in it can take a second run, a minute later, until the extractor's program reports it. To run without dreams, set memory.dream.enabled to false in the daemon's config.yaml and restart the daemon."
        ))
    };
    let state = check.map_or("", |check| check.state.as_str());
    let stall = health.get("stall").and_then(Value::as_object);
    // The warning that a fallback serves outlives that fallback, so a check
    // that finds neither answering goes on below.
    if let Some(stall) = stall
        && (said == Some("stalled") || !["unreachable", "none"].contains(&state))
    {
        let line = stall_line.as_str().unwrap_or_default();
        let cause = stall.get("cause").and_then(Value::as_str);
        // Only the extractor that dreams try first disproves a stall: a
        // fallback that answers its check may still refuse the work.
        let over = state == "answers"
            && (said != Some("stalled")
                || cause.is_some_and(|c| DISPROVED_BY_AN_ANSWER.contains(&c)));
        if over {
            let line = format!(
                "the extractor answers now, and the next dream clears what is still on record: {line}"
            );
            return (json!(line), None);
        }
        let broken = (said == Some("stalled")).then(|| recovery(line)).flatten();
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
        // `/health` sees an extractor in the settings, and no dream may use
        // it. A daemon before #2503 does not say which setting is missing.
        "none" => {
            let line = check.line.as_ref().map_or(UNUSABLE, |_| line.as_str());
            (
                json!(format!("no extractor can be used: {line}")),
                recovery(&capitalised(line)),
            )
        }
        "fallback" => (json!(format!("running on the fallback: {line}")), None),
        UNANSWERED => (
            json!(
                "no stall reported, but the daemon did not say in time whether the extractor answers; run doctor again with a larger --timeout"
            ),
            None,
        ),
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
    unfinished: Option<String>,
    dreams: Option<String>,
    claude: &Hooks,
    codex: &Hooks,
) {
    // Whatever else failed, the update's next run comes first: the server may
    // be down or half replaced because of it.
    if let Some(target) = unfinished {
        report.insert("ok".into(), json!(false));
        if !report.contains_key("error") {
            report.insert("error".into(), json!("UpdateUnfinished"));
        }
        report.insert("unfinished_update".into(), json!(target));
        report.insert(
            "recovery".into(),
            json!(format!(
                "An update to {target} did not finish. Run pseudolife-mcp update: it finishes that update or brings the previous server back."
            )),
        );
    }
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
