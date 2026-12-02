//! `pseudolife-mcp tunnel` was retired: it no longer sets up, runs, checks
//! or updates a Secure MCP Tunnel for a ChatGPT developer app. Every form,
//! help and the vendor client's hidden `tunnel shim` bridge included,
//! refuses with exit 2 and names this platform's manual cleanup of a setup
//! an earlier release left. The text is fixed: nothing is read, queried or
//! changed, so the refusal is the same on every machine.
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use serde_json::{Value, json};

/// Where an earlier release kept its profiles, keys, logs and the
/// downloaded tunnel-client, under the home directory.
const STORE: [&str; 2] = [".pseudolife-mcp", "tunnel"];

/// The OpenAI and ChatGPT pages where the access the tunnel used is revoked.
const KEYS_URL: &str = "https://platform.openai.com/settings/organization/api-keys";
const TUNNELS_URL: &str = "https://platform.openai.com/settings/organization/tunnels";
const APPS_URL: &str = "https://chatgpt.com/plugins";
const GUIDE_URL: &str =
    "https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/master/docs/guide/tunnels.md";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Platform {
    Linux,
    Mac,
    Windows,
}

impl Platform {
    fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Linux
        }
    }
}

/// The autostart an earlier release's `tunnel service install` registered,
/// and the service manager's own commands that stop and remove it.
fn autostart(platform: Platform) -> &'static str {
    match platform {
        Platform::Linux => {
            "   systemctl --user disable --now pseudolife-tunnel-<profile>.service && rm ~/.config/systemd/user/pseudolife-tunnel-<profile>.service && systemctl --user daemon-reload\n   a root --system-service unit: systemctl disable --now pseudolife-tunnel-<profile>.service && rm /etc/systemd/system/pseudolife-tunnel-<profile>.service && systemctl daemon-reload\n   if lingering was enabled only for the tunnel: loginctl disable-linger\n"
        }
        Platform::Mac => {
            "   launchctl bootout gui/$(id -u)/pseudolife-tunnel-<profile> ; rm ~/Library/LaunchAgents/pseudolife-tunnel-<profile>.plist\n"
        }
        Platform::Windows => {
            "   schtasks /End /TN pseudolife-tunnel-<profile>, then, even if it says the task is not running, schtasks /Delete /TN pseudolife-tunnel-<profile> /F\n"
        }
    }
}

/// The store directory as the user would type it on `platform`.
fn store(platform: Platform) -> String {
    match platform {
        Platform::Windows => format!(r"%USERPROFILE%\{}", STORE.join(r"\")),
        _ => format!("~/{}", STORE.join("/")),
    }
}

/// The retirement notice and this platform's cleanup.
fn refusal(platform: Platform) -> String {
    format!(
        "pseudolife-mcp tunnel was retired: this client no longer sets up, runs, checks or updates a Secure MCP Tunnel for a ChatGPT developer app. Nothing was changed.\n\
If an earlier release set one up on this machine, remove it by hand:\n\
1. Revoke its access first, since deleting local files does not: delete the restricted runtime key at {KEYS_URL} and the tunnel at {TUNNELS_URL}, and remove the ChatGPT developer app that uses it ({APPS_URL}).\n\
2. Remove its autostart, if one was registered (this also stops it); <profile> is the profile name, dot unless you chose another:\n\
{}\
3. Stop a tunnel still running in a terminal: end that `pseudolife-mcp tunnel run` and the tunnel-client process it started.\n\
4. Delete the profile directory, which holds the saved profiles, keys, logs and the downloaded tunnel-client: {}, or the --profile-dir you used (this client cannot find a custom one).\n\
See {GUIDE_URL}\n",
        autostart(platform),
        store(platform),
    )
}

/// The default store directory under `home`.
pub(crate) fn default_store(home: &Path) -> PathBuf {
    STORE
        .iter()
        .fold(home.to_path_buf(), |path, part| path.join(part))
}

/// One pointer for `doctor` and `update` when the store directory `root`
/// still holds anything: `{"state": "retired", "detail": ...}`. They read
/// its listing only, never a file in it, and never create it. `None` when
/// it is absent, empty or cannot be listed.
pub(crate) fn leftover(root: &Path) -> Option<Value> {
    let mut entries = std::fs::read_dir(root).ok()?;
    entries.next()?.ok()?;
    Some(json!({
        "state": "retired",
        "detail": format!(
            "{} is left from the retired tunnel command and is no longer used; run pseudolife-mcp tunnel to see how to remove that setup",
            root.display()
        ),
    }))
}

/// `pseudolife-mcp tunnel ...`, whatever follows: the refusal on stderr,
/// exit 2, nothing on stdout (a vendor client reading `tunnel shim`'s
/// stdout gets no protocol bytes).
pub(super) fn run() -> ExitCode {
    let text = refusal(Platform::current());
    match io::stderr().lock().write_all(&super::text_bytes(&text)) {
        Ok(()) => ExitCode::from(2),
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_platform_names_only_its_own_service_manager() {
        let linux = refusal(Platform::Linux);
        let mac = refusal(Platform::Mac);
        let windows = refusal(Platform::Windows);
        assert!(
            linux.contains("systemctl --user disable --now pseudolife-tunnel-<profile>.service")
        );
        assert!(linux.contains("loginctl disable-linger"));
        assert!(linux.contains("~/.pseudolife-mcp/tunnel"));
        assert!(!linux.contains("launchctl") && !linux.contains("schtasks"));
        assert!(mac.contains("launchctl bootout gui/$(id -u)/pseudolife-tunnel-<profile>"));
        assert!(mac.contains("~/Library/LaunchAgents/pseudolife-tunnel-<profile>.plist"));
        assert!(!mac.contains("systemctl") && !mac.contains("schtasks"));
        assert!(windows.contains("schtasks /Delete /TN pseudolife-tunnel-<profile> /F"));
        assert!(windows.contains(r"%USERPROFILE%\.pseudolife-mcp\tunnel"));
        assert!(!windows.contains("systemctl") && !windows.contains("launchctl"));
        for text in [&linux, &mac, &windows] {
            assert!(text.starts_with("pseudolife-mcp tunnel was retired"));
            assert!(text.contains("Nothing was changed."));
            // Revoking comes before deleting the local key.
            let revoke = text.find(KEYS_URL).unwrap();
            let delete = text.find("Delete the profile directory").unwrap();
            assert!(revoke < delete);
            for url in [KEYS_URL, TUNNELS_URL, APPS_URL, GUIDE_URL] {
                assert!(text.contains(url), "{url}");
            }
        }
    }

    #[test]
    fn a_leftover_store_is_named_only_when_it_holds_something() {
        let home = std::env::temp_dir().join(format!("tunnel-leftover-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        let root = default_store(&home);
        assert_eq!(root, home.join(".pseudolife-mcp").join("tunnel"));
        assert_eq!(leftover(&root), None);
        assert!(!root.exists(), "leftover created the store");
        std::fs::create_dir_all(&root).unwrap();
        assert_eq!(leftover(&root), None);
        std::fs::write(root.join("dot.profile.json"), b"{").unwrap();
        let pointer = leftover(&root).unwrap();
        assert_eq!(pointer["state"], "retired");
        let line = pointer["detail"].as_str().unwrap();
        assert!(line.contains(&root.display().to_string()), "{line}");
        assert!(line.contains("run pseudolife-mcp tunnel"), "{line}");
        // Only the listing was read: the file is as it was.
        assert_eq!(std::fs::read(root.join("dot.profile.json")).unwrap(), b"{");
        std::fs::remove_dir_all(&home).unwrap();
    }
}
