use super::*;

#[test]
fn direct_client_failure_reports_daemon_success_only_after_a_deploy() {
    for (clients_only, tier, deployed) in [
        (true, "docker", false),
        (false, "client", false),
        (true, "client", false),
        (false, "docker", true),
    ] {
        let mut update = Update::new(Options {
            as_json: true,
            clients_only,
            ..Options::default()
        });
        update.report.tier = tier.into();
        update.finish_client_steps(json!({
            "ok": false,
            "codex": {"state": "failed", "detail": "Restore the link target"}
        }));
        assert!(!update.report.ok);
        assert_eq!(update.report.exit_code, 5);
        let warning = &update.report.steps[0];
        assert!(warning.contains("a client-side step failed"));
        assert_eq!(
            warning.contains("the daemon update itself succeeded"),
            deployed
        );
        assert_eq!(
            update.report.clients.unwrap()["codex"]["detail"],
            "Restore the link target"
        );
    }
}

#[test]
fn a_client_update_only_reports_a_missing_bank_when_docker_confirmed_it() {
    use crate::cli::restore_cli::keeper::Done;
    let mut update = Update::new(Options {
        as_json: true,
        ..Options::default()
    });
    update.keep_volumes = |skip| skip.map(Done::unchanged);
    update.protect_volumes(false);
    update.no_container.set(true);
    update.protect_volumes(false);
    assert_eq!(
        update.report.steps,
        [
            "Bank volumes: this client update skipped volume protection",
            "Bank volumes: no bank was found in the Docker engine selected for this update"
        ]
    );
}

#[test]
fn an_update_protects_the_volumes_and_never_fails_for_it() {
    use crate::cli::restore_cli::keeper::Done;
    let run = |options: Options, handed: bool, keep_volumes: KeepVolumes| {
        let mut update = Update::new(Options {
            as_json: true,
            ..options
        });
        update.report.mode = "release".into();
        update.report.target = Some("9.9.9".into());
        update.clients_handed = handed;
        update.keep_volumes = keep_volumes;
        update.protect_volumes(true);
        assert!(update.report.ok);
        assert_eq!(update.report.exit_code, 0);
        update.report.steps
    };
    let now: KeepVolumes = |_| {
        Some(Done {
            changed: true,
            ..Done::unchanged("now")
        })
    };
    let already: KeepVolumes = |_| Some(Done::unchanged("already"));
    let failed: KeepVolumes = |_| {
        Some(Done {
            failed: true,
            ..Done::unchanged("NOT protected")
        })
    };
    let plain = Options::default;
    assert_eq!(run(plain(), false, now), ["now"]);
    assert_eq!(run(plain(), false, already), ["already"]);
    assert_eq!(run(plain(), false, failed), ["WARNING: NOT protected"]);
    assert!(run(plain(), false, |_| None).is_empty());
    // The release that ran the client steps has looked too: only news.
    assert!(run(plain(), true, already).is_empty());
    assert_eq!(run(plain(), true, now), ["now"]);
    assert_eq!(run(plain(), true, failed), ["WARNING: NOT protected"]);
    let clients_only = || Options {
        clients_only: true,
        ..Options::default()
    };
    assert!(run(clients_only(), false, now).is_empty());
    // An older release's update hands its client steps to this one.
    let mut child = clients_only();
    child.handoff.from = Some("4711".into());
    assert_eq!(run(child, false, now), ["now"]);
}

#[test]
fn an_update_reports_the_daily_backup_and_never_fails_for_it() {
    use crate::cli::backup::job::SetUp;
    let run = |options: Options, handed: bool, set_up| {
        let mut update = Update::new(Options {
            as_json: true,
            ..options
        });
        update.report.mode = "release".into();
        update.report.target = Some("9.9.9".into());
        update.clients_handed = handed;
        update.backup_job.set_up = set_up;
        update.daily_backup(None);
        assert!(update.report.ok);
        assert_eq!(update.report.exit_code, 0);
        update.report.steps
    };
    let on: fn(Option<u64>) -> SetUp = |_| SetUp {
        text: "on\nlinger".into(),
        failed: false,
    };
    let already: fn(Option<u64>) -> SetUp = |_| SetUp {
        text: "already on".into(),
        failed: false,
    };
    let failed: fn(Option<u64>) -> SetUp = |_| SetUp {
        text: "NOT set up".into(),
        failed: true,
    };
    let plain = Options::default;
    assert_eq!(run(plain(), false, on), ["on", "linger"]);
    assert_eq!(run(plain(), false, already), ["already on"]);
    assert_eq!(run(plain(), false, failed), ["WARNING: NOT set up"]);
    // The release that ran the client steps did this one too.
    assert!(run(plain(), true, on).is_empty());
    let clients_only = || Options {
        clients_only: true,
        ..Options::default()
    };
    // After a --daemon-only update this is the command that brings a client
    // that can run the job, so it sets the job up too.
    assert_eq!(run(clients_only(), false, on), ["on", "linger"]);
    assert!(run(clients_only(), true, on).is_empty());
    // An older release's update hands its client steps to this one.
    let mut child = clients_only();
    child.handoff.from = Some("4711".into());
    assert_eq!(run(child, false, on), ["on", "linger"]);
}

