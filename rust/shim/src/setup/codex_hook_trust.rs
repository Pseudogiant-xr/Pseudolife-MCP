//! How Codex decides that an approved plugin hook may still run, for the
//! callers that cannot ask Codex itself (the update's file verdict, the
//! shim's start-up notice) and for the installer's own approval.
//!
//! Since Codex 0.164.0 a plugin hook's approval has two parts in
//! `hooks.state.<key>`: `trusted_hash` for the handler's declaration and
//! `trusted_content_hash` for the whole installed plugin bundle (every file
//! under the plugin root, not only `hooks/hooks.json`). Before each run
//! Codex hashes the bundle again and refuses the hook when the hash differs
//! ("plugin contents changed; hook approval required"); its `hooks/list`
//! reports such a handler as `modified` and its `currentHash` as
//! `sha256:<declaration>/sha256:<bundle>`. An approval written before that
//! release has no content hash: Codex then pins the bundle it first sees in
//! `<codex home>/.hook-trust/<id>` and compares against that baseline.
//!
//! [`bundle_hash`] reproduces Codex's bundle fingerprint (codex-rs
//! `hooks/src/engine/plugin_fingerprint.rs`, checked against Codex 0.175.0's
//! own `hooks/list` on 11 December 2026). If a later Codex changes the
//! fingerprint, every content hash it writes stops matching this one: the
//! file verdict then reports the hooks as awaiting approval (which `doctor`
//! corrects from Codex's own answer whenever Codex can be asked), and the
//! shim's notice fires while the hooks may in fact run. The vectors in the
//! tests below are the guard that pins the format.
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Codex's fingerprint of a plugin bundle, as `sha256:<hex>`.
///
/// The walk is depth first in file-name order. Each entry contributes its
/// path relative to `root` (with the platform's separators, so the same
/// bundle hashes differently on Windows and POSIX, as it does in Codex) as
/// an 8-byte little-endian length and the bytes, then `directory`, or
/// `file`, the 8-byte length and the contents. Python bytecode, `.venv`,
/// `__pycache__` and `*.egg-info` are skipped; a symlink or any other entry
/// type is an error, as it is for Codex.
pub fn bundle_hash(root: &Path) -> io::Result<String> {
    if !std::fs::symlink_metadata(root)?.is_dir() {
        return Err(io::Error::other("plugin root is not a directory"));
    }
    let mut hash = Sha256::new();
    hash.update(b"codex-plugin-bundle-v1");
    let mut pending = vec![root.to_path_buf()];
    let mut buffer = [0_u8; 64 * 1024];
    while let Some(path) = pending.pop() {
        let relative = path.strip_prefix(root).map_err(io::Error::other)?;
        if relative
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|name| {
                matches!(name, "__pycache__" | ".venv")
                    || name.ends_with(".pyc")
                    || name.ends_with(".egg-info")
            })
        {
            continue;
        }
        let name = relative.as_os_str().as_encoded_bytes();
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            hash.update(b"directory");
            let mut entries = std::fs::read_dir(&path)?.collect::<io::Result<Vec<_>>>()?;
            entries.sort_by_key(std::fs::DirEntry::file_name);
            pending.extend(entries.iter().rev().map(std::fs::DirEntry::path));
        } else if metadata.is_file() {
            hash.update(b"file");
            let length = metadata.len();
            hash.update(length.to_le_bytes());
            let mut file = std::fs::File::open(&path)?.take(length.saturating_add(1));
            let mut read = 0_u64;
            loop {
                let count = file.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                read += count as u64;
                hash.update(&buffer[..count]);
            }
            if read != length {
                return Err(io::Error::other("plugin file changed while fingerprinting"));
            }
        } else {
            return Err(io::Error::other("unsupported plugin entry type"));
        }
    }
    Ok(format!("sha256:{:x}", hash.finalize()))
}

/// The user `config.toml` path as Codex names it, which keys the legacy
/// baseline: Codex canonicalizes `CODEX_HOME` when it is set (on Windows a
/// `\\?\` path) and uses the home directory's `.codex` as it is otherwise
/// (codex-rs `utils/home-dir`, Codex 0.175.0).
pub fn trust_config_file(home: &Path) -> PathBuf {
    trust_config_file_with(home, std::env::var_os("CODEX_HOME").as_deref())
}

