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
const RETRY: &str = "rerun pseudolife-mcp update --clients-only";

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

/// Recognition is positive: a near miss of the table Codex writes for this
/// repository is left alone and says why; Codex's own keys do not stop it.
#[test]
fn only_the_table_codex_writes_for_this_repository_is_pinned() {
    let with = |extra: Value| {
        let mut entry = json!({"source_type": "git", "source": URL});
        for (key, value) in extra.as_object().unwrap() {
            entry[key] = value.clone();
        }
        json!({"marketplaces": {MARKETPLACE: entry}})
    };
    for (near_miss, why) in [
        (
            json!({"marketplaces": {MARKETPLACE: {"source": URL}}}),
            "no source_type",
        ),
        (
            with(json!({"source_type": "svn"})),
            "source_type is not git",
        ),
        (with(json!({"source_type": 1})), "source_type is not git"),
        (
            with(json!({"mirror": "https://example.com/x.git"})),
            "carries mirror",
        ),
        (with(json!({"sparse_paths": ["plugin"]})), "sparse checkout"),
    ] {
        match decide(&near_miss, &near_miss, "v0.29.0") {
            Decision::Leave(reason) => assert!(reason.contains(why), "{near_miss}: {reason}"),
            other => panic!("{near_miss} was not left alone: {other:?}"),
        }
    }
    for codexs_own in [
        json!({"auto_update": true}),
        json!({"last_updated": "2026-12-11T08:00:00Z", "last_revision": "50c2062df0003f6754d44b73f6750c40881ab9f5"}),
        json!({"sparse_paths": []}),
    ] {
        let table = with(codexs_own);
        assert!(
            matches!(decide(&table, &table, "v0.29.0"), Decision::Pin { .. }),
            "{table}"
        );
    }
}

