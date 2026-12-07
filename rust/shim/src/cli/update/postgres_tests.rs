//! The PostgreSQL step against a scripted Docker host (issue #2170).
use super::*;
use std::sync::{Arc, Mutex};

const OLD_HASH: &str = "1111111111111111aaaa";
const NEW_HASH: &str = "2222222222222222bbbb";
const IDENTITY_OK: &str = "7300000000000000001";
const PGDATA: &str = "/var/lib/postgresql/18/docker";
const BANK: &str = "pseudolife-mcp-bank-pg18";
const IMAGE: &str = "ghcr.io/pseudogiant-xr/pseudolife-pg:18";

/// How the recreated container behaves.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Comes {
    Healthy,
    Unhealthy,
    OtherCluster,
    /// `up` itself fails before replacing the old container.
    UpFails,
    /// `up` fails after stopping the old container.
    UpFailsAfterStop,
}

struct HostState {
    calls: Vec<Vec<String>>,
    /// The container's labels, mounts and environment as inspect shows them.
    container: Value,
    status: String,
    health: String,
    identity: String,
    pgdata: String,
    release_hash: Option<String>,
    previous_hash: Option<String>,
    release: Value,
    previous: Value,
    owner: String,
    comes: Comes,
    restore_fails: bool,
    /// Restores that fail before one succeeds.
    restore_failures: u32,
    /// Restores that replace the container and then exit non-zero.
    restore_replaces_then_fails: u32,
    /// A restore comes up on another cluster.
    restore_other_cluster: bool,
    image_pgdata: Option<String>,
    existing_tag: Option<String>,
    generation: u32,
}

#[derive(Clone)]
struct Host {
    state: Arc<Mutex<HostState>>,
    archive: PathBuf,
}

fn rendered(pgdata_env: Option<&str>, user: &str, volume: &str) -> Value {
    let mut environment =
        json!({"POSTGRES_USER": "pseudolife", "POSTGRES_DB": "pseudolife_memory"});
    if let Some(pgdata) = pgdata_env {
        environment["PGDATA"] = json!(pgdata);
    }
    json!({
        "services": {PG_SERVICE: {
            "image": IMAGE,
            "user": user,
            "environment": environment,
            "volumes": [{"type": "volume", "source": "pseudolife_pgdata", "target": "/var/lib/postgresql"}],
        }},
        "volumes": {"pseudolife_pgdata": {"name": volume}},
    })
}

struct Layout {
    root: PathBuf,
    old: PathBuf,
    archive: PathBuf,
    data: PathBuf,
}

impl Drop for Layout {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A host whose PostgreSQL container was created from an older release's
/// packaged files and runs an older definition, with `extra` files labelled
/// after them (a stack's overrides).
fn layout(extra: &[&str]) -> Layout {
    let root = seams::temp_root().join(format!("pl-pg-step-{}", uuid::Uuid::new_v4().simple()));
    let compose = root.join("pseudolife-mcp").join("compose");
    let old = compose.join("0.27.0");
    let archive = compose.join("0.28.0");
    for directory in [&old, &archive] {
        fs::create_dir_all(directory).unwrap();
        for name in release::COMPOSE_FILES {
            fs::write(directory.join(name), "services: {}\n").unwrap();
        }
    }
    fs::create_dir_all(root.join("stack")).unwrap();
    for name in extra {
        fs::write(root.join("stack").join(name), "services: {}\n").unwrap();
    }
    let data = root.join("data");
    fs::create_dir_all(&data).unwrap();
    Layout {
        root,
        old,
        archive,
        data,
    }
}

fn labelled(layout: &Layout, extra: &[&str]) -> Vec<PathBuf> {
    let mut files = vec![
        layout.old.join("docker-compose.yml"),
        layout.old.join("docker-compose.ghcr.yml"),
    ];
    files.extend(extra.iter().map(|n| layout.root.join("stack").join(n)));
    files
}

fn container(files: &[PathBuf], project: &str, service: &str, id: &str) -> Value {
    let files = files
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(",");
    json!({
        "Id": id,
        "Image": "sha256:oldimage",
        "Config": {
            "Labels": {
                "com.docker.compose.project": project,
                "com.docker.compose.service": service,
                "com.docker.compose.project.config_files": files,
                "com.docker.compose.config-hash": OLD_HASH,
            },
            "Env": [format!("PGDATA={PGDATA}"), "PG_MAJOR=18"],
        },
        "Mounts": [
            {"Type": "volume", "Name": BANK, "Destination": "/var/lib/postgresql"},
        ],
    })
}

impl Host {
    fn new(layout: &Layout, container: Value) -> Self {
        let state = HostState {
            calls: vec![],
            container,
            status: "running".into(),
            health: "healthy".into(),
            identity: IDENTITY_OK.into(),
            pgdata: PGDATA.into(),
            release_hash: Some(NEW_HASH.into()),
            previous_hash: Some(OLD_HASH.into()),
            release: rendered(None, "999:999", BANK),
            previous: rendered(None, "", BANK),
            owner: "999".into(),
            comes: Comes::Healthy,
            restore_fails: false,
            restore_failures: 0,
            restore_replaces_then_fails: 0,
            restore_other_cluster: false,
            image_pgdata: Some(PGDATA.into()),
            existing_tag: None,
            generation: 0,
        };
        Host {
            state: Arc::new(Mutex::new(state)),
            archive: layout.archive.clone(),
        }
    }

    fn set(&self, f: impl FnOnce(&mut HostState)) -> &Self {
        f(&mut self.state.lock().unwrap());
        self
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.state.lock().unwrap().calls.clone()
    }

    fn ups(&self) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .filter(|c| {
                c.first().map(String::as_str) == Some("compose") && c.iter().any(|a| a == "up")
            })
            .collect()
    }

    fn script(&self) -> CommandScript {
        let host = self.clone();
        Box::new(move |args: &[String]| host.answer(args))
    }

    fn answer(&self, args: &[String]) -> (i32, String) {
        let mut s = self.state.lock().unwrap();
        s.calls.push(args.to_vec());
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let release = args.iter().any(|v| Path::new(v).starts_with(&self.archive));
        match a.as_slice() {
            ["inspect", PG_CONTAINER] => (0, json!([s.container]).to_string()),
            ["inspect", "-f", format, PG_CONTAINER] if format.contains("State.Status") => (
                0,
                format!(
                    "{}|{}|{}",
                    s.container["Id"].as_str().unwrap(),
                    s.status,
                    s.health
                ),
            ),
            ["inspect", "-f", "{{json .Config.Env}}", PG_CONTAINER] => {
                (0, json!([format!("PGDATA={}", s.pgdata)]).to_string())
            }
            ["exec", PG_CONTAINER, "stat", ..] => (0, s.owner.clone()),
            ["exec", PG_CONTAINER, "sh", "-c", script, "sh", dir] if *script == IDENTITY => {
                if *dir == s.pgdata {
                    (0, s.identity.clone())
                } else {
                    (1, String::new())
                }
            }
            ["pull", _] => (0, String::new()),
            ["image", "inspect", "-f", "{{json .Config.Env}}", _] => (
                0,
                json!(
                    s.image_pgdata
                        .iter()
                        .map(|d| format!("PGDATA={d}"))
                        .collect::<Vec<_>>()
                )
                .to_string(),
            ),
            ["image", "inspect", "-f", "{{.Id}}", _] => match &s.existing_tag {
                Some(id) => (0, id.clone()),
                None => (1, "Error: No such image".into()),
            },
            // A log line can hold bank data: it must never reach a report.
            ["logs", ..] => (0, "ERROR: duplicate key value (secret-row-value)".into()),
            ["tag", ..] | ["restart", ..] => (0, String::new()),
            ["compose", .., "config", "--hash", PG_SERVICE] => {
                let hash = if release {
                    &s.release_hash
                } else {
                    &s.previous_hash
                };
                match hash {
                    Some(hash) => (0, format!("{PG_SERVICE} {hash}\n")),
                    None => (1, "secret-bearing compose error".into()),
                }
            }
            ["compose", .., "config", "--format", "json"] => (
                0,
                if release {
                    s.release.clone()
                } else {
                    s.previous.clone()
                }
                .to_string(),
            ),
            ["compose", ..] if a.contains(&"up") => {
                let restore = a.contains(&"--force-recreate");
                s.generation += 1;
                if restore {
                    if s.restore_fails {
                        return (1, "restore failed".into());
                    }
                    if s.restore_failures > 0 {
                        s.restore_failures -= 1;
                        return (1, "restore failed".into());
                    }
                    s.container["Id"] = json!(format!("restored-{}", s.generation));
                    s.status = "running".into();
                    s.health = "healthy".into();
                    s.identity = if s.restore_other_cluster {
                        "7399999999999999999".into()
                    } else {
                        IDENTITY_OK.into()
                    };
                    if s.restore_replaces_then_fails > 0 {
                        s.restore_replaces_then_fails -= 1;
                        return (1, "restore failed after replacing".into());
                    }
                    return (0, String::new());
                }
                match s.comes {
                    Comes::UpFails => return (1, "password=hunter2 in an error".into()),
                    Comes::UpFailsAfterStop => {
                        s.status = "exited".into();
                        return (1, "password=hunter2 in an error".into());
                    }
                    Comes::Healthy => s.health = "healthy".into(),
                    Comes::Unhealthy => s.health = "unhealthy".into(),
                    Comes::OtherCluster => {
                        s.health = "healthy".into();
                        s.identity = "7399999999999999999".into();
                    }
                }
                s.container["Id"] = json!(format!("new-{}", s.generation));
                (0, String::new())
            }
            _ => (1, format!("unscripted: {a:?}")),
        }
    }
}

