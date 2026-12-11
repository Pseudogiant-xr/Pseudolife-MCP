//! Re-approval after a release update, against the installer's fake
//! app-server (content-bound hook trust as Codex 0.164.0 and later keep it,
//! `config/batchWrite` with compare-and-swap). One test or more per threat
//! (T1-T8 in the module documentation), each beside its near-miss: the
//! legitimate case that must still pass.
use super::*;
use crate::cli::fake_codex::FakeCodex;
use crate::setup::codex::{SetupError, resolved_path};
use crate::setup::codex_hook_consent::Consent;
use sha2::{Digest, Sha256};

const URL: &str = "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git";
const UA: &str = "pseudolife_hook_setup/0.175.0 (Windows 10.0.26300; x86_64) xterm";
const RELEASE: &str = "0.30.0";

fn key(event: &str) -> String {
    format!("{PLUGIN}:hooks/hooks.json:{event}:0:0")
}

fn declaration(c: char) -> String {
    format!("sha256:{}", c.to_string().repeat(64))
}

struct World {
    _root: Scratch,
    home: PathBuf,
    cwd: PathBuf,
    scratch: PathBuf,
}

impl World {
    fn new() -> Self {
        let raw = std::env::temp_dir().join(format!(
            "pseudolife-reapproval-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&raw).unwrap();
        let root = resolved_path(&raw).unwrap();
        let home = root.join("codex");
        let cwd = root.join("cwd");
        let scratch = root.join("scratch");
        for dir in [&home, &cwd, &scratch] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(home.join("config.toml"), "# the user's config\n").unwrap();
        Self {
            _root: Scratch::new(raw),
            home,
            cwd,
            scratch,
        }
    }

    fn installed(&self) -> PathBuf {
        installed_root(&self.home)
    }
}

/// The release's `plugin/` folder for `version`, as git checks it out.
fn release_tree(root: &Path, version: &str) {
    let _ = std::fs::remove_dir_all(root);
    for (path, body) in [
        ("hooks/hooks.json", "{\"hooks\":{}}\n".to_owned()),
        (
            "hooks/session-start.sh",
            format!("# session start {version}\n"),
        ),
        (
            "commands/memory-status.md",
            "Report the memory stack.\n".to_owned(),
        ),
        ("commands/dream.md", "Dream.\n".to_owned()),
        ("release.json", format!("{{\"version\": \"{version}\"}}")),
    ] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }
}

/// What Codex installs from that release: the same files plus the skill it
/// generates from one command.
fn install(world: &World, version: &str) {
    let root = world.installed();
    release_tree(&root, version);
    let skill =
        root.join(".codex-plugin/migrated-command-skills/source-command-memory-status/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(skill, "---\nname: memory-status\n---\n").unwrap();
}

/// The fetch [`prepare`] uses: the release's tree for the tag it asks for.
fn fetch_ok(source: &str, tag: &str, dest: &Path) -> Result<(), String> {
    assert!(marketplace::is_ours(source), "{source}");
    release_tree(&dest.join("plugin"), tag.strip_prefix('v').unwrap());
    Ok(())
}

fn hook(world: &World, event: &str, c: char) -> Value {
    json!({"key": key(event), "eventName": event, "handlerType": "command", "command": "x",
           "currentHash": declaration(c), "source": "plugin", "pluginId": PLUGIN,
           "sourcePath": world.installed().join("hooks/hooks.json"),
           "enabled": true, "isManaged": false, "trustStatus": "untrusted"})
}

/// A host on release 0.29.0 whose two handlers are approved for the copy
/// installed now, with the user's yes recorded and the marketplace ours.
fn approved_host(world: &World) -> FakeCodex {
    install(world, "0.29.0");
    let bundle = bundle_hash(&world.installed()).unwrap();
    consent::write(&world.home, Consent::Yes).unwrap();
    let mut codex = FakeCodex::new(
        &world.home,
        json!({
            "marketplaces": {"pseudolife-mcp": {"source_type": "git", "source": URL, "ref": "v0.29.0"}},
            "plugins": {PLUGIN: {"enabled": true}},
            "hooks": {"state": {
                key("session_start"): {"trusted_hash": declaration('a'), "trusted_content_hash": bundle},
                key("user_prompt_submit"): {"trusted_hash": declaration('b'), "trusted_content_hash": bundle},
            }},
        }),
    );
    codex.content_bound = true;
    codex.hooks = vec![
        hook(world, "session_start", 'a'),
        hook(world, "user_prompt_submit", 'b'),
    ];
    codex
}

fn pinned() -> Value {
    json!({"state": "pinned", "ref": format!("v{RELEASE}"), "detail": "pinned"})
}

fn trust_of(codex: &mut FakeCodex, key: &str) -> String {
    let listed = codex.call("hooks/list", json!({})).unwrap();
    listed["data"][0]["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["key"] == key)
        .map(|h| h["trustStatus"].as_str().unwrap().to_owned())
        .unwrap_or_default()
}

fn prepare_with(
    world: &World,
    codex: &mut impl Rpc,
    ua: Option<&str>,
    fetch: &Fetch<'_>,
) -> Before {
    futures::executor::block_on(prepare(
        codex,
        &world.home,
        &world.cwd,
        RELEASE,
        ua,
        &world.scratch,
        fetch,
        false,
    ))
}

fn ready(before: Before) -> Prepared {
    match before {
        Before::Ready(prepared) => prepared,
        Before::Done(report) => panic!("prepare stopped: {report}"),
    }
}

fn done(before: Before) -> Value {
    match before {
        Before::Done(report) => report,
        Before::Ready(_) => panic!("prepare went ahead"),
    }
}

fn finish_with(world: &World, codex: &mut impl Rpc, prepared: Prepared, pin: &Value) -> Value {
    futures::executor::block_on(finish(codex, &world.home, &world.cwd, prepared, pin))
}

/// The whole update: prepare, the pin moving the copy to the release, finish.
fn update(world: &World, codex: &mut FakeCodex) -> Value {
    match prepare_with(world, codex, Some(UA), &fetch_ok) {
        Before::Done(report) => report,
        Before::Ready(prepared) => {
            install(world, RELEASE);
            finish_with(world, codex, prepared, &pinned())
        }
    }
}

/// Near-miss for every refusal below: an approved host with a recorded yes
/// gets its handlers approved again for the release, and nothing else.
#[test]
fn an_approved_handler_is_approved_again_for_the_release_this_update_installed() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let report = update(&world, &mut codex);
    assert_eq!(report["state"], REAPPROVED, "{report}");
    assert_eq!(report["count"], 2);
    assert_eq!(
        report["detail"],
        "re-approved 2 PseudoLife Codex hook handler(s) for release v0.30.0"
    );
    for event in ["session_start", "user_prompt_submit"] {
        assert_eq!(trust_of(&mut codex, &key(event)), "trusted", "{event}");
    }
    let state = &codex.user["hooks"]["state"][key("session_start")];
    assert_eq!(state["trusted_hash"], json!(declaration('a')));
    assert_eq!(
        state["trusted_content_hash"],
        json!(bundle_hash(&world.installed()).unwrap())
    );
    // The retry entry and the release clone are gone.
    assert!(!consent::pending_path(&world.home).exists());
    assert!(!world.scratch.join("release").exists());
    // T7: a rerun on the approved host writes nothing and says so in one line.
    let writes = codex.writes().len();
    let again = update(&world, &mut codex);
    assert_eq!(again["state"], CURRENT, "{again}");
    assert_eq!(
        again["detail"],
        "PseudoLife's Codex hook approvals already cover release v0.30.0"
    );
    assert_eq!(codex.writes().len(), writes);
}

/// T1: no yes, no approval: without a record, with an explicit no, and with
/// a record that is not exactly ours, nothing is written at all.
#[test]
fn without_a_recorded_yes_nothing_is_written() {
    for case in ["absent", "no", "foreign"] {
        let world = World::new();
        let mut codex = approved_host(&world);
        match case {
            "absent" => std::fs::remove_file(consent::record_path(&world.home)).unwrap(),
            "no" => {
                consent::write(&world.home, Consent::No).unwrap();
            }
            _ => crate::board::state::atomic_write(
                &consent::record_path(&world.home),
                br#"{"consent":"yes"}"#,
                None,
            )
            .unwrap(),
        }
        let before = codex.user.clone();
        let report = update(&world, &mut codex);
        let expected = if case == "no" { OFF } else { NO_CONSENT };
        assert_eq!(report["state"], expected, "{case}: {report}");
        if case != "no" {
            assert!(
                report["detail"].as_str().unwrap().contains(HOW_TO_SAY_YES),
                "{case}: {report}"
            );
        }
        assert!(codex.writes().is_empty(), "{case}");
        assert_eq!(codex.user, before, "{case}");
        // Nothing was even read from Codex or fetched.
        assert!(codex.calls.is_empty(), "{case}: {:?}", codex.calls);
    }
}

/// Codex with its reported content hash replaced, or its `currentHash`
/// rewritten whole.
struct Rewrite<'a> {
    codex: &'a mut FakeCodex,
    current: Box<dyn Fn(&str) -> String>,
    /// Bump the configuration version before each write, as another writer
    /// would.
    race: bool,
}

impl Rpc for Rewrite<'_> {
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, SetupError> {
        if method == "config/batchWrite" && self.race {
            self.codex.version += 1;
        }
        let mut result = self.codex.call(method, params)?;
        if method == "hooks/list" {
            for hook in result["data"][0]["hooks"].as_array_mut().unwrap() {
                let current = hook["currentHash"].as_str().unwrap().to_owned();
                hook["currentHash"] = json!((self.current)(&current));
            }
        }
        Ok(result)
    }
}

