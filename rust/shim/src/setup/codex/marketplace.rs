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
//! marketplace and the installed copy (`marketplace/upgrade`), which must
//! then verify as the release ([`verify`]). A refresh that fails or does not
//! verify puts the previous ref back; Codex's next start then refreshes its
//! copy from that ref, since its install record no longer matches.
//!
//! The pin runs in its own app-server, started with plugins off
//! ([`overrides`]): an app-server with plugins on starts Codex's own
//! auto-upgrade, which on an unpinned host clones the default branch into
//! the same folders while the pin refreshes them. The installer's earlier
//! steps open and close app-servers of their own (plugins on) before the
//! pin, and nothing proves a git child of theirs has exited by then; a clone
//! they leave half-written is replaced by the pin's refresh, as in the first
//! measured round below, and anything else fails [`verify`] and is reported,
//! never claimed. Measured on Codex 0.175.0 (11 December 2026, the maintainer's Windows
//! host, an unpinned home with a stale recorded revision): with plugins on,
//! no round of three came out right (the refresh failed with "failed to move
//! previous marketplace root out of the way", or reported success with the
//! old copy in place, and the clone was left half-written after close); with
//! plugins off, three of three pinned and installed the release, unchanged
//! 25 s after close. Codex's own start afterwards sees the pinned ref and its
//! recorded revision agree and skips the clone. How the ref was written in
//! those rounds is not recorded (#2308), and the decision as merged could not
//! have written it: it left the marketplace on any Codex that fills in its
//! defaults, as 0.175.0 does (issue #2322; checked on a Linux dev box,
//! 12 December 2026). What the rounds measured is the refresh and its race.
use super::{Rpc, SetupError, UserConfig, dotted, files, user_config};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The marketplace's name, from `.claude-plugin/marketplace.json`.
pub const MARKETPLACE: &str = "pseudolife-mcp";
/// The plugin's folder in Codex's cache. The plugin manifest carries no
/// version, so Codex installs it as `local`.
const INSTALLED: &str = "plugins/cache/pseudolife-mcp/pseudolife-memory/local";
/// Codex's clone of the marketplace, and the install record Codex writes in
/// it when it activates a checkout (Codex 0.175.0: source, `ref_name`,
/// revision).
const CLONE: &str = ".tmp/marketplaces/pseudolife-mcp";
const RECORD: &str = ".codex-marketplace-install.json";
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

/// The keys Codex 0.175.0 gives a marketplace table (`MarketplaceConfig`
/// in codex-rs/config/src/types.rs, which denies unknown fields), apart
/// from `sparse_paths`, which [`leave_reason`] reads itself.
const KNOWN_KEYS: [&str; 6] = [
    "auto_update",
    "last_updated",
    "last_revision",
    "source_type",
    "source",
    "ref",
];

/// The keys Codex writes as its own bookkeeping, which a restore does not
/// count as a change by someone else.
const BOOKKEEPING: [&str; 2] = ["last_updated", "last_revision"];

/// Why the user's own marketplace `table` is theirs to keep, or `None` when
/// it is ours to pin: this repository as a git source (Codex's `marketplace
/// add` always writes `source_type = "git"` for one), with no sparse
/// checkout, no key Codex does not define, and no ref, a release tag or
/// `target`.
fn leave_reason(table: &Value, target: &str) -> Option<String> {
    match table.get("source_type").map(Value::as_str) {
        Some(Some("git")) => {}
        Some(Some("local")) => {
            return Some("it is a local folder you chose, so it is left as it is".into());
        }
        Some(_) => {
            return Some("its source_type is not git, so it is left as it is".into());
        }
        None => {
            return Some(
                "it names no source_type (Codex writes git for this repository), so it is left as it is"
                    .into(),
            );
        }
    }
    if let Some(key) = table.as_object().and_then(|keys| {
        keys.keys()
            .find(|key| key.as_str() != "sparse_paths" && !KNOWN_KEYS.contains(&key.as_str()))
    }) {
        return Some(format!(
            "it carries {key}, which the pin does not recognise, so it is left as it is"
        ));
    }
    match table.get("sparse_paths") {
        None | Some(Value::Null) => {}
        Some(Value::Array(paths)) if paths.is_empty() => {}
        Some(_) => {
            return Some("it uses a sparse checkout you set, so it is left as it is".into());
        }
    }
    if table.get("source").is_none_or(Value::is_null) {
        return Some("it names no source, so it is left as it is".into());
    }
    if !table
        .get("source")
        .and_then(Value::as_str)
        .is_some_and(is_ours)
    {
        return Some("it names another source than this repository, so it is left as it is".into());
    }
    match table.get("ref") {
        None | Some(Value::Null) => None,
        Some(Value::String(reference)) if reference == target || is_release_ref(reference) => None,
        Some(Value::String(reference)) if reference.trim().is_empty() => {
            Some("its ref is empty, so it is left as it is".into())
        }
        Some(Value::String(reference)) => Some(format!(
            "it follows {reference}, which you chose, so it is left as it is"
        )),
        Some(_) => Some("its ref is not text, so it is left as it is".into()),
    }
}