fn update(host: &Host, layout: &Layout) -> Update {
    let mut update = Update::new(Options::parse(vec![]).unwrap());
    update.o.as_json = true;
    update.o.health_retries = 2;
    update.o.health_delay_ms = 0;
    update.command_script = Some(host.script());
    update.health_probe = Some(|| Some(json!({"status": "ok"})));
    update.data_override = Some(layout.data.clone());
    update
}

fn plan(update: &mut Update, layout: &Layout) -> Result<Option<Plan>> {
    let env: Environment = [("PSEUDOLIFE_IMAGE_TAG".to_owned(), "0.28.0".to_owned())].into();
    update.postgres_plan(&Inputs {
        project: "pseudolife-mcp",
        env_files: &[],
        env: &env,
        archive: &layout.archive,
    })
}

thread_local! {
    /// The host whose PostgreSQL container decides the daemon's health.
    static DAEMON_HOST: std::cell::RefCell<Option<Host>> = const { std::cell::RefCell::new(None) };
}

/// The daemon reports healthy only on a restored (previous) PostgreSQL
/// container.
fn daemon_healthy_only_on_restored(u: &mut Update, host: &Host) {
    DAEMON_HOST.with(|h| *h.borrow_mut() = Some(host.clone()));
    u.health_probe = Some(|| {
        DAEMON_HOST.with(|h| {
            let host = h.borrow();
            let state = host.as_ref()?.state.lock().unwrap();
            let id = state.container["Id"].as_str().unwrap_or_default();
            Some(json!({"status": if id.starts_with("restored") { "ok" } else { "down" }}))
        })
    });
}

/// A run whose PostgreSQL recreate succeeded.
fn recreated(host: &Host, layout: &Layout) -> (Update, Plan) {
    let mut u = update(host, layout);
    let plan = plan(&mut u, layout).unwrap().expect("a plan");
    u.postgres_pull(&plan).unwrap();
    u.postgres_apply(&plan, "daemon-id").unwrap();
    (u, plan)
}

fn left(update: &Update) -> String {
    let steps = &update.report.steps;
    steps
        .iter()
        .find(|s| s.starts_with("PostgreSQL container left as it is: "))
        .cloned()
        .unwrap_or_else(|| panic!("no left-alone line in {steps:?}"))
}

fn standard() -> (Layout, Host) {
    let layout = layout(&[]);
    let files = labelled(&layout, &[]);
    let host = Host::new(
        &layout,
        container(&files, "pseudolife-mcp", PG_SERVICE, "old"),
    );
    (layout, host)
}

#[test]
fn an_older_hash_plans_a_recreate_from_the_release_files() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    assert_eq!(plan.image, IMAGE);
    assert_eq!(plan.identity, IDENTITY_OK);
    assert_eq!(plan.pgdata, PGDATA);
    assert!(plan.pgdata_from_image);
    let files: Vec<&String> = plan
        .release_args
        .iter()
        .skip_while(|a| *a != "-f")
        .collect();
    assert!(
        files
            .iter()
            .any(|a| Path::new(a.as_str()).starts_with(&layout.archive)),
        "{:?}",
        plan.release_args
    );
    assert!(
        !plan
            .release_args
            .iter()
            .any(|a| Path::new(a).starts_with(&layout.old))
    );
    assert!(
        plan.previous_args
            .iter()
            .any(|a| Path::new(a).starts_with(&layout.old))
    );
    // Read-only: nothing pulled, tagged or recreated.
    assert!(
        host.calls()
            .iter()
            .all(|c| !matches!(c[0].as_str(), "pull" | "tag") && !c.contains(&"up".to_owned()))
    );
}

#[test]
fn a_host_already_in_line_says_so_in_one_line() {
    let (layout, host) = standard();
    host.set(|s| s.release_hash = Some(OLD_HASH.into()));
    let mut u = update(&host, &layout);
    assert!(plan(&mut u, &layout).unwrap().is_none());
    assert_eq!(
        u.report.steps,
        vec!["PostgreSQL container already matches this release's definition; nothing to change"]
    );
    assert_eq!(u.report.postgres, Some(json!({"state": "current"})));
}

#[test]
fn another_compose_project_is_left_alone_with_its_line() {
    let layout = layout(&[]);
    let files = labelled(&layout, &[]);
    let host = Host::new(
        &layout,
        container(&files, "someone-else", PG_SERVICE, "old"),
    );
    let mut u = update(&host, &layout);
    assert!(plan(&mut u, &layout).unwrap().is_none());
    assert!(
        left(&u).contains("belongs to Compose project \"someone-else\""),
        "{}",
        left(&u)
    );
    assert_eq!(u.report.postgres.as_ref().unwrap()["state"], "left");
}

#[test]
fn another_service_is_left_alone() {
    let layout = layout(&[]);
    let files = labelled(&layout, &[]);
    let host = Host::new(&layout, container(&files, "pseudolife-mcp", "db", "old"));
    let mut u = update(&host, &layout);
    assert!(plan(&mut u, &layout).unwrap().is_none());
    assert!(left(&u).contains("service \"db\""), "{}", left(&u));
}

#[test]
fn no_container_is_an_external_database() {
    // Real Docker prints `[]` on stdout (which the command runner returns
    // when it is not empty) and the error on stderr.
    for out in [
        "[]
",
        "Error: No such object: pseudolife-mcp-postgres",
    ] {
        let (layout, host) = standard();
        let mut u = update(&host, &layout);
        u.command_script = Some(Box::new(move |_| (1, out.into())));
        assert!(plan(&mut u, &layout).unwrap().is_none());
        assert!(
            left(&u).contains("external database"),
            "{out:?}: {}",
            left(&u)
        );
    }
}

#[test]
fn a_container_compose_did_not_create_is_left_alone() {
    let (layout, host) = standard();
    host.set(|s| s.container["Config"]["Labels"] = json!({}));
    let mut u = update(&host, &layout);
    assert!(plan(&mut u, &layout).unwrap().is_none());
    assert!(
        left(&u).contains("not created by Docker Compose"),
        "{}",
        left(&u)
    );
}

#[test]
fn a_stack_managers_files_are_left_to_the_stack() {
    let (layout, host) = standard();
    let stack = layout.root.join("portainer").join("docker-compose.yml");
    fs::create_dir_all(stack.parent().unwrap()).unwrap();
    fs::write(&stack, "services: {}\n").unwrap();
    host.set(|s| {
        s.container = container(
            std::slice::from_ref(&stack),
            "pseudolife-mcp",
            PG_SERVICE,
            "old",
        )
    });
    let mut u = update(&host, &layout);
    assert!(plan(&mut u, &layout).unwrap().is_none());
    assert!(
        left(&u).contains("docker-compose.stack.yml"),
        "{}",
        left(&u)
    );
}

