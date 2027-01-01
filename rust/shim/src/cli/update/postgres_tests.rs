//! The PostgreSQL step against a scripted Docker host (issue #2170).
use super::*;
use std::sync::{Arc, Mutex};

const OLD_HASH: &str = "1111111111111111aaaa";
const NEW_HASH: &str = "2222222222222222bbbb";
const IDENTITY_OK: &str = "7300000000000000001";
const PGDATA: &str = "/var/lib/postgresql/18/docker";
const BANK: &str = "pseudolife-mcp-bank-pg18";
const IMAGE: &str = "ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.28.0";
const PG_REPOSITORY: &str = "ghcr.io/pseudogiant-xr/pseudolife-pg";
/// The release image's id and creation time.
const RELEASE_ID: &str = "sha256:release";
const RELEASED: &str = "2026-07-01T00:00:00Z";
/// What [`IMAGE_FACTS`] prints in the published 0.28.0 image (measured on a
/// Linux dev box, 8 December 2026).
const BOOKWORM: &str = "os=debian
os_version=12
libc=glibc 2.36
icu=libicuuc.so.72
pg_major=18
pg_version=18.7-1.pgdg12+2
";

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
    /// What [`IMAGE_FACTS`] prints in the running container and in the
    /// release's image; `None` fails the command.
    running_facts: Option<String>,
    image_facts: Option<String>,
    existing_tag: Option<String>,
    /// (reference, created, image id) of each local image tag.
    images: Vec<(String, String, String)>,
    /// (container id, image id, running) of every container but PostgreSQL's.
    others: Vec<(String, String, bool)>,
    /// The one question about images or containers Docker does not answer.
    silent: Option<&'static str>,
    /// The same, for its first time only.
    silent_once: Option<&'static str>,
    /// The same, from the first pull on.
    silent_after_pull: Option<&'static str>,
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
            running_facts: Some(BOOKWORM.into()),
            image_facts: Some(BOOKWORM.into()),
            existing_tag: None,
            images: vec![],
            others: vec![],
            silent: None,
            silent_once: None,
            silent_after_pull: None,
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
            ["inspect", "-f", format, PG_CONTAINER] if format.contains("State.Status") => {
                state_answer(
                    format,
                    s.container["Id"].as_str().unwrap(),
                    &s.status,
                    &s.health,
                )
            }
            ["inspect", "-f", "{{json .Config.Env}}", PG_CONTAINER] => {
                (0, json!([format!("PGDATA={}", s.pgdata)]).to_string())
            }
            ["exec", PG_CONTAINER, "stat", ..] => (0, s.owner.clone()),
            ["exec", PG_CONTAINER, "sh", "-c", script] if *script == IMAGE_FACTS => s
                .running_facts
                .clone()
                .map_or((1, "Error".into()), |f| (0, f)),
            // Only the release's image, never started from a registry or
            // with its own entrypoint: a probe of any other image (the
            // running one) would compare the server with itself.
            [
                "run",
                "--rm",
                "--pull",
                "never",
                "--network",
                "none",
                "--cap-drop",
                "ALL",
                "--security-opt",
                "no-new-privileges:true",
                "--entrypoint",
                "sh",
                image,
                "-c",
                script,
            ] if *script == IMAGE_FACTS && *image == IMAGE => s
                .image_facts
                .clone()
                .map_or((126, "Error".into()), |f| (0, f)),
            ["exec", PG_CONTAINER, "sh", "-c", script, "sh", dir] if *script == IDENTITY => {
                if *dir == s.pgdata {
                    (0, s.identity.clone())
                } else {
                    (1, String::new())
                }
            }
            _ if s
                .silent
                .is_some_and(|question| a.join(" ").starts_with(question)) =>
            {
                (1, "Cannot connect to the Docker daemon".into())
            }
            _ if s
                .silent_once
                .is_some_and(|question| a.join(" ").starts_with(question)) =>
            {
                s.silent_once = None;
                (1, "Cannot connect to the Docker daemon".into())
            }
            ["pull", image] => {
                s.images.retain(|(name, ..)| name != image);
                s.images
                    .push(((*image).into(), RELEASED.into(), RELEASE_ID.into()));
                s.silent = s.silent_after_pull.or(s.silent);
                (0, String::new())
            }
            ["ps", "-q"] => (
                0,
                s.others
                    .iter()
                    .filter(|(_, _, running)| *running)
                    .map(|(id, ..)| format!("{id}\n"))
                    .chain(["postgres\n".to_owned()])
                    .collect(),
            ),
            ["ps", "-aq", "--filter", filter] => {
                let wanted = filter.strip_prefix("ancestor=").unwrap();
                let postgres = s.container["Image"].as_str().unwrap();
                (
                    0,
                    s.others
                        .iter()
                        .map(|(id, image, _)| (id.as_str(), image.as_str()))
                        .chain([("postgres", postgres)])
                        .filter(|(_, image)| *image == wanted)
                        .map(|(id, _)| format!("{id}\n"))
                        .collect(),
                )
            }
            ["inspect", "--format", "{{.Image}}", ids @ ..] => (
                0,
                ids.iter()
                    .map(|id| {
                        let image = s.others.iter().find(|(name, ..)| name == id).map_or_else(
                            || s.container["Image"].as_str().unwrap(),
                            |(_, image, _)| image,
                        );
                        format!("{image}\n")
                    })
                    .collect(),
            ),
            ["image", "ls", repository, ..] => (
                0,
                s.images
                    .iter()
                    .filter(|(name, ..)| name.starts_with(&format!("{repository}:")))
                    .map(|(name, ..)| format!("{name}\n"))
                    .collect(),
            ),
            ["image", "inspect", "--format", "{{.Created}}|{{.Id}}", name] => s
                .images
                .iter()
                .find(|(tag, ..)| tag == name)
                .map_or((1, "Error: No such image".into()), |(_, created, id)| {
                    (0, format!("{created}|{id}"))
                }),
            ["image", "inspect", "--format", "{{json .RepoTags}}", id] => {
                let tags: Vec<_> = s
                    .images
                    .iter()
                    .filter(|(_, _, of)| of == id)
                    .map(|(name, ..)| name)
                    .collect();
                if tags.is_empty() {
                    (1, "Error: No such image".into())
                } else {
                    (0, json!(tags).to_string())
                }
            }
            ["rmi", name] | ["image", "rm", name] => {
                let before = s.images.len();
                s.images.retain(|(tag, ..)| tag != name);
                (i32::from(s.images.len() == before), String::new())
            }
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
            ["image", "inspect", "-f", "{{.Id}}", name] => match &s.existing_tag {
                Some(id) => (0, id.clone()),
                None => s
                    .images
                    .iter()
                    .find(|(tag, ..)| tag == name)
                    .map_or((1, "Error: No such image".into()), |(_, _, id)| {
                        (0, id.clone())
                    }),
            },
            // A log line can hold bank data: it must never reach a report.
            ["logs", ..] => (0, "ERROR: duplicate key value (secret-row-value)".into()),
            ["tag", _, name] if repository_and_tag(name).1.len() > 128 => (
                1,
                "Error parsing reference: invalid reference format".into(),
            ),
            ["tag", id, name] => {
                s.images.retain(|(tag, ..)| tag != name);
                s.images
                    .push(((*name).into(), "2026-06-01T00:00:00Z".into(), (*id).into()));
                (0, String::new())
            }
            ["restart", ..] => (0, String::new()),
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
                    s.container["Image"] = json!("sha256:oldimage");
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
                s.container["Image"] = json!(RELEASE_ID);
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
    assert!(u.postgres_pull(&plan).unwrap());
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
    // Only Docker's word that there is none: an engine that is gone fails the
    // same `inspect`, and its reason says "no such" as well.
    for (out, expected) in [
        (
            "error: no such object: pseudolife-mcp-postgres\n",
            "external database",
        ),
        (
            "failed to connect to the docker API at unix:///var/run/docker.sock: connect: no such file or directory\n",
            "docker could not inspect",
        ),
        ("[]\n", "docker could not inspect"),
    ] {
        let (layout, host) = standard();
        let mut u = update(&host, &layout);
        u.command_script = Some(Box::new(move |_| (1, out.into())));
        assert!(plan(&mut u, &layout).unwrap().is_none());
        assert!(left(&u).contains(expected), "{out:?}: {}", left(&u));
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
fn a_rolled_back_postgres_gets_a_rollback_tag_docker_accepts() {
    // The installer keeps the service on the rollback tag it runs.
    let scope = "a".repeat(64);
    let rolled_back = format!("{PG_REPOSITORY}:18-0.35.0-pre-update-pl-{scope}-20270101-101112");
    for (image, named) in [
        (rolled_back.as_str(), format!("{PG_REPOSITORY}:18-0.35.0")),
        (
            "pseudolife-pg:18-pre-install-20270101-101112",
            "pseudolife-pg:18".to_owned(),
        ),
        (
            "registry:5000/my-pre-update-pg",
            "registry:5000/my-pre-update-pg:latest".to_owned(),
        ),
        (IMAGE, IMAGE.to_owned()),
    ] {
        assert_eq!(without_rollback(image), named);
        for suffix in [
            format!("pre-update-pl-{scope}-20270102-101112"),
            "pre-install-20270102-101112".to_owned(),
        ] {
            let tag = rollback_reference(&without_rollback(image), &suffix);
            assert!(repository_and_tag(&tag).1.len() <= MAX_TAG, "{tag}");
        }
    }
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
    assert!(u.postgres_pull(&plan).unwrap());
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
    // Update's own words for the way back (issue #2363 left them as they were).
    let steps = u.report.steps.join("\n");
    for words in [
        "; to bring the previous container back: ",
        "; restoring the previous one (docker logs pseudolife-mcp-postgres shows why)...",
        "the previous PostgreSQL container is running again and healthy (same cluster)",
    ] {
        assert!(steps.contains(words), "{words}: {steps}");
    }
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
            .contains("Bring the previous container back with:\n      "),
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
    assert!(u.postgres_pull(&plan).unwrap());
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
    assert!(u.postgres_pull(&plan).unwrap());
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
    assert!(u.postgres_pull(&plan).unwrap());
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
    assert!(u.postgres_pull(&plan).unwrap());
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
    let error = check_mounts(
        &bank_running(),
        &release,
        &previous,
        "pseudolife-mcp update",
    )
    .unwrap_err();
    assert!(error.message.contains("subpath copy"), "{}", error.message);
    // Near miss: the same subpath on both sides is the same bank.
    let mut both = previous.clone();
    both["services"][PG_SERVICE]["volumes"][0]["volume"] = json!({"subpath": "copy"});
    check_mounts(&bank_running(), &release, &both, "pseudolife-mcp update").unwrap();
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
    let error = check_mounts(
        &bank_running(),
        &release,
        &previous,
        "pseudolife-mcp update",
    )
    .unwrap_err();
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
    check_mounts(&bank_running(), &init, &previous, "pseudolife-mcp update").unwrap();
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
    assert!(u.postgres_pull(&plan).unwrap());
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
    assert!(u.postgres_pull(&plan).unwrap());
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
    assert!(u.postgres_pull(&plan).unwrap());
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
            .by_hand_line(&u)
            .starts_with(" PostgreSQL's previous container, if it is wanted back:\n      "),
        "{}",
        settled.by_hand_line(&u)
    );
    assert!(
        settled
            .by_hand_line(&u)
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
    assert_eq!(settled.by_hand_line(&u), "");
    assert!(
        u.report
            .steps
            .iter()
            .any(|s| s.starts_with(
                "WARNING: the daemon did not recover on this release's PostgreSQL definition: "
            ) && s.ends_with("; restoring the previous PostgreSQL container...")),
        "{:?}",
        u.report.steps
    );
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
        let line = settled.by_hand_line(&u);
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
        if files_changed {
            assert_eq!(
                u.report.postgres.as_ref().unwrap()["restore"],
                "the compose files or env file the previous pseudolife-pg container was created from changed since this run read them, so it was not recreated from them"
            );
        }
    }
}

