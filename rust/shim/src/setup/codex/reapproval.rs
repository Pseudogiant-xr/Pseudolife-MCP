//! Release-mode `pseudolife-mcp update` approves PseudoLife's Codex hooks
//! again for the release it installs, under a narrow guard.
//!
//! Since Codex 0.164.0 a plugin hook's approval covers a hash of the whole
//! installed plugin copy, so every release stops a Codex user's PseudoLife
//! hooks until they are approved again. This module writes that approval
//! for the user, which is a trust decision made on their behalf, so it
//! acts only when it positively recognises every part of the situation and
//! refuses everything else (the threat model in the pull request that added
//! it, #2290's follow-up):
//!
//! - T1: the user said yes to Codex hook trust on this host, as the exact
//!   record `setup::codex_hook_consent` reads. Existing approvals in
//!   Codex's files are not that answer.
//! - T2: the copy Codex installed is the release this update installed. A
//!   sparse clone of the release tag, made with the same git Codex uses
//!   (so line endings match), must equal the installed copy file for file;
//!   the only extras allowed are the skills Codex generates from the
//!   release's own commands; our hash of the copy must equal the one Codex
//!   reports. The hash is computed in this run, never taken from Codex.
//! - T3: only a handler that was enabled and approved for the copy
//!   installed immediately before this update, at the declaration it still
//!   has, is approved again. Nothing else in Codex's configuration changes.
//! - T4: release mode only, and only when #2290's pin left the marketplace
//!   following this release's tag.
//! - T5: Codex 0.164.0 or later (before it an update leaves approvals
//!   valid, so there is nothing to do and nothing is said), every hook
//!   state entry of ours in exactly the shape this code knows, and every
//!   listed hook of ours carrying the fields this code reads, with a
//!   two-part hash (other fields of a listed hook are ignored); anything
//!   else refuses. There is no version ceiling: a newer Codex that hashes
//!   the plugin another way fails the hash comparison of T2, and one that
//!   adds a field to an approval entry fails the exact shape. A newer
//!   Codex that keeps both but changes what an approval permits is not
//!   caught here; the nightly real-Codex test (#2291) is for that.
//! - T6: the write goes through Codex's versioned configuration API
//!   (`config/batchWrite` with `expectedVersion`, through [`WritePlan`]:
//!   backup, lock, verify, rollback); a concurrent change refuses.
//! - T7: unattended updates never prompt. The first attended release
//!   refresh may ask for standing consent before entering this gate.
//! - T8: the tag, the shim's release and the copy's `release.json` agree;
//!   the retry entry is bound to the release, the Codex home and the old
//!   copy's hash. A downgrade the user asked for (`update --tag <older>`)
//!   is approved under the same checks (maintainer ruling, 12 December
//!   2026): only handlers approved before, with an unchanged command, for a
//!   copy equal to that tag's clone.
//!
//! Accepted gaps: a process that can already write the user's home; a
//! release built from bad content, or a release tag moved after the
//! release (nothing records the release's commit yet, #2307); the skills
//! Codex generates are allowed by path, their content unchecked; a yes
//! means trusting each later release's hook scripts, which the consent
//! text says; the record is bound to the Codex home's path, not the host,
//! so a copied home carries its yes (copying it takes write access to the
//! home, the first gap); and a Windows junction in the copy has no test,
//! since making one needs a spawned `mklink` or privilege, while the walk
//! refuses every entry that is neither a file nor a folder.
//!
//! The work is split around the pin: [`prepare`] runs every read-only check
//! (and writes the retry entry) before Codex's copy moves, and [`finish`]
//! verifies the new copy and writes the approval after. Every refusal is a
//! report, never an error: re-approval is best effort and never fails the
//! update.
use super::{Edit, Rpc, WriteLeft, WritePlan, marketplace, user_config};
use crate::setup::codex_hook_consent::{self as consent, PLUGIN, Pending, Recorded};
use crate::setup::codex_hook_trust::{bundle_hash, is_hash, split_current_hash};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The report states.
pub const REAPPROVED: &str = "reapproved";
pub const CURRENT: &str = "current";
pub const REFUSED: &str = "refused";
/// No yes is recorded (no record, or one that is not exactly ours).
pub const NO_CONSENT: &str = "no-consent";
/// The user recorded no.
pub const OFF: &str = "off";
/// No handler was approved for the copy installed before this update.
pub const NOTHING_APPROVED: &str = "nothing-approved";
/// Every handler of ours is switched off: nothing to carry, nothing to say.
pub const DISABLED: &str = "disabled";
/// The pin left the marketplace as the user set it (or found none), so
/// there is no release copy to approve: nothing to say beyond the pin's
/// own line.
pub const NOT_PINNED: &str = "not-pinned";
/// Codex older than [`CODEX_FLOOR`] binds no approval to the plugin's files,
/// so an update leaves its approvals valid: nothing to do, nothing to say.
pub const PREDATES: &str = "predates";