#[test]
fn missing_compose_files_are_left_alone() {
    let (layout, host) = standard();
    fs::remove_file(layout.old.join("docker-compose.ghcr.yml")).unwrap();
    let mut u = update(&host, &layout);
    assert!(plan(&mut u, &layout).unwrap().is_none());
    assert!(left(&u).contains("no longer on this host"), "{}", left(&u));
}

#[test]
fn an_uncomputable_hash_is_left_alone_without_printing_compose_errors() {
    let (layout, host) = standard();
    host.set(|s| s.release_hash = None);
    let mut u = update(&host, &layout);
    assert!(plan(&mut u, &layout).unwrap().is_none());
    assert!(left(&u).contains("could not compute"), "{}", left(&u));
    assert!(!u.report.steps.join("\n").contains("secret-bearing"));
}

#[test]
fn no_backup_skips_the_step() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    u.o.no_backup = true;
    assert!(plan(&mut u, &layout).unwrap().is_none());
    assert!(left(&u).contains("--no-backup"), "{}", left(&u));
    assert!(host.calls().iter().all(|c| !c.contains(&"up".to_owned())));
}

#[test]
fn files_that_no_longer_render_the_running_definition_are_left_with_the_fix() {
    let (layout, host) = standard();
    host.set(|s| s.previous_hash = Some("3333333333333333cccc".into()));
    let mut u = update(&host, &layout);
    assert!(plan(&mut u, &layout).unwrap().is_none());
    let line = left(&u);
    assert!(line.contains("no longer render"), "{line}");
    // It names the files to put back, never an unchecked recreate.
    assert!(line.contains("Put back the compose files"), "{line}");
    assert!(!line.contains("up -d"), "{line}");
}

#[test]
fn another_bank_volume_refuses_before_anything_changes() {
    let (layout, host) = standard();
    host.set(|s| s.release = rendered(None, "999:999", "some-other-volume"));
    let mut u = update(&host, &layout);
    let error = plan(&mut u, &layout).unwrap_err();
    assert!(
        error
            .message
            .contains("mounts volume some-other-volume at /var/lib/postgresql"),
        "{}",
        error.message
    );
    assert!(error.message.contains("Nothing was changed"));
}

#[test]
fn another_bind_directory_refuses_compared_compose_to_compose() {
    let (layout, host) = standard();
    let bind = |source: &str| {
        json!({"services": {PG_SERVICE: {"image": IMAGE, "user": "999:999",
            "volumes": [{"type": "bind", "source": source, "target": "/var/lib/postgresql"}]}}})
    };
    host.set(|s| {
        // Docker Desktop reports the bind source translated; never compared.
        s.container["Mounts"] = json!([{"Type": "bind", "Source": "/run/desktop/mnt/host/c/bank", "Destination": "/var/lib/postgresql"}]);
        s.previous = bind("C:\\bank");
        s.release = bind("C:\\bank");
    });
    let mut u = update(&host, &layout);
    assert!(
        plan(&mut u, &layout).unwrap().is_some(),
        "the same bind passes"
    );
    host.set(|s| s.release = bind("C:\\elsewhere"));
    let mut u = update(&host, &layout);
    let error = plan(&mut u, &layout).unwrap_err();
    assert!(
        error.message.contains("bind C:\\elsewhere"),
        "{}",
        error.message
    );
}

#[test]
fn a_different_pgdata_in_the_definition_refuses() {
    let (layout, host) = standard();
    host.set(|s| s.release = rendered(Some("/var/lib/postgresql/data"), "999:999", BANK));
    let mut u = update(&host, &layout);
    let error = plan(&mut u, &layout).unwrap_err();
    assert!(
        error.message.contains("new, empty cluster"),
        "{}",
        error.message
    );
}

#[test]
fn a_different_pgdata_in_the_pulled_image_refuses_before_the_backup() {
    let (layout, host) = standard();
    host.set(|s| s.image_pgdata = Some("/var/lib/postgresql/data".into()));
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().unwrap();
    let error = u.postgres_pull(&plan).unwrap_err();
    assert!(error.message.contains("'s default"), "{}", error.message);
    assert!(host.ups().is_empty());
}

#[test]
fn a_data_directory_another_uid_owns_refuses_without_changing_ownership() {
    let (layout, host) = standard();
    host.set(|s| s.owner = "0".into());
    let mut u = update(&host, &layout);
    let error = plan(&mut u, &layout).unwrap_err();
    assert!(
        error
            .message
            .contains("owned by uid 0, but this release runs PostgreSQL as uid 999"),
        "{}",
        error.message
    );
    assert!(host.calls().iter().all(|c| !c.iter().any(|a| a == "chown")));
}

#[test]
fn a_named_user_is_not_compared_by_number() {
    let (layout, host) = standard();
    host.set(|s| {
        s.owner = "999".into();
        s.release = rendered(None, "postgres", BANK);
    });
    let mut u = update(&host, &layout);
    assert!(plan(&mut u, &layout).unwrap().is_some());
}

#[test]
fn an_unreadable_cluster_identity_refuses() {
    let (layout, host) = standard();
    host.set(|s| s.identity = "garbage".into());
    let mut u = update(&host, &layout);
    let error = plan(&mut u, &layout).unwrap_err();
    assert!(
        error.message.contains("pg_controldata"),
        "{}",
        error.message
    );
}

#[test]
fn a_stack_override_keeps_its_place_after_the_release_overlay() {
    let layout = layout(&["override.yml"]);
    let labelled = labelled(&layout, &["override.yml"]);
    let files = release_files(&labelled, &layout.archive);
    assert_eq!(
        files,
        vec![
            layout.archive.join("docker-compose.yml"),
            layout.archive.join("docker-compose.ghcr.yml"),
            layout.root.join("stack").join("override.yml"),
        ]
    );
    // A checkout-built stack with no GHCR overlay gets the release's straight
    // after the base, ahead of every override.
    let files = release_files(
        &[
            layout.old.join("docker-compose.yml"),
            layout.root.join("stack").join("override.yml"),
        ],
        &layout.archive,
    );
    assert_eq!(files[1], layout.archive.join("docker-compose.ghcr.yml"));
    assert_eq!(files[2], layout.root.join("stack").join("override.yml"));
}

#[test]
fn the_updaters_own_overlays_are_dropped_from_the_release_files_only() {
    let layout = layout(&[]);
    let own = layout
        .data
        .join("update-engine")
        .join("docker-compose.rollback-pg-1-2.json");
    let labelled = vec![
        layout.old.join("docker-compose.yml"),
        layout.old.join("docker-compose.ghcr.yml"),
        own.clone(),
    ];
    assert!(!release_files(&labelled, &layout.archive).contains(&own));
}

#[test]
fn the_python_steps_versioned_bundle_counts_as_packaged() {
    let root = seams::temp_root()
        .join(".pseudolife-mcp")
        .join("compose")
        .join("0.27.0-0123456789ab");
    assert!(packaged(&root.join("docker-compose.yml")));
    assert!(!packaged(&root.join("override.yml")));
    let other = seams::temp_root()
        .join("elsewhere")
        .join("0.27.0-0123456789ab");
    assert!(!packaged(&other.join("docker-compose.yml")));
}

#[test]
fn rollback_references_drop_digests_and_keep_registry_ports() {
    assert_eq!(rollback_reference(IMAGE, "s"), format!("{IMAGE}-s"));
    assert_eq!(
        rollback_reference("ghcr.io/p/pg:18@sha256:abc", "s"),
        "ghcr.io/p/pg:18-s"
    );
    assert_eq!(
        rollback_reference("ghcr.io/p/pg@sha256:abc", "s"),
        "ghcr.io/p/pg:latest-s"
    );
    assert_eq!(
        rollback_reference("registry:5000/pg", "s"),
        "registry:5000/pg:latest-s"
    );
    assert_eq!(
        rollback_reference("registry:5000/pg:18", "s"),
        "registry:5000/pg:18-s"
    );
}