fn trust_config_file_with(home: &Path, codex_home: Option<&std::ffi::OsStr>) -> PathBuf {
    if let Some(set) = codex_home.filter(|value| !value.is_empty())
        && let (Ok(set), Ok(canonical)) = (Path::new(set).canonicalize(), home.canonicalize())
        && set == canonical
    {
        return canonical.join("config.toml");
    }
    home.join("config.toml")
}

/// Where Codex keeps the bundle baseline for a pre-0.164 approval of
/// `plugin_id`'s hooks, given the user `config.toml` it read.
pub fn legacy_baseline(config_file: &Path, plugin_id: &str) -> Option<PathBuf> {
    let mut identity = Sha256::new();
    for part in [
        config_file.as_os_str().as_encoded_bytes(),
        plugin_id.as_bytes(),
    ] {
        identity.update((part.len() as u64).to_le_bytes());
        identity.update(part);
    }
    Some(
        config_file
            .parent()?
            .join(".hook-trust")
            .join(format!("{:x}", identity.finalize())),
    )
}

/// `sha256:` and 64 lower-case hex digits: the only hash form recognised.
pub fn is_hash(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// A `hooks/list` `currentHash`, split into the declaration hash and, for a
/// plugin hook on Codex 0.164.0 or later, the bundle hash. `None` for any
/// other form.
pub fn split_current_hash(current: &str) -> Option<(&str, Option<&str>)> {
    match current.split_once('/') {
        None => is_hash(current).then_some((current, None)),
        Some((declaration, content)) => {
            (is_hash(declaration) && is_hash(content)).then_some((declaration, Some(content)))
        }
    }
}

/// What the stored approvals of a plugin's handlers say about the bundle
/// installed now.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Assessment {
    /// Handlers approved for a bundle other than the installed one: Codex
    /// refuses each of them before it runs.
    pub stale: Vec<String>,
    /// Handlers with no approval at all (and not disabled).
    pub unapproved: usize,
    /// Something was not recognised (a hash form, an unreadable baseline,
    /// a bundle that could not be fingerprinted): no verdict on content.
    pub unknown: bool,
}