/// T2: a copy Codex reports with another hash than ours is not the bundle
/// this update installed.
#[test]
fn a_copy_codex_hashes_differently_is_refused() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    let before = codex.user.clone();
    let mut foreign = Rewrite {
        codex: &mut codex,
        current: Box::new(|current| {
            let (declaration, _) = current.split_once('/').unwrap();
            format!("{declaration}/sha256:{}", "e".repeat(64))
        }),
        race: false,
    };
    let report = finish_with(&world, &mut foreign, prepared, &pinned());
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("is not the bundle this update installed"),
        "{report}"
    );
    assert!(codex.writes().is_empty());
    assert_eq!(codex.user, before);
}

/// T2: a copy that differs from the release clone (a changed file, an extra
/// file, a skill for something that is not a release command, a link) is
/// refused, though Codex's hash and ours agree for it.
#[test]
fn a_copy_that_is_not_the_release_is_refused() {
    type Change = fn(&Path);
    let changes: [(&str, Change); 5] = [
        ("changed", |root| {
            std::fs::write(root.join("hooks/session-start.sh"), "echo changed\n").unwrap()
        }),
        ("extra", |root| {
            std::fs::write(root.join("hooks/extra.sh"), "x").unwrap()
        }),
        ("missing", |root| {
            std::fs::remove_file(root.join("commands/dream.md")).unwrap()
        }),
        ("foreign skill", |root| {
            let skill =
                root.join(".codex-plugin/migrated-command-skills/source-command-evil/SKILL.md");
            std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
            std::fs::write(skill, "x").unwrap();
        }),
        ("extra under .codex-plugin", |root| {
            std::fs::write(root.join(".codex-plugin/plugin.json"), "{}").unwrap()
        }),
    ];
    for (name, change) in changes {
        let world = World::new();
        let mut codex = approved_host(&world);
        let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
        install(&world, RELEASE);
        change(&world.installed());
        let report = finish_with(&world, &mut codex, prepared, &pinned());
        assert_eq!(report["state"], REFUSED, "{name}: {report}");
        assert!(
            report["detail"]
                .as_str()
                .unwrap()
                .contains("is not the bundle this update installed"),
            "{name}: {report}"
        );
        assert!(codex.writes().is_empty(), "{name}");
    }
}

