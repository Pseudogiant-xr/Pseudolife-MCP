//! `installer codex-hooks`: install, approve and verify only Pseudolife's
//! Codex lifecycle hooks (the plugin's, or manual copies run through a
//! stable launcher), with Codex's own configuration API and the trust
//! hashes Codex computes. Replaces `ops/setup-codex-hooks.py`.
//!
//! `codex-hooks --checkout DIR [--source auto|manual|plugin|skip]
//! [--trust ask|yes|no] [--instructions auto|append|skip] [--non-interactive]`
//!
//! `--checkout` is this repository's root: the manual bundle copies its
//! `plugin/hooks` scripts, the installed plugin is checked against them, and
//! the standing-instructions fallback is its `examples/CLAUDE.memory.md`.
//! The daemon the check talks to is `PSEUDOLIFE_MCP_DAEMON_URL` with the
//! bearer in `PSEUDOLIFE_MCP_TOKEN_FILE` (as Codex's registration names
//! them after the credential step).
//!
//! One JSON report on stdout. Fields the installers read: `status` ("ready",
//! "pending", "unavailable", "skipped"), `source` ("manual", "plugin",
//! "skip"), `instructions` ("present", "appended", "skipped",
//! "covered-by-hooks") and `recovery` (one line, or null). Also `backups`,
//! the credential fields of `codex-credentials`, `verified`,
//! `mailbox_approval` ("set", "already", "kept-explicit", "declined",
//! "after-registration", "unavailable"), `mailbox_approval_detail`,
//! `mailbox_approval_notice` and
//! `instructions_path`. Exit 0 when ready or the instructions are present or
//! appended, 1 otherwise (still a valid report), 2 for a usage error.
pub(in crate::cli) mod definitions;
mod instructions;
pub(in crate::cli) mod manual;
mod plugin;
mod trust;
mod verify;