/// Content binding arrived in Codex 0.164.0; before it there is nothing to
/// re-approve and the record shapes differ.
pub const CODEX_FLOOR: (u64, u64, u64) = (0, 164, 0);

/// The handler keys of the plugin's own `hooks/hooks.json`.
fn key_prefix() -> String {
    format!("{PLUGIN}:hooks/hooks.json:")
}

/// The installed plugin copy Codex fingerprints.
pub fn installed_root(home: &Path) -> PathBuf {
    home.join("plugins/cache")
        .join(marketplace::MARKETPLACE)
        .join("pseudolife-memory/local")
}

/// The fix for a refusal a later run of release `release` can clear, named
/// only where a retry entry exists for that run to finish from.
/// `--clients-only`, because on a host whose daemon already runs the
/// release a plain update has nothing to do and never reaches the Codex
/// step; `--tag`, because the run may have installed a release other than
/// the newest, and a run for another release drops the retry entry.
pub fn rerun(release: &str) -> String {
    format!("rerun pseudolife-mcp update --clients-only --tag {release}")
}

/// This repository, as the release clone fetches it: [`ours`] has proved
/// the marketplace names it, in whichever spelling Codex recorded, and a
/// spelling such as `owner/repo` is not a URL git can clone.
pub const SOURCE: &str = "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git";

/// The fix named when the approval needs the user once.
pub const APPROVE_ONCE: &str = "approve the PseudoLife handlers once in Codex (/hooks in the CLI, Settings > Hooks in the app), or rerun the installer with --codex-hook-trust yes (install.ps1: -CodexHookTrust yes)";

/// The report for state `state`.
pub fn report(state: &str, detail: impl Into<String>) -> Value {
    json!({"state": state, "detail": detail.into()})
}

pub fn refused(cause: impl std::fmt::Display, fix: &str) -> Value {
    report(
        REFUSED,
        format!("the update did not approve PseudoLife's Codex hooks again: {cause}; {fix}"),
    )
}

/// What the update says about the answer when it has none: both ways to
/// say yes, and what yes means. Shown with a notice that hooks are refused.
pub const HOW_TO_SAY_YES: &str = "To let each PseudoLife update approve its Codex hooks again for the release it installs, say yes once: rerun the installer with --codex-hook-trust yes (install.ps1: -CodexHookTrust yes), or run pseudolife-mcp update --codex-hook-trust yes. Yes means later updates approve the hooks again for each release they install; --codex-hook-trust no turns that off.";

/// A private folder removed when dropped: the release clone.
pub struct Scratch(PathBuf);
impl Scratch {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Everything [`finish`] needs from before the pin.
pub struct Prepared {
    release: String,
    tag: String,
    /// `(key, declaration hash)` of each handler approved for the copy
    /// installed before the update.
    keys: Vec<(String, String)>,
    /// The release's `plugin/` folder, from our own clone.
    release_plugin: PathBuf,
    /// Kept so the clone is removed when this is dropped.
    _clone: Scratch,
}

impl Prepared {
    /// The release this run installs.
    pub fn release(&self) -> &str {
        &self.release
    }
}

#[cfg(test)]
impl Prepared {
    /// A run prepared for release `release` with nothing to approve, for
    /// tests of the code around [`prepare`] and [`finish`].
    pub(crate) fn stand_in(release: &str, scratch: &Path) -> Self {
        Self {
            release: release.to_owned(),
            tag: format!("v{release}"),
            keys: Vec::new(),
            release_plugin: scratch.join("release/plugin"),
            _clone: Scratch::new(scratch.join("release")),
        }
    }
}

/// What [`prepare`] decided.
pub enum Before {
    /// Nothing for [`finish`] to do; this is the report.
    Done(Value),
    Ready(Prepared),
}

/// Clones release tag `tag` of the git repository `source` into `dest`
/// (a folder that does not exist yet) with `plugin/` checked out, the way
/// Codex's own git would, bounded in time. The caller removes `dest`.
pub type Fetch<'a> = dyn Fn(&str, &str, &Path) -> Result<(), String> + Sync + 'a;

/// The hook state of the plugin's handlers in the user layer `user`, each
/// entry checked to be exactly a shape this code knows. `Err` names the
/// first entry that is not.
fn hook_state(user: &Value) -> Result<BTreeMap<String, Entry>, String> {
    let mut entries = BTreeMap::new();
    let Some(state) = user.get("hooks").and_then(|h| h.get("state")) else {
        return Ok(entries);
    };
    let state = state
        .as_object()
        .ok_or("Codex's hooks.state is not a table")?;
    for (key, value) in state {
        if !key.starts_with(&key_prefix()) {
            continue;
        }
        entries.insert(key.clone(), Entry::parse(key, value)?);
    }
    Ok(entries)
}

/// One `hooks.state` entry of ours.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    /// `enabled = false`: the user's choice, left exactly as it is.
    Disabled,
    /// Approved at `declaration` for the bundle hashing to `content`.
    Approved {
        declaration: String,
        content: String,
    },
}