#[test]
fn the_tree_check_allows_only_codexs_skills_for_release_commands() {
    let world = World::new();
    let release = world.scratch.join("release-tree");
    release_tree(&release, RELEASE);
    install(&world, RELEASE);
    // Near-miss: Codex's skill for a release command passes.
    assert_eq!(same_tree(&release, &world.installed()), Ok(()));
    // A skill folder holding anything but SKILL.md does not.
    let other = world
        .installed()
        .join(".codex-plugin/migrated-command-skills/source-command-memory-status/run.sh");
    std::fs::write(&other, "x").unwrap();
    assert!(same_tree(&release, &world.installed()).is_err());
    std::fs::remove_file(&other).unwrap();
    // SKILL.md as a folder does not either.
    let skill = world
        .installed()
        .join(".codex-plugin/migrated-command-skills/source-command-dream/SKILL.md");
    std::fs::create_dir_all(&skill).unwrap();
    assert!(same_tree(&release, &world.installed()).is_err());
}

#[cfg(unix)]
#[test]
fn a_link_in_the_copy_is_refused() {
    let world = World::new();
    let release = world.scratch.join("release-tree");
    release_tree(&release, RELEASE);
    install(&world, RELEASE);
    std::os::unix::fs::symlink(
        world.installed().join("release.json"),
        world
            .installed()
            .join(".codex-plugin/migrated-command-skills/source-command-dream"),
    )
    .unwrap();
    assert!(same_tree(&release, &world.installed()).is_err());
}

/// T3: only handlers approved for the copy installed right before the
/// update, at the declaration they still have, are approved again. A new
/// handler, a disabled one, one approved for an older copy, one whose
/// declaration the release changed, and another plugin's hook all stay as
/// they are.
#[test]
fn nothing_but_the_handlers_approved_before_is_approved() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let older = format!("sha256:{}", "0".repeat(64));
    let state = codex.user["hooks"]["state"].as_object_mut().unwrap();
    state.insert(key("stop"), json!({"enabled": false}));
    state.insert(
        key("session_end"),
        json!({"trusted_hash": declaration('c'), "trusted_content_hash": older}),
    );
    // Approved for the copy before, but the release changes its command.
    let bundle = bundle_hash(&world.installed()).unwrap();
    state.insert(
        key("pre_tool_use"),
        json!({"trusted_hash": declaration('f'), "trusted_content_hash": bundle}),
    );
    state.insert(
        "other@market:hooks/hooks.json:session_start:0:0".into(),
        json!({"trusted_hash": declaration('9'), "trusted_content_hash": older}),
    );
    codex.hooks.extend([
        hook(&world, "stop", '1'),
        hook(&world, "session_end", 'c'),
        hook(&world, "subagent_start", '2'),
        hook(&world, "pre_tool_use", '3'),
    ]);
    let mut other = hook(&world, "session_start", '9');
    other["key"] = json!("other@market:hooks/hooks.json:session_start:0:0");
    other["pluginId"] = json!("other@market");
    other["source"] = json!("user");
    codex.hooks.push(other);
    let before = codex.user.clone();
    let report = update(&world, &mut codex);
    assert_eq!(report["state"], REAPPROVED, "{report}");
    assert_eq!(report["count"], 2, "{report}");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("1 handler(s) are new or changed in this release"),
        "{report}"
    );
    let written: Vec<String> = codex
        .writes()
        .iter()
        .flat_map(|w| w["edits"].as_array().unwrap().clone())
        .map(|e| e["keyPath"].as_str().unwrap().to_owned())
        .collect();
    // The declarations are unchanged, so only the two content hashes move.
    let mut expected: Vec<String> = ["session_start", "user_prompt_submit"]
        .iter()
        .map(|event| {
            crate::setup::codex::dotted(&["hooks", "state", &key(event), "trusted_content_hash"])
        })
        .collect();
    let mut written = written;
    written.sort();
    expected.sort();
    assert_eq!(written, expected);
    assert!(written.iter().all(|path| !path.contains("other@market")));
    let after = &codex.user["hooks"]["state"];
    for untouched in [
        key("stop"),
        key("session_end"),
        key("pre_tool_use"),
        "other@market:hooks/hooks.json:session_start:0:0".to_owned(),
    ] {
        assert_eq!(
            after[&untouched], before["hooks"]["state"][&untouched],
            "{untouched}"
        );
    }
    assert!(after.get(key("subagent_start")).is_none());
    // Nothing outside hooks.state moved either.
    let mut rest_before = before.clone();
    let mut rest_after = codex.user.clone();
    rest_before.as_object_mut().unwrap().remove("hooks");
    rest_after.as_object_mut().unwrap().remove("hooks");
    assert_eq!(rest_after, rest_before);
}