#[test]
fn an_interrupt_after_a_healthy_recreate_puts_postgres_back_when_the_daemon_is_not_healthy() {
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    assert!(u.postgres_pull(&plan).unwrap());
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
            "interrupted before the daemon reported healthy on this release's PostgreSQL definition; restoring the previous PostgreSQL container..."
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
        settled.by_hand_line(&u).starts_with(
            " To bring PostgreSQL's previous container back by hand, check that pseudolife-mcp-postgres is running and healthy (docker ps), and if it is not, run:\n      "
        ),
        "{}",
        settled.by_hand_line(&u)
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
    assert!(u.postgres_pull(&plan).unwrap());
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
    assert!(u.postgres_pull(&plan).unwrap());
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
            .by_hand_line(&u)
            .starts_with(" To bring PostgreSQL's previous container back by hand, run:\n      "),
        "{}",
        settled.by_hand_line(&u)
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
    assert!(u.postgres_pull(&plan).unwrap());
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

/// What [`IMAGE_FACTS`] prints in upstream pgvector's unversioned pg18 tag
/// after its move to Debian 13 (Linux dev box, 8 December 2026).
const TRIXIE: &str = "os=debian\nos_version=13\nlibc=glibc 2.41\nicu=libicuuc.so.76\npg_major=18\npg_version=18.7-1.pgdg13+5\n";

/// Nothing past the pull: no backup-time step, rollback tag or recreate.
fn nothing_changed(host: &Host) {
    assert!(host.ups().is_empty(), "{:?}", host.calls());
    assert!(
        host.calls().iter().all(|c| c[0] != "tag"),
        "{:?}",
        host.calls()
    );
}

#[test]
fn a_release_image_on_other_collation_libraries_leaves_postgres_as_it_is() {
    // A bank created on Debian 12's glibc 2.36 must not move to Debian 13's
    // 2.41 in an update: its text indexes would be read in another order.
    let (layout, host) = standard();
    host.set(|s| s.image_facts = Some(TRIXIE.into()));
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    assert!(!u.postgres_pull(&plan).unwrap());
    let line = left(&u);
    for part in [
        "OS release 13 (running: 12)",
        "C library glibc 2.41 (running: glibc 2.36)",
        "ICU library libicuuc.so.76 (running: libicuuc.so.72)",
        "issue #2225",
        IMAGE,
    ] {
        assert!(line.contains(part), "{part:?} missing from {line}");
    }
    assert!(!line.contains("PostgreSQL major"), "{line}");
    assert_eq!(u.report.postgres.as_ref().unwrap()["state"], "left");
    nothing_changed(&host);
}

#[test]
fn a_host_already_on_other_libraries_is_not_moved_back() {
    // An installer host built on Debian 13 (a floating base) is not moved to
    // a Debian 12 release image either.
    let (layout, host) = standard();
    host.set(|s| s.running_facts = Some(TRIXIE.into()));
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    assert!(!u.postgres_pull(&plan).unwrap());
    assert!(
        left(&u).contains("C library glibc 2.36 (running: glibc 2.41)"),
        "{}",
        left(&u)
    );
    nothing_changed(&host);
}

#[test]
fn a_new_minor_release_on_the_same_libraries_moves() {
    // The near miss: PostgreSQL 18.8 built on the same Debian 12 libraries
    // keeps every collation, so the update recreates as before.
    let (layout, host) = standard();
    host.set(|s| {
        s.image_facts = Some(BOOKWORM.replace("18.7-1.pgdg12+2", "18.8-1.pgdg12+1"));
    });
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    assert!(u.postgres_pull(&plan).unwrap());
    assert!(
        !u.report
            .steps
            .iter()
            .any(|s| s.starts_with("PostgreSQL container left")),
        "{:?}",
        u.report.steps
    );
    u.postgres_apply(&plan, "daemon-id").unwrap();
    assert_eq!(host.ups().len(), 1);
}

#[test]
fn facts_that_cannot_be_read_leave_postgres_as_it_is() {
    for (running, image, whose) in [
        (
            None,
            Some(BOOKWORM),
            "the running pseudolife-mcp-postgres container",
        ),
        (Some(BOOKWORM), None, "this release's PostgreSQL image"),
    ] {
        let (layout, host) = standard();
        host.set(|s| {
            s.running_facts = running.map(str::to_owned);
            s.image_facts = image.map(str::to_owned);
        });
        let mut u = update(&host, &layout);
        let plan = plan(&mut u, &layout).unwrap().expect("a plan");
        assert!(!u.postgres_pull(&plan).unwrap());
        let line = left(&u);
        assert!(line.contains("could not read"), "{line}");
        assert!(line.contains(whose), "{whose:?} missing from {line}");
        assert!(line.contains("rerun pseudolife-mcp update"), "{line}");
        nothing_changed(&host);
    }
}

#[test]
fn a_fact_an_image_does_not_report_is_named_and_leaves_postgres() {
    // The probe ran, so a rerun reads the same: the line names the missing
    // fact instead of advising one (an image built without glibc or ICU).
    let (layout, host) = standard();
    host.set(|s| {
        s.image_facts =
            Some("os=debian\nos_version=12\nlibc=\nicu=\npg_major=18\npg_version=18.7\n".into());
    });
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    assert!(!u.postgres_pull(&plan).unwrap());
    let line = left(&u);
    assert!(
        line.contains(&format!(
            "this release's PostgreSQL image {IMAGE} does not report its C library, ICU library"
        )),
        "{line}"
    );
    assert!(line.contains("issue #2225"), "{line}");
    assert!(!line.contains("rerun"), "{line}");
    nothing_changed(&host);
}

#[test]
fn each_kept_fact_decides_on_its_own() {
    let running = parse_facts(BOOKWORM);
    assert_eq!(facts_differ(&running, &running.clone(), "img"), None);
    for (key, value) in [
        ("os", "ubuntu"),
        ("os_version", "13"),
        ("libc", "glibc 2.41"),
        ("icu", "libicuuc.so.76"),
        ("pg_major", "19"),
    ] {
        let mut release = running.clone();
        release.insert(key.into(), value.into());
        let why = facts_differ(&running, &release, "img").expect(key);
        assert!(why.contains(value), "{key}: {why}");
    }
    // Shown, never compared: a minor release or a package revision.
    let mut release = running.clone();
    release.insert("pg_version".into(), "18.9-1.pgdg12+7".into());
    assert_eq!(facts_differ(&running, &release, "img"), None);
}

#[test]
fn the_facts_probe_ignores_other_output() {
    let facts = parse_facts(&format!("WARNING: something\n{BOOKWORM}junk=1\n"));
    assert_eq!(facts["libc"], "glibc 2.36");
    assert!(!facts.contains_key("junk"));
    assert!(!facts.contains_key("WARNING: something"));
}

/// Issue #2224 against a real Docker host, with the real Compose files:
/// a PostgreSQL container created from the published 0.28.0 bundle moves
/// once to the next release's per-release image, stays put when only the
/// daemon changes, moves again on the release after (the files the first
/// update used still render under the new release's environment), retires the
/// images older moves left (issue #2228), and a host whose cluster was
/// created on Debian 13 is left as it is. Run by hand on a Linux dev box:
///
/// * `PSEUDOLIFE_PG_PROBE=1`;
/// * `PSEUDOLIFE_PG_PROBE_BUNDLE`: a directory holding v0.28.0's
///   `ops/docker-compose.yml` and `ops/docker-compose.ghcr.yml`;
/// * `PSEUDOLIFE_PG_PROBE_REGISTRY`: a registry (`127.0.0.1:5055`) holding
///   `pseudolife-pg:18-0.28.1`, `:18-0.28.2` and `:18-0.28.3` (three
///   different Debian 12 candidates) and `:trixie` (a Debian 13 build), none
///   of them on the Docker host itself under another name.
///
/// It refuses to start while a `pseudolife-mcp-postgres` container of any
/// other project exists, and leaves its containers and volumes
/// (`pl-pg-2224-bank`, `pl-pg-2224-trixie`) for the caller to remove.
#[test]
#[ignore = "drives a real Docker host; run by hand on a Linux dev box with PSEUDOLIFE_PG_PROBE=1 (#2224)"]
fn a_real_host_moves_once_per_release_and_never_across_collation_libraries() {
    if std::env::var_os("PSEUDOLIFE_PG_PROBE").is_none() {
        eprintln!("PSEUDOLIFE_PG_PROBE is not set; nothing was run");
        return;
    }
    const PROJECT: &str = "pl-pg-2224";
    let bundle = PathBuf::from(std::env::var("PSEUDOLIFE_PG_PROBE_BUNDLE").expect("bundle"));
    let registry = std::env::var("PSEUDOLIFE_PG_PROBE_REGISTRY").expect("registry");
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
    let ops = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ops");
    let layout = layout(&[]);
    let compose = layout.archive.parent().unwrap().to_owned();
    let published = compose.join("0.28.0");
    fs::create_dir_all(&published).unwrap();
    for name in release::COMPOSE_FILES {
        fs::write(published.join(name), "services: {}\n").unwrap();
    }
    for name in ["docker-compose.yml", "docker-compose.ghcr.yml"] {
        fs::copy(bundle.join(name), published.join(name)).unwrap();
    }
    // This checkout's bundle as a version cut would write it, its
    // PostgreSQL image from the registry standing in for GHCR. `daemon` is
    // the daemon's version, which only the daemon's definition names.
    // The images this checkout names, read from its files so a version cut
    // (which moves both) never turns the substitutions below into no-ops.
    let named = |file: &str, prefix: &str| {
        let text = fs::read_to_string(ops.join(file)).unwrap();
        let found: Vec<String> = text
            .lines()
            .filter_map(|line| line.trim().strip_prefix("image: "))
            .filter(|image| image.starts_with(prefix))
            .map(str::to_owned)
            .collect();
        assert_eq!(found.len(), 1, "one {prefix} image in {file}: {found:?}");
        found[0].clone()
    };
    let pg_image = named(
        "docker-compose.ghcr.yml",
        "ghcr.io/pseudogiant-xr/pseudolife-pg:18-",
    );
    let daemon_image = named("docker-compose.yml", "pseudolife-daemon:");
    let release = |directory: &str, pg: &str, daemon: &str| {
        let directory = compose.join(directory);
        fs::create_dir_all(&directory).unwrap();
        let (mut pg_seen, mut daemon_seen) = (0, 0);
        for name in release::COMPOSE_FILES {
            let text = fs::read_to_string(ops.join(name)).unwrap();
            pg_seen += text.matches(pg_image.as_str()).count();
            daemon_seen += text.matches(daemon_image.as_str()).count();
            let text = text
                .replace(&pg_image, &format!("{registry}/pseudolife-pg:18-{pg}"))
                .replace(&daemon_image, &format!("pseudolife-daemon:{daemon}"));
            fs::write(directory.join(name), text).unwrap();
        }
        assert!(
            pg_seen > 0 && daemon_seen > 0,
            "{pg_image} or {daemon_image} was not replaced"
        );
        directory
    };
    let next = release("0.28.1", "0.28.1", "0.28.1");
    let daemon_only = release("0.28.2", "0.28.1", "0.28.2");
    let after = release("0.28.3", "0.28.2", "0.28.3");
    let last = release("0.28.4", "0.28.3", "0.28.4");
    let env_file = |volume: &str| {
        let path = layout.root.join(format!("{volume}.env"));
        fs::write(
            &path,
            format!("PSEUDOLIFE_BANK_VOLUME={volume}\nPOSTGRES_PASSWORD=probe\n"),
        )
        .unwrap();
        path
    };
    let psql = |sql: &str| {
        run(&[
            "exec",
            PG_CONTAINER,
            "psql",
            "-X",
            "-U",
            "pseudolife",
            "-d",
            "pseudolife_memory",
            "-tAc",
            sql,
        ])
    };
    let label = |key: &str| {
        run(&[
            "inspect",
            "-f",
            &format!("{{{{index .Config.Labels \"{key}\"}}}}"),
            PG_CONTAINER,
        ])
        .1
    };
    let image = || run(&["inspect", "-f", "{{.Config.Image}}", PG_CONTAINER]).1;
    let start = |volume: &str, files: &[PathBuf]| {
        let _ = run(&["rm", "-f", PG_CONTAINER]);
        let _ = run(&["volume", "create", volume]);
        let env = env_file(volume);
        let mut up = vec![
            "compose".to_owned(),
            "-p".into(),
            PROJECT.into(),
            "--env-file".into(),
            env.display().to_string(),
        ];
        for file in files {
            up.extend(["-f".into(), file.display().to_string()]);
        }
        up.extend(["up", "-d", "--no-build", "--wait", "pseudolife-pg"].map(str::to_owned));
        let up: Vec<&str> = up.iter().map(String::as_str).collect();
        assert!(run(&up).0, "the 0.28.0 definition starts on {volume}");
        assert!(
            psql("CREATE EXTENSION IF NOT EXISTS vector; DROP TABLE IF EXISTS kept; CREATE TABLE kept (t text, e vector(3)); INSERT INTO kept SELECT md5(g::text) || ' Ärger', '[1,2,3]' FROM generate_series(1, 500) g; CREATE INDEX kept_t ON kept (t)").0
        );
        env
    };
    let probe = |archive: &Path, tag: &str, env_file: &Path| {
        let mut u = Update::new(Options::parse(vec![]).unwrap());
        u.o.as_json = true;
        u.o.health_retries = 60;
        u.o.health_delay_ms = 1000;
        u.health_probe = Some(|| Some(json!({"status": "ok"})));
        u.data_override = Some(layout.data.clone());
        u.o.keep_rollbacks = 1;
        u.set_rollback_scope(
            &json!({"name": PROJECT}),
            &json!({"Mounts": [{"Destination": "/data", "Name": "pl-pg-2224-state"}]}),
        )
        .unwrap();
        let env: Environment = [("PSEUDOLIFE_IMAGE_TAG".to_owned(), tag.to_owned())].into();
        let plan = u
            .postgres_plan(&Inputs {
                project: PROJECT,
                env_files: &[env_file.to_owned()],
                env: &env,
                archive,
            })
            .unwrap();
        (u, plan)
    };
    let collation = || {
        psql("SELECT datcollversion || '/' || pg_database_collation_actual_version(oid) FROM pg_database WHERE datname = current_database()").1
    };
    let intact = || {
        assert_eq!(psql("SELECT count(*) FROM kept").1, "500");
        assert_eq!(collation(), "2.36/2.36");
    };

    // 1. A host on the published 0.28.0 bundle: the first update moves it
    //    once, onto the next release's image, on the same cluster.
    let files = vec![
        published.join("docker-compose.yml"),
        published.join("docker-compose.ghcr.yml"),
    ];
    let env = start("pl-pg-2224-bank", &files);
    assert_eq!(image(), "ghcr.io/pseudogiant-xr/pseudolife-pg:18");
    let created = label(CONFIG_HASH);
    let (mut u, plan) = probe(&next, "0.28.1", &env);
    let plan = plan.expect("0.28.0's floating :18 differs from the next release's image");
    assert!(u.postgres_pull(&plan).unwrap(), "{:?}", u.report.steps);
    u.postgres_apply(&plan, "no-daemon").unwrap();
    assert_eq!(image(), format!("{registry}/pseudolife-pg:18-0.28.1"));
    let moved = label(CONFIG_HASH);
    assert_ne!(moved, created);
    intact();
    eprintln!("0.28.0 -> 0.28.1: {:?}", u.report.postgres);

    // 2. The near miss: a release that changes only the daemon (its image
    //    and the environment's tag) leaves PostgreSQL alone.
    let (u, plan) = probe(&daemon_only, "0.28.2", &env);
    assert!(plan.is_none(), "{:?}", u.report.steps);
    assert_eq!(u.report.postgres, Some(json!({"state": "current"})));
    assert_eq!(label(CONFIG_HASH), moved);

    // 3. The release after: the files the first update used still render
    //    the running definition under its environment, so it moves again.
    let (mut u, plan) = probe(&after, "0.28.3", &env);
    let plan = plan.unwrap_or_else(|| panic!("left behind: {:?}", u.report.steps));
    assert!(u.postgres_pull(&plan).unwrap(), "{:?}", u.report.steps);
    u.postgres_apply(&plan, "no-daemon").unwrap();
    assert_eq!(image(), format!("{registry}/pseudolife-pg:18-0.28.2"));
    intact();
    let kept = |name: &str| run(&["image", "inspect", name]).0;
    let id_of = |name: &str| run(&["image", "inspect", "-f", "{{.Id}}", name]).1;
    let second = format!("{registry}/pseudolife-pg:18-0.28.1");
    let second_id = id_of(&second);
    let second_rollback = u.report.rollback["postgres"].clone();

    // 4. One more move, and what older moves left is retired: the image of
    //    two releases ago is gone with its overlay, the previous one stays.
    let (mut u, plan) = probe(&last, "0.28.4", &env);
    let plan = plan.unwrap_or_else(|| panic!("left behind: {:?}", u.report.steps));
    assert!(u.postgres_pull(&plan).unwrap(), "{:?}", u.report.steps);
    u.postgres_apply(&plan, "no-daemon").unwrap();
    assert!(kept(&second_id));
    u.postgres_retire(&plan);
    eprintln!("retired: {:?}", u.report.steps);
    assert!(!kept(&second) && !kept(&second_id));
    assert!(!kept(second_rollback["tag"].as_str().unwrap()));
    assert!(!Path::new(second_rollback["overlay"].as_str().unwrap()).exists());
    let previous = &u.report.rollback["postgres"];
    assert!(kept(previous["tag"].as_str().unwrap()));
    assert!(Path::new(previous["overlay"].as_str().unwrap()).exists());
    // Its other name is no release's: the image a floating tag still names.
    assert!(kept("ghcr.io/pseudogiant-xr/pseudolife-pg:18"));
    assert_eq!(image(), format!("{registry}/pseudolife-pg:18-0.28.3"));
    intact();

    // 5. A host whose cluster was created on Debian 13 (an installer's
    //    build on the floating base) is left on its own image.
    let trixie = compose.join("0.27.9");
    fs::create_dir_all(&trixie).unwrap();
    for name in release::COMPOSE_FILES {
        fs::write(trixie.join(name), "services: {}\n").unwrap();
    }
    let base = fs::read_to_string(bundle.join("docker-compose.yml"))
        .unwrap()
        .replace(
            "image: pseudolife-pg:18\n",
            &format!("image: {registry}/pseudolife-pg:trixie\n"),
        );
    fs::write(trixie.join("docker-compose.yml"), base).unwrap();
    let env = start("pl-pg-2224-trixie", &[trixie.join("docker-compose.yml")]);
    assert_eq!(image(), format!("{registry}/pseudolife-pg:trixie"));
    assert_eq!(collation(), "2.41/2.41");
    let id = run(&["inspect", "-f", "{{.Id}}", PG_CONTAINER]).1;
    let (mut u, plan) = probe(&next, "0.28.1", &env);
    let plan = plan.expect("the installer's definition differs from the release's");
    assert!(!u.postgres_pull(&plan).unwrap());
    let line = left(&u);
    assert!(
        line.contains("C library glibc 2.36 (running: glibc 2.41)"),
        "{line}"
    );
    eprintln!("trixie host: {line}");
    assert!(!kept(&second), "the refused image is removed again");
    assert_eq!(run(&["inspect", "-f", "{{.Id}}", PG_CONTAINER]).1, id);
    assert_eq!(image(), format!("{registry}/pseudolife-pg:trixie"));
    assert_eq!(collation(), "2.41/2.41");
}

#[test]
fn update_wording_is_unchanged_by_the_installer_hint() {
    // The installer (issue #2363) shares these checks and words them for
    // itself through `rerun_hint`; update's own text stays as it was, byte
    // for byte (literals copied from the code before that change).
    assert_eq!(
        check_pgdata(
            "/var/lib/postgresql/elsewhere",
            PGDATA,
            "set by its definition",
            "pseudolife-mcp update"
        )
        .unwrap_err()
        .message,
        "this release's pseudolife-pg definition runs PostgreSQL on the data directory /var/lib/postgresql/elsewhere (PGDATA, set by its definition), but the bank's cluster is in /var/lib/postgresql/18/docker; recreating it would start PostgreSQL on a new, empty cluster. Nothing was changed. Set PGDATA: /var/lib/postgresql/18/docker for pseudolife-pg in the stack's override file (or remove the override that moves it), then rerun pseudolife-mcp update"
    );
    let running = parse_facts(BOOKWORM);
    let mut trixie = running.clone();
    trixie.insert("os_version".into(), "13".into());
    assert_eq!(
        facts_differ(&running, &trixie, IMAGE).unwrap(),
        "this release's PostgreSQL image ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.28.0 has OS release 13 (running: 12); moving the bank there without rebuilding its indexes could corrupt them, so that move is a migration of its own, not part of an update (issue #2225). PostgreSQL keeps its current container, which this release's daemon runs on"
    );
    assert_eq!(
        facts_differ(&running, &BTreeMap::new(), IMAGE).unwrap(),
        "this update could not read the OS release, C library, ICU library and PostgreSQL major of this release's PostgreSQL image ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.28.0, and it moves the bank to another image only when they match the running server's (their collations decide the order of the bank's text indexes); rerun pseudolife-mcp update once pseudolife-mcp-postgres is running and Docker can start ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.28.0"
    );
    let mut partial = running.clone();
    partial.remove("icu");
    assert_eq!(
        facts_differ(&running, &partial, IMAGE).unwrap(),
        "this release's PostgreSQL image ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.28.0 does not report its ICU library; update moves the bank to another image only when those match the running server's (their collations decide the order of the bank's text indexes), so PostgreSQL keeps its current container, which this release's daemon runs on; that move is a migration of its own (issue #2225)"
    );
    let (layout, host) = standard();
    host.set(|s| s.existing_tag = Some("sha256:someotherimage".into()));
    let (_, result) = applied(&host, &layout);
    let message = result.unwrap_err().message;
    assert!(
        message.starts_with("the rollback tag ghcr.io/pseudogiant-xr/pseudolife-pg:18-0.28.0-")
            && message.ends_with(" already names another image; choose a new --rollback-tag suffix or pass --force-rollback-tag. Nothing was deployed"),
        "{message}"
    );
    // Messages naming what to rerun through `Update::rerun`, read through
    // update's own plan and apply, with no installer hint set.
    let (layout, host) = standard();
    host.set(|s| s.owner = "0".into());
    let mut u = update(&host, &layout);
    let message = plan(&mut u, &layout).unwrap_err().message;
    assert!(
        message.starts_with("PostgreSQL's data directory ")
            && message.ends_with(", then rerun pseudolife-mcp update"),
        "{message}"
    );
    let (layout, host) = standard();
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    assert!(u.postgres_pull(&plan).unwrap());
    host.set(|s| s.release_hash = Some("3333333333333333cccc".into()));
    assert_eq!(
        u.postgres_apply(&plan, "daemon-id").unwrap_err().message,
        "the compose files or env file pseudolife-pg is defined by changed during the backup; rerun pseudolife-mcp update. Nothing was deployed"
    );
}

#[test]
fn the_installer_names_the_previous_image_on_every_put_back_path() {
    // The installer's restore runs the current compose files with the
    // previous image (issue #2363): it never says the previous container
    // comes back, since settings a rerun changed stay.
    let recreated = |host: &Host, layout: &Layout| {
        let mut u = update(host, layout);
        u.rerun_hint = Some("the installer");
        let plan = plan(&mut u, layout).unwrap().expect("a plan");
        assert!(u.postgres_pull(&plan).unwrap());
        u.postgres_apply(&plan, "daemon-id").unwrap();
        (u, plan)
    };
    let no_container = |u: &Update, text: &str| {
        let all = format!("{text}\n{}", u.report.steps.join("\n"));
        assert!(!all.contains("previous container"), "{all}");
        assert!(!all.contains("previous PostgreSQL container"), "{all}");
    };
    // Kept: the way back, if wanted.
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    let line = settled.by_hand_line(&u);
    assert!(
        line.starts_with(" PostgreSQL on its previous image, if it is wanted back:\n      "),
        "{line}"
    );
    // Put back once the daemon does not recover.
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    daemon_healthy_only_on_restored(&mut u, &host);
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert_eq!(
        settled.outcome,
        "the daemon did not report healthy on it, so PostgreSQL is restored on its previous image (same cluster) and the daemon reports healthy on it again"
    );
    assert!(
        u.report
            .steps
            .iter()
            .any(|s| s.ends_with("; restoring PostgreSQL on its previous image...")),
        "{:?}",
        u.report.steps
    );
    no_container(&u, &settled.outcome);
    // A put-back that fails, or whose files changed.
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
        assert!(
            settled.outcome.starts_with(
                "the daemon did not report healthy on it, and restoring PostgreSQL on its previous image failed too ("
            ),
            "{}",
            settled.outcome
        );
        let line = settled.by_hand_line(&u);
        let expected = if files_changed {
            " To bring PostgreSQL back on its previous image by hand, put back the compose files and env file this run read, then run:\n      "
        } else {
            " To bring PostgreSQL back on its previous image by hand, run:\n      "
        };
        assert!(line.starts_with(expected), "{line}");
        if files_changed {
            assert_eq!(
                u.report.postgres.as_ref().unwrap()["restore"],
                "the compose files or env file that define pseudolife-pg changed since this run read them, so it was not recreated from them"
            );
        }
        no_container(&u, &format!("{}{line}", settled.outcome));
    }
    // An interrupt in the wait after the put-back's `up` returned.
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    daemon_healthy_only_on_restored(&mut u, &host);
    interrupt_in_scope(&mut u, &host, 1, |h| force_recreates(h) > 0);
    let watched = host.clone();
    u.interrupt_probe = Some(Box::new(move || force_recreates(&watched) > 0));
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(
        u.report.steps.iter().any(|s| s.contains(
            "interrupted after PostgreSQL was recreated on its previous image; waiting for it to report healthy once more"
        )),
        "{:?}",
        u.report.steps
    );
    no_container(&u, &settled.outcome);
    // A further interrupt stops the retry after its `up` returned.
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    u.health_probe = Some(|| None);
    host.set(|s| s.restore_failures = 1);
    let watched = host.clone();
    u.interrupt_probe = Some(Box::new(move || force_recreates(&watched) > 0));
    interrupt_in_scope(&mut u, &host, 2, |h| force_recreates(h) > 1);
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(
        settled.outcome.contains(
            "and PostgreSQL was recreated on its previous image, but the update was interrupted before it was confirmed healthy on the same cluster"
        ),
        "{}",
        settled.outcome
    );
    no_container(
        &u,
        &format!("{}{}", settled.outcome, settled.by_hand_line(&u)),
    );
    // The daemon check cut short by an interrupt.
    let (layout, host) = standard();
    let (mut u, plan) = recreated(&host, &layout);
    daemon_healthy_only_on_restored(&mut u, &host);
    u.interrupt_probe = Some(Box::new(|| true));
    let settled = u.postgres_settle(&plan, "daemon-id", false);
    assert!(
        u.report
            .steps
            .iter()
            .any(|s| s
                .ends_with("PostgreSQL definition; restoring PostgreSQL on its previous image...")),
        "{:?}",
        u.report.steps
    );
    no_container(&u, &settled.outcome);
}