impl Entry {
    fn parse(key: &str, value: &Value) -> Result<Self, String> {
        let unknown =
            || format!("Codex's hook state for {key} is in a shape this release does not know");
        let fields = value.as_object().ok_or_else(unknown)?;
        if fields.keys().any(|field| {
            !matches!(
                field.as_str(),
                "enabled" | "trusted_hash" | "trusted_content_hash"
            )
        }) {
            return Err(unknown());
        }
        let hash = |field: &str| -> Result<Option<String>, String> {
            match fields.get(field) {
                None => Ok(None),
                Some(value) => match value.as_str().filter(|s| is_hash(s)) {
                    Some(hash) => Ok(Some(hash.to_owned())),
                    None => Err(unknown()),
                },
            }
        };
        let declaration = hash("trusted_hash")?;
        let content = hash("trusted_content_hash")?;
        match fields.get("enabled") {
            Some(Value::Bool(false)) => return Ok(Entry::Disabled),
            None | Some(Value::Bool(true)) => {}
            Some(_) => return Err(unknown()),
        }
        match (declaration, content) {
            (Some(declaration), Some(content)) => Ok(Entry::Approved {
                declaration,
                content,
            }),
            // An approval written before Codex 0.164.0 (no content hash), or
            // an entry with no approval at all: not a shape that says the
            // handler was approved for a known copy.
            _ => Err(unknown()),
        }
    }
}

/// The report when the user's recorded answer is not yes (T1), so nothing
/// else runs and Codex need not start; `None` when it is yes.
pub fn gate(home: &Path) -> Option<Value> {
    match consent::read(home) {
        Recorded::Answer(consent::Consent::Yes) => None,
        Recorded::Answer(consent::Consent::No) => Some(report(
            OFF,
            "you chose not to let updates approve PseudoLife's Codex hooks (--codex-hook-trust no), so none were approved",
        )),
        Recorded::Absent => Some(report(NO_CONSENT, HOW_TO_SAY_YES)),
        Recorded::Unrecognised(why) => Some(report(
            NO_CONSENT,
            format!(
                "the recorded answer was not recognised ({why}), so it counts as no. {HOW_TO_SAY_YES}"
            ),
        )),
    }
}

/// A reason to ask before replacing this copy, never permission to write.
/// Preparation still checks the actual user layer and the complete set of
/// entries. A stale or disabled sibling does not cancel a working handler.
pub fn has_current_approval(home: &Path, keys: &[String]) -> bool {
    let Some(user) = std::fs::read_to_string(home.join("config.toml"))
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|config| serde_json::to_value(config).ok())
    else {
        return false;
    };
    if user["plugins"][PLUGIN]["enabled"] != true
        || user["features"]["hooks"] == false
        || user["features"]["plugins"] == false
        || ours(&user).is_err()
    {
        return false;
    }
    let Ok(bundle) = bundle_hash(&installed_root(home)) else {
        return false;
    };
    keys.iter().any(|key| {
        matches!(Entry::parse(key, &user["hooks"]["state"][key]),
            Ok(Entry::Approved { content, .. }) if content == bundle)
    })
}