/// What the user chose in the marketplace `table` of their `config.toml`, or
/// `None` when it is one that the pin would move from release to release.
pub fn chosen(table: &toml::Value) -> Option<String> {
    let Ok(table) = serde_json::to_value(table) else {
        return Some("it could not be read".into());
    };
    // Any release is as good as another here.
    leave_reason(&table, "v0.0.0").map(|why| why.replace(", so it is left as it is", ""))
}

/// The configuration layer kinds the pin recognises: the ones a real Codex
/// reported to the pin's own app-server (`config/read` with `includeLayers`,
/// Codex 0.164.0 and 0.177.1 on Linux, 0.177.1 on Windows, 12 December 2026):
/// the `sessionFlags` layer of the pin's own `-c` overrides ([`overrides`]),
/// the user layer, the system layer, and a project's `.codex` folder, which
/// Codex reports, trusted or not, for each `.codex` between the pin's scratch
/// folder and the root of a git repository holding it (the temporary folder
/// inside a repository). Codex's protocol defines more (managed, MDM,
/// enterprise, packaged defaults); a layer of any kind not listed here leaves
/// the marketplace as it is.
const LAYER_KINDS: [&str; 4] = ["sessionFlags", "user", "system", "project"];

/// The marketplace keys the pin acts on that a user table may leave out.
/// Codex reports them as null in its effective table when no layer sets
/// them; a value that means anything else there came from somewhere the
/// user did not write.
const ACTED_ON: [&str; 2] = ["ref", "sparse_paths"];

/// Whether `value`, Codex's effective value of an [`ACTED_ON`] key the user
/// did not write, means the key is unset: null, or for `sparse_paths` no
/// paths, as [`leave_reason`] reads them.
fn unset(key: &str, value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Array(paths)) => key == "sparse_paths" && paths.is_empty(),
        Some(_) => false,
    }
}

/// Whether `layer` is the user layer [`user_config`] read: the user's own
/// `config.toml` at `file`, with no profile. Codex's protocol can name a
/// profile on a user layer, but none reaches the pin's app-server (Codex
/// 0.164.0 and 0.177.1 refuse `--profile` there and fail `config/read` on a
/// `profile` key); one that did would not be taken for the user's own.
fn is_users(layer: &Value, file: &Path) -> bool {
    layer["name"]["type"] == "user"
        && layer["name"]
            .get("profile")
            .is_none_or(|p| p.is_null() || p == "")
        && layer["name"]["file"]
            .as_str()
            .and_then(|path| super::resolved_path(Path::new(path)).ok())
            .is_some_and(|path| path == file)
}

/// The layer `layer`, as a refusal names it.
fn layer_name(layer: &Value) -> String {
    let name = &layer["name"];
    let text = |key: &str| name[key].as_str().unwrap_or("an unnamed file").to_owned();
    match name["type"].as_str() {
        Some("sessionFlags") => "a command-line override (-c) Codex was started with".into(),
        Some("project") => format!("the project configuration in {}", text("dotCodexFolder")),
        Some("system") => format!("the system configuration ({})", text("file")),
        Some("user") => match name["profile"].as_str().filter(|p| !p.is_empty()) {
            Some(profile) => format!("the Codex profile {profile} ({})", text("file")),
            None => format!("another user configuration ({})", text("file")),
        },
        _ => "another configuration layer".into(),
    }
}