fn applied(host: &Host, layout: &Layout) -> (Update, Result<String>) {
    let mut u = update(host, layout);
    let plan = plan(&mut u, layout).unwrap().expect("a plan");
    u.postgres_pull(&plan).unwrap();
    let result = u.postgres_apply(&plan, "daemon-id");
    (u, result)
}

#[test]
fn a_healthy_recreate_on_the_same_cluster_keeps_the_restore_in_the_report() {
    let (layout, host) = standard();
    let (u, result) = applied(&host, &layout);
    let restore = result.unwrap();
    let ups = host.ups();
    assert_eq!(ups.len(), 1, "{ups:?}");
    let up = &ups[0];
    assert!(
        up.ends_with(
            &[
                "up",
                "-d",
                "--no-deps",
                "--no-build",
                "--timeout",
                PG_STOP_TIMEOUT,
                "--pull",
                "never",
                PG_SERVICE
            ]
            .map(str::to_owned)
        ),
        "{up:?}"
    );
    assert!(up.iter().any(|a| Path::new(a).starts_with(&layout.archive)));
    // The rollback tag is taken before the recreate.
    let calls = host.calls();
    let tag = calls.iter().position(|c| c[0] == "tag").unwrap();
    let recreate = calls
        .iter()
        .position(|c| c.contains(&"up".to_owned()))
        .unwrap();
    assert!(tag < recreate);
    assert_eq!(calls[tag][1], "sha256:oldimage");
    assert!(
        restore.contains("--timeout 120 --pull never --force-recreate pseudolife-pg"),
        "{restore}"
    );
    assert_eq!(u.report.postgres.as_ref().unwrap()["state"], "recreated");
    assert_eq!(u.report.rollback["postgres"]["restore"], json!(restore));
    let overlay = PathBuf::from(u.report.rollback["postgres"]["overlay"].as_str().unwrap());
    assert!(overlay.starts_with(&layout.data));
    let body: Value = serde_json::from_slice(&fs::read(&overlay).unwrap()).unwrap();
    assert_eq!(
        body["services"][PG_SERVICE]["image"],
        u.report.rollback["postgres"]["tag"]
    );
    assert!(
        !host
            .calls()
            .iter()
            .any(|c| c.first().map(String::as_str) == Some("down"))
    );
}

fn assert_restored(host: &Host, u: &Update, error: &UpdateError, cause: &str) {
    assert!(error.message.contains(cause), "{}", error.message);
    assert!(
        error.message.contains(
            "its previous container is running again and healthy, and the daemon was not changed"
        ),
        "{}",
        error.message
    );
    let ups = host.ups();
    assert_eq!(ups.len(), 2, "{ups:?}");
    let restore = &ups[1];
    assert!(
        restore.ends_with(&["--pull", "never", "--force-recreate", PG_SERVICE].map(str::to_owned)),
        "{restore:?}"
    );
    // Rollback fidelity: the files the old container was created from, plus
    // the overlay naming the tagged old image, never the release's files.
    assert!(
        restore
            .iter()
            .any(|a| Path::new(a).starts_with(layout_old(host)))
    );
    assert!(
        !restore
            .iter()
            .any(|a| Path::new(a).starts_with(&host.archive))
    );
    assert!(
        restore
            .iter()
            .any(|a| a.contains("docker-compose.rollback-pg-"))
    );
    assert_eq!(u.report.postgres.as_ref().unwrap()["state"], "restored");
    let report = serde_json::to_string(&u.report).unwrap();
    assert!(!report.contains("secret-row-value"), "{report}");
    assert!(!error.message.contains("secret-row-value"));
}

fn layout_old(host: &Host) -> PathBuf {
    host.archive.parent().unwrap().join("0.27.0")
}

#[test]
fn a_container_that_never_becomes_healthy_restores_the_old_one() {
    let (layout, host) = standard();
    host.set(|s| s.comes = Comes::Unhealthy);
    let (u, result) = applied(&host, &layout);
    let error = result.unwrap_err();
    assert_restored(&host, &u, &error, "its healthcheck reports unhealthy");
    assert_eq!(u.report.postgres.as_ref().unwrap()["daemon"], "healthy");
}

#[test]
fn another_cluster_after_the_recreate_is_a_failure_and_restores() {
    let (layout, host) = standard();
    host.set(|s| s.comes = Comes::OtherCluster);
    let (u, result) = applied(&host, &layout);
    let error = result.unwrap_err();
    assert_restored(&host, &u, &error, "came up on a different cluster");
}

#[test]
fn a_failed_compose_up_restores_and_never_prints_its_output() {
    let (layout, host) = standard();
    host.set(|s| s.comes = Comes::UpFailsAfterStop);
    let (u, result) = applied(&host, &layout);
    let error = result.unwrap_err();
    assert_restored(&host, &u, &error, "docker compose up exited 1");
    assert!(!error.message.contains("hunter2"));
    assert!(!u.report.steps.join("\n").contains("hunter2"));
}

#[test]
fn an_interrupt_after_the_recreate_ends_in_the_restore() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().unwrap();
    let watched = host.clone();
    // The interrupt arrives once the recreate has run.
    u.interrupt_probe = Some(Box::new(move || !watched.ups().is_empty()));
    let error = u.postgres_apply(&plan, "daemon-id").unwrap_err();
    assert_restored(&host, &u, &error, "the update was interrupted");
    assert_eq!(error.exit_code, 130);
    // The daemon check after the restore ran: the interrupt was taken.
    assert_eq!(u.report.postgres.as_ref().unwrap()["daemon"], "healthy");
}

#[test]
fn an_interrupt_before_compose_replaced_the_container_still_recreates_it() {
    // The engine goes on stopping a container after the Compose client that
    // asked is interrupted, so after an interrupt one that still reads as
    // running and healthy is recreated, not trusted.
    let (layout, host) = standard();
    host.set(|s| s.comes = Comes::UpFails);
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().unwrap();
    let watched = host.clone();
    u.interrupt_probe = Some(Box::new(move || !watched.ups().is_empty()));
    let error = u.postgres_apply(&plan, "daemon-id").unwrap_err();
    assert_restored(&host, &u, &error, "the update was interrupted");
    assert!(
        !u.report
            .steps
            .iter()
            .any(|s| s.contains("did not replace the previous PostgreSQL container")),
        "{:?}",
        u.report.steps
    );
}

#[test]
fn a_failed_restore_names_the_command_that_brings_it_back() {
    let (layout, host) = standard();
    host.set(|s| {
        s.comes = Comes::Unhealthy;
        s.restore_fails = true;
    });
    let (u, result) = applied(&host, &layout);
    let error = result.unwrap_err();
    assert!(
        error
            .message
            .contains("restoring its previous container failed too"),
        "{}",
        error.message
    );
    assert!(
        error
            .message
            .contains("--pull never --force-recreate pseudolife-pg"),
        "{}",
        error.message
    );
    assert_eq!(
        u.report.postgres.as_ref().unwrap()["state"],
        "restore_failed"
    );
}

#[test]
fn a_rollback_tag_naming_another_image_refuses_before_the_recreate() {
    let (layout, host) = standard();
    host.set(|s| s.existing_tag = Some("sha256:someotherimage".into()));
    let (_, result) = applied(&host, &layout);
    let error = result.unwrap_err();
    assert!(
        error.message.contains("already names another image"),
        "{}",
        error.message
    );
    assert!(host.ups().is_empty());
}

#[test]
fn a_container_that_changed_during_the_backup_refuses_before_the_recreate() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().unwrap();
    host.set(|s| s.container["Id"] = json!("replaced"));
    let error = u.postgres_apply(&plan, "daemon-id").unwrap_err();
    assert!(
        error.message.contains("Nothing was deployed"),
        "{}",
        error.message
    );
    assert!(host.ups().is_empty());
    assert!(!host.calls().iter().any(|c| c[0] == "tag"));
}