/// Before the pin: every check that reads, the release clone, and the retry
/// entry. `user_agent` is what the app-server reported at `initialize`.
/// `settled`: the marketplace already follows the release's tag and Codex's
/// copy is that release, so the pin will not move it, and handlers approved
/// for that copy need nothing.
#[allow(clippy::too_many_arguments)]
pub async fn prepare(
    client: &mut impl Rpc,
    home: &Path,
    cwd: &Path,
    release: &str,
    user_agent: Option<&str>,
    scratch: &Path,
    fetch: &Fetch<'_>,
    settled: bool,
) -> Before {
    if let Some(done) = gate(home) {
        return Before::Done(done);
    }
    let Some(tag) = marketplace::release_ref(release) else {
        return Before::Done(refused(
            format!("{release} is not a release version"),
            APPROVE_ONCE,
        ));
    };
    match user_agent.and_then(super::codex_version) {
        Some(version) if version >= CODEX_FLOOR => {}
        Some((major, minor, patch)) => {
            return Before::Done(report(
                PREDATES,
                format!(
                    "Codex {major}.{minor}.{patch} does not tie hook approvals to the plugin's files (that came in 0.164.0), so nothing needed approving again"
                ),
            ));
        }
        None => {
            return Before::Done(refused(
                "this Codex did not report a version this release recognises",
                APPROVE_ONCE,
            ));
        }
    }
    let read = match client
        .rpc("config/read", json!({"includeLayers": true, "cwd": cwd}))
        .await
    {
        Ok(read) => read,
        Err(error) => {
            // Before the retry entry: a rerun would find nothing to carry.
            return Before::Done(refused(
                format!("Codex's configuration could not be read ({error})"),
                APPROVE_ONCE,
            ));
        }
    };
    let user = match user_config(&read, home) {
        Ok(user) => user,
        Err(error) => return Before::Done(refused(error, APPROVE_ONCE)),
    };
    let source = match ours(&user.config) {
        Ok(source) => source,
        Err(cause) => return Before::Done(refused(cause, APPROVE_ONCE)),
    };
    let entries = match hook_state(&user.config) {
        Ok(entries) => entries,
        Err(cause) => return Before::Done(refused(cause, APPROVE_ONCE)),
    };
    let old_bundle = match bundle_hash(&installed_root(home)) {
        Ok(hash) => hash,
        Err(error) => {
            return Before::Done(refused(
                format!("Codex's installed PseudoLife plugin copy could not be read ({error})"),
                APPROVE_ONCE,
            ));
        }
    };
    let approved_for = |bundle: &str| -> Vec<(String, String)> {
        entries
            .iter()
            .filter_map(|(key, entry)| match entry {
                Entry::Approved {
                    declaration,
                    content,
                } if content == bundle => Some((key.clone(), declaration.clone())),
                _ => None,
            })
            .collect()
    };
    // A run for this release that could not finish left the handlers it
    // found approved for the copy before it; they still count while their
    // stored approval is unchanged since. Approvals for the copy installed
    // now are then either already current for the release or for a copy
    // that came between (stale before, so not carried).
    // An entry with nothing still owed was finished since (an earlier run
    // whose write Codex saved without confirming) or overtaken by the user;
    // the approvals stored now then decide, as without an entry.
    let owed = consent::take_pending(home, release)
        .map(|pending| {
            let still: BTreeSet<(String, String)> =
                approved_for(&pending.old_bundle).into_iter().collect();
            let keys: Vec<_> = pending
                .keys
                .into_iter()
                .filter(|pair| still.contains(pair))
                .collect();
            (keys, pending.old_bundle)
        })
        .filter(|(keys, _)| !keys.is_empty());
    let (keys, recorded_bundle) = match owed {
        Some(owed) => owed,
        None => {
            let keys = approved_for(&old_bundle);
            if settled && !keys.is_empty() {
                consent::clear_pending(home);
                return Before::Done(report(
                    CURRENT,
                    format!("PseudoLife's Codex hook approvals already cover release {tag}"),
                ));
            }
            (keys, old_bundle)
        }
    };
    if keys.is_empty() {
        consent::clear_pending(home);
        let ours = entries.len();
        if ours > 0 && entries.values().all(|entry| *entry == Entry::Disabled) {
            return Before::Done(report(
                DISABLED,
                "every PseudoLife Codex hook handler is switched off, so none was approved again",
            ));
        }
        return Before::Done(report(
            NOTHING_APPROVED,
            format!(
                "no PseudoLife Codex hook was approved for the plugin copy installed before this update, so the update approved none again; {APPROVE_ONCE}, and later updates then carry the approval to each release"
            ),
        ));
    }
    // Written before the fetch: should the fetch fail and the pin still move
    // the copy, a rerun of this release can finish the approval from it.
    if let Err(cause) = consent::write_pending(
        home,
        &Pending {
            release: release.to_owned(),
            old_bundle: recorded_bundle,
            keys: keys.clone(),
        },
    ) {
        // No entry was written, so a rerun would find nothing to carry.
        return Before::Done(refused(cause, APPROVE_ONCE));
    }
    let clone = Scratch::new(scratch.join("release"));
    if let Err(cause) = fetch(&source, &tag, clone.path()) {
        return Before::Done(refused(
            format!(
                "release {tag} could not be fetched to check Codex's copy against it ({cause})"
            ),
            &format!("{} once the repository can be reached", rerun(release)),
        ));
    }
    let release_plugin = clone.path().join("plugin");
    if !release_plugin.is_dir() {
        return Before::Done(refused(
            format!("the clone of release {tag} has no plugin folder"),
            APPROVE_ONCE,
        ));
    }
    Before::Ready(Prepared {
        release: release.to_owned(),
        tag,
        keys,
        release_plugin,
        _clone: clone,
    })
}

