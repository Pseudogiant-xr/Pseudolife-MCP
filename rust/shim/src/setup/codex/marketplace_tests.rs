//! The Codex marketplace pin (issue #2290): which sources are ours, which
//! refs move, and the write, refresh and rollback against a fake app-server
//! that keeps a versioned user configuration and an installed plugin copy.
use super::*;
use crate::setup::codex::resolved_path;
use std::path::PathBuf;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "pseudolife-marketplace-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const URL: &str = "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git";

#[test]
fn every_spelling_codex_records_for_this_repository_is_ours() {
    for source in [
        URL,
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP",
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP/",
        "https://github.com/pseudogiant-xr/pseudolife-mcp.git",
        "git@github.com:Pseudogiant-xr/Pseudolife-MCP.git",
        "ssh://git@github.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "Pseudogiant-xr/Pseudolife-MCP",
    ] {
        assert!(is_ours(source), "{source}");
    }
}

#[test]
fn a_fork_another_host_or_a_near_miss_is_never_ours() {
    for source in [
        "https://github.com/someone/Pseudolife-MCP.git",
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP-fork.git",
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git.git",
        "https://github.com.example.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "https://gitlab.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP/tree/master",
        "https://user@github.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "http://github.com/Pseudogiant-xr/Pseudolife-MCP.git",
        "file:///srv/Pseudolife-MCP",
        "/home/user/src/Pseudolife-MCP",
        "C:\\src\\Pseudolife-MCP",
        "",
    ] {
        assert!(!is_ours(source), "{source}");
    }
}

#[test]
fn only_a_plain_release_tag_is_a_release_ref() {
    for reference in ["v0.29.0", "v1.0.0", "v10.20.30"] {
        assert!(is_release_ref(reference), "{reference}");
    }
    for reference in [
        "0.29.0",
        "v0.29",
        "v0.29.0-rc1",
        "v0.29.0.1",
        "refs/tags/v0.29.0",
        "master",
        "release",
        "50c2062df0003f6754d44b73f6750c40881ab9f5",
        "v",
        "v..",
    ] {
        assert!(!is_release_ref(reference), "{reference}");
    }
    assert_eq!(release_ref("0.29.0").as_deref(), Some("v0.29.0"));
    assert_eq!(release_ref("0.29.0-dev"), None);
    assert_eq!(release_ref(""), None);
}

fn table(source: &str, reference: Option<&str>) -> Value {
    let mut table = json!({"source_type": "git", "source": source});
    if let Some(reference) = reference {
        table["ref"] = json!(reference);
    }
    json!({"marketplaces": {MARKETPLACE: table}})
}

#[test]
fn the_decision_pins_only_what_is_ours() {
    let ours = table(URL, None);
    assert_eq!(
        decide(&ours, &ours, "v0.29.0"),
        Decision::Pin {
            from: None,
            to: "v0.29.0".into()
        }
    );
    let older = table(URL, Some("v0.28.1"));
    assert_eq!(
        decide(&older, &older, "v0.29.0"),
        Decision::Pin {
            from: Some("v0.28.1".into()),
            to: "v0.29.0".into()
        }
    );
    // A downgrade the updater installed moves the pin back too.
    let newer = table(URL, Some("v0.30.0"));
    assert!(matches!(
        decide(&newer, &newer, "v0.29.0"),
        Decision::Pin { .. }
    ));
    let current = table(URL, Some("v0.29.0"));
    assert_eq!(decide(&current, &current, "v0.29.0"), Decision::Current);
    assert_eq!(decide(&json!({}), &json!({}), "v0.29.0"), Decision::Absent);
    for (effective, user) in [
        (table(URL, Some("master")), table(URL, Some("master"))),
        (
            table(URL, Some("50c2062df0003f6754d44b73f6750c40881ab9f5")),
            table(URL, Some("50c2062df0003f6754d44b73f6750c40881ab9f5")),
        ),
        (
            table("https://github.com/someone/Pseudolife-MCP.git", None),
            table("https://github.com/someone/Pseudolife-MCP.git", None),
        ),
        // Set by a project or managed layer: the user layer has no such table.
        (table(URL, None), json!({})),
        (
            json!({"marketplaces": {MARKETPLACE: {"source_type": "local", "source": "/src/Pseudolife-MCP"}}}),
            json!({"marketplaces": {MARKETPLACE: {"source_type": "local", "source": "/src/Pseudolife-MCP"}}}),
        ),
    ] {
        assert!(
            matches!(decide(&effective, &user, "v0.29.0"), Decision::Leave(_)),
            "{effective}"
        );
    }
}