/// A fake app-server: a versioned user configuration, Codex's upgrade
/// writing the installed copy's release.json from the configured ref, and a
/// record of the calls. `config/read` answers as the captured real Codex
/// does ([`real_codex`]): defaults filled into the effective marketplace
/// table, the `sessionFlags` and `system` layers beside the user's, and
/// content-hash versions.
struct FakeCodex {
    home: PathBuf,
    file: PathBuf,
    user: Value,
    /// Changes someone else made elsewhere in config.toml, which change its
    /// version without changing the user's table.
    version: u64,
    /// The captured Codex release `config/read` answers as.
    codex: &'static str,
    /// Layers (strongest first) listed before the user's own.
    extra_layers: Vec<Value>,
    /// The effective marketplace table, when it differs from what the
    /// layers make of it.
    effective: Option<Value>,
    calls: Vec<String>,
    upgrade_error: bool,
    /// The release the upgrade installs instead of the ref's.
    upgrade_installs: Option<String>,
    /// The ref the upgrade's install record names instead of the
    /// configured one (`Some(None)`: the default branch).
    upgrade_records: Option<Option<String>>,
    /// The upgrade leaves the installed copy unreplaced (a file in use).
    stale_cache: bool,
    /// While the upgrade runs, the user points the marketplace at this source.
    user_moves_source: Option<String>,
    /// The writes (1-based) that land but whose reply is lost.
    lose_replies: Vec<usize>,
    /// Writes time out without landing (no answer, no refusal).
    drop_writes: bool,
    /// The write (1-based) that Codex refuses without landing.
    refuse_at: Option<usize>,
    /// The write (1-based) during which someone removes the marketplace
    /// table; the write then gets no answer and does not land.
    vanish_at: Option<usize>,
    /// Someone else writes config.toml just before each write.
    conflict_on_write: bool,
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
            codex: real_codex::NEWEST,
            extra_layers: Vec::new(),
            effective: None,
            calls: Vec::new(),
            upgrade_error: false,
            upgrade_installs: None,
            upgrade_records: None,
            stale_cache: false,
            user_moves_source: None,
            lose_replies: Vec::new(),
            drop_writes: false,
            refuse_at: None,
            vanish_at: None,
            conflict_on_write: false,
            reject_writes: false,
            bounds: Vec::new(),
        }
    }
    fn reference(&self) -> Option<&str> {
        self.user["marketplaces"][MARKETPLACE]["ref"].as_str()
    }
    /// The user layer's version as Codex reports it: a hash of its content.
    fn reported_version(&self) -> String {
        real_codex::content_version(&format!("{}#{}", self.user, self.version))
    }
    /// Codex's files after a refresh at `reference` that installed `version`.
    fn install_at(&self, reference: Option<&str>, version: &str) {
        fake_install(&self.home, reference, version);
    }
    fn install(&self, version: &str) {
        self.install_at(self.reference(), version);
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
            "config/read" => {
                let mut read = real_codex::read_with(
                    self.codex,
                    self.file.to_str().unwrap(),
                    &self.user,
                    &self.reported_version(),
                    &self.extra_layers,
                );
                if let Some(table) = &self.effective {
                    read["config"]["marketplaces"][MARKETPLACE] = table.clone();
                }
                Ok(read)
            }
            "config/batchWrite" => {
                if self.conflict_on_write {
                    self.version += 1;
                }
                if self.drop_writes {
                    return Err(SetupError("Codex did not answer within 60 s."));
                }
                if self.refuse_at == Some(self.writes()) {
                    return Err(SetupError::rejected("Codex refused the write."));
                }
                if self.vanish_at == Some(self.writes()) {
                    self.user["marketplaces"]
                        .as_object_mut()
                        .unwrap()
                        .remove(MARKETPLACE);
                    self.version += 1;
                    return Err(SetupError("Codex did not answer within 60 s."));
                }
                if self.reject_writes || params["expectedVersion"] != json!(self.reported_version())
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
                if self.lose_replies.contains(&self.writes()) {
                    return Err(SetupError("Codex did not answer within 60 s."));
                }
                Ok(json!({"status": "ok", "version": self.reported_version()}))
            }
            "marketplace/upgrade" => {
                assert_eq!(params["marketplaceName"], json!(MARKETPLACE));
                if let Some(source) = self.user_moves_source.take() {
                    self.user["marketplaces"][MARKETPLACE]["source"] = json!(source);
                    self.version += 1;
                }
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
                let recorded = self
                    .upgrade_records
                    .clone()
                    .unwrap_or_else(|| self.reference().map(str::to_owned));
                let installed = self.home.join(INSTALLED);
                let kept = self.stale_cache.then(|| {
                    std::fs::read(installed.join("hooks/session-start.sh")).unwrap_or_default()
                });
                self.install_at(recorded.as_deref(), &installs);
                if let Some(kept) = kept {
                    std::fs::write(installed.join("hooks/session-start.sh"), kept).unwrap();
                }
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

/// Issue #2322: a real Codex fills defaults into the effective table that
/// the user layer does not carry (`auto_update`, `last_updated`,
/// `last_revision`, `ref`, `sparse_paths`), and the pin still moves the
/// user's own table, on every captured Codex and from either kind of ref.
#[tokio::test]
async fn a_table_codex_fills_with_its_defaults_is_still_pinned() {
    for release in real_codex::VERSIONS {
        for reference in [None, Some("v0.28.1")] {
            let scratch = Scratch::new();
            let mut codex = FakeCodex::new(&scratch, table(URL, reference));
            codex.codex = release;
            let home = codex.home.clone();
            let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
            assert_eq!(
                result["state"], PINNED,
                "Codex {release}, ref {reference:?}: {result}"
            );
            assert_eq!(codex.reference(), Some("v0.29.0"));
            let again = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
            assert_eq!(again["state"], CURRENT, "Codex {release}: {again}");
        }
    }
}

#[tokio::test]
async fn a_default_branch_marketplace_is_pinned_to_the_installed_release() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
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
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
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
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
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
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert_eq!(codex.reference(), None, "the absent ref is restored");
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("the previous ref was put back"), "{detail}");
    assert!(detail.contains(RETRY), "{detail}");
    assert_eq!(backups(&home), 1);
    // The next update tries again over the same config.toml: the backup
    // already holding those bytes serves, so a pin that keeps failing does
    // not add one backup per update.
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert_eq!(backups(&home), 1);
    std::fs::write(
        home.join("config.toml"),
        "# the user's own config, edited\n",
    )
    .unwrap();
    pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(backups(&home), 2, "changed bytes get a backup of their own");
}