/// The marketplace source in the user layer, when it is this repository's
/// git source (T4); `#2290`'s pin decides the ref.
fn ours(user: &Value) -> Result<String, String> {
    let table = user
        .get("marketplaces")
        .and_then(|m| m.get(marketplace::MARKETPLACE))
        .ok_or("Codex's PseudoLife marketplace is not set in your user configuration")?;
    if table
        .get("source_type")
        .is_some_and(|kind| kind.as_str() != Some("git"))
    {
        return Err("Codex's PseudoLife marketplace is a local folder, not a release".into());
    }
    match table.get("source").and_then(Value::as_str) {
        Some(source) if marketplace::is_ours(source) => Ok(SOURCE.to_owned()),
        _ => Err("Codex's PseudoLife marketplace names another source than this repository".into()),
    }
}

/// One listed hook of ours: the fields this code reads, each required and
/// of its type, with a two-part hash. Other fields are ignored; the exact
/// shape is checked on the `hooks.state` entries, which are what is written.
struct Listed {
    enabled: bool,
    trust: String,
    declaration: String,
    content: String,
    root: PathBuf,
}

fn listed(result: &Value) -> Result<BTreeMap<String, Listed>, String> {
    let unknown = "Codex's hook list is in a shape this release does not know";
    let entries = result["data"].as_array().ok_or(unknown)?;
    if entries.len() != 1
        || entries[0]["errors"]
            .as_array()
            .is_none_or(|e| !e.is_empty())
    {
        return Err("Codex could not load its hook configuration".into());
    }
    let mut own = BTreeMap::new();
    for hook in entries[0]["hooks"].as_array().ok_or(unknown)? {
        let key = hook["key"].as_str().ok_or(unknown)?;
        if !key.starts_with(&format!("{PLUGIN}:")) {
            continue;
        }
        let (Some(enabled), Some(trust), Some(current), Some(source), Some(plugin), Some(path)) = (
            hook["enabled"].as_bool(),
            hook["trustStatus"].as_str(),
            hook["currentHash"].as_str(),
            hook["source"].as_str(),
            hook["pluginId"].as_str(),
            hook["sourcePath"].as_str(),
        ) else {
            return Err(format!("{unknown} (handler {key})"));
        };
        let Some((declaration, Some(content))) = split_current_hash(current) else {
            return Err(format!(
                "Codex reported handler {key}'s hash in a form other than exactly two parts"
            ));
        };
        let path = Path::new(path);
        if source != "plugin"
            || plugin != PLUGIN
            || !key.starts_with(&key_prefix())
            || path.file_name().is_none_or(|n| n != "hooks.json")
        {
            return Err(format!("{unknown} (handler {key})"));
        }
        let root = path
            .parent()
            .and_then(Path::parent)
            .ok_or(unknown)?
            .to_owned();
        if own
            .insert(
                key.to_owned(),
                Listed {
                    enabled,
                    trust: trust.to_owned(),
                    declaration: declaration.to_owned(),
                    content: content.to_owned(),
                    root,
                },
            )
            .is_some()
        {
            return Err(format!("Codex listed handler {key} twice"));
        }
    }
    Ok(own)
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (
        crate::setup::codex::resolved_path(a),
        crate::setup::codex::resolved_path(b),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The quiet report when #2290's pin report `pinned` left the marketplace
/// as the user set it, or found none: nothing of ours to approve, now or on
/// a rerun, so the retry entry goes and the pin's own line says why. It
/// replaces any report [`prepare`] made before the pin, since a line about
/// what this or a later update approves is untrue while the marketplace is
/// not pinned. `None` for any other pin outcome.
pub fn unpinned(home: &Path, pinned: &Value) -> Option<Value> {
    matches!(
        pinned["state"].as_str(),
        Some(marketplace::LEFT | marketplace::ABSENT)
    )
    .then(|| {
        consent::clear_pending(home);
        report(
            NOT_PINNED,
            "the marketplace was not pinned to the release, so no hook was approved again",
        )
    })
}

/// After the pin and before any Codex starts for [`finish`]: the report
/// when #2290's pin report `pinned` leaves nothing for it to approve, so
/// no second Codex need start; `None` when the marketplace follows this
/// release's tag.
pub fn check_pin(home: &Path, prepared: &Prepared, pinned: &Value) -> Option<Value> {
    let tag = &prepared.tag;
    if let Some(quiet) = unpinned(home, pinned) {
        return Some(quiet);
    }
    let at_release = matches!(
        pinned["state"].as_str(),
        Some(marketplace::PINNED | marketplace::CURRENT)
    ) && pinned["ref"].as_str() == Some(tag.as_str());
    (!at_release).then(|| {
        refused(
            format!(
                "Codex's PseudoLife marketplace does not follow release {tag} after this update"
            ),
            &rerun(&prepared.release),
        )
    })
}

/// After the pin: verify the copy Codex now has and approve again the
/// handlers [`prepare`] found approved. `pinned` is #2290's pin report,
/// checked again here by [`check_pin`].
pub async fn finish(
    client: &mut impl Rpc,
    home: &Path,
    cwd: &Path,
    prepared: Prepared,
    pinned: &Value,
) -> Value {
    if let Some(done) = check_pin(home, &prepared, pinned) {
        return done;
    }
    let tag = &prepared.tag;
    let retry = rerun(&prepared.release);
    let hooks = match client.rpc("hooks/list", json!({"cwds": [cwd]})).await {
        Ok(result) => match listed(&result) {
            Ok(hooks) => hooks,
            Err(cause) => return refused(cause, APPROVE_ONCE),
        },
        Err(error) => {
            return refused(
                format!("Codex's hook list could not be read ({error})"),
                &retry,
            );
        }
    };
    let root = installed_root(home);
    let not_ours = |cause: String| {
        refused(
            format!("Codex's plugin copy is not the bundle this update installed ({cause})"),
            APPROVE_ONCE,
        )
    };
    if hooks.is_empty() {
        // Nothing is in /hooks to approve. Why is not known here (the
        // plugin off, removed or not loaded), so the line names no cause.
        // The retry entry stays for when the hooks are listed again.
        return refused(
            "Codex lists no PseudoLife hooks after this update",
            &format!(
                "there is nothing to approve now (the plugin may be off, removed or not loaded in Codex); once Codex lists its hooks again, {retry}"
            ),
        );
    }
    let contents: BTreeSet<&str> = hooks.values().map(|h| h.content.as_str()).collect();
    if contents.len() != 1 || hooks.values().any(|h| !same_path(&h.root, &root)) {
        return not_ours("Codex lists the hooks from more than one copy".into());
    }
    let reported = contents.into_iter().next().unwrap_or_default().to_owned();
    match installed_release(&root) {
        Some(version) if version == prepared.release => {}
        Some(version) => {
            return not_ours(format!(
                "its release.json names {version}, not {}",
                prepared.release
            ));
        }
        None => return not_ours("its release.json could not be read".into()),
    }
    if let Err(cause) = same_tree(&prepared.release_plugin, &root) {
        return not_ours(cause);
    }
    match bundle_hash(&root) {
        Ok(ours) if ours == reported => {}
        Ok(_) => return not_ours("its hash differs from the one Codex reports".into()),
        Err(error) => return not_ours(format!("it could not be hashed ({error})")),
    }
    let mut edits = Vec::new();
    let mut again = Vec::new();
    // Handlers approved before that this update does not approve again and
    // Codex does not already trust: they wait for the user.
    let mut waiting = 0;
    for (key, declaration) in &prepared.keys {
        let Some(hook) = hooks.get(key) else {
            // Not in this release under that key (renamed or removed).
            waiting += 1;
            continue;
        };
        if !hook.enabled {
            continue;
        }
        if hook.declaration != *declaration {
            // The release changed this handler's command: that is new
            // content the user has not approved, so it waits for them.
            waiting += 1;
            continue;
        }
        match hook.trust.as_str() {
            "trusted" => {}
            "modified" => {
                edits.push(Edit::new(
                    &["hooks", "state", key.as_str(), "trusted_hash"],
                    json!(declaration),
                ));
                edits.push(Edit::new(
                    &["hooks", "state", key.as_str(), "trusted_content_hash"],
                    json!(reported),
                ));
                again.push(key.clone());
            }
            _ => waiting += 1,
        }
    }
    let waiting_note = if waiting > 0 {
        format!(
            "; {waiting} handler(s) are new or changed in this release and wait for your approval in Codex (/hooks in the CLI, Settings > Hooks in the app)"
        )
    } else {
        String::new()
    };
    if edits.is_empty() {
        consent::clear_pending(home);
        if waiting > 0 {
            return report(
                NOTHING_APPROVED,
                format!(
                    "the update approved no PseudoLife Codex hook again for release {tag}{waiting_note}"
                ),
            );
        }
        return report(
            CURRENT,
            format!("PseudoLife's Codex hook approvals already cover release {tag}"),
        );
    }
    let fresh = match client
        .rpc("config/read", json!({"includeLayers": true, "cwd": cwd}))
        .await
    {
        Ok(fresh) => fresh,
        Err(error) => {
            return refused(
                format!("Codex's configuration could not be read ({error})"),
                &retry,
            );
        }
    };
    // The approvals the update found must still be the stored ones: a hook
    // state that moved since (another writer, the user in /hooks) is theirs.
    let still = user_config(&fresh, home)
        .ok()
        .and_then(|user| hook_state(&user.config).ok());
    if still.as_ref().is_none_or(|entries| {
        again.iter().any(|key| {
            !matches!(entries.get(key), Some(Entry::Approved { declaration, .. })
                if prepared.keys.iter().any(|(k, d)| k == key && d == declaration))
        })
    }) {
        return refused(
            "Codex's hook approvals changed while the update worked",
            &retry,
        );
    }
    // The user's answer, read again right before the write: a no recorded
    // while this update worked wins.
    if let Some(done) = gate(home) {
        consent::clear_pending(home);
        return done;
    }
    let written = match WritePlan::new(&fresh, home, edits) {
        Ok(plan) => plan.apply_reporting(client, cwd).await,
        Err(error) => Err((error, WriteLeft::Unchanged)),
    };
    let backup = match written {
        Ok(applied) => applied.backup,
        Err((error, WriteLeft::Unchanged)) => {
            return refused(
                format!("Codex's configuration was not changed ({error})"),
                &retry,
            );
        }
        Err((error, WriteLeft::Unknown { backup })) => {
            // A lost or timed-out answer: Codex may have saved the write.
            // The retry entry stays, and a rerun finds which happened.
            let backup = backup
                .map(|path| format!("; the earlier config.toml is at {}", path.display()))
                .unwrap_or_default();
            return report(
                REFUSED,
                format!(
                    "the update could not confirm whether Codex saved the approval of {} PseudoLife Codex hook handler(s) for release {tag} ({error}){backup}; check them in Codex (/hooks in the CLI, Settings > Hooks in the app), and if they are not approved, {retry}",
                    again.len()
                ),
            );
        }
    };
    // Codex itself must now call them approved.
    let confirmed = match client.rpc("hooks/list", json!({"cwds": [cwd]})).await {
        Ok(result) => listed(&result).map(|hooks| {
            again
                .iter()
                .all(|key| hooks.get(key).is_some_and(|h| h.trust == "trusted"))
        }),
        Err(error) => Err(error.to_string()),
    };
    if confirmed != Ok(true) {
        let backup = backup
            .map(|path| format!(" (the earlier config.toml is at {})", path.display()))
            .unwrap_or_default();
        let unconfirmed = match confirmed {
            Err(error) => format!("Codex's hook list could not be read to confirm it ({error})"),
            Ok(_) => "Codex does not report them approved".to_owned(),
        };
        return report(
            REFUSED,
            format!(
                "the update wrote the approval of {} PseudoLife Codex hook handler(s) for release {tag}{backup}, but {unconfirmed}; check them in Codex (/hooks in the CLI, Settings > Hooks in the app)",
                again.len()
            ),
        );
    }
    consent::clear_pending(home);
    let mut done = report(
        REAPPROVED,
        format!(
            "re-approved {} PseudoLife Codex hook handler(s) for release {tag}{waiting_note}",
            again.len()
        ),
    );
    done["count"] = json!(again.len());
    done["release"] = json!(prepared.release);
    if let Some(backup) = backup {
        done["backup"] = json!(backup);
    }
    done
}

/// The release a plugin copy's `release.json` names.
fn installed_release(root: &Path) -> Option<String> {
    let bytes = std::fs::read(root.join("release.json")).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value.get("version")?.as_str().map(str::to_owned)
}

/// Every entry under `root`, as path components relative to it, with
/// whether it is a folder. A link or any other kind of entry is an error.
fn walk(root: &Path) -> Result<BTreeMap<Vec<String>, bool>, String> {
    let mut found = BTreeMap::new();
    let mut pending = vec![(root.to_path_buf(), Vec::<String>::new())];
    while let Some((path, relative)) = pending.pop() {
        for entry in std::fs::read_dir(&path)
            .map_err(|e| format!("{} could not be read ({e})", path.display()))?
        {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().into_string().map_err(|_| {
                format!("{} has a name that is not Unicode", entry.path().display())
            })?;
            let mut child = relative.clone();
            child.push(name);
            let kind = std::fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
            if kind.is_dir() {
                found.insert(child.clone(), true);
                pending.push((entry.path(), child));
            } else if kind.is_file() {
                found.insert(child, false);
            } else {
                return Err(format!("{} is a link or a special file", child.join("/")));
            }
        }
    }
    Ok(found)
}

/// Whether the installed copy at `installed` is exactly the release's
/// `plugin/` folder at `release`, plus only the skills Codex generates
/// from the release's commands: regular files at exactly
/// `.codex-plugin/migrated-command-skills/source-command-<name>/SKILL.md`,
/// `<name>` a command (`commands/<name>.md`) of the release. Codex writes
/// that skill itself from the command; its content is not checked (the
/// accepted gap the pull request names).
pub fn same_tree(release: &Path, installed: &Path) -> Result<(), String> {
    let wanted = walk(release)?;
    let found = walk(installed)?;
    let commands: BTreeSet<String> = wanted
        .iter()
        .filter(|(path, folder)| !**folder && path.len() == 2 && path[0] == "commands")
        .filter_map(|(path, _)| path[1].strip_suffix(".md").map(str::to_owned))
        .collect();
    for (path, folder) in &wanted {
        match found.get(path) {
            None => return Err(format!("{} is missing", path.join("/"))),
            Some(kind) if kind != folder => {
                return Err(format!("{} is of another kind", path.join("/")));
            }
            Some(_) => {}
        }
        if !folder {
            let left = std::fs::read(release.join(path.join("/"))).map_err(|e| e.to_string())?;
            let right = std::fs::read(installed.join(path.join("/"))).map_err(|e| e.to_string())?;
            if left != right {
                return Err(format!("{} differs from the release", path.join("/")));
            }
        }
    }
    for (path, folder) in &found {
        if wanted.contains_key(path) {
            continue;
        }
        let allowed = match path
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice()
        {
            [".codex-plugin"] | [".codex-plugin", "migrated-command-skills"] => *folder,
            [".codex-plugin", "migrated-command-skills", skill] => {
                *folder && skill_command(skill).is_some_and(|name| commands.contains(name))
            }
            [
                ".codex-plugin",
                "migrated-command-skills",
                skill,
                "SKILL.md",
            ] => !*folder && skill_command(skill).is_some_and(|name| commands.contains(name)),
            _ => false,
        };
        if !allowed {
            return Err(format!("{} is not part of the release", path.join("/")));
        }
    }
    Ok(())
}

fn skill_command(folder: &str) -> Option<&str> {
    folder
        .strip_prefix("source-command-")
        .filter(|name| !name.is_empty())
}

#[cfg(test)]
#[path = "reapproval_tests.rs"]
mod tests;
