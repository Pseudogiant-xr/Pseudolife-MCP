//! Pin Codex's PseudoLife marketplace to the release whose clients were just
//! installed (issue #2290).
//!
//! Since Codex 0.164 a plugin hook's approval covers every byte of the
//! installed plugin copy, and every Codex start (CLI, desktop app, any
//! app-server) refreshes each git marketplace it has configured
//! (`plugins-marketplace-auto-upgrade`, Codex 0.175.0). A marketplace that
//! names no ref follows the repository's default branch, so its plugin copy,
//! and with it every hook approval, changed with almost every merge to
//! master. A marketplace pinned to a release tag never moves on Codex's own
//! refresh (one `git ls-remote` per start); only this step moves it, to the
//! release the updater or installer installed.
//!
//! Only a marketplace that is positively ours is pinned: this repository in
//! a spelling Codex records ([`is_ours`]), from the user configuration
//! alone, with no ref (the default branch) or a release tag ([`is_release_ref`]).
//! Anything else (a branch, a commit, a fork, a local folder, a table set in
//! another configuration layer) is the user's choice and is left as it is,
//! with one line saying so. The write goes through Codex's own versioned
//! configuration API (`config/batchWrite` with the user layer's version)
//! after a private backup of `config.toml`; Codex then refreshes the
//! marketplace and the installed copy (`marketplace/upgrade`). A refresh that
//! fails or does not verify puts the previous ref back.
//!
//! The pin runs in its own app-server, started with plugins off
//! ([`overrides`]) before any other Codex process of the run: an app-server
//! with plugins on starts Codex's own auto-upgrade, which on an unpinned host
//! clones the default branch into the same folders while the pin refreshes
//! them. Measured on Codex 0.175.0 (11 December 2026, the maintainer's Windows
//! host, an unpinned home with a stale recorded revision): with plugins on,
//! no round of three came out right (the refresh failed with "failed to move
//! previous marketplace root out of the way", or reported success with the
//! old copy in place, and the clone was left half-written after close); with
//! plugins off, three of three pinned and installed the release, unchanged
//! 25 s after close. Codex's own start afterwards sees the pinned ref and its
//! recorded revision agree and skips the clone.
use super::{Rpc, SetupError, dotted, files, user_config};
use serde_json::{Value, json};
use std::path::Path;

/// The marketplace's name, from `.claude-plugin/marketplace.json`.
pub const MARKETPLACE: &str = "pseudolife-mcp";
/// The plugin's folder in Codex's cache. The plugin manifest carries no
/// version, so Codex installs it as `local`.
const INSTALLED: &str = "plugins/cache/pseudolife-mcp/pseudolife-memory/local";
const REPOSITORY: &str = "pseudogiant-xr/pseudolife-mcp";
/// How long Codex may take to refresh the marketplace: it clones the whole
/// repository (10.8 s to 14.4 s on the maintainer's Windows host, Codex
/// 0.175.0, 11 December 2026), each git call bounded at 30 s by Codex
/// itself. The same bound as the updater's CLI upgrade.
const REFRESH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// The plugin whose hooks the pin protects.
const PLUGIN: &str = "pseudolife-memory@pseudolife-mcp";

/// The pin's outcome states.
pub const PINNED: &str = "pinned";
pub const CURRENT: &str = "current";
pub const LEFT: &str = "left";
pub const ABSENT: &str = "absent";
pub const FAILED: &str = "failed";

/// Whether `source` names this repository in a spelling Codex records for
/// it: `owner/repo`, an HTTPS GitHub URL, or a GitHub SSH URL, with or
/// without `.git` and one trailing slash, letters in any case. A fork,
/// another host, a path inside the repository, credentials in the URL, plain
/// HTTP and a local folder are not recognised, so they are never rewritten.
pub fn is_ours(source: &str) -> bool {
    let lower = source.trim().to_ascii_lowercase();
    let lower = lower.strip_suffix('/').unwrap_or(&lower);
    let lower = lower.strip_suffix(".git").unwrap_or(lower);
    [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
        "",
    ]
    .iter()
    .any(|prefix| lower.strip_prefix(prefix) == Some(REPOSITORY))
}

/// Whether `reference` is a release tag, `v<major>.<minor>.<patch>`.
pub fn is_release_ref(reference: &str) -> bool {
    reference.strip_prefix('v').is_some_and(release_version)
}

fn release_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// The tag for release `version`, or `None` when `version` is not a plain
/// release version (a build suffix, an empty or malformed version).
pub fn release_ref(version: &str) -> Option<String> {
    release_version(version).then(|| format!("v{version}"))
}

/// What the pin will do with the marketplace as Codex reports it.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// No PseudoLife marketplace is configured.
    Absent,
    /// The marketplace is the user's choice; the reason says which.
    Leave(String),
    /// Already pinned to the target.
    Current,
    /// Pin it: the previous ref (none for the default branch) and the target.
    Pin { from: Option<String>, to: String },
}