use crate::bank_store::{self, OpenError, TokenFor};
use crate::setup::codex::{Rpc, SetupError};
use crate::setup::codex_hook_consent::Consent;
use serde_json::{Map, Value, json};
use std::{
    fmt,
    io::{self, BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
};
pub use verify::{Codex, Daemon, Session};

pub(super) const USAGE: &str = "usage: pseudolife-mcp installer codex-hooks --checkout DIR [--source auto|manual|plugin|skip] [--trust ask|yes|no] [--instructions auto|append|skip] [--non-interactive]";

/// The flag that approves the hooks, and what it allows.
const TRUST_YES: &str = "--codex-hook-trust yes (install.ps1: -CodexHookTrust yes), which installs them, lets them run outside Codex's sandbox, now and after each update, and lets Codex handle mail from other agents (memory_message) without asking";

const RECOVERY: &str = "Open Codex /hooks to review PseudoLife hooks; rerun the installer after correcting the reported problem.";

/// A refusal: fixed text and locally chosen paths only, never a credential
/// or an untrusted response body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail(String);
impl Fail {
    pub fn new(message: &str) -> Self {
        Self(message.to_owned())
    }
    pub fn detail(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}
impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl From<SetupError> for Fail {
    fn from(error: SetupError) -> Self {
        Self(error.to_string())
    }
}

/// One handler as Codex's `hooks/list` reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Hook {
    pub key: String,
    pub event: String,
    pub enabled: bool,
    pub trust_status: String,
    pub source_path: String,
    pub source: String,
    pub plugin_id: String,
    pub command: String,
    pub current_hash: String,
    pub is_managed: bool,
    pub handler_type: String,
}

impl Hook {
    fn parse(value: &Value) -> Option<Self> {
        for key in [
            "key",
            "currentHash",
            "eventName",
            "enabled",
            "trustStatus",
            "sourcePath",
        ] {
            value.get(key)?;
        }
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
        Some(Self {
            key: text("key"),
            event: text("eventName"),
            enabled: value["enabled"].as_bool()?,
            trust_status: text("trustStatus"),
            source_path: text("sourcePath"),
            source: text("source"),
            plugin_id: text("pluginId"),
            command: text("command"),
            current_hash: text("currentHash"),
            is_managed: value["isManaged"].as_bool().unwrap_or(false),
            handler_type: text("handlerType"),
        })
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub source: String,
    pub status: String,
    pub instructions: String,
    pub recovery: Option<String>,
    pub backups: Vec<PathBuf>,
    pub credential: Map<String, Value>,
    pub verified: Option<Value>,
    pub mailbox_approval: Option<String>,
    pub mailbox_approval_detail: Option<String>,
    pub mailbox_approval_notice: Option<String>,
    pub instructions_path: Option<PathBuf>,
    /// The standing-instructions file that was not written, and why.
    pub instructions_error: Option<(PathBuf, String)>,
    /// What pinning Codex's PseudoLife marketplace to this release did
    /// (`setup::codex::marketplace::pin`), when the plugin is configured.
    pub marketplace: Option<Value>,
}

impl Report {
    /// Records a displaced file's backup in the spelling the user can use:
    /// the ordinary one, or the verbatim `\\?\` one only where Windows needs
    /// it (`setup::codex::resolved_path`). `write_config` returns the
    /// verbatim spelling of the target it canonicalized, and a backup beside
    /// a resolved path can grow past the length the ordinary spelling allows.
    pub(super) fn backed_up(&mut self, path: PathBuf) {
        let path = crate::setup::codex::resolved_path(&path).unwrap_or(path);
        self.backups.push(path);
    }
    pub fn json(&self) -> Value {
        let mut out = Map::new();
        out.insert("source".into(), json!(self.source));
        out.insert("status".into(), json!(self.status));
        out.insert("instructions".into(), json!(self.instructions));
        out.insert("recovery".into(), json!(self.recovery));
        out.insert("backups".into(), json!(self.backups));
        for (key, value) in &self.credential {
            out.insert(key.clone(), value.clone());
        }
        for (key, value) in [
            ("verified", json!(self.verified)),
            ("mailbox_approval", json!(self.mailbox_approval)),
            (
                "mailbox_approval_detail",
                json!(self.mailbox_approval_detail),
            ),
            (
                "mailbox_approval_notice",
                json!(self.mailbox_approval_notice),
            ),
            ("instructions_path", json!(self.instructions_path)),
            ("marketplace", json!(self.marketplace)),
            (
                "instructions_error",
                self.instructions_error
                    .as_ref()
                    .map(|(file, cause)| json!({"file": file, "cause": cause}))
                    .unwrap_or(Value::Null),
            ),
        ] {
            if !value.is_null() {
                out.insert(key.into(), value);
            }
        }
        Value::Object(out)
    }
    /// The process exit code the installers expect.
    pub fn exit(&self) -> u8 {
        u8::from(
            !(self.status == "ready"
                || matches!(self.instructions.as_str(), "present" | "appended")),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub source: String,
    pub trust: String,
    pub instructions: String,
    pub non_interactive: bool,
    pub checkout: PathBuf,
}

fn parse(arguments: &[String]) -> Result<Option<Options>, String> {
    let mut source = None;
    let mut trust = None;
    let mut instructions = None;
    let mut checkout = None;
    let mut non_interactive = false;
    let mut items = arguments.iter();
    while let Some(item) = items.next() {
        let (slot, allowed): (&mut Option<String>, &[&str]) = match item.as_str() {
            "--help" | "-h" => return Ok(None),
            "--non-interactive" if !non_interactive => {
                non_interactive = true;
                continue;
            }
            "--checkout" if checkout.is_none() => (&mut checkout, &[]),
            "--source" if source.is_none() => (&mut source, &["auto", "manual", "plugin", "skip"]),
            "--trust" if trust.is_none() => (&mut trust, &["ask", "yes", "no"]),
            "--instructions" if instructions.is_none() => {
                (&mut instructions, &["auto", "append", "skip"])
            }
            other => return Err(format!("unknown or repeated option {other:?}")),
        };
        let value = items
            .next()
            .ok_or_else(|| format!("{item} needs a value"))?;
        if !allowed.is_empty() && !allowed.contains(&value.as_str()) {
            return Err(format!("{item} must be one of {}", allowed.join(", ")));
        }
        *slot = Some(value.clone());
    }
    Ok(Some(Options {
        source: source.unwrap_or_else(|| "auto".into()),
        trust: trust.unwrap_or_else(|| "ask".into()),
        instructions: instructions.unwrap_or_else(|| "auto".into()),
        non_interactive,
        checkout: PathBuf::from(checkout.ok_or("--checkout (this repository's root) is required")?),
    }))
}

// The consent the installer asks for, in its two forms, and the menu's
// default: kept here together so the wording and the default change in one
// place. A yes is also recorded for later updates
// (`setup::codex_hook_consent`), which then approve the hooks again for each
// release they install; the text says so.
const HOOKS_PROMPT: &str = "PseudoLife's Codex hooks (briefing, reminders, cleanup, agent-board check-in, new-mail hint) run outside the sandbox, and its memory_message tool handles board mail. Approve both, and let each PseudoLife update approve the hooks again for the release it installs? Otherwise Codex asks after every update. [y/N] ";
const MENU_PROMPT: &str = "PseudoLife memory setup for Codex:\n  1. Enable automatic briefings, reminders, and session cleanup (recommended).\n     Where the agent board is on, also an agent-board check-in at session start\n     and a new-mail hint when a peer's message is waiting.\n     Approves only PseudoLife's hooks to run outside the sandbox, and its\n     memory_message tool for board mail. Each PseudoLife update approves the\n     hooks again for the release it installs; otherwise Codex asks after every\n     update. Adds standing memory instructions if verification fails.\n  2. Standing memory instructions only.\n  3. Skip both.\nChoose [1/2/3, default 1]: ";
/// The menu choice a bare Enter makes.
const MENU_DEFAULT: &str = "1";

/// `(approved, fallback_allowed)`, asking only on a terminal; the menu may
/// turn the run into "instructions only" or "skip both".
#[cfg(test)]
fn consent(
    options: &mut Options,
    terminal: bool,
    input: &mut dyn BufRead,
    prompt: &mut dyn Write,
) -> (bool, bool) {
    let (approved, fallback, _) = consent_answer(options, terminal, input, prompt);
    (approved, fallback)
}

/// [`consent`], with the answer to record for later updates: yes or no
/// when the user gave one (`--trust yes|no`, a typed y, or n or Enter at
/// the y/N prompt, whose stated default is N; a menu choice of 1 or Enter,
/// its default, 2 or 3), `None` when they were not asked or gave no answer
/// (no terminal, end of input, anything else typed).
fn consent_answer(
    options: &mut Options,
    terminal: bool,
    input: &mut dyn BufRead,
    prompt: &mut dyn Write,
) -> (bool, bool, Option<Consent>) {
    let flag = match options.trust.as_str() {
        "yes" => Some(Consent::Yes),
        "no" => Some(Consent::No),
        _ => None,
    };
    if options.source == "skip" {
        return (false, options.instructions == "append", flag);
    }
    if options.trust == "yes" {
        return (true, true, flag);
    }
    if options.trust == "no" || options.non_interactive || !terminal {
        return (false, options.instructions == "append", flag);
    }
    let mut answer = String::new();
    if options.instructions != "auto" {
        let _ = write!(prompt, "{HOOKS_PROMPT}");
        let _ = prompt.flush();
        if input.read_line(&mut answer).unwrap_or(0) == 0 {
            // End of input is no answer at all.
            return (false, options.instructions == "append", None);
        }
        // Enter takes the stated default, N, which is an answer too.
        let (approved, recorded) = match answer.trim().to_lowercase().as_str() {
            "y" | "yes" => (true, Some(Consent::Yes)),
            "" | "n" | "no" => (false, Some(Consent::No)),
            _ => (false, None),
        };
        return (approved, options.instructions == "append", recorded);
    }
    let _ = write!(prompt, "{MENU_PROMPT}");
    let _ = prompt.flush();
    if input.read_line(&mut answer).unwrap_or(0) == 0 {
        // End of input is not approval.
        return (false, false, None);
    }
    let choice = match answer.trim() {
        "" => MENU_DEFAULT,
        other => other,
    };
    match choice {
        "1" => (true, true, Some(Consent::Yes)),
        "2" => {
            options.source = "skip".into();
            (false, true, Some(Consent::No))
        }
        other => {
            options.source = "skip".into();
            options.instructions = "skip".into();
            (false, false, (other == "3").then_some(Consent::No))
        }
    }
}

/// Records `answer` under the Codex home for later updates; a failure is a
/// line for stderr, never a failed setup.
fn record_answer(home: &Path, answer: Consent) -> Option<String> {
    crate::setup::codex_hook_consent::write(home, answer)
        .err()
        .map(|error| {
            format!(
                "Your answer about Codex hook approval could not be recorded for later updates ({error}); rerun the installer to record it."
            )
        })
}

/// Records what the user answered, and that they set Codex up without hooks
/// (`--source skip`), which `doctor` must be able to tell from hooks that
/// failed to install. The skip says nothing about hooks that are approved
/// already, so it is never recorded as an answer.
fn record_choice(home: &Path, skip: bool, answer: Option<Consent>) -> Option<String> {
    let answered = answer.and_then(|answer| record_answer(home, answer));
    let noted = crate::setup::codex_hook_consent::note_skip(home, skip)
        .err()
        .map(|error| {
            format!(
                "Whether you want Codex hooks could not be recorded ({error}), so pseudolife-mcp doctor may report them wrongly; rerun the installer to record it."
            )
        });
    match (answered, noted) {
        (Some(answered), Some(noted)) => Some(format!("{answered}\n{noted}")),
        (answered, noted) => answered.or(noted),
    }
}

pub async fn inventory(client: &mut impl Rpc, cwd: &Path) -> Result<(Value, Vec<Hook>), Fail> {
    let config = client
        .rpc("config/read", json!({"includeLayers": true, "cwd": cwd}))
        .await?;
    let result = client.rpc("hooks/list", json!({"cwds": [cwd]})).await?;
    let entries = result["data"].as_array().cloned().unwrap_or_default();
    if entries.len() != 1
        || entries[0]["errors"]
            .as_array()
            .is_some_and(|e| !e.is_empty())
    {
        return Err(Fail::new("Codex could not load its hook configuration."));
    }
    let unsupported = || Fail::new("This Codex hook-list schema is unsupported; use Codex /hooks.");
    let hooks = entries[0]["hooks"]
        .as_array()
        .ok_or_else(unsupported)?
        .iter()
        .map(|h| Hook::parse(h).ok_or_else(unsupported))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((config, hooks))
}

/// What the setup reads besides its options: Codex, the daemon and the
/// environment, injected so tests never reach the real ones.
#[allow(async_fn_in_trait)]
pub trait Host {
    type Codex: Codex;
    type Daemon: Daemon;
    fn codex(&self, home: &Path, cwd: &Path) -> Result<Self::Codex, Fail>;
    fn daemon(&self, url: String, token: Option<TokenFor>) -> Self::Daemon;
    fn var(&self, key: &str) -> Option<String>;
    /// Whether `checkout`'s plugin folder is release `version`'s, so moving
    /// Codex's copy to that release keeps it equal to what this run vets;
    /// the reason when it is not or cannot be told.
    fn release_checkout(&self, checkout: &Path, version: &str) -> Result<(), String>;
}

const FILE_KEY: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
const TOKEN_KEY: &str = "PSEUDOLIFE_MCP_TOKEN";
const URL_KEY: &str = "PSEUDOLIFE_MCP_DAEMON_URL";

/// The child environment changes, the daemon URL and the bearer.
type Connection = (Vec<(String, Option<String>)>, String, Option<TokenFor>);

/// The connection the check uses: the credential step's token file and
/// URL over this process's environment (the hooks Codex starts inherit the
/// same), and the bearer read from that file. With no registration yet (a
/// first install: `codex mcp add` runs after this step) the hooks find
/// their token through the managed connection, so the check reads it there
/// too, or it would read the daemon with no bearer and be refused (hosted
/// acceptance run 46138068421).
fn connection(host: &impl Host, home: &Path, report: &Report) -> Result<Connection, Fail> {
    let mut environment = Vec::new();
    let mut file = host.var(FILE_KEY).filter(|v| !v.is_empty());
    let mut literal = host.var(TOKEN_KEY).filter(|v| !v.is_empty());
    // The managed connection, when the check falls back to it: its URL and
    // whether it records a token file.
    let mut managed: Option<(String, bool)> = None;
    if let Some(path) = report
        .credential
        .get("credential_file_path")
        .and_then(Value::as_str)
    {
        let configured = (!path.is_empty()).then(|| path.to_owned());
        environment.push((FILE_KEY.to_owned(), configured.clone()));
        environment.push((TOKEN_KEY.to_owned(), None));
        literal = None;
        file = match configured {
            Some(path) => Some(path),
            None => {
                // One that names no URL is a connection error to the
                // hooks, so its token file is not used.
                let recorded = crate::setup::codex::read_connection(
                    &crate::setup::codex::connection_path(home),
                )?
                .filter(|(url, _)| !url.is_empty());
                let token_file = recorded.as_ref().map(|(_, t)| t.clone());
                managed = recorded.map(|(url, token_file)| (url, !token_file.is_empty()));
                token_file.filter(|v| !v.is_empty())
            }
        };
    }
    let mut url = host.var(URL_KEY).filter(|v| !v.is_empty());
    if let Some(chosen) = report
        .credential
        .get("daemon_url")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
    {
        url = Some(chosen.to_owned());
        environment.push((URL_KEY.to_owned(), url.clone()));
    }
    // The hooks' own rules for the managed connection: a tokenless one names
    // the URL whatever is exported; with a token an exported URL must agree,
    // or the hooks refuse it, and the bearer never goes to another daemon.
    if let Some((recorded, has_token)) = managed {
        match &url {
            Some(exported)
                if has_token
                    && exported.trim_end_matches('/') != recorded.trim_end_matches('/') =>
            {
                return Err(Fail::detail(format!(
                    "{URL_KEY} names {exported}, but Codex's managed connection ({}) names {recorded}, and the hooks refuse that mismatch. Rerun the installer with the daemon Codex should use (--daemon-url, or -DaemonUrl for install.ps1); for a standalone run, unset {URL_KEY} or set it to {recorded}.",
                    crate::setup::codex::connection_path(home).display()
                )));
            }
            Some(_) if has_token => {}
            _ => url = Some(recorded),
        }
    }
    let url = url.unwrap_or_else(|| crate::daemon_url::DEFAULT_URL.to_owned());
    let token = match file {
        Some(path) => {
            bank_store::open(&url, Path::new(&path)).map_err(|error| match error {
                OpenError::Elsewhere(refusal) => Fail::detail(refusal.to_string()),
                OpenError::Unusable(_) => Fail::detail(format!(
                    "The configured credential file {path} is missing, unsafe, or malformed; repair it (rerun the installer), then retry."
                )),
            })?
        }
        None => literal.map(|token| bank_store::given(&url, &token)),
    };
    Ok((environment, url, token))
}

fn hooks_disabled(config: &Value) -> bool {
    config["config"]["features"]["hooks"] == false
}

pub async fn setup<H: Host>(
    options: &Options,
    home: &Path,
    host: &H,
    approved: bool,
    fallback_allowed: bool,
) -> Report {
    let mut report = Report {
        source: if options.source == "auto" {
            "skip".into()
        } else {
            options.source.clone()
        },
        status: "pending".into(),
        instructions: "skipped".into(),
        ..Report::default()
    };
    if options.source == "skip" {
        report.status = "skipped".into();
    } else if let Err(error) = hook_setup(options, home, host, approved, &mut report).await {
        report.status = "unavailable".into();
        report.recovery = Some(error.to_string());
    }
    match instructions::standing(
        home,
        &options.checkout,
        &options.instructions,
        fallback_allowed,
        report.status == "ready",
        &mut report,
    ) {
        Ok(state) => report.instructions = state.into(),
        Err((file, error)) => {
            report.instructions = "skipped".into();
            report.instructions_error = Some((file, error.to_string()));
            let lead = report
                .recovery
                .take()
                .map(|r| format!("{r} "))
                .unwrap_or_default();
            report.recovery = Some(format!(
                "{lead}Standing instructions could not be written: {error}"
            ));
        }
    }
    report
}

/// The marketplace pin for this installer's release, in its own app-server
/// with plugins off, or `None` when there is nothing to pin (no PseudoLife
/// plugin or marketplace in the user's configuration). Codex is not started
/// when the files decide it. A move happens only from a checkout whose
/// plugin folder is the release's, since the hooks are vetted against the
/// checkout right after.
async fn pin_marketplace<H: Host>(
    host: &H,
    codex: &H::Codex,
    home: &Path,
    cwd: &Path,
    checkout: &Path,
) -> Option<Value> {
    use crate::setup::codex::marketplace;
    const RETRY: &str = "rerun the installer";
    let version = env!("CARGO_PKG_VERSION");
    if !marketplace::wanted(home) {
        return None;
    }
    if let Some(settled) = marketplace::settled(home, version) {
        return Some(settled);
    }
    if let Err(reason) = host.release_checkout(checkout, version) {
        return Some(marketplace::report(
            marketplace::LEFT,
            format!(
                "Codex's PseudoLife marketplace was not pinned to v{version}: {reason}, and the hooks are checked against this checkout; run the installer from the release checkout (git checkout v{version}) to pin it"
            ),
        ));
    }
    Some(match codex.open(&marketplace::overrides(), &[]).await {
        Ok(mut client) => {
            let pinned = marketplace::pin(&mut client, home, cwd, version, RETRY).await;
            client.close().await;
            pinned
        }
        Err(error) => marketplace::report(
            marketplace::FAILED,
            format!(
                "Codex could not be started to pin its PseudoLife marketplace ({error}); nothing changed; {RETRY} to retry"
            ),
        ),
    })
}

async fn hook_setup<H: Host>(
    options: &Options,
    home: &Path,
    host: &H,
    approved: bool,
    report: &mut Report,
) -> Result<(), Fail> {
    let legacy = definitions::legacy_commands(&options.checkout).map_err(Fail::detail)?;
    let scripts = options.checkout.join("plugin").join("hooks");
    let neutral = super::codex_config::Neutral::new("pseudolife-hook-check-")?;
    let cwd = neutral.0.clone();
    let codex = host.codex(home, &cwd)?;
    // Pin Codex's marketplace to this installer's release before any other
    // Codex process starts and before the plugin's hooks are vetted against
    // this checkout, so Codex's copy stops following master (#2290). It runs
    // in its own app-server with plugins off (`marketplace::overrides`). A
    // failure is reported, never fatal: the old ref is put back and vetting
    // judges what is there.
    if options.source != "manual" {
        report.marketplace = pin_marketplace(host, &codex, home, &cwd, &options.checkout).await;
    }
    let (config, hooks) = {
        let mut client = codex.open(&json!({}), &[]).await?;
        let outcome = async {
            let (config, hooks) = inventory(&mut client, &cwd).await?;
            let credential = crate::setup::codex::configure_credential_file(
                &mut client,
                home,
                &cwd,
                Some(config.clone()),
                None,
            )
            .await?;
            for key in ["backup", "connection_backup"] {
                if let Some(path) = credential[key].as_str() {
                    report.backed_up(PathBuf::from(path));
                }
            }
            for (key, value) in credential.as_object().into_iter().flatten() {
                if key != "backup" && key != "connection_backup" {
                    report.credential.insert(key.clone(), value.clone());
                }
            }
            let (config, hooks) = if credential["credential_file_configured"] == true {
                inventory(&mut client, &cwd).await?
            } else {
                (config, hooks)
            };
            Ok::<_, Fail>((config, hooks))
        }
        .await;
        client.close().await;
        outcome?
    };
    if hooks_disabled(&config) {
        return Err(Fail::new(
            "Codex hooks are disabled in configuration (features.hooks = false); setup preserves that choice.",
        ));
    }
    if options.source == "auto"
        && config["config"]["plugins"][definitions::PLUGIN_ID]["enabled"] == false
    {
        return Err(Fail::new(
            "The PseudoLife plugin is disabled in Codex. Re-enable it if desired, or choose manual hooks (--codex-hooks manual; install.ps1: -CodexHooks manual).",
        ));
    }
    let (source, selected, obsolete) = manual::select(&hooks, home, &options.source, &legacy)?;
    let mut selected: Vec<Hook> = selected.into_iter().cloned().collect();
    let obsolete_any = !obsolete.is_empty();
    report.source = source.clone();
    let vet = |selected: &[&Hook], complete: bool| -> Result<(), Fail> {
        if source == "plugin" {
            plugin::vet(selected, &options.checkout)
        } else if !selected.is_empty() || complete {
            manual::vet(selected, home, complete)
        } else {
            Ok(())
        }
    };
    {
        let selected: Vec<&Hook> = selected.iter().collect();
        if source == "plugin" || !selected.is_empty() {
            vet(&selected, !approved)?;
        }
    }
    if approved {
        if source == "manual" || obsolete_any {
            manual::install(home, report, source == "plugin", &scripts, &legacy)?;
        }
        let mut client = codex.open(&json!({}), &[]).await?;
        let outcome = async {
            let (fresh, listed) = inventory(&mut client, &cwd).await?;
            let (_, mine, _) = manual::select(&listed, home, &source, &legacy)?;
            if !manual::complete_set(&mine, &source) {
                return Err(Fail::new(
                    "Codex did not discover the installed PseudoLife hooks.",
                ));
            }
            vet(&mine, true)?;
            trust::trust_hooks(&mut client, &fresh, &mine, home, &cwd, report).await?;
            trust::mailbox_approval(
                &fresh,
                home,
                report,
                Some((&mut client, cwd.as_path())),
                trust::Unregistered::Defer,
            )
            .await;
            Ok::<_, Fail>((
                fresh.clone(),
                listed.clone(),
                mine.into_iter().cloned().collect::<Vec<_>>(),
            ))
        }
        .await;
        client.close().await;
        let (_, _, mine) = outcome?;
        selected = mine;
    } else {
        trust::mailbox_approval::<<H::Codex as Codex>::Session>(
            &config,
            home,
            report,
            None,
            trust::Unregistered::Defer,
        )
        .await;
    }
    if obsolete_any && !approved {
        return Err(Fail::new(
            "Duplicate PseudoLife hooks need migration. Rerun the installer and approve the Codex hooks, or remove the duplicates in Codex /hooks.",
        ));
    }
    let chosen: Vec<&Hook> = selected.iter().collect();
    if !manual::complete_set(&chosen, &source) {
        report.recovery = Some(format!(
            "{NOT_INSTALLED} The user decides: rerun the installer with {TRUST_YES}; --instructions append adds written instructions instead."
        ));
        return Ok(());
    }
    let (config, hooks, selected) = {
        let mut client = codex.open(&json!({}), &[]).await?;
        let outcome = async {
            let (config, listed) = inventory(&mut client, &cwd).await?;
            let mine: Vec<Hook> = manual::select(&listed, home, &source, &legacy)?
                .1
                .into_iter()
                .cloned()
                .collect();
            Ok::<_, Fail>((config, listed, mine))
        }
        .await;
        client.close().await;
        outcome?
    };
    let chosen: Vec<&Hook> = selected.iter().collect();
    vet(&chosen, true)?;
    if chosen.iter().any(|h| h.trust_status != "trusted") {
        report.recovery = Some(format!(
            "PseudoLife hooks await approval. The user decides: review them in Codex /hooks, or rerun the installer with {TRUST_YES}."
        ));
        return Ok(());
    }
    let (environment, url, token) = connection(host, home, report)?;
    let daemon = host.daemon(url, token);
    let digest_dir = verify::digest_dir(&|key| {
        environment
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| host.var(key))
    });
    report.verified = Some(
        verify::verify(
            &codex,
            &daemon,
            verify::Verification {
                cwd: &cwd,
                effective: &config,
                all: &hooks,
                selected: &chosen,
                environment: &environment,
                digest_dir,
                coordination_setting: host.var("PSEUDOLIFE_AGENT_COORDINATION"),
            },
        )
        .await?,
    );
    report.status = "ready".into();
    report.mailbox_approval_notice = Some(trust::mailbox_notice(
        report.mailbox_approval.as_deref().unwrap_or("declined"),
        report.mailbox_approval_detail.as_deref(),
    ));
    Ok(())
}

// -- the real host -------------------------------------------------------------

struct RealHost;

impl Host for RealHost {
    type Codex = verify::RealCodex;
    type Daemon = verify::RealDaemon;
    fn codex(&self, home: &Path, cwd: &Path) -> Result<Self::Codex, Fail> {
        Ok(verify::RealCodex {
            executable: crate::setup::codex::resolve_codex()?,
            home: home.to_owned(),
            cwd: cwd.to_owned(),
        })
    }
    fn daemon(&self, url: String, token: Option<TokenFor>) -> Self::Daemon {
        verify::RealDaemon { url, token }
    }
    fn var(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
    fn release_checkout(&self, checkout: &Path, version: &str) -> Result<(), String> {
        let git = crate::runtime::registrations::absolute_command("git").ok_or(
            "git was not found on an absolute PATH entry to compare this checkout with the release",
        )?;
        release_checkout_with(
            &crate::cli::update::clients::NativeRunner,
            &git,
            checkout,
            version,
        )
    }
}

/// Whether the working tree's `plugin/` folder in `checkout` equals release
/// tag `v<version>`, by `git` through `runner`; the error names what
/// happened. Exit codes alone cannot say it: the runner also returns 1 for
/// a failed spawn and 124 for a timeout, so a difference is read from git's
/// own list of files and a failure from git's own message.
pub(super) fn release_checkout_with(
    runner: &impl crate::cli::update::clients::Runner,
    git: &Path,
    checkout: &Path,
    version: &str,
) -> Result<(), String> {
    use crate::cli::update::clients::Output;
    let checkout = checkout
        .to_str()
        .ok_or("this checkout's path is not Unicode")?;
    let tag = format!("refs/tags/v{version}");
    let run = |args: &[&str]| {
        let mut all = vec!["-C", checkout];
        all.extend_from_slice(args);
        runner.run(git, &all, None, std::time::Duration::from_secs(30), &[])
    };
    let failure = |output: &Output, doing: &str| -> String {
        let said = output.text();
        let said = said.lines().map(str::trim).find(|line| !line.is_empty());
        match (output.code, said) {
            (124, _) => format!("git did not finish {doing} within 30 s"),
            (_, Some(message)) => {
                let message: String = message.chars().take(200).collect();
                format!("git could not {doing} ({message})")
            }
            (code, None) => format!("git could not be run to {doing} (exit {code})"),
        }
    };
    let found = run(&["rev-parse", "--verify", &format!("{tag}^{{commit}}")]);
    if found.code != 0 {
        return Err(failure(
            &found,
            &format!("find release tag v{version} in this checkout"),
        ));
    }
    let diff = run(&["diff", "-z", "--name-only", &tag, "--", "plugin"]);
    if diff.code != 0 {
        return Err(failure(
            &diff,
            &format!("compare this checkout's plugin folder with release v{version}"),
        ));
    }
    // Only what the diff lists is a changed file. With `-z` git ends every
    // listed path with a NUL and never quotes it, and the runner appends
    // git's error stream after the listing, so whatever follows the last
    // NUL is a warning (a line-ending notice, an unreadable configuration
    // file), never a path; the pathspec puts every listed path under
    // plugin/.
    let listed = diff
        .bytes
        .iter()
        .rposition(|byte| *byte == 0)
        .map_or(&[][..], |end| &diff.bytes[..end]);
    let changed: Vec<String> = listed
        .split(|byte| *byte == 0)
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .filter(|path| path.starts_with("plugin/"))
        .collect();
    match changed.as_slice() {
        [] => Ok(()),
        [first, rest @ ..] => Err(format!(
            "this checkout's plugin folder differs from release v{version} ({first}{})",
            if rest.is_empty() {
                String::new()
            } else {
                format!(" and {} more", rest.len())
            }
        )),
    }
}

/// The first words of the report for hooks that are not there.
const NOT_INSTALLED: &str = "Hooks are not installed.";

/// Hooks that the user said no to are not missing: in the run that said it,
/// and later as long as they are not installed. Installed hooks that await
/// approval after an earlier no are open all the same, because that no was to
/// the installer's approval, not to reviewing them in Codex. The installers
/// match the first words and ask for nothing then.
fn as_chosen(home: &Path, answer: Option<Consent>, report: &mut Report) {
    use crate::setup::codex_hook_consent::{Recorded, read};
    let missing = report
        .recovery
        .as_deref()
        .is_some_and(|why| why.starts_with(NOT_INSTALLED));
    if report.status == "pending"
        && (answer == Some(Consent::No) || (missing && read(home) == Recorded::Answer(Consent::No)))
    {
        let instructions = report
            .instructions_error
            .as_ref()
            .map(|(_, error)| format!(" Standing instructions could not be written: {error}"))
            .unwrap_or_default();
        report.recovery = Some(format!(
            "PseudoLife hooks stay off in Codex, as the user chose, so its sessions start without a memory briefing. To turn them on, review them in Codex /hooks, or rerun the installer with {TRUST_YES}.{instructions}"
        ));
    }
}

pub(super) fn run(arguments: &[String]) -> u8 {
    let mut options = match parse(arguments) {
        Ok(Some(options)) => options,
        Ok(None) => {
            let _ = writeln!(io::stdout().lock(), "{USAGE}");
            return 0;
        }
        Err(message) => return super::codex_config::usage(&message, USAGE),
    };
    let terminal = io::stdin().is_terminal();
    // Read before the menu, which turns an unclear reply into a skip too.
    let skip = options.source == "skip";
    let (approved, fallback_allowed, answer) = consent_answer(
        &mut options,
        terminal,
        &mut io::stdin().lock(),
        &mut io::stderr().lock(),
    );
    let home = super::codex_config::codex_home();
    if let Ok(home) = &home
        && let Some(line) = record_choice(home, skip, answer)
    {
        let _ = writeln!(io::stderr().lock(), "{line}");
    }
    let report = match (home, super::codex_config::runtime()) {
        (Ok(home), Some(runtime)) => {
            let mut report = runtime.block_on(setup(
                &options,
                &home,
                &RealHost,
                approved,
                fallback_allowed,
            ));
            as_chosen(&home, answer, &mut report);
            report
        }
        (Err(error), _) => Report {
            source: if options.source == "auto" {
                "skip".into()
            } else {
                options.source.clone()
            },
            status: "unavailable".into(),
            instructions: "skipped".into(),
            recovery: Some(format!("{error} {RECOVERY}")),
            ..Report::default()
        },
        (_, None) => Report {
            source: "skip".into(),
            status: "unavailable".into(),
            instructions: "skipped".into(),
            recovery: Some(format!("The setup runtime could not start. {RECOVERY}")),
            ..Report::default()
        },
    };
    if writeln!(io::stdout().lock(), "{}", report.json()).is_err() {
        return 1;
    }
    let mut err = io::stderr().lock();
    for line in stderr_lines(&report) {
        let _ = writeln!(err, "{line}");
    }
    report.exit()
}

/// `codex-runtime-defaults --approve-memory-message`: apply the
/// `memory_message` approval that a first install's hook step deferred
/// ("after-registration") because the server was not registered yet. The
/// consent was given to that step; this one only finishes it. Returns the
/// report fields and the line for stderr. Never fails the step.
pub(super) async fn approve_registered_mailbox(
    client: &mut impl Rpc,
    home: &Path,
    cwd: &Path,
) -> (Map<String, Value>, String) {
    let mut report = Report::default();
    // With a client the approval reads Codex's configuration afresh.
    let state = trust::mailbox_approval(
        &Value::Null,
        home,
        &mut report,
        Some((client, cwd)),
        trust::Unregistered::Refuse,
    )
    .await;
    let notice =
        trust::registered_mailbox_notice(&state, report.mailbox_approval_detail.as_deref());
    let mut fields = Map::new();
    fields.insert("mailbox_approval".into(), json!(state));
    if let Some(detail) = report.mailbox_approval_detail {
        fields.insert("mailbox_approval_detail".into(), json!(detail));
    }
    if let Some(backup) = report.backups.first() {
        fields.insert("mailbox_backup".into(), json!(backup));
    }
    (fields, notice)
}

/// The report fields and the stderr line when `codex-runtime-defaults
/// --approve-memory-message` could not reach Codex at all (no Codex home,
/// scratch folder, executable or session), so the deferred approval was
/// not applied: "unavailable", with `reason` (the setup error) in the detail.
pub(super) fn unapplied_mailbox(reason: &str) -> (Map<String, Value>, String) {
    let mut fields = Map::new();
    fields.insert("mailbox_approval".into(), json!("unavailable"));
    fields.insert(
        "mailbox_approval_detail".into(),
        json!(format!("Codex could not be reached: {reason}")),
    );
    (fields, trust::unreached_mailbox_notice(reason))
}

/// What the step says on stderr after its report.
fn stderr_lines(report: &Report) -> Vec<String> {
    let mut lines = Vec::new();
    // A deferred approval's line says it follows the registration; the step
    // that applies it prints the outcome, and if no registration follows,
    // a later installer run with consent that finds the server approves it.
    if report.status == "ready"
        && let Some(notice) = &report.mailbox_approval_notice
    {
        lines.push(notice.clone());
    }
    if let Some((file, cause)) = &report.instructions_error {
        lines.push(format!(
            "Codex standing instructions were not written to {}: {cause} Fix that, then rerun the installer{}.",
            file.display(),
            if report.status == "ready" {
                " (the hooks are set up either way)"
            } else {
                ""
            }
        ));
    }
    lines
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