/// Why a configuration layer other than the user's own keeps the pin away,
/// or `None` when none does: every such layer is of a kind the pin
/// recognises ([`LAYER_KINDS`]), readable, and sets no key of the
/// marketplace. A layer Codex lists but does not load (an untrusted
/// project's) counts too, since its file names the marketplace.
fn other_layer(read: &Value, file: &Path) -> Option<String> {
    let Some(layers) = read.get("layers").and_then(Value::as_array) else {
        return Some(
            "Codex did not report its configuration layers, so it is left as it is".into(),
        );
    };
    for layer in layers.iter().filter(|layer| !is_users(layer, file)) {
        let kind = layer["name"]["type"].as_str();
        if !kind.is_some_and(|kind| LAYER_KINDS.contains(&kind)) {
            return Some(format!(
                "Codex reports a configuration layer of a kind the pin does not recognise ({}), so it is left as it is",
                kind.unwrap_or("no kind")
            ));
        }
        // Every layer a real Codex lists carries its values, empty or not;
        // one without them cannot be shown to leave the marketplace alone.
        let sets = match layer.get("config") {
            Some(Value::Object(config)) => match config.get("marketplaces") {
                None | Some(Value::Null) => Some(false),
                Some(Value::Object(marketplaces)) => Some(marketplaces.contains_key(MARKETPLACE)),
                Some(_) => None,
            },
            _ => None,
        };
        match sets {
            Some(false) => {}
            Some(true) => {
                let loaded = if layer.get("disabledReason").is_none_or(Value::is_null) {
                    ""
                } else {
                    ", which Codex does not load at the moment"
                };
                // Every layer but the user's own is outside its config.toml;
                // a Codex profile has a file of its own (`<name>.config.toml`).
                return Some(format!(
                    "it is set in {}{loaded}, outside your user configuration (config.toml), so it is left as it is",
                    layer_name(layer)
                ));
            }
            None => {
                return Some(format!(
                    "{} could not be read, so it is left as it is",
                    layer_name(layer)
                ));
            }
        }
    }
    None
}

/// The PseudoLife marketplace table in `config` (a configuration's values),
/// or `Err` when its `marketplaces` is not a table.
fn marketplace_table(config: &Value) -> Result<Option<&Value>, ()> {
    match config.get("marketplaces") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(marketplaces)) => Ok(marketplaces.get(MARKETPLACE)),
        Some(_) => Err(()),
    }
}

/// The decision for `read` (Codex's `config/read` answer with its layers)
/// and `user` (the user layer in it), pinning to `target`.
///
/// The marketplace is the user's own to pin only when no other layer sets
/// any key of it ([`other_layer`]) and Codex reads each key the user wrote
/// as written. Codex fills keys the user did not write with its defaults
/// (0.164.0: `last_updated`, `last_revision`, `ref` and `sparse_paths` as
/// null; 0.177.1 adds `auto_update = false`), and with no other layer
/// setting the table those are Codex's own; a key the pin acts on
/// ([`ACTED_ON`]) must still read as unset. What the user wrote is judged
/// by [`leave_reason`], so a default a later Codex adds cannot stop the pin.
pub fn decide(read: &Value, user: &UserConfig, target: &str) -> Decision {
    let unreadable =
        |what: &str| Decision::Leave(format!("{what} could not be read, so it is left as it is"));
    let Ok(effective) = marketplace_table(&read["config"]) else {
        return unreadable("Codex's marketplaces");
    };
    let Ok(own) = marketplace_table(&user.config) else {
        return unreadable("the marketplaces in your config.toml");
    };
    if effective.is_none() && own.is_none() {
        return Decision::Absent;
    }
    if let Some(reason) = other_layer(read, &user.path) {
        return Decision::Leave(reason);
    }
    let (Some(effective), Some(own)) = (effective, own) else {
        return Decision::Leave(if own.is_none() {
            "Codex reports it, but no configuration layer sets it, so it is left as it is".into()
        } else {
            "Codex does not report the one in your config.toml, so it is left as it is".into()
        });
    };
    let (Some(effective), Some(own)) = (effective.as_object(), own.as_object()) else {
        return unreadable("its table");
    };
    if let Some(key) = own
        .iter()
        .find(|(key, value)| effective.get(key.as_str()) != Some(*value))
        .map(|(key, _)| key)
    {
        return Decision::Leave(format!(
            "Codex reads its {key} differently from your config.toml, so it is left as it is"
        ));
    }
    if let Some(key) = ACTED_ON
        .iter()
        .find(|key| !own.contains_key(**key) && !unset(key, effective.get(**key)))
    {
        return Decision::Leave(format!(
            "Codex reads a {key} that your config.toml does not set, so it is left as it is"
        ));
    }
    let own = Value::Object(own.clone());
    if let Some(reason) = leave_reason(&own, target) {
        return Decision::Leave(reason);
    }
    match own.get("ref").and_then(Value::as_str) {
        Some(reference) if reference == target => Decision::Current,
        reference => Decision::Pin {
            from: reference.map(str::to_owned),
            to: target.into(),
        },
    }
}