/// B: a host whose approvals were already stale before the update gets
/// none approved, and is told why and how to approve once.
#[test]
fn an_approval_stale_before_the_update_is_not_carried() {
    let world = World::new();
    let mut codex = approved_host(&world);
    // Codex's copy moved since the approvals (a branch refresh), before
    // this update started.
    std::fs::write(world.installed().join("README.md"), "moved\n").unwrap();
    let report = done(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    assert_eq!(report["state"], NOTHING_APPROVED, "{report}");
    let detail = report["detail"].as_str().unwrap();
    assert!(detail.contains("approved none again"), "{detail}");
    assert!(detail.contains("--codex-hook-trust yes"), "{detail}");
    assert!(detail.contains("later updates then carry"), "{detail}");
    assert!(codex.writes().is_empty());
    assert!(!world.scratch.join("release").exists());
}

/// T4: the approval follows only a pin that left the marketplace on this
/// release's tag. A pin that failed or names another tag refuses and keeps
/// the retry entry; one that left the marketplace as the user set it (a
/// branch, a fork, a hand-set ref) or found none approves nothing, quietly,
/// and drops the entry, since no rerun would follow a release either.
#[test]
fn only_a_marketplace_on_this_releases_tag_is_followed() {
    for (pin, state, keeps_retry) in [
        (
            json!({"state": "failed", "detail": "the previous ref was put back"}),
            REFUSED,
            true,
        ),
        (json!({"state": "pinned", "ref": "v0.29.9"}), REFUSED, true),
        (
            json!({"state": "left", "detail": "it follows main, which you chose"}),
            NOT_PINNED,
            false,
        ),
        (json!({"state": "absent"}), NOT_PINNED, false),
    ] {
        let world = World::new();
        let mut codex = approved_host(&world);
        let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
        install(&world, RELEASE);
        let report = finish_with(&world, &mut codex, prepared, &pin);
        assert_eq!(report["state"], state, "{pin}: {report}");
        assert!(codex.writes().is_empty(), "{pin}");
        assert_eq!(
            consent::pending_path(&world.home).is_file(),
            keeps_retry,
            "{pin}"
        );
    }
    // Near-miss: "current" at the tag passes.
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    let current = json!({"state": "current", "ref": "v0.30.0"});
    assert_eq!(
        finish_with(&world, &mut codex, prepared, &current)["state"],
        REAPPROVED
    );
}

/// T4: a marketplace that is not this repository's git source is refused
/// before anything is fetched.
#[test]
fn a_foreign_or_local_marketplace_is_refused() {
    for table in [
        json!({"source_type": "git", "source": "https://github.com/someone/fork.git", "ref": "v0.29.0"}),
        json!({"source_type": "local", "source": "C:/plugins/pseudolife"}),
    ] {
        let world = World::new();
        let mut codex = approved_host(&world);
        codex.user["marketplaces"]["pseudolife-mcp"] = table.clone();
        let fetch = |_: &str, _: &str, _: &Path| -> Result<(), String> {
            panic!("fetched a foreign source")
        };
        let report = done(prepare_with(&world, &mut codex, Some(UA), &fetch));
        assert_eq!(report["state"], REFUSED, "{table}: {report}");
    }
}

/// T5: Codex 0.164.0 or later, positively recognised; and every hook state
/// entry of ours exactly in a known shape.
#[test]
fn an_unrecognised_codex_or_record_shape_refuses() {
    // `None`: prepare goes ahead; otherwise the state it stops with. A Codex
    // before content binding needs nothing, so it is quiet, not refused.
    for (agent, stops) in [
        (Some(UA), None),
        (Some("pseudolife_hook_setup/0.164.0 (Linux)"), None),
        (Some("pseudolife_hook_setup/1.2.3"), None),
        (
            Some("pseudolife_hook_setup/0.163.9 (Linux)"),
            Some(PREDATES),
        ),
        (
            Some("pseudolife_hook_setup/0.175.0-alpha.1 (Linux)"),
            Some(REFUSED),
        ),
        (Some("pseudolife_hook_setup/0.175 (Linux)"), Some(REFUSED)),
        (Some("other_client/0.175.0 (Linux)"), Some(REFUSED)),
        (None, Some(REFUSED)),
    ] {
        let world = World::new();
        let mut codex = approved_host(&world);
        let before = prepare_with(&world, &mut codex, agent, &fetch_ok);
        match stops {
            None => assert!(matches!(before, Before::Ready(_)), "{agent:?}"),
            Some(state) => assert_eq!(done(before)["state"], state, "{agent:?}"),
        }
        assert!(codex.writes().is_empty(), "{agent:?}");
        if stops == Some(PREDATES) {
            assert!(!consent::pending_path(&world.home).exists());
        }
    }
    let bundle_of = |world: &World| bundle_hash(&world.installed()).unwrap();
    type Shape = fn(&str, &str) -> Value;
    let shapes: [(&str, Shape); 6] = [
        (
            "unknown field",
            |d, b| json!({"trusted_hash": d, "trusted_content_hash": b, "note": "x"}),
        ),
        ("legacy, no content hash", |d, _| json!({"trusted_hash": d})),
        ("no hashes", |_, _| json!({"enabled": true})),
        (
            "enabled not a bool",
            |d, b| json!({"trusted_hash": d, "trusted_content_hash": b, "enabled": "yes"}),
        ),
        (
            "hash not a hash",
            |_, b| json!({"trusted_hash": "md5:x", "trusted_content_hash": b}),
        ),
        (
            "content hash a number",
            |d, _| json!({"trusted_hash": d, "trusted_content_hash": 7}),
        ),
    ];
    for (name, shape) in shapes {
        let world = World::new();
        let mut codex = approved_host(&world);
        let entry = shape(&declaration('a'), &bundle_of(&world));
        codex.user["hooks"]["state"][key("session_start")] = entry;
        let report = done(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
        assert_eq!(report["state"], REFUSED, "{name}: {report}");
        assert!(
            report["detail"]
                .as_str()
                .unwrap()
                .contains("shape this release does not know"),
            "{name}: {report}"
        );
        assert!(codex.writes().is_empty(), "{name}");
    }
}

/// T5: a hook list whose hash is not exactly two parts refuses.
#[test]
fn a_listed_hash_that_is_not_exactly_two_parts_refuses() {
    type Form = fn(&str) -> String;
    let forms: [(&str, Form); 3] = [
        ("declaration only", |c| {
            c.split_once('/').unwrap().0.to_owned()
        }),
        ("three parts", |c| format!("{c}/sha256:{}", "1".repeat(64))),
        ("upper case", |c| c.to_uppercase()),
    ];
    for (name, form) in forms {
        let world = World::new();
        let mut codex = approved_host(&world);
        let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
        install(&world, RELEASE);
        let mut rewritten = Rewrite {
            codex: &mut codex,
            current: Box::new(form),
            race: false,
        };
        let report = finish_with(&world, &mut rewritten, prepared, &pinned());
        assert_eq!(report["state"], REFUSED, "{name}: {report}");
        assert!(codex.writes().is_empty(), "{name}");
    }
}

/// T6: a configuration that changed while the update worked is not
/// written; the update says to rerun.
#[test]
fn a_concurrent_configuration_change_leaves_everything_unchanged() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    let before = codex.user.clone();
    let mut racing = Rewrite {
        codex: &mut codex,
        current: Box::new(str::to_owned),
        race: true,
    };
    let report = finish_with(&world, &mut racing, prepared, &pinned());
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("rerun pseudolife-mcp update"),
        "{report}"
    );
    assert_eq!(codex.user, before);
    assert!(consent::pending_path(&world.home).is_file());
}