#[test]
fn a_daemon_that_does_not_recover_is_restarted_once_by_its_recorded_id() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    u.health_probe = Some(|| None);
    let error = u.daemon_after_postgres("recorded-daemon-id").unwrap_err();
    assert!(
        error.message.contains("after a restart"),
        "{}",
        error.message
    );
    let restarts: Vec<_> = host
        .calls()
        .into_iter()
        .filter(|c| c[0] == "restart")
        .collect();
    assert_eq!(
        restarts,
        vec![vec!["restart".to_owned(), "recorded-daemon-id".to_owned()]]
    );
}

/// The step against a real Docker host, on a disposable PostgreSQL container
/// and volume it creates itself: an older definition holding a row is moved
/// to a release's, on the same cluster with the row intact, and then a
/// release whose container never becomes healthy is restored. It refuses to
/// start while a `pseudolife-mcp-postgres` container of any other project
/// exists, and it leaves its container, volume and rollback tags for the
/// caller to remove (project `pl-pg-probe`, volume `pl-pg-probe-bank`).
#[test]
#[ignore = "drives a real Docker host; run by hand on a Linux dev box with PSEUDOLIFE_PG_PROBE=1 (#2170)"]
fn a_real_container_moves_to_the_release_definition_and_a_failed_one_is_restored() {
    if std::env::var_os("PSEUDOLIFE_PG_PROBE").is_none() {
        eprintln!("PSEUDOLIFE_PG_PROBE is not set; nothing was run");
        return;
    }
    const PROJECT: &str = "pl-pg-probe";
    let docker = std::env::var("PSEUDOLIFE_DOCKER").unwrap_or_else(|_| "docker".into());
    let run = |args: &[&str]| {
        let out = std::process::Command::new(&docker)
            .args(args)
            .output()
            .expect("docker runs");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).trim().to_owned(),
        )
    };
    let (exists, owner) = run(&[
        "inspect",
        "-f",
        "{{index .Config.Labels \"com.docker.compose.project\"}}",
        PG_CONTAINER,
    ]);
    assert!(
        !exists || owner == PROJECT,
        "a {PG_CONTAINER} container of project {owner:?} exists: this probe only runs where it is its own"
    );
    let definition = |extra: &str| {
        format!(
            "services:\n  {PG_SERVICE}:\n    image: postgres:17\n    container_name: {PG_CONTAINER}\n    environment: {{POSTGRES_USER: probe, POSTGRES_PASSWORD: probe, POSTGRES_DB: probe}}\n    volumes: [\"pgdata:/var/lib/postgresql/data\"]\n{extra}volumes:\n  pgdata: {{name: {PROJECT}-bank}}\n"
        )
    };
    let healthy = "    healthcheck: {test: [\"CMD-SHELL\", \"pg_isready -U probe -d probe\"], interval: 2s, timeout: 3s, retries: 15}\n";
    let layout = layout(&[]);
    fs::write(layout.old.join("docker-compose.yml"), definition(healthy)).unwrap();
    fs::write(
        layout.archive.join("docker-compose.yml"),
        definition(&format!(
            "    user: \"999:999\"\n    command: [\"postgres\", \"-c\", \"shared_buffers=64MB\"]\n{healthy}"
        )),
    )
    .unwrap();
    let failing = layout.archive.parent().unwrap().join("0.29.0");
    fs::create_dir_all(&failing).unwrap();
    for name in release::COMPOSE_FILES {
        fs::write(failing.join(name), "services: {}\n").unwrap();
    }
    fs::write(
        failing.join("docker-compose.yml"),
        definition("    user: \"999:999\"\n    healthcheck: {test: [\"CMD\", \"false\"], interval: 1s, timeout: 1s, retries: 1}\n"),
    )
    .unwrap();
    let old: Vec<String> = labelled(&layout, &[])
        .iter()
        .flat_map(|f| ["-f".to_owned(), f.display().to_string()])
        .collect();
    let mut up = vec!["compose", "-p", PROJECT];
    up.extend(old.iter().map(String::as_str));
    up.extend(["up", "-d", "--wait"]);
    assert!(run(&up).0, "the older definition starts");
    let psql = |sql: &str| {
        run(&[
            "exec",
            PG_CONTAINER,
            "psql",
            "-U",
            "probe",
            "-d",
            "probe",
            "-tAc",
            sql,
        ])
    };
    assert!(psql("CREATE TABLE IF NOT EXISTS kept (v text); INSERT INTO kept VALUES ('row')").0);
    let identity = || {
        run(&[
            "exec",
            PG_CONTAINER,
            "sh",
            "-c",
            IDENTITY,
            "sh",
            "/var/lib/postgresql/data",
        ])
        .1
    };
    let cluster = identity();
    assert!(!cluster.is_empty());
    let label = || {
        run(&[
            "inspect",
            "-f",
            "{{index .Config.Labels \"com.docker.compose.config-hash\"}}",
            PG_CONTAINER,
        ])
        .1
    };
    let env: Environment = [("PSEUDOLIFE_IMAGE_TAG".to_owned(), "0.28.0".to_owned())].into();
    let probe = |archive: &Path| {
        let mut u = Update::new(Options::parse(vec![]).unwrap());
        u.o.as_json = true;
        u.o.health_retries = 30;
        u.o.health_delay_ms = 1000;
        u.health_probe = Some(|| Some(json!({"status": "ok"})));
        u.data_override = Some(layout.data.clone());
        let plan = u
            .postgres_plan(&Inputs {
                project: PROJECT,
                env_files: &[],
                env: &env,
                archive,
            })
            .unwrap();
        (u, plan)
    };

    // The release's definition: recreated on the same cluster, row intact.
    let before = label();
    let (mut u, plan) = probe(&layout.archive);
    let plan = plan.expect("an older definition plans a recreate");
    u.postgres_pull(&plan).unwrap();
    u.postgres_apply(&plan, "no-daemon").unwrap();
    let moved = label();
    assert_ne!(moved, before);
    assert_eq!(identity(), cluster);
    assert_eq!(psql("SELECT v FROM kept").1, "row");
    assert_eq!(
        run(&["inspect", "-f", "{{.Config.User}}", PG_CONTAINER]).1,
        "999:999"
    );
    eprintln!("recreated: {:?}", u.report.postgres);

    // A rerun finds it in line and changes nothing.
    let (u, plan) = probe(&layout.archive);
    assert!(plan.is_none());
    assert!(
        u.report.steps.iter().any(|s| s.contains("already matches")),
        "{:?}",
        u.report.steps
    );
    assert_eq!(label(), moved);

    // A release whose container never becomes healthy: the previous one is
    // restored from its recorded definition, same cluster, row intact.
    let (mut u, plan) = probe(&failing);
    let plan = plan.expect("a differing definition plans a recreate");
    u.postgres_pull(&plan).unwrap();
    let error = u.postgres_apply(&plan, "no-daemon").unwrap_err();
    eprintln!("failed as expected: {}", error.message);
    assert_eq!(u.report.postgres.as_ref().unwrap()["state"], "restored");
    // The previous definition again, on the image its rollback tag pins (so
    // its hash is that of the previous files plus the rollback overlay).
    assert_eq!(
        run(&["inspect", "-f", "{{.Config.Image}}", PG_CONTAINER]).1,
        u.report.rollback["postgres"]["tag"].as_str().unwrap()
    );
    assert!(
        run(&["inspect", "-f", "{{json .Config.Cmd}}", PG_CONTAINER])
            .1
            .contains("shared_buffers=64MB")
    );
    let health = || run(&["inspect", "-f", "{{.State.Health.Status}}", PG_CONTAINER]).1;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while health() != "healthy" && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    assert_eq!(health(), "healthy");
    assert_eq!(identity(), cluster);
    assert_eq!(psql("SELECT v FROM kept").1, "row");

    // The next update finds the restored container's files still render it
    // and moves it off the rollback tag onto the release's definition.
    let (mut u, plan) = probe(&layout.archive);
    let plan = plan.expect("a restored container plans the release again");
    u.postgres_pull(&plan).unwrap();
    u.postgres_apply(&plan, "no-daemon").unwrap();
    assert_eq!(label(), moved);
    assert_eq!(identity(), cluster);
    assert_eq!(psql("SELECT v FROM kept").1, "row");
}