/// The report for state `state`, as [`pin`] returns it.
pub fn report(state: &str, detail: impl Into<String>) -> Value {
    json!({"state": state, "detail": detail.into()})
}

fn not_release(version: &str) -> Value {
    report(
        LEFT,
        format!("{version} is not a release version, so the Codex marketplace is left as it is"),
    )
}

fn left(target: &str, reason: &str) -> Value {
    report(
        LEFT,
        format!("Codex's PseudoLife marketplace was not pinned to {target}: {reason}"),
    )
}

fn current(target: &str) -> Value {
    json!({"state": CURRENT, "ref": target, "detail": format!("Codex's PseudoLife marketplace follows release {target}")})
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

/// The user's own PseudoLife marketplace table, or `None`.
fn user_table(home: &Path) -> Option<Value> {
    let config = user_file(home)?;
    serde_json::to_value(config.get("marketplaces")?.get(MARKETPLACE)?).ok()
}

/// The release tag the PseudoLife marketplace in `home` follows, when the
/// update's pin set it or would move it: `None` for a marketplace that is
/// not ours to pin ([`leave_reason`]) and for one on the default branch.
/// Read from the user's `config.toml` alone; no Codex starts.
pub fn pinned_release(home: &Path) -> Option<String> {
    let table = user_table(home)?;
    let reference = table.get("ref")?.as_str()?;
    (is_release_ref(reference) && leave_reason(&table, reference).is_none())
        .then(|| reference.to_owned())
}

/// The pin's outcome when the user's `config.toml` and Codex's files decide
/// it, so Codex need not start: the marketplace is not ours to pin
/// ([`LEFT`], whatever other layers say, since the pin writes only the user
/// layer), or it follows `version`'s tag and Codex's copy verifies as that
/// release ([`CURRENT`]). `None` when Codex must decide.
pub fn settled(home: &Path, version: &str) -> Option<Value> {
    let Some(target) = release_ref(version) else {
        return Some(not_release(version));
    };
    let table = user_table(home)?;
    if let Some(reason) = leave_reason(&table, &target) {
        return Some(left(&target, &reason));
    }
    (table.get("ref").and_then(Value::as_str) == Some(target.as_str())
        && verify(home, &target, version).is_ok())
    .then(|| current(&target))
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

/// Every file under `root`, relative to it.
fn tree(root: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in std::fs::read_dir(root.join(&relative))? {
            let entry = entry?;
            let path = relative.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    Ok(files)
}

/// Whether Codex's installed copy is release `version` from tag `target`:
/// Codex's install record names that tag for this repository, the installed
/// copy holds exactly the clone's plugin folder byte for byte plus the
/// `.codex-plugin` folder Codex adds (layout read from a Codex 0.175.0 home,
/// 11 December 2026), and the copy's `release.json` says `version`. A copy of the default branch carries the last release's
/// version until the next cut, so the version alone cannot tell them apart.
fn verify(home: &Path, target: &str, version: &str) -> Result<(), String> {
    let clone = home.join(CLONE);
    let record: Value = std::fs::read(clone.join(RECORD))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or("Codex's marketplace clone has no readable install record")?;
    if record["ref_name"].as_str() != Some(target)
        || !record["source"].as_str().is_some_and(is_ours)
    {
        return Err(format!(
            "Codex's marketplace clone is not release {target} (its install record names {})",
            record["ref_name"].as_str().unwrap_or("the default branch")
        ));
    }
    let plugin = clone.join("plugin");
    let installed = home.join(INSTALLED);
    let files = tree(&plugin)
        .map_err(|error| format!("Codex's marketplace clone could not be read ({error})"))?;
    if files.is_empty() {
        return Err("Codex's marketplace clone has no plugin files".into());
    }
    for relative in &files {
        let expected = std::fs::read(plugin.join(relative))
            .map_err(|error| format!("Codex's marketplace clone could not be read ({error})"))?;
        if std::fs::read(installed.join(relative)).ok().as_deref() != Some(expected.as_slice()) {
            return Err(format!(
                "Codex's plugin copy is not release {target} ({} was not replaced; a file Codex had open may have kept it)",
                relative.display()
            ));
        }
    }
    let extra = tree(&installed)
        .map_err(|error| format!("Codex's plugin copy could not be read ({error})"))?
        .into_iter()
        .find(|relative| !files.contains(relative) && !relative.starts_with(".codex-plugin"));
    if let Some(relative) = extra {
        return Err(format!(
            "Codex's plugin copy is not release {target} (it still holds {}, which the release does not)",
            relative.display()
        ));
    }
    match installed_version(home) {
        Some(found) if found == version => Ok(()),
        Some(found) => Err(format!(
            "Codex's plugin copy says release {found}, not {version}"
        )),
        None => Err("Codex's plugin copy has no readable release.json".into()),
    }
}

/// A private backup of `path` holding `bytes`: an earlier backup beside it
/// with exactly these bytes when there is one, otherwise a new one. A pin
/// that fails and is put back leaves config.toml as it was, so a pin that
/// keeps failing on every update would otherwise add an identical backup
/// each time; nothing is ever deleted here.
fn backup_once(path: &Path, bytes: &[u8]) -> Result<PathBuf, SetupError> {
    let prefix = path
        .file_name()
        .map(|name| format!("{}.bak-pseudolife-", name.to_string_lossy()));
    let earlier = prefix.zip(path.parent()).and_then(|(prefix, parent)| {
        std::fs::read_dir(parent).ok()?.flatten().find_map(|entry| {
            let candidate = entry.path();
            let named = entry.file_name().to_string_lossy().starts_with(&prefix);
            let regular = std::fs::symlink_metadata(&candidate)
                .is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64);
            (named && regular && std::fs::read(&candidate).ok().as_deref() == Some(bytes))
                .then_some(candidate)
        })
    });
    match earlier {
        Some(earlier) => Ok(earlier),
        None => files::backup(path, bytes),
    }
}

/// Codex refreshes the marketplace and its installed plugin copy; the copy
/// must then verify as release `version` from tag `target` ([`verify`]).
async fn refresh(
    client: &mut impl Rpc,
    home: &Path,
    target: &str,
    version: &str,
) -> Result<(), String> {
    let response = client
        .rpc_within(
            "marketplace/upgrade",
            json!({"marketplaceName": MARKETPLACE}),
            REFRESH_TIMEOUT,
        )
        .await
        .map_err(|error| format!("Codex could not refresh the marketplace ({error})"))?;
    if let Some(error) = response
        .get("errors")
        .and_then(Value::as_array)
        .and_then(|errors| errors.first())
    {
        let message: String = error["message"]
            .as_str()
            .unwrap_or("no message")
            .chars()
            .take(300)
            .collect();
        return Err(format!(
            "Codex could not refresh the marketplace ({message})"
        ));
    }
    verify(home, target, version)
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

/// What the user configuration says after a write that returned an error.
enum AfterError {
    /// The ref is the target: the write landed and only its reply was lost.
    Landed,
    /// Codex refused the write, so the old configuration stands; `changed`
    /// when someone else wrote it since it was read.
    Kept { changed: bool },
    /// It could not be read again.
    Unknown(String),
}

async fn after_error(
    client: &mut impl Rpc,
    home: &Path,
    cwd: &Path,
    target: &str,
    read_version: &str,
    rejected: bool,
) -> AfterError {
    let read = match client
        .rpc("config/read", json!({"includeLayers": true, "cwd": cwd}))
        .await
    {
        Ok(read) => read,
        Err(error) => return AfterError::Unknown(error.to_string()),
    };
    match user_config(&read, home) {
        Ok(user) if user.config["marketplaces"][MARKETPLACE]["ref"].as_str() == Some(target) => {
            AfterError::Landed
        }
        // Without Codex's refusal the write may still land after this read,
        // so an unchanged read proves nothing.
        Ok(_) if !rejected => {
            AfterError::Unknown("Codex did not answer the write, so it may still land".into())
        }
        Ok(user) => AfterError::Kept {
            changed: user.version != read_version,
        },
        Err(error) => AfterError::Unknown(error.to_string()),
    }
}

/// Put `before` (the user's marketplace table before the pin) back if the
/// table is still exactly what the pin made of it (`before` with ref
/// `target`, apart from Codex's own [`BOOKKEEPING`]); says what happened.
async fn restore(
    client: &mut impl Rpc,
    home: &Path,
    cwd: &Path,
    before: &Value,
    target: &str,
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
    let without_bookkeeping = |table: &Value| {
        let mut table = table.clone();
        if let Some(keys) = table.as_object_mut() {
            for key in BOOKKEEPING {
                keys.remove(key);
            }
        }
        table
    };
    let mut pinned = without_bookkeeping(before);
    pinned["ref"] = json!(target);
    if without_bookkeeping(&user.config["marketplaces"][MARKETPLACE]) != pinned {
        return "the marketplace was changed by someone else meanwhile, so it was left as it is";
    }
    let previous = before.get("ref").and_then(Value::as_str);
    let written = write_ref(client, &user.path, &user.version, previous)
        .await
        .is_ok();
    // Whether or not Codex acknowledged it, only the table read back and
    // equal to the one from before the pin is put back: a lost reply may
    // hide a write that landed, and someone may change the table meanwhile.
    let after = match client
        .rpc("config/read", json!({"includeLayers": true, "cwd": cwd}))
        .await
    {
        Ok(read) => user_config(&read, home)
            .ok()
            .map(|user| without_bookkeeping(&user.config["marketplaces"][MARKETPLACE])),
        Err(_) => None,
    };
    match after {
        Some(table) if table == without_bookkeeping(before) => "the previous ref was put back",
        Some(_) if written => {
            "the previous ref was written back, but the marketplace now differs from before the pin (it was changed meanwhile), so check it; a private backup of config.toml is beside it"
        }
        None if written => {
            "the previous ref was written back, but Codex's configuration could not be read again to confirm it; a private backup of config.toml is beside it"
        }
        _ => "the previous ref could not be put back; a private backup of config.toml is beside it",
    }
}

/// Pin the PseudoLife marketplace in the Codex home `home` to release
/// `version` and refresh Codex's copy: `{"state", "detail", "ref"?}`.
/// `state` is one of [`PINNED`], [`CURRENT`], [`LEFT`], [`ABSENT`],
/// [`FAILED`]. A failure never leaves a half-done pin: the previous ref is
/// put back. `retry` names the caller's rerun ("rerun pseudolife-mcp update --clients-only"). Callers
/// report the outcome and carry on.
pub async fn pin(
    client: &mut impl Rpc,
    home: &Path,
    cwd: &Path,
    version: &str,
    retry: &str,
) -> Value {
    let Some(target) = release_ref(version) else {
        return not_release(version);
    };
    let read = match client
        .rpc("config/read", json!({"includeLayers": true, "cwd": cwd}))
        .await
    {
        Ok(read) => read,
        Err(error) => {
            return report(
                FAILED,
                format!(
                    "Codex's configuration could not be read ({error}); nothing changed; {retry} to retry"
                ),
            );
        }
    };
    let user = match user_config(&read, home) {
        Ok(user) => user,
        Err(error) => return report(FAILED, format!("{error}")),
    };
    let (from, to) = match decide(&read, &user, &target) {
        Decision::Absent => {
            return report(ABSENT, "no PseudoLife marketplace is configured in Codex");
        }
        Decision::Leave(reason) => return left(&target, &reason),
        Decision::Current => {
            return match refresh(client, home, &target, version).await {
                Ok(()) => current(&target),
                Err(cause) => report(
                    FAILED,
                    format!(
                        "Codex's PseudoLife marketplace follows {target}, but {cause}; with Codex closed, reinstall the plugin (codex plugin add pseudolife-memory@pseudolife-mcp), then {retry}"
                    ),
                ),
            };
        }
        Decision::Pin { from, to } => (from, to),
    };
    let before = user.config["marketplaces"][MARKETPLACE].clone();
    let backup = match files::read_config(&user.path) {
        Ok(Some(bytes)) => backup_once(&user.path, &bytes).map(Some),
        Ok(None) => Ok(None),
        Err(error) => Err(error),
    };
    if let Err(error) = backup {
        return report(
            FAILED,
            format!(
                "config.toml could not be backed up ({error}); nothing changed; {retry} to retry"
            ),
        );
    }
    if let Err(error) = write_ref(client, &user.path, &user.version, Some(&to)).await {
        match after_error(
            client,
            home,
            cwd,
            &to,
            &user.version,
            error.definite_rejection,
        )
        .await
        {
            AfterError::Landed => {}
            AfterError::Kept { changed: true } => {
                return report(
                    FAILED,
                    format!(
                        "Codex's config.toml changed while the marketplace was being pinned, so the ref change was refused; nothing changed; {retry} to retry"
                    ),
                );
            }
            AfterError::Kept { changed: false } => {
                return report(
                    FAILED,
                    format!(
                        "Codex refused the ref change ({error}); nothing changed; {retry} to retry"
                    ),
                );
            }
            AfterError::Unknown(cause) => {
                return report(
                    FAILED,
                    format!(
                        "the ref change could not be confirmed ({error}; reading the configuration again: {cause}); check ref under [marketplaces.{MARKETPLACE}] in Codex's config.toml, where a private backup sits beside it, then {retry}"
                    ),
                );
            }
        }
    }
    let was = from
        .as_deref()
        .map_or("the repository's default branch".to_owned(), |r| {
            format!("release {r}")
        });
    match refresh(client, home, &to, version).await {
        Ok(()) => json!({"state": PINNED, "ref": to, "detail": format!(
            "Codex's PseudoLife marketplace now follows release {to} (it followed {was}), so its plugin copy changes only at a release; to follow a branch instead, set ref to that branch under [marketplaces.{MARKETPLACE}] in Codex's config.toml and it is kept"
        )}),
        Err(cause) => {
            let restored = restore(client, home, cwd, &before, &to).await;
            report(
                FAILED,
                format!(
                    "Codex's PseudoLife marketplace was not moved to {to}: {cause}; {restored}; {retry} to retry"
                ),
            )
        }
    }
}

/// Codex's files as its refresh leaves them, for tests elsewhere in the
/// shim: the clone at `reference` (its install record and plugin folder)
/// and the installed copy of it, both saying release `version`.
#[cfg(test)]
pub(crate) fn fake_install(home: &Path, reference: Option<&str>, version: &str) {
    let clone = home.join(CLONE);
    let plugin = clone.join("plugin");
    let installed = home.join(INSTALLED);
    std::fs::create_dir_all(installed.join("hooks")).unwrap();
    std::fs::write(
        installed.join("release.json"),
        json!({"version": version}).to_string(),
    )
    .unwrap();
    std::fs::write(
        installed.join("hooks/session-start.sh"),
        format!("# {}\n", reference.unwrap_or("default branch")),
    )
    .unwrap();
    std::fs::create_dir_all(installed.join(".codex-plugin")).unwrap();
    std::fs::write(installed.join(".codex-plugin/plugin.json"), b"{}").unwrap();
    // As in a real home, the clone's plugin folder is the installed copy
    // without the folder Codex adds.
    let _ = std::fs::remove_dir_all(&plugin);
    for relative in tree(&installed).unwrap() {
        if relative.starts_with(".codex-plugin") {
            continue;
        }
        let to = plugin.join(&relative);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(installed.join(&relative), to).unwrap();
    }
    std::fs::write(
        clone.join(RECORD),
        json!({"source_type": "git", "source": "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git",
               "ref_name": reference, "sparse_paths": [], "revision": "0".repeat(40)})
        .to_string(),
    )
    .unwrap();
}

/// A real Codex's `config/read`, for this pin's stand-in app-servers.
#[cfg(test)]
#[path = "real_codex.rs"]
pub(crate) mod real_codex;

#[cfg(test)]
#[path = "marketplace_tests.rs"]
mod tests;