/// The decision for `effective` (Codex's merged configuration) and `user`
/// (the user layer's own values), pinning to `target`.
pub fn decide(effective: &Value, user: &Value, target: &str) -> Decision {
    let Some(table) = effective
        .get("marketplaces")
        .and_then(|m| m.get(MARKETPLACE))
    else {
        return Decision::Absent;
    };
    if user.get("marketplaces").and_then(|m| m.get(MARKETPLACE)) != Some(table) {
        return Decision::Leave(
            "it is set outside your user configuration (config.toml), so it is left as it is"
                .into(),
        );
    }
    if table
        .get("source_type")
        .is_some_and(|kind| kind.as_str() != Some("git"))
    {
        return Decision::Leave("it is a local folder you chose, so it is left as it is".into());
    }
    if !table
        .get("source")
        .and_then(Value::as_str)
        .is_some_and(is_ours)
    {
        return Decision::Leave(
            "it names another source than this repository, so it is left as it is".into(),
        );
    }
    match table.get("ref") {
        None | Some(Value::Null) => Decision::Pin {
            from: None,
            to: target.into(),
        },
        Some(Value::String(reference)) if reference == target => Decision::Current,
        Some(Value::String(reference)) if is_release_ref(reference) => Decision::Pin {
            from: Some(reference.clone()),
            to: target.into(),
        },
        Some(Value::String(reference)) => Decision::Leave(format!(
            "it follows {reference}, which you chose, so it is left as it is"
        )),
        Some(_) => Decision::Leave("its ref is not text, so it is left as it is".into()),
    }
}

/// The report for state `state`, as [`pin`] returns it.
pub fn report(state: &str, detail: impl Into<String>) -> Value {
    json!({"state": state, "detail": detail.into()})
}

/// The `-c` overrides for the app-server the pin runs in: plugins off, so its
/// start does not launch Codex's marketplace auto-upgrade beside the pin's
/// own refresh (module documentation). The configuration API and
/// `marketplace/upgrade` still answer with plugins off.
pub fn overrides() -> Value {
    json!({"features.plugins": false})
}

/// The user's `config.toml` in the Codex home `home`, parsed, or `None`.
fn user_file(home: &Path) -> Option<toml::Value> {
    let text = std::fs::read_to_string(home.join("config.toml")).ok()?;
    toml::from_str(&text).ok()
}

/// Whether the pin has anything to look at, from the user's `config.toml`
/// alone and without starting Codex: the PseudoLife plugin is configured
/// and so is a PseudoLife marketplace table. A marketplace set only in
/// another configuration layer is left as it is, as [`decide`] would.
pub fn wanted(home: &Path) -> bool {
    user_file(home).is_some_and(|config| {
        config.get("plugins").and_then(|p| p.get(PLUGIN)).is_some()
            && config
                .get("marketplaces")
                .and_then(|m| m.get(MARKETPLACE))
                .is_some()
    })
}

/// The pin's outcome when the files already show it in place, so Codex need
/// not start: the user's marketplace is ours and follows `version`'s tag,
/// and the installed copy is that release. `None` when Codex must decide.
pub fn settled(home: &Path, version: &str) -> Option<Value> {
    let target = release_ref(version)?;
    let config = user_file(home)?;
    let table = config.get("marketplaces")?.get(MARKETPLACE)?;
    let ours = table
        .get("source_type")
        .is_none_or(|kind| kind.as_str() == Some("git"))
        && table
            .get("source")
            .and_then(toml::Value::as_str)
            .is_some_and(is_ours);
    (ours
        && table.get("ref").and_then(toml::Value::as_str) == Some(target.as_str())
        && installed_version(home).as_deref() == Some(version))
    .then(|| {
        json!({"state": CURRENT, "ref": target, "detail": format!("Codex's PseudoLife marketplace follows release {target}")})
    })
}

fn ref_key() -> String {
    dotted(&["marketplaces", MARKETPLACE, "ref"])
}

/// The installed copy's release version, read from its `release.json`.
fn installed_version(home: &Path) -> Option<String> {
    let bytes = std::fs::read(home.join(INSTALLED).join("release.json")).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.get("version")?.as_str().map(str::to_owned)
}

/// Codex refreshes the marketplace and its installed plugin copy; the copy
/// must then carry `version`.
async fn refresh(client: &mut impl Rpc, home: &Path, version: &str) -> Result<bool, String> {
    let response = client
        .rpc_within(
            "marketplace/upgrade",
            json!({"marketplaceName": MARKETPLACE}),
            REFRESH_TIMEOUT,
        )
        .await
        .map_err(|error| format!("Codex could not refresh the marketplace ({error})"))?;
    if response
        .get("errors")
        .and_then(Value::as_array)
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err("Codex reported an error refreshing the marketplace".into());
    }
    let upgraded = response
        .get("upgradedRoots")
        .and_then(Value::as_array)
        .is_some_and(|roots| !roots.is_empty());
    match installed_version(home) {
        Some(found) if found == version => Ok(upgraded),
        Some(found) => Err(format!(
            "Codex's plugin copy is release {found} after the refresh, not {version}"
        )),
        None => Err("Codex's plugin copy has no readable release.json after the refresh".into()),
    }
}