#[test]
fn a_compose_up_that_never_replaced_the_container_leaves_it_running() {
    let (layout, host) = standard();
    host.set(|s| s.comes = Comes::UpFails);
    let (u, result) = applied(&host, &layout);
    let error = result.unwrap_err();
    // Recreating a container that still serves would only stop it.
    assert_eq!(host.ups().len(), 1, "{:?}", host.ups());
    assert!(
        error.message.contains("running again and healthy"),
        "{}",
        error.message
    );
    assert!(
        u.report
            .steps
            .iter()
            .any(|s| s.contains("did not replace the previous PostgreSQL container")),
        "{:?}",
        u.report.steps
    );
    assert!(!error.message.contains("hunter2"));
}

#[test]
fn files_that_change_during_the_backup_stop_the_recreate() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    u.postgres_pull(&plan).unwrap();
    // An override edited while the backup ran.
    host.set(|s| s.release_hash = Some("3333333333333333cccc".into()));
    let error = u.postgres_apply(&plan, "daemon-id").unwrap_err();
    assert!(
        error.message.contains("changed during the backup"),
        "{}",
        error.message
    );
    assert!(error.message.contains("Nothing was deployed"));
    assert!(host.ups().is_empty());
    assert!(!host.calls().iter().any(|c| c[0] == "tag"));
}

fn bank_running() -> Value {
    json!({"Mounts": [{"Type": "volume", "Name": BANK, "Destination": "/var/lib/postgresql"}]})
}

#[test]
fn a_changed_volume_subpath_refuses_compared_compose_to_compose() {
    let previous = rendered(None, "", BANK);
    let mut release = rendered(None, "999:999", BANK);
    release["services"][PG_SERVICE]["volumes"][0]["volume"] = json!({"subpath": "copy"});
    let error = check_mounts(&bank_running(), &release, &previous).unwrap_err();
    assert!(error.message.contains("subpath copy"), "{}", error.message);
    // Near miss: the same subpath on both sides is the same bank.
    let mut both = previous.clone();
    both["services"][PG_SERVICE]["volumes"][0]["volume"] = json!({"subpath": "copy"});
    check_mounts(&bank_running(), &release, &both).unwrap();
}

#[test]
fn a_mount_the_release_adds_over_the_bank_refuses() {
    let previous = rendered(None, "", BANK);
    let mut release = rendered(None, "999:999", BANK);
    release["services"][PG_SERVICE]["volumes"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({"type": "bind", "source": "/srv/elsewhere", "target": "/var/lib/postgresql/18"}),
        );
    let error = check_mounts(&bank_running(), &release, &previous).unwrap_err();
    assert!(
        error
            .message
            .contains("over the persistent mount at /var/lib/postgresql"),
        "{}",
        error.message
    );
    // Near miss: a new mount elsewhere (an init script) hides nothing.
    let mut init = rendered(None, "999:999", BANK);
    init["services"][PG_SERVICE]["volumes"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({"type": "bind", "source": "/srv/init", "target": "/docker-entrypoint-initdb.d"}),
        );
    check_mounts(&bank_running(), &init, &previous).unwrap();
}

#[test]
fn a_container_in_line_but_unhealthy_is_reported_not_called_current() {
    let (layout, host) = standard();
    host.set(|s| {
        s.release_hash = Some(OLD_HASH.into());
        s.health = "unhealthy".into();
    });
    let mut u = update(&host, &layout);
    assert!(plan(&mut u, &layout).unwrap().is_none());
    let steps = &u.report.steps;
    assert!(
        steps
            .iter()
            .any(|s| s.starts_with("WARNING: ") && s.contains("not healthy (running, unhealthy)")),
        "{steps:?}"
    );
    assert!(!steps.iter().any(|s| s.contains("nothing to change")));
    assert!(host.ups().is_empty());
}

#[test]
fn a_recreate_that_succeeded_can_be_put_back_from_its_overlay() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    u.postgres_pull(&plan).unwrap();
    u.postgres_apply(&plan, "daemon-id").unwrap();
    assert_eq!(u.postgres_put_back(&plan, None), Ok(()));
    let ups = host.ups();
    assert_eq!(ups.len(), 2, "{ups:?}");
    let back = &ups[1];
    assert!(
        back.ends_with(&["--pull", "never", "--force-recreate", PG_SERVICE].map(str::to_owned))
    );
    assert!(
        back.iter()
            .any(|a| a.contains("docker-compose.rollback-pg-"))
    );
    assert!(!back.iter().any(|a| Path::new(a).starts_with(&host.archive)));
}

/// The guard in front of `pg_controldata`, run by a real `sh` against a live
/// process standing in for the postmaster (Linux: it reads `/proc`).
#[cfg(target_os = "linux")]
#[test]
fn the_identity_guard_needs_the_live_server_to_use_the_probed_directory() {
    let root = std::env::temp_dir().join(format!("pl-identity-{}", uuid::Uuid::new_v4().simple()));
    let data = root.join("data");
    let other = root.join("other");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let mut server = std::process::Command::new("sleep")
        .arg("60")
        .current_dir(&data)
        .spawn()
        .unwrap();
    let mut elsewhere = std::process::Command::new("sleep")
        .arg("60")
        .current_dir(&other)
        .spawn()
        .unwrap();
    let guard = |pid: u32, recorded: &std::path::Path| {
        std::fs::write(
            data.join("postmaster.pid"),
            format!("{pid}\n{}\n1700000000\n5432\n", recorded.display()),
        )
        .unwrap();
        std::process::Command::new("sh")
            .args(["-c", IDENTITY_GUARD, "sh"])
            .arg(&data)
            .status()
            .unwrap()
            .success()
    };
    // The live server runs from the probed directory and records it.
    assert!(guard(server.id(), &data));
    // A stale postmaster.pid naming another directory (a data_directory
    // setting elsewhere): a live pid such as 1 is not enough.
    assert!(!guard(server.id(), &other));
    // The live process named runs from somewhere else.
    assert!(!guard(elsewhere.id(), &data));
    server.kill().unwrap();
    server.wait().unwrap();
    elsewhere.kill().unwrap();
    elsewhere.wait().unwrap();
    // No live process.
    assert!(!guard(server.id(), &data));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_put_back_refuses_when_the_previous_files_changed() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    u.postgres_pull(&plan).unwrap();
    u.postgres_apply(&plan, "daemon-id").unwrap();
    host.set(|s| s.previous_hash = Some("3333333333333333cccc".into()));
    let refused = u.postgres_put_back(&plan, None).unwrap_err();
    assert!(
        refused.why.contains("changed since this run read them"),
        "{}",
        refused.why
    );
    assert!(refused.files_changed);
    assert_eq!(host.ups().len(), 1, "only the forward recreate ran");
}

#[test]
fn an_interrupt_after_a_healthy_recreate_checks_the_daemon() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    u.postgres_pull(&plan).unwrap();
    u.signal_probe = Some(2);
    let error = u.postgres_apply(&plan, "daemon-id").unwrap_err();
    assert_eq!(error.exit_code, 130);
    assert!(
        error
            .message
            .contains("came up healthy on this release's definition (same cluster), and the daemon reports healthy on it"),
        "{}",
        error.message
    );
    assert!(
        u.report
            .steps
            .iter()
            .any(|s| s == "the daemon reports healthy on the PostgreSQL container"),
        "{:?}",
        u.report.steps
    );
}

#[test]
fn the_way_back_is_written_before_the_recreate() {
    let (layout, host) = standard();
    let (u, result) = applied(&host, &layout);
    result.unwrap();
    let steps = &u.report.steps;
    let back = steps
        .iter()
        .position(|s| {
            s.starts_with("PostgreSQL rollback overlay: ")
                && s.contains("--force-recreate pseudolife-pg")
        })
        .expect("the rollback line");
    let recreating = steps
        .iter()
        .position(|s| s.starts_with("recreating the PostgreSQL container"))
        .expect("the recreate line");
    assert!(back < recreating, "{steps:?}");
    assert!(
        steps[back].contains("docker-compose.rollback-pg-"),
        "{steps:?}"
    );
}