#[test]
fn client_update_uses_the_private_saved_origin_without_a_local_daemon() {
    use crate::setup::codex;
    let home = seams::private_scratch("client-origin").unwrap();
    fs::create_dir(home.join("pseudolife")).unwrap();
    let path = codex::connection_path(&home);
    let remote = "https://fixture.example";
    let bytes = codex::connection_bytes(remote, "unused");
    crate::board::state::create(&path)
        .unwrap()
        .file
        .write_all(&bytes)
        .unwrap();
    for reason in ["No such object", "engine unavailable"] {
        let mut update = Update::new(Options {
            clients_only: true,
            origin: options::Origin::Default,
            daemon_url: crate::daemon_url::DEFAULT_URL.into(),
            ..Options::default()
        });
        update.docker = "docker-fixture".into();
        update.command_script = Some(Box::new(move |_| (1, reason.into())));
        assert_eq!(
            update.release_tier(Some(home.as_os_str())).unwrap(),
            "client"
        );
        assert_eq!(update.o.daemon_url, remote);
        assert_eq!(update.o.origin, options::Origin::Saved);
    }
    assert_eq!(fs::read(path).unwrap(), bytes);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn saved_handoff_keeps_the_parent_url_and_never_reclassifies_the_client() {
    let mut update = Update::new(
        Options::parse(vec![
            "--clients-only".into(),
            "--daemon-url=https://selected.example".into(),
        ])
        .unwrap(),
    );
    update.o.handoff = clients::handoff::inherited(Some("42".into()), None, Some("1".into()));
    update.docker = "docker-fixture".into();
    update.command_script = Some(Box::new(|_| panic!("unexpected Docker probe")));
    assert_eq!(update.release_tier(None).unwrap(), "client");
    assert_eq!(update.o.daemon_url, "https://selected.example");
    assert_eq!(update.o.origin, options::Origin::Saved);
}

#[test]
fn relative_codex_home_without_a_connection_keeps_the_default_client() {
    let mut update = Update::new(Options {
        clients_only: true,
        origin: options::Origin::Default,
        daemon_url: crate::daemon_url::DEFAULT_URL.into(),
        ..Options::default()
    });
    update.docker = "docker-fixture".into();
    update.command_script = Some(Box::new(|_| (1, "No such object".into())));
    let profile = OsString::from(format!(".codex-{}", uuid::Uuid::new_v4()));
    assert_eq!(
        update_home(Some(&profile)).unwrap(),
        std::env::current_dir().unwrap().join(&profile)
    );
    assert_eq!(update.release_tier(Some(&profile)).unwrap(), "client");
    assert_eq!(update.o.origin, options::Origin::Default);
}

#[cfg(unix)]
#[test]
fn private_profile_links_must_be_trusted_before_selecting_the_daemon() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = seams::private_scratch("profile-link").unwrap();
    let home = root.join("profile");
    let links = root.join("links");
    let link = links.join("current");
    fs::create_dir_all(home.join("pseudolife")).unwrap();
    fs::create_dir(&links).unwrap();
    symlink(&home, &link).unwrap();
    let remote = "https://selected.example";
    crate::board::state::create(&crate::setup::codex::connection_path(&home))
        .unwrap()
        .file
        .write_all(&crate::setup::codex::connection_bytes(remote, ""))
        .unwrap();
    let mut update = Update::new(Options {
        clients_only: true,
        origin: options::Origin::Default,
        daemon_url: crate::daemon_url::DEFAULT_URL.into(),
        ..Options::default()
    });
    update.docker = "docker-fixture".into();
    update.command_script = Some(Box::new(|_| (1, "No such object".into())));
    fs::set_permissions(&links, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(update.release_tier(Some(link.as_os_str())).is_err());
    assert_eq!(update.o.origin, options::Origin::Default);
    fs::set_permissions(&links, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(update_home(Some(link.as_os_str())).unwrap(), link);
    let away = root.join("away");
    fs::rename(&home, &away).unwrap();
    for broken in [&link, &link.join("nested")] {
        let error = update.release_tier(Some(broken.as_os_str())).unwrap_err();
        assert!(error.message.contains("--daemon-url"));
        assert_eq!(update.o.origin, options::Origin::Default);
    }
    fs::rename(&away, &home).unwrap();
    let profile = root.join("other");
    fs::create_dir(&profile).unwrap();
    symlink(&away, profile.join("pseudolife")).unwrap();
    assert!(update.release_tier(Some(profile.as_os_str())).is_err());
    assert_eq!(
        update.release_tier(Some(link.as_os_str())).unwrap(),
        "client"
    );
    assert_eq!(update.o.daemon_url, remote);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_unavailable_engine_still_blocks_an_implicit_local_update() {
    use crate::setup::codex;
    let home = seams::private_scratch("client-local").unwrap();
    let mut update = Update::new(Options {
        clients_only: true,
        origin: options::Origin::Default,
        daemon_url: crate::daemon_url::DEFAULT_URL.into(),
        ..Options::default()
    });
    update.docker = "docker-fixture".into();
    update.command_script = Some(Box::new(|_| (1, "engine unavailable".into())));
    assert!(update.release_tier(Some(home.as_os_str())).is_err());
    fs::create_dir(home.join("pseudolife")).unwrap();
    crate::board::state::create(&codex::connection_path(&home))
        .unwrap()
        .file
        .write_all(&codex::connection_bytes("http://[::1]:9876", ""))
        .unwrap();
    assert!(
        update
            .release_tier(Some(home.as_os_str()))
            .unwrap_err()
            .message
            .contains("start Docker")
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn client_origin_never_displaces_local_or_explicit_authority() {
    let home = seams::private_scratch("client-origin").unwrap();
    fs::create_dir(home.join("pseudolife")).unwrap();
    let path = crate::setup::codex::connection_path(&home);
    crate::board::state::create(&path)
        .unwrap()
        .file
        .write_all(b"invalid")
        .unwrap();
    let mut update = Update::new(Options {
        clients_only: true,
        origin: options::Origin::Default,
        daemon_url: crate::daemon_url::DEFAULT_URL.into(),
        ..Options::default()
    });
    update.docker = "docker-fixture".into();
    update.command_script = Some(Box::new(|_| (0, "container".into())));
    assert_eq!(
        update.release_tier(Some(home.as_os_str())).unwrap(),
        "docker"
    );
    update.command_script = Some(Box::new(|_| (1, "No such object".into())));
    assert!(
        update
            .release_tier(Some(home.as_os_str()))
            .unwrap_err()
            .message
            .contains("--daemon-url")
    );
    update.o.clients_only = false;
    assert_eq!(
        update.release_tier(Some(home.as_os_str())).unwrap(),
        "client"
    );
    for url in [crate::daemon_url::DEFAULT_URL, "https://explicit.example"] {
        update.o = Options::parse(vec![
            "--clients-only".into(),
            format!("--daemon-url={url}").into(),
        ])
        .unwrap();
        assert_eq!(
            update.release_tier(Some(home.as_os_str())).unwrap(),
            "client"
        );
        assert_eq!(update.o.daemon_url, url);
    }
    fs::remove_dir_all(home).unwrap();
}

fn github_release() -> Value {
    let names = [
        "RELEASE-READY.json",
        "SHA256SUMS",
        "pseudolife-compose-0.25.0.tar.gz",
        "pseudolife-mcp-0.25.0-x86_64-unknown-linux-gnu.tar.gz",
        "pseudolife-mcp-0.25.0-aarch64-unknown-linux-gnu.tar.gz",
        "pseudolife-mcp-0.25.0-x86_64-apple-darwin.tar.gz",
        "pseudolife-mcp-0.25.0-aarch64-apple-darwin.tar.gz",
        "pseudolife-mcp-0.25.0-x86_64-pc-windows-msvc.zip",
    ];
    json!({
        "tag_name": "v0.25.0", "draft": false, "prerelease": false,
        "assets": names.map(|name| json!({"name": name, "state": "uploaded", "size": 100}))
    })
}

#[tokio::test]
async fn github_discovery_requires_one_uploaded_nonempty_ready_marker() {
    let complete = github_release();
    let mut accepted = Vec::new();
    for condition in ["missing", "uploading", "duplicate", "empty"] {
        let mut data = complete.clone();
        let assets = data["assets"].as_array_mut().unwrap();
        assert_eq!(assets[0]["name"], "RELEASE-READY.json");
        match condition {
            "missing" => {
                assets.remove(0);
            }
            "uploading" => assets[0]["state"] = json!("starter"),
            "duplicate" => assets.push(assets[0].clone()),
            "empty" => assets[0]["size"] = json!(0),
            _ => unreachable!(),
        }
        if discovery_reply(200, data.to_string())
            .await
            .unwrap()
            .is_some()
        {
            accepted.push(condition);
        }
    }
    assert!(
        accepted.is_empty(),
        "accepted invalid ready markers: {accepted:?}"
    );
    assert_eq!(
        discovery_reply(200, complete.to_string())
            .await
            .unwrap()
            .as_deref(),
        Some("0.25.0")
    );
}

async fn discovery_reply(status: u16, body: String) -> Result<Option<String>> {
    discovery_reply_with_headers(status, body, &[]).await
}

async fn discovery_reply_with_headers(
    status: u16,
    body: String,
    headers: &[(&str, &str)],
) -> Result<Option<String>> {
    let mut response = http::Response::builder().status(status);
    for (name, value) in headers {
        response = response.header(*name, *value);
    }
    let response = response.body(body).unwrap();
    fetch_latest_with(&crate::http_client::builder().build().unwrap(), |_| async {
        Ok(response.into())
    })
    .await
}

#[tokio::test]
async fn github_discovery_redirect_names_a_published_tag_or_current_client() {
    for status in [301, 302, 304, 307, 308] {
        let error = discovery_reply(status, String::new()).await.unwrap_err();
        assert_eq!(error.exit_code, 2);
        assert!(error.message.contains(&format!("HTTP {status}")));
        assert!(error.message.contains("--tag"), "{error}");
        assert!(error.message.contains("current client"), "{error}");
    }
}

#[tokio::test]
async fn github_discovery_rejects_an_oversized_advertised_body() {
    let error = discovery_reply_with_headers(200, String::new(), &[("content-length", "1048577")])
        .await
        .unwrap_err();
    assert_eq!(error.exit_code, 2);
    assert!(error.message.contains("size limit"), "{error}");
}

#[tokio::test]
async fn github_discovery_bounds_a_body_that_never_finishes() {
    use futures::StreamExt;
    use std::time::Duration;

    for status in [200, 403] {
        // An unbounded reader reaches the pending tail instead of checking size.
        let stream = futures::stream::iter([vec![b' '; 600_000], vec![b' '; 600_000]])
            .map(Ok::<_, std::io::Error>)
            .chain(futures::stream::pending());
        let response = http::Response::builder()
            .status(status)
            .body(reqwest::Body::wrap_stream(stream))
            .unwrap();
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            fetch_latest_with(&crate::http_client::builder().build().unwrap(), |_| async {
                Ok(response.into())
            }),
        )
        .await
        .expect("discovery waited for the oversized body's end")
        .unwrap_err();
        assert_eq!(error.exit_code, 2);
        assert!(error.message.contains("size limit"), "{error}");
    }
}

#[test]
fn github_discovery_uses_the_daemons_complete_asset_rule() {
    fn predicate(source: &str) -> String {
        let source = source.replace("\r\n", "\n");
        let (_, function) = source.split_once("\nfn complete_assets(").unwrap();
        function.split_once("\n}").unwrap().0.to_owned()
    }
    let client = predicate(include_str!("mod.rs"));
    assert!(client.contains(r#""RELEASE-READY.json".to_owned()"#));
    assert_eq!(
        client,
        predicate(include_str!("../../../../daemon/src/release_check.rs")),
        "update the client and daemon asset acceptance rules together"
    );
}

#[test]
fn github_discovery_uses_the_daemons_release_tag_rule() {
    let client = include_str!("mod.rs").replace("\r\n", "\n");
    let daemon = include_str!("../../../../daemon/src/release_check.rs").replace("\r\n", "\n");
    let tag = r#"data["tag_name"].as_str().and_then(|s| s.strip_prefix('v'))"#;
    let compact = |source: &str| source.split_whitespace().collect::<String>();
    assert!(compact(&client).contains(&compact(tag)) && compact(&daemon).contains(&compact(tag)));
    // The daemon's shape check also permits letters and .+-. Its component
    // check below is what narrows the accepted version to digits and dots.
    let shape = daemon
        .split_once("fn version_shape(value: &str) -> bool {")
        .unwrap()
        .1
        .split_once("\n}")
        .unwrap()
        .0;
    assert_eq!(
        compact(shape),
        compact(
            r#"(1..=32).contains(&value.len()) && value.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))"#
        )
    );
    fn rejection_rule(source: &str) -> &str {
        let (_, tail) = source
            .split_once("let parts: Vec<_> = version.split('.').collect();\n")
            .unwrap();
        tail.split_once("\n    {").unwrap().0
    }
    assert_eq!(
        rejection_rule(&client),
        rejection_rule(&daemon).replace(
            "!version_shape(version)",
            "!(1..=32).contains(&version.len())"
        ),
    );
}

#[test]
fn github_discovery_routes_explicit_tags_and_unpinned_requests() {
    let mut update = Update::new(Options::parse(vec![]).unwrap());
    update.release_lookup = Some(Box::new(|| Ok(Some("0.25.0".into()))));
    assert_eq!(update.target_version().unwrap().as_deref(), Some("0.25.0"));
    update.o.tag = Some("0.24.0".into());
    update.release_lookup = Some(Box::new(|| panic!("a pinned update tried discovery")));
    assert_eq!(update.target_version().unwrap().as_deref(), Some("0.24.0"));
}

fn no_release_update() -> Update {
    let mut update = Update::new(Options::parse(vec![]).unwrap());
    update.o.as_json = true;
    update.release_lookup = Some(Box::new(|| Ok(None)));
    update
}

#[test]
fn github_discovery_check_exits_three_for_incomplete_release() {
    let mut update = no_release_update();
    assert_eq!(update.run_with(|update| update.check("client")), 3);
    assert_eq!(
        update.report.steps,
        [
            "no newer release with all native assets is published yet. Name a published release with --tag <version> to install it now."
        ]
    );
    assert!(update.report.target.is_none());
}

#[test]
fn github_discovery_release_does_not_deploy_an_incomplete_release() {
    let mut update = no_release_update();
    update.command_probe = Some(|args| {
        assert_eq!(args[0], "inspect");
        assert!(args.iter().any(|arg| arg.contains(".Config.Labels")));
        (0, "{}".into())
    });
    update.health_probe = Some(|| panic!("the update continued past release discovery"));
    update.deploy_release(None, None, None).unwrap();
    assert_eq!(update.report.steps, [NO_PUBLISHED_RELEASE]);
    assert!(update.report.target.is_none());
    assert!(update.report.clients.is_none());
    assert!(!update.release_started);
}

/// A release update that reaches the daemon step on `platform`: release
/// discovery answers 0.25.0, the daemon reports nothing, and every docker
/// call fails, so the first step after the architecture check stops it.
fn daemon_step_on(platform: (&'static str, &'static str)) -> (Result<()>, Update) {
    let mut update = Update::new(Options::parse(vec![]).unwrap());
    update.release_lookup = Some(Box::new(|| Ok(Some("0.25.0".into()))));
    update.health_probe = Some(|| None);
    update.command_probe = Some(|_| (1, String::new()));
    update.platform_probe = Some(platform);
    let result = update.deploy_release(None, None, None);
    (result, update)
}

#[test]
fn an_arm64_linux_daemon_host_is_refused_before_anything_changes() {
    let (result, update) = daemon_step_on(("linux", "aarch64"));
    let error = result.expect_err("an arm64 Linux daemon host is refused");
    assert_eq!(error.exit_code, 1);
    assert!(
        error.message.starts_with(
            "this host cannot run the daemon: the published daemon and PostgreSQL images are built for Linux x86_64 (amd64) only, and this host's Docker engine is Linux aarch64."
        ),
        "{}",
        error.message
    );
    assert!(
        error
            .message
            .contains("pseudolife-mcp update --clients-only still updates this machine's client")
            && error.message.ends_with("Nothing was changed")
            && !error.message.contains("Python"),
        "{}",
        error.message
    );
    assert!(!update.release_started, "nothing was pulled or deployed");
    assert!(update.report.clients.is_none());
}

#[test]
fn every_other_daemon_host_passes_the_architecture_check() {
    for platform in [
        ("linux", "x86_64"),
        ("macos", "x86_64"),
        ("windows", "x86_64"),
    ] {
        let (result, _) = daemon_step_on(platform);
        // The update goes on past the check (and stops later on the failing
        // docker calls of this fixture), never on the architecture.
        if let Err(error) = result {
            assert!(
                !error.message.contains("cannot run the daemon"),
                "{platform:?}: {}",
                error.message
            );
        }
    }
    assert_eq!(release::unsupported_daemon_host("linux", "x86_64"), None);
    // The architecture shown is the one detected.
    assert!(
        release::unsupported_daemon_host("linux", "arm64")
            .is_some_and(|text| text.contains("this host's Docker engine is Linux arm64."))
    );
    assert!(release::unsupported_daemon_host("macos", "aarch64").is_some());
    assert_eq!(release::unsupported_daemon_host("windows", "aarch64"), None);
    assert!(release::unsupported_daemon_host("linux", "aarch64").is_some());
}

#[test]
fn an_arm_engine_proceeds_only_with_the_selected_releases_native_images() {
    for os in ["linux", "macos"] {
        let mut update = Update::new(Options::default());
        update.release_lookup = Some(Box::new(|| Ok(Some("1.2.3".into()))));
        update.health_probe = Some(|| None);
        update.command_probe = Some(|_| (1, String::new()));
        update.platform_probe = Some((os, "aarch64"));
        update.marker_probe = Some(
            serde_json::to_vec(&json!({
                "version":"1.2.3",
                "commit":"a".repeat(40),
                "platforms":["linux/amd64", "linux/arm64"],
                "images":{
                    "pseudolife-daemon-rust":format!("sha256:{}", "1".repeat(64)),
                    "pseudolife-pg":format!("sha256:{}", "2".repeat(64))
                }
            }))
            .unwrap(),
        );
        let _ = update.deploy_release(None, None, None);
        let checked = update.arm_images.expect("the marker admitted this engine");
        assert_eq!(checked.daemon, format!("{}:1.2.3", release::RUST_IMAGE));
        assert_eq!(
            checked.postgres,
            "ghcr.io/pseudogiant-xr/pseudolife-pg:18-1.2.3"
        );
    }
}

/// The engine's answer decides over this build's architecture: an x86_64
/// engine named by DOCKER_HOST serves an arm64 machine, and an arm64 engine
/// is refused whatever this build is.
#[test]
fn the_docker_engines_architecture_decides() {
    for (own, engine, refused) in [
        ("aarch64", "x86_64", false),
        ("x86_64", "aarch64", true),
        ("aarch64", "aarch64", true),
    ] {
        let mut update = Update::new(Options::parse(vec![]).unwrap());
        update.release_lookup = Some(Box::new(|| Ok(Some("0.25.0".into()))));
        update.health_probe = Some(|| None);
        update.command_probe = Some(match engine {
            "x86_64" => |args: &[String]| {
                if args.first().map(String::as_str) == Some("info") {
                    (0, "x86_64\n".into())
                } else {
                    (1, String::new())
                }
            },
            _ => |args: &[String]| {
                if args.first().map(String::as_str) == Some("info") {
                    (0, "aarch64\n".into())
                } else {
                    (1, String::new())
                }
            },
        });
        update.platform_probe = Some(("linux", own));
        let refusal = match update.deploy_release(None, None, None) {
            Err(error) => error.message.contains("cannot run the daemon"),
            Ok(()) => false,
        };
        assert_eq!(refusal, refused, "own {own}, engine {engine}");
    }
}

#[tokio::test]
async fn github_discovery_requests_fixed_unauthenticated_endpoint() {
    let result = fetch_latest_with(
        &crate::http_client::builder().build().unwrap(),
        |request| async move {
            assert_eq!(request.method(), reqwest::Method::GET);
            assert_eq!(
                request.url().as_str(),
                "https://api.github.com/repos/Pseudogiant-xr/Pseudolife-MCP/releases/latest"
            );
            assert!(request.body().is_none());
            assert!(request.headers().get("authorization").is_none());
            assert_eq!(request.headers()["accept"], "application/vnd.github+json");
            assert_eq!(request.headers()["user-agent"], "pseudolife-mcp");
            assert_eq!(request.timeout(), Some(&std::time::Duration::from_secs(5)));
            Ok(http::Response::new(github_release().to_string()).into())
        },
    )
    .await
    .unwrap();
    assert_eq!(result.as_deref(), Some("0.25.0"));
}

#[tokio::test]
async fn github_discovery_waits_for_assets_and_rediscovers_completed_release() {
    let complete = github_release();
    let mut missing = complete.clone();
    missing.as_object_mut().unwrap().remove("assets");
    let mut empty = complete.clone();
    empty["assets"] = json!([]);
    let mut partial = complete.clone();
    partial["assets"].as_array_mut().unwrap().pop();
    let mut duplicate = complete.clone();
    let assets = duplicate["assets"].as_array_mut().unwrap();
    assets.push(assets[0].clone());
    let mut uploading = complete.clone();
    uploading["assets"][0]["state"] = json!("starter");
    let mut zero_size = complete.clone();
    zero_size["assets"][0]["size"] = json!(0);
    let mut different_version = complete.clone();
    different_version["assets"][2]["name"] = json!("pseudolife-compose-0.26.0.tar.gz");

    let mut wrongly_accepted = Vec::new();
    for (why, mut data) in [
        ("absent assets", missing),
        ("empty assets", empty),
        ("partial upload", partial),
        ("duplicate name", duplicate),
        ("upload still in progress", uploading),
        ("zero bytes", zero_size),
        ("wrong asset version", different_version),
    ] {
        data["info"] = json!({"version": "0.25.0"});
        if discovery_reply(200, data.to_string())
            .await
            .unwrap()
            .is_some()
        {
            wrongly_accepted.push(why);
        }
    }
    let after_retry = discovery_reply(200, complete.to_string()).await.unwrap();
    assert!(
        wrongly_accepted.is_empty() && after_retry.as_deref() == Some("0.25.0"),
        "accepted before completion: {wrongly_accepted:?}; release after retry: {after_retry:?}"
    );
}

#[tokio::test]
async fn github_discovery_rejects_drafts_and_prereleases() {
    let mut wrongly_accepted = Vec::new();
    for flag in ["draft", "prerelease"] {
        let mut data = github_release();
        data["info"] = json!({"version": "0.25.0"});
        data[flag] = json!(true);
        if discovery_reply(200, data.to_string())
            .await
            .unwrap()
            .is_some()
        {
            wrongly_accepted.push(flag);
        }
    }
    assert!(
        wrongly_accepted.is_empty(),
        "accepted: {wrongly_accepted:?}"
    );
    assert_eq!(discovery_reply(404, String::new()).await.unwrap(), None);
}

#[tokio::test]
async fn github_discovery_reports_malformed_metadata_and_unavailable_service() {
    let did_report = |reply: Result<Option<String>>, detail| {
        reply.is_err_and(|error| {
            error.exit_code == 2
                && error.message.contains(detail)
                && error.message.contains("Nothing was changed")
        })
    };
    let mut missed_errors = Vec::new();
    let data = github_release();
    for (field, bad) in [
        ("draft", json!("false")),
        ("prerelease", Value::Null),
        ("tag_name", json!("0.25.0")),
        ("tag_name", json!("vv0.25.0")),
        ("tag_name", json!("v1")),
        ("tag_name", json!("v1.2.3.4.5")),
        ("tag_name", json!("v0.+25.0")),
        ("tag_name", json!("v0.25.0-rc1")),
        ("tag_name", json!("v18446744073709551616.0")),
        ("tag_name", json!("v000000000000000000000000000000000.1")),
        ("assets", json!("uploading")),
    ] {
        let mut changed = data.clone();
        let case = format!("{field}={bad}");
        changed[field] = bad;
        let reply = discovery_reply(200, changed.to_string()).await;
        if !did_report(reply, "invalid release metadata") {
            missed_errors.push(case);
        }
    }
    for (status, body, detail) in [
        (200, "{", "invalid release metadata"),
        (
            403,
            r#"{"message":"You have exceeded a secondary rate limit."}"#,
            "rate limit",
        ),
        (403, r#"{"message":"Forbidden"}"#, "HTTP 403"),
        (429, "{}", "rate limit"),
        (503, "{}", "HTTP 503"),
        (302, "", "HTTP 302"),
    ] {
        let reply = discovery_reply(status, body.to_owned()).await;
        if !did_report(reply, detail) {
            missed_errors.push(format!("HTTP {status} {body:?}"));
        }
    }
    for header in [("x-ratelimit-remaining", "0"), ("retry-after", "120")] {
        let reply = discovery_reply_with_headers(403, "{}".to_owned(), &[header]).await;
        if !did_report(reply, "rate limit") {
            missed_errors.push(format!("HTTP 403 with {}: {}", header.0, header.1));
        }
    }
    assert!(
        missed_errors.is_empty(),
        "wrong or missing errors: {missed_errors:?}"
    );
}

#[tokio::test]
#[ignore = "run the real loopback transport on the Linux and Windows dev machines"]
async fn github_discovery_handles_network_failures_and_redirects_over_loopback() {
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let client = discovery_client().no_proxy().build().unwrap();
    let mut missed_errors = Vec::new();
    for (case, detail) in [
        ("offline", "could not reach GitHub"),
        ("stalled headers", "timed out"),
        ("stalled body", "timed out"),
        ("redirect", "HTTP 302"),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/releases/latest", listener.local_addr().unwrap());
        let redirect_url = format!("{url}/elsewhere");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            drop(listener);
            let mut request = [0; 2048];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            match case {
                "stalled headers" => std::future::pending::<()>().await,
                "stalled body" => {
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{")
                        .await
                        .unwrap();
                    std::future::pending::<()>().await;
                }
                "redirect" => {
                    let reply = format!(
                        "HTTP/1.1 302 Found\r\nLocation: {redirect_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    stream.write_all(reply.as_bytes()).await.unwrap();
                }
                _ => stream.shutdown().await.unwrap(),
            }
        });
        let result = fetch_latest_with(&client, |mut request| {
            *request.url_mut() = url.parse().unwrap();
            *request.timeout_mut() = Some(if detail == "timed out" {
                Duration::from_millis(250)
            } else {
                Duration::from_secs(2)
            });
            client.execute(request)
        })
        .await;
        if detail == "timed out" {
            server.abort();
        } else {
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .unwrap()
                .unwrap();
        }
        if !result.is_err_and(|error| error.exit_code == 2 && error.message.contains(detail)) {
            missed_errors.push(case);
        }
    }
    assert!(
        missed_errors.is_empty(),
        "wrong or missing errors: {missed_errors:?}"
    );
}

#[test]
fn failed_health_endpoint_hint_uses_only_valid_loopback_publications() {
    for (ports, url) in [
        ("0.0.0.0:9876\n[::]:9876\n", "http://127.0.0.1:9876"),
        ("127.0.0.1:9876", "http://127.0.0.1:9876"),
        ("[::1]:9876", "http://[::1]:9876"),
    ] {
        let hint = release::health_endpoint_hint(ports);
        assert!(hint.contains(&format!("--daemon-url {url}")));
        // Port output is Docker-host-local even with a remote DOCKER_HOST or context.
        assert!(hint.contains("on the Docker host"));
        assert!(hint.contains("If Docker runs on this machine"));
    }
    for ports in [
        "",
        "10.0.0.7:9876",
        "127.0.0.1:0",
        "127.0.0.1:65536",
        "garbage:9876",
        "127.0.0.1:+9876",
    ] {
        let hint = release::health_endpoint_hint(ports);
        assert!(hint.contains("--daemon-url"));
        assert!(!hint.contains("--daemon-url http://"));
    }
}

#[test]
fn native_update_client_release_never_guesses_when_endpoint_has_no_version() {
    for health in [
        None,
        Some(json!({"status":"ok"})),
        Some(json!({"version":""})),
    ] {
        for tag in [None, Some("0.16.0")] {
            let error = client_release_target(health.as_ref(), tag).unwrap_err();
            assert_eq!(error.exit_code, 2);
            assert!(error.message.contains("--daemon-url"));
        }
    }
    let health = json!({"version":"0.15.1"});
    assert_eq!(
        client_release_target(Some(&health), None).unwrap(),
        "0.15.1"
    );
    let checkout = json!({"version":"0.15.1+checkout"});
    assert!(client_release_target(Some(&checkout), None).is_err());
    assert_eq!(
        client_release_target(Some(&checkout), Some("0.15.1")).unwrap(),
        "0.15.1"
    );
}

fn verify_bank_identity(config: &Value, running: &Value) -> Result<()> {
    engine::verify_bank_identity_with(config, running, |name| {
        Some(json!([
            {"Name":name,"Labels":{"com.docker.volume.anonymous":""}}
        ]))
    })
}
use std::io::{Cursor, Read, Write};

#[cfg(windows)]
#[test]
fn native_update_external_paths_keep_drive_unc_and_unicode_without_verbatim_prefixes() {
    for (input, expected) in [
        (
            r"\\?\C:\checkout λ\ops\backup.ps1",
            r"C:\checkout λ\ops\backup.ps1",
        ),
        (
            r"\\?\UNC\server\share\checkout λ",
            r"\\server\share\checkout λ",
        ),
        (r"C:\checkout\ops", r"C:\checkout\ops"),
    ] {
        assert_eq!(seams::command_path(input.into()), PathBuf::from(expected));
    }
}
struct Temp(PathBuf);

#[test]
#[ignore = "subprocess fixture for isolated proxy environment"]
fn native_update_proxy_child() {
    let url = std::env::var("UPDATE_PROXY_TEST_URL").unwrap();
    let error = seams::block_on(async {
        let client = discovery_client().build().unwrap();
        fetch_latest_with(&client, |mut request| {
            *request.url_mut() = url.parse().unwrap();
            *request.timeout_mut() = Some(std::time::Duration::from_secs(2));
            client.execute(request)
        })
        .await
    })
    .unwrap_err();
    if url.starts_with("http:") {
        // The proxy replied with the old metadata shape. Discovery reached
        // the fixture and refused that response as a GitHub release.
        assert!(
            error.message.contains("invalid release metadata"),
            "{error}"
        );
    } else {
        // The fixture refuses CONNECT without contacting a release host.
        assert!(error.message.contains("could not reach GitHub"), "{error}");
    }
}

/// A mirror on this computer (`PSEUDOLIFE_RELEASE_BASE_URL`) and one elsewhere.
#[test]
fn a_release_download() {
    crate::http_client::tests::reaches_the_bank(|url| {
        assert!(
            seams::download(&format!("{url}/archive"))
                .unwrap()
                .is_some()
        );
    });
}

#[test]
fn native_update_release_discovery_honors_http_and_https_proxy() {
    use std::{
        net::TcpListener,
        process::Command,
        time::{Duration, Instant},
    };
    for scheme in ["http", "https"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Windows accepts inherit the listener's nonblocking
                        // mode; wait for the client's request bytes normally.
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut request = Vec::new();
                        let mut byte = [0];
                        while !request.ends_with(b"\r\n\r\n") && request.len() < 8192 {
                            if stream.read(&mut byte).unwrap_or(0) == 0 {
                                break;
                            }
                            request.push(byte[0]);
                        }
                        let body = br#"{"info":{"version":"1.2.3"}}"#;
                        let reply = if request.starts_with(b"CONNECT ") {
                            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                        } else {
                            [format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).into_bytes(), body.to_vec()].concat()
                        };
                        stream.write_all(&reply).unwrap();
                        return request;
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    _ => return Vec::new(),
                }
            }
        });
        let mut child = Command::new(std::env::current_exe().unwrap());
        for name in [
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "no_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
        ] {
            child.env_remove(name);
        }
        let result = child
            .args([
                "--exact",
                "cli::update::tests::native_update_proxy_child",
                "--ignored",
            ])
            .env(
                if scheme == "http" {
                    "HTTP_PROXY"
                } else {
                    "HTTPS_PROXY"
                },
                proxy,
            )
            .env(
                "UPDATE_PROXY_TEST_URL",
                format!("{scheme}://release.invalid/json"),
            )
            .output()
            .unwrap();
        let request = server.join().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        let expected = if scheme == "http" {
            "GET http://release.invalid/json HTTP/1.1"
        } else {
            "CONNECT release.invalid:443 HTTP/1.1"
        };
        assert!(
            request.starts_with(expected.as_bytes()),
            "proxy did not receive {scheme} discovery"
        );
        assert!(
            !String::from_utf8_lossy(&request)
                .to_ascii_lowercase()
                .contains("authorization:")
        );
    }
}
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "native-update-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn checkout_schema_fixture() -> (Temp, PathBuf) {
    let repo = Temp::new();
    let manifest = repo.0.join(super::RELEASE_MANIFEST);
    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    fs::write(
        manifest,
        "[package]\nname = \"pseudolife-stdio\"\nversion = \"0.99.1\"\n\n[dependencies]\nversion = \"0.0.1\"\n",
    )
    .unwrap();
    // A decoy: pyproject.toml leaves with the Python package and is not read.
    fs::write(
        repo.0.join("pyproject.toml"),
        "[project]\nversion = \"0.0.9\"\n",
    )
    .unwrap();
    let plan = repo.0.join("rust/daemon/src/storage/schema_plan.json");
    fs::create_dir_all(plan.parent().unwrap()).unwrap();
    (repo, plan)
}

#[test]
fn checkout_release_version_reads_the_native_crate() {
    let repo = Temp::new();
    assert!(super::checkout_release_version(&repo.0).is_err());
    assert!(!super::is_checkout_root(&repo.0));
    let manifest = repo.0.join(super::RELEASE_MANIFEST);
    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    for (text, version) in [
        ("[package]\nversion = \"1.2.3\"\n", Some("1.2.3")),
        (
            "\u{feff}[package]\r\nversion = '1.2.3' # cut\r\n",
            Some("1.2.3"),
        ),
        ("[package]\nversion.workspace = true\n", None),
        ("[package]\nversion = \"\"\n", None),
        ("[workspace]\nversion = \"1.2.3\"\n", None),
    ] {
        fs::write(&manifest, text).unwrap();
        assert_eq!(
            super::checkout_release_version(&repo.0).unwrap().as_deref(),
            version,
            "{text:?}"
        );
    }
    // Invalid TOML is a broken checkout, not a manifest without a version.
    fs::write(&manifest, "[package]\nversion = \"1.2.3\"\nnot toml [\n").unwrap();
    let broken = super::checkout_release_version(&repo.0).unwrap_err();
    assert_eq!(broken.kind(), std::io::ErrorKind::InvalidData);
    assert!(broken.to_string().starts_with("not valid TOML"), "{broken}");
    // A checkout of this repository: its manifest names this crate. The
    // near miss, another project's rust/shim/Cargo.toml, is none.
    fs::write(&manifest, "[package]\nname = \"pseudolife-stdio\"\n").unwrap();
    assert!(super::is_checkout_root(&repo.0));
    fs::write(
        &manifest,
        "[package]\nname = \"another-shim\"\nversion = \"1.2.3\"\n",
    )
    .unwrap();
    assert!(!super::is_checkout_root(&repo.0));
    // A checkout from before the native release version is still one.
    fs::remove_file(&manifest).unwrap();
    fs::write(repo.0.join("pyproject.toml"), "[project]\n").unwrap();
    assert!(super::is_checkout_root(&repo.0));
}

#[test]
fn checkout_schema_names_a_missing_release_manifest() {
    let (repo, plan) = checkout_schema_fixture();
    fs::write(plan, br#"{"format":1,"schema_version":71,"steps":[]}"#).unwrap();
    fs::remove_file(repo.0.join(super::RELEASE_MANIFEST)).unwrap();
    let restore = |refused: &UpdateError| {
        refused
            .message
            .starts_with("cannot read rust/shim/Cargo.toml in this checkout (")
            && refused
                .message
                .ends_with("restore it (git checkout -- rust/shim/Cargo.toml) and retry.")
    };
    // A current checkout (rust/shim/ is there) whose manifest was deleted:
    // restore it, even beside pyproject.toml; a pull would not bring it back.
    let refused = engine::checkout_version_schema(&repo.0).unwrap_err();
    assert_eq!(refused.exit_code, 2);
    assert!(restore(&refused), "{}", refused.message);
    // No rust/shim/ at all: a checkout from before the native client
    // crate, which never had the manifest, is told to update.
    fs::remove_dir_all(repo.0.join("rust/shim")).unwrap();
    let refused = engine::checkout_version_schema(&repo.0).unwrap_err();
    assert_eq!(refused.exit_code, 2);
    assert_eq!(
        refused.message,
        "this checkout has no rust/shim/Cargo.toml, so it predates the native release version; update the checkout (git pull, or check out a newer release tag) and retry."
    );
    // The same without pyproject.toml.
    fs::remove_file(repo.0.join("pyproject.toml")).unwrap();
    let refused = engine::checkout_version_schema(&repo.0).unwrap_err();
    assert_eq!(refused.exit_code, 2);
    assert!(
        refused
            .message
            .starts_with("this checkout has no rust/shim/Cargo.toml"),
        "{}",
        refused.message
    );
    // rust/shim/ back without its manifest, and no pyproject.toml: restore.
    fs::create_dir_all(repo.0.join("rust/shim")).unwrap();
    let refused = engine::checkout_version_schema(&repo.0).unwrap_err();
    assert_eq!(refused.exit_code, 2);
    assert!(restore(&refused), "{}", refused.message);
}

#[test]
fn checkout_schema_names_the_release_manifest_without_a_version() {
    let (repo, plan) = checkout_schema_fixture();
    fs::write(plan, br#"{"format":1,"schema_version":71,"steps":[]}"#).unwrap();
    fs::write(
        repo.0.join(super::RELEASE_MANIFEST),
        "[package]\nname = \"x\"\n",
    )
    .unwrap();
    let refused = engine::checkout_version_schema(&repo.0).unwrap_err();
    assert_eq!(refused.exit_code, 2);
    assert!(
        refused
            .message
            .contains("cannot read the checkout version from rust/shim/Cargo.toml: its [package] table needs a plain `version = \"<x.y.z>\"` line"),
        "{}",
        refused.message
    );
}

#[test]
fn checkout_schema_reads_native_plan_without_python() {
    let (repo, plan) = checkout_schema_fixture();
    fs::write(plan, br#"{"format":1,"schema_version":71,"steps":[]}"#).unwrap();
    assert_eq!(
        engine::checkout_version_schema(&repo.0).unwrap(),
        ("0.99.1".to_owned(), 71),
    );
}

#[test]
fn checkout_schema_names_missing_native_plan() {
    let (repo, _) = checkout_schema_fixture();
    let refused = engine::checkout_version_schema(&repo.0).unwrap_err();
    assert_eq!(refused.exit_code, 2);
    assert!(
        refused
            .message
            .contains("cannot read rust/daemon/src/storage/schema_plan.json")
    );
    assert!(refused.message.contains("Restore that file and retry."));
}

#[test]
fn checkout_schema_refuses_non_integer_version() {
    let (repo, plan) = checkout_schema_fixture();
    for data in [
        "not JSON",
        "{}",
        r#"{"schema_version":"59"}"#,
        r#"{"schema_version":59.5}"#,
        r#"{"schema_version":9223372036854775808}"#,
    ] {
        fs::write(&plan, data).unwrap();
        let refused = engine::checkout_version_schema(&repo.0).unwrap_err();
        assert_eq!(refused.exit_code, 2);
        assert!(
            refused.message.contains("positive integer schema_version"),
            "{data}"
        );
    }
}

#[test]
fn checkout_schema_refuses_non_positive_version() {
    let (repo, plan) = checkout_schema_fixture();
    for version in [0, -1] {
        fs::write(&plan, format!(r#"{{"schema_version":{version}}}"#)).unwrap();
        let refused = engine::checkout_version_schema(&repo.0).unwrap_err();
        assert_eq!(refused.exit_code, 2);
        assert!(
            refused.message.contains("positive integer schema_version"),
            "{version}"
        );
    }
}

#[test]
#[ignore = "subprocess fixture for command-tree timeout"]
fn native_update_timeout_child() {
    use std::time::Duration;

    let home = PathBuf::from(std::env::var_os("UPDATE_TIMEOUT_HOME").unwrap());
    if std::env::var_os("UPDATE_TIMEOUT_DESCENDANT").is_some() {
        // Readiness means this process holds the lock. Only process exit (or
        // explicit fixture teardown) releases it, regardless of scheduling.
        let active = fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(home.join("descendant.lock"))
            .unwrap();
        active.try_lock().unwrap();
        fs::write(home.join("ready"), b"ready").unwrap();
        while home.exists() && !home.join("stop").exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(active);
    } else {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::update::tests::native_update_timeout_child",
                "--ignored",
            ])
            .env("UPDATE_TIMEOUT_DESCENDANT", "1")
            // The lifetime lock is the oracle. Do not let inherited Windows
            // pipes keep Tokio's blocking reads alive when deliberately testing
            // broken job cleanup; that would hide the lock assertion in a hang.
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let _ = child.wait();
    }
}

#[test]
fn native_update_timeout_terminates_command_descendants() {
    use std::time::{Duration, Instant};

    struct StopOnDrop<'a>(&'a Path);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            // A broken cleanup implementation must fail without leaving its
            // surviving descendant behind, including during panic unwinding.
            let _ = fs::write(self.0.join("stop"), b"stop");
        }
    }

    let temp = Temp::new();
    let _stop = StopOnDrop(&temp.0);
    let mut env: Environment = std::env::vars().collect();
    env.insert(
        "UPDATE_TIMEOUT_HOME".into(),
        temp.0.to_string_lossy().into_owned(),
    );
    env.remove("UPDATE_TIMEOUT_DESCENDANT");
    let argv = [
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        "--exact".into(),
        "cli::update::tests::native_update_timeout_child".into(),
        "--ignored".into(),
    ];
    let (code, message) = std::thread::scope(|scope| {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        scope.spawn(move || {
            // The old two-second deadline raced two executable startups on
            // Windows (#1195). Match the client fixture's readiness allowance.
            let _ = send.send(run_cli(&argv, Some(&env), 30, false));
        });
        match receive.recv_timeout(Duration::from_secs(60)) {
            Ok(result) => result,
            Err(_) => {
                // Windows can retain inherited pipe handles even with null
                // stdio. A deliberate containment defect must fail and tear
                // down its fixture, not deadlock while joining the IO worker.
                fs::write(temp.0.join("stop"), b"stop").unwrap();
                panic!("command timeout did not finish within its teardown budget");
            }
        }
    });
    assert_eq!(code, 1);
    assert_eq!(message, "command timed out");
    assert!(temp.0.join("ready").is_file(), "descendant never started");
    let lifetime = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(temp.0.join("descendant.lock"))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match lifetime.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) => {
                assert!(
                    Instant::now() < deadline,
                    "descendant survived command timeout: lifetime lock still held"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("cannot check descendant lifetime lock: {error}"),
        }
    }
}
#[cfg(unix)]
#[test]
fn native_update_suspend_preserves_command_budget() {
    assert_suspend_preserves_budget("cli::update::tests::native_update_suspend_driver");
}