/// Write `value` (a ref, or `None` to remove the key) at the user layer's
/// `version`, and return the new version.
async fn write_ref(
    client: &mut impl Rpc,
    file: &Path,
    version: &str,
    value: Option<&str>,
) -> Result<String, SetupError> {
    let response = client
        .rpc(
            "config/batchWrite",
            json!({"edits":[{"keyPath":ref_key(),"value":value,"mergeStrategy":"replace"}],
                   "filePath":file,"expectedVersion":version}),
        )
        .await?;
    response
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(SetupError(
            "Codex did not confirm the configuration write; review config.toml and retry.",
        ))
}

/// Put `previous` back if the ref is still `target`; says what happened.
async fn restore(
    client: &mut impl Rpc,
    home: &Path,
    cwd: &Path,
    target: &str,
    previous: Option<&str>,
) -> &'static str {
    let Ok(read) = client
        .rpc("config/read", json!({"includeLayers": true, "cwd": cwd}))
        .await
    else {
        return "the previous ref could not be put back (Codex did not answer); a private backup of config.toml is beside it";
    };
    let Ok(user) = user_config(&read, home) else {
        return "the previous ref could not be put back (no versioned user configuration); a private backup of config.toml is beside it";
    };
    let now = user.config["marketplaces"][MARKETPLACE]["ref"].as_str();
    if now != Some(target) {
        return "the ref was changed by someone else meanwhile, so it was left as it is";
    }
    match write_ref(client, &user.path, &user.version, previous).await {
        Ok(_) => "the previous ref was put back",
        Err(_) => {
            "the previous ref could not be put back; a private backup of config.toml is beside it"
        }
    }
}

/// Pin the PseudoLife marketplace in the Codex home `home` to release
/// `version` and refresh Codex's copy: `{"state", "detail", "ref"?}`.
/// `state` is one of [`PINNED`], [`CURRENT`], [`LEFT`], [`ABSENT`],
/// [`FAILED`]. A failure never leaves a half-done pin: the previous ref is
/// put back. Callers report it and carry on.
pub async fn pin(client: &mut impl Rpc, home: &Path, cwd: &Path, version: &str) -> Value {
    let Some(target) = release_ref(version) else {
        return report(
            LEFT,
            format!(
                "{version} is not a release version, so the Codex marketplace is left as it is"
            ),
        );
    };
    let read = match client
        .rpc("config/read", json!({"includeLayers": true, "cwd": cwd}))
        .await
    {
        Ok(read) => read,
        Err(error) => {
            return report(
                FAILED,
                format!("Codex's configuration could not be read ({error}); nothing changed"),
            );
        }
    };
    let user = match user_config(&read, home) {
        Ok(user) => user,
        Err(error) => return report(FAILED, format!("{error}")),
    };
    let decision = decide(&read["config"], &user.config, &target);
    let (from, to) = match decision {
        Decision::Absent => {
            return report(ABSENT, "no PseudoLife marketplace is configured in Codex");
        }
        Decision::Leave(reason) => {
            return report(
                LEFT,
                format!("Codex's PseudoLife marketplace was not pinned to {target}: {reason}"),
            );
        }
        Decision::Current => {
            return match refresh(client, home, version).await {
                Ok(_) => {
                    json!({"state": CURRENT, "ref": target, "detail": format!("Codex's PseudoLife marketplace follows release {target}")})
                }
                Err(cause) => report(
                    FAILED,
                    format!(
                        "Codex's PseudoLife marketplace follows {target}, but {cause}; rerun the update to retry"
                    ),
                ),
            };
        }
        Decision::Pin { from, to } => (from, to),
    };
    let backup = match files::read_config(&user.path) {
        Ok(Some(bytes)) => files::backup(&user.path, &bytes).map(Some),
        Ok(None) => Ok(None),
        Err(error) => Err(error),
    };
    if let Err(error) = backup {
        return report(
            FAILED,
            format!("config.toml could not be backed up ({error}); nothing changed"),
        );
    }
    if let Err(error) = write_ref(client, &user.path, &user.version, Some(&to)).await {
        return report(
            FAILED,
            format!(
                "Codex refused the ref change ({error}); nothing changed; rerun the update to retry"
            ),
        );
    }
    let was = from
        .as_deref()
        .map_or("the repository's default branch".to_owned(), |r| {
            format!("release {r}")
        });
    match refresh(client, home, version).await {
        Ok(_) => json!({"state": PINNED, "ref": to, "detail": format!(
            "Codex's PseudoLife marketplace now follows release {to} (it followed {was}), so its plugin copy changes only at a release; to follow a branch instead, set ref to that branch under [marketplaces.{MARKETPLACE}] in Codex's config.toml and it is kept"
        )}),
        Err(cause) => {
            let restored = restore(client, home, cwd, &to, from.as_deref()).await;
            report(
                FAILED,
                format!(
                    "Codex's PseudoLife marketplace was not moved to {to}: {cause}; {restored}; rerun the update to retry"
                ),
            )
        }
    }
}

#[cfg(test)]
#[path = "marketplace_tests.rs"]
mod tests;