#[cfg(unix)]
#[test]
fn the_installer_copy_is_unpaused_with_an_interrupt_pending() {
    // The real command runner starts no command while an interrupt is
    // pending: the unpause after the installer's copy (issue #2363) runs as
    // cleanup, so an interrupt during the copy cannot leave PostgreSQL paused.
    // The pending interrupt is process-wide: the test runs alone in a child
    // process, so no other test sees it.
    if std::env::var_os("PSEUDOLIFE_TEST_UNPAUSE_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::update::postgres::tests::the_installer_copy_is_unpaused_with_an_interrupt_pending",
                "--test-threads=1",
            ])
            .env("PSEUDOLIFE_TEST_UNPAUSE_CHILD", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&status.stdout);
        // The child must have run this test, not matched nothing.
        assert!(
            status.status.success() && stdout.contains("test result: ok. 1 passed"),
            "the child test failed or did not run: {stdout}"
        );
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let dir = seams::temp_root().join(format!("pl-unpause-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&dir).unwrap();
    let log = dir.join("calls.log");
    let docker = dir.join("docker");
    fs::write(
        &docker,
        format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()),
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    let mut u = Update::new(Options::default());
    u.docker = docker.to_string_lossy().into_owned();
    let outcome = signals::in_test_scope(|| {
        u.postgres_paused("pg-id", |u| {
            signals::set_pending_for_test(libc::SIGINT);
            u.docker_call(&["commit", "pg-id"]).0
        })
    });
    let calls = fs::read_to_string(&log).unwrap();
    let _ = fs::remove_dir_all(&dir);
    // The copy, started after the interrupt, never ran; the unpause did.
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        ["pause pg-id", "unpause pg-id"]
    );
    let (copied, unpaused) = outcome.unwrap();
    assert_eq!(copied, 128 + libc::SIGINT);
    assert!(unpaused);
    // An interrupt already pending when the pause would run: the pause never
    // starts and reports a failure, and the run undoes no pause it cannot
    // prove is its own.
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        &docker,
        format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()),
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    let outcome = signals::in_test_scope(|| {
        signals::set_pending_for_test(libc::SIGINT);
        u.postgres_paused("pg-id", |_| unreachable!("no copy after a failed pause"))
    });
    let calls = fs::read_to_string(&log).unwrap_or_default();
    let _ = fs::remove_dir_all(&dir);
    assert!(calls.lines().all(|c| !c.starts_with("unpause")), "{calls}");
    let message = outcome.map(|_: ((), bool)| ()).unwrap_err().message;
    assert!(message.contains("may still have taken effect"), "{message}");
}