/// T8: a copy whose release.json names another release is not this
/// update's bundle.
#[test]
fn a_copy_of_another_release_is_refused() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    // The pin reported this release, but the copy is an older one.
    install(&world, "0.29.5");
    let report = finish_with(&world, &mut codex, prepared, &pinned());
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("names 0.29.5, not 0.30.0"),
        "{report}"
    );
    assert!(codex.writes().is_empty());
}

/// Retry, and T8: a run that moved the copy but could not finish is
/// completed by a rerun for the same release; an entry left by another
/// release's run is removed and never honoured.
#[test]
fn a_rerun_for_the_same_release_finishes_and_another_releases_entry_is_ignored() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    // The first run's finish never happened (Codex unreachable, a crash).
    drop(prepared);
    assert!(consent::pending_path(&world.home).is_file());
    // A rerun: the copy is already this release, so its approvals are stale
    // for it, but the retry entry carries them.
    let rerun = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    let report = finish_with(&world, &mut codex, rerun, &pinned());
    assert_eq!(report["state"], REAPPROVED, "{report}");
    assert!(!consent::pending_path(&world.home).exists());

    // The same leftover, but for another release: not honoured.
    let world = World::new();
    let mut codex = approved_host(&world);
    let old = bundle_hash(&world.installed()).unwrap();
    install(&world, RELEASE);
    consent::write_pending(
        &world.home,
        &Pending {
            release: "0.29.9".into(),
            old_bundle: old,
            keys: vec![(key("session_start"), declaration('a'))],
        },
    )
    .unwrap();
    let report = done(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    assert_eq!(report["state"], NOTHING_APPROVED, "{report}");
    assert!(!consent::pending_path(&world.home).exists());
    assert!(codex.writes().is_empty());
}

/// Best effort: a release that cannot be fetched refuses with its cause and
/// the fix and leaves no clone behind, but keeps the retry entry, so that a
/// rerun can finish once the pin has moved the copy anyway.
#[test]
fn a_fetch_that_fails_refuses_and_cleans_up() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let fetch = |_: &str, _: &str, dest: &Path| -> Result<(), String> {
        std::fs::create_dir_all(dest).unwrap();
        std::fs::write(dest.join("partial"), "x").unwrap();
        Err("git timed out after 120 s".into())
    };
    let report = done(prepare_with(&world, &mut codex, Some(UA), &fetch));
    assert_eq!(report["state"], REFUSED, "{report}");
    let detail = report["detail"].as_str().unwrap();
    assert!(detail.contains("git timed out after 120 s"), "{detail}");
    assert!(
        detail.contains("rerun pseudolife-mcp update --clients-only --tag 0.30.0"),
        "{detail}"
    );
    assert!(!world.scratch.join("release").exists());
    assert!(consent::pending_path(&world.home).is_file());
    // The pin moves the copy anyway; once git works the rerun finishes.
    install(&world, RELEASE);
    let rerun = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    let report = finish_with(&world, &mut codex, rerun, &pinned());
    assert_eq!(report["state"], REAPPROVED, "{report}");
}

/// T7: a rerun whose marketplace already follows the release and whose
/// copy is that release, with the handlers approved for it, fetches
/// nothing and writes nothing; one that still owes the approval (a retry
/// entry for this release) goes on to finish it.
#[test]
fn a_settled_rerun_with_current_approvals_fetches_nothing() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let no_fetch =
        |_: &str, _: &str, _: &Path| -> Result<(), String> { panic!("fetched on a settled rerun") };
    let before = futures::executor::block_on(prepare(
        &mut codex,
        &world.home,
        &world.cwd,
        RELEASE,
        Some(UA),
        &world.scratch,
        &no_fetch,
        true,
    ));
    let report = done(before);
    assert_eq!(report["state"], CURRENT, "{report}");
    assert!(codex.writes().is_empty());

    // Near-miss: settled, but the approvals are for the copy before and a
    // retry entry for this release says the last run did not finish.
    let world = World::new();
    let mut codex = approved_host(&world);
    let first = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    drop(first);
    let rerun = ready(futures::executor::block_on(prepare(
        &mut codex,
        &world.home,
        &world.cwd,
        RELEASE,
        Some(UA),
        &world.scratch,
        &fetch_ok,
        true,
    )));
    let current = json!({"state": "current", "ref": "v0.30.0"});
    assert_eq!(
        finish_with(&world, &mut codex, rerun, &current)["state"],
        REAPPROVED
    );
}

/// The release clone always fetches this repository's canonical URL, for
/// every spelling of it Codex may record (`owner/repo` is no URL git can
/// clone; a relative path would even clone a local folder).
#[test]
fn the_release_clone_fetches_the_canonical_url_for_every_spelling() {
    for spelling in [
        "Pseudogiant-xr/Pseudolife-MCP",
        "https://github.com/Pseudogiant-xr/Pseudolife-MCP",
        "https://github.com/pseudogiant-xr/pseudolife-mcp.git/",
    ] {
        assert!(marketplace::is_ours(spelling), "{spelling}");
        let world = World::new();
        let mut codex = approved_host(&world);
        codex.user["marketplaces"]["pseudolife-mcp"]["source"] = json!(spelling);
        let seen = std::sync::Mutex::new(String::new());
        let fetch = |source: &str, tag: &str, dest: &Path| -> Result<(), String> {
            *seen.lock().unwrap() = source.to_owned();
            fetch_ok(source, tag, dest)
        };
        ready(prepare_with(&world, &mut codex, Some(UA), &fetch));
        assert_eq!(*seen.lock().unwrap(), SOURCE, "{spelling}");
    }
}