/// A fake app-server: a versioned user configuration, Codex's upgrade
/// writing the installed copy's release.json from the configured ref, and a
/// record of the calls.
struct FakeCodex {
    home: PathBuf,
    file: PathBuf,
    user: Value,
    version: u64,
    calls: Vec<String>,
    upgrade_error: bool,
    /// The release the upgrade installs instead of the ref's.
    upgrade_installs: Option<String>,
    reject_writes: bool,
    /// The bound each `rpc_within` call asked for, by method.
    bounds: Vec<(String, std::time::Duration)>,
}

impl FakeCodex {
    fn new(scratch: &Scratch, user: Value) -> Self {
        let home = scratch.0.clone();
        std::fs::write(home.join("config.toml"), "# the user's own config\n").unwrap();
        let file = resolved_path(&home.join("config.toml")).unwrap();
        Self {
            home,
            file,
            user,
            version: 1,
            calls: Vec::new(),
            upgrade_error: false,
            upgrade_installs: None,
            reject_writes: false,
            bounds: Vec::new(),
        }
    }
    fn reference(&self) -> Option<&str> {
        self.user["marketplaces"][MARKETPLACE]["ref"].as_str()
    }
    fn install(&self, version: &str) {
        let installed = self.home.join(INSTALLED);
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(
            installed.join("release.json"),
            format!("{{\"version\": \"{version}\"}}"),
        )
        .unwrap();
    }
    fn writes(&self) -> usize {
        self.calls
            .iter()
            .filter(|c| *c == "config/batchWrite")
            .count()
    }
    fn upgrades(&self) -> usize {
        self.calls
            .iter()
            .filter(|c| *c == "marketplace/upgrade")
            .count()
    }
}

impl Rpc for FakeCodex {
    async fn rpc_within(
        &mut self,
        method: &str,
        params: Value,
        timeout: std::time::Duration,
    ) -> Result<Value, SetupError> {
        self.bounds.push((method.to_owned(), timeout));
        self.rpc(method, params).await
    }
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, SetupError> {
        self.calls.push(method.to_owned());
        match method {
            "config/read" => Ok(json!({
                "config": self.user,
                "layers": [{"name": {"type": "user", "file": self.file, "profile": null},
                            "version": format!("v{}", self.version), "config": self.user}],
            })),
            "config/batchWrite" => {
                if self.reject_writes
                    || params["expectedVersion"] != json!(format!("v{}", self.version))
                {
                    return Err(SetupError::rejected(
                        "Configuration was modified since last read.",
                    ));
                }
                assert_eq!(params["edits"][0]["keyPath"], json!(ref_key()));
                let table = self.user["marketplaces"][MARKETPLACE]
                    .as_object_mut()
                    .unwrap();
                match params["edits"][0]["value"].as_str() {
                    Some(value) => {
                        table.insert("ref".into(), json!(value));
                    }
                    None => {
                        table.remove("ref");
                    }
                }
                self.version += 1;
                Ok(json!({"status": "ok", "version": format!("v{}", self.version)}))
            }
            "marketplace/upgrade" => {
                assert_eq!(params["marketplaceName"], json!(MARKETPLACE));
                if self.upgrade_error {
                    return Ok(
                        json!({"selectedMarketplaces": [MARKETPLACE], "upgradedRoots": [],
                        "errors": [{"marketplaceName": MARKETPLACE, "message": "git ls-remote timed out"}]}),
                    );
                }
                let installs = self
                    .upgrade_installs
                    .clone()
                    .or_else(|| {
                        self.reference()
                            .and_then(|r| r.strip_prefix('v'))
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "0.30.0-master".into());
                self.install(&installs);
                Ok(
                    json!({"selectedMarketplaces": [MARKETPLACE], "upgradedRoots": ["root"], "errors": []}),
                )
            }
            other => panic!("unexpected call {other}"),
        }
    }
}

fn backups(home: &Path) -> usize {
    std::fs::read_dir(home)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("config.toml.bak-pseudolife-")
        })
        .count()
}

#[tokio::test]
async fn a_default_branch_marketplace_is_pinned_to_the_installed_release() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0").await;
    assert_eq!(result["state"], PINNED, "{result}");
    assert_eq!(result["ref"], "v0.29.0");
    assert_eq!(codex.reference(), Some("v0.29.0"));
    assert_eq!(installed_version(&home).as_deref(), Some("0.29.0"));
    assert_eq!(
        backups(&home),
        1,
        "config.toml is backed up before the write"
    );
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("now follows release v0.29.0"), "{detail}");
    assert!(detail.contains("default branch"), "{detail}");
    assert!(
        detail.contains("to follow a branch instead, set ref"),
        "{detail}"
    );
}