/// An update of the Compose project the retention tests stand for.
fn scoped(host: &Host, layout: &Layout, keep: usize) -> Update {
    let mut u = update(host, layout);
    u.o.keep_rollbacks = keep;
    u.set_rollback_scope(
        &json!({"name": "pseudolife-mcp"}),
        &json!({"Mounts": [{"Destination": "/data", "Name": "pseudolife-mcp_data"}]}),
    )
    .unwrap();
    u
}

/// A PostgreSQL rollback tag an earlier update of this project took.
fn own_tag(u: &Update, version: &str, stamp: &str) -> String {
    let scope = u.rollback_scope.as_deref().unwrap();
    format!("{PG_REPOSITORY}:18-{version}-pre-update-pl-{scope}-{stamp}")
}

fn overlay_for(layout: &Layout, name: &str, image: &str) -> PathBuf {
    let directory = layout.data.join("update-engine");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join(name);
    fs::write(
        &path,
        json!({"services": {PG_SERVICE: {"image": image}}}).to_string(),
    )
    .unwrap();
    path
}

/// Moves PostgreSQL and retires what earlier moves left, as a successful
/// update does.
fn move_and_retire(u: &mut Update, layout: &Layout) -> String {
    let plan = plan(u, layout).unwrap().expect("a plan");
    assert!(u.postgres_pull(&plan).unwrap());
    u.postgres_apply(&plan, "daemon-id").unwrap();
    u.postgres_retire(&plan);
    u.report.rollback["postgres"]["tag"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn tags(host: &Host) -> Vec<String> {
    let mut tags: Vec<_> = host
        .state
        .lock()
        .unwrap()
        .images
        .iter()
        .map(|(tag, ..)| tag.clone())
        .collect();
    tags.sort();
    tags
}

fn warnings(u: &Update) -> Vec<&String> {
    u.report
        .steps
        .iter()
        .filter(|step| step.starts_with("WARNING: "))
        .collect()
}

/// A host two older moves left images on: per release its own tag and the
/// rollback tag the next update took, named after the release moved to.
fn host_with_older_moves(
    layout: &Layout,
    host: &Host,
    u: &Update,
) -> [(String, String, PathBuf); 2] {
    let left = [
        ("0.25.0", "0.26.0", "20260401-000000"),
        ("0.26.0", "0.27.0", "20260501-000000"),
    ]
    .map(|(of, to, stamp)| {
        let rollback = own_tag(u, to, stamp);
        let overlay = overlay_for(
            layout,
            &format!("docker-compose.rollback-pg-{stamp}-{of}.json"),
            &rollback,
        );
        (format!("{PG_REPOSITORY}:18-{of}"), rollback, overlay)
    });
    host.set(|s| {
        for (i, (release, rollback, _)) in left.iter().enumerate() {
            for tag in [release, rollback] {
                s.images.push((
                    tag.clone(),
                    format!("2026-0{}-01T00:00:00Z", i + 4),
                    format!("sha256:older-{i}"),
                ));
            }
        }
        // The image PostgreSQL runs on before this update.
        s.images.push((
            format!("{PG_REPOSITORY}:18-0.27.0"),
            "2026-06-01T00:00:00Z".into(),
            "sha256:oldimage".into(),
        ));
    });
    left
}

#[test]
fn an_update_keeps_the_last_postgres_rollback_images_and_frees_the_rest() {
    // Issue #2228: every release moved PostgreSQL and nothing removed the
    // image it left.
    let (layout, host) = standard();
    let mut u = scoped(&host, &layout, 2);
    let [oldest, older] = host_with_older_moves(&layout, &host, &u);
    // Never this project's to remove.
    let scope = u.rollback_scope.clone().unwrap();
    let foreign = [
        format!(
            "{PG_REPOSITORY}:18-0.25.0-pre-update-pl-{}-20260101-000000",
            "0".repeat(64)
        ),
        format!("{PG_REPOSITORY}:18-0.24.0-pre-update-20260101-000000"),
        format!("{PG_REPOSITORY}:18-0.24.0-pre-update-pl-{scope}-20260101-000000-keep"),
        format!("{PG_REPOSITORY}:18"),
        format!("{PG_REPOSITORY}:18-0.24.0"),
    ];
    let other_overlay = overlay_for(&layout, "docker-compose.rollback-pg-1-2.json", &foreign[2]);
    host.set(|s| {
        for (i, tag) in foreign.iter().enumerate() {
            s.images.push((
                tag.clone(),
                "2020-01-01T00:00:00Z".into(),
                format!("sha256:foreign-{i}"),
            ));
        }
    });
    let taken = move_and_retire(&mut u, &layout);
    assert!(
        taken.contains(&format!("-pre-update-pl-{scope}-")),
        "{taken}"
    );
    let mut kept = foreign.to_vec();
    kept.extend([
        older.0,
        older.1,
        taken,
        format!("{PG_REPOSITORY}:18-0.27.0"),
        IMAGE.to_owned(),
    ]);
    kept.sort();
    assert_eq!(tags(&host), kept);
    assert!(!oldest.2.exists());
    assert!(older.2.exists() && other_overlay.exists());
    assert_eq!(warnings(&u), Vec::<&String>::new());
}

#[test]
fn the_way_back_from_this_update_survives_when_none_are_to_be_kept() {
    let (layout, host) = standard();
    let mut u = scoped(&host, &layout, 0);
    let [oldest, older] = host_with_older_moves(&layout, &host, &u);
    let taken = move_and_retire(&mut u, &layout);
    let tags = tags(&host);
    assert!(tags.contains(&taken), "{tags:?}");
    assert!(Path::new(u.report.rollback["postgres"]["overlay"].as_str().unwrap()).exists());
    for gone in [&oldest, &older] {
        assert!(
            !tags.contains(&gone.0) && !tags.contains(&gone.1),
            "{tags:?}"
        );
    }
}

#[test]
fn the_ways_back_taken_last_are_kept_whatever_the_age_of_their_images() {
    // A downgrade and a second try: the older release's image was left after
    // the newer one's, so its rollback tag is the newer way back.
    let (layout, host) = standard();
    let mut u = scoped(&host, &layout, 2);
    let first = own_tag(&u, "0.27.0", "20260601-000000");
    let after_downgrade = own_tag(&u, "0.27.0", "20260602-000000");
    host.set(|s| {
        s.images.push((
            first.clone(),
            "2026-12-01T00:00:00Z".into(),
            "sha256:newer-release".into(),
        ));
        s.images.push((
            after_downgrade.clone(),
            "2026-01-01T00:00:00Z".into(),
            "sha256:older-release".into(),
        ));
    });
    let taken = move_and_retire(&mut u, &layout);
    let tags = tags(&host);
    assert!(
        tags.contains(&taken) && tags.contains(&after_downgrade),
        "{tags:?}"
    );
    assert!(!tags.contains(&first), "{tags:?}");
}

#[test]
fn an_image_pinned_by_a_long_tag_still_moves_and_can_go_back() {
    // An override's own image, tagged with a commit: with the project's
    // scope the rollback tag would be longer than Docker accepts.
    for (length, scoped_form) in [(33, true), (34, false), (40, false)] {
        let (layout, host) = standard();
        let pinned = format!("registry.example:5000/pg:{}", "c".repeat(length));
        host.set(|s| s.release["services"][PG_SERVICE]["image"] = json!(pinned));
        let mut u = scoped(&host, &layout, 2);
        let plan = plan(&mut u, &layout).unwrap().expect("a plan");
        assert_eq!(plan.image, pinned);
        u.postgres_apply(&plan, "daemon-id").unwrap();
        u.postgres_retire(&plan);
        let taken = u.report.rollback["postgres"]["tag"].as_str().unwrap();
        assert!(
            taken.starts_with(&format!("{pinned}-pre-update-")),
            "{taken}"
        );
        assert_eq!(taken.contains("-pre-update-pl-"), scoped_form, "{taken}");
        assert!(tags(&host).contains(&taken.to_owned()), "{taken}");
    }
}

#[test]
fn a_postgres_on_its_rollback_tag_still_moves_and_can_go_back() {
    // Issue #2226: the installer names the rollback tag that PostgreSQL runs.
    for kept in ["pre-update-pl", "pre-install"] {
        let (layout, host) = standard();
        let mut u = scoped(&host, &layout, 2);
        let scope = u.rollback_scope.clone().unwrap();
        let named = format!("{PG_REPOSITORY}:18-0.27.0-{kept}-{scope}-20260601-000000");
        host.set(|s| s.release["services"][PG_SERVICE]["image"] = json!(named));
        let plan = plan(&mut u, &layout).unwrap().expect("a plan");
        assert_eq!(plan.image, named);
        u.postgres_apply(&plan, "daemon-id").unwrap();
        let taken = u.report.rollback["postgres"]["tag"].as_str().unwrap();
        assert!(
            taken.starts_with(&format!("{PG_REPOSITORY}:18-0.27.0-pre-update-pl-")),
            "{taken}"
        );
        assert!(repository_and_tag(taken).1.len() <= MAX_TAG, "{taken}");
        assert!(tags(&host).contains(&taken.to_owned()), "{taken}");
    }
}

#[test]
fn an_older_image_something_still_names_or_uses_stays() {
    let elsewhere = format!(
        "{PG_REPOSITORY}:18-0.25.0-pre-update-pl-{}-20260402-000000",
        "0".repeat(64)
    );
    for case in [
        "running",
        "stopped",
        "named",
        "unanswered",
        "names unanswered",
    ] {
        let (layout, host) = standard();
        let mut u = scoped(&host, &layout, 1);
        let [oldest, older] = host_with_older_moves(&layout, &host, &u);
        host.set(|s| match case {
            "running" => s
                .others
                .push(("other".into(), "sha256:older-0".into(), true)),
            "stopped" => s
                .others
                .push(("other".into(), "sha256:older-0".into(), false)),
            "named" => s.images.push((
                elsewhere.clone(),
                "2026-04-01T00:00:00Z".into(),
                "sha256:older-0".into(),
            )),
            "names unanswered" => s.silent = Some("image inspect --format {{json .RepoTags}}"),
            _ => s.silent = Some("ps -aq"),
        });
        move_and_retire(&mut u, &layout);
        let tags = tags(&host);
        // The release tag, which is what still holds the image, stays.
        assert!(tags.contains(&oldest.0), "{case}: {tags:?}");
        assert_eq!(tags.contains(&oldest.1), case == "running", "{case}");
        assert_eq!(
            oldest.2.exists(),
            ["running", "named", "names unanswered"].contains(&case),
            "{case}"
        );
        assert_eq!(tags.contains(&elsewhere), case == "named", "{case}");
        // The next one is removed as usual where Docker answers.
        assert_eq!(
            tags.contains(&older.0),
            case.contains("unanswered"),
            "{case}"
        );
        // What Docker did not answer for is named: no later update finds it.
        let warnings = warnings(&u);
        if case.contains("unanswered") {
            assert_eq!(warnings.len(), 2, "{case}: {warnings:?}");
            let image = if case == "unanswered" {
                &oldest.0
            } else {
                "sha256:older-0"
            };
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains(&format!("docker image rm {image} "))),
                "{case}: {warnings:?}"
            );
        } else {
            assert_eq!(warnings, Vec::<&String>::new(), "{case}");
        }
    }
}