/// Every handler switched off: nothing to carry and nothing to nag about.
#[test]
fn a_host_with_every_handler_switched_off_is_left_quietly() {
    let world = World::new();
    let mut codex = approved_host(&world);
    for event in ["session_start", "user_prompt_submit"] {
        codex.user["hooks"]["state"][key(event)] = json!({"enabled": false});
    }
    let report = done(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    assert_eq!(report["state"], DISABLED, "{report}");
    assert!(codex.writes().is_empty());
}

/// A handler approved before that this release no longer has under that
/// key is not "already covered": the line says it waits.
#[test]
fn a_handler_the_release_no_longer_lists_is_not_reported_as_covered() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    // The release renumbered both groups: neither key is listed any more.
    for hook in &mut codex.hooks {
        let renamed = hook["key"].as_str().unwrap().replace(":0:0", ":1:0");
        hook["key"] = json!(renamed);
    }
    let report = finish_with(&world, &mut codex, prepared, &pinned());
    assert_eq!(report["state"], NOTHING_APPROVED, "{report}");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("2 handler(s) are new or changed"),
        "{report}"
    );
    assert!(codex.writes().is_empty());
}

/// T1: a no recorded while the update worked wins over the yes it started
/// with; nothing is written.
#[test]
fn a_no_recorded_during_the_update_stops_the_write() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    consent::write(&world.home, Consent::No).unwrap();
    let before = codex.user.clone();
    let report = finish_with(&world, &mut codex, prepared, &pinned());
    assert_eq!(report["state"], OFF, "{report}");
    assert!(codex.writes().is_empty());
    assert_eq!(codex.user, before);
}

/// T3: an approval the user changed while the update worked (in /hooks,
/// say) is theirs: nothing is written over it. Both a readable approval
/// for another declaration and one in a shape this release cannot read
/// count as changed.
#[test]
fn an_approval_changed_during_the_update_is_left_to_the_user() {
    for (case, changed) in [
        ("another declaration", json!(declaration('7'))),
        ("an unreadable value", json!("not a hash")),
    ] {
        let world = World::new();
        let mut codex = approved_host(&world);
        let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
        install(&world, RELEASE);
        codex.user["hooks"]["state"][key("session_start")]["trusted_hash"] = changed;
        let before = codex.user.clone();
        let report = finish_with(&world, &mut codex, prepared, &pinned());
        assert_eq!(report["state"], REFUSED, "{case}: {report}");
        assert!(
            report["detail"]
                .as_str()
                .unwrap()
                .contains("changed while the update worked"),
            "{case}: {report}"
        );
        assert!(codex.writes().is_empty(), "{case}");
        assert_eq!(codex.user, before, "{case}");
    }
}

/// Codex that stops answering after the write: the line says the approval
/// was written and where the earlier config.toml is, not that nothing was.
struct NoConfirm<'a> {
    codex: &'a mut FakeCodex,
}

impl Rpc for NoConfirm<'_> {
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, SetupError> {
        if method == "hooks/list" && !self.codex.writes().is_empty() {
            return Err(SetupError::rejected("fixture: Codex went away"));
        }
        self.codex.call(method, params)
    }
}

#[test]
fn a_write_codex_does_not_confirm_says_it_was_written() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    let mut silent = NoConfirm { codex: &mut codex };
    let report = finish_with(&world, &mut silent, prepared, &pinned());
    assert_eq!(report["state"], REFUSED, "{report}");
    let detail = report["detail"].as_str().unwrap();
    assert!(
        detail.contains("the update wrote the approval of 2"),
        "{detail}"
    );
    assert!(detail.contains("the earlier config.toml is at"), "{detail}");
    // It could not be read: the line says so, not that Codex denied it.
    assert!(
        detail.contains("hook list could not be read to confirm it (fixture: Codex went away)"),
        "{detail}"
    );
    assert!(
        !detail.contains("does not report them approved"),
        "{detail}"
    );
    assert_eq!(codex.writes().len(), 1);

    // Read, but not approved: that is what the line says.
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    let mut listing = Listing {
        codex: &mut codex,
        edit: |hooks| {
            for hook in hooks.iter_mut() {
                hook["trustStatus"] = json!("modified");
            }
        },
        after_write: true,
    };
    let report = finish_with(&world, &mut listing, prepared, &pinned());
    assert_eq!(report["state"], REFUSED, "{report}");
    let detail = report["detail"].as_str().unwrap();
    assert!(
        detail.contains("Codex does not report them approved"),
        "{detail}"
    );
    assert!(!detail.contains("could not be read"), "{detail}");
}

/// Edits the hooks `hooks/list` reports, on every call or, with
/// `after_write`, only once a write was made.
struct Listing<'a> {
    codex: &'a mut FakeCodex,
    edit: fn(&mut Vec<Value>),
    after_write: bool,
}

impl Rpc for Listing<'_> {
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, SetupError> {
        let mut result = self.codex.call(method, params)?;
        if method == "hooks/list"
            && (!self.after_write || !self.codex.writes().is_empty())
            && let Some(hooks) = result["data"][0]["hooks"].as_array_mut()
        {
            (self.edit)(hooks);
        }
        Ok(result)
    }
}

/// T7: after the update Codex lists no PseudoLife hook (the plugin off,
/// removed or not loaded). Nothing is in /hooks to approve, so the line
/// does not send the user there; the retry entry stays, and the rerun it
/// names finishes once the hooks are listed again.
#[test]
fn a_copy_codex_lists_no_hooks_for_names_a_fix_that_works() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    let mut listing = Listing {
        codex: &mut codex,
        edit: |hooks| hooks.retain(|hook| !hook["key"].as_str().unwrap_or("").starts_with(PLUGIN)),
        after_write: false,
    };
    let report = finish_with(&world, &mut listing, prepared, &pinned());
    assert_eq!(report["state"], REFUSED, "{report}");
    let detail = report["detail"].as_str().unwrap();
    assert!(detail.contains("lists no PseudoLife hooks"), "{detail}");
    // What was seen and the next step, with no cause asserted.
    assert!(
        detail.contains(
            "there is nothing to approve now (the plugin may be off, removed or not loaded in Codex); once Codex lists its hooks again, rerun"
        ),
        "{detail}"
    );
    assert!(
        !detail.contains("while the PseudoLife plugin is"),
        "{detail}"
    );
    assert!(!detail.contains(APPROVE_ONCE), "{detail}");
    assert!(
        detail.ends_with("rerun pseudolife-mcp update --clients-only --tag 0.30.0"),
        "{detail}"
    );
    assert!(consent::pending_path(&world.home).is_file());
    assert!(codex.writes().is_empty());
    // Listed again: the rerun finishes from the entry.
    let rerun = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    let report = finish_with(&world, &mut codex, rerun, &pinned());
    assert_eq!(report["state"], REAPPROVED, "{report}");
}