#[test]
fn both_recreates_give_postgres_time_to_stop() {
    let (layout, host) = standard();
    host.set(|s| s.comes = Comes::Unhealthy);
    let (_u, result) = applied(&host, &layout);
    result.unwrap_err();
    let ups = host.ups();
    assert_eq!(ups.len(), 2, "{ups:?}");
    for up in &ups {
        assert!(
            up.windows(2)
                .any(|w| w[0] == "--timeout" && w[1] == PG_STOP_TIMEOUT),
            "{up:?}"
        );
    }
}

#[test]
fn a_daemon_healthy_on_the_new_container_keeps_it_with_the_way_back() {
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(settled.kept && !settled.restored, "{settled:?}");
    assert_eq!(settled.signal, 0);
    assert_eq!(settled.outcome, "the daemon reports healthy on it");
    assert!(
        settled
            .by_hand_line()
            .starts_with(" PostgreSQL's previous container, if it is wanted back:\n      "),
        "{}",
        settled.by_hand_line()
    );
    assert!(
        settled
            .by_hand_line()
            .contains("--force-recreate pseudolife-pg")
    );
    assert_eq!(u.report.postgres.as_ref().unwrap()["daemon"], "healthy");
    assert_eq!(host.ups().len(), 1);
}

#[test]
fn a_daemon_not_healthy_on_the_new_container_puts_the_previous_back() {
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    daemon_healthy_only_on_restored(&mut u, &host);
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(settled.restored && !settled.kept, "{settled:?}");
    assert_eq!(
        settled.outcome,
        "the daemon did not report healthy on it, so PostgreSQL's previous container is restored (same cluster) and the daemon reports healthy on it again"
    );
    assert_eq!(settled.by_hand_line(), "");
    let report = u.report.postgres.as_ref().unwrap();
    assert_eq!(report["state"], "restored");
    assert_eq!(report["daemon"], "healthy");
    let ups = host.ups();
    assert_eq!(ups.len(), 2, "{ups:?}");
    assert!(ups[1].contains(&"--force-recreate".to_owned()));
}

#[test]
fn a_daemon_still_not_healthy_after_the_put_back_says_so() {
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    u.health_probe = Some(|| None);
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(settled.restored, "{settled:?}");
    assert!(
        settled.outcome.contains(
            "so PostgreSQL's previous container is restored (same cluster) and the daemon still does not report healthy"
        ),
        "{}",
        settled.outcome
    );
    assert!(settled.outcome.contains("docker logs pseudolife-mcp"));
    let report = u.report.postgres.as_ref().unwrap();
    assert_eq!(report["state"], "restored");
    assert_eq!(report["daemon"], "unhealthy");
}

#[test]
fn a_failed_put_back_names_the_command_and_a_changed_file_comes_first() {
    for files_changed in [false, true] {
        let (layout, host) = standard();
        let (mut u, plan) = recreated(&host, &layout);
        u.health_probe = Some(|| None);
        host.set(|s| {
            if files_changed {
                s.previous_hash = Some("3333333333333333cccc".into());
            } else {
                s.restore_fails = true;
            }
        });
        let settled = u.postgres_settle(&plan, "daemon-id", false);
        assert!(!settled.kept && !settled.restored, "{settled:?}");
        assert!(
            settled.outcome.starts_with(
                "the daemon did not report healthy on it, and restoring PostgreSQL's previous container failed too ("
            ),
            "{}",
            settled.outcome
        );
        let line = settled.by_hand_line();
        let expected = if files_changed {
            " To bring PostgreSQL's previous container back by hand, put back the compose files and env file it was created from, then run:\n      "
        } else {
            " To bring PostgreSQL's previous container back by hand, run:\n      "
        };
        assert!(line.starts_with(expected), "{line}");
        assert!(line.contains("--force-recreate pseudolife-pg"), "{line}");
        assert_eq!(
            u.report.postgres.as_ref().unwrap()["state"],
            "restore_failed"
        );
        assert_eq!(u.report.postgres.as_ref().unwrap()["daemon"], "unhealthy");
    }
}

#[test]
fn an_interrupt_after_a_healthy_recreate_puts_postgres_back_when_the_daemon_is_not_healthy() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    u.postgres_pull(&plan).unwrap();
    daemon_healthy_only_on_restored(&mut u, &host);
    u.signal_probe = Some(2);
    let error = u.postgres_apply(&plan, "daemon-id").unwrap_err();
    assert_eq!(error.exit_code, 130);
    assert!(
        error.message.contains(
            "came up healthy on this release's definition (same cluster), and the daemon did not report healthy on it, so PostgreSQL's previous container is restored (same cluster) and the daemon reports healthy on it again"
        ),
        "{}",
        error.message
    );
    assert_eq!(u.report.postgres.as_ref().unwrap()["state"], "restored");
    assert_eq!(host.ups().len(), 2, "{:?}", host.ups());
}

#[test]
fn an_interrupt_during_the_put_back_runs_it_once_more_and_is_reported() {
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    daemon_healthy_only_on_restored(&mut u, &host);
    // The interrupt cuts the first put-back short.
    host.set(|s| s.restore_failures = 1);
    let watched = host.clone();
    u.interrupt_probe = Some(Box::new(move || {
        watched
            .ups()
            .iter()
            .any(|up| up.contains(&"--force-recreate".to_owned()))
    }));
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(settled.restored, "{settled:?}");
    assert_eq!(settled.signal, 2, "the interrupt is reported, not dropped");
    assert_eq!(host.ups().len(), 3, "{:?}", host.ups());
    assert!(
        u.report
            .steps
            .iter()
            .any(|s| s.contains("running it once more")),
        "{:?}",
        u.report.steps
    );
    assert_eq!(u.report.postgres.as_ref().unwrap()["daemon"], "healthy");
}

#[test]
fn an_interrupt_during_the_daemon_check_is_named_and_puts_postgres_back() {
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    daemon_healthy_only_on_restored(&mut u, &host);
    u.interrupt_probe = Some(Box::new(|| true));
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(settled.restored, "{settled:?}");
    assert_eq!(settled.signal, 2);
    assert!(
        settled.outcome.starts_with(
            "the daemon check was interrupted, so PostgreSQL's previous container is restored (same cluster) and the daemon reports healthy on it again"
        ),
        "{}",
        settled.outcome
    );
    assert!(
        u.report.steps.iter().any(|s| s.contains(
            "interrupted before the daemon reported healthy on this release's PostgreSQL definition"
        )),
        "{:?}",
        u.report.steps
    );
    // Not retried: the interrupt came before the put-back.
    assert_eq!(host.ups().len(), 2, "{:?}", host.ups());
}

fn force_recreates(host: &Host) -> usize {
    host.ups()
        .iter()
        .filter(|up| up.contains(&"--force-recreate".to_owned()))
        .count()
}

fn restarts(host: &Host) -> usize {
    host.calls().iter().filter(|c| c[0] == "restart").count()
}

/// An interrupt arriving inside the `scope`th cleanup scope once `when`
/// holds; it stays pending for the rest of that scope, as a real one does.
fn interrupt_in_scope(u: &mut Update, host: &Host, scope: u32, when: fn(&Host) -> bool) {
    let watched = host.clone();
    u.cleanup_interrupt_probe = Some(Box::new(move |now| now == scope && when(&watched)));
}

#[test]
fn a_put_back_whose_up_returned_is_finished_without_another_up() {
    // The interrupt lands in the wait after the put-back's `up` exited 0:
    // the previous container is already back, and recreating it again
    // would stop it.
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    daemon_healthy_only_on_restored(&mut u, &host);
    interrupt_in_scope(&mut u, &host, 1, |h| force_recreates(h) > 0);
    let watched = host.clone();
    // The interrupt stays pending once the cleanup scope ends.
    u.interrupt_probe = Some(Box::new(move || force_recreates(&watched) > 0));
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(settled.restored, "{settled:?}");
    assert_eq!(settled.signal, 2);
    assert_eq!(force_recreates(&host), 1, "{:?}", host.ups());
    assert!(
        u.report.steps.iter().any(|s| s.contains(
            "interrupted after the previous container was recreated; waiting for it to report healthy once more"
        )),
        "{:?}",
        u.report.steps
    );
}