#[tokio::test]
async fn a_refresh_that_installs_another_release_puts_the_old_pin_back() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.28.1")));
    codex.upgrade_installs = Some("0.28.1".into());
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert_eq!(codex.reference(), Some("v0.28.1"));
}

#[tokio::test]
async fn a_refused_write_changes_nothing_and_refreshes_nothing() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.reject_writes = true;
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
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
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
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
        pin(&mut codex, &home, &home, "0.29.0", RETRY).await["state"],
        ABSENT
    );
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    assert_eq!(
        pin(&mut codex, &home, &home, "0.29.0-dev", RETRY).await["state"],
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
        pin(&mut codex, &home, &home, "0.29.0", RETRY).await["state"],
        PINNED
    );
    assert_eq!(
        codex.bounds,
        vec![("marketplace/upgrade".to_owned(), REFRESH_TIMEOUT)]
    );
    assert!(REFRESH_TIMEOUT >= std::time::Duration::from_secs(300));
}

/// The files alone decide the pin when the user's table is not ours
/// (left) or when it follows the target and Codex's copy verifies as that
/// release (current); anything else starts Codex to decide.
#[test]
fn the_files_decide_the_pin_only_when_they_can() {
    let scratch = Scratch::new();
    let home = &scratch.0;
    let config = |source: &str, reference: &str| {
        std::fs::write(
            home.join("config.toml"),
            format!("[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n\n[marketplaces.pseudolife-mcp]\nsource_type = \"git\"\nsource = \"{source}\"\nref = \"{reference}\"\n"),
        )
        .unwrap();
    };
    assert!(!wanted(home), "no config.toml");
    config(URL, "v0.29.0");
    assert!(wanted(home));
    assert_eq!(settled(home, "0.29.0"), None, "no copy yet");
    fake_install(home, Some("v0.29.0"), "0.29.0");
    assert_eq!(settled(home, "0.29.0").unwrap()["state"], CURRENT);
    // A copy of the default branch carries the last release's version.
    fake_install(home, None, "0.29.0");
    assert_eq!(
        settled(home, "0.29.0"),
        None,
        "a default-branch copy is not the release"
    );
    fake_install(home, Some("v0.29.0"), "0.28.1");
    assert_eq!(settled(home, "0.29.0"), None, "another release's copy");
    fake_install(home, Some("v0.29.0"), "0.29.0");
    config(URL, "v0.28.1");
    assert_eq!(settled(home, "0.29.0"), None, "an older pin moves");
    for (source, reference) in [
        ("https://github.com/someone/Pseudolife-MCP.git", "v0.29.0"),
        (URL, "main"),
        (URL, ""),
    ] {
        config(source, reference);
        assert_eq!(
            settled(home, "0.29.0").unwrap()["state"],
            LEFT,
            "{source} {reference}"
        );
    }
    config(URL, "v0.29.0");
    assert_eq!(settled(home, "0.29.0-dev").unwrap()["state"], LEFT);
    std::fs::write(
        home.join("config.toml"),
        "[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n",
    )
    .unwrap();
    assert!(!wanted(home), "no marketplace table");
}

/// A refresh that reports success with a default-branch copy in place does
/// not pass as the release, even with the same release.json version.
#[tokio::test]
async fn a_default_branch_copy_with_the_release_version_is_not_the_release() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_records = Some(None);
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("names the default branch"),
        "{result}"
    );
    assert_eq!(codex.reference(), None, "the absent ref is restored");
}

/// A copy Codex did not replace (a file in use) fails, and a pinned host
/// whose copy is stale is told how to reinstall it.
#[tokio::test]
async fn a_copy_codex_did_not_replace_is_reported_with_the_reinstall() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.install_at(None, "0.29.0");
    codex.stale_cache = true;
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("was not replaced"),
        "{result}"
    );
    assert_eq!(codex.reference(), None);

    let mut codex = FakeCodex::new(&scratch, table(URL, Some("v0.29.0")));
    codex.install_at(None, "0.29.0");
    codex.stale_cache = true;
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    let detail = result["detail"].as_str().unwrap();
    assert!(
        detail.contains("codex plugin add pseudolife-memory@pseudolife-mcp"),
        "{detail}"
    );
    assert!(detail.contains(RETRY), "{detail}");
}