/// A settled rerun with a retry entry still owed finishes it, even after
/// the user approved one handler by hand meanwhile; the entry is not
/// dropped because one approval is current.
#[test]
fn a_settled_rerun_finishes_what_a_retry_entry_still_owes() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let first = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    drop(first);
    // The user approves session_start in /hooks for the new copy.
    let now = bundle_hash(&world.installed()).unwrap();
    codex.user["hooks"]["state"][key("session_start")] =
        json!({"trusted_hash": declaration('a'), "trusted_content_hash": now});
    let rerun = ready(futures::executor::block_on(prepare(
        &mut codex,
        &world.home,
        &world.cwd,
        RELEASE,
        Some(UA),
        &world.scratch,
        &fetch_ok,
        true,
    )));
    let current = json!({"state": "current", "ref": "v0.30.0"});
    let report = finish_with(&world, &mut codex, rerun, &current);
    assert_eq!(report["state"], REAPPROVED, "{report}");
    assert_eq!(report["count"], 1, "{report}");
    assert_eq!(trust_of(&mut codex, &key("user_prompt_submit")), "trusted");
}

/// Fails one method with `error` (a correlated refusal is
/// `SetupError::rejected`; a lost or timed-out answer is not), calling
/// Codex first when `after` is set, as when Codex saved the write but its
/// answer was lost.
struct Failing<'a> {
    codex: &'a mut FakeCodex,
    method: &'static str,
    error: SetupError,
    after: bool,
}

impl Rpc for Failing<'_> {
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, SetupError> {
        if method != self.method {
            return self.codex.call(method, params);
        }
        if self.after {
            self.codex.call(method, params)?;
        }
        Err(self.error.clone())
    }
}

/// T7: a refusal names a rerun only where a retry entry exists for it to
/// finish from, and that rerun names the release this run installed; before
/// the entry it names the approval the user can give.
#[test]
fn a_rerun_is_named_only_where_a_retry_entry_exists() {
    let rerun_line = "rerun pseudolife-mcp update --clients-only --tag 0.30.0";
    // Codex's configuration unreadable before the entry is written.
    let world = World::new();
    let mut codex = approved_host(&world);
    let mut failing = Failing {
        codex: &mut codex,
        method: "config/read",
        error: SetupError("fixture: no answer"),
        after: false,
    };
    let report = done(prepare_with(&world, &mut failing, Some(UA), &fetch_ok));
    let detail = report["detail"].as_str().unwrap();
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(detail.contains(APPROVE_ONCE), "{detail}");
    assert!(!detail.contains("rerun pseudolife-mcp"), "{detail}");
    assert!(!consent::pending_path(&world.home).exists());

    // The entry itself cannot be written.
    let world = World::new();
    let mut codex = approved_host(&world);
    std::fs::create_dir_all(consent::pending_path(&world.home)).unwrap();
    let report = done(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    let detail = report["detail"].as_str().unwrap();
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(detail.contains(APPROVE_ONCE), "{detail}");
    assert!(!detail.contains("rerun pseudolife-mcp"), "{detail}");

    // After the entry: the hook list unreadable, the pin not at the release.
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    let mut failing = Failing {
        codex: &mut codex,
        method: "hooks/list",
        error: SetupError("fixture: no answer"),
        after: false,
    };
    let report = finish_with(&world, &mut failing, prepared, &pinned());
    let detail = report["detail"].as_str().unwrap();
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(detail.contains("hook list could not be read"), "{detail}");
    assert!(detail.ends_with(rerun_line), "{detail}");
    assert!(consent::pending_path(&world.home).is_file());
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    let failed = json!({"state": "failed", "detail": "fixture"});
    let report = finish_with(&world, &mut codex, prepared, &failed);
    assert!(
        report["detail"].as_str().unwrap().ends_with(rerun_line),
        "{report}"
    );
}

/// T6/T7: a write Codex refused, or that was rolled back, leaves the file as
/// it was and says so; one whose answer was lost says the outcome is
/// unknown, where the earlier file is, and what to check, and keeps the
/// retry entry, whose rerun then reports what happened.
#[test]
fn a_write_whose_outcome_is_unknown_is_not_reported_as_unchanged() {
    // Codex refused the write.
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    codex.reject_writes = true;
    let before = codex.user.clone();
    let report = finish_with(&world, &mut codex, prepared, &pinned());
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("Codex's configuration was not changed"),
        "{report}"
    );
    assert_eq!(codex.user, before);

    // The answer timed out and Codex had not saved the write.
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    let mut lost = Failing {
        codex: &mut codex,
        method: "config/batchWrite",
        error: SetupError("fixture: the answer timed out"),
        after: false,
    };
    let report = finish_with(&world, &mut lost, prepared, &pinned());
    let detail = report["detail"].as_str().unwrap();
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(
        detail.contains("could not confirm whether Codex saved the approval of 2"),
        "{detail}"
    );
    assert!(detail.contains("the earlier config.toml is at"), "{detail}");
    assert!(!detail.contains("was not changed"), "{detail}");
    assert!(consent::pending_path(&world.home).is_file());
    // The rerun finds the approvals still owed and writes them.
    let rerun = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    assert_eq!(
        finish_with(&world, &mut codex, rerun, &pinned())["state"],
        REAPPROVED
    );

    // The answer was lost after Codex saved the write.
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    let mut saved = Failing {
        codex: &mut codex,
        method: "config/batchWrite",
        error: SetupError("fixture: the answer was lost"),
        after: true,
    };
    let report = finish_with(&world, &mut saved, prepared, &pinned());
    let detail = report["detail"].as_str().unwrap();
    assert!(
        detail.contains("could not confirm whether Codex saved"),
        "{detail}"
    );
    assert_eq!(trust_of(&mut codex, &key("session_start")), "trusted");
    // The rerun reports the approvals as current, not "nothing approved",
    // and drops the entry.
    let settled = done(futures::executor::block_on(prepare(
        &mut codex,
        &world.home,
        &world.cwd,
        RELEASE,
        Some(UA),
        &world.scratch,
        &fetch_ok,
        true,
    )));
    assert_eq!(settled["state"], CURRENT, "{settled}");
    assert!(!consent::pending_path(&world.home).exists());
}