#[tokio::test]
async fn an_older_release_pin_moves_to_the_installed_release() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.27.0")));
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0").await;
    assert_eq!(result["state"], PINNED, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("release v0.27.0")
    );
    assert_eq!(codex.reference(), Some("v0.29.0"));
}

#[tokio::test]
async fn a_rerun_on_a_pinned_host_writes_nothing() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.29.0")));
    codex.install("0.29.0");
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0").await;
    assert_eq!(result["state"], CURRENT, "{result}");
    assert_eq!(codex.writes(), 0);
    assert_eq!(backups(&home), 0);
    assert_eq!(codex.version, 1);
}

#[tokio::test]
async fn a_failed_refresh_puts_the_default_branch_back() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0").await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert_eq!(codex.reference(), None, "the absent ref is restored");
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("the previous ref was put back"), "{detail}");
    assert!(detail.contains("rerun the update"), "{detail}");
}

#[tokio::test]
async fn a_refresh_that_installs_another_release_puts_the_old_pin_back() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.28.1")));
    codex.upgrade_installs = Some("0.28.1".into());
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0").await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert_eq!(codex.reference(), Some("v0.28.1"));
}

#[tokio::test]
async fn a_refused_write_changes_nothing_and_refreshes_nothing() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.reject_writes = true;
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0").await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("nothing changed")
    );
    assert_eq!(codex.reference(), None);
    assert_eq!(codex.upgrades(), 0);
}

#[tokio::test]
async fn a_branch_the_user_chose_is_left_alone_with_one_line() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("master")));
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0").await;
    assert_eq!(result["state"], LEFT, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("follows master, which you chose")
    );
    assert_eq!(codex.writes() + codex.upgrades(), 0);
    assert_eq!(codex.reference(), Some("master"));
}

#[tokio::test]
async fn no_marketplace_and_a_non_release_version_change_nothing() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, json!({}));
    let home = codex.home.clone();
    assert_eq!(
        pin(&mut codex, &home, &home, "0.29.0").await["state"],
        ABSENT
    );
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    assert_eq!(
        pin(&mut codex, &home, &home, "0.29.0-dev").await["state"],
        LEFT
    );
    assert_eq!(codex.writes() + codex.upgrades(), 0);
    assert_eq!(codex.reference(), None);
}

/// A marketplace refresh clones the repository inside Codex, so it gets the
/// long bound, not the client's 20 s: a timeout mid-refresh would put the old
/// ref back while Codex still installs the new release.
#[tokio::test]
async fn the_refresh_is_allowed_the_long_bound() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    let home = codex.home.clone();
    assert_eq!(
        pin(&mut codex, &home, &home, "0.29.0").await["state"],
        PINNED
    );
    assert_eq!(
        codex.bounds,
        vec![("marketplace/upgrade".to_owned(), REFRESH_TIMEOUT)]
    );
    assert!(REFRESH_TIMEOUT >= std::time::Duration::from_secs(300));
}

/// The files alone say the pin is in place only for our source, the target
/// tag and the installed release; anything else starts Codex to decide.
#[test]
fn the_files_settle_the_pin_only_when_everything_matches() {
    let scratch = Scratch::new();
    let home = &scratch.0;
    let write = |source: &str, reference: &str, installed: &str| {
        std::fs::write(
            home.join("config.toml"),
            format!("[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n\n[marketplaces.pseudolife-mcp]\nsource_type = \"git\"\nsource = \"{source}\"\nref = \"{reference}\"\n"),
        )
        .unwrap();
        let local = home.join(INSTALLED);
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(
            local.join("release.json"),
            format!("{{\"version\":\"{installed}\"}}"),
        )
        .unwrap();
    };
    assert!(!wanted(home), "no config.toml");
    write(URL, "v0.29.0", "0.29.0");
    assert!(wanted(home));
    assert_eq!(settled(home, "0.29.0").unwrap()["state"], CURRENT);
    for (source, reference, installed, version) in [
        (URL, "v0.29.0", "0.28.1", "0.29.0"),
        (URL, "v0.28.1", "0.29.0", "0.29.0"),
        (
            "https://github.com/someone/Pseudolife-MCP.git",
            "v0.29.0",
            "0.29.0",
            "0.29.0",
        ),
        (URL, "v0.29.0", "0.29.0", "0.29.0-dev"),
    ] {
        write(source, reference, installed);
        assert_eq!(
            settled(home, version),
            None,
            "{source} {reference} {installed} {version}"
        );
    }
    std::fs::write(
        home.join("config.toml"),
        "[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n",
    )
    .unwrap();
    assert!(!wanted(home), "no marketplace table");
}