/// The restore puts back only what the pin made: a marketplace the user
/// pointed elsewhere during the refresh keeps their change.
#[tokio::test]
async fn a_restore_leaves_a_marketplace_the_user_changed_meanwhile() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    codex.user_moves_source = Some("https://github.com/someone/Pseudolife-MCP.git".into());
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("changed by someone else meanwhile"),
        "{result}"
    );
    assert_eq!(
        codex.reference(),
        Some("v0.29.0"),
        "the user's table is not rewritten"
    );
}

/// A write whose reply was lost but which landed goes on to the refresh; a
/// write refused because config.toml changed meanwhile says so.
#[tokio::test]
async fn a_lost_write_reply_is_checked_before_anything_is_claimed() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.lose_replies = vec![1];
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], PINNED, "{result}");
    assert_eq!(codex.upgrades(), 1);

    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.conflict_on_write = true;
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("config.toml changed while"), "{detail}");
    assert!(detail.contains("nothing changed"), "{detail}");
    assert_eq!(codex.upgrades(), 0);

    // No answer and no refusal: an unchanged read is no proof the write
    // will not land later, so nothing is claimed either way.
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.drop_writes = true;
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("could not be confirmed"), "{detail}");
    assert!(!detail.contains("nothing changed"), "{detail}");
    assert_eq!(codex.upgrades(), 0);
}

/// A restore whose reply was lost but which landed says the ref was put
/// back; one that did not land says so.
#[tokio::test]
async fn a_restore_is_read_back_when_its_reply_is_lost() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    codex.lose_replies = vec![2];
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert_eq!(result["state"], FAILED, "{result}");
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("the previous ref was put back"), "{detail}");
    assert_eq!(codex.reference(), None);
}

/// A restore says "put back" only when the table read back equals the one
/// from before the pin: not when Codex refused the write, and not when the
/// table was removed meanwhile, even though no ref then reads as no ref.
#[tokio::test]
async fn a_restore_is_confirmed_against_the_whole_table() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    codex.refuse_at = Some(2);
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    let detail = result["detail"].as_str().unwrap();
    assert!(detail.contains("could not be put back"), "{detail}");
    assert_eq!(codex.reference(), Some("v0.29.0"));

    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    codex.vanish_at = Some(2);
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    let detail = result["detail"].as_str().unwrap();
    assert!(!detail.contains("was put back"), "{detail}");
    assert!(detail.contains("could not be put back"), "{detail}");
}

/// A copy that still holds a file the release does not (a hook script left
/// from the default branch) is not the release.
#[test]
fn an_installed_copy_with_a_file_the_release_lacks_is_not_the_release() {
    let scratch = Scratch::new();
    let home = &scratch.0;
    std::fs::write(
        home.join("config.toml"),
        format!("[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n\n[marketplaces.pseudolife-mcp]\nsource_type = \"git\"\nsource = \"{URL}\"\nref = \"v0.29.0\"\n"),
    )
    .unwrap();
    fake_install(home, Some("v0.29.0"), "0.29.0");
    assert_eq!(settled(home, "0.29.0").unwrap()["state"], CURRENT);
    let extra = home.join(INSTALLED).join("hooks/from-master.sh");
    std::fs::write(&extra, "#!/bin/sh\n").unwrap();
    assert_eq!(settled(home, "0.29.0"), None, "an extra hook script");
    let error = verify(home, "v0.29.0", "0.29.0").unwrap_err();
    assert!(error.contains("from-master.sh"), "{error}");
}

/// Codex's own refresh error reaches the user.
#[tokio::test]
async fn codexs_refresh_error_is_kept() {
    let scratch = Scratch::new();
    let mut codex = FakeCodex::new(&scratch, table(URL, None));
    codex.upgrade_error = true;
    let home = codex.home.clone();
    let result = pin(&mut codex, &home, &home, "0.29.0", RETRY).await;
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("git ls-remote timed out"),
        "{result}"
    );
}
