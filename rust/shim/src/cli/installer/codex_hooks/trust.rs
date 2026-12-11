//! Approving the selected hooks (`hooks.state.<key>.trusted_hash`, and for a
//! plugin hook on Codex 0.164.0 or later `trusted_content_hash`, set to the
//! hashes Codex itself computed) and board mail's `memory_message` tool,
//! through Codex's versioned configuration API.
//!
//! This writes past Codex's own approval prompt, with the user's consent
//! (`--codex-hook-trust yes`, or yes at the installer's question), for the
//! hooks the caller has already vetted as this installation's. It must
//! never approve a handler or a plugin bundle other than the one Codex just
//! reported for the bundle on disk, never approve a handler the user
//! disabled, and never write for a hash form it does not recognise; any of
//! those refuses the whole approval, so nothing is half written.
use super::{Fail, Hook, Report};
use crate::setup::codex::{Edit, Rpc, SERVER, WritePlan, user_config};
use crate::setup::codex_hook_trust::{bundle_hash, split_current_hash};
use serde_json::{Value, json};
use std::path::Path;

pub const MAILBOX_TOOL: &str = "memory_message";

const UNSUPPORTED_HASH: &str =
    "Unsupported Codex hook hash format; approve the hooks in Codex /hooks.";

/// The plugin root Codex fingerprints for a plugin hook listed from
/// `<root>/hooks/hooks.json`.
fn plugin_root(hook: &Hook) -> Option<&Path> {
    let source = Path::new(&hook.source_path);
    (source.file_name()? == "hooks.json" && source.parent()?.file_name()? == "hooks")
        .then(|| source.parent()?.parent())
        .flatten()
}

/// The edits approving `hook` at the hashes Codex reported for it.
fn approval_edits(hook: &Hook) -> Result<Vec<Edit>, Fail> {
    let (declaration, content) =
        split_current_hash(&hook.current_hash).ok_or_else(|| Fail::new(UNSUPPORTED_HASH))?;
    let mut edits = vec![Edit::new(
        &["hooks", "state", &hook.key, "trusted_hash"],
        json!(declaration),
    )];
    if let Some(content) = content {
        // Codex binds only plugin hooks to their bundle. The bundle hash is
        // written only when the bundle on disk hashes to exactly what Codex
        // reported, so the approval covers the files this installer vetted.
        if hook.source != "plugin" {
            return Err(Fail::new(
                "Codex reported a plugin content hash for a hook that is not a plugin's; approve the hooks in Codex /hooks.",
            ));
        }
        let root = plugin_root(hook).ok_or_else(|| {
            Fail::new(
                "Codex listed the PseudoLife plugin hooks from a file other than <plugin>/hooks/hooks.json, so setup cannot confirm the plugin copy; approve the hooks in Codex /hooks.",
            )
        })?;
        match bundle_hash(root) {
            Ok(hash) if hash == content => {}
            Ok(_) => {
                return Err(Fail::new(
                    "The PseudoLife plugin copy does not hash to what Codex reported: its files changed while setup ran, or this Codex fingerprints plugins differently from the one setup knows; rerun the installer, and if it refuses again approve the hooks in Codex /hooks.",
                ));
            }
            Err(error) => {
                return Err(Fail::detail(format!(
                    "Setup could not read the PseudoLife plugin copy at {} to confirm Codex's hash ({error}); approve the hooks in Codex /hooks.",
                    root.display()
                )));
            }
        }
        edits.push(Edit::new(
            &["hooks", "state", &hook.key, "trusted_content_hash"],
            json!(content),
        ));
    }
    Ok(edits)
}

pub async fn trust_hooks(
    client: &mut impl Rpc,
    config: &Value,
    hooks: &[&Hook],
    home: &Path,
    cwd: &Path,
    report: &mut Report,
) -> Result<(), Fail> {
    let mut edits = Vec::new();
    for hook in hooks {
        // A handler the user disabled stays exactly as they left it.
        if hook.trust_status == "trusted" || !hook.enabled {
            continue;
        }
        if hook.is_managed || !matches!(hook.trust_status.as_str(), "untrusted" | "modified") {
            return Err(Fail::new(
                "Codex policy or an unsupported trust state prevents automatic approval; approve the hooks in Codex /hooks.",
            ));
        }
        edits.extend(approval_edits(hook)?);
    }
    if edits.is_empty() {
        return Ok(());
    }
    user_config(config, home).map_err(|_| {
        Fail::new(
            "Codex did not expose a versioned user configuration; approve the hooks in Codex /hooks.",
        )
    })?;
    let applied = WritePlan::new(config, home, edits)?
        .apply(client, cwd)
        .await?;
    if let Some(backup) = applied.backup {
        report.backed_up(backup);
    }
    Ok(())
}

fn tool_mode(server: &Value) -> Option<Value> {
    server
        .get("tools")
        .and_then(|t| t.get(MAILBOX_TOOL))
        .and_then(|t| t.get("approval_mode"))
        .filter(|v| !v.is_null())
        .cloned()
}

/// The approval mode Codex holds for `memory_message` on Pseudolife's
/// server (the effective value first, so another layer's choice is kept;
/// the user layer's where Codex does not report the tool table), and that
/// server's user-layer table.
fn mailbox_mode(config: &Value, home: &Path) -> (Option<Value>, Option<Value>) {
    let effective = &config["config"]["mcp_servers"][SERVER];
    let user = user_config(config, home)
        .ok()
        .map(|u| u.config["mcp_servers"][SERVER].clone())
        .filter(Value::is_object);
    let current = tool_mode(effective).or_else(|| user.as_ref().and_then(tool_mode));
    (current, user)
}