#[test]
fn a_further_interrupt_stops_the_put_back_retry() {
    // The first interrupt cuts the put-back's `up` short; the retry runs
    // `up` again, and a further interrupt during its wait stops it.
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    u.health_probe = Some(|| None);
    host.set(|s| s.restore_failures = 1);
    let watched = host.clone();
    u.interrupt_probe = Some(Box::new(move || force_recreates(&watched) > 0));
    interrupt_in_scope(&mut u, &host, 2, |h| force_recreates(h) > 1);
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(!settled.restored && !settled.kept, "{settled:?}");
    // The retry's `up` exited 0: the previous container was recreated, but
    // the interrupt stopped the checks that would confirm it.
    assert!(
        settled.outcome.contains(
            "and PostgreSQL's previous container was recreated, but the update was interrupted before it was confirmed healthy on the same cluster"
        ),
        "{}",
        settled.outcome
    );
    assert!(
        settled.by_hand_line().starts_with(
            " To bring PostgreSQL's previous container back by hand, check that pseudolife-mcp-postgres is running and healthy (docker ps), and if it is not, run:\n      "
        ),
        "{}",
        settled.by_hand_line()
    );
    assert_eq!(force_recreates(&host), 2, "{:?}", host.ups());
    let report = u.report.postgres.as_ref().unwrap();
    assert_eq!(report["state"], "restore_unconfirmed");
    assert_eq!(report["restore"], "the update was interrupted");
    assert_eq!(settled.signal, 2);
}

#[test]
fn after_a_taken_interrupt_a_second_one_stops_the_put_back() {
    // The signal postgres_apply took is the first interrupt: one that cuts
    // the put-back short is the second, so the put-back is not run again.
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    u.postgres_pull(&plan).unwrap();
    u.health_probe = Some(|| None);
    u.signal_probe = Some(2);
    host.set(|s| s.restore_failures = 1);
    let watched = host.clone();
    u.interrupt_probe = Some(Box::new(move || force_recreates(&watched) > 0));
    let error = u.postgres_apply(&plan, "daemon-id").unwrap_err();
    assert_eq!(error.exit_code, 130);
    assert_eq!(force_recreates(&host), 1, "{:?}", host.ups());
    assert!(
        !u.report
            .steps
            .iter()
            .any(|s| s.contains("running it once more")),
        "{:?}",
        u.report.steps
    );
    assert!(
        error
            .message
            .contains("restoring PostgreSQL's previous container failed too"),
        "{}",
        error.message
    );
    assert_eq!(
        u.report.postgres.as_ref().unwrap()["state"],
        "restore_failed"
    );
}

#[test]
fn after_a_taken_interrupt_a_second_one_during_the_daemon_check_keeps_postgres() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    u.postgres_pull(&plan).unwrap();
    u.health_probe = Some(|| None);
    u.signal_probe = Some(2);
    // The second interrupt comes once the daemon check restarted the daemon.
    let watched = host.clone();
    u.interrupt_probe = Some(Box::new(move || restarts(&watched) > 0));
    let error = u.postgres_apply(&plan, "daemon-id").unwrap_err();
    assert_eq!(error.exit_code, 130);
    assert_eq!(host.ups().len(), 1, "no put-back: {:?}", host.ups());
    assert!(
        error.message.contains(
            "and the daemon check was interrupted as well, so PostgreSQL was left on this release's definition without the daemon confirmed healthy on it; the daemon was not changed. The daemon was not confirmed healthy on it: check that "
        ),
        "{}",
        error.message
    );
    let report = u.report.postgres.as_ref().unwrap();
    assert_eq!(report["state"], "recreated");
    assert_eq!(report["daemon"], "interrupted");
}

#[test]
fn an_interrupted_daemon_check_after_the_put_back_is_recorded_as_interrupted() {
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    u.health_probe = Some(|| None);
    // During the second daemon check (the first one restarted the daemon).
    let watched = host.clone();
    u.cleanup_interrupt_probe = Some(Box::new(move |_| {
        force_recreates(&watched) > 0 && restarts(&watched) > 1
    }));
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(settled.restored, "{settled:?}");
    let report = u.report.postgres.as_ref().unwrap();
    assert_eq!(report["state"], "restored");
    assert_eq!(report["daemon"], "interrupted");
}

#[test]
fn an_interrupted_hash_check_is_reported_as_an_interrupt_not_changed_files() {
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    u.health_probe = Some(|| None);
    // The hash command is cut short (it fails) by an interrupt.
    host.set(|s| s.previous_hash = None);
    interrupt_in_scope(&mut u, &host, 1, |_| true);
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(!settled.restored && !settled.kept, "{settled:?}");
    assert!(
        settled
            .outcome
            .contains("the update was interrupted while it checked the files"),
        "{}",
        settled.outcome
    );
    assert!(
        settled
            .by_hand_line()
            .starts_with(" To bring PostgreSQL's previous container back by hand, run:\n      "),
        "{}",
        settled.by_hand_line()
    );
    assert_eq!(host.ups().len(), 1, "{:?}", host.ups());
}

#[test]
fn a_put_back_whose_up_failed_after_replacing_the_container_runs_up_again() {
    // What `up` returned decides, not what the container looks like: this
    // `up` replaced the container (now running and healthy) and then
    // exited non-zero, so the retry runs `up` again.
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    daemon_healthy_only_on_restored(&mut u, &host);
    host.set(|s| s.restore_replaces_then_fails = 1);
    let watched = host.clone();
    u.interrupt_probe = Some(Box::new(move || force_recreates(&watched) > 0));
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(settled.restored, "{settled:?}");
    assert_eq!(force_recreates(&host), 2, "{:?}", host.ups());
    assert!(
        u.report.steps.iter().any(|s| s
            == "the put-back was interrupted; running it once more (interrupt again to stop it)"),
        "{:?}",
        u.report.steps
    );
}

#[test]
fn an_interrupted_daemon_check_after_the_forward_restore_is_recorded_as_interrupted() {
    let (layout, host) = standard();
    host.set(|s| s.comes = Comes::Unhealthy);
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    u.postgres_pull(&plan).unwrap();
    u.health_probe = Some(|| None);
    // The interrupt comes once the daemon check restarted the daemon.
    let watched = host.clone();
    u.interrupt_probe = Some(Box::new(move || restarts(&watched) > 0));
    let error = u.postgres_apply(&plan, "daemon-id").unwrap_err();
    assert_eq!(error.exit_code, 130);
    let report = u.report.postgres.as_ref().unwrap();
    assert_eq!(report["state"], "restored");
    assert_eq!(report["daemon"], "interrupted");
}

#[test]
fn a_failed_put_back_after_an_interrupted_daemon_check_records_it() {
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    u.health_probe = Some(|| None);
    host.set(|s| s.restore_fails = true);
    let watched = host.clone();
    u.interrupt_probe = Some(Box::new(move || restarts(&watched) > 0));
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(!settled.restored && !settled.kept, "{settled:?}");
    let report = u.report.postgres.as_ref().unwrap();
    assert_eq!(report["state"], "restore_failed");
    assert_eq!(report["daemon"], "interrupted");
}

#[test]
fn a_cluster_check_cut_short_by_an_interrupt_reports_the_interrupt() {
    // The put-back's `up` exits 0 and its wait passes; the cluster check
    // then fails while an interrupt is pending: the interrupt is the cause.
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    u.health_probe = Some(|| None);
    host.set(|s| s.restore_other_cluster = true);
    let watched = host.clone();
    let reads = Arc::new(std::sync::atomic::AtomicU32::new(0));
    // Pending from the second read after the recreate (the wait reads once).
    u.cleanup_interrupt_probe = Some(Box::new(move |scope| {
        scope == 1
            && force_recreates(&watched) > 0
            && reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 1
    }));
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(!settled.restored, "{settled:?}");
    let report = u.report.postgres.as_ref().unwrap();
    assert_eq!(report["restore"], "the update was interrupted");
    assert_eq!(report["state"], "restore_unconfirmed");
}