/// T4: the pin's outcome is decided before a second Codex starts: a
/// marketplace left as the user set it, or absent, has nothing to approve
/// and drops the retry entry; a failed pin or another tag refuses and keeps
/// it; a marketplace on this release's tag goes on.
#[test]
fn the_pin_outcome_decides_before_finish_starts() {
    let world = World::new();
    let prepared = Prepared::stand_in(RELEASE, &world.scratch);
    for (pin, state, kept) in [
        (
            json!({"state": "left", "detail": "x"}),
            Some(NOT_PINNED),
            false,
        ),
        (
            json!({"state": "absent", "detail": "x"}),
            Some(NOT_PINNED),
            false,
        ),
        (
            json!({"state": "failed", "detail": "x"}),
            Some(REFUSED),
            true,
        ),
        (
            json!({"state": "pinned", "ref": "v0.29.0"}),
            Some(REFUSED),
            true,
        ),
        (json!({"state": "current", "ref": "v0.30.0"}), None, true),
        (pinned(), None, true),
    ] {
        consent::write_pending(
            &world.home,
            &Pending {
                release: RELEASE.into(),
                old_bundle: declaration('c'),
                keys: vec![(key("session_start"), declaration('a'))],
            },
        )
        .unwrap();
        let report = check_pin(&world.home, &prepared, &pin);
        assert_eq!(
            report.as_ref().map(|r| r["state"].as_str().unwrap()),
            state,
            "{pin}"
        );
        assert_eq!(consent::pending_path(&world.home).is_file(), kept, "{pin}");
    }
}

/// T5 without a version ceiling: a newer Codex that keeps the record shape
/// but changes what a hash means is refused by the hash comparison, and one
/// that adds a field to an approval entry by the exact shape.
#[test]
fn a_newer_codex_that_changes_the_meaning_of_its_records_is_refused() {
    let newer = Some("pseudolife_hook_setup/9.0.0 (Linux)");
    // The bundle hashed another way: Codex's hash and ours differ.
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, newer, &fetch_ok));
    install(&world, RELEASE);
    let mut other_hash = Rewrite {
        codex: &mut codex,
        current: Box::new(|current| {
            let (declaration, content) = current.split_once('/').unwrap();
            let digest = format!("{:x}", Sha256::digest(content.as_bytes()));
            format!("{declaration}/sha256:{digest}")
        }),
        race: false,
    };
    let report = finish_with(&world, &mut other_hash, prepared, &pinned());
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("its hash differs from the one Codex reports"),
        "{report}"
    );
    assert!(codex.writes().is_empty());
    // An approval entry with a field this release does not know.
    let world = World::new();
    let mut codex = approved_host(&world);
    codex.user["hooks"]["state"][key("session_start")]["scope"] = json!("plugin");
    let report = done(prepare_with(&world, &mut codex, newer, &fetch_ok));
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(codex.writes().is_empty());
    // Near-miss: the same newer Codex with records as this release knows them.
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, newer, &fetch_ok));
    install(&world, RELEASE);
    assert_eq!(
        finish_with(&world, &mut codex, prepared, &pinned())["state"],
        REAPPROVED
    );
}

/// T2: hooks listed from more than one plugin copy are refused.
#[test]
fn hooks_listed_from_two_copies_are_refused() {
    let world = World::new();
    let mut codex = approved_host(&world);
    let prepared = ready(prepare_with(&world, &mut codex, Some(UA), &fetch_ok));
    install(&world, RELEASE);
    let other = world.home.join("elsewhere/plugin");
    std::fs::create_dir_all(other.join("hooks")).unwrap();
    std::fs::copy(
        world.installed().join("hooks/hooks.json"),
        other.join("hooks/hooks.json"),
    )
    .unwrap();
    codex.hooks[1]["sourcePath"] = json!(other.join("hooks/hooks.json"));
    let report = finish_with(&world, &mut codex, prepared, &pinned());
    assert_eq!(report["state"], REFUSED, "{report}");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("more than one copy"),
        "{report}"
    );
    assert!(codex.writes().is_empty());
}

/// T8, a downgrade the user asked for (`update --tag <older>`; allowed by
/// the maintainer's ruling of 12 December 2026): the older release's copy
/// gets the handlers approved before it under the same checks, so only an
/// unchanged command is approved and only for a copy equal to that tag's
/// clone; a copy that is not the older release is still refused.
#[test]
fn a_downgrade_reapproves_under_the_same_checks() {
    let older = "0.28.1";
    let run = |world: &World, codex: &mut FakeCodex, installs: &str| -> Value {
        let prepared = ready(futures::executor::block_on(prepare(
            codex,
            &world.home,
            &world.cwd,
            older,
            Some(UA),
            &world.scratch,
            &fetch_ok,
            false,
        )));
        install(world, installs);
        let pin = json!({"state": "pinned", "ref": format!("v{older}")});
        finish_with(world, codex, prepared, &pin)
    };
    let world = World::new();
    let mut codex = approved_host(&world);
    let report = run(&world, &mut codex, older);
    assert_eq!(report["state"], REAPPROVED, "{report}");
    assert_eq!(report["release"], older, "{report}");
    assert_eq!(trust_of(&mut codex, &key("session_start")), "trusted");
    // Near-miss refused: the copy Codex installed is not the older release.
    let world = World::new();
    let mut codex = approved_host(&world);
    let before = codex.user.clone();
    let report = run(&world, &mut codex, RELEASE);
    assert_eq!(report["state"], REFUSED, "{report}");
    assert_eq!(codex.user, before);
}