/// When consent was given but Codex has no Pseudolife server yet.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Unregistered {
    /// The hook step of a first install, which runs before the installers
    /// register the server: report "after-registration" and write nothing;
    /// `codex-runtime-defaults --approve-memory-message` approves it once
    /// the server is registered (issue #1903).
    Defer,
    /// After registration: still no server is a failure ("unavailable").
    Refuse,
}

/// Record in `report` whether `memory_message` is approved, approving it
/// when consent was given (`client`) and nothing is set: "set", "already",
/// "kept-explicit" (another value stays), "declined" (no consent),
/// "after-registration" (consent, but no server to approve it on yet; see
/// [`Unregistered::Defer`]) or "unavailable" (why, in
/// `mailbox_approval_detail`). Never fails setup.
pub async fn mailbox_approval<R: Rpc>(
    config: &Value,
    home: &Path,
    report: &mut Report,
    client: Option<(&mut R, &Path)>,
    unregistered: Unregistered,
) -> String {
    let result: Result<String, Fail> = async {
        let (config, client) = match client {
            Some((client, cwd)) => {
                // The trust write just before moved the version.
                let fresh = client
                    .rpc("config/read", json!({"includeLayers":true,"cwd":cwd}))
                    .await?;
                (fresh, Some((client, cwd)))
            }
            None => (config.clone(), None),
        };
        let (current, server) = mailbox_mode(&config, home);
        if current.as_ref().and_then(Value::as_str) == Some("approve") {
            return Ok("already".into());
        }
        if let Some(current) = current {
            report.mailbox_approval_detail = Some(format!("approval_mode = {current}"));
            return Ok("kept-explicit".into());
        }
        let Some((client, cwd)) = client else {
            return Ok("declined".into());
        };
        // Writing the key without the server's own table would leave Codex
        // a server with no command.
        if server
            .as_ref()
            .and_then(Value::as_object)
            .is_none_or(|s| s.is_empty())
        {
            // Only a server no layer registers yet is the installers' to
            // register; one another layer holds stays a refusal.
            let effective = &config["config"]["mcp_servers"][SERVER];
            if unregistered == Unregistered::Defer
                && effective.as_object().is_none_or(|s| s.is_empty())
            {
                return Ok("after-registration".into());
            }
            return Err(Fail::new(
                "Codex's user configuration has no pseudolife-memory server.",
            ));
        }
        let plan = WritePlan::new(
            &config,
            home,
            vec![Edit::new(
                &[
                    "mcp_servers",
                    SERVER,
                    "tools",
                    MAILBOX_TOOL,
                    "approval_mode",
                ],
                json!("approve"),
            )],
        )?;
        if let Some(backup) = plan.apply(client, cwd).await?.backup {
            report.backed_up(backup);
        }
        Ok("set".into())
    }
    .await;
    let state = result.unwrap_or_else(|error| {
        report.mailbox_approval_detail = Some(error.to_string());
        "unavailable".into()
    });
    report.mailbox_approval = Some(state.clone());
    state
}

/// The end-of-setup line for ready hooks: what happened to the
/// `memory_message` approval, and the choice still open where none was set.
pub fn mailbox_notice(state: &str, detail: Option<&str>) -> String {
    notice("Hooks ready", state, detail)
}

/// The line when `codex-runtime-defaults --approve-memory-message` could
/// not reach Codex at all: the registration is unverified, so it names the
/// fix and the rerun, never a hand edit of `config.toml`.
pub fn unreached_mailbox_notice(reason: &str) -> String {
    format!(
        "Codex server registered; setup could not reach Codex to approve memory_message: {reason} Fix that, then rerun the installer interactively or with --codex-hook-trust yes (install.ps1: -CodexHookTrust yes).\nSee docs/guide/configuration.md (Experimental agent coordination)."
    )
}

/// The same line from `codex-runtime-defaults --approve-memory-message`,
/// which applies the approval a first install deferred until the server
/// was registered.
pub fn registered_mailbox_notice(state: &str, detail: Option<&str>) -> String {
    notice("Codex server registered", state, detail)
}

fn notice(subject: &str, state: &str, detail: Option<&str>) -> String {
    let table = format!("[mcp_servers.{SERVER}.tools.{MAILBOX_TOOL}]");
    let see = "\nSee docs/guide/configuration.md (Experimental agent coordination).";
    match state {
        "set" => format!(
            "{subject}; setup approved memory_message (approval_mode = \"approve\" under {table} in Codex config.toml), so a thread woken by board mail can receive, ack and send without an approval prompt. No other tool was approved.{see}"
        ),
        "already" => format!(
            "{subject}; memory_message is already approved (approval_mode = \"approve\"), so a thread woken by board mail can receive, ack and send without an approval prompt.{see}"
        ),
        "after-registration" => format!(
            "{subject}; setup approves memory_message once Codex has registered the {SERVER} server, later in this install. If this install does not register it, rerun the installer once it can, interactively or with --codex-hook-trust yes (install.ps1: -CodexHookTrust yes): that run approves it.{see}"
        ),
        _ => {
            let lead = match state {
                "kept-explicit" => format!(
                    "{subject}; setup kept your memory_message {}. ",
                    detail.unwrap_or_default()
                ),
                "unavailable" => format!(
                    "{subject}; setup could not approve memory_message: {} ",
                    detail.unwrap_or_default()
                ),
                _ => format!("{subject}; setup leaves tool approvals unchanged. "),
            };
            format!(
                "{lead}For unattended receive, ack and send, choose approval_mode = \"approve\" under {table} in Codex config.toml. Without that approval, a woken thread can stall on an approval prompt.{see}"
            )
        }
    }
}