#[cfg(unix)]
#[allow(unsafe_code)]
pub(super) fn assert_suspend_preserves_budget(driver: &str) {
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    struct Owned<'a>(Child, &'a Path);
    impl Drop for Owned<'_> {
        fn drop(&mut self) {
            let _ = fs::write(self.1.join("finish"), b"finish");
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            if let Ok(pid) = fs::read_to_string(self.1.join("ready"))
                && let Ok(pid) = pid.parse::<i32>()
            {
                // SAFETY: the fixture wrote its owned process-group id to this
                // unique directory; resume it so teardown can release it.
                unsafe { libc::kill(-pid, libc::SIGCONT) };
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let root = Temp::new();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", driver, "--ignored", "--quiet"])
        .env("UPDATE_SUSPEND_ROOT", &root.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut owned = Owned(child, &root.0);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !root.0.join("ready").exists() {
        assert!(
            owned.0.try_wait().unwrap().is_none(),
            "runner exited before readiness"
        );
        assert!(Instant::now() < deadline, "command did not become ready");
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: signal and wait only for this still-live owned driver process.
    assert_eq!(unsafe { libc::kill(owned.0.id() as i32, libc::SIGTSTP) }, 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut status = 0;
        let got = unsafe {
            libc::waitpid(
                owned.0.id() as i32,
                &mut status,
                libc::WNOHANG | libc::WUNTRACED,
            )
        };
        assert!(got >= 0);
        if got != 0 {
            assert!(
                libc::WIFSTOPPED(status),
                "runner exited instead of stopping"
            );
            break;
        }
        assert!(Instant::now() < deadline, "runner did not stop");
        std::thread::sleep(Duration::from_millis(20));
    }
    // The command's five-second budget must not include these six seconds in
    // a verified stopped state. Keep it blocked briefly after resume so an
    // expired timer cannot be hidden by a simultaneously completed command.
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(unsafe { libc::kill(owned.0.id() as i32, libc::SIGCONT) }, 0);
    let observe = Instant::now() + Duration::from_millis(300);
    while Instant::now() < observe {
        assert!(
            owned.0.try_wait().unwrap().is_none(),
            "suspension consumed the command timeout"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    fs::write(root.0.join("finish"), b"finish").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = owned.0.try_wait().unwrap() {
            assert!(
                status.success(),
                "resumed command did not finish successfully"
            );
            break;
        }
        assert!(Instant::now() < deadline, "resumed command did not finish");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
#[test]
#[ignore = "subprocess fixture"]
fn native_update_suspend_driver() {
    let env: Environment = std::env::vars().collect();
    let result = run_cli(
        &[
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            "--exact".into(),
            "cli::update::tests::native_update_suspend_command".into(),
            "--ignored".into(),
        ],
        Some(&env),
        5,
        false,
    );
    assert_eq!(result.0, 0, "resumed command: {}", result.1);
}

#[cfg(unix)]
#[test]
#[ignore = "subprocess fixture"]
fn native_update_suspend_command() {
    use std::time::{Duration, Instant};
    let root = PathBuf::from(std::env::var_os("UPDATE_SUSPEND_ROOT").unwrap());
    fs::write(root.join("ready"), std::process::id().to_string()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while root.exists() && !root.join("finish").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap()
}
fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    for (name, bytes) in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(bytes.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        tar.append_data(&mut h, name, Cursor::new(bytes)).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}
fn sums(bytes: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    format!(
        "{:x}  pseudolife-compose-0.21.0.tar.gz\n",
        Sha256::digest(bytes)
    )
    .into_bytes()
}

#[test]
fn native_update_plain_versions_reject_requirements() {
    for v in ["0.21.0", "1.0", "1.2.3.4"] {
        assert!(plain_release(v));
    }
    for v in ["1", "v1.0", "1.0rc1", "1.0+local", "1.2; rm", "١.٢", "1..2"] {
        assert!(!plain_release(v));
    }
}
#[test]
fn native_update_option_refusals_precede_effects() {
    for args in [
        vec!["--clients-only", "--daemon-only"],
        vec!["--checkout", "repo", "--tag", "1.2.3"],
        vec!["--unattended", "--no-backup"],
        vec!["--tag", "1.2;bad"],
        vec!["--rollback-tag", "bad/tag"],
        vec!["--no-test-login"],
        vec!["--engine", "nope"],
    ] {
        assert_eq!(
            Options::parse(args.into_iter().map(OsString::from).collect())
                .unwrap_err()
                .exit_code,
            2
        );
    }
}
/// `--codex-hook-trust yes|no` is a release-mode answer: recorded before
/// the run, refused in checkout mode, with --check, twice, or with any
/// other value; without it nothing is recorded.
#[test]
fn codex_hook_trust_is_a_release_mode_answer() {
    use crate::setup::codex_hook_consent::{self as consent, Consent, Recorded};
    let parse = |args: &[&str]| Options::parse(args.iter().map(OsString::from).collect());
    assert_eq!(parse(&[]).unwrap().codex_hook_trust, None);
    assert_eq!(
        parse(&["--codex-hook-trust", "yes"])
            .unwrap()
            .codex_hook_trust,
        Some(Consent::Yes)
    );
    assert_eq!(
        parse(&["--codex-hook-trust=no", "--tag", "1.2.3"])
            .unwrap()
            .codex_hook_trust,
        Some(Consent::No)
    );
    for args in [
        vec!["--codex-hook-trust", "YES"],
        vec!["--codex-hook-trust", "ask"],
        vec!["--codex-hook-trust"],
        vec!["--codex-hook-trust", "yes", "--codex-hook-trust", "no"],
        vec!["--codex-hook-trust", "yes", "--checkout", "repo"],
        vec!["--codex-hook-trust", "yes", "--check"],
    ] {
        let error = parse(&args).unwrap_err();
        assert_eq!(error.exit_code, 2, "{args:?}");
        assert!(
            error.message.contains("--codex-hook-trust"),
            "{args:?}: {}",
            error.message
        );
    }
    let temp = Temp::new();
    let line = record_codex_hook_trust(&temp.0, Consent::Yes).unwrap();
    assert!(
        line.starts_with("Recorded --codex-hook-trust yes"),
        "{line}"
    );
    assert!(matches!(
        consent::read(&temp.0),
        Recorded::Answer(Consent::Yes)
    ));
    let line = record_codex_hook_trust(&temp.0, Consent::No).unwrap();
    assert!(line.starts_with("Recorded --codex-hook-trust no"), "{line}");
    assert!(matches!(
        consent::read(&temp.0),
        Recorded::Answer(Consent::No)
    ));
    // A home where the record cannot be written refuses, naming the fix.
    let file = temp.0.join("not-a-folder");
    std::fs::write(&file, b"x").unwrap();
    let error = record_codex_hook_trust(&file, Consent::No).unwrap_err();
    assert!(error.contains("Nothing was changed"), "{error}");
    // ...and the update stops there with exit 2, after saying why; a
    // recorded answer, or none given, lets it run.
    let said = std::cell::RefCell::new(Vec::<String>::new());
    let print = |line: &str| said.borrow_mut().push(line.to_owned());
    assert_eq!(
        super::record_flag(&file, Some(Consent::No), &print),
        Some(2)
    );
    assert!(said.borrow()[0].contains("Nothing was changed"));
    assert_eq!(
        super::record_flag(&temp.0, Some(Consent::Yes), &print),
        None
    );
    assert_eq!(super::record_flag(&file, None, &print), None);
    assert_eq!(said.borrow().len(), 2);
}
#[test]
fn native_update_engine_is_opt_in() {
    assert!(Options::default().engine.is_none());
    let options = Options::parse(
        ["--engine", "rust", "--checkout", "repo"]
            .into_iter()
            .map(OsString::from)
            .collect(),
    )
    .unwrap();
    assert_eq!(options.engine.as_deref(), Some("rust"));
    // Release mode selects the published Rust image (G2-A).
    let release = Options::parse(
        ["--engine", "rust", "--tag", "1.2.3"]
            .into_iter()
            .map(OsString::from)
            .collect(),
    )
    .unwrap();
    assert_eq!(release.engine.as_deref(), Some("rust"));
    assert!(release.checkout.is_none());
}
#[test]
fn native_update_lock_excludes_and_releases() {
    let temp = Temp::new();
    let mut first = os_lock::Lock::new(temp.0.join("update.lock"));
    let mut second = os_lock::Lock::new(temp.0.join("update.lock"));
    assert!(matches!(first.acquire(), Ok(true)));
    assert!(matches!(second.acquire(), Ok(false)));
    first.release();
    assert!(matches!(second.acquire(), Ok(true)));
    second.release();
}
#[test]
fn native_update_dump_marker_outside_copy_only() {
    let temp = Temp::new();
    let path = temp.0.join("dump.gz");
    fs::write(
        &path,
        gzip(
            b"COPY public.entries (body) FROM stdin;\n-- PostgreSQL database dump complete\n\\.\n",
        ),
    )
    .unwrap();
    assert!(!backup::dump_complete(&path));
    fs::write(&path,gzip(b"COPY public.entries (body) FROM stdin;\nrow\n\\.\n-- PostgreSQL database dump complete\n")).unwrap();
    assert!(backup::dump_complete(&path));
    let mut broken = fs::read(&path).unwrap();
    broken.pop();
    fs::write(&path, broken).unwrap();
    assert!(!backup::dump_complete(&path));
}
#[test]
fn native_update_backup_requires_changed_complete_pair() {
    let temp = Temp::new();
    let before = backup::snapshot(&temp.0);
    let dump = temp.0.join("pseudolife_memory-20260101-000001.sql.gz");
    fs::write(&dump, gzip(b"-- PostgreSQL database dump complete\n")).unwrap();
    assert!(backup::verify(&temp.0, &before).is_err());
    let state = temp.0.join("pseudolife_state-20260101-000001.tgz");
    fs::write(&state, archive(&[("state.json", b"{}")])).unwrap();
    assert!(backup::verify(&temp.0, &before).is_ok());
    assert!(backup::verify(&temp.0, &backup::snapshot(&temp.0)).is_err());
    fs::write(&state, gzip(b"not a tar")).unwrap();
    assert!(backup::verify(&temp.0, &before).is_err());
}
#[test]
fn native_update_compose_requires_checksum_and_closed_archive() {
    let files = [
        ("docker-compose.yml", b"services: {}".as_slice()),
        ("docker-compose.ghcr.yml", b"services: {}".as_slice()),
        ("docker-compose.rust-daemon.yml", b"services: {}".as_slice()),
        ("docker-compose.rust-shadow.yml", b"services: {}".as_slice()),
        ("docker-compose.rust-ghcr.yml", b"services: {}".as_slice()),
        ("Dockerfile.extractor", b"FROM scratch".as_slice()),
    ];
    let bytes = archive(&files);
    assert_eq!(
        release::verified_compose("0.21.0", &sums(&bytes), &bytes)
            .unwrap()
            .len(),
        6
    );
    let mut corrupt = bytes.clone();
    corrupt[8] ^= 1;
    assert!(release::verified_compose("0.21.0", &sums(&bytes), &corrupt).is_err());
    let incomplete = archive(&files[..4]);
    assert!(release::verified_compose("0.21.0", &sums(&incomplete), &incomplete).is_err());
    let mut extra = files.to_vec();
    extra.push(("unexpected", b"x"));
    let bytes = archive(&extra);
    assert!(release::verified_compose("0.21.0", &sums(&bytes), &bytes).is_err());
    extra.pop();
    extra.push(files[0]);
    let bytes = archive(&extra);
    assert!(release::verified_compose("0.21.0", &sums(&bytes), &bytes).is_err());
}
#[test]
fn native_update_compose_refuses_an_archive_that_inflates_past_any_bundle() {
    let files = [
        ("docker-compose.yml", b"services: {}".as_slice()),
        ("docker-compose.ghcr.yml", b"services: {}".as_slice()),
        ("docker-compose.rust-daemon.yml", b"services: {}".as_slice()),
        ("docker-compose.rust-shadow.yml", b"services: {}".as_slice()),
        ("docker-compose.rust-ghcr.yml", b"services: {}".as_slice()),
        ("Dockerfile.extractor", b"FROM scratch".as_slice()),
    ];
    // A second gzip member after the tar: only the drain inflates it, and
    // its checksum matches, so only the unpacked-size bound can refuse it.
    let mut bomb = archive(&files);
    bomb.extend(gzip(&vec![0u8; 9 * 1024 * 1024]));
    let error = release::verified_compose("0.21.0", &sums(&bomb), &bomb).unwrap_err();
    assert!(error.to_string().contains("more than 8 MiB"), "{error}");
    // The near miss: a small trailing member still verifies.
    let mut small = archive(&files);
    small.extend(gzip(&vec![0u8; 64 * 1024]));
    assert_eq!(
        release::verified_compose("0.21.0", &sums(&small), &small)
            .unwrap()
            .len(),
        6
    );
}
#[test]
fn native_update_null_labels_and_failed_activation_are_distinct() {
    let temp = Temp::new();
    let accepted = temp.0.join(engine::SELECTION);
    let service = json!({"image":"fixture:accepted","labels":{(engine::ENGINE_LABEL):"rust",(engine::CHECKOUT_LABEL):temp.0,(engine::ACTIVATION_LABEL):"accepted"}});
    engine::write_overlay(&accepted, &service).unwrap();
    assert!(engine::validated(&service["labels"]).is_ok());
    let mut failed = service["labels"].clone();
    failed[engine::ACTIVATION_LABEL] = json!("failed");
    assert!(
        engine::validated(&failed)
            .unwrap_err()
            .message
            .contains("rollback")
    );
    assert!(engine::selection(&temp.0.join("absent")).unwrap().is_none());
    fs::write(&accepted, b"null").unwrap();
    assert!(engine::selection(&accepted).is_err());
    let running = json!({"Config":{"Labels":null}});
    assert_eq!(
        engine::rollback_service(&running, "fixture:rollback", None)["labels"]
            [engine::ENGINE_LABEL],
        "python"
    );
}
#[test]
fn native_update_mapped_bearer_preserves_colons() {
    let config = json!({"services":{DAEMON_SERVICE:{"environment":{"PSEUDOLIFE_MCP_TOKENS":" malformed, :reader, reserved:default, fixture:colon : Reader , next:other "}}}});
    assert!(engine::daemon_token(&config).is_ok_and(|v| v == "fixture:colon"));
}

#[test]
fn native_update_identity_checks_every_effective_mount() {
    let mut config = json!({"services":{DAEMON_SERVICE:{"environment":{"PSEUDOLIFE_MCP_DATABASE_URL":"fixture"},"volumes":[
        {"type":"volume","source":"state","target":"/data"},
        {"type":"bind","source":"/original/config.yaml","target":"/data/config.yaml","read_only":true}
    ]}},"volumes":{"state":{"name":"fixture-state"}}});
    let running = json!({"Config":{"Env":["PSEUDOLIFE_MCP_DATABASE_URL=fixture"]},"Mounts":[
        {"Type":"volume","Name":"fixture-state","Destination":"/data","RW":true},
        {"Type":"bind","Source":"/original/config.yaml","Destination":"/data/config.yaml","RW":false}
    ]});
    assert!(verify_bank_identity(&config, &running).is_ok());
    config["services"][DAEMON_SERVICE]["volumes"][1]["source"] = json!("/bundle/config.yaml");
    assert!(verify_bank_identity(&config, &running).is_err());
    config["services"][DAEMON_SERVICE]["volumes"][1]["source"] = json!("/original/config.yaml");
    config["services"][DAEMON_SERVICE]["volumes"][1]["read_only"] = json!(false);
    assert!(verify_bank_identity(&config, &running).is_err());
    config["services"][DAEMON_SERVICE]["volumes"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert!(verify_bank_identity(&config, &running).is_err());
}

#[test]
fn native_update_mount_identity_normalizes_windows_docker_desktop_sources() {
    for actual in [
        r"c:\fixture\config.yaml",
        "c:/fixture/config.yaml",
        "/run/desktop/mnt/host/c/fixture/config.yaml",
        "//./C:/fixture/config.yaml",
        r"\\?\C:\fixture\config.yaml",
        r"C:\FIXTURE\Config.YAML",
    ] {
        let config = json!({"services":{DAEMON_SERVICE:{"environment":{"PSEUDOLIFE_MCP_DATABASE_URL":"fixture"},"volumes":[
            {"type":"volume","source":"state","target":"/data"},
            {"type":"bind","source":r"C:\fixture\config.yaml","target":"/config","read_only":true}
        ]}},"volumes":{"state":{"name":"fixture-state"}}});
        let mut running = json!({"Config":{"Env":["PSEUDOLIFE_MCP_DATABASE_URL=fixture"]},"Mounts":[
            {"Type":"volume","Name":"fixture-state","Destination":"/data","RW":true},
            {"Type":"bind","Source":actual,"Destination":"/config","RW":false}
        ]});
        assert!(verify_bank_identity(&config, &running).is_ok(), "{actual}");
        running["Mounts"][1]["Source"] = json!("/run/desktop/mnt/host/d/fixture/config.yaml");
        assert!(verify_bank_identity(&config, &running).is_err());
    }
}

#[test]
fn native_update_unc_mounts_compare_without_changing_posix_case() {
    for (expected, actual, same) in [
        (
            r"\\server\share\Config.yaml",
            r"\\?\UNC\SERVER\SHARE\config.yaml",
            true,
        ),
        (
            r"\\server\share\Config.yaml",
            "//server/share/config.yaml",
            true,
        ),
        ("/original/Config.yaml", "/original/config.yaml", false),
        (
            r"\\server\share\Config.yaml",
            r"\\other\share\config.yaml",
            false,
        ),
    ] {
        let config = json!({"services":{DAEMON_SERVICE:{"environment":{"PSEUDOLIFE_MCP_DATABASE_URL":"fixture"},"volumes":[
            {"type":"volume","source":"state","target":"/data"},
            {"type":"bind","source":expected,"target":"/config","read_only":true}
        ]}},"volumes":{"state":{"name":"fixture-state"}}});
        let running = json!({"Config":{"Env":["PSEUDOLIFE_MCP_DATABASE_URL=fixture"]},"Mounts":[
            {"Type":"volume","Name":"fixture-state","Destination":"/data","RW":true},
            {"Type":"bind","Source":actual,"Destination":"/config","RW":false}
        ]});
        assert_eq!(verify_bank_identity(&config, &running).is_ok(), same);
    }
}

#[test]
fn native_update_mount_identity_ignores_tmpfs_and_sourceless_mounts() {
    let config = json!({"services":{DAEMON_SERVICE:{"environment":{"PSEUDOLIFE_MCP_DATABASE_URL":"fixture"},"volumes":[
        {"type":"volume","source":"state","target":"/data"},
        {"type":"volume","target":"/cache"},
        {"type":"tmpfs","target":"/tmp"}
    ]}},"volumes":{"state":{"name":"fixture-state"}}});
    let running = json!({"Config":{"Env":["PSEUDOLIFE_MCP_DATABASE_URL=fixture"]},"HostConfig":{"Mounts":[{"Type":"volume","Target":"/cache"}]},"Mounts":[
        {"Type":"volume","Name":"fixture-state","Destination":"/data","RW":true},
        {"Type":"volume","Name":"generated-anonymous","Destination":"/cache","RW":true},
        {"Type":"tmpfs","Destination":"/tmp","RW":true},
        {"Type":"tmpfs","Destination":"/other-tmp","RW":true},
        {"Type":"bind","Destination":"/sourceless","RW":true}
    ]});
    assert!(verify_bank_identity(&config, &running).is_ok());
}

#[test]
fn native_update_ephemeral_mount_cannot_hide_persistent_contents() {
    for previous in ["bind", "volume"] {
        for replacement in ["tmpfs", "volume"] {
            let config = json!({"services":{DAEMON_SERVICE:{"environment":{"PSEUDOLIFE_MCP_DATABASE_URL":"fixture"},"volumes":[
                {"type":"volume","source":"state","target":"/data"},
                {"type":replacement,"target":"/cache"}
            ]}},"volumes":{"state":{"name":"fixture-state"}}});
            let mut running = json!({"Config":{"Env":["PSEUDOLIFE_MCP_DATABASE_URL=fixture"]},"Mounts":[
                {"Type":"volume","Name":"fixture-state","Destination":"/data","RW":true},
                {"Type":previous,"Name":"persistent-cache","Source":"/persistent/cache","Destination":"/cache","RW":false}
            ]});
            let refusal = verify_bank_identity(&config, &running).unwrap_err();
            assert!(refusal.message.contains("/cache") && refusal.message.contains("restore"));
            running["Mounts"][1] = json!({"Type":"tmpfs","Destination":"/cache"});
            assert!(verify_bank_identity(&config, &running).is_ok());
            running["Mounts"].as_array_mut().unwrap().pop();
            assert!(verify_bank_identity(&config, &running).is_ok());
        }
    }
}
#[test]
fn native_update_anonymous_volume_survives_second_recreation() {
    let name = "a".repeat(64);
    let mut config = json!({"services":{DAEMON_SERVICE:{"environment":{"PSEUDOLIFE_MCP_DATABASE_URL":"fixture"},"volumes":[
        {"type":"volume","source":"state","target":"/data"},
        {"type":"volume","target":"/cache"}
    ]}},"volumes":{"state":{"name":"fixture-state"}}});
    let mut running = json!({"Config":{"Env":["PSEUDOLIFE_MCP_DATABASE_URL=fixture"]},"HostConfig":{"Mounts":[{"Type":"volume","Target":"/cache"}]},"Mounts":[
        {"Type":"volume","Name":"fixture-state","Destination":"/data","RW":true},
        {"Type":"volume","Name":name,"Source":format!("/var/lib/docker/volumes/{name}/_data"),"Destination":"/cache","RW":true}
    ]});
    assert!(verify_bank_identity(&config, &running).is_ok());
    // Compose inherits the anonymous volume on the first recreate. The next
    // update sees its generated name in HostConfig, not an empty Source.
    running["HostConfig"]["Mounts"][0]["Source"] = json!(name);
    for _generation in [2, 3] {
        assert!(verify_bank_identity(&config, &running).is_ok());
    }
    config["volumes"]["cache"] = json!({"name":name});
    assert!(verify_bank_identity(&config, &running).is_err());
    config["volumes"].as_object_mut().unwrap().remove("cache");
    running["HostConfig"]["Mounts"][0]["Source"] = json!("different-volume");
    assert!(verify_bank_identity(&config, &running).is_err());
    running["HostConfig"] = Value::Null;
    assert!(verify_bank_identity(&config, &running).is_err());
}

#[test]
fn native_update_external_hash_volume_requires_anonymous_provenance() {
    let name = "a".repeat(64);
    let config = json!({"services":{DAEMON_SERVICE:{"environment":{"PSEUDOLIFE_MCP_DATABASE_URL":"fixture"},"volumes":[
        {"type":"volume","source":"state","target":"/data"}, {"type":"tmpfs","target":"/cache"}
    ]}},"volumes":{"state":{"name":"fixture-state"}}});
    let running = json!({"Config":{"Env":["PSEUDOLIFE_MCP_DATABASE_URL=fixture"]},"HostConfig":{"Mounts":[{"Type":"volume","Target":"/cache","Source":name}]},"Mounts":[
        {"Type":"volume","Name":"fixture-state","Destination":"/data","RW":true},
        {"Type":"volume","Name":name,"Source":format!("/var/lib/docker/volumes/{name}/_data"),"Destination":"/cache","RW":true}
    ]});
    for metadata in [
        None,
        Some(json!([])),
        Some(json!({})),
        Some(json!([{"Name":"other-volume","Labels":{"com.docker.volume.anonymous":""}}])),
        Some(json!([{"Name":name,"Labels":{}}])),
        Some(json!([{"Name":name,"Labels":null}])),
        Some(json!([{"Name":name,"Labels":{"com.docker.volume.anonymous":true}}])),
    ] {
        let error =
            engine::verify_bank_identity_with(&config, &running, |_| metadata.clone()).unwrap_err();
        assert!(
            error.message.contains("/cache")
                && error.message.contains("declare")
                && error.message.contains("recreate")
        );
    }
}

#[test]
fn native_update_anonymous_volume_requires_name_and_resolved_named_set() {
    for missing_name in [true, false] {
        let mut config = json!({"services":{DAEMON_SERVICE:{"environment":{"PSEUDOLIFE_MCP_DATABASE_URL":"fixture"},"volumes":[
            {"type":"volume","source":"state","target":"/data"}, {"type":"volume","target":"/cache"}
        ]}},"volumes":{"state":{"name":"fixture-state"}}});
        let mut running = json!({"Config":{"Env":["PSEUDOLIFE_MCP_DATABASE_URL=fixture"]},"HostConfig":{"Mounts":[{"Type":"volume","Target":"/cache"}]},"Mounts":[
            {"Type":"volume","Name":"fixture-state","Destination":"/data","RW":true},
            {"Type":"volume","Name":"a".repeat(64),"Destination":"/cache","RW":true}
        ]});
        if missing_name {
            running["Mounts"][1].as_object_mut().unwrap().remove("Name");
        } else {
            config["volumes"]["unresolved"] = json!({});
        }
        assert!(
            verify_bank_identity(&config, &running).is_err(),
            "missing_name={missing_name}"
        );
    }
}

#[test]
fn native_update_rollback_records_commit_after_recreation() {
    let temp = Temp::new();
    let commands = engine::rollback_commands(
        &[],
        &[],
        &temp.0.join("rollback.json"),
        &temp.0.join("accepted.json"),
        Some(&temp.0.join("selected.json")),
        Some("1.2.3"),
    );
    let command = commands.join("\n");
    let recreate = command.find("up -d --no-deps --no-build").unwrap();
    let copy = command
        .find(if cfg!(windows) { "Copy-Item" } else { "cp --" })
        .unwrap();
    let remove = command
        .find(if cfg!(windows) {
            "Remove-Item -LiteralPath"
        } else {
            "rm -f --"
        })
        .unwrap();
    assert!(recreate < copy && copy < remove);
    assert!(command.contains("Restore PSEUDOLIFE_MCP_TOKEN"));
    assert!(command.contains(if cfg!(windows) {
        "$LASTEXITCODE -eq 0"
    } else {
        "&&"
    }));
    assert!(command.contains("--pull never"));
    let tag = command.find("PSEUDOLIFE_IMAGE_TAG=").unwrap();
    assert!(tag < command.find("docker compose").unwrap());
    assert!(command[tag..].contains("1.2.3"));
}
#[test]
fn native_update_panic_persists_failure_and_clears_stale_codex_result() {
    let temp = Temp::new();
    let path = temp.0.join("result");
    seams::write_atomic(&path, b"0\n").unwrap();
    seams::write_atomic(&path.with_extension("codex"), b"stale approval\n").unwrap();
    let mut update = Update::new(Options {
        result_file: Some(path.clone()),
        as_json: true,
        ..Options::default()
    });
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        update.run_with(|_| panic!("synthetic transaction panic"))
    }));
    assert!(caught.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"1\n");
    assert!(!path.with_extension("codex").exists());
    assert!(!update.report.ok);
    let mut retry = Update::new(Options {
        result_file: Some(path.clone()),
        as_json: true,
        ..Options::default()
    });
    assert_eq!(retry.run_with(|_| Ok(())), 0);
    assert_eq!(fs::read(&path).unwrap(), b"0\n");
}

#[test]
fn native_update_result_write_failure_preserves_primary_error_and_retry_needs_no_state_repair() {
    let temp = Temp::new();
    let blocker = temp.0.join("blocked");
    fs::write(&blocker, b"owned fixture").unwrap();
    let path = blocker.join("result");
    let options = Options {
        result_file: Some(path.clone()),
        as_json: true,
        ..Options::default()
    };
    let mut update = Update::new(options.clone());
    assert_eq!(
        update.run_with(|_| Err(UpdateError::usage("synthetic preflight refusal"))),
        2
    );
    assert_eq!(fs::read(&blocker).unwrap(), b"owned fixture");
    assert!(
        update
            .report
            .steps
            .iter()
            .any(|line| line.contains("could not write the update result file"))
    );
    fs::remove_file(&blocker).unwrap();
    fs::create_dir(&blocker).unwrap();
    let mut retry = Update::new(options);
    assert_eq!(retry.run_with(|_| Ok(())), 0);
    assert_eq!(fs::read(path).unwrap(), b"0\n");
}

#[test]
fn native_update_compose_publication_is_atomic_immutable_and_keeps_prior_versions() {
    let temp = Temp::new();
    let root = temp.0.join("compose");
    let files = [("docker-compose.yml".into(), b"verified first".to_vec())]
        .into_iter()
        .collect();
    let first = release::publish_compose(&root, "0.21.0", &files).unwrap();
    assert_eq!(
        fs::read(first.join("docker-compose.yml")).unwrap(),
        b"verified first"
    );
    assert_eq!(
        release::publish_compose(&root, "0.21.0", &files).unwrap(),
        first
    );
    let changed = [(
        "docker-compose.yml".into(),
        b"different release bytes".to_vec(),
    )]
    .into_iter()
    .collect();
    assert!(release::publish_compose(&root, "0.21.0", &changed).is_err());
    assert_eq!(
        fs::read(first.join("docker-compose.yml")).unwrap(),
        b"verified first"
    );
    assert!(
        release::publish_compose(&root, "0.21.1", &changed)
            .unwrap()
            .is_dir()
    );
    assert!(first.is_dir());
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
}

#[test]
fn maintainer_check_and_interactive_setup_keep_the_selected_target() {
    let mut update = Update::new(Options::default());
    update.o.daemon_url = "http://127.0.0.1:9876".into();
    for (check, flag) in [(true, "--check"), (false, "--yes")] {
        assert_eq!(
            update.maintainer_command(Path::new("native-cli"), "second-project-new-daemon", check),
            [
                "native-cli",
                "maintainer",
                "setup",
                flag,
                "--container",
                "second-project-new-daemon",
                "--port",
                "9876"
            ]
        );
    }
}

#[test]
fn native_update_gate_names_the_check_that_failed() {
    let ok = json!({"status":"ok","version":"0.21.0","schema":58});
    let gate = |health: Option<&Value>, read: bool| {
        release::gate_failure(health, Some("0.21.0"), Some(58), true, || read)
    };
    assert_eq!(gate(None, true).unwrap(), "/health did not answer");
    assert_eq!(
        gate(Some(&json!({"status":"starting"})), true).unwrap(),
        "/health reported status \"starting\" instead of \"ok\""
    );
    let mut other = ok.clone();
    other["version"] = json!("0.20.0");
    assert_eq!(
        gate(Some(&other), true).unwrap(),
        "version \"0.20.0\" instead of \"0.21.0\""
    );
    let mut other = ok.clone();
    other["schema"] = json!(57);
    assert_eq!(gate(Some(&other), true).unwrap(), "schema 57 instead of 58");
    other["schema"] = Value::Null;
    assert_eq!(
        gate(Some(&other), true).unwrap(),
        "schema null instead of 58"
    );
    let mut other = ok.clone();
    other["counters_import_required"] = json!(true);
    assert_eq!(
        gate(Some(&other), true).unwrap(),
        "counters_import_required: the daemon has not imported its counters"
    );
    assert_eq!(
        gate(Some(&ok), false).unwrap(),
        "the authenticated bank read was refused"
    );
    assert!(gate(Some(&ok), true).is_none());
    // The bank read is attempted only after every other check passed.
    let mut read = false;
    let _ = release::gate_failure(Some(&other), Some("0.21.0"), Some(58), true, || {
        read = true;
        true
    });
    assert!(!read);
    // A plain update skips the counters check.
    assert!(release::gate_failure(Some(&other), Some("0.21.0"), None, false, || true).is_none());
}

#[test]
fn native_update_checkout_rollback_to_rust_keeps_its_model_overlay() {
    let base = vec!["-f".to_owned(), "ops/docker-compose.yml".to_owned()];
    let overlay = Path::new("ops/docker-compose.rust-daemon.yml");
    let on_models = json!({"Config":{"Env":["PSEUDOLIFE_DAEMON_MODELS_DIR=/models"]},"Mounts":[]});
    let mounted = json!({"Config":{"Env":[]},"Mounts":[{"Destination":"/models"}]});
    // An earlier checkout Rust daemon read /data/models: its rollback keeps that.
    let legacy = json!({"Config":{"Env":["PSEUDOLIFE_DAEMON_MODELS_DIR=/data/models"]},"Mounts":[{"Destination":"/data"}]});
    assert_eq!(
        engine::checkout_rollback_base(&base, overlay, "python", &on_models),
        base
    );
    assert_eq!(
        engine::checkout_rollback_base(&base, overlay, "rust", &legacy),
        base
    );
    assert_eq!(
        engine::checkout_rollback_base(&base, overlay, "rust", &json!({"Config":{"Labels":null}})),
        base
    );
    assert_eq!(
        engine::checkout_rollback_base(&base, overlay, "rust", &mounted)[2..],
        ["-f", "ops/docker-compose.rust-daemon.yml"]
    );
    let rust = engine::checkout_rollback_base(&base, overlay, "rust", &on_models);
    assert_eq!(rust[..2], base[..]);
    assert_eq!(rust[2..], ["-f", "ops/docker-compose.rust-daemon.yml"]);
    let lines = engine::rollback_commands(
        &rust,
        &[],
        Path::new("rollback.json"),
        Path::new("accepted.json"),
        None,
        None,
    );
    let restore = lines
        .iter()
        .find(|line| line.contains("docker compose"))
        .unwrap();
    assert!(
        restore.find("docker-compose.rust-daemon.yml").unwrap()
            < restore.find("rollback.json").unwrap()
    );
}

/// macOS keeps the temporary folder below a symlink (`/var` ->
/// `/private/var`), and private state refused any redirected ancestor, so a
/// scratch folder made under the raw path failed there (the hand-off's report
/// folder, the Codex marketplace refresh). Built here with a symlinked
/// temporary root on any Unix. Since #1639 a link no other account can
/// change is accepted too; the scratch folder is still made where it leads.
#[cfg(unix)]
#[test]
fn private_scratch_resolves_a_symlinked_temporary_folder() {
    use std::os::unix::fs::PermissionsExt;
    let base = fs::canonicalize(std::env::temp_dir())
        .unwrap()
        .join(format!("pseudolife-scratch-test-{}", uuid::Uuid::new_v4()));
    let real = base.join("private-var");
    fs::create_dir_all(&real).unwrap();
    // Only this user may write the folder holding the link, whatever the
    // umask (#1639: a group-writable one could have the link replaced).
    fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
    let link = base.join("var");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    // A link only this user can change no longer refuses private state (#1639).
    assert!(crate::board::state::private_dir(&link.join("direct")).is_ok());
    let made = seams::private_scratch_in(link.clone(), "pseudolife-test").unwrap();
    assert!(made.starts_with(&real), "{}", made.display());
    assert_eq!(
        fs::metadata(&made).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // A link that cannot be resolved names the variable to change.
    let broken = base.join("broken");
    std::os::unix::fs::symlink(base.join("missing"), &broken).unwrap();
    let error = seams::private_scratch_in(broken, "pseudolife-test").unwrap_err();
    assert!(error.contains("set TMPDIR to a real folder"), "{error}");
    let _ = fs::remove_dir_all(&base);
}

/// `--python-runtime` selected the Python updater, which is retired
/// (maintainer ruling, 1 December 2026): it is refused wherever it stands,
/// with or without an interpreter after it, and no other option is.
#[test]
fn the_retired_python_runtime_option_is_refused() {
    let retired =
        |args: &[&str]| retired_option(&args.iter().map(OsString::from).collect::<Vec<_>>());
    let refusal = "--python-runtime is retired: the Python updater gets no more releases. Run pseudolife-mcp update without it. Nothing was changed.";
    for args in [
        &["--python-runtime", "/usr/bin/python3"][..],
        &["--python-runtime"][..],
        &["--clients-only", "--python-runtime", "python"][..],
    ] {
        assert_eq!(retired(args), Some(refusal), "{args:?}");
    }
    for args in [
        &[][..],
        &["--clients-only"][..],
        &["--python-runtimes"][..],
        &["--tag", "python-runtime"][..],
        &["--engine", "python"][..],
    ] {
        assert_eq!(retired(args), None, "{args:?}");
    }
}

#[test]
fn the_retired_python_step_check_spares_the_rust_route() {
    // A switch back to the Python daemon: a current checkout refuses it.
    assert!(names_retired_python_step(
        "use --engine python --checkout <repo> to switch back"
    ));
    assert!(names_retired_python_step("Rerun with --engine python."));
    // The retired shadow removal names the Python engine too.
    assert!(names_retired_python_step(
        "remove it with update --engine python --shadow --checkout <repo>"
    ));
    // The near miss: the Rust checkout engine runs.
    assert!(!names_retired_python_step(
        "use --engine rust --checkout <repo> to activate the Rust daemon"
    ));
}

/// Rollback-tag retention (`Update::prune_rollbacks`) runs after a checkout
/// deploy takes its rollback tag and before it recreates the daemon, and as
/// part of `Update::daemon_retire` once a release update has succeeded. Every
/// failure
/// in it warns and hands control back to its caller (#2133). These tests
/// drive the function itself inside `run_with`, not a whole deploy; Docker is
/// answered by a scripted fake that refuses any call it was not given.
mod rollback_retention {
    use super::*;
    use std::cell::RefCell;

    const REPO: &str = release::RUST_IMAGE;
    /// A step the test takes once retention returns, standing in for the
    /// caller's next step; reaching it means retention handed control back.
    const NEXT: &str = "the caller's next step";
    const REFUSED: &str = "Error response from daemon: synthetic failure";

    #[derive(Default)]
    struct Docker {
        calls: Vec<Vec<String>>,
        /// The one listing call that fails: "ps", "inspect" or "ls".
        fail: Option<&'static str>,
        fail_rmi: Vec<String>,
        /// (container id, image id) of each running container.
        running: Vec<(String, String)>,
        /// (reference, created, image id) of each local image tag.
        images: Vec<(String, String, String)>,
        /// The image a stopped container still uses.
        stopped: Option<&'static str>,
        /// Ask for the containers of an image, or for its names, and get none.
        silent: Option<&'static str>,
    }

    thread_local! {
        static DOCKER: RefCell<Docker> = RefCell::default();
    }

    fn answer(args: &[String]) -> (i32, String) {
        DOCKER.with(|docker| {
            let mut docker = docker.borrow_mut();
            docker.calls.push(args.to_vec());
            let refused = (1, REFUSED.to_owned());
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match args.as_slice() {
                ["ps", "-q"] if docker.fail == Some("ps") => refused,
                ["ps", "-q"] => (
                    0,
                    docker
                        .running
                        .iter()
                        .map(|(container, _)| format!("{container}\n"))
                        .collect(),
                ),
                ["inspect", "--format", "{{.Image}}", ..] if docker.fail == Some("inspect") => {
                    refused
                }
                ["inspect", "--format", "{{.Image}}", ids @ ..] => (
                    0,
                    ids.iter()
                        .map(|id| {
                            let (_, image) = docker
                                .running
                                .iter()
                                .find(|(container, _)| container == id)
                                .unwrap_or_else(|| panic!("inspect of an unlisted container {id}"));
                            format!("{image}\n")
                        })
                        .collect(),
                ),
                ["image", "ls", _, "--format", "{{.Repository}}:{{.Tag}}"]
                    if docker.fail == Some("ls") =>
                {
                    refused
                }
                ["image", "ls", repository, "--format", "{{.Repository}}:{{.Tag}}"] => (
                    0,
                    docker
                        .images
                        .iter()
                        .filter(|(reference, ..)| {
                            reference.strip_prefix(repository).is_some_and(|rest| rest.starts_with(':'))
                        })
                        .map(|(reference, ..)| format!("{reference}\n"))
                        .collect(),
                ),
                ["image", "inspect", "--format", "{{.Created}}|{{.Id}}", reference] => docker
                    .images
                    .iter()
                    .find(|(tag, ..)| tag == reference)
                    .map_or_else(
                        || (1, format!("Error: No such image: {reference}")),
                        |(_, created, id)| (0, format!("{created}|{id}\n")),
                    ),
                ["ps", "-aq", ..] if docker.silent == Some("containers") => refused,
                ["ps", "-aq", "--filter", of] => {
                    let id = of.strip_prefix("ancestor=").expect("an image filter");
                    let used = docker.running.iter().any(|(_, image)| image == id)
                        || docker.stopped == Some(id);
                    (0, if used { "c0ffee-user\n" } else { "" }.to_owned())
                }
                ["image", "inspect", "--format", "{{json .RepoTags}}", _]
                    if docker.silent == Some("names") =>
                {
                    refused
                }
                ["image", "inspect", "--format", "{{json .RepoTags}}", id] => {
                    let names: Vec<_> = docker
                        .images
                        .iter()
                        .filter(|(.., image)| image == id)
                        .map(|(tag, ..)| tag.clone())
                        .collect();
                    if names.is_empty() {
                        (1, format!("Error: No such image: {id}"))
                    } else {
                        (0, json!(names).to_string())
                    }
                }
                ["image", "rm", reference] => {
                    docker.images.retain(|(tag, ..)| tag != reference);
                    (0, format!("Untagged: {reference}\n"))
                }
                ["rmi", reference] if docker.fail_rmi.iter().any(|tag| tag == reference) => (
                    1,
                    format!("Error response from daemon: conflict: unable to remove repository reference \"{reference}\""),
                ),
                ["rmi", reference] => {
                    docker.images.retain(|(tag, ..)| tag != reference);
                    (0, format!("Untagged: {reference}\n"))
                }
                _ => panic!("unscripted docker call: {args:?}"),
            }
        })
    }

    fn calls() -> Vec<String> {
        DOCKER.with(|docker| {
            docker
                .borrow()
                .calls
                .iter()
                .map(|call| call.join(" "))
                .collect()
        })
    }

    fn rmi_attempts() -> Vec<String> {
        DOCKER.with(|docker| {
            docker
                .borrow()
                .calls
                .iter()
                .filter(|call| call[0] == "rmi")
                .map(|call| call[1].clone())
                .collect()
        })
    }

    fn present(reference: &str) -> bool {
        DOCKER.with(|docker| {
            docker
                .borrow()
                .images
                .iter()
                .any(|(tag, ..)| tag == reference)
        })
    }

    /// An update whose project scope is verified the way every deploy path
    /// verifies it, keeping `keep` rollback tags.
    fn scoped(keep: usize) -> Update {
        fresh_docker();
        let mut update = Update::new(Options {
            as_json: true,
            keep_rollbacks: keep,
            ..Options::default()
        });
        update.command_probe = Some(answer);
        update
            .set_rollback_scope(
                &json!({"name": "pseudolife-mcp"}),
                &json!({"Mounts": [{"Destination": "/data", "Name": "pseudolife-mcp_data"}]}),
            )
            .unwrap();
        update
    }

    /// libtest and nextest give each test its own thread, so this only
    /// guards against a runner that reuses one.
    fn fresh_docker() {
        DOCKER.with(|docker| *docker.borrow_mut() = Docker::default());
    }

    /// A rollback tag this project's deploys take, stamped `stamp`.
    fn own(update: &Update, version: &str, stamp: &str) -> String {
        let scope = update.rollback_scope.as_deref().unwrap();
        format!("{REPO}:{version}-pre-update-pl-{scope}-{stamp}")
    }

    fn image(reference: &str, created: &str, id: &str) -> (String, String, String) {
        (reference.into(), created.into(), id.into())
    }

    /// Runs retention inside `run_with`, as the update runs its steps, then
    /// the stand-in for the caller's next step.
    fn retain(update: &mut Update) -> u8 {
        update.run_with(|update| {
            update.prune_rollbacks(REPO);
            update.step(NEXT);
            Ok(())
        })
    }

    /// Retention handed control back: exit 0, the stand-in next step ran
    /// after it, and its only warning, if any, is `warning`.
    fn assert_handed_back(update: &Update, code: u8, warning: Option<&str>) {
        assert_eq!(code, 0, "steps: {:?}", update.report.steps);
        assert!(update.report.ok);
        assert_eq!(update.report.exit_code, 0);
        assert_eq!(update.report.steps.last().map(String::as_str), Some(NEXT));
        let warnings: Vec<_> = update
            .report
            .steps
            .iter()
            .filter(|step| step.starts_with("WARNING: "))
            .cloned()
            .collect();
        assert_eq!(
            warnings,
            warning
                .map(|text| vec![format!("WARNING: {text}")])
                .unwrap_or_default()
        );
    }

    /// A host where a fall-through past a failed listing would remove
    /// something: with nothing kept, the running daemon's own rollback tag is
    /// protected only by the running-image check, and an old tag is due.
    fn host_with_due_tags(update: &Update) -> (String, String) {
        let in_use = own(update, "0.26.0", "20261120-000000");
        let old = own(update, "0.25.0", "20261101-000000");
        DOCKER.with(|docker| {
            let mut docker = docker.borrow_mut();
            docker.running = vec![
                ("c0ffee-daemon".into(), "sha256:running".into()),
                ("c0ffee-postgres".into(), "sha256:postgres".into()),
            ];
            docker.images = vec![
                image(&in_use, "2026-11-20T00:00:00Z", "sha256:running"),
                image(&old, "2026-11-01T00:00:00Z", "sha256:old"),
            ];
        });
        (in_use, old)
    }

    #[test]
    fn retention_cannot_hand_the_deploy_an_error() {
        // Every caller runs retention as a statement between taking the
        // rollback tag and recreating the daemon. A retention that returned
        // a Result could be `?`-ed into an aborted deploy; change this only
        // with a test that drives that caller through its health check.
        let _: fn(&mut Update, &str) = Update::prune_rollbacks;
    }

    #[test]
    fn no_verified_scope_skips_retention_and_hands_back() {
        fresh_docker();
        let mut update = Update::new(Options {
            as_json: true,
            keep_rollbacks: 0,
            ..Options::default()
        });
        update.command_probe = Some(answer);
        let code = retain(&mut update);
        assert_handed_back(
            &update,
            code,
            Some("rollback-tag retention skipped: no verified project scope"),
        );
        assert_eq!(calls(), Vec::<String>::new());
    }

    #[test]
    fn unlistable_containers_skip_retention_and_hands_back() {
        let mut update = scoped(0);
        let (in_use, old) = host_with_due_tags(&update);
        DOCKER.with(|docker| docker.borrow_mut().fail = Some("ps"));
        let code = retain(&mut update);
        assert_handed_back(
            &update,
            code,
            Some("rollback-tag retention skipped: cannot inspect running containers"),
        );
        // Without the running images nothing is safe to remove.
        assert_eq!(calls(), ["ps -q"]);
        assert!(present(&in_use) && present(&old));
    }

    #[test]
    fn uninspectable_running_images_skip_retention_and_hands_back() {
        let mut update = scoped(0);
        let (in_use, old) = host_with_due_tags(&update);
        DOCKER.with(|docker| docker.borrow_mut().fail = Some("inspect"));
        let code = retain(&mut update);
        assert_handed_back(
            &update,
            code,
            Some("rollback-tag retention skipped: cannot inspect running images"),
        );
        assert_eq!(
            calls(),
            [
                "ps -q",
                "inspect --format {{.Image}} c0ffee-daemon c0ffee-postgres"
            ]
        );
        assert!(present(&in_use) && present(&old));
    }

    #[test]
    fn unlistable_rollback_tags_fail_retention_and_hands_back() {
        let mut update = scoped(0);
        let (in_use, old) = host_with_due_tags(&update);
        DOCKER.with(|docker| docker.borrow_mut().fail = Some("ls"));
        let code = retain(&mut update);
        assert_handed_back(
            &update,
            code,
            Some("rollback-tag retention failed (deploy continues)"),
        );
        assert_eq!(
            calls(),
            [
                "ps -q".to_owned(),
                "inspect --format {{.Image}} c0ffee-daemon c0ffee-postgres".into(),
                format!("image ls {REPO} --format {{{{.Repository}}}}:{{{{.Tag}}}}"),
            ]
        );
        assert!(present(&in_use) && present(&old));
    }

    #[test]
    fn a_failed_removal_is_left_and_the_rest_are_still_removed() {
        let mut update = scoped(0);
        let (in_use, old) = host_with_due_tags(&update);
        let older = own(&update, "0.24.0", "20261001-000000");
        DOCKER.with(|docker| {
            let mut docker = docker.borrow_mut();
            docker
                .images
                .push(image(&older, "2026-10-01T00:00:00Z", "sha256:older"));
            docker.fail_rmi = vec![old.clone()];
        });
        let code = retain(&mut update);
        let warning = format!("rollback retention: docker rmi {old} failed; leaving it");
        assert_handed_back(&update, code, Some(&warning));
        // Newest first: the refused removal does not stop the next one.
        assert_eq!(rmi_attempts(), [old.clone(), older.clone()]);
        assert!(present(&in_use) && present(&old) && !present(&older));
    }

    #[test]
    fn retention_keeps_the_newest_the_new_rollback_and_running_images() {
        let mut update = scoped(1);
        // Image creation time orders the tags, not the stamp in the name.
        let newest = own(&update, "0.26.0", "20261101-000000");
        let due = own(&update, "0.25.0", "20261202-000000");
        let older = own(&update, "0.23.0", "20261001-000000");
        let in_use = own(&update, "0.24.0", "20261115-000000");
        // The tag this deploy just took (the report names it). Its image is
        // made not to run, so only the current-tag check protects it.
        let taken = format!("{REPO}:0.26.1-{}", update.rollback_suffix());
        update.report.rollback = json!({"tag": taken, "state": "tagged"});
        // Never this project's to remove: another project's scope, a tag
        // from before scoping, an operator's suffix, and the deployed tag.
        let scope = update.rollback_scope.clone().unwrap();
        let other = format!(
            "{REPO}:0.24.0-pre-update-pl-{}-20261101-000000",
            "0".repeat(64)
        );
        let legacy = format!("{REPO}:0.21.0-pre-update-20000101-000000");
        let manual = format!("{REPO}:0.24.0-pre-update-pl-{scope}-20261101-000000-keep");
        let deployed = format!("{REPO}:0.26.1");
        DOCKER.with(|docker| {
            let mut docker = docker.borrow_mut();
            docker.running = vec![("c0ffee-daemon".into(), "sha256:in-use".into())];
            docker.images = vec![
                image(&due, "2026-10-15T00:00:00Z", "sha256:due"),
                image(&newest, "2026-12-01T00:00:00Z", "sha256:newest"),
                image(&taken, "2026-08-01T00:00:00Z", "sha256:taken"),
                image(&older, "2026-07-01T00:00:00Z", "sha256:older"),
                image(&in_use, "2026-09-01T00:00:00Z", "sha256:in-use"),
                image(&other, "2020-01-01T00:00:00Z", "sha256:other"),
                image(&legacy, "2020-01-01T00:00:00Z", "sha256:legacy"),
                image(&manual, "2020-01-01T00:00:00Z", "sha256:manual"),
                image(&deployed, "2020-01-01T00:00:00Z", "sha256:deployed"),
            ];
        });
        let code = retain(&mut update);
        assert_handed_back(&update, code, None);
        assert_eq!(rmi_attempts(), [due.clone(), older.clone()]);
        assert!(update.report.steps.contains(&format!(
            "rollback retention: keeping {in_use} (image in use by a running container)"
        )));
        for kept in [
            &newest, &taken, &in_use, &other, &legacy, &manual, &deployed,
        ] {
            assert!(present(kept), "{kept} was removed");
        }
        // Only this project's complete stamps are inspected as candidates.
        let mut inspected: Vec<_> = calls()
            .into_iter()
            .filter_map(|call| {
                call.strip_prefix("image inspect --format {{.Created}}|{{.Id}} ")
                    .map(str::to_owned)
            })
            .collect();
        inspected.sort();
        let mut candidates = vec![due, newest, taken, older, in_use];
        candidates.sort();
        assert_eq!(inspected, candidates);
    }

    #[test]
    fn retention_keeps_as_many_tags_as_asked() {
        let mut update = scoped(2);
        let newest = own(&update, "0.26.0", "20261201-000000");
        let second = own(&update, "0.25.0", "20261101-000000");
        let third = own(&update, "0.24.0", "20261001-000000");
        DOCKER.with(|docker| {
            docker.borrow_mut().images = vec![
                image(&third, "2026-10-01T00:00:00Z", "sha256:third"),
                image(&newest, "2026-12-01T00:00:00Z", "sha256:newest"),
                image(&second, "2026-11-01T00:00:00Z", "sha256:second"),
            ];
        });
        let code = retain(&mut update);
        assert_handed_back(&update, code, None);
        assert_eq!(rmi_attempts(), [third]);
        assert!(present(&newest) && present(&second));
    }

    fn release(version: &str) -> String {
        format!("{REPO}:{version}")
    }

    /// Three updates ago to now: each older release under its own tag and the
    /// rollback tag that the update away from it took; 0.27.0 runs.
    fn host_with_old_releases(update: &Update) -> [String; 3] {
        let ways_back = [("0.24.0", "01"), ("0.25.0", "02"), ("0.26.0", "03")]
            .map(|(version, day)| own(update, version, &format!("202612{day}-000000")));
        DOCKER.with(|docker| {
            let mut docker = docker.borrow_mut();
            docker.running = vec![("c0ffee-daemon".into(), "sha256:0.27.0".into())];
            docker.images = vec![image(
                &release("0.27.0"),
                "2026-12-04T00:00:00Z",
                "sha256:0.27.0",
            )];
            for (n, (version, tag)) in ["0.24.0", "0.25.0", "0.26.0"]
                .iter()
                .zip(&ways_back)
                .enumerate()
            {
                let (created, id) = (
                    format!("2026-12-0{}T00:00:00Z", n + 1),
                    format!("sha256:{version}"),
                );
                docker.images.push(image(tag, &created, &id));
                docker.images.push(image(&release(version), &created, &id));
            }
        });
        ways_back
    }

    #[test]
    fn a_daemon_image_goes_with_its_last_way_back() {
        // Issue #2887: the release's own tag kept every old image on the disk.
        let mut update = scoped(1);
        let [oldest, older, newest] = host_with_old_releases(&update);
        update.daemon_retire();
        for gone in [&oldest, &older, &release("0.24.0"), &release("0.25.0")] {
            assert!(!present(gone), "{gone} is still there");
        }
        for kept in [&newest, &release("0.26.0"), &release("0.27.0")] {
            assert!(present(kept), "{kept} was removed");
        }
        let steps = update.report.steps.join("\n");
        assert!(
            steps.contains(&format!(
                "removed the unused daemon image {}",
                release("0.24.0")
            )),
            "{steps}"
        );
        assert!(!steps.contains("WARNING"), "{steps}");
    }

    #[test]
    fn a_daemon_image_something_still_needs_stays() {
        for case in ["stopped", "named", "moving tag", "containers", "names"] {
            let mut update = scoped(2);
            host_with_old_releases(&update);
            let other = match case {
                "named" => format!("{REPO}:0.24.0-keep"),
                _ => format!("{REPO}:latest"),
            };
            DOCKER.with(|docker| {
                let mut docker = docker.borrow_mut();
                match case {
                    "stopped" => docker.stopped = Some("sha256:0.24.0"),
                    "named" | "moving tag" => {
                        docker
                            .images
                            .push(image(&other, "2026-12-01T00:00:00Z", "sha256:0.24.0"))
                    }
                    asked => docker.silent = Some(asked),
                }
            });
            update.daemon_retire();
            assert!(present(&release("0.24.0")), "{case}");
            let steps = update.report.steps.join("\n");
            // Where Docker did not answer, the image is named.
            assert_eq!(
                steps.contains("still needs the daemon image"),
                ["containers", "names"].contains(&case),
                "{case}: {steps}"
            );
        }
    }
}

/// The shell stops a foreground reader, takes the terminal back, then
/// resumes it in the background. Neither that read nor the next question
/// may stop the job again. The child uses the updater's real stdin.
#[cfg(unix)]
#[test]
#[ignore = "requires python3 and a controlling pseudo-terminal"]
fn update_prompt_background_resume() {
    const CHILD: &str = "PSEUDOLIFE_TEST_BACKGROUND_READER";
    if std::env::var_os(CHILD).is_some() {
        assert!(terminal_answer("Consent? ").is_none());
        assert!(!ask("Set up passkeys? "));
        return;
    }
    let status = std::process::Command::new("python3")
        .env(CHILD, "1")
        .args([
            "-c",
            r#"
import fcntl, os, pty, signal, subprocess, sys, termios

signal.alarm(30)
os.setsid()
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
signal.signal(signal.SIGTTOU, signal.SIG_IGN)

def foreground():
    os.setpgrp()
    os.tcsetpgrp(0, os.getpgrp())
    for sig in (signal.SIGTTOU, signal.SIGTTIN, signal.SIGTSTP):
        signal.signal(sig, signal.SIG_DFL)

with subprocess.Popen(sys.argv[1:], stdin=slave, stdout=slave, preexec_fn=foreground) as child:
    seen = b""
    while b"Consent? " not in seen:
        seen += os.read(master, 4096)
    os.write(master, b"\x1a")
    _, status = os.waitpid(child.pid, os.WUNTRACED)
    assert os.WIFSTOPPED(status) and os.WSTOPSIG(status) == signal.SIGTSTP, status
    os.tcsetpgrp(slave, os.getpgrp())
    os.killpg(child.pid, signal.SIGCONT)
    assert child.wait(timeout=10) == 0
# Closing the master hangs up the foreground group, now the driver.
signal.signal(signal.SIGHUP, signal.SIG_IGN)
"#,
        ])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--nocapture",
            "--exact",
            "cli::update::tests::update_prompt_background_resume",
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

/// The steps of a client machine's run whose server answered at `url`, after
/// Docker said `said` when the run asked it for the daemon container. Any
/// later question finds the container.
fn told_of_a_server_elsewhere(
    url: &str,
    said: &'static str,
    set: impl FnOnce(&mut Update),
) -> Vec<String> {
    let mut update =
        Update::new(Options::parse(vec![format!("--daemon-url={url}").into()]).unwrap());
    update.o.as_json = true;
    update.docker = "docker-fixture".into();
    let asked = std::sync::atomic::AtomicBool::new(false);
    update.command_script = Some(Box::new(move |args| {
        assert_eq!(args[0], "inspect", "it only looks");
        if asked.swap(true, std::sync::atomic::Ordering::Relaxed) || said.is_empty() {
            return (0, "container".into());
        }
        (1, said.into())
    }));
    update.health_probe = Some(|| Some(json!({"status": "ok"})));
    // The run goes on, whatever Docker said.
    update.detect_tier().unwrap();
    set(&mut update);
    update.note_server_elsewhere();
    assert!(update.report.ok);
    assert_eq!(update.report.exit_code, 0);
    update.report.steps
}

const NOT_IN_THIS_DOCKER: &str = "Error: No such object: pseudolife-mcp-daemon";

#[test]
fn a_server_at_loopback_that_docker_does_not_have_is_told_in_one_line() {
    for url in [
        "http://127.0.0.1:8765",
        "http://localhost:9000",
        "http://[::1]:8765",
        // An address that holds a key.
        "http://127.0.0.1:8765/secret?key=secret",
    ] {
        let steps = told_of_a_server_elsewhere(url, NOT_IN_THIS_DOCKER, |_| {});
        assert_eq!(steps.len(), 1, "{url}: {steps:?}");
        let line = &steps[0];
        for words in [
            "was not updated",
            // Another Docker here, or a tunnel to another computer.
            "docker context ls",
            "another computer",
        ] {
            assert!(line.contains(words), "{words:?} in {line}");
        }
        // The address may carry a key, and the line goes to a log.
        assert!(!line.contains("secret") && !line.contains("://"), "{line}");
        assert!(!line.contains('\n'), "{line}");
    }
}

#[test]
fn a_computer_whose_bank_is_elsewhere_or_that_has_no_docker_hears_nothing() {
    let local = "http://127.0.0.1:8765";
    let quiet = |url: &str, said: &'static str, set: fn(&mut Update)| {
        let steps = told_of_a_server_elsewhere(url, said, set);
        assert!(steps.is_empty(), "{url} {said:?}: {steps:?}");
    };
    // The bank is at an address in the network or at a name, which may be
    // another computer's.
    for url in ["http://192.0.2.7:8765", "http://bank.example.com:8765"] {
        quiet(url, NOT_IN_THIS_DOCKER, |_| {});
    }
    // The container is here.
    quiet(local, "", |_| {});
    // The program that PSEUDOLIFE_DOCKER names is not there.
    quiet(local, seams::MISSING, |_| {});
    // Docker does not answer; the run goes on where the server does.
    quiet(
        "http://[::1]:8765",
        "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
        |_| {},
    );
    // The user asked for the apps alone, or a run that said it handed over.
    quiet(local, NOT_IN_THIS_DOCKER, |u| u.o.clients_only = true);
    quiet(local, NOT_IN_THIS_DOCKER, |u| {
        u.o.handoff = clients::handoff::inherited(Some("42".into()), None, None);
    });
}

/// What decides whether an ended update frees its lock: a command counts as
/// cut off unless it ended by its own exit, whatever its code is. The passkey
/// setup is stricter: any failure of it counts.
#[cfg(unix)]
#[test]
fn a_command_is_cut_off_unless_it_exits_by_itself() {
    let run = |script: &str, timeout: u64| {
        seams::set_cut_off(false);
        let argv = ["/bin/sh", "-c", script].map(str::to_owned);
        run_cli(&argv, None, timeout, false);
        seams::cut_off()
    };
    assert!(!run("exit 0", 30));
    assert!(!run("echo failed >&2; exit 1", 30));
    assert!(run("sleep 30", 1), "its time limit");
    assert!(run("kill -9 $$", 30), "a signal");
    // A later command that ends well does not take that back.
    run_cli(&["/bin/sh", "-c", ":"].map(str::to_owned), None, 30, false);
    assert!(seams::cut_off());
    seams::set_cut_off(false);
    run_cli(&["/nonexistent/docker".to_owned()], None, 30, false);
    assert!(!seams::cut_off(), "nothing started");
    // The passkey setup has the terminal to itself. A failed restart does not
    // say whether its `docker restart` was cut off, so every failure counts.
    let attended = |script: &str| {
        seams::set_cut_off(false);
        let ok = seams::run_attended(std::process::Command::new("/bin/sh").args(["-c", script]));
        (ok, seams::cut_off())
    };
    assert_eq!(attended("exit 0"), (true, false));
    assert_eq!(attended("exit 5"), (false, true), "a failure");
    assert_eq!(attended("kill -9 $$"), (false, true), "a signal");
    seams::set_cut_off(false);
}