/// The hook events of handler keys (`<plugin>:<source>:<event>:<group>:<handler>`,
/// the event in Codex's snake case), as `hooks.json` names them, sorted and
/// without repeats: `session_start` reads `SessionStart`.
pub fn events(keys: &[String]) -> Vec<String> {
    let mut events: Vec<String> = keys
        .iter()
        .filter_map(|key| key.rsplitn(4, ':').nth(2))
        .map(|snake| {
            snake
                .split('_')
                .map(|word| {
                    let mut chars = word.chars();
                    chars
                        .next()
                        .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();
    events.sort();
    events.dedup();
    events
}

/// Judges `keys` (the plugin's handler keys) against `hooks.state` in the
/// parsed user `config` at `config_file`, for the bundle at `plugin_root`
/// (`None`: count approvals only, no verdict on content). A disabled
/// handler is the user's choice and is left out.
pub fn assess(
    config: &toml::Value,
    config_file: &Path,
    plugin_id: &str,
    plugin_root: Option<&Path>,
    keys: &[String],
) -> Assessment {
    let mut assessment = Assessment::default();
    let state = config.get("hooks").and_then(|v| v.get("state"));
    let mut bundle: Option<Option<String>> = None;
    let mut baseline: Option<Option<Option<String>>> = None;
    for key in keys {
        let Some(entry) = state.and_then(|s| s.get(key)) else {
            assessment.unapproved += 1;
            continue;
        };
        if entry.get("enabled").and_then(toml::Value::as_bool) == Some(false) {
            continue;
        }
        let Some(trusted) = entry
            .get("trusted_hash")
            .and_then(toml::Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            assessment.unapproved += 1;
            continue;
        };
        let Some(plugin_root) = plugin_root else {
            continue;
        };
        if !is_hash(trusted) {
            assessment.unknown = true;
            continue;
        }
        let expected = match entry.get("trusted_content_hash") {
            Some(value) => match value.as_str().filter(|s| is_hash(s)) {
                Some(hash) => hash.to_owned(),
                None => {
                    assessment.unknown = true;
                    continue;
                }
            },
            None => {
                // A pre-0.164 approval: Codex compares with the baseline it
                // pinned, and pins the installed bundle when there is none.
                let pinned = baseline.get_or_insert_with(|| {
                    let path = legacy_baseline(config_file, plugin_id)?;
                    match std::fs::read_to_string(path) {
                        Ok(text) => Some(Some(text)),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(None),
                        Err(_) => None,
                    }
                });
                match pinned {
                    None => {
                        assessment.unknown = true;
                        continue;
                    }
                    Some(None) => continue,
                    Some(Some(text)) if is_hash(text) => text.clone(),
                    Some(Some(_)) => {
                        assessment.unknown = true;
                        continue;
                    }
                }
            }
        };
        match bundle.get_or_insert_with(|| bundle_hash(plugin_root).ok()) {
            Some(current) if *current == expected => {}
            Some(_) => assessment.stale.push(key.clone()),
            None => assessment.unknown = true,
        }
    }
    assessment
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLUGIN: &str = "pseudolife-memory@pseudolife-mcp";

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "pseudolife-hook-trust-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The two-file plugin Codex 0.175.0 fingerprinted for the vector below.
    fn vector_bundle(root: &Path) {
        std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(root.join("hooks")).unwrap();
        std::fs::write(
            root.join(".claude-plugin/plugin.json"),
            br#"{"name":"vec-plugin"}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("hooks/hooks.json"),
            br#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo vec"}]}]}}"#,
        )
        .unwrap();
    }

    #[test]
    fn the_bundle_hash_is_codexs_own() {
        let temp = Temp::new("vector");
        vector_bundle(&temp.0);
        // Windows: the content half of the currentHash Codex 0.175.0's
        // hooks/list reported for this bundle (11 December 2026). POSIX: the
        // same walk with `/` separators, which is all that differs there.
        let expected = if cfg!(windows) {
            "sha256:63bc59ac74c04b9640879d9fd6d948b1a965d6d3a1f7414c5c2aa2faff6f249d"
        } else {
            "sha256:591cbcd9a09ec3d38c9c4dde1bb30951ef7d374bfece19b07551303d95f8284b"
        };
        assert_eq!(bundle_hash(&temp.0).unwrap(), expected);
        // Any byte anywhere in the bundle moves it, not only hooks.json.
        std::fs::write(temp.0.join("README.md"), b"x").unwrap();
        assert_ne!(bundle_hash(&temp.0).unwrap(), expected);
        // Python caches do not.
        std::fs::remove_file(temp.0.join("README.md")).unwrap();
        std::fs::create_dir_all(temp.0.join("__pycache__")).unwrap();
        std::fs::write(temp.0.join("__pycache__/x.pyc"), b"x").unwrap();
        assert_eq!(bundle_hash(&temp.0).unwrap(), expected);
        assert!(bundle_hash(&temp.0.join("missing")).is_err());
    }

    #[test]
    fn the_bundle_walk_is_depth_first_in_byte_order() {
        // Upper case sorts first, and a directory's files come straight
        // after it: `hooks/hooks.json` before `hooks-extra` and `hooks.txt`,
        // where a sort on whole paths would put it last. Expected values
        // from an independent Python port of the same walk.
        let temp = Temp::new("order");
        std::fs::create_dir_all(temp.0.join("hooks")).unwrap();
        std::fs::create_dir_all(temp.0.join("hooks-extra")).unwrap();
        for (name, body) in [
            ("README.md", "readme"),
            ("a.md", "a"),
            ("hooks/hooks.json", "{}"),
            ("hooks.txt", "txt"),
            ("hooks-extra/x", "x"),
        ] {
            std::fs::write(temp.0.join(name), body).unwrap();
        }
        let expected = if cfg!(windows) {
            "sha256:9f389bd74499f77ad74723990d1c0924ee97d3a1b4a71bb62abbd182354753af"
        } else {
            "sha256:fe545eb75c38364f08630698a83af8470568abbeb42a69ac3fe76b7595b7498b"
        };
        assert_eq!(bundle_hash(&temp.0).unwrap(), expected);
    }

    #[test]
    fn stale_handler_keys_name_their_events() {
        let key = |event: &str, g: u8| {
            format!("pseudolife-memory@pseudolife-mcp:hooks/hooks.json:{event}:{g}:0")
        };
        assert_eq!(
            events(&[
                key("session_start", 0),
                key("user_prompt_submit", 0),
                key("session_start", 1)
            ]),
            ["SessionStart", "UserPromptSubmit"]
        );
        assert!(events(&["no-colons".into()]).is_empty());
    }

    #[test]
    fn the_config_path_is_codexs_own_spelling() {
        let temp = Temp::new("home");
        // No CODEX_HOME, or one naming another folder: the path as given.
        assert_eq!(
            trust_config_file_with(&temp.0, None),
            temp.0.join("config.toml")
        );
        let other = Temp::new("other");
        assert_eq!(
            trust_config_file_with(&temp.0, Some(other.0.as_os_str())),
            temp.0.join("config.toml")
        );
        // CODEX_HOME naming this home: Codex's canonical spelling.
        let canonical = temp.0.canonicalize().unwrap().join("config.toml");
        assert_eq!(
            trust_config_file_with(&temp.0, Some(temp.0.as_os_str())),
            canonical
        );
    }

    #[test]
    fn the_legacy_baseline_is_where_codex_pins_it() {
        // Codex's identity: length-prefixed config path bytes, then plugin
        // id. The same formula named the baseline file real Codex wrote on
        // one Windows host (11 December 2026).
        let path = legacy_baseline(Path::new("/home/u/.codex/config.toml"), PLUGIN).unwrap();
        assert_eq!(
            path,
            Path::new("/home/u/.codex/.hook-trust")
                .join("d418fe878727b746eed7e555867b3d37123b12b688f2c320cf09c0eb513da9bd")
        );
        if cfg!(windows) {
            let path =
                legacy_baseline(Path::new(r"C:\Users\<user>\.codex\config.toml"), PLUGIN).unwrap();
            assert_eq!(
                path.file_name().unwrap(),
                "1453c79c66702fbb2df291c9624cb33d8aa8024a7d3e0228618ae020af5c300e"
            );
        }
    }

    #[test]
    fn current_hash_forms_are_recognised_positively() {
        let a = format!("sha256:{}", "a".repeat(64));
        let b = format!("sha256:{}", "b".repeat(64));
        assert_eq!(split_current_hash(&a), Some((a.as_str(), None)));
        let two = format!("{a}/{b}");
        assert_eq!(
            split_current_hash(&two),
            Some((a.as_str(), Some(b.as_str())))
        );
        for bad in [
            String::new(),
            "sha256:".into(),
            format!("{a}/"),
            format!("/{b}"),
            format!("{a}/{b}/{b}"),
            format!("sha256:{}", "A".repeat(64)),
            format!("sha512:{}", "a".repeat(64)),
            format!("{a}/sha256:{}", "a".repeat(63)),
        ] {
            assert_eq!(split_current_hash(&bad), None, "{bad}");
        }
    }

    fn world() -> (Temp, PathBuf, PathBuf, Vec<String>) {
        let temp = Temp::new("assess");
        let root = temp.0.join("plugin");
        vector_bundle(&root);
        let config_file = temp.0.join("config.toml");
        let keys = vec![
            format!("{PLUGIN}:hooks/hooks.json:session_start:0:0"),
            format!("{PLUGIN}:hooks/hooks.json:user_prompt_submit:0:0"),
        ];
        (temp, root, config_file, keys)
    }

    fn config(entries: &[(&str, &str)]) -> toml::Value {
        let mut text = String::new();
        for (key, body) in entries {
            text.push_str(&format!("[hooks.state.\"{key}\"]\n{body}\n"));
        }
        toml::from_str(&text).unwrap()
    }

    #[test]
    fn an_approval_for_another_bundle_is_stale_and_one_for_this_bundle_is_not() {
        let (_temp, root, file, keys) = world();
        let declaration = format!("sha256:{}", "d".repeat(64));
        let current = bundle_hash(&root).unwrap();
        let old = format!("sha256:{}", "0".repeat(64));
        let both = |content: &str| {
            format!("trusted_hash = \"{declaration}\"\ntrusted_content_hash = \"{content}\"")
        };
        let fresh = config(&[(&keys[0], &both(&current)), (&keys[1], &both(&current))]);
        assert_eq!(
            assess(&fresh, &file, PLUGIN, Some(&root), &keys),
            Assessment::default()
        );
        let stale = config(&[(&keys[0], &both(&old)), (&keys[1], &both(&current))]);
        assert_eq!(
            assess(&stale, &file, PLUGIN, Some(&root), &keys),
            Assessment {
                stale: vec![keys[0].clone()],
                ..Assessment::default()
            }
        );
        // A disabled handler is the user's choice, whatever it was approved for.
        let disabled = config(&[
            (&keys[0], &format!("{}\nenabled = false", both(&old))),
            (&keys[1], &both(&current)),
        ]);
        assert_eq!(
            assess(&disabled, &file, PLUGIN, Some(&root), &keys),
            Assessment::default()
        );
        // No entry, or an empty hash: not approved, which is not stale.
        let missing = config(&[(&keys[1], &both(&current))]);
        assert_eq!(
            assess(&missing, &file, PLUGIN, Some(&root), &keys),
            Assessment {
                unapproved: 1,
                ..Assessment::default()
            }
        );
    }

    #[test]
    fn a_legacy_approval_follows_codexs_baseline() {
        let (_temp, root, file, keys) = world();
        let legacy = format!("trusted_hash = \"sha256:{}\"", "d".repeat(64));
        let both = config(&[(&keys[0], &legacy), (&keys[1], &legacy)]);
        // No baseline yet: Codex pins the installed bundle and runs the hook.
        assert_eq!(
            assess(&both, &file, PLUGIN, Some(&root), &keys),
            Assessment::default()
        );
        let baseline = legacy_baseline(&file, PLUGIN).unwrap();
        std::fs::create_dir_all(baseline.parent().unwrap()).unwrap();
        std::fs::write(&baseline, bundle_hash(&root).unwrap()).unwrap();
        assert_eq!(
            assess(&both, &file, PLUGIN, Some(&root), &keys),
            Assessment::default()
        );
        std::fs::write(&baseline, format!("sha256:{}", "0".repeat(64))).unwrap();
        assert_eq!(assess(&both, &file, PLUGIN, Some(&root), &keys).stale, keys);
        std::fs::write(&baseline, "not a hash").unwrap();
        let verdict = assess(&both, &file, PLUGIN, Some(&root), &keys);
        assert!(verdict.unknown && verdict.stale.is_empty(), "{verdict:?}");
    }

    #[test]
    fn anything_unrecognised_gives_no_content_verdict() {
        let (_temp, root, file, keys) = world();
        let current = bundle_hash(&root).unwrap();
        for body in [
            format!("trusted_hash = \"md5:x\"\ntrusted_content_hash = \"{current}\""),
            format!(
                "trusted_hash = \"sha256:{}\"\ntrusted_content_hash = \"x\"",
                "d".repeat(64)
            ),
            format!(
                "trusted_hash = \"sha256:{}\"\ntrusted_content_hash = 7",
                "d".repeat(64)
            ),
        ] {
            let parsed = config(&[(&keys[0], &body)]);
            let verdict = assess(&parsed, &file, PLUGIN, Some(&root), &keys[..1]);
            assert!(
                verdict.unknown && verdict.stale.is_empty(),
                "{body}: {verdict:?}"
            );
        }
        // A bundle that cannot be fingerprinted (here: gone) is not stale.
        let approved = format!(
            "trusted_hash = \"sha256:{}\"\ntrusted_content_hash = \"sha256:{}\"",
            "d".repeat(64),
            "0".repeat(64)
        );
        let parsed = config(&[(&keys[0], &approved)]);
        let verdict = assess(&parsed, &file, PLUGIN, Some(&root.join("gone")), &keys[..1]);
        assert!(verdict.unknown && verdict.stale.is_empty(), "{verdict:?}");
    }
}