#[test]
fn a_postgres_image_docker_does_not_remove_never_fails_the_update() {
    for (silent, warning) in [
        (
            "image ls",
            "rollback-tag retention failed (deploy continues)",
        ),
        ("rmi", "failed; leaving it"),
        ("image rm", "remove it by hand if the disk is short"),
    ] {
        let (layout, host) = standard();
        let mut u = scoped(&host, &layout, 2);
        let [oldest, _] = host_with_older_moves(&layout, &host, &u);
        host.set(|s| s.silent = Some(silent));
        move_and_retire(&mut u, &layout);
        let warnings = warnings(&u);
        assert_eq!(warnings.len(), 1, "{silent}: {warnings:?}");
        assert!(warnings[0].contains(warning), "{silent}: {warnings:?}");
        assert!(tags(&host).contains(&oldest.0), "{silent}");
    }
}

#[test]
fn a_refused_move_leaves_no_unused_release_image() {
    // The second case of issue #2228: the refusal repeats on every update.
    let (layout, host) = standard();
    host.set(|s| s.image_facts = Some(TRIXIE.into()));
    let mut u = update(&host, &layout);
    let plan = plan(&mut u, &layout).unwrap().expect("a plan");
    assert!(!u.postgres_pull(&plan).unwrap());
    assert!(left(&u).contains("issue #2225"));
    assert_eq!(tags(&host), Vec::<String>::new());
    assert_eq!(warnings(&u), Vec::<&String>::new());
}

#[test]
fn a_refused_release_image_that_was_here_or_is_used_stays() {
    for case in [
        "here before",
        "unknown before",
        "stopped container",
        "id unanswered",
        "unanswered",
    ] {
        let (layout, host) = standard();
        host.set(|s| {
            s.image_facts = Some(TRIXIE.into());
            match case {
                "here before" => {
                    s.images
                        .push((IMAGE.into(), RELEASED.into(), RELEASE_ID.into()));
                }
                "unknown before" => s.silent_once = Some("image inspect -f {{.Id}}"),
                "stopped container" => {
                    s.others.push(("other".into(), RELEASE_ID.into(), false));
                }
                "id unanswered" => {
                    s.silent_after_pull = Some("image inspect -f {{.Id}}");
                }
                _ => s.silent = Some("ps -aq"),
            }
        });
        let mut u = update(&host, &layout);
        let plan = plan(&mut u, &layout).unwrap().expect("a plan");
        assert!(!u.postgres_pull(&plan).unwrap());
        assert_eq!(tags(&host), [IMAGE], "{case}");
        let warnings = warnings(&u);
        assert_eq!(
            warnings.len(),
            usize::from(case.contains("unanswered")),
            "{case}"
        );
        assert!(warnings.iter().all(|w| w.contains(IMAGE)), "{warnings:?}");
    }
}

#[test]
fn only_a_releases_own_tag_counts_as_one() {
    let is = |reference: &str| release_tag(PG_REPOSITORY, reference);
    assert!(is(IMAGE));
    for other in [
        PG_REPOSITORY.to_owned(),
        format!("{PG_REPOSITORY}:18"),
        format!("{PG_REPOSITORY}:latest"),
        format!("{PG_REPOSITORY}:18-local"),
        format!("{IMAGE}-pre-update-20260101-000000"),
        format!("{IMAGE}-keep"),
        "pseudolife-pg:18-0.28.0".to_owned(),
    ] {
        assert!(!is(&other), "{other}");
    }
}
